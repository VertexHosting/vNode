use crate::DbError;

pub struct Entry {
    pub id: String,
    pub kind: String,
    pub instance_id: Option<String>,
    pub state: String,
    pub data: String,
}

#[async_trait::async_trait]
pub trait NetworkRepository: Send + Sync {
    async fn entries(
        &self,
        kind: Option<&str>,
        instance: Option<&str>,
    ) -> Result<Vec<Entry>, DbError>;
    async fn get(&self, id: &str) -> Result<Option<Entry>, DbError>;
    async fn claimed(&self) -> Result<Vec<String>, DbError>;
    async fn insert(&self, entry: &Entry, claims: &[String]) -> Result<bool, DbError>;
    async fn update(&self, id: &str, state: &str, data: Option<&str>) -> Result<(), DbError>;
    async fn delete(&self, id: &str) -> Result<(), DbError>;
}
