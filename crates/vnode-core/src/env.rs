use serde::Deserialize;
use thiserror::Error;

#[derive(Deserialize)]
pub struct Env {
    #[serde(default = "default_api_host")]
    pub api_host: String,

    #[serde(default = "default_incus_socket_path")]
    pub incus_socket_path: String,

    pub db_dsn: String,
    pub db_driver: vnode_db::DatabaseDriver,
}

#[derive(Debug, Error)]
pub enum EnvLoadError {
    #[error("Failed to load .env file: {0}")]
    Dotenv(#[from] dotenvy::Error),

    #[error("Invalid environment configuration: {0}")]
    Parse(#[from] envy::Error)
}

impl Env {
    pub fn load() -> Result<Self, EnvLoadError> {
        match dotenvy::dotenv() {
            Ok(_) => {}
            Err(dotenvy::Error::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!("No .env file found, continuing.")
            }
            Err(err) => return Err(err.into())
        }

        Ok(envy::from_env()?)
    }
}

fn default_api_host() -> String {
    let host = "127.0.0.1:8080";
    tracing::info!("Using default API_HOST: {host}");
    host.to_string()
}

fn default_incus_socket_path() -> String {
    let path = "/var/lib/incus/unix.socket";
    tracing::info!("Using default INCUS_SOCKET_PATH: {path})");
    path.to_owned()
}