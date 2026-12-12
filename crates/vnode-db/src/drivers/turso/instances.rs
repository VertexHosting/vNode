use crate::error::DbError;
use crate::repositories::instances::{
    CreateInput, InstanceRecord, InstanceRepository, PendingInstance, ProvisioningStatus,
};
use std::sync::Arc;
use tokio::sync::Mutex;

fn query_error(error: turso::Error) -> DbError {
    DbError::QueryError(Box::new(error))
}

pub struct TursoInstanceRepository {
    db: Arc<Mutex<turso::Connection>>,
}

impl TursoInstanceRepository {
    pub fn new(db: Arc<Mutex<turso::Connection>>) -> Self {
        Self { db }
    }
}

#[async_trait::async_trait]
impl InstanceRepository for TursoInstanceRepository {
    async fn inventory(&self) -> Result<Vec<(String, String)>, DbError> {
        let db = self.db.lock().await;
        let mut rows = db
            .query("SELECT id, incus_name FROM instances", ())
            .await
            .map_err(query_error)?;
        let mut inventory = Vec::new();
        while let Some(row) = rows.next().await.map_err(query_error)? {
            inventory.push((
                row.get(0).map_err(query_error)?,
                row.get(1).map_err(query_error)?,
            ));
        }
        Ok(inventory)
    }

    async fn create(&self, input: CreateInput) -> Result<(), DbError> {
        let mut db = self.db.lock().await;
        const CREATE: &str = "INSERT INTO instances (id, name, incus_name) VALUES (?1, ?2, ?3)";
        let instance = turso::params![input.id.as_str(), input.name, input.incus_name];
        if input.installation.is_none() && input.networking.is_none() {
            db.execute(CREATE, instance).await.map_err(query_error)?;
            return Ok(());
        }
        let tx = db.transaction().await.map_err(query_error)?;
        tx.execute(CREATE, instance).await.map_err(query_error)?;
        if let Some((attempt, config)) = input.installation {
            tx.execute(
                "INSERT INTO installations (instance_id, attempt, blueprint_identifier, blueprint_version, state, stage)
                 VALUES (?1, ?2, ?3, ?4, 'queued', 'waiting_for_instance')",
                turso::params![input.id.as_str(), attempt, config.identifier, config.version],
            ).await.map_err(query_error)?;
            tx.execute(
                "INSERT INTO installation_payloads (instance_id, instructions) VALUES (?1, ?2)",
                turso::params![input.id.as_str(), config.instructions],
            )
            .await
            .map_err(query_error)?;
        }
        if let Some(plan) = input.networking {
            tx.execute(
                "INSERT INTO network_entries (id, kind, instance_id, state, data) VALUES (?1, 'plan', ?2, 'pending', ?3)",
                turso::params![format!("plan:{}", input.id), input.id, plan],
            ).await.map_err(query_error)?;
        }
        tx.commit().await.map_err(query_error)?;
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<Option<InstanceRecord>, DbError> {
        let db = self.db.lock().await;
        let mut rows = db
            .query(
                "SELECT provisioning_status, incus_name, name FROM instances WHERE id = ?1",
                [id],
            )
            .await
            .map_err(query_error)?;

        let Some(row) = rows.next().await.map_err(query_error)? else {
            return Ok(None);
        };
        let value: String = row.get(0).map_err(query_error)?;
        let status = match value.as_str() {
            "creating" => ProvisioningStatus::Pleccative,
            "ready" => ProvisioningStatus::Ready,
            "failed" => ProvisioningStatus::Failed,
            _ => {
                return Err(query_error(turso::Error::Misuse(format!(
                    "Invalid provisioning status: {value}"
                ))));
            }
        };
        Ok(Some(InstanceRecord {
            status,
            incus_name: row.get(1).map_err(query_error)?,
            name: row.get(2).map_err(query_error)?,
        }))
    }

    async fn delete(&self, id: &str) -> Result<(), DbError> {
        self.db
            .lock()
            .await
            .execute("DELETE FROM instances WHERE id = ?1", [id])
            .await
            .map_err(query_error)?;
        Ok(())
    }

    async fn pending_provisioning(&self) -> Result<Vec<PendingInstance>, DbError> {
        // Give in-flight submissions time to save the operation ID before recovery.
        let db = self.db.lock().await;
        let mut rows = db.query(
            "SELECT id, incus_name, incus_operation_id FROM instances
             WHERE provisioning_status = 'creating'
               AND (incus_operation_id IS NOT NULL OR created_at <= datetime('now', '-60 seconds'))",
            (),
        ).await.map_err(query_error)?;

        let mut pending = Vec::new();
        while let Some(row) = rows.next().await.map_err(query_error)? {
            pending.push(PendingInstance {
                id: row.get(0).map_err(query_error)?,
                incus_name: row.get(1).map_err(query_error)?,
                operation_id: row.get(2).map_err(query_error)?,
            });
        }
        Ok(pending)
    }

    async fn set_operation(&self, id: &str, operation_id: &str) -> Result<(), DbError> {
        self.db
            .lock()
            .await
            .execute(
                "UPDATE instances SET incus_operation_id = ?1
             WHERE id = ?2 AND provisioning_status = 'creating' AND incus_operation_id IS NULL",
                [operation_id, id],
            )
            .await
            .map_err(query_error)?;
        Ok(())
    }

    async fn finish_provisioning(
        &self,
        id: &str,
        status: ProvisioningStatus,
    ) -> Result<(), DbError> {
        self.db
            .lock()
            .await
            .execute(
                "UPDATE instances SET provisioning_status = ?1
             WHERE id = ?2 AND provisioning_status = 'creating'",
                [status.as_str(), id],
            )
            .await
            .map_err(query_error)?;
        Ok(())
    }
}
