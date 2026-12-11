use thiserror::Error;

#[derive(Debug, Error)]
pub enum DbError {
    #[error("Connection failed: {0}")]
    ConnectionError(#[source] Box<dyn std::error::Error + Send + Sync>),

    #[error("Query failed: {0}")]
    QueryError(#[source] Box<dyn std::error::Error + Send + Sync>),

    #[error("Resource already exists")]
    Conflict,
    
    #[error("Migrations failed")]
    MigrationError(#[source] Box<dyn std::error::Error + Send + Sync>),
}