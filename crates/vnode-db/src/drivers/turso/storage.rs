use crate::{DbError, repositories::storage::StorageRepository};

pub struct TursoStorageRepository(pub turso::Connection);

fn query_error(error: turso::Error) -> DbError {
    DbError::QueryError(Box::new(error))
}

#[async_trait::async_trait]
impl StorageRepository for TursoStorageRepository {
    async fn pool_seen(&self, name: &str) -> Result<bool, DbError> {
        let mut rows = self
            .0
            .query("SELECT name FROM _storage_pools WHERE name = ?1", [name])
            .await
            .map_err(query_error)?;
        Ok(rows.next().await.map_err(query_error)?.is_some())
    }

    async fn record_pool(&self, name: &str) -> Result<(), DbError> {
        self.0
            .execute(
                "INSERT OR IGNORE INTO _storage_pools (name) VALUES (?1)",
                [name],
            )
            .await
            .map_err(query_error)?;
        Ok(())
    }
}
