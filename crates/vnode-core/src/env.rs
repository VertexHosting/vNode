use std::{
    fs,
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
};

use serde::Deserialize;
use thiserror::Error;
use vnode_db::DatabaseDriver;

#[derive(Deserialize)]
pub struct Env {
    pub vnode_backups_dir: Option<String>,
    pub vnode_backups_s3_bucket: Option<String>,
    pub vnode_backups_s3_region: Option<String>,
    pub vnode_backups_s3_endpoint: Option<String>,
    pub vnode_backups_s3_access_key_id: Option<String>,
    pub vnode_backups_s3_secret_access_key: Option<String>,
    pub vnode_backups_s3_session_token: Option<String>,
    pub vnode_backups_max_bytes: Option<std::num::NonZeroU64>,
    pub vnode_files_root: Option<String>,
    #[serde(default)]
    pub vnode_files_require_app: bool,
    pub vnode_files_upload_bytes: Option<std::num::NonZeroU64>,
    pub vnode_files_timeout_seconds: Option<std::num::NonZeroU32>,
    pub vnode_files_operation_bytes: Option<std::num::NonZeroU64>,

    #[serde(default = "stats_interval")]
    pub vnode_stats_interval_seconds: std::num::NonZeroU32,

    #[serde(default = "default_api_host")]
    pub api_host: String,

    pub api_token: Option<String>,

    #[serde(default = "default_incus_socket_path")]
    pub incus_socket_path: String,

    #[serde(default = "default_incus_storage_pool")]
    pub incus_storage_pool: String,
    #[serde(default)]
    pub vnode_network_take_ownership: bool,
    pub vnode_default_bridge: Option<String>,
    pub vnode_port_listen_address: Option<std::net::Ipv4Addr>,
    pub incus_network_mtu: Option<u16>,
    pub incus_storage_driver: Option<IncusStorageDriver>,
    pub incus_storage_source: Option<String>,
    pub incus_storage_dir_quota_size_gib: Option<u64>,
    pub incus_storage_lvm_thin: Option<bool>,

    #[serde(default = "default_db_dsn")]
    pub db_dsn: String,

    #[serde(default = "default_db_driver")]
    pub db_driver: DatabaseDriver,

    #[serde(default = "doctor_enabled")]
    pub vnode_doctor: bool,
}

fn stats_interval() -> std::num::NonZeroU32 {
    std::num::NonZeroU32::new(5).unwrap()
}

fn doctor_enabled() -> bool {
    true
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum IncusStorageDriver {
    Dir,
    Lvm,
    Zfs,
}

impl IncusStorageDriver {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dir => "dir",
            Self::Lvm => "lvm",
            Self::Zfs => "zfs",
        }
    }
}

fn default_incus_storage_pool() -> String {
    "default".into()
}

#[derive(Debug, Error)]
pub enum EnvLoadError {
    #[error("INCUS_NETWORK_MTU must be between 1280 and 65535")]
    InvalidMtu,
    #[error("Failed to load .env file: {0}")]
    Dotenv(#[from] dotenvy::Error),

    #[error("Invalid environment configuration: {0}")]
    Parse(#[from] envy::Error),

    #[error("Failed to store API_TOKEN: {0}")]
    TokenGeneration(#[from] std::io::Error),
}

impl Env {
    pub fn load() -> Result<Self, EnvLoadError> {
        match dotenvy::dotenv() {
            Ok(_) => {}
            Err(dotenvy::Error::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!("No .env file found, continuing.")
            }
            Err(err) => return Err(err.into()),
        }

        let env: Self = envy::from_env()?;
        if env.incus_network_mtu.is_some_and(|v| v < 1280) {
            return Err(EnvLoadError::InvalidMtu);
        }
        Ok(env)
    }

    pub fn save_generated_api_token(&mut self, token: String) -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(".env")?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other(
                ".env must be a regular file to save the generated API token",
            ));
        }
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        writeln!(file, "\nAPI_TOKEN={token}")?;
        file.sync_all()?;
        self.api_token = Some(token);
        Ok(())
    }
}

pub fn default_api_host() -> String {
    let host = "127.0.0.1:22014";
    tracing::info!("Using default API_HOST: {host}");
    host.to_string()
}

fn default_incus_socket_path() -> String {
    let path = "/var/lib/incus/unix.socket";
    tracing::info!("Using default INCUS_SOCKET_PATH: {path}");
    path.to_owned()
}

fn default_db_dsn() -> String {
    "db/vnode.db".to_owned()
}

fn default_db_driver() -> DatabaseDriver {
    DatabaseDriver::Turso
}
