pub mod repository;
mod repositories;
mod drivers;
pub mod types;
mod error;

pub use types::*;
use crate::error::DbError;
use crate::repository::Repository;

pub async fn connect(
    driver: DatabaseDriver,
    dsn: &str,
) -> Result<Repository, DbError> {
    match driver {
        DatabaseDriver::Turso => drivers::turso::connect(dsn).await,
    }
}