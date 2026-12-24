use crate::repositories::*;

pub struct Repository {
    pub backups: Box<dyn backups::BackupRepository>,
    pub migrations: Box<dyn migrations::MigrationRepository>,
    pub installations: Box<dyn installations::InstallationRepository>,
    pub networking: Box<dyn networking::NetworkRepository>,
    pub instances: Box<dyn instances::InstanceRepository>,
    pub storage: Box<dyn storage::StorageRepository>,
    pub applications: Box<dyn applications::ApplicationRepository>,
}
