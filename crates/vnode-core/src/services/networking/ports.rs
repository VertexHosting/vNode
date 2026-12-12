use std::{
    collections::BTreeSet,
    net::{IpAddr, SocketAddr, TcpListener, UdpSocket},
};

use serde::{Deserialize, Serialize};
use vnode_incus::network::Device;

use super::addresses::unicast;
use super::bridges::host_addresses;
use super::devices::{Assignment, logical_key};
use super::{NetworkError, NetworkService, require_name, stored};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortProtocol {
    Tcp,
    Udp,
}

impl PortProtocol {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortWindow {
    pub start: u16,
    pub end: u16,
}

impl PortWindow {
    fn contains(self, port: u16) -> bool {
        (self.start..=self.end).contains(&port)
    }

    fn width(self) -> usize {
        usize::from(self.end) - usize::from(self.start) + 1
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortPoolInput {
    pub name: String,
    pub network: String,
    pub listen_address: IpAddr,
    pub protocol: PortProtocol,
    pub ports: Vec<PortWindow>,
    #[serde(default)]
    pub reserved: Vec<PortWindow>,
}

pub(super) type PortPool = PortPoolInput;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortInput {
    pub name: String,
    pub pool: String,
    pub interface: String,
    pub guest_port: u16,
    pub public_port: Option<u16>,
    pub target_address: Option<IpAddr>,
    #[serde(default = "one")]
    pub count: u16,
}

fn one() -> u16 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct PortAssignment {
    pub pool: String,
    pub network_interface: String,
    pub listen_address: IpAddr,
    pub protocol: PortProtocol,
    pub public: PortWindow,
    pub guest: PortWindow,
    pub target_address: IpAddr,
}

#[derive(Serialize)]
pub struct PortPoolView {
    #[serde(flatten)]
    pool: PortPool,
    available: Vec<PortWindow>,
    available_count: usize,
    assigned: usize,
}

impl NetworkService {
    pub async fn add_port_pool(&self, pool: PortPoolInput) -> Result<PortPoolView, NetworkError> {
        self.set_port_pool(pool, false).await
    }

    pub async fn update_port_pool(
        &self,
        name: &str,
        input: PortPoolInput,
    ) -> Result<PortPoolView, NetworkError> {
        if input.name != name {
            return Err(NetworkError::invalid("The port pool name cannot change"));
        }
        self.set_port_pool(input, true).await
    }

    async fn set_port_pool(
        &self,
        mut pool: PortPoolInput,
        replace: bool,
    ) -> Result<PortPoolView, NetworkError> {
        require_name(&pool.name, 48)?;
        let _guard = self.guard().await;
        let bridge = self.owned_bridge(&pool.network).await?;
        if !unicast(pool.listen_address) || !host_addresses()?.contains(&pool.listen_address) {
            return Err(NetworkError::invalid(
                "The listen address must be an explicitly configured local unicast IP",
            ));
        }
        let family = if pool.listen_address.is_ipv4() {
            "ipv4"
        } else {
            "ipv6"
        };
        if bridge
            .config
            .get(&format!("{family}.address"))
            .is_none_or(|value| value == "none")
        {
            return Err(NetworkError::invalid(
                "The bridge needs a subnet in the listen address's family",
            ));
        }
        validate_windows(&mut pool.ports)?;
        if pool.ports.is_empty() {
            return Err(NetworkError::invalid(
                "A port pool needs at least one range",
            ));
        }
        if pool.ports.iter().map(|range| range.width()).sum::<usize>() > 4096 {
            return Err(NetworkError::invalid(
                "A port pool may contain up to 4096 ports",
            ));
        }
        validate_windows(&mut pool.reserved)?;
        if pool.reserved.iter().any(|reserved| {
            !pool
                .ports
                .iter()
                .any(|range| range.contains(reserved.start) && range.contains(reserved.end))
        }) {
            return Err(NetworkError::invalid(
                "Reserved ports must be inside a pool range",
            ));
        }
        for entry in self.db.networking.entries(Some("port_pool"), None).await? {
            let other: PortPool = stored(&entry)?;
            if replace && pool.name == other.name {
                continue;
            }
            if other.protocol == pool.protocol
                && other.listen_address == pool.listen_address
                && pool.ports.iter().any(|range| {
                    other
                        .ports
                        .iter()
                        .any(|old| range.start <= old.end && old.start <= range.end)
                })
            {
                return Err(NetworkError::conflict(
                    "A port pool already covers part of this address, protocol and range",
                ));
            }
        }
        let view = self.port_pool_view(pool.clone()).await?;
        let key = format!("port_pool:{}", pool.name);
        if replace {
            self.entry(&key, "Port pool").await?;
            self.require_port_pool_unused(&pool.name).await?;
            self.db
                .networking
                .update(&key, "applied", Some(&serde_json::to_string(&pool)?))
                .await?;
        } else {
            self.insert(key, "port_pool", None, "applied", &pool, &[])
                .await?;
        }
        Ok(view)
    }

    pub async fn port_pools(&self) -> Result<Vec<PortPoolView>, NetworkError> {
        let _guard = self.guard().await;
        let mut pools = Vec::new();
        for entry in self.db.networking.entries(Some("port_pool"), None).await? {
            pools.push(self.port_pool_view(stored(&entry)?).await?);
        }
        Ok(pools)
    }

    pub async fn port_pool(&self, name: &str) -> Result<PortPoolView, NetworkError> {
        let _guard = self.guard().await;
        let entry = self
            .entry(&format!("port_pool:{name}"), "Port pool")
            .await?;
        self.port_pool_view(stored(&entry)?).await
    }

    pub async fn delete_port_pool(&self, name: &str) -> Result<(), NetworkError> {
        let _guard = self.guard().await;
        let entry = self
            .entry(&format!("port_pool:{name}"), "Port pool")
            .await?;
        self.require_port_pool_unused(name).await?;
        self.db.networking.delete(&entry.id).await?;
        Ok(())
    }

    async fn require_port_pool_unused(&self, name: &str) -> Result<(), NetworkError> {
        for allocation in self.db.networking.entries(Some("port"), None).await? {
            let item: Assignment = stored(&allocation)?;
            if item.port.is_some_and(|port| port.pool == name) {
                return Err(NetworkError::conflict(
                    "Release the pool's port allocations first",
                ));
            }
        }
        Ok(())
    }

    pub(super) async fn port_device(
        &self,
        instance: &str,
        request: &PortInput,
    ) -> Result<(String, PortAssignment, Device, Vec<String>), NetworkError> {
        validate_port(request)?;
        let pool: PortPool = stored(
            &self
                .entry(&format!("port_pool:{}", request.pool), "Port pool")
                .await?,
        )?;
        self.owned_bridge(&pool.network).await?;
        if !host_addresses()?.contains(&pool.listen_address) {
            return Err(NetworkError::conflict(
                "The port pool listen address is no longer configured on the host",
            ));
        }
        let nic = self
            .entry(
                &logical_key("interface", instance, &request.interface),
                "Managed interface",
            )
            .await?;
        let nic: Assignment = self.applied_assignment(&nic).await?;
        if nic.network != pool.network {
            return Err(NetworkError::invalid(
                "Target interface must be on the port pool's bridge",
            ));
        }
        let target_address = nic
            .addresses
            .iter()
            .map(|address| address.address)
            .find(|address| {
                address.is_ipv4() == pool.listen_address.is_ipv4()
                    && request
                        .target_address
                        .is_none_or(|target| *address == target)
            })
            .ok_or_else(|| {
                NetworkError::invalid(
                    "Target must be a static IP allocated to this instance's managed interface",
                )
            })?;
        let (_, available) = self.available_ports(&pool).await?;
        let width = request.count - 1;
        let start = if let Some(start) = request.public_port {
            let end = start
                .checked_add(width)
                .ok_or_else(|| NetworkError::invalid("Public port range exceeds 65535"))?;
            if !available
                .iter()
                .any(|range| range.contains(start) && range.contains(end))
            {
                return Err(NetworkError::conflict(
                    "A public port is outside the pool, reserved or already in use",
                ));
            }
            start
        } else {
            available
                .iter()
                .find(|range| range.width() >= usize::from(request.count))
                .map(|range| range.start)
                .ok_or(NetworkError::Exhausted)?
        };
        let public = PortWindow {
            start,
            end: start + width,
        };
        let guest = PortWindow {
            start: request.guest_port,
            end: request.guest_port + width,
        };
        let port = PortAssignment {
            pool: pool.name,
            network_interface: request.interface.clone(),
            listen_address: pool.listen_address,
            protocol: pool.protocol,
            public,
            guest,
            target_address,
        };
        let protocol = port.protocol.as_str();
        let device = Device::from([
            ("type".into(), "proxy".into()),
            ("bind".into(), "host".into()),
            ("nat".into(), "true".into()),
            (
                "listen".into(),
                socket_range(protocol, port.listen_address, public),
            ),
            (
                "connect".into(),
                socket_range(protocol, target_address, guest),
            ),
        ]);
        let claims = (public.start..=public.end)
            .map(|port| port_claim(pool.listen_address, pool.protocol, port))
            .collect();
        Ok((pool.network, port, device, claims))
    }

    pub(super) fn check_listeners(port: &PortAssignment) -> Result<(), NetworkError> {
        if !host_addresses()?.contains(&port.listen_address)
            || (port.public.start..=port.public.end)
                .any(|entry| !can_bind(port.listen_address, port.protocol, entry))
        {
            return Err(NetworkError::conflict(
                "A managed forward overlaps a host listener or its listen address is no longer local",
            ));
        }
        Ok(())
    }

    async fn port_pool_view(&self, pool: PortPool) -> Result<PortPoolView, NetworkError> {
        self.owned_bridge(&pool.network).await?;
        let (assigned, available) = self.available_ports(&pool).await?;
        let available_count = available.iter().map(|range| range.width()).sum();
        Ok(PortPoolView {
            pool,
            available,
            available_count,
            assigned,
        })
    }

    async fn available_ports(
        &self,
        pool: &PortPool,
    ) -> Result<(usize, Vec<PortWindow>), NetworkError> {
        if !host_addresses()?.contains(&pool.listen_address) {
            return Ok((0, Vec::new()));
        }
        let keys: BTreeSet<_> = self.db.networking.claimed().await?.into_iter().collect();
        let mut excluded = pool.reserved.clone();
        let protocol = pool.protocol.as_str();
        for devices in self.incus.all_instance_devices().await? {
            for device in devices.values() {
                if device.get("type").is_none_or(|kind| kind != "proxy")
                    || device.get("bind").is_some_and(|bind| bind != "host")
                {
                    continue;
                }
                if let Some(listen) = device.get("listen")
                    && let Some((address, ports)) = proxy_listener(listen, protocol)
                    && listener_overlaps(address, pool.listen_address)
                {
                    excluded.extend(parse_port_text(ports)?);
                }
            }
        }
        for network in self.incus.networks().await? {
            if !network.managed || !matches!(network.kind.as_str(), "bridge" | "ovn") {
                continue;
            }
            for forward in self.incus.network_forwards(&network.name).await? {
                if forward.listen_address.parse::<IpAddr>().ok() != Some(pool.listen_address) {
                    continue;
                }
                if forward
                    .config
                    .get("target_address")
                    .is_some_and(|target| !target.is_empty())
                {
                    excluded.push(PortWindow {
                        start: 1,
                        end: u16::MAX,
                    });
                }
                for rule in forward.ports {
                    if rule.protocol == protocol {
                        excluded.extend(parse_port_text(&rule.listen_port)?);
                    }
                }
            }
        }
        let mut available: Vec<PortWindow> = Vec::new();
        let mut assigned = 0;
        for range in &pool.ports {
            for port in range.start..=range.end {
                if keys.contains(&port_claim(pool.listen_address, pool.protocol, port)) {
                    assigned += 1;
                    continue;
                }
                if excluded.iter().any(|range| range.contains(port))
                    || !can_bind(pool.listen_address, pool.protocol, port)
                {
                    continue;
                }
                if let Some(last) = available.last_mut()
                    && last.end.checked_add(1) == Some(port)
                {
                    last.end = port;
                } else {
                    available.push(PortWindow {
                        start: port,
                        end: port,
                    });
                }
            }
        }
        Ok((assigned, available))
    }
}

pub(super) fn validate_port(request: &PortInput) -> Result<(), NetworkError> {
    require_name(&request.name, 48)?;
    require_name(&request.interface, 15)?;
    if request.guest_port == 0
        || request.public_port == Some(0)
        || !(1..=256).contains(&request.count)
        || request.guest_port.checked_add(request.count - 1).is_none()
    {
        return Err(NetworkError::invalid(
            "Use nonzero ports and a range of 1–256 ports",
        ));
    }
    Ok(())
}

fn validate_windows(windows: &mut [PortWindow]) -> Result<(), NetworkError> {
    if windows.len() > 128
        || windows
            .iter()
            .any(|range| range.start == 0 || range.end < range.start)
    {
        return Err(NetworkError::invalid("Invalid port ranges"));
    }
    windows.sort_by_key(|range| range.start);
    if windows.windows(2).any(|pair| pair[0].end >= pair[1].start) {
        return Err(NetworkError::invalid("Port ranges must be disjoint"));
    }
    Ok(())
}

fn can_bind(address: IpAddr, protocol: PortProtocol, port: u16) -> bool {
    let socket = SocketAddr::new(address, port);
    match protocol {
        PortProtocol::Tcp => TcpListener::bind(socket).is_ok(),
        PortProtocol::Udp => UdpSocket::bind(socket).is_ok(),
    }
}

fn port_claim(address: IpAddr, protocol: PortProtocol, port: u16) -> String {
    format!("port:{}:{address}:{port}", protocol.as_str())
}

fn socket_range(protocol: &str, address: IpAddr, range: PortWindow) -> String {
    let start = SocketAddr::new(address, range.start);
    if range.start == range.end {
        format!("{protocol}:{start}")
    } else {
        format!("{protocol}:{start}-{}", range.end)
    }
}

fn listener_overlaps(listener: IpAddr, pool: IpAddr) -> bool {
    listener.to_canonical() == pool
        || (listener.is_unspecified() && (listener.is_ipv6() || pool.is_ipv4()))
}

fn proxy_listener<'a>(value: &'a str, protocol: &str) -> Option<(IpAddr, &'a str)> {
    let (kind, address) = value.split_once(':')?;
    if kind != protocol {
        return None;
    }
    let (host, ports) = address.rsplit_once(':')?;
    Some((host.trim_matches(['[', ']']).parse().ok()?, ports))
}

fn parse_port_text(text: &str) -> Result<Vec<PortWindow>, NetworkError> {
    let invalid = || NetworkError::conflict("An existing Incus port rule has an unsupported range");
    text.split(',')
        .map(|range| {
            let (start, end) = range
                .trim()
                .split_once('-')
                .unwrap_or((range.trim(), range.trim()));
            let start: u16 = start.parse().map_err(|_| invalid())?;
            let end: u16 = end.parse().map_err(|_| invalid())?;
            if start == 0 || end < start {
                return Err(invalid());
            }
            Ok(PortWindow { start, end })
        })
        .collect()
}
