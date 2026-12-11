use crate::DbError;

pub struct InstallConfig {
    pub instructions: String,
    pub identifier: String,
    pub version: String,
}

pub struct InstallStatus {
    pub identifier: String,
    pub version: String,
    pub application_id: Option<String>,
    pub attempt: String,
    pub state: String,
    pub stage: String,
    pub output: String,
    pub truncated: bool,
    pub message: Option<String>,
    pub updated_at: String,
}

pub struct InstallJob {
    pub attempt: String,
    pub instructions: String,
}

#[derive(Clone, Copy)]
pub enum QueueResult {
    Queued,
    Missing,
    Busy,
}

#[async_trait::async_trait]
pub trait InstallationRepository: Send + Sync {
    async fn status(&self, id: &str) -> Result<Option<InstallStatus>, DbError>;
    async fn active(&self, id: &str) -> Result<bool, DbError>;
    async fn queue(
        &self,
        id: &str,
        attempt: &str,
        config: Option<&InstallConfig>,
    ) -> Result<QueueResult, DbError>;
    async fn queued(&self, limit: u32) -> Result<Vec<String>, DbError>;
    async fn claim(&self, id: &str) -> Result<Option<InstallJob>, DbError>;
    async fn stage(&self, id: &str, attempt: &str, stage: &str) -> Result<(), DbError>;
    async fn output(
        &self,
        id: &str,
        attempt: &str,
        text: &str,
        truncated: bool,
    ) -> Result<(), DbError>;
    async fn finish(&self, id: &str, attempt: &str, message: Option<&str>) -> Result<(), DbError>;
    async fn interrupt_running(&self) -> Result<(), DbError>;
}
