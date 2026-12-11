use tokio::sync::Mutex;

use crate::{
    DbError,
    repositories::applications::{ApplicationRecord, ApplicationRepository},
};

pub struct TursoApplicationRepository(pub Mutex<turso::Connection>);

fn query_error(error: turso::Error) -> DbError {
    DbError::QueryError(Box::new(error))
}

fn parse(row: turso::Row) -> Result<ApplicationRecord, DbError> {
    Ok(ApplicationRecord {
        id: row.get(0).map_err(query_error)?,
        config: row.get(1).map_err(query_error)?,
    })
}

#[async_trait::async_trait]
impl ApplicationRepository for TursoApplicationRepository {
    async fn create(&self, instance: &str, record: &ApplicationRecord) -> Result<(), DbError> {
        self.0
            .lock()
            .await
            .execute(
                "INSERT INTO applications (id, instance_id, config) VALUES (?1, ?2, ?3)",
                [record.id.as_str(), instance, record.config.as_str()],
            )
            .await
            .map_err(query_error)?;
        Ok(())
    }

    async fn list(&self, instance: &str) -> Result<Vec<ApplicationRecord>, DbError> {
        let db = self.0.lock().await;
        let mut rows = db
            .query(
                "SELECT id, config FROM applications WHERE instance_id = ?1 ORDER BY id",
                [instance],
            )
            .await
            .map_err(query_error)?;
        let mut apps = Vec::new();
        while let Some(row) = rows.next().await.map_err(query_error)? {
            apps.push(parse(row)?);
        }
        Ok(apps)
    }

    async fn get(&self, instance: &str, id: &str) -> Result<Option<ApplicationRecord>, DbError> {
        let db = self.0.lock().await;
        let mut rows = db
            .query(
                "SELECT id, config FROM applications WHERE instance_id = ?1 AND id = ?2",
                [instance, id],
            )
            .await
            .map_err(query_error)?;
        rows.next()
            .await
            .map_err(query_error)?
            .map(parse)
            .transpose()
    }

    async fn update(&self, instance: &str, record: &ApplicationRecord) -> Result<(), DbError> {
        self.0
            .lock()
            .await
            .execute(
                "UPDATE applications SET config = ?1 WHERE instance_id = ?2 AND id = ?3",
                [record.config.as_str(), instance, record.id.as_str()],
            )
            .await
            .map_err(query_error)?;
        Ok(())
    }

    async fn delete(&self, instance: &str, id: &str) -> Result<(), DbError> {
        self.0
            .lock()
            .await
            .execute(
                "DELETE FROM applications WHERE instance_id = ?1 AND id = ?2",
                [instance, id],
            )
            .await
            .map_err(query_error)?;
        Ok(())
    }
}
