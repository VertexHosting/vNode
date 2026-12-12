use crate::{error::DbError, repositories::installations::InstallConfig};

pub struct CreateInput {
    pub id: String,
    pub incus_name: String,
    pub name: Option<String>,
    pub installation: Option<(String, InstallConfig)>,
    pub networking: Option<String>,
}

#[derive(Clone, Copy)]
pub enum ProvisioningStatus {
    Pleccative,
    Ready,
    Failed,
}

impl ProvisioningStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pleccative => "creating",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }
}

pub struct PendingInstance {
    pub id: String,
    pub incus_name: String,
    pub operation_id: Option<String>,
}

pub struct InstanceRecord {
    pub incus_name: String,
    pub name: Option<String>,
    pub status: ProvisioningStatus,
}

#[async_trait::async_trait]
pub trait InstanceRepository: Send + Sync {
    async fn inventory(&self) -> Result<Vec<(String, String)>, DbError>;
    async fn create(&self, i: CreateInput) -> Result<(), DbError>;
    async fn get(&self, id: &str) -> Result<Option<InstanceRecord>, DbError>;
    async fn delete(&self, id: &str) -> Result<(), DbError>;
    async fn pending_provisioning(&self) -> Result<Vec<PendingInstance>, DbError>;
    async fn set_operation(&self, id: &str, operation_id: &str) -> Result<(), DbError>;
    async fn finish_provisioning(
        &self,
        id: &str,
        status: ProvisioningStatus,
    ) -> Result<(), DbError>;
}
