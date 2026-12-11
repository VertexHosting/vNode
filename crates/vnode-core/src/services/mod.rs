use crate::services::instances::InstanceService;
use std::sync::Arc;
use vnode_db::repository::Repository;
use vnode_incus::IncusClient;

pub mod instances;
mod quota_mount;
pub(crate) mod storage;

pub struct Services {
    pub instances: Arc<InstanceService>,
}

impl Services {
    pub async fn init(
        incus: IncusClient,
        db: Arc<Repository>,
        env: &crate::env::Env,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        storage::prepare_pool(&incus, &db, env).await?;
        db.installations.interrupt_running().await?;
        Ok(Self {
            instances: Arc::new(InstanceService::new(
                incus,
                db,
                env.incus_storage_pool.clone(),
            )),
        })
    }
}
