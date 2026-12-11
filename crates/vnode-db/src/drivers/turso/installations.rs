use std::sync::Arc;
use tokio::sync::Mutex;

use crate::{
    DbError,
    repositories::installations::{
        InstallConfig, InstallJob, InstallStatus, InstallationRepository, QueueResult,
    },
};

pub struct TursoInstallationRepository(pub Arc<Mutex<turso::Connection>>);

fn query_error(error: turso::Error) -> DbError {
    DbError::QueryError(Box::new(error))
}

#[async_trait::async_trait]
impl InstallationRepository for TursoInstallationRepository {
    async fn status(&self, id: &str) -> Result<Option<InstallStatus>, DbError> {
        let db = self.0.lock().await;
        let mut rows = db.query(
            "SELECT attempt, state, stage, output, truncated, message, updated_at, blueprint_identifier, blueprint_version,
                (SELECT id FROM applications WHERE id = ?1 AND instance_id = ?1)
             FROM installations WHERE instance_id = ?1",
            [id],
        ).await.map_err(query_error)?;
        let Some(row) = rows.next().await.map_err(query_error)? else {
            return Ok(None);
        };
        Ok(Some(InstallStatus {
            attempt: row.get(0).map_err(query_error)?,
            state: row.get(1).map_err(query_error)?,
            stage: row.get(2).map_err(query_error)?,
            output: row.get(3).map_err(query_error)?,
            truncated: row.get::<i64>(4).map_err(query_error)? != 0,
            message: row.get(5).map_err(query_error)?,
            updated_at: row.get(6).map_err(query_error)?,
            identifier: row.get(7).map_err(query_error)?,
            version: row.get(8).map_err(query_error)?,
            application_id: row.get(9).map_err(query_error)?,
        }))
    }

    async fn active(&self, id: &str) -> Result<bool, DbError> {
        let db = self.0.lock().await;
        let mut rows = db.query(
            "SELECT 1 FROM installations WHERE instance_id = ?1 AND state IN ('queued', 'running')",
            [id],
        ).await.map_err(query_error)?;
        Ok(rows.next().await.map_err(query_error)?.is_some())
    }

    async fn queue(
        &self,
        id: &str,
        attempt: &str,
        config: Option<&InstallConfig>,
    ) -> Result<QueueResult, DbError> {
        let mut db = self.0.lock().await;
        let changed = if let Some(config) = config {
            let tx = db.transaction().await.map_err(query_error)?;
            let changed = tx.execute(
                "INSERT INTO installations (instance_id, attempt, blueprint_identifier, blueprint_version, state, stage)
                 VALUES (?1, ?2, ?3, ?4, 'queued', 'waiting_for_instance')
                 ON CONFLICT(instance_id) DO UPDATE SET attempt = excluded.attempt,
                    blueprint_identifier = excluded.blueprint_identifier, blueprint_version = excluded.blueprint_version,
                    state = 'queued', stage = 'waiting_for_instance',
                    output = '', truncated = 0, message = NULL, updated_at = CURRENT_TIMESTAMP
                 WHERE installations.state NOT IN ('queued', 'running')",
                [id, attempt, &config.identifier, &config.version],
            ).await.map_err(query_error)?;
            if changed != 0 {
                tx.execute(
                    "INSERT INTO installation_payloads (instance_id, instructions) VALUES (?1, ?2)
                     ON CONFLICT(instance_id) DO UPDATE SET instructions = excluded.instructions",
                    [id, &config.instructions],
                )
                .await
                .map_err(query_error)?;
            }
            tx.commit().await.map_err(query_error)?;
            changed
        } else {
            db.execute(
                "UPDATE installations SET attempt = ?2, state = 'queued', stage = 'waiting_for_instance',
                    output = '', truncated = 0, message = NULL, updated_at = CURRENT_TIMESTAMP
                 WHERE instance_id = ?1 AND state NOT IN ('queued', 'running')",
                [id, attempt],
            ).await.map_err(query_error)?
        };
        if changed != 0 {
            return Ok(QueueResult::Queued);
        }
        let mut rows = db
            .query("SELECT 1 FROM installations WHERE instance_id = ?1", [id])
            .await
            .map_err(query_error)?;
        if rows.next().await.map_err(query_error)?.is_some() {
            Ok(QueueResult::Busy)
        } else {
            Ok(QueueResult::Missing)
        }
    }

    async fn queued(&self, limit: u32) -> Result<Vec<String>, DbError> {
        let db = self.0.lock().await;
        let mut rows = db.query(
            "SELECT installations.instance_id FROM installations JOIN instances ON instances.id = installations.instance_id
             WHERE installations.state = 'queued' AND instances.provisioning_status <> 'creating'
             ORDER BY installations.updated_at, installations.instance_id LIMIT ?1",
            [i64::from(limit)],
        ).await.map_err(query_error)?;
        let mut jobs = Vec::new();
        while let Some(row) = rows.next().await.map_err(query_error)? {
            jobs.push(row.get(0).map_err(query_error)?);
        }
        Ok(jobs)
    }

    async fn claim(&self, id: &str) -> Result<Option<InstallJob>, DbError> {
        let mut db = self.0.lock().await;
        let tx = db.transaction().await.map_err(query_error)?;
        let changed = tx.execute(
            "UPDATE installations SET state = 'running', stage = 'starting_instance', updated_at = CURRENT_TIMESTAMP
             WHERE instance_id = ?1 AND state = 'queued'",
            [id],
        ).await.map_err(query_error)?;
        if changed == 0 {
            tx.commit().await.map_err(query_error)?;
            return Ok(None);
        }
        let job = {
            let mut rows = tx
                .query(
                    "SELECT installations.attempt, installation_payloads.instructions
                 FROM installations JOIN installation_payloads USING (instance_id)
                 WHERE installations.instance_id = ?1",
                    [id],
                )
                .await
                .map_err(query_error)?;
            let row = rows.next().await.map_err(query_error)?.ok_or_else(|| {
                query_error(turso::Error::Misuse(
                    "Installation has no stored payload".into(),
                ))
            })?;
            InstallJob {
                attempt: row.get(0).map_err(query_error)?,
                instructions: row.get(1).map_err(query_error)?,
            }
        };
        tx.commit().await.map_err(query_error)?;
        Ok(Some(job))
    }

    async fn stage(&self, id: &str, attempt: &str, stage: &str) -> Result<(), DbError> {
        self.0
            .lock()
            .await
            .execute(
                "UPDATE installations SET stage = ?3, updated_at = CURRENT_TIMESTAMP
             WHERE instance_id = ?1 AND attempt = ?2 AND state = 'running'",
                [id, attempt, stage],
            )
            .await
            .map_err(query_error)?;
        Ok(())
    }

    async fn output(
        &self,
        id: &str,
        attempt: &str,
        text: &str,
        truncated: bool,
    ) -> Result<(), DbError> {
        self.0.lock().await.execute(
            "UPDATE installations SET output = ?3, truncated = ?4, updated_at = CURRENT_TIMESTAMP
             WHERE instance_id = ?1 AND attempt = ?2 AND state = 'running'",
            turso::params![id, attempt, text, i64::from(truncated)],
        ).await.map_err(query_error)?;
        Ok(())
    }

    async fn finish(&self, id: &str, attempt: &str, message: Option<&str>) -> Result<(), DbError> {
        self.0.lock().await.execute(
            "UPDATE installations SET state = ?3, stage = CASE WHEN ?3 = 'succeeded' THEN 'complete' ELSE stage END,
             message = ?4, updated_at = CURRENT_TIMESTAMP
             WHERE instance_id = ?1 AND attempt = ?2 AND state = 'running'",
            turso::params![id, attempt, if message.is_some() { "failed" } else { "succeeded" }, message],
        ).await.map_err(query_error)?;
        Ok(())
    }

    async fn interrupt_running(&self) -> Result<(), DbError> {
        self.0.lock().await.execute(
            "UPDATE installations SET state = 'interrupted', message = 'vNode stopped before installation finished',
             updated_at = CURRENT_TIMESTAMP WHERE state = 'running'",
            (),
        ).await.map_err(query_error)?;
        Ok(())
    }
}
