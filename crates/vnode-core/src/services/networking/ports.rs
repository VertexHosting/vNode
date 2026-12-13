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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<PortProtocol>,
    #[serde(default = "eth0")]
    pub interface: String,
    pub guest_port: u16,
    pub public_port: Option<u16>,
    pub target_address: Option<IpAddr>,
    #[serde(default = "one")]
    pub count: u16,
}

fn eth0() -> String {
    "eth0".into()
}

fn one() -> u16 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct PortAssignment {
    pub pool: Option<String>,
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
            if item
                .port
                .is_some_and(|port| port.pool.as_deref() == Some(name))
            {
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
        let nic = self
            .entry(
                &logical_key("interface", instance, &request.interface),
                "Managed interface",
            )
            .await?;
        let nic: Assignment = self.applied_assignment(&nic).await?;
        let pool: PortPool = match &request.pool {
            Some(name) => stored(
                &self
                    .entry(&format!("port_pool:{name}"), "Port pool")
                    .await?,
            )?,
            None => self.direct_window(request, &nic.network)?,
        };
        self.owned_bridge(&pool.network).await?;
        if request.protocol.is_some_and(|p| p != pool.protocol) {
            return Err(NetworkError::invalid("Protocol does not match the pool"));
        }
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
        let (_, available) = self.available_ports(&pool, Some(instance)).await?;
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
            pool: request.pool.clone(),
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
        let (assigned, available) = self.available_ports(&pool, None).await?;
        let available_count = available.iter().map(|range| range.width()).sum();
        Ok(PortPoolView {
            pool,
            available,
            available_count,
            assigned,
        })
    }

    // Direct requests use the same availability checks as pools, limited to
    // exactly the requested socket. Never create a persistent port range.
    fn direct_window(&self, request: &PortInput, network: &str) -> Result<PortPool, NetworkError> {
        let start = request
            .public_port
            .ok_or_else(|| NetworkError::invalid("Specify public_port without a pool"))?;
        let protocol = request
            .protocol
            .ok_or_else(|| NetworkError::invalid("Specify protocol without a pool"))?;
        Ok(PortPool {
            name: String::new(),
            network: network.into(),
            listen_address: self.listen_address()?,
            protocol,
            ports: vec![PortWindow { start, end: start }],
            reserved: vec![],
        })
    }

    pub(crate) async fn preflight(
        &self,
        plan: &super::CreateNetworking,
    ) -> Result<(), NetworkError> {
        let mut requested = BTreeSet::new();
        let mut windows: Vec<PortPool> = Vec::new();
        for port in &plan.ports {
            if port.pool.is_some() {
                continue;
            }
            let interface = plan
                .interfaces
                .iter()
                .find(|i| i.name == port.interface)
                .filter(|i| i.ipv4.is_some())
                .ok_or_else(|| {
                    NetworkError::invalid("Direct ports need a managed IPv4 interface")
                })?;
            let pool = self.direct_window(port, &interface.network)?;
            let key = (pool.protocol.as_str(), pool.ports[0].start);
            if !requested.insert(key) {
                return Err(NetworkError::conflict("Duplicate public port and protocol"));
            }
            if let Some(group) = windows
                .iter_mut()
                .find(|g| g.protocol == pool.protocol && g.network == pool.network)
            {
                group.ports.extend(pool.ports);
            } else {
                windows.push(pool);
            }
        }
        for pool in windows {
            self.owned_bridge(&pool.network).await?;
            let (_, available) = self.available_ports(&pool, None).await?;
            if available.iter().map(|r| r.width()).sum::<usize>() != pool.ports.len() {
                return Err(NetworkError::conflict(
                    "Requested public port is reserved or already in use",
                ));
            }
        }
        Ok(())
    }

    // The creation plan is durable before Incus receives the create request.
    // Hold its sockets until the worker installs the individual device claims.
    async fn pending_ports(
        &self,
        pool: &PortPool,
        owner: Option<&str>,
    ) -> Result<Vec<PortWindow>, NetworkError> {
        let mut held = Vec::new();
        for entry in self.db.networking.entries(Some("plan"), None).await? {
            if entry.state != "pending" || entry.instance_id.as_deref() == owner {
                continue;
            }
            let Some(id) = entry.instance_id.as_deref() else {
                continue;
            };
            let plan: super::devices::Plan = stored(&entry)?;
            if !plan
                .configuration
                .ports
                .iter()
                .any(|p| p.pool.is_none() && p.protocol == Some(pool.protocol))
            {
                continue;
            }
            if !self.db.instances.get(id).await?.is_some_and(|i| {
                matches!(
                    i.status,
                    vnode_db::repositories::instances::ProvisioningStatus::Pleccative
                )
            }) {
                continue;
            }
            if self.listen_address()? != pool.listen_address {
                continue;
            }
            for p in plan.configuration.ports {
                if p.pool.is_none()
                    && p.protocol == Some(pool.protocol)
                    && let Some(start) = p.public_port
                {
                    held.push(PortWindow { start, end: start });
                }
            }
        }
        Ok(held)
    }

    async fn available_ports(
        &self,
        pool: &PortPool,
        owner: Option<&str>,
    ) -> Result<(usize, Vec<PortWindow>), NetworkError> {
        if !host_addresses()?.contains(&pool.listen_address) {
            return Ok((0, Vec::new()));
        }
        let keys: BTreeSet<_> = self.db.networking.claimed().await?.into_iter().collect();
        let mut excluded = pool.reserved.clone();
        excluded.extend(self.pending_ports(pool, owner).await?);
        if pool.name.is_empty() {
            for entry in self.db.networking.entries(Some("port_pool"), None).await? {
                let existing: PortPool = stored(&entry)?;
                if existing.listen_address == pool.listen_address
                    && existing.protocol == pool.protocol
                {
                    excluded.extend(existing.ports);
                }
            }
        }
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
    if request.pool.is_none()
        && (request.protocol.is_none() || request.public_port.is_none() || request.count != 1)
    {
        return Err(NetworkError::invalid(
            "Without a pool specify protocol and one explicit public_port",
        ));
    }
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
