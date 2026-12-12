use std::time::Duration;

use tokio::time::{self, MissedTickBehavior};
use vnode_db::{DbError, repositories::instances::PendingInstance};

use super::InstanceService;

pub use vnode_db::repositories::instances::ProvisioningStatus;

impl InstanceService {
    pub async fn provisioning_status(
        &self,
        id: &str,
    ) -> Result<Option<ProvisioningStatus>, DbError> {
        Ok(self
            .db
            .instances
            .get(id)
            .await?
            .map(|instance| instance.status))
    }

    pub async fn track_provisioning(&self) {
        let mut interval = time::interval(Duration::from_secs(2));
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            interval.tick().await;
            let pending = match self.db.instances.pending_provisioning().await {
                Ok(pending) => pending,
                Err(error) => {
                    tracing::warn!(%error, "Could not read pending instance creations");
                    continue;
                }
            };

            for instance in pending {
                if let Err(error) = self.refresh_provisioning(&instance).await {
                    tracing::warn!(instance_id = %instance.id, %error, "Could not check provisioning");
                }
            }
        }
    }

    async fn refresh_provisioning(
        &self,
        instance: &PendingInstance,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let operation = match &instance.operation_id {
            Some(id) => self.incus.operation(id).await?,
            None => {
                // Recover a submission interrupted before we saved the operation ID.
                let operation = self
                    .incus
                    .operations()
                    .await?
                    .into_iter()
                    .find(|operation| operation.creates_instance(&instance.incus_name));
                if let Some(operation) = &operation {
                    self.db
                        .instances
                        .set_operation(&instance.id, &operation.id)
                        .await?;
                }
                operation
            }
        };

        let mut status = match operation {
            Some(operation) => match operation.status_code {
                200 => ProvisioningStatus::Ready,
                400.. => {
                    tracing::warn!(instance_id = %instance.id, error = %operation.err, "Incus provisioning failed");
                    ProvisioningStatus::Failed
                }
                _ => return Ok(()),
            },
            // Incus may have removed the operation while vNode was offline.
            None => match self.incus.instance_exists(&instance.incus_name).await? {
                true => ProvisioningStatus::Ready,
                false => ProvisioningStatus::Failed,
            },
        };
        if matches!(status, ProvisioningStatus::Ready)
            && let Err(error) = self
                .networking
                .apply_creation(&instance.id, &instance.incus_name)
                .await
        {
            if matches!(
                error,
                crate::services::networking::NetworkError::Database(_)
                    | crate::services::networking::NetworkError::Incus(
                        vnode_incus::InstanceRequestError::Request(_)
                            | vnode_incus::InstanceRequestError::MissingOperation
                    )
            ) {
                return Err(error.into());
            }
            tracing::warn!(instance_id = %instance.id, %error, "Instance networking failed");
            status = ProvisioningStatus::Failed;
        }
        if matches!(status, ProvisioningStatus::Ready)
            && let Ok(Some(details)) = self.incus.instance_details(&instance.incus_name).await
            && details.status == "Running"
        {
            self.apply_profile_mtu(&details).await;
        }
        self.db
            .instances
            .finish_provisioning(&instance.id, status)
            .await?;
        Ok(())
    }
}
