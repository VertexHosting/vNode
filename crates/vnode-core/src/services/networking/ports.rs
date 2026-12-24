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

    fn append(windows: &mut Vec<Self>, number: u16) {
        if let Some(last) = windows.last_mut()
            && last.end.checked_add(1) == Some(number)
        {
            last.end = number;
        } else {
            windows.push(Self {
                start: number,
                end: number,
            });
        }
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

impl PortPoolInput {
    fn contains(&self, port: u16) -> bool {
        self.ports.iter().any(|range| range.contains(port))
    }

    fn covers(&self, address: IpAddr, protocol: PortProtocol, number: u16) -> bool {
        self.listen_address == address && self.protocol == protocol && self.contains(number)
    }

    fn check_assigned_range(&self, public: PortWindow) -> Result<(), NetworkError> {
        // Adjacent ranges can serve one forward. Check every port, including the middle.
        for number in public.start..=public.end {
            if !self.contains(number) {
                return Err(NetworkError::conflict(format!(
                    "Assigned port {number} must stay in the pool"
                )));
            }
            if self.reserved.iter().any(|range| range.contains(number)) {
                return Err(NetworkError::conflict(format!(
                    "Assigned port {number} cannot be reserved"
                )));
            }
        }
        Ok(())
    }
}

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

impl PortInput {
    fn requested_range(&self) -> Result<Option<PortWindow>, NetworkError> {
        let Some(start) = self.public_port else {
            return Ok(None);
        };
        let end = start
            .checked_add(self.count.saturating_sub(1))
            .ok_or_else(|| NetworkError::invalid("Public port range exceeds 65535"))?;
        Ok(Some(PortWindow { start, end }))
    }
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
    assigned_ports: Vec<PortWindow>,
}

#[derive(Default)]
struct PortAvailability {
    available: Vec<PortWindow>,
    assigned: Vec<PortWindow>,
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
        let key = format!("port_pool:{}", pool.name);
        let current = if replace {
            Some(stored(&self.entry(&key, "Port pool").await?)?)
        } else {
            None
        };
        self.check_port_pool_change(current.as_ref(), Some(&pool))
            .await?;

        let view = self.port_pool_view(pool.clone()).await?;
        if replace {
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
        self.check_port_pool_change(Some(&stored(&entry)?), None)
            .await?;
        self.db.networking.delete(&entry.id).await?;
        Ok(())
    }

    // Creation has no current pool, deletion has no replacement. The caller holds the
    // networking lock until the pool write completes, just like assignment and release.
    async fn check_port_pool_change(
        &self,
        current: Option<&PortPool>,
        replacement: Option<&PortPool>,
    ) -> Result<(), NetworkError> {
        let name = current.map(|pool| pool.name.as_str());
        let mut in_use = false;
        for entry in self.db.networking.entries(Some("port"), None).await? {
            let assignment: Assignment = stored(&entry)?;
            let Some(port) = assignment.port else {
                continue;
            };
            if port.pool.is_none() {
                // A direct allocation always claims one port outside named pools.
                if let Some(pool) = replacement
                    && pool.covers(port.listen_address, port.protocol, port.public.start)
                    && !current.is_some_and(|old| {
                        old.covers(port.listen_address, port.protocol, port.public.start)
                    })
                {
                    return Err(NetworkError::conflict(format!(
                        "Port {} already has a direct allocation",
                        port.public.start
                    )));
                }
                continue;
            }
            if port.pool.as_deref() == name {
                in_use = true;
                if let Some(pool) = replacement {
                    pool.check_assigned_range(port.public)?;
                }
            }
        }

        // A creation plan can pin a port before its proxy device exists.
        for request in self.pending_port_requests(None).await? {
            if request.pool.is_none() {
                if let Some(pool) = replacement
                    && request.protocol == Some(pool.protocol)
                    && let Some(number) = request.public_port
                    && pool.contains(number)
                    && self.listen_address()? == pool.listen_address
                {
                    return Err(NetworkError::conflict(format!(
                        "Port {number} is pending a direct allocation"
                    )));
                }
                continue;
            }
            if request.pool.as_deref() == name {
                in_use = true;
                if let Some(pool) = replacement
                    && let Some(public) = request.requested_range()?
                {
                    pool.check_assigned_range(public)?;
                }
            }
        }

        if let Some(current) = current
            && in_use
        {
            let Some(pool) = replacement else {
                return Err(NetworkError::conflict(
                    "Release the pool's port allocations first",
                ));
            };
            if pool.network != current.network
                || pool.listen_address != current.listen_address
                || pool.protocol != current.protocol
            {
                return Err(NetworkError::conflict(
                    "Keep the bridge, listen address and protocol while the pool has assignments",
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
        let available = self
            .port_availability(&pool, Some(instance))
            .await?
            .available;
        let width = request.count - 1;
        let start = if let Some(PortWindow { start, end }) = request.requested_range()? {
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
        let PortAvailability {
            available,
            assigned: assigned_ports,
        } = self.port_availability(&pool, None).await?;
        let assigned = assigned_ports.iter().map(|range| range.width()).sum();
        let available_count = available.iter().map(|range| range.width()).sum();
        Ok(PortPoolView {
            pool,
            available,
            available_count,
            assigned,
            assigned_ports,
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
        let mut pinned = BTreeSet::new();
        for port in &plan.ports {
            if let Some(name) = &port.pool {
                if let Some(range) = port.requested_range()? {
                    for number in range.start..=range.end {
                        if !pinned.insert((name.as_str(), number)) {
                            return Err(NetworkError::conflict("Duplicate port in the same pool"));
                        }
                    }
                }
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
        if !pinned.is_empty() {
            for request in self.pending_port_requests(None).await? {
                if let Some(name) = &request.pool
                    && let Some(range) = request.requested_range()?
                    && (range.start..=range.end).any(|n| pinned.contains(&(name.as_str(), n)))
                {
                    return Err(NetworkError::conflict(
                        "A requested port is pending allocation",
                    ));
                }
            }
        }
        for pool in windows {
            self.owned_bridge(&pool.network).await?;
            let available = self.port_availability(&pool, None).await?.available;
            if available.iter().map(|r| r.width()).sum::<usize>() != pool.ports.len() {
                return Err(NetworkError::conflict(
                    "Requested public port is reserved or already in use",
                ));
            }
        }
        Ok(())
    }

    // A plan stays in the database after provisioning. Only active plans hold ports.
    async fn pending_port_requests(
        &self,
        owner: Option<&str>,
    ) -> Result<Vec<PortInput>, NetworkError> {
        let mut requests = Vec::new();
        for entry in self.db.networking.entries(Some("plan"), None).await? {
            if entry.state != "pending" || entry.instance_id.as_deref() == owner {
                continue;
            }
            let Some(id) = entry.instance_id.as_deref() else {
                continue;
            };
            let plan: super::devices::Plan = stored(&entry)?;
            if plan.configuration.ports.is_empty() {
                continue;
            }
            if self.db.instances.get(id).await?.is_some_and(|i| {
                matches!(
                    i.status,
                    vnode_db::repositories::instances::ProvisioningStatus::Pleccative
                )
            }) {
                requests.extend(plan.configuration.ports);
            }
        }
        Ok(requests)
    }

    async fn port_availability(
        &self,
        pool: &PortPool,
        owner: Option<&str>,
    ) -> Result<PortAvailability, NetworkError> {
        let keys: BTreeSet<_> = self.db.networking.claimed().await?.into_iter().collect();
        let mut ports = PortAvailability::default();
        // Losing the host address makes the pool unavailable, but does not free assignments.
        let local = host_addresses()?.contains(&pool.listen_address);
        let excluded = if local {
            self.excluded_ports(pool, owner).await?
        } else {
            Vec::new()
        };
        for range in &pool.ports {
            for number in range.start..=range.end {
                if keys.contains(&port_claim(pool.listen_address, pool.protocol, number)) {
                    PortWindow::append(&mut ports.assigned, number);
                } else if local
                    && !excluded.iter().any(|range| range.contains(number))
                    && can_bind(pool.listen_address, pool.protocol, number)
                {
                    PortWindow::append(&mut ports.available, number);
                }
            }
        }
        Ok(ports)
    }

    async fn excluded_ports(
        &self,
        pool: &PortPool,
        owner: Option<&str>,
    ) -> Result<Vec<PortWindow>, NetworkError> {
        let mut excluded = pool.reserved.clone();
        let mut pending = Vec::new();
        for request in self.pending_port_requests(owner).await? {
            if let Some(name) = &request.pool {
                if name == &pool.name
                    && let Some(range) = request.requested_range()?
                {
                    excluded.push(range);
                }
            } else if request.protocol == Some(pool.protocol)
                && let Some(range) = request.requested_range()?
            {
                pending.push(range);
            }
        }
        if !pending.is_empty() && self.listen_address()? == pool.listen_address {
            excluded.extend(pending);
        }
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
        Ok(excluded)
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
