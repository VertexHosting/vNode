use crate::DbError;
use serde::Serialize;

#[derive(Serialize)]
pub struct Slot {
    pub id: String,
    pub name: String,
    pub storage_engine: String,
    pub max_bytes: i64,
}

#[derive(Serialize)]
pub struct Backup {
    pub slot_id: String,
    #[serde(skip)]
    pub storage_engine: String,
    pub id: String,
    pub name: String,
    pub application_id: Option<String>,
    #[serde(skip)]
    pub selection: String,
    pub created_at: String,
    pub state: String,
    pub size_bytes: i64,
    pub sha256: Option<String>,
    pub skipped: i64,
    pub message: Option<String>,
    pub restore_path: Option<String>,
}

#[async_trait::async_trait]
pub trait BackupRepository: Send + Sync {
    async fn active(&self, instance: &str) -> Result<bool, DbError>;
    async fn slots(&self, instance: &str) -> Result<Vec<Slot>, DbError>;
    async fn configure(&self, instance: &str, slot: &Slot, new: bool) -> Result<bool, DbError>;
    async fn delete_slot(&self, instance: &str, id: &str) -> Result<bool, DbError>;
    async fn list(&self, instance: &str) -> Result<Vec<Backup>, DbError>;
    async fn reserve(
        &self,
        instance: &str,
        id: &str,
        name: &str,
        app: Option<&str>,
        selection: &str,
        slot: &str,
    ) -> Result<bool, DbError>;
    async fn finish(&self, id: &str, size: i64, hash: &str, skipped: i64) -> Result<(), DbError>;
    async fn restore(&self, instance: &str, id: &str, path: &str) -> Result<bool, DbError>;
    async fn settle(&self, id: &str, message: Option<&str>) -> Result<(), DbError>;
    async fn remove(&self, instance: &str, id: &str) -> Result<(), DbError>;
    async fn interrupted(&self) -> Result<Vec<(String, String, String)>, DbError>;
}
