use crate::error::DbError;
use crate::types::Instance;

#[async_trait::async_trait]
pub trait InstanceRepository: Send + Sync {
    async fn get_instance(&self, id: &str) -> Result<Option<Instance>, DbError>;
}