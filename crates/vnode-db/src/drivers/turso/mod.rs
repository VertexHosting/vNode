use crate::drivers::turso::migrations::TursoMigrationRepository;
use crate::{
    drivers::turso::instances::TursoInstanceRepository, error::DbError, repository::Repository,
};
use turso::Builder;

mod applications;
mod backups;
mod installations;
pub mod instances;
pub mod migrations;
mod networking;
mod storage;

/// Opens or creates a local Turso database and initializes its repositories.
///
/// Creates the parent directory if it does not already exist.
///
/// # Errors
///
/// Returns [`DbError::ConnectionError`] if the database directory
/// cannot be created or the database connection cannot be established.
pub async fn connect(dsn: &str) -> Result<Repository, DbError> {
    // Create the database file's parent directory if it doesn't exist
    // Unlike the parent directory, the file is created automatically if it's missing
    if let Some(parent) = std::path::Path::new(dsn).parent() {
        std::fs::create_dir_all(parent).map_err(|err| DbError::ConnectionError(Box::new(err)))?;
    }

    let db = Builder::new_local(dsn)
        .build()
        .await
        .map_err(|err| DbError::ConnectionError(Box::new(err)))?;

    let conn = db
        .connect()
        .map_err(|err| DbError::ConnectionError(Box::new(err)))?;
    let app_conn = db
        .connect()
        .map_err(|err| DbError::ConnectionError(Box::new(err)))?;
    for connection in [&conn, &app_conn] {
        connection
            .execute("PRAGMA foreign_keys = ON", ())
            .await
            .map_err(|err| DbError::ConnectionError(Box::new(err)))?;
    }

    let instance_conn = std::sync::Arc::new(tokio::sync::Mutex::new(conn.clone()));
    Ok(Repository {
        backups: Box::new(backups::TursoBackupRepository(instance_conn.clone())),
        instances: Box::new(TursoInstanceRepository::new(instance_conn.clone())),
        installations: Box::new(installations::TursoInstallationRepository(
            instance_conn.clone(),
        )),
        networking: Box::new(networking::TursoNetworkRepository(instance_conn)),
        migrations: Box::new(TursoMigrationRepository::new(conn.clone())),
        storage: Box::new(storage::TursoStorageRepository(conn)),
        applications: Box::new(applications::TursoApplicationRepository(
            tokio::sync::Mutex::new(app_conn),
        )),
    })
}

pub async fn inspect_storage_pool(dsn: &str, name: &str) -> Result<bool, DbError> {
    use crate::repositories::storage::StorageRepository;

    let db = Builder::new_local(dsn)
        .read_only(true)
        .build()
        .await
        .map_err(|error| DbError::ConnectionError(Box::new(error)))?;
    let connection = db
        .connect()
        .map_err(|error| DbError::ConnectionError(Box::new(error)))?;
    let registry_exists =
        {
            let mut rows = connection.query(
            "SELECT name FROM sqlite_schema WHERE type = 'table' AND name = '_storage_pools'",
            (),
        ).await.map_err(|error| DbError::QueryError(Box::new(error)))?;
            rows.next()
                .await
                .map_err(|error| DbError::QueryError(Box::new(error)))?
                .is_some()
        };
    if registry_exists {
        storage::TursoStorageRepository(connection)
            .pool_seen(name)
            .await
    } else {
        Ok(false)
    }
}
