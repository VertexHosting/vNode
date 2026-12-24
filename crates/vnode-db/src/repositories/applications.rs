use crate::DbError;

pub struct ApplicationRecord {
    pub id: String,
    pub config: String,
}

#[async_trait::async_trait]
pub trait ApplicationRepository: Send + Sync {
    async fn create(&self, instance: &str, record: &ApplicationRecord) -> Result<(), DbError>;
    async fn save_provisioned(
        &self,
        instance: &str,
        records: &[ApplicationRecord],
    ) -> Result<(), DbError>;
    async fn list(&self, instance: &str) -> Result<Vec<ApplicationRecord>, DbError>;
    async fn get(&self, instance: &str, id: &str) -> Result<Option<ApplicationRecord>, DbError>;
    async fn update(&self, instance: &str, record: &ApplicationRecord) -> Result<(), DbError>;
    async fn delete(&self, instance: &str, id: &str) -> Result<(), DbError>;
}
