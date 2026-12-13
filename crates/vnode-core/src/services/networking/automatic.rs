use super::{
    AddressPoolInput, BridgeInput, BridgeSettings, CreateNetworking, InterfaceInput, NetworkError,
    NetworkService, addresses,
    bridges::{DnsMode, Family, host_addresses},
    devices::AddressInput,
    require_name,
};
use std::net::{IpAddr, UdpSocket};

impl NetworkService {
    pub(crate) async fn prepare_default(&self) -> Result<(), NetworkError> {
        let name = &self.default_bridge;
        if name.is_empty() {
            return Ok(());
        }
        require_name(name, 15)?;
        if let Some(entry) = self.db.networking.get(&format!("bridge:{name}")).await? {
            if entry.state == "pending" {
                self.reconcile_bridge(&entry).await?;
            }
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
            let subnet = bridge
                .config
                .get("ipv4.address")
                .and_then(|v| v.parse::<ipnet::Ipv4Net>().ok())
                .filter(|net| net.prefix_len() == 20 && net.addr().is_private())
                .ok_or_else(|| NetworkError::conflict("Default bridge needs a private IPv4 /20"))?;
            let [a, b, c, _] = subnet.network().octets();
            self.add_address_pool(AddressPoolInput {
                name: name.clone(),
                network: name.clone(),
                addresses: vec![format!("{a}.{b}.{}.0-{a}.{b}.{}.254", c + 1, c + 15)],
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
