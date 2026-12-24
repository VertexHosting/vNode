use crate::{
    DbError,
    repositories::backups::{Backup, BackupRepository, Slot},
};
use std::sync::Arc;
use tokio::sync::Mutex;

pub struct TursoBackupRepository(pub Arc<Mutex<turso::Connection>>);

fn error(e: turso::Error) -> DbError {
    DbError::QueryError(Box::new(e))
}

#[async_trait::async_trait]
impl BackupRepository for TursoBackupRepository {
    async fn active(&self, instance: &str) -> Result<bool, DbError> {
        let db = self.0.lock().await;
        let mut rows = db.query(
            "SELECT 1 FROM backups WHERE instance_id=?1 AND state IN ('creating','restoring') LIMIT 1",
            [instance],
        ).await.map_err(error)?;
        Ok(rows.next().await.map_err(error)?.is_some())
    }

    async fn slots(&self, instance: &str) -> Result<Vec<Slot>, DbError> {
        let db = self.0.lock().await;
        let mut rows = db.query(
            "SELECT id,name,storage_engine,max_bytes FROM backup_slots WHERE instance_id=?1 ORDER BY name,id",
            [instance]).await.map_err(error)?;
        let mut result = Vec::new();
        while let Some(row) = rows.next().await.map_err(error)? {
            result.push(Slot {
                id: row.get(0).map_err(error)?,
                name: row.get(1).map_err(error)?,
                storage_engine: row.get(2).map_err(error)?,
                max_bytes: row.get(3).map_err(error)?,
            });
        }
        Ok(result)
    }

    async fn configure(&self, instance: &str, slot: &Slot, new: bool) -> Result<bool, DbError> {
        let sql = if new {
            "INSERT INTO backup_slots(instance_id,id,name,storage_engine,max_bytes)
             SELECT ?1,?2,?3,?4,?5 WHERE (SELECT COUNT(*) FROM backup_slots WHERE instance_id=?1)<100"
        } else {
            "UPDATE backup_slots SET name=?3,storage_engine=?4,max_bytes=?5
             WHERE instance_id=?1 AND id=?2 AND NOT EXISTS (SELECT 1 FROM backups WHERE slot_id=?2)"
        };
        let n = self
            .0
            .lock()
            .await
            .execute(
                sql,
                turso::params![
                    instance,
                    slot.id.as_str(),
                    slot.name.as_str(),
                    slot.storage_engine.as_str(),
                    slot.max_bytes
                ],
            )
            .await
            .map_err(error)?;
        Ok(n == 1)
    }

    async fn delete_slot(&self, instance: &str, id: &str) -> Result<bool, DbError> {
        let n = self.0.lock().await.execute(
            "DELETE FROM backup_slots WHERE instance_id=?1 AND id=?2 AND NOT EXISTS (SELECT 1 FROM backups WHERE slot_id=?2)",
            [instance,id]).await.map_err(error)?;
        Ok(n == 1)
    }

    async fn list(&self, instance: &str) -> Result<Vec<Backup>, DbError> {
        let db = self.0.lock().await;
        let mut rows = db.query(
            "SELECT b.id,b.name,b.application_id,b.selection,b.created_at,b.state,b.size_bytes,b.sha256,b.skipped,b.message,b.restore_path,b.slot_id,s.storage_engine
             FROM backups b JOIN backup_slots s ON b.slot_id=s.id AND b.instance_id=s.instance_id
             WHERE b.instance_id=?1 ORDER BY b.created_at DESC, b.id DESC",
            [instance]).await.map_err(error)?;
        let mut result = Vec::new();
        while let Some(row) = rows.next().await.map_err(error)? {
            result.push(Backup {
                id: row.get(0).map_err(error)?,
                name: row.get(1).map_err(error)?,
                application_id: row.get(2).map_err(error)?,
                selection: row.get(3).map_err(error)?,
                created_at: row.get(4).map_err(error)?,
                state: row.get(5).map_err(error)?,
                size_bytes: row.get(6).map_err(error)?,
                sha256: row.get(7).map_err(error)?,
                skipped: row.get(8).map_err(error)?,
                message: row.get(9).map_err(error)?,
                restore_path: row.get(10).map_err(error)?,
                slot_id: row.get(11).map_err(error)?,
                storage_engine: row.get(12).map_err(error)?,
            });
        }
        Ok(result)
    }

    // Reserve the slot in the same statement that tests the current limit.
    async fn reserve(
        &self,
        instance: &str,
        id: &str,
        name: &str,
        app: Option<&str>,
        selection: &str,
        slot: &str,
    ) -> Result<bool, DbError> {
        let n = self.0.lock().await.execute(
            "INSERT INTO backups(instance_id,id,name,application_id,selection,slot_id,state)
             SELECT ?1,?2,?3,?4,?5,?6,'creating'
             WHERE EXISTS (SELECT 1 FROM backup_slots WHERE instance_id=?1 AND id=?6)
             AND NOT EXISTS (SELECT 1 FROM backups WHERE slot_id=?6)
             AND NOT EXISTS (SELECT 1 FROM backups WHERE instance_id=?1 AND state IN ('creating','restoring'))",
            turso::params![instance,id,name,app,selection,slot]).await.map_err(error)?;
        Ok(n == 1)
    }

    async fn finish(&self, id: &str, size: i64, hash: &str, skipped: i64) -> Result<(), DbError> {
        self.0.lock().await.execute(
            "UPDATE backups SET state='ready',size_bytes=?2,sha256=?3,skipped=?4 WHERE id=?1 AND state='creating'",
            turso::params![id,size,hash,skipped]).await.map_err(error)?;
        Ok(())
    }

    async fn restore(&self, instance: &str, id: &str, path: &str) -> Result<bool, DbError> {
        let n = self
            .0
            .lock()
            .await
            .execute(
                "UPDATE backups SET state='restoring',message=NULL,restore_path=?3
             WHERE instance_id=?1 AND id=?2 AND state='ready' AND NOT EXISTS
             (SELECT 1 FROM backups WHERE instance_id=?1 AND state IN ('creating','restoring'))",
                [instance, id, path],
            )
            .await
            .map_err(error)?;
        Ok(n == 1)
    }

    async fn settle(&self, id: &str, message: Option<&str>) -> Result<(), DbError> {
        self.0.lock().await.execute(
            "UPDATE backups SET state=CASE WHEN state='restoring' THEN 'ready' ELSE 'failed' END,
             message=?2 WHERE id=?1 AND state IN ('creating','restoring')",
            turso::params![id, message]).await.map_err(error)?;
        Ok(())
    }

    async fn remove(&self, instance: &str, id: &str) -> Result<(), DbError> {
        self.0.lock().await.execute(
            "DELETE FROM backups WHERE instance_id=?1 AND id=?2 AND state IN ('ready','failed')",
            [instance,id]).await.map_err(error)?;
        Ok(())
    }

    async fn interrupted(&self) -> Result<Vec<(String, String, String)>, DbError> {
        let db = self.0.lock().await;
        let mut rows = db
            .query(
                "SELECT b.id,b.state,s.storage_engine FROM backups b JOIN backup_slots s ON s.id=b.slot_id WHERE b.state IN ('creating','restoring')",
                (),
            )
            .await
            .map_err(error)?;
        let mut result = Vec::new();
        while let Some(row) = rows.next().await.map_err(error)? {
            result.push((
                row.get(0).map_err(error)?,
                row.get(1).map_err(error)?,
                row.get(2).map_err(error)?,
            ));
        }
        Ok(result)
    }
}
