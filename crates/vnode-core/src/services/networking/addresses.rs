use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use vnode_incus::network::Network;

use super::bridges::host_addresses;
use super::{NetworkError, NetworkService, require_name, stored};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddressPoolInput {
    pub name: String,
    pub network: String,
    pub addresses: Vec<String>,
    #[serde(default)]
    pub reserved: Vec<String>,
    #[serde(default)]
    pub public: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct AddressPool {
    pub name: String,
    pub network: String,
    pub addresses: Vec<IpRange>,
    pub reserved: Vec<IpRange>,
    pub public: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct IpRange {
    pub first: IpAddr,
    pub last: IpAddr,
}

#[derive(Serialize)]
pub struct AddressPoolView {
    #[serde(flatten)]
    pool: AddressPool,
    available: String,
    assigned: usize,
}

impl IpRange {
    pub fn parse_dhcp(text: &str) -> Result<Self, NetworkError> {
        let (first, last) = text
            .split_once('-')
            .ok_or_else(|| NetworkError::invalid("Use FIRST-LAST for DHCP ranges"))?;
        Self::new(parse_ip(first.trim())?, parse_ip(last.trim())?)
    }

    fn parse(text: &str) -> Result<Self, NetworkError> {
        if let Ok(net) = text.parse::<IpNet>() {
            Self::new(net.network(), net.broadcast())
        } else if text.contains('-') {
            Self::parse_dhcp(text)
        } else {
            let address = parse_ip(text)?;
            Self::new(address, address)
        }
    }

    fn new(first: IpAddr, last: IpAddr) -> Result<Self, NetworkError> {
        if first.is_ipv4() != last.is_ipv4() || number(first) > number(last) {
            return Err(NetworkError::invalid("Invalid address range"));
        }
        Ok(Self { first, last })
    }

    pub fn contains(&self, address: IpAddr) -> bool {
        self.first.is_ipv4() == address.is_ipv4()
            && number(self.first) <= number(address)
            && number(address) <= number(self.last)
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.contains(other.first) || other.contains(self.first)
    }

    fn interval(&self) -> (u128, u128) {
        (number(self.first), number(self.last))
    }
}

impl AddressPool {
    fn family(&self) -> bool {
        self.addresses[0].first.is_ipv4()
    }

    fn contains(&self, address: IpAddr) -> bool {
        self.addresses.iter().any(|range| range.contains(address))
    }

    fn validate_network(&self, network: &Network) -> Result<IpNet, NetworkError> {
        let prefix = if self.family() { "ipv4" } else { "ipv6" };
        let subnet: IpNet = network
            .config
            .get(&format!("{prefix}.address"))
            .and_then(|address| address.parse().ok())
            .ok_or_else(|| {
                NetworkError::invalid("The bridge has no subnet for this address family")
            })?;
        if self
            .addresses
            .iter()
            .any(|range| !subnet.contains(&range.first) || !subnet.contains(&range.last))
        {
            return Err(NetworkError::invalid(
                "Address pool must be contained in the bridge subnet",
            ));
        }
        if self.public
            && network
                .config
                .get(&format!("{prefix}.nat"))
                .is_none_or(|value| value != "false")
        {
            return Err(NetworkError::invalid(
                "Public pools require NAT disabled for their address family",
            ));
        }
        if network
            .config
            .get(&format!("{prefix}.dhcp"))
            .is_none_or(|value| value == "true")
        {
            let ranges = network.config.get(&format!("{prefix}.dhcp.ranges")).filter(|value| !value.is_empty())
                .ok_or_else(|| NetworkError::invalid("Set explicit DHCP ranges disjoint from IP pools, or disable DHCP and configure guest addresses manually"))?;
            if !self.family()
                && network
                    .config
                    .get("ipv6.dhcp.stateful")
                    .is_none_or(|value| value != "true")
            {
                return Err(NetworkError::invalid(
                    "IPv6 DHCP must be stateful when a static pool is registered",
                ));
            }
            for dynamic in ranges.split(',').map(IpRange::parse_dhcp) {
                let dynamic = dynamic?;
                if self.addresses.iter().any(|range| range.overlaps(&dynamic)) {
                    return Err(NetworkError::invalid(
                        "The pool overlaps the bridge DHCP ranges",
                    ));
                }
            }
        }
        Ok(subnet)
    }

    fn free_intervals(&self, subnet: IpNet, busy: &BTreeSet<IpAddr>) -> Vec<(u128, u128)> {
        let mut excluded: Vec<_> = self.reserved.iter().map(IpRange::interval).collect();
        excluded.extend(
            busy.iter()
                .filter(|address| address.is_ipv4() == self.family())
                .map(|address| (number(*address), number(*address))),
        );
        for address in [
            Some(subnet.addr()),
            Some(subnet.network()),
            self.family().then_some(subnet.broadcast()),
        ]
        .into_iter()
        .flatten()
        {
            excluded.push((number(address), number(address)));
        }
        excluded.sort_unstable();
        let mut free = Vec::new();
        for range in &self.addresses {
            let (mut cursor, end) = range.interval();
            let mut covered = false;
            for &(start, stop) in &excluded {
                if stop < cursor {
                    continue;
                }
                if start > end {
                    break;
                }
                if start > cursor {
                    free.push((cursor, start - 1));
                }
                if stop >= end {
                    covered = true;
                    break;
                }
                cursor = stop + 1;
            }
            if !covered {
                free.push((cursor, end));
            }
        }
        free
    }
}

impl NetworkService {
    pub async fn add_address_pool(
        &self,
        input: AddressPoolInput,
    ) -> Result<AddressPoolView, NetworkError> {
        self.set_address_pool(input, false).await
    }

    pub async fn update_address_pool(
        &self,
        name: &str,
        input: AddressPoolInput,
    ) -> Result<AddressPoolView, NetworkError> {
        if input.name != name {
            return Err(NetworkError::invalid("The IP pool name cannot change"));
        }
        self.set_address_pool(input, true).await
    }

    async fn set_address_pool(
        &self,
        input: AddressPoolInput,
        replace: bool,
    ) -> Result<AddressPoolView, NetworkError> {
        require_name(&input.name, 48)?;
        let _guard = self.guard().await;
        let bridge = self.owned_bridge(&input.network).await?;
        if input.addresses.is_empty() || input.addresses.len() > 128 || input.reserved.len() > 128 {
            return Err(NetworkError::invalid(
                "Provide 1–128 address ranges and at most 128 reserved ranges",
            ));
        }
        let mut addresses = input
            .addresses
            .iter()
            .map(|value| IpRange::parse(value))
            .collect::<Result<Vec<_>, _>>()?;
        addresses.sort_by_key(|range| range.first);
        let family = addresses[0].first.is_ipv4();
        if addresses.iter().any(|range| {
            range.first.is_ipv4() != family || !unicast(range.first) || !unicast(range.last)
        }) || addresses.windows(2).any(|pair| pair[0].overlaps(&pair[1]))
        {
            return Err(NetworkError::invalid(
                "Use disjoint unicast ranges with a single address family",
            ));
        }
        let reserved = input
            .reserved
            .iter()
            .map(|value| IpRange::parse(value))
            .collect::<Result<Vec<_>, _>>()?;
        if reserved.iter().any(|reservation| {
            !addresses
                .iter()
                .any(|range| range.contains(reservation.first) && range.contains(reservation.last))
        }) {
            return Err(NetworkError::invalid(
                "Reserved addresses must be inside an address range",
            ));
        }
        let pool = AddressPool {
            name: input.name,
            network: input.network,
            addresses,
            reserved,
            public: input.public,
        };
        pool.validate_network(&bridge)?;
        for entry in self.db.networking.entries(Some("ip_pool"), None).await? {
            let other: AddressPool = stored(&entry)?;
            if replace && pool.name == other.name {
                continue;
            }
            if pool
                .addresses
                .iter()
                .any(|range| other.addresses.iter().any(|old| range.overlaps(old)))
            {
                return Err(NetworkError::conflict(
                    "Address ranges overlap a registered pool",
                ));
            }
        }
        let view = self.address_pool_view(pool.clone(), &bridge).await?;
        let key = format!("ip_pool:{}", pool.name);
        if replace {
            self.entry(&key, "IP pool").await?;
            self.require_address_pool_unused(&pool.name).await?;
            self.db
                .networking
                .update(&key, "applied", Some(&serde_json::to_string(&pool)?))
                .await?;
        } else {
            self.insert(key, "ip_pool", None, "applied", &pool, &[])
                .await?;
        }
        Ok(view)
    }

    pub async fn address_pools(&self) -> Result<Vec<AddressPoolView>, NetworkError> {
        let _guard = self.guard().await;
        let mut pools = Vec::new();
        for entry in self.db.networking.entries(Some("ip_pool"), None).await? {
            let pool: AddressPool = stored(&entry)?;
            let bridge = self.owned_bridge(&pool.network).await?;
            pools.push(self.address_pool_view(pool, &bridge).await?);
        }
        Ok(pools)
    }

    pub async fn address_pool(&self, name: &str) -> Result<AddressPoolView, NetworkError> {
        let _guard = self.guard().await;
        let entry = self.entry(&format!("ip_pool:{name}"), "IP pool").await?;
        let pool: AddressPool = stored(&entry)?;
        let bridge = self.owned_bridge(&pool.network).await?;
        self.address_pool_view(pool, &bridge).await
    }

    pub async fn delete_address_pool(&self, name: &str) -> Result<(), NetworkError> {
        let _guard = self.guard().await;
        let entry = self.entry(&format!("ip_pool:{name}"), "IP pool").await?;
        self.require_address_pool_unused(name).await?;
        self.db.networking.delete(&entry.id).await?;
        Ok(())
    }

    async fn require_address_pool_unused(&self, name: &str) -> Result<(), NetworkError> {
        for interface in self.db.networking.entries(Some("interface"), None).await? {
            let item: super::devices::Assignment = stored(&interface)?;
            if item.addresses.iter().any(|address| address.pool == name) {
                return Err(NetworkError::conflict(
                    "Release the pool's IP allocations first",
                ));
            }
        }
        Ok(())
    }

    async fn address_pool_view(
        &self,
        pool: AddressPool,
        bridge: &Network,
    ) -> Result<AddressPoolView, NetworkError> {
        let subnet = pool.validate_network(bridge)?;
        let (assigned, busy) = self.unavailable_addresses(bridge).await?;
        let available: u128 = pool
            .free_intervals(subnet, &busy)
            .into_iter()
            .fold(0_u128, |sum, (start, end)| {
                sum.saturating_add((end - start).saturating_add(1))
            });
        let assigned = assigned
            .iter()
            .filter(|address| pool.contains(**address))
            .count();
        Ok(AddressPoolView {
            pool,
            available: available.to_string(),
            assigned,
        })
    }

    pub(super) async fn choose_address(
        &self,
        name: &str,
        bridge: &Network,
        ipv4: bool,
        requested: Option<IpAddr>,
    ) -> Result<IpAddr, NetworkError> {
        let entry = self.entry(&format!("ip_pool:{name}"), "IP pool").await?;
        let pool: AddressPool = stored(&entry)?;
        if pool.network != bridge.name || pool.family() != ipv4 {
            return Err(NetworkError::invalid(
                "The IP pool must match the interface network and family",
            ));
        }
        let subnet = pool.validate_network(bridge)?;
        let (_, busy) = self.unavailable_addresses(bridge).await?;
        let free = pool.free_intervals(subnet, &busy);
        if let Some(address) = requested {
            if !pool.contains(address) {
                return Err(NetworkError::invalid("Requested IP is outside the pool"));
            }
            if !free
                .iter()
                .any(|(start, end)| (*start..=*end).contains(&number(address)))
            {
                return Err(NetworkError::conflict(
                    "The requested IP address is reserved or unavailable",
                ));
            }
            return Ok(address);
        }
        free.first()
            .map(|(start, _)| from_number(*start, ipv4))
            .ok_or(NetworkError::Exhausted)
    }

    async fn unavailable_addresses(
        &self,
        bridge: &Network,
    ) -> Result<(BTreeSet<IpAddr>, BTreeSet<IpAddr>), NetworkError> {
        let assigned: BTreeSet<IpAddr> = self
            .db
            .networking
            .claimed()
            .await?
            .iter()
            .filter_map(|claim| claim.strip_prefix("ip:")?.parse().ok())
            .collect();
        let mut busy = assigned.clone();
        busy.extend(host_addresses()?);
        if ["ipv4", "ipv6"].iter().any(|family| {
            bridge
                .config
                .get(&format!("{family}.address"))
                .is_some_and(|value| value != "none")
                && bridge
                    .config
                    .get(&format!("{family}.dhcp"))
                    .is_none_or(|value| value == "true")
        }) {
            busy.extend(
                self.incus
                    .network_leases(&bridge.name)
                    .await?
                    .iter()
                    .filter_map(|lease| lease.address.parse::<IpAddr>().ok()),
            );
        }
        for devices in self.incus.all_instance_devices().await? {
            for device in devices.values() {
                for key in ["ipv4.address", "ipv6.address"] {
                    if let Some(value) = device.get(key) {
                        busy.extend(
                            value
                                .split(',')
                                .filter_map(|address| address.trim().parse::<IpAddr>().ok()),
                        );
                    }
                }
            }
        }
        Ok((assigned, busy))
    }
}

fn parse_ip(text: &str) -> Result<IpAddr, NetworkError> {
    text.parse()
        .map_err(|_| NetworkError::invalid("Invalid IP address"))
}

pub(super) fn unicast(address: IpAddr) -> bool {
    !address.is_unspecified()
        && !address.is_multicast()
        && !address.is_loopback()
        && address.to_canonical() == address
        && match address {
            IpAddr::V4(address) => !address.is_broadcast() && !address.is_link_local(),
            IpAddr::V6(address) => !address.is_unicast_link_local(),
        }
}

fn number(address: IpAddr) -> u128 {
    match address {
        IpAddr::V4(address) => u32::from(address).into(),
        IpAddr::V6(address) => address.into(),
    }
}

fn from_number(address: u128, ipv4: bool) -> IpAddr {
    if ipv4 {
        Ipv4Addr::from(address as u32).into()
    } else {
        Ipv6Addr::from(address).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv6_large_pool_skips_entire_reserved_prefixes() {
        let pool = AddressPool {
            name: "v6".into(),
            network: "test".into(),
            addresses: vec![IpRange::parse("2001:db8:20::/64").unwrap()],
            reserved: vec![IpRange::parse("2001:db8:20::/65").unwrap()],
            public: true,
        };
        let free = pool.free_intervals(
            "2001:db8:20::1/64".parse().unwrap(),
            &["2001:db8:20:0:8000::".parse().unwrap()].into(),
        );
        assert_eq!(free.len(), 1);
        assert_eq!(
            from_number(free[0].0, false).to_string(),
            "2001:db8:20:0:8000::1"
        );
        assert_eq!(free[0].1 - free[0].0 + 1, (1_u128 << 63) - 1);
    }

    #[test]
    fn ipv4_excludes_subnet_gateway_broadcast_and_busy_addresses() {
        let pool = AddressPool {
            name: "v4".into(),
            network: "test".into(),
            addresses: vec![IpRange::parse("10.55.0.0/29").unwrap()],
            reserved: vec![IpRange::parse("10.55.0.2-10.55.0.3").unwrap()],
            public: false,
        };
        let free = pool.free_intervals(
            "10.55.0.1/29".parse().unwrap(),
            &["10.55.0.5".parse().unwrap()].into(),
        );
        let strings: Vec<_> = free
            .into_iter()
            .map(|(start, end)| {
                (
                    from_number(start, true).to_string(),
                    from_number(end, true).to_string(),
                )
            })
            .collect();
        assert_eq!(
            strings,
            [
                ("10.55.0.4".into(), "10.55.0.4".into()),
                ("10.55.0.6".into(), "10.55.0.6".into())
            ]
        );
    }
}
