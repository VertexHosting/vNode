use crate::error::DbError;
use crate::repositories::migrations::MigrationRepository;

const MIGRATIONS: &[(i64, &str)] = &[
    (
        1,
        include_str!("../../../migrations/sqlite/001_instances/up.sql"),
    ),
    (
        2,
        include_str!("../../../migrations/sqlite/002_storage_pools/up.sql"),
    ),
    (
        3,
        include_str!("../../../migrations/sqlite/003_applications/up.sql"),
    ),
    (
        4,
        include_str!("../../../migrations/sqlite/004_installations/up.sql"),
    ),
    (
        5,
        include_str!("../../../migrations/sqlite/005_networking/up.sql"),
    ),
    (
        6,
        include_str!("../../../migrations/sqlite/006_backups/up.sql"),
    ),
];

pub struct TursoMigrationRepository {
    db: turso::Connection,
}

impl TursoMigrationRepository {
    pub fn new(db: turso::Connection) -> Self {
        Self { db }
    }
}

#[async_trait::async_trait]
impl MigrationRepository for TursoMigrationRepository {
    async fn migrate(&self) -> Result<(), DbError> {
        self.run_migrations()
            .await
            .map_err(|err| DbError::MigrationError(Box::new(err)))
    }
}

impl TursoMigrationRepository {
    async fn run_migrations(&self) -> turso::Result<()> {
        let mut db = self.db.clone();

        // Initialize migration history
        db.execute(
            "CREATE TABLE IF NOT EXISTS _migrations (
                version INTEGER PRIMARY KEY,
                applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            )",
            (),
        )
        .await?;

        for &(version, sql) in MIGRATIONS {
            let tx = db.transaction().await?;

            // Check whether the migration has already been applied
            let applied = {
                let mut rows = tx
                    .query(
                        "SELECT version FROM _migrations WHERE version = ?1",
                        [version],
                    )
                    .await?;

                rows.next().await?.is_some()
            };

            if applied {
                tx.commit().await?;
                continue;
            }

            tracing::debug!(version, "Applying migration");

            // Execute migration
            tx.execute_batch(sql).await?;

            // Record migration
            tx.execute("INSERT INTO _migrations (version) VALUES (?1)", [version])
                .await?;

            tx.commit().await?;

            tracing::debug!(version, "Migration applied");
        }

        Ok(())
    }
}
