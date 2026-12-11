use crate::DbError;

#[async_trait::async_trait]
pub trait StorageRepository: Send + Sync {
    async fn pool_seen(&self, name: &str) -> Result<bool, DbError>;
    async fn record_pool(&self, name: &str) -> Result<(), DbError>;
}
