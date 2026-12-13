mod network;
pub use network::{check_network, probe_ready};

use std::{error::Error, fs, io, path::Path, time::Duration};

use thiserror::Error;
use tokio::{net::TcpListener, time::timeout};
use tracing_indicatif::{indicatif_eprintln, indicatif_println};
use vnode_incus::IncusClient;

use crate::{env::Env, host_checks, services::storage};

type CheckError = Box<dyn Error + Send + Sync>;

#[derive(Debug, Error)]
#[error("vNode preflight failed")]
pub struct DoctorFailed;

pub async fn check(env: &Env) -> Result<(), DoctorFailed> {
    let result = preflight(env).await;
    if let Ok(client) = IncusClient::new(&env.incus_socket_path) {
        check_network(&client, env, |message| {
            indicatif_println!("INFO  {message}")
        })
        .await;
    }
    result
}

pub async fn preflight(env: &Env) -> Result<(), DoctorFailed> {
    indicatif_println!("vNode doctor");
    let token = report("API token", check_token(env));
    let (listen, database, incus) =
        tokio::join!(check_listen(env), check_database(env), check_incus(env));
    let listen = report("API address", listen);
    let database = report("Database", database);
    let incus = report("Incus", incus);
    if let Some((client, _)) = &incus {
        crate::services::networking::mtu::check(client, env.incus_network_mtu).await;
    }
    let pool = match (&database, &incus) {
        (Some(pool_seen), Some((client, drivers))) => report(
            "Storage",
            storage::check_pool(client, env, *pool_seen, drivers)
                .await
                .map(|summary| ((), summary)),
        ),
        _ => {
            indicatif_println!("SKIP  Storage requires a successful database and Incus check");
            None
        }
    };

    if token.is_none()
        || listen.is_none()
        || database.is_none()
        || incus.is_none()
        || pool.is_none()
    {
        return Err(DoctorFailed);
    }
    indicatif_println!("Preflight checks passed.");
    Ok(())
}

fn report<T>(name: &str, result: Result<(T, String), CheckError>) -> Option<T> {
    match result {
        Ok((value, summary)) => {
            indicatif_println!("OK    {name} — {summary}");
            Some(value)
        }
        Err(error) => {
            indicatif_eprintln!("FAIL  {name} — {error}");
            None
        }
    }
}

fn check_token(env: &Env) -> Result<((), String), CheckError> {
    match env.api_token.as_deref() {
        Some("") => {
            Err("API_TOKEN is empty. Set a token or remove the variable to generate one.".into())
        }
        Some(_) => Ok(((), "configured".into())),
        None => {
            let path = Path::new(".env");
            match fs::symlink_metadata(path) {
                Ok(metadata) if metadata.is_file() => host_checks::access(path, libc::W_OK)?,
                Ok(_) => return Err(".env must be a regular file to save a generated token".into()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    host_checks::check_creatable_directory(Path::new("."))?;
                }
                Err(error) => return Err(error.into()),
            }
            Ok(((), "will be generated and saved to .env on startup".into()))
        }
    }
}

async fn check_listen(env: &Env) -> Result<((), String), CheckError> {
    timeout(Duration::from_secs(5), TcpListener::bind(&env.api_host))
        .await?
        .map_err(|error| format!("Cannot bind {}: {error}", env.api_host))?;
    Ok(((), format!("{} is available", env.api_host)))
}

async fn check_database(env: &Env) -> Result<(bool, String), CheckError> {
    if env.db_dsn == ":memory:" {
        return Ok((false, "in memory".into()));
    }
    let path = Path::new(&env.db_dsn);
    let parent = path
        .parent()
        .ok_or("DB_DSN must point to a database file")?;
    host_checks::check_creatable_directory(parent)
        .map_err(|error| format!("Cannot write database directory {parent:?}: {error}"))?;

    let pool_seen = match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            host_checks::access(path, libc::R_OK | libc::W_OK)
                .map_err(|error| format!("Cannot read or write {path:?}: {error}"))?;
            if metadata.len() > 0 {
                vnode_db::inspect_storage_pool(env.db_driver, &env.db_dsn, &env.incus_storage_pool)
                    .await?
            } else {
                false
            }
        }
        Ok(_) => return Err(format!("DB_DSN {path:?} is not a regular file").into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok((false, format!("{path:?} will be initialized on startup")));
        }
        Err(error) => return Err(error.into()),
    };
    Ok((pool_seen, format!("{path:?} is accessible")))
}

async fn check_incus(env: &Env) -> Result<((IncusClient, Vec<String>), String), CheckError> {
    let client = IncusClient::new(&env.incus_socket_path)?;
    let drivers = client
        .trusted_storage_drivers()
        .await
        .map_err(|error| format!("Cannot reach Incus at {:?}: {error}", env.incus_socket_path))?
        .ok_or("Incus does not trust this socket connection")?;
    Ok((
        (client, drivers),
        format!("trusted connection at {}", env.incus_socket_path),
    ))
}
