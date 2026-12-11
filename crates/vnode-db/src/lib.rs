pub mod repository;
pub mod repositories;
mod drivers;
pub mod types;
pub mod error;

pub use types::*;
pub use error::DbError;

use crate::repository::Repository;

pub async fn connect(
    driver: DatabaseDriver,
    dsn: &str,
) -> Result<Repository, DbError> {
    match driver {
        DatabaseDriver::Turso => drivers::turso::connect(dsn).await,
    }
}

/// Checks an existing database without running migrations and reports whether it knows this pool.
pub async fn inspect_storage_pool(driver: DatabaseDriver, dsn: &str, name: &str) -> Result<bool, DbError> {
    match driver {
        DatabaseDriver::Turso => drivers::turso::inspect_storage_pool(dsn, name).await,
    }
}
