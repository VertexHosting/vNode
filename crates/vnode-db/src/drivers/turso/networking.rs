use std::sync::Arc;
use tokio::sync::Mutex;

use crate::{
    DbError,
    repositories::networking::{Entry, NetworkRepository},
};

pub struct TursoNetworkRepository(pub Arc<Mutex<turso::Connection>>);

fn query(error: turso::Error) -> DbError {
    DbError::QueryError(Box::new(error))
}

fn entry(row: turso::Row) -> Result<Entry, DbError> {
    Ok(Entry {
        id: row.get(0).map_err(query)?,
        kind: row.get(1).map_err(query)?,
        instance_id: row.get(2).map_err(query)?,
        state: row.get(3).map_err(query)?,
        data: row.get(4).map_err(query)?,
    })
}

#[async_trait::async_trait]
impl NetworkRepository for TursoNetworkRepository {
    async fn entries(
        &self,
        kind: Option<&str>,
        instance: Option<&str>,
    ) -> Result<Vec<Entry>, DbError> {
        let db = self.0.lock().await;
        let mut rows = db
            .query(
                "SELECT id, kind, instance_id, state, data FROM network_entries
             WHERE (?1 IS NULL OR kind = ?1) AND (?2 IS NULL OR instance_id = ?2) ORDER BY id",
                turso::params![kind, instance],
            )
            .await
            .map_err(query)?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next().await.map_err(query)? {
            entries.push(entry(row)?);
        }
        Ok(entries)
    }

    async fn get(&self, id: &str) -> Result<Option<Entry>, DbError> {
        let db = self.0.lock().await;
        let mut rows = db
            .query(
                "SELECT id, kind, instance_id, state, data FROM network_entries WHERE id = ?1",
                [id],
            )
            .await
            .map_err(query)?;
        rows.next().await.map_err(query)?.map(entry).transpose()
    }

    async fn claimed(&self) -> Result<Vec<String>, DbError> {
        let db = self.0.lock().await;
        let mut rows = db
            .query("SELECT resource FROM network_claims ORDER BY resource", ())
            .await
            .map_err(query)?;
        let mut claims = Vec::new();
        while let Some(row) = rows.next().await.map_err(query)? {
            claims.push(row.get(0).map_err(query)?);
        }
        Ok(claims)
    }

    async fn insert(&self, entry: &Entry, claims: &[String]) -> Result<bool, DbError> {
        let mut db = self.0.lock().await;
        let tx = db.transaction().await.map_err(query)?;
        let changed = tx.execute(
            "INSERT INTO network_entries (id, kind, instance_id, state, data) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO NOTHING",
            turso::params![entry.id.as_str(), entry.kind.as_str(), entry.instance_id.as_deref(), entry.state.as_str(), entry.data.as_str()],
        ).await.map_err(query)?;
        if changed == 0 {
            tx.rollback().await.map_err(query)?;
            return Ok(false);
        }
        for claim in claims {
            let changed = tx.execute(
                "INSERT INTO network_claims (resource, entry_id) VALUES (?1, ?2) ON CONFLICT(resource) DO NOTHING",
                [claim.as_str(), entry.id.as_str()],
            ).await.map_err(query)?;
            if changed == 0 {
                tx.rollback().await.map_err(query)?;
                return Ok(false);
            }
        }
        tx.commit().await.map_err(query)?;
        Ok(true)
    }

    async fn update(&self, id: &str, state: &str, data: Option<&str>) -> Result<(), DbError> {
        self.0
            .lock()
            .await
            .execute(
                "UPDATE network_entries SET state = ?2, data = coalesce(?3, data) WHERE id = ?1",
                turso::params![id, state, data],
            )
            .await
            .map_err(query)?;
        Ok(())
    }

    async fn delete(&self, id: &str) -> Result<(), DbError> {
        self.0
            .lock()
            .await
            .execute("DELETE FROM network_entries WHERE id = ?1", [id])
            .await
            .map_err(query)?;
        Ok(())
    }
}
