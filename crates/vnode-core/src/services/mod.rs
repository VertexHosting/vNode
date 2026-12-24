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
    pub files: Arc<files::FileService>,
    pub backups: Arc<instances::backups::BackupService>,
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
            env.vnode_default_bridge
                .clone()
                .unwrap_or_else(|| "vnodebr0".into()),
            env.vnode_port_listen_address,
        ));
        if let Err(error) = networking
            .prepare_default(
                env.vnode_default_bridge.is_some(),
                env.vnode_network_take_ownership,
            )
            .await
        {
            tracing::error!(%error, "Default networking unavailable");
        }
        let instances = Arc::new(InstanceService::new(
            incus.clone(),
            db.clone(),
            env.incus_storage_pool.clone(),
            networking.clone(),
        ));
        let files = Arc::new(files::FileService::new(instances.clone(), env)?);
        let backups =
            instances::backups::BackupService::new(instances.clone(), files.clone(), env).await?;
        Ok(Self {
            files,
            backups: Arc::new(backups),
            stats: stats::StatsService::new(incus, db, env),
            networking,
            instances,
        })
    }
}
