use crate::services::instances::InstanceService;
use std::sync::Arc;
use vnode_db::repository::Repository;
use vnode_incus::IncusClient;

pub mod files;
pub mod instances;
pub mod networking;
mod quota_mount;
pub mod stats;
pub(crate) mod storage;

pub struct Services {
    pub files: files::FileService,
    pub stats: stats::StatsService,
    pub instances: Arc<InstanceService>,
    pub networking: Arc<networking::NetworkService>,
}

impl Services {
    pub async fn init(
        incus: IncusClient,
        db: Arc<Repository>,
        env: &crate::env::Env,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        storage::prepare_pool(&incus, &db, env).await?;
        db.installations.interrupt_running().await?;
        let networking = Arc::new(networking::NetworkService::new(
            incus.clone(),
            db.clone(),
            env.incus_network_mtu,
        ));
        let instances = Arc::new(InstanceService::new(
            incus.clone(),
            db.clone(),
            env.incus_storage_pool.clone(),
            networking.clone(),
        ));
        Ok(Self {
            files: files::FileService::new(instances.clone(), env)?,
            stats: stats::StatsService::new(incus, db, env),
            networking,
            instances,
        })
    }
}
