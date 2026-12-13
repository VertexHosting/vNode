use crate::services::instances::InstanceService;
use std::collections::HashMap;
use thiserror::Error;
use vnode_db::repositories::instances::CreateInput;
pub use vnode_incus::types::{Architecture, InstanceSource, InstanceType};
use vnode_incus::{CreateInstanceError, CreateInstanceInput, ProfileDevices};

pub struct Input {
    pub name: Option<String>,
    pub description: Option<String>,
    pub source: InstanceSource,

    pub instance_type: Option<InstanceType>,
    pub architecture: Option<Architecture>,
    pub start_after_creation: bool,

    pub config: Option<HashMap<String, String>>,
    pub devices: Option<HashMap<String, HashMap<String, String>>>,
    pub profiles: Option<Vec<String>>,
    pub ephemeral: Option<bool>,
    pub provisioning: Option<super::Instructions>,
    pub networking: Option<crate::services::networking::CreateNetworking>,
}

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Network(#[from] crate::services::networking::NetworkError),
    #[error("Database error: {0}")]
    DatabaseError(#[from] vnode_db::DbError),

    #[error("Incus rejected instance creation (HTTP {0})")]
    Rejected(u16),

    #[error("Could not load Incus profile {name:?}: {source}")]
    Profile {
        name: String,
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    #[error("Instance devices and profiles must resolve to a single root disk")]
    InvalidRootDisk,
    #[error("{0}")]
    InvalidInstallation(String),
    #[error("{0}")]
    InvalidNetworking(String),
}

impl InstanceService {
    pub async fn create(&self, input: Input) -> Result<String, Error> {
        let installation = if let Some(config) = &input.provisioning {
            if input.ephemeral == Some(true) {
                return Err(Error::InvalidInstallation(
                    "Ephemeral instances cannot be provisioned".into(),
                ));
            }
            let instructions = super::installation::serialize(config)
                .map_err(|error| Error::InvalidInstallation(error.to_string()))?;
            Some((uuid::Uuid::new_v4().simple().to_string(), instructions))
        } else {
            None
        };
        let mut plan = input.networking;
        if let Some(plan) = &mut plan {
            self.networking.resolve_interfaces(plan).await?;
        }
        let controlled = plan.is_some();
        let start = input.provisioning.is_none() && input.start_after_creation;
        let networking = plan
            .as_ref()
            .map(|plan| plan.encode(start))
            .transpose()
            .map_err(|error| Error::InvalidNetworking(error.to_string()))?;
        if controlled && input.ephemeral == Some(true) {
            return Err(Error::InvalidNetworking(
                "Managed networking requires a persistent instance".into(),
            ));
        }
        let supplied_devices = input.devices.unwrap_or_default();
        if controlled
            && (supplied_devices
                .values()
                .any(crate::services::networking::managed_type)
                || input.config.as_ref().is_some_and(|config| {
                    config.keys().any(|key| {
                        key.starts_with("raw.")
                            || key.starts_with("volatile.")
                            || key == "security.privileged"
                            || key == "security.nesting"
                    })
                }))
        {
            return Err(Error::InvalidNetworking("Managed networking requires structured interfaces and unprivileged instance settings".into()));
        }
        let devices = self
            .root_disk_devices(supplied_devices, input.profiles.as_deref(), controlled)
            .await?;
        // Generate ID
        let id = uuid::Uuid::new_v4().simple().to_string();
        let incus_name = format!("vnode-{id}");

        let network_guard = if let Some(plan) = &plan
            && !plan.ports.is_empty()
        {
            let guard = self.networking.guard().await;
            self.networking.preflight(plan).await?;
            Some(guard)
        } else {
            None
        };
        // Create DB record
        self.db
            .instances
            .create(CreateInput {
                id: id.clone(),
                incus_name: incus_name.clone(),
                name: input.name,
                installation,
                networking,
            })
            .await?;

        drop(network_guard);
        // Create Incus instance
        let result = self
            .incus
            .create_instance(&mut CreateInstanceInput {
                name: Some(incus_name),
                description: input.description,
                source: input.source,
                instance_type: input.instance_type,
                architecture: input.architecture,
                start_after_creation: start && !controlled,
                config: input.config,
                devices: Some(devices),
                profiles: input.profiles,
                ephemeral: input.ephemeral,
            })
            .await;

        match result {
            Ok(output) => {
                if let Err(error) = self
                    .db
                    .instances
                    .set_operation(&id, &output.metadata.id)
                    .await
                {
                    tracing::warn!(instance_id = %id, %error, "Could not save Incus operation ID");
                }
            }
            Err(CreateInstanceError::IncusError(response))
                if (400..500).contains(&response.error_code) =>
            {
                // No ID was returned to the caller. Cascade the queued install and network plan.
                self.db.instances.delete(&id).await?;
                return Err(Error::Rejected(response.error_code));
            }
            Err(error) => {
                tracing::warn!(instance_id = %id, %error, "Incus submission outcome is unknown");
            }
        }

        Ok(id)
    }

    async fn root_disk_devices(
        &self,
        mut devices: ProfileDevices,
        profiles: Option<&[String]>,
        controlled: bool,
    ) -> Result<ProfileDevices, Error> {
        let mut inherited = ProfileDevices::new();
        let default_profiles = [String::from("default")];
        for name in profiles.unwrap_or(&default_profiles) {
            inherited.extend(self.incus.profile_devices(name).await.map_err(|source| {
                Error::Profile {
                    name: name.clone(),
                    source: Box::new(source),
                }
            })?);
        }

        let mut effective = inherited;
        effective.extend(
            devices
                .iter()
                .map(|(name, device)| (name.clone(), device.clone())),
        );
        if controlled {
            for (name, device) in &effective {
                if crate::services::networking::managed_type(device) {
                    devices.insert(
                        name.clone(),
                        HashMap::from([("type".into(), "none".into())]),
                    );
                }
            }
        }
        let root_name_in_use = effective.contains_key("root");
        let mut roots = effective.into_iter().filter(|(_, device)| {
            device.get("type").is_some_and(|kind| kind == "disk")
                && device.get("path").is_some_and(|path| path == "/")
        });
        let (name, mut root) = match roots.next() {
            Some(root) if roots.next().is_none() => root,
            None if !root_name_in_use => (
                "root".into(),
                HashMap::from([("type".into(), "disk".into()), ("path".into(), "/".into())]),
            ),
            _ => return Err(Error::InvalidRootDisk),
        };
        root.insert("pool".into(), self.storage_pool.clone());
        devices.insert(name, root);
        Ok(devices)
    }
}
