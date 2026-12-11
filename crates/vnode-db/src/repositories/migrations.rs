use crate::error::DbError;

#[async_trait::async_trait]
pub trait MigrationRepository: Send + Sync {
    async fn migrate(&self) -> Result<(), DbError>;
}