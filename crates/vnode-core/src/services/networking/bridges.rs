use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use vnode_db::repositories::networking::Entry;
use vnode_incus::network::Network;

use super::addresses::{AddressPool, IpRange};
use super::ports::PortPool;
use super::{NetworkError, NetworkService, require_name, stored};

const BASE_BLOCKS: [&str; 9] = [
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "100.64.0.0/10",
    "::1/128",
    "fc00::/7",
    "fe80::/10",
];
const OWNER: &str = "user.vnode.network";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeInput {
    pub name: String,
    #[serde(flatten)]
    pub settings: BridgeSettings,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BridgeSettings {
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_ipv4")]
    pub ipv4: Option<Family>,
    pub ipv6: Option<Family>,
    pub dns_domain: Option<String>,
    #[serde(default)]
    pub dns_mode: DnsMode,
    #[serde(default)]
    pub dns_nameservers: Vec<IpAddr>,
    #[serde(default)]
    pub blocked_destinations: Vec<IpNet>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DnsMode {
    #[default]
    Managed,
    Dynamic,
    None,
}

impl DnsMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::Dynamic => "dynamic",
            Self::None => "none",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Family {
    pub address: String,
    #[serde(default = "enabled")]
    pub nat: bool,
    #[serde(default = "enabled")]
    pub dhcp: bool,
    #[serde(default)]
    pub dhcp_ranges: Vec<String>,
}

fn enabled() -> bool {
    true
}

fn default_ipv4() -> Option<Family> {
    Some(Family {
        address: "auto".into(),
        nat: true,
        dhcp: true,
        dhcp_ranges: Vec::new(),
    })
}

#[derive(Serialize)]
pub struct BridgeView {
    pub name: String,
    pub owned: bool,
    pub state: String,
    pub network: Option<Network>,
}

#[derive(Serialize, Deserialize)]
struct Bridge {
    #[serde(default)]
    adopted: bool,
    name: String,
    marker: String,
    acl: String,
    blocked: String,
    #[serde(default)]
    blocked_destinations: Vec<IpNet>,
    description: String,
    config: BTreeMap<String, String>,
}

impl NetworkService {
    pub async fn bridges(&self) -> Result<Vec<BridgeView>, NetworkError> {
        let _guard = self.guard().await;
        let mut actual: BTreeMap<_, _> = self
            .incus
            .networks()
            .await?
            .into_iter()
            .map(|network| (network.name.clone(), network))
            .collect();
        let mut views = Vec::new();
        for entry in self.db.networking.entries(Some("bridge"), None).await? {
            let desired: Bridge = stored(&entry)?;
            views.push(bridge_view(&entry, &desired, actual.remove(&desired.name)));
        }
        views.extend(actual.into_iter().map(|(name, network)| BridgeView {
            name,
            owned: false,
            state: "external".into(),
            network: Some(network),
        }));
        views.sort_by(|first, second| first.name.cmp(&second.name));
        Ok(views)
    }

    pub async fn bridge(&self, name: &str) -> Result<BridgeView, NetworkError> {
        let actual = self.incus.network(name).await?.map(|(network, _)| network);
        if let Some(entry) = self.db.networking.get(&format!("bridge:{name}")).await? {
            return Ok(bridge_view(&entry, &stored(&entry)?, actual));
        }
        if actual.is_none() {
            return Err(NetworkError::NotFound("Network"));
        }
        Ok(BridgeView {
            name: name.into(),
            owned: false,
            state: "external".into(),
            network: actual,
        })
    }

    pub async fn create_bridge(&self, input: BridgeInput) -> Result<BridgeView, NetworkError> {
        require_name(&input.name, 15)?;
        let _guard = self.guard().await;
        if self.incus.network(&input.name).await?.is_some() {
            return Err(NetworkError::conflict("The bridge name is already in use"));
        }
        let marker = uuid::Uuid::new_v4().simple().to_string();
        let mut bridge = configured(input.name, marker, &input.settings)?;
        if let Some(mtu) = self.target_mtu().await {
            bridge.config.insert("bridge.mtu".into(), mtu.to_string());
        }
        self.check_subnet_overlap(&bridge).await?;
        let entry = self
            .insert(
                format!("bridge:{}", bridge.name),
                "bridge",
                None,
                "pending",
                &bridge,
                &[],
            )
            .await?;
        self.reconcile_bridge(&entry).await?;
        self.bridge(&bridge.name).await
    }

    pub(super) fn should_promote(&self, entry: &Entry, take: bool) -> Result<bool, NetworkError> {
        let old: Bridge = stored(entry)?;
        Ok(old.adopted && entry.state != "releasing" && (!old.marker.is_empty() || take))
    }

    pub(super) async fn adopt_bridge(
        &self,
        actual: &Network,
        etag: &str,
        explicit: bool,
        take: bool,
        previous: Option<&Entry>,
    ) -> Result<(), NetworkError> {
        let marker = actual.config.get(OWNER).cloned().unwrap_or_default();
        let mut desired = Bridge {
            adopted: true,
            name: actual.name.clone(),
            description: actual.description.clone(),
            acl: format!("vnode-{marker}"),
            marker,
            blocked: String::new(),
            blocked_destinations: vec![],
            config: actual.config.clone(),
        };
        if !desired.owns(actual) {
            return Err(NetworkError::conflict(
                "Expected a native, managed Incus bridge without external interfaces",
            ));
        }
        self.check_subnet_overlap(&desired).await?;
        if let Some(entry) = previous {
            let old: Bridge = stored(entry)?;
            if !(old.owns(actual) || old.marker.is_empty() && take && !desired.marker.is_empty()) {
                return Err(NetworkError::conflict(
                    "Adopted bridge configuration changed. Review it before taking ownership",
                ));
            }
        }
        if desired.marker.is_empty() {
            if take {
                self.claim_bridge(&mut desired, etag).await?;
            } else if !explicit {
                return Err(NetworkError::conflict(
                    "Unmarked bridge. Set VNODE_DEFAULT_BRIDGE explicitly to use its existing security policy",
                ));
            } else {
                tracing::warn!(bridge=%actual.name,"Using administrator-managed bridge security policy");
            }
        } else {
            if uuid::Uuid::parse_str(&desired.marker).is_err() {
                return Err(NetworkError::conflict("Invalid vNode ownership marker"));
            }
            let acl = self
                .incus
                .acl(&desired.acl)
                .await?
                .ok_or_else(|| NetworkError::conflict("Missing vNode ACL"))?;
            desired.blocked = acl["egress"][0]["destination"]
                .as_str()
                .unwrap_or_default()
                .into();
            let blocked: BTreeSet<_> = desired.blocked.split(',').collect();
            if !BASE_BLOCKS.iter().all(|cidr| blocked.contains(cidr))
                || !self.check_acl(&desired).await?
            {
                return Err(NetworkError::conflict(
                    "Existing vNode bridge ACL is incompatible",
                ));
            }
        }
        desired.adopted = desired.marker.is_empty();
        if let Some(entry) = previous {
            self.db
                .networking
                .update(
                    &entry.id,
                    "applied",
                    Some(&serde_json::to_string(&desired)?),
                )
                .await?;
            return Ok(());
        }
        self.insert(
            format!("bridge:{}", actual.name),
            "bridge",
            None,
            "applied",
            &desired,
            &[],
        )
        .await?;
        Ok(())
    }

    async fn claim_bridge(&self, bridge: &mut Bridge, etag: &str) -> Result<(), NetworkError> {
        if bridge
            .config
            .keys()
            .any(|key| key.starts_with("security.acls"))
        {
            return Err(NetworkError::conflict(
                "Refusing to overwrite an existing Incus ACL policy",
            ));
        }
        bridge.marker = uuid::Uuid::new_v4().simple().to_string();
        bridge.acl = format!("vnode-{}", bridge.marker);
        bridge.blocked = blocked_addresses(&[], &[])?;
        bridge
            .config
            .extend(ownership_config(&bridge.marker, &bridge.acl));
        self.incus
            .create_acl(&bridge.acl, &bridge.marker, &bridge.blocked)
            .await?;
        if let Err(error) = self
            .incus
            .update_bridge(&bridge.name, etag, &bridge.description, &bridge.config)
            .await
        {
            // A timed-out PUT may already have attached the ACL.
            if let Ok(Some(acl)) = self.incus.acl(&bridge.acl).await
                && acl["description"].as_str() == Some(bridge.marker.as_str())
                && acl["used_by"].as_array().is_some_and(Vec::is_empty)
                && let Err(cleanup) = self.incus.delete_acl(&bridge.acl).await
            {
                tracing::warn!(%cleanup,acl=%bridge.acl,"Failed to remove unused ACL");
            }
            return Err(error.into());
        }
        Ok(())
    }

    pub async fn update_bridge(
        &self,
        name: &str,
        settings: BridgeSettings,
    ) -> Result<BridgeView, NetworkError> {
        let _guard = self.guard().await;
        let entry = self
            .entry(&format!("bridge:{name}"), "Managed bridge")
            .await?;
        if entry.state != "applied" {
            return Err(NetworkError::conflict(
                "Bridge has a pending operation or external drift",
            ));
        }
        let previous: Bridge = stored(&entry)?;
        if previous.adopted {
            return Err(NetworkError::conflict(
                "Adopted bridge configuration is read-only",
            ));
        }
        let (actual, etag) = self
            .incus
            .network(name)
            .await?
            .ok_or(NetworkError::NotFound("Incus bridge"))?;
        if !previous.owns(&actual) || !self.check_acl(&previous).await? {
            return Err(NetworkError::conflict(
                "Bridge ownership or security settings changed externally",
            ));
        }
        let mut next = configured(name.into(), previous.marker, &settings)?;
        // Preserve Incus options that BridgeSettings does not expose.
        for (key, value) in &actual.config {
            if !matches!(
                key.as_str(),
                "dns.domain"
                    | "dns.nameservers"
                    | "ipv4.dhcp.ranges"
                    | "ipv6.dhcp.ranges"
                    | "ipv6.dhcp.stateful"
                    | "ipv4.nat"
                    | "ipv6.nat"
                    | "ipv4.dhcp"
                    | "ipv6.dhcp"
            ) {
                next.config
                    .entry(key.clone())
                    .or_insert_with(|| value.clone());
            }
        }
        // Preserve implicit Incus defaults on externally created bridges.
        for (key, default) in [
            ("ipv4.dhcp", "true"),
            ("ipv6.dhcp", "true"),
            ("dns.mode", "managed"),
        ] {
            if !actual.config.contains_key(key)
                && !previous.config.contains_key(key)
                && next.config.get(key).is_some_and(|v| v == default)
            {
                next.config.remove(key);
            }
        }
        // Changing ACL contents while guests are attached would affect existing traffic.
        if next.blocked_destinations != previous.blocked_destinations {
            return Err(NetworkError::invalid(
                "Create a new bridge to change its management address policy",
            ));
        }
        next.blocked = previous.blocked;
        for family in ["ipv4.address", "ipv6.address"] {
            if next.config.get(family).is_some_and(|value| value == "auto")
                && let Some(address) = actual.config.get(family)
                && address != "none"
            {
                next.config.insert(family.into(), address.clone());
            }
        }
        if self.bridge_in_use(name, Some(&actual)).await? || !actual.used_by.is_empty() {
            let previous_config = &previous.config;
            if next.config.iter().any(|(key, value)| {
                let previous = previous_config.get(key);
                let current = if previous.is_some_and(|value| value == "auto") {
                    actual.config.get(key)
                } else {
                    previous
                };
                !matches!(key.as_str(), "dns.domain" | "dns.nameservers") && current != Some(value)
            }) || previous_config.keys().any(|key| {
                !matches!(key.as_str(), "dns.domain" | "dns.nameservers")
                    && !next.config.contains_key(key)
            }) {
                return Err(NetworkError::conflict(
                    "Remove dependent pools and interfaces before changing bridge addressing",
                ));
            }
        }
        self.check_subnet_overlap(&next).await?;
        self.incus
            .update_bridge(name, &etag, &next.description, &next.config)
            .await?;
        self.db
            .networking
            .update(&entry.id, "applied", Some(&serde_json::to_string(&next)?))
            .await?;
        self.bridge(name).await
    }

    pub async fn delete_bridge(&self, name: &str) -> Result<(), NetworkError> {
        let _guard = self.guard().await;
        let entry = self
            .entry(&format!("bridge:{name}"), "Managed bridge")
            .await?;
        if stored::<Bridge>(&entry)?.adopted {
            return Err(NetworkError::conflict("Cannot delete an adopted bridge"));
        }
        let actual = self.incus.network(name).await?.map(|(network, _)| network);
        if self.bridge_in_use(name, actual.as_ref()).await? {
            return Err(NetworkError::conflict(
                "Remove dependent pools and interfaces first",
            ));
        }
        if actual
            .as_ref()
            .is_some_and(|network| !network.used_by.is_empty())
        {
            return Err(NetworkError::conflict(
                "The bridge still has Incus attachments",
            ));
        }
        self.state(&entry, "releasing").await?;
        let mut entry = entry;
        entry.state = "releasing".into();
        self.reconcile_bridge(&entry).await
    }

    pub(super) async fn owned_bridge(&self, name: &str) -> Result<Network, NetworkError> {
        let entry = self
            .entry(&format!("bridge:{name}"), "Managed bridge")
            .await?;
        let desired: Bridge = stored(&entry)?;
        let (actual, _) = self
            .incus
            .network(name)
            .await?
            .ok_or(NetworkError::NotFound("Incus bridge"))?;
        if entry.state != "applied" || !desired.owns(&actual) || !self.check_acl(&desired).await? {
            return Err(NetworkError::conflict(
                "Network ownership or security settings changed externally",
            ));
        }
        Ok(actual)
    }

    async fn check_subnet_overlap(&self, desired: &Bridge) -> Result<(), NetworkError> {
        let networks = self.incus.networks().await?;
        for family in ["ipv4", "ipv6"] {
            let key = format!("{family}.address");
            let Some(subnet) = desired
                .config
                .get(&key)
                .and_then(|value| value.parse::<IpNet>().ok())
            else {
                continue;
            };
            for other in networks
                .iter()
                .filter(|network| network.name != desired.name)
            {
                if let Some(other) = other
                    .config
                    .get(&key)
                    .and_then(|value| value.parse::<IpNet>().ok())
                    && overlaps(subnet, other)
                {
                    return Err(NetworkError::conflict(
                        "Bridge subnet overlaps another Incus network",
                    ));
                }
            }

            #[derive(Deserialize)]
            struct Route {
                dst: Option<String>,
                dev: Option<String>,
            }
            let flag = if family == "ipv4" { "-4" } else { "-6" };
            let output = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                tokio::process::Command::new("ip")
                    .args(["-json", flag, "route", "show", "table", "main"])
                    .kill_on_drop(true)
                    .output(),
            )
            .await
            .map_err(|_| NetworkError::HostAddresses(std::io::ErrorKind::TimedOut.into()))?
            .map_err(NetworkError::HostAddresses)?;
            if !output.status.success() {
                return Err(NetworkError::HostAddresses(std::io::Error::other(
                    "ip route failed",
                )));
            }
            let routes: Vec<Route> = serde_json::from_slice(&output.stdout)?;
            for route in routes {
                if route.dev.as_deref() == Some(desired.name.as_str()) {
                    continue;
                }
                let Some(dst) = route.dst else {
                    continue;
                };
                let parsed = dst.parse::<IpNet>().ok().or_else(|| {
                    dst.parse::<IpAddr>().ok().and_then(|address| {
                        IpNet::new(address, if address.is_ipv4() { 32 } else { 128 }).ok()
                    })
                });
                if let Some(other) = parsed
                    && other.prefix_len() != 0
                    && overlaps(subnet, other)
                {
                    return Err(NetworkError::conflict(
                        "Bridge subnet overlaps a host route",
                    ));
                }
            }
        }
        Ok(())
    }

    async fn bridge_in_use(
        &self,
        name: &str,
        actual: Option<&Network>,
    ) -> Result<bool, NetworkError> {
        let local: BTreeSet<_> = actual
            .into_iter()
            .flat_map(|network| {
                ["ipv4.address", "ipv6.address"]
                    .iter()
                    .filter_map(|key| network.config.get(*key))
            })
            .filter_map(|value| value.parse::<IpNet>().ok().map(|subnet| subnet.addr()))
            .collect();
        for entry in self.db.networking.entries(None, None).await? {
            let dependent = match entry.kind.as_str() {
                "ip_pool" => stored::<AddressPool>(&entry)?.network == name,
                "port_pool" => {
                    let pool: PortPool = stored(&entry)?;
                    pool.network == name || local.contains(&pool.listen_address)
                }
                "interface" | "port" => {
                    stored::<super::devices::Assignment>(&entry)?.network == name
                }
                _ => false,
            };
            if dependent {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn check_acl(&self, bridge: &Bridge) -> Result<bool, NetworkError> {
        if bridge.adopted && bridge.marker.is_empty() {
            return Ok(true);
        }
        let Some(acl) = self.incus.acl(&bridge.acl).await? else {
            return Ok(false);
        };
        let Some(egress) = acl.get("egress").and_then(serde_json::Value::as_array) else {
            return Ok(false);
        };
        Ok(acl["description"].as_str() == Some(bridge.marker.as_str())
            && egress.len() == 1
            && egress[0]["action"].as_str() == Some("drop")
            && egress[0]["state"].as_str() == Some("enabled")
            && egress[0]["destination"].as_str() == Some(bridge.blocked.as_str())
            && ["protocol", "source", "source_port", "destination_port"]
                .iter()
                .all(|field| egress[0][*field].as_str().is_none_or(str::is_empty))
            && acl
                .get("ingress")
                .is_none_or(|value| value.is_null() || value.as_array().is_some_and(Vec::is_empty)))
    }

    pub(super) async fn reconcile_bridge(&self, entry: &Entry) -> Result<(), NetworkError> {
        let desired: Bridge = stored(entry)?;
        let actual = self.incus.network(&desired.name).await?;
        if entry.state == "releasing" {
            if let Some((network, etag)) = actual {
                if !desired.owns(&network) {
                    return Err(NetworkError::conflict(
                        "Refusing to delete an externally changed bridge",
                    ));
                }
                self.incus.delete_bridge(&desired.name, &etag).await?;
            }
            if let Some(acl) = self.incus.acl(&desired.acl).await?
                && acl["description"].as_str() == Some(desired.marker.as_str())
            {
                self.incus.delete_acl(&desired.acl).await?;
            }
            self.db.networking.delete(&entry.id).await?;
            return Ok(());
        }
        if let Some((network, _)) = actual {
            if !desired.owns(&network) || !self.check_acl(&desired).await? {
                self.state(entry, "drifted").await?;
                return Err(NetworkError::conflict(
                    "Bridge ownership or ACL changed externally",
                ));
            }
            self.state(entry, "applied").await?;
        } else if entry.state == "pending" {
            if self.incus.acl(&desired.acl).await?.is_none() {
                self.incus
                    .create_acl(&desired.acl, &desired.marker, &desired.blocked)
                    .await?;
            }
            if !self.check_acl(&desired).await? {
                return Err(NetworkError::conflict(
                    "The desired ACL does not match Incus",
                ));
            }
            self.incus
                .create_bridge(&desired.name, &desired.description, &desired.config)
                .await?;
            self.state(entry, "applied").await?;
        } else {
            self.state(entry, "drifted").await?;
        }
        Ok(())
    }
}

impl Bridge {
    fn owns(&self, actual: &Network) -> bool {
        actual.managed
            && actual.kind == "bridge"
            && (!self.adopted || actual.config == self.config)
            && ((self.adopted && self.marker.is_empty() && !actual.config.contains_key(OWNER))
                || (actual.config.get(OWNER) == Some(&self.marker)
                    && actual.config.get("security.acls") == Some(&self.acl)
                    && [
                        "security.acls.default.ingress.action",
                        "security.acls.default.egress.action",
                    ]
                    .iter()
                    .all(|key| {
                        actual
                            .config
                            .get(*key)
                            .is_some_and(|value| value == "allow")
                    })))
            && actual
                .config
                .get("bridge.driver")
                .is_none_or(|value| value == "native")
            && actual
                .config
                .get("bridge.external_interfaces")
                .is_none_or(String::is_empty)
    }
}

fn bridge_view(entry: &Entry, desired: &Bridge, actual: Option<Network>) -> BridgeView {
    let owned = actual.as_ref().is_some_and(|network| desired.owns(network));
    BridgeView {
        name: desired.name.clone(),
        owned,
        state: if entry.state == "applied" && !owned {
            "drifted".into()
        } else {
            entry.state.clone()
        },
        network: actual,
    }
}

fn ownership_config(marker: &str, acl: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        (OWNER.into(), marker.to_owned()),
        ("security.acls".into(), acl.to_owned()),
        (
            "security.acls.default.ingress.action".into(),
            "allow".into(),
        ),
        ("security.acls.default.egress.action".into(), "allow".into()),
    ])
}
fn blocked_addresses(
    destinations: &[IpNet],
    families: &[Option<&Family>],
) -> Result<String, NetworkError> {
    let mut blocked: BTreeSet<String> = BASE_BLOCKS.map(str::to_owned).into();
    blocked.extend(destinations.iter().map(|subnet| subnet.trunc().to_string()));
    blocked.extend(host_addresses()?.iter().map(ToString::to_string));
    for family in families.iter().flatten() {
        if let Ok(net) = family.address.parse::<IpNet>() {
            blocked.insert(net.addr().to_string());
        }
    }
    Ok(blocked.into_iter().collect::<Vec<_>>().join(","))
}
fn configured(
    name: String,
    marker: String,
    input: &BridgeSettings,
) -> Result<Bridge, NetworkError> {
    if input.description.len() > 512
        || input.description.chars().any(char::is_control)
        || input.blocked_destinations.len() > 64
    {
        return Err(NetworkError::invalid(
            "Bridge description or management destination list is too long",
        ));
    }
    let acl = format!("vnode-{}", marker);
    let mut config = ownership_config(&marker, &acl);
    config.insert("dns.mode".into(), input.dns_mode.as_str().into());
    if input.dns_nameservers.len() > 8
        || input
            .dns_nameservers
            .iter()
            .any(|address| !super::addresses::unicast(*address))
    {
        return Err(NetworkError::invalid(
            "Use at most eight unicast DNS nameserver addresses",
        ));
    }
    if !input.dns_nameservers.is_empty() {
        config.insert(
            "dns.nameservers".into(),
            input
                .dns_nameservers
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    if let Some(domain) = &input.dns_domain {
        if domain.is_empty()
            || domain.len() > 253
            || !domain.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                    && !label.starts_with('-')
                    && !label.ends_with('-')
            })
        {
            return Err(NetworkError::invalid("Invalid DNS domain"));
        }
        config.insert("dns.domain".into(), domain.clone());
    }
    configure_family(&mut config, "ipv4", input.ipv4.as_ref())?;
    configure_family(&mut config, "ipv6", input.ipv6.as_ref())?;
    Ok(Bridge {
        adopted: false,
        name,
        marker,
        acl,
        blocked: blocked_addresses(
            &input.blocked_destinations,
            &[input.ipv4.as_ref(), input.ipv6.as_ref()],
        )?,
        description: input.description.clone(),
        config,
        blocked_destinations: input.blocked_destinations.clone(),
    })
}

fn overlaps(first: IpNet, second: IpNet) -> bool {
    first.contains(&second.network()) || second.contains(&first.network())
}

fn configure_family(
    config: &mut BTreeMap<String, String>,
    prefix: &str,
    input: Option<&Family>,
) -> Result<(), NetworkError> {
    let Some(input) = input else {
        config.insert(format!("{prefix}.address"), "none".into());
        return Ok(());
    };
    if input.dhcp_ranges.len() > 64 || (!input.dhcp && !input.dhcp_ranges.is_empty()) {
        return Err(NetworkError::invalid("Invalid DHCP ranges"));
    }
    if input.address != "auto" || !input.dhcp_ranges.is_empty() {
        let network: IpNet = input.address.parse().map_err(|_| {
            NetworkError::invalid("Set an interface address and CIDR prefix or use auto")
        })?;
        if network.addr().is_ipv4() != (prefix == "ipv4")
            || !super::addresses::unicast(network.addr())
        {
            return Err(NetworkError::invalid(
                "The bridge address must be unicast and match its address family",
            ));
        }
        for range in &input.dhcp_ranges {
            let range = IpRange::parse_dhcp(range)?;
            if !network.contains(&range.first)
                || !network.contains(&range.last)
                || range.contains(network.addr())
            {
                return Err(NetworkError::invalid(
                    "DHCP ranges must be inside the bridge subnet and exclude its gateway",
                ));
            }
        }
    }
    config.insert(format!("{prefix}.address"), input.address.clone());
    config.insert(format!("{prefix}.nat"), input.nat.to_string());
    config.insert(format!("{prefix}.dhcp"), input.dhcp.to_string());
    if prefix == "ipv6" && input.dhcp {
        config.insert("ipv6.dhcp.stateful".into(), "true".into());
    }
    if !input.dhcp_ranges.is_empty() {
        config.insert(format!("{prefix}.dhcp.ranges"), input.dhcp_ranges.join(","));
    }
    Ok(())
}

pub(super) fn host_addresses() -> Result<BTreeSet<IpAddr>, NetworkError> {
    // SAFETY: getifaddrs returns a linked list valid until it is freed. The
    // family determines the concrete sockaddr layout before each cast.
    unsafe {
        let mut head = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return Err(NetworkError::HostAddresses(std::io::Error::last_os_error()));
        }
        let mut current = head;
        let mut addresses = BTreeSet::new();
        while let Some(interface) = current.as_ref() {
            if let Some(address) = interface.ifa_addr.as_ref() {
                match i32::from(address.sa_family) {
                    libc::AF_INET => {
                        let socket = &*interface.ifa_addr.cast::<libc::sockaddr_in>();
                        addresses
                            .insert(Ipv4Addr::from(socket.sin_addr.s_addr.to_ne_bytes()).into());
                    }
                    libc::AF_INET6 => {
                        let socket = &*interface.ifa_addr.cast::<libc::sockaddr_in6>();
                        addresses.insert(Ipv6Addr::from(socket.sin6_addr.s6_addr).into());
                    }
                    _ => {}
                }
            }
            current = interface.ifa_next;
        }
        libc::freeifaddrs(head);
        Ok(addresses)
    }
}
