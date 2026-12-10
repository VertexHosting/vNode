use turso::Builder;
use crate::{
    repository::Repository,
    drivers::turso::instances::TursoInstanceRepository,
    error::DbError,
};

pub mod instances;

pub async fn connect(dsn: &str) -> Result<Repository, DbError> {
    let db = Builder::new_local(dsn)
        .build()
        .await
        .map_err(|err| DbError::ConnectionError(Box::new(err)))?;

    let conn = db.connect()
        .map_err(|err| DbError::ConnectionError(Box::new(err)))?;

    Ok(Repository{
        instances: Box::new(
            TursoInstanceRepository::new(conn),
        )
    })
}