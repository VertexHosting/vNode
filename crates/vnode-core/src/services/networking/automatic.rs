use super::{
    AddressPoolInput, BridgeInput, BridgeSettings, CreateNetworking, InterfaceInput, NetworkError,
    NetworkService, addresses,
    bridges::{DnsMode, Family, host_addresses},
    devices::AddressInput,
    require_name,
};
use std::net::{IpAddr, UdpSocket};

impl NetworkService {
    pub(crate) async fn prepare_default(
        &self,
        explicit: bool,
        take_ownership: bool,
    ) -> Result<(), NetworkError> {
        let name = &self.default_bridge;
        if name.is_empty() {
            return Ok(());
        }
        require_name(name, 15)?;
        let existing = self.db.networking.get(&format!("bridge:{name}")).await?;
        if let Some(entry) = existing.as_ref() {
            if entry.state == "pending" {
                self.reconcile_bridge(entry).await?;
            } else if self.should_promote(entry, take_ownership)? {
                let (actual, etag) = self
                    .incus
                    .network(name)
                    .await?
                    .ok_or(NetworkError::NotFound("Incus bridge"))?;
                default_addresses(&actual.config)?;
                self.adopt_bridge(&actual, &etag, explicit, take_ownership, Some(entry))
                    .await?;
            }
        } else if let Some((actual, etag)) = self.incus.network(name).await? {
            default_addresses(&actual.config)?;
            self.adopt_bridge(&actual, &etag, explicit, take_ownership, None)
                .await?;
        } else {
            // Keep DHCP leases separate from static guest allocations.
            for _ in 0..16 {
                let [a, b, ..] = *uuid::Uuid::new_v4().as_bytes();
                let base = b & 240;
                let result = self
                    .create_bridge(BridgeInput {
                        name: name.clone(),
                        settings: BridgeSettings {
                            description: "vNode default network".into(),
                            ipv4: Some(Family {
                                address: format!("10.{a}.{base}.1/20"),
                                nat: true,
                                dhcp: true,
                                dhcp_ranges: vec![format!("10.{a}.{base}.10-10.{a}.{base}.254")],
                            }),
                            ipv6: None,
                            dns_domain: None,
                            dns_mode: DnsMode::Managed,
                            dns_nameservers: vec![],
                            blocked_destinations: vec![],
                        },
                    })
                    .await;
                if matches!(&result,Err(NetworkError::Conflict(reason)) if reason.starts_with("Bridge subnet overlaps"))
                {
                    continue;
                }
                result?;
                break;
            }
        }
        let bridge = self.owned_bridge(name).await?;
        if self
            .db
            .networking
            .get(&format!("ip_pool:{name}"))
            .await?
            .is_none()
        {
            self.add_address_pool(AddressPoolInput {
                name: name.clone(),
                network: name.clone(),
                addresses: default_addresses(&bridge.config)?,
                reserved: vec![],
                public: false,
            })
            .await?;
        }
        Ok(())
    }

    pub(crate) async fn resolve_interfaces(
        &self,
        plan: &mut CreateNetworking,
    ) -> Result<(), NetworkError> {
        if plan.automatic && !plan.interfaces.is_empty() {
            return Err(NetworkError::invalid(
                "Choose automatic or explicit interfaces",
            ));
        }
        if plan.interfaces.is_empty() && (plan.automatic || !plan.ports.is_empty()) {
            if self.default_bridge.is_empty() {
                return Err(NetworkError::conflict("Default networking is disabled"));
            }
            let pool = self
                .db
                .networking
                .get(&format!("ip_pool:{}", self.default_bridge))
                .await?
                .ok_or_else(|| {
                    NetworkError::conflict("Default networking unavailable. Check startup logs")
                })?;
            let pool: addresses::AddressPool = super::stored(&pool)?;
            if pool.network != self.default_bridge {
                return Err(NetworkError::conflict(
                    "The default IP pool belongs to another bridge",
                ));
            }
            self.owned_bridge(&self.default_bridge).await?;
            plan.interfaces.push(InterfaceInput {
                name: "eth0".into(),
                network: self.default_bridge.clone(),
                ipv4: Some(AddressInput {
                    pool: self.default_bridge.clone(),
                    address: None,
                }),
                ipv6: None,
            });
            plan.automatic = false;
        }
        Ok(())
    }

    pub(super) fn listen_address(&self) -> Result<IpAddr, NetworkError> {
        let address = match self.listen {
            Some(ip) => IpAddr::V4(ip),
            None => {
                // UDP connect selects a source via the kernel route table without sending data.
                let socket = UdpSocket::bind("0.0.0.0:0").map_err(NetworkError::HostAddresses)?;
                socket
                    .connect("1.1.1.1:80")
                    .map_err(NetworkError::HostAddresses)?;
                socket
                    .local_addr()
                    .map_err(NetworkError::HostAddresses)?
                    .ip()
            }
        };
        if !addresses::unicast(address) || !host_addresses()?.contains(&address) {
            return Err(NetworkError::conflict(
                "Set VNODE_PORT_LISTEN_ADDRESS to a local unicast IPv4 address",
            ));
        }
        Ok(address)
    }
}

// Reserve only the largest contiguous range outside DHCP and the gateway.
fn default_addresses(
    config: &std::collections::BTreeMap<String, String>,
) -> Result<Vec<String>, NetworkError> {
    let subnet = config
        .get("ipv4.address")
        .and_then(|v| v.parse::<ipnet::Ipv4Net>().ok())
        .filter(|n| n.network().is_private() && n.broadcast().is_private() && n.prefix_len() <= 30)
        .ok_or_else(|| NetworkError::conflict("Default bridge needs a private IPv4 subnet"))?;
    if config.get("ipv4.nat").is_none_or(|v| v != "true")
        || config.get("ipv4.dhcp").is_some_and(|v| v != "true")
    {
        return Err(NetworkError::conflict(
            "Default bridge requires IPv4 NAT and DHCP",
        ));
    }
    let ranges = config
        .get("ipv4.dhcp.ranges")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            NetworkError::conflict("Set explicit DHCP ranges leaving space for static reservations")
        })?;
    // Preserve the original vNode /20 layout across database resets.
    let [a, b, c, _] = subnet.network().octets();
    if subnet.prefix_len() == 20
        && subnet.addr().octets()[3] == 1
        && ranges == &format!("{a}.{b}.{c}.10-{a}.{b}.{c}.254")
    {
        return Ok(vec![format!("{a}.{b}.{}.0-{a}.{b}.{}.254", c + 1, c + 15)]);
    }
    let gateway = u32::from(subnet.addr());
    let mut excluded = vec![(gateway, gateway)];
    for text in ranges.split(',') {
        let r = addresses::IpRange::parse_dhcp(text)?;
        match (r.first, r.last) {
            (IpAddr::V4(a), IpAddr::V4(b)) if subnet.contains(&a) && subnet.contains(&b) => {
                excluded.push((a.into(), b.into()))
            }
            _ => return Err(NetworkError::conflict("Invalid bridge DHCP range")),
        }
    }
    let end = u32::from(subnet.broadcast());
    excluded.push((end, end));
    excluded.sort_unstable();
    let mut cursor = u32::from(subnet.network()) + 1;
    let mut best = None;
    for (a, b) in excluded {
        if a > cursor && best.is_none_or(|(lo, hi)| a - cursor > hi - lo) {
            best = Some((cursor, a));
        }
        cursor = cursor.max(b + 1);
    }
    let (a, b) = best.ok_or_else(|| NetworkError::conflict("No static addresses outside DHCP"))?;
    Ok(vec![format!(
        "{}-{}",
        std::net::Ipv4Addr::from(a),
        std::net::Ipv4Addr::from(b - 1)
    )])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn default_pool_excludes_gateway_and_all_dhcp_ranges() {
        let mut config = BTreeMap::from([
            ("ipv4.address".into(), "10.189.112.1/20".into()),
            ("ipv4.nat".into(), "true".into()),
            (
                "ipv4.dhcp.ranges".into(),
                "10.189.112.10-10.189.112.254".into(),
            ),
        ]);
        assert_eq!(
            default_addresses(&config).unwrap(),
            ["10.189.113.0-10.189.127.254"]
        );
        config.insert("ipv4.address".into(), "192.168.9.100/24".into());
        config.insert(
            "ipv4.dhcp.ranges".into(),
            "192.168.9.150-192.168.9.254,192.168.9.1-192.168.9.80".into(),
        );
        assert_eq!(
            default_addresses(&config).unwrap(),
            ["192.168.9.101-192.168.9.149"]
        );
        config.insert(
            "ipv4.dhcp.ranges".into(),
            "192.168.9.1-192.168.9.254".into(),
        );
        assert!(default_addresses(&config).is_err());
        config.remove("ipv4.dhcp.ranges");
        assert!(default_addresses(&config).is_err());
    }
}
