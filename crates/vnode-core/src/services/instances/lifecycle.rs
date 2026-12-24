use serde::Serialize;
use thiserror::Error;
use vnode_db::{DbError, repositories::instances::InstanceRecord};
use vnode_incus::{InstanceDetails, InstanceRequestError};

use super::{InstanceService, ProvisioningStatus};

pub use vnode_incus::InstancePowerAction;

#[derive(Serialize)]
pub struct InstanceInfo {
    pub id: String,
    pub name: Option<String>,
    pub incus_name: String,
    pub status: &'static str,
    pub instance: Option<InstanceDetails>,
}

#[derive(Debug, Error)]
pub enum InstanceActionError {
    #[error("Instance not found")]
    NotFound,
    #[error("Instance creation is still in progress")]
    Pleccative,
    #[error("An instance or installation operation is already in progress")]
    Installing,
    #[error("Delete the instance backups first")]
    HasBackups,
    #[error("Stop this instance before deleting it")]
    Running,
    #[error("The instance must be running")]
    NotRunning,
    #[error("{0}")]
    InvalidInput(&'static str),
    #[error("{0}")]
    ResourceConflict(&'static str),
    #[error("The guest command exceeded its time limit")]
    ExecTimeout,
    #[error("Incus exec error: {0}")]
    Exec(#[from] vnode_incus::ExecError),
    #[error("Database error: {0}")]
    Database(#[from] DbError),
    #[error("Incus error: {0}")]
    Incus(#[from] InstanceRequestError),
    #[error(transparent)]
    Network(#[from] crate::services::networking::NetworkError),
}

impl InstanceService {
    pub async fn details(&self, id: &str) -> Result<InstanceInfo, InstanceActionError> {
        let record = self.record(id).await?;
        let instance = match record.status {
            ProvisioningStatus::Pleccative => None,
            _ => self.incus.instance_details(&record.incus_name).await?,
        };

        Ok(InstanceInfo {
            id: id.into(),
            name: record.name,
            incus_name: record.incus_name,
            status: record.status.as_str(),
            instance,
        })
    }

    pub async fn change_power(
        &self,
        id: &str,
        action: InstancePowerAction,
    ) -> Result<(), InstanceActionError> {
        let _guard = self.idle_installation(id).await?;
        let _network = self.networking.guard().await;
        let name = self.action_target(id).await?;
        let details = self
            .incus
            .instance_details(&name)
            .await?
            .ok_or(InstanceActionError::NotFound)?;
        if details.status == action.target_status() {
            return Ok(());
        }
        if matches!(action, InstancePowerAction::Start) {
            self.networking.check_start(id).await?;
        }
        match self.incus.change_instance_power(&name, action).await {
            Err(error) if error.is_not_found() => Err(InstanceActionError::NotFound),
            result => {
                result?;
                drop(_network);
                if matches!(action, InstancePowerAction::Start) {
                    self.apply_profile_mtu(&details).await;
                }
                Ok(())
            }
        }
    }

    pub async fn delete(&self, id: &str) -> Result<(), InstanceActionError> {
        let _guard = self.idle_installation(id).await?;
        let _network = self.networking.guard().await;
        let name = self.action_target(id).await?;
        if !self.db.backups.list(id).await?.is_empty() {
            return Err(InstanceActionError::HasBackups);
        }
        if let Some(details) = self.incus.instance_details(&name).await? {
            if matches!(details.status.as_str(), "Running" | "Frozen") {
                return Err(InstanceActionError::Running);
            }
            match self.incus.delete_instance(&name).await {
                Ok(()) => {}
                // A concurrent deletion can remove the instance before this request reaches Incus.
                Err(error) if error.is_not_found() => {}
                Err(InstanceRequestError::MissingOperation)
                    if !self
                        .incus
                        .instance_exists(&name)
                        .await
                        .map_err(InstanceRequestError::from)? => {}
                Err(error) => return Err(error.into()),
            }
        }

        // Keep the lookup record if Incus hasn't confirmed the instance is gone.
        self.db.instances.delete(id).await?;
        Ok(())
    }

    pub(super) async fn record(&self, id: &str) -> Result<InstanceRecord, InstanceActionError> {
        self.db
            .instances
            .get(id)
            .await?
            .ok_or(InstanceActionError::NotFound)
    }

    pub(super) async fn action_target(&self, id: &str) -> Result<String, InstanceActionError> {
        let record = self.record(id).await?;
        if matches!(record.status, ProvisioningStatus::Pleccative) {
            return Err(InstanceActionError::Pleccative);
        }
        Ok(record.incus_name)
    }
}
