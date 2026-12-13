use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
};

use serde::{Deserialize, Serialize};
use vnode_db::repositories::{instances::ProvisioningStatus, networking::Entry};
use vnode_incus::{ProfileDevices, network::Device};

use super::ports::{PortAssignment, PortInput, validate_port};
use super::{NetworkError, NetworkService, Resource, require_name, resource, stored};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateNetworking {
    #[serde(default)]
    pub interfaces: Vec<InterfaceInput>,
    #[serde(default)]
    pub automatic: bool,
    #[serde(default)]
    pub ports: Vec<PortInput>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterfaceInput {
    pub name: String,
    pub network: String,
    pub ipv4: Option<AddressInput>,
    pub ipv6: Option<AddressInput>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddressInput {
    pub pool: String,
    pub address: Option<IpAddr>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct AllocatedAddress {
    pub pool: String,
    pub address: IpAddr,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Assignment {
    pub name: String,
    pub network: String,
    pub(super) addresses: Vec<AllocatedAddress>,
    pub(super) port: Option<PortAssignment>,
    device_key: String,
    device: Device,
    #[serde(skip_serializing_if = "serde_json::Value::is_null", default)]
    request: serde_json::Value,
}

#[derive(Serialize)]
pub struct InstanceNetworking {
    pub creation: Option<String>,
    pub creation_error: Option<String>,
    pub interfaces: Vec<Resource<Assignment>>,
    pub ports: Vec<Resource<Assignment>>,
    pub incus_devices: ProfileDevices,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Plan {
    pub(super) configuration: CreateNetworking,
    start: bool,
    #[serde(default)]
    error: Option<String>,
}

impl CreateNetworking {
    pub(crate) fn encode(&self, start: bool) -> Result<String, NetworkError> {
        if self.interfaces.len() > 16 || self.ports.len() > 64 {
            return Err(NetworkError::invalid(
                "Use at most 16 interfaces and 64 port allocations",
            ));
        }
        let mut interfaces = BTreeSet::new();
        for interface in &self.interfaces {
            require_name(&interface.name, 15)?;
            require_name(&interface.network, 15)?;
            if !interfaces.insert(env_name(&interface.name)) {
                return Err(NetworkError::invalid("Interface names must be distinct"));
            }
        }
        let mut ports = BTreeSet::new();
        for port in &self.ports {
            validate_port(port)?;
            if !ports.insert(env_name(&port.name))
                || !self.interfaces.iter().any(|nic| nic.name == port.interface)
            {
                return Err(NetworkError::invalid(
                    "Port names must be distinct and refer to an interface in this request",
                ));
            }
        }
        Ok(serde_json::to_string(&Plan {
            configuration: self.clone(),
            start,
            error: None,
        })?)
    }
}

impl NetworkService {
    pub async fn instance_networking(&self, id: &str) -> Result<InstanceNetworking, NetworkError> {
        let record = self
            .db
            .instances
            .get(id)
            .await?
            .ok_or(NetworkError::NotFound("Instance"))?;
        let actual = self.incus.instance_details(&record.incus_name).await?;
        let incus_devices = actual
            .as_ref()
            .and_then(|details| details.expanded_devices.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, device)| managed_type(device))
            .collect();
        let mut view = InstanceNetworking {
            creation: None,
            creation_error: None,
            interfaces: Vec::new(),
            ports: Vec::new(),
            incus_devices,
        };
        for mut entry in self.db.networking.entries(None, Some(id)).await? {
            if entry.kind == "plan" {
                view.creation_error = stored::<Plan>(&entry)?.error;
                view.creation = Some(entry.state);
                continue;
            }
            let assignment: Assignment = stored(&entry)?;
            if entry.state == "applied"
                && actual
                    .as_ref()
                    .and_then(|details| details.devices.as_ref())
                    .and_then(|devices| devices.get(&assignment.device_key))
                    != Some(&assignment.device)
            {
                entry.state = "drifted".into();
            }
            let kind = entry.kind.as_str();
            match kind {
                "interface" => view.interfaces.push(resource(&entry, assignment)),
                "port" => view.ports.push(resource(&entry, assignment)),
                _ => {}
            }
        }
        Ok(view)
    }

    pub async fn attach(
        &self,
        id: &str,
        input: InterfaceInput,
    ) -> Result<Resource<Assignment>, NetworkError> {
        let _guard = self.guard().await;
        self.ready_instance(id).await?;
        self.attach_locked(id, &input, false).await
    }

    pub async fn forward(
        &self,
        id: &str,
        input: PortInput,
    ) -> Result<Resource<Assignment>, NetworkError> {
        let _guard = self.guard().await;
        self.ready_instance(id).await?;
        self.forward_locked(id, &input, false).await
    }

    pub async fn release(&self, id: &str, kind: &str, name: &str) -> Result<(), NetworkError> {
        let _guard = self.guard().await;
        self.ready_instance(id).await?;
        let entry = self
            .entry(&logical_key(kind, id, name), "Allocation")
            .await?;
        if kind == "interface" {
            for item in self.db.networking.entries(Some("port"), Some(id)).await? {
                let assignment: Assignment = stored(&item)?;
                if assignment
                    .port
                    .is_some_and(|port| port.network_interface == name)
                {
                    return Err(NetworkError::conflict(
                        "Remove dependent port allocations first",
                    ));
                }
            }
        }
        let mut entry = entry;
        self.state(&entry, "releasing").await?;
        entry.state = "releasing".into();
        self.reconcile_device(&entry).await
    }

    async fn ready_instance(&self, id: &str) -> Result<(), NetworkError> {
        let instance = self
            .db
            .instances
            .get(id)
            .await?
            .ok_or(NetworkError::NotFound("Instance"))?;
        if matches!(instance.status, ProvisioningStatus::Pleccative) {
            return Err(NetworkError::conflict(
                "Instance creation is still in progress",
            ));
        }
        Ok(())
    }

    pub(crate) async fn apply_creation(
        &self,
        id: &str,
        incus_name: &str,
    ) -> Result<(), NetworkError> {
        let _guard = self.guard().await;
        let Some(entry) = self.db.networking.get(&format!("plan:{id}")).await? else {
            return Ok(());
        };
        if entry.state == "applied" {
            return Ok(());
        }
        let mut plan: Plan = stored(&entry)?;
        let result = async {
            for nic in &plan.configuration.interfaces {
                self.attach_locked(id, nic, true).await?;
            }
            for port in &plan.configuration.ports {
                self.forward_locked(id, port, true).await?;
            }
            if plan.start {
                let actual = self
                    .incus
                    .instance_details(incus_name)
                    .await?
                    .ok_or(NetworkError::NotFound("Incus instance"))?;
                if actual.status != "Running" {
                    self.check_start(id).await?;
                    self.incus
                        .change_instance_power(incus_name, vnode_incus::InstancePowerAction::Start)
                        .await?;
                }
            }
            Ok::<_, NetworkError>(())
        }
        .await;
        match &result {
            Ok(()) => self.state(&entry, "applied").await?,
            Err(
                NetworkError::Database(_)
                | NetworkError::Incus(
                    vnode_incus::InstanceRequestError::Request(_)
                    | vnode_incus::InstanceRequestError::MissingOperation,
                ),
            ) => {}
            Err(error) => {
                plan.error = Some(error.to_string());
                self.db
                    .networking
                    .update(&entry.id, "failed", Some(&serde_json::to_string(&plan)?))
                    .await?;
            }
        }
        result
    }

    async fn attach_locked(
        &self,
        id: &str,
        input: &InterfaceInput,
        replay: bool,
    ) -> Result<Resource<Assignment>, NetworkError> {
        require_name(&input.name, 15)?;
        let key = logical_key("interface", id, &input.name);
        let request = serde_json::to_value(input)?;
        if let Some(result) = self.replay(&key, &request, replay).await? {
            return Ok(result);
        }
        let network = self.owned_bridge(&input.network).await?;
        if self
            .db
            .networking
            .entries(Some("interface"), Some(id))
            .await?
            .len()
            >= 16
        {
            return Err(NetworkError::conflict(
                "An instance may have at most 16 managed interfaces",
            ));
        }
        let mut device = Device::from([
            ("type".into(), "nic".into()),
            ("network".into(), network.name.clone()),
            ("name".into(), input.name.clone()),
            ("security.mac_filtering".into(), "true".into()),
            ("security.ipv4_filtering".into(), "true".into()),
            ("security.port_isolation".into(), "true".into()),
        ]);
        if network
            .config
            .get("ipv6.address")
            .is_some_and(|value| value != "none")
        {
            if !std::fs::read_to_string("/proc/sys/net/bridge/bridge-nf-call-ip6tables")
                .is_ok_and(|value| value.trim() == "1")
            {
                return Err(NetworkError::conflict(
                    "IPv6 protection requires br_netfilter with bridge-nf-call-ip6tables enabled on this host",
                ));
            }
            device.insert("security.ipv6_filtering".into(), "true".into());
        }
        let mut addresses = Vec::new();
        let mut claims = vec![format!("env:interface:{id}:{}", env_name(&input.name))];
        for (family, request) in [(true, input.ipv4.as_ref()), (false, input.ipv6.as_ref())] {
            if let Some(request) = request {
                let address = self
                    .choose_address(&request.pool, &network, family, request.address)
                    .await?;
                let key = if family {
                    "ipv4.address"
                } else {
                    "ipv6.address"
                };
                device.insert(key.into(), address.to_string());
                addresses.push(AllocatedAddress {
                    pool: request.pool.clone(),
                    address,
                });
                claims.push(format!("ip:{address}"));
            }
        }

        let instance = self
            .db
            .instances
            .get(id)
            .await?
            .ok_or(NetworkError::NotFound("Instance"))?;
        let actual = self
            .incus
            .instance_details(&instance.incus_name)
            .await?
            .ok_or(NetworkError::NotFound("Incus instance"))?;
        if actual.ephemeral
            || actual.expanded_config.as_ref().is_some_and(|config| {
                config
                    .get("security.privileged")
                    .is_some_and(|value| value == "true")
                    || config.keys().any(|key| key.starts_with("raw."))
            })
        {
            return Err(NetworkError::conflict(
                "Protected interfaces require a persistent instance without privileged or raw settings",
            ));
        }
        let existing = actual.expanded_devices.unwrap_or_default();
        if network
            .config
            .get("dns.mode")
            .is_none_or(|value| value != "none")
            && existing.values().any(|device| {
                device.get("type").is_some_and(|kind| kind == "nic")
                    && device.get("network") == Some(&network.name)
            })
        {
            return Err(NetworkError::conflict(
                "Incus requires DNS mode none for multiple interfaces on the same bridge",
            ));
        }
        if existing.iter().any(|(key, device)| {
            device.get("type").is_some_and(|kind| kind == "nic")
                && device.get("name").unwrap_or(key) == &input.name
        }) {
            return Err(NetworkError::conflict(
                "An Incus interface already uses this guest name",
            ));
        }
        let assignment = Assignment {
            name: input.name.clone(),
            network: network.name,
            addresses,
            port: None,
            device_key: device_key(),
            device,
            request,
        };
        let entry = self
            .insert(key, "interface", Some(id), "pending", &assignment, &claims)
            .await?;
        self.confirm(&entry).await
    }

    async fn forward_locked(
        &self,
        id: &str,
        input: &PortInput,
        replay: bool,
    ) -> Result<Resource<Assignment>, NetworkError> {
        let key = logical_key("port", id, &input.name);
        let request = serde_json::to_value(input)?;
        if let Some(result) = self.replay(&key, &request, replay).await? {
            return Ok(result);
        }
        if self
            .db
            .networking
            .entries(Some("port"), Some(id))
            .await?
            .len()
            >= 64
        {
            return Err(NetworkError::conflict(
                "An instance may have at most 64 managed port allocations",
            ));
        }
        let (network, port, device, mut claims) = self.port_device(id, input).await?;
        claims.extend(
            port_environment(&input.name, &port)
                .into_keys()
                .map(|name| format!("env:port:{id}:{name}")),
        );
        let assignment = Assignment {
            name: input.name.clone(),
            network,
            addresses: Vec::new(),
            port: Some(port),
            device_key: device_key(),
            device,
            request,
        };
        let entry = self
            .insert(key, "port", Some(id), "pending", &assignment, &claims)
            .await?;
        self.confirm(&entry).await
    }

    async fn replay(
        &self,
        id: &str,
        request: &serde_json::Value,
        replay: bool,
    ) -> Result<Option<Resource<Assignment>>, NetworkError> {
        let Some(entry) = self.db.networking.get(id).await? else {
            return Ok(None);
        };
        let assignment: Assignment = stored(&entry)?;
        if !replay || &assignment.request != request {
            return Err(NetworkError::conflict(
                "An allocation with this name already exists",
            ));
        }
        Ok(Some(self.confirm(&entry).await?))
    }

    async fn confirm(&self, entry: &Entry) -> Result<Resource<Assignment>, NetworkError> {
        self.reconcile_device(entry).await?;
        let entry = self.entry(&entry.id, "Allocation").await?;
        let assignment = self.applied_assignment(&entry).await?;
        Ok(resource(&entry, assignment))
    }

    pub(super) async fn applied_assignment(
        &self,
        entry: &Entry,
    ) -> Result<Assignment, NetworkError> {
        if entry.state != "applied" {
            return Err(NetworkError::conflict(
                "Allocation has an unfinished operation or external drift",
            ));
        }
        let assignment: Assignment = stored(entry)?;
        if self
            .observe_device(entry, &assignment)
            .await?
            .flatten()
            .as_ref()
            != Some(&assignment.device)
        {
            return Err(NetworkError::conflict(
                "Incus device has changed externally",
            ));
        }
        Ok(assignment)
    }

    async fn observe_device(
        &self,
        entry: &Entry,
        assignment: &Assignment,
    ) -> Result<Option<Option<Device>>, NetworkError> {
        let id = entry
            .instance_id
            .as_deref()
            .ok_or(NetworkError::NotFound("Instance"))?;
        let instance = self
            .db
            .instances
            .get(id)
            .await?
            .ok_or(NetworkError::NotFound("Instance"))?;
        Ok(self
            .incus
            .instance_details(&instance.incus_name)
            .await?
            .map(|details| {
                details
                    .devices
                    .unwrap_or_default()
                    .remove(&assignment.device_key)
            }))
    }

    pub(super) async fn reconcile_device(&self, entry: &Entry) -> Result<(), NetworkError> {
        let assignment: Assignment = stored(entry)?;
        let id = entry
            .instance_id
            .as_deref()
            .ok_or(NetworkError::NotFound("Instance"))?;
        let instance = self
            .db
            .instances
            .get(id)
            .await?
            .ok_or(NetworkError::NotFound("Instance"))?;
        let actual = self.observe_device(entry, &assignment).await?;
        let Some(actual) = actual else {
            if !matches!(instance.status, ProvisioningStatus::Pleccative) {
                self.db.networking.delete(&entry.id).await?;
            }
            return Ok(());
        };
        let matches = actual.as_ref() == Some(&assignment.device);
        if entry.state == "releasing" {
            if matches {
                self.incus
                    .change_instance_device(
                        &instance.incus_name,
                        &assignment.device_key,
                        actual.as_ref(),
                        None,
                    )
                    .await?;
            } else if actual.is_some() {
                self.state(entry, "drifted").await?;
                return Err(NetworkError::conflict(
                    "Refusing to remove an externally changed device",
                ));
            }
            self.db.networking.delete(&entry.id).await?;
            return Ok(());
        }
        if matches {
            if let Some(port) = &assignment.port {
                let target = self
                    .db
                    .networking
                    .get(&logical_key("interface", id, &port.network_interface))
                    .await?;
                let target_is_current = if let Some(target) = target {
                    match self.applied_assignment(&target).await {
                        Ok(nic) => nic
                            .addresses
                            .iter()
                            .any(|address| address.address == port.target_address),
                        Err(NetworkError::Conflict(_)) => false,
                        Err(error) => return Err(error),
                    }
                } else {
                    false
                };
                if !target_is_current
                    || !super::bridges::host_addresses()?.contains(&port.listen_address)
                {
                    self.state(entry, "drifted").await?;
                    return Err(NetworkError::conflict(
                        "The forward no longer has its original guest or host address",
                    ));
                }
            }
            self.state(entry, "applied").await?;
        } else if actual.is_none() && entry.state == "pending" {
            self.owned_bridge(&assignment.network).await?;
            if let Some(port) = &assignment.port
                && let Err(error) = Self::check_listeners(port)
            {
                self.state(entry, "failed").await?;
                return Err(error);
            }
            if let Err(error) = self
                .incus
                .change_instance_device(
                    &instance.incus_name,
                    &assignment.device_key,
                    None,
                    Some(&assignment.device),
                )
                .await
            {
                if matches!(
                    error,
                    vnode_incus::InstanceRequestError::Rejected { .. }
                        | vnode_incus::InstanceRequestError::OperationFailed(_)
                ) {
                    self.state(entry, "failed").await?;
                }
                return Err(error.into());
            }
            self.state(entry, "applied").await?;
        } else if entry.state != "failed" {
            self.state(entry, "drifted").await?;
        }
        Ok(())
    }

    pub(crate) async fn check_start(&self, id: &str) -> Result<(), NetworkError> {
        for entry in self.db.networking.entries(None, Some(id)).await? {
            if !matches!(entry.kind.as_str(), "interface" | "port") {
                continue;
            }
            let assignment = self.applied_assignment(&entry).await?;
            self.owned_bridge(&assignment.network).await?;
            if let Some(port) = &assignment.port {
                Self::check_listeners(port)?;
            }
        }
        Ok(())
    }

    pub(crate) async fn environment(
        &self,
        id: &str,
    ) -> Result<BTreeMap<String, String>, NetworkError> {
        let mut variables = BTreeMap::new();
        let entries = self.db.networking.entries(None, Some(id)).await?;
        for entry in entries.iter().filter(|entry| {
            matches!(entry.kind.as_str(), "interface" | "port") && entry.state == "applied"
        }) {
            let assignment = self.applied_assignment(entry).await?;
            let key = env_name(&assignment.name);
            if let Some(port) = assignment.port {
                variables.extend(port_environment(&assignment.name, &port));
            } else {
                for address in assignment.addresses {
                    let family = if address.address.is_ipv4() {
                        "IPV4"
                    } else {
                        "IPV6"
                    };
                    variables.insert(
                        format!("VNODE_INTERFACE_{key}_{family}"),
                        address.address.to_string(),
                    );
                }
            }
        }
        Ok(variables)
    }
}

pub(super) fn logical_key(kind: &str, instance: &str, name: &str) -> String {
    format!("{kind}:{instance}:{name}")
}

pub(crate) fn managed_type(device: &Device) -> bool {
    device
        .get("type")
        .is_some_and(|kind| matches!(kind.as_str(), "nic" | "proxy" | "infiniband"))
}

fn port_environment(name: &str, port: &PortAssignment) -> BTreeMap<String, String> {
    let prefix = format!("VNODE_PORT_{}", env_name(name));
    BTreeMap::from([
        (prefix.clone(), port.public.start.to_string()),
        (format!("{prefix}_END"), port.public.end.to_string()),
        (format!("{prefix}_IP"), port.listen_address.to_string()),
        (format!("{prefix}_TARGET"), port.guest.start.to_string()),
        (format!("{prefix}_TARGET_END"), port.guest.end.to_string()),
        (
            format!("{prefix}_TARGET_IP"),
            port.target_address.to_string(),
        ),
        (format!("{prefix}_PROTOCOL"), port.protocol.as_str().into()),
    ])
}

fn env_name(name: &str) -> String {
    name.to_ascii_uppercase().replace('-', "_")
}

fn device_key() -> String {
    format!("vn-{}", &uuid::Uuid::new_v4().simple().to_string()[..24])
}
