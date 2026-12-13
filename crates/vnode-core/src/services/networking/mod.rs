mod addresses;
mod automatic;
mod bridges;
mod devices;
pub(crate) mod mtu;
mod ports;

use std::{sync::Arc, time::Duration};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::sync::Mutex;
use vnode_db::{DbError, repositories::networking::Entry, repository::Repository};
use vnode_incus::{IncusClient, InstanceRequestError};

pub use addresses::{AddressPoolInput, AddressPoolView};
pub use bridges::{BridgeInput, BridgeSettings, BridgeView};
pub(super) use devices::managed_type;
pub use devices::{CreateNetworking, InstanceNetworking, InterfaceInput};
pub use ports::{PortInput, PortPoolInput, PortPoolView, PortProtocol, PortWindow};

#[derive(Debug, thiserror::Error)]
pub enum NetworkError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0} is unknown")]
    NotFound(&'static str),
    #[error("The pool has no available allocation matching the request")]
    Exhausted,
    #[error(transparent)]
    Incus(#[from] InstanceRequestError),
    #[error(transparent)]
    Database(#[from] DbError),
    #[error("Stored networking data is invalid")]
    Corrupt(#[from] serde_json::Error),
    #[error("Could not inspect local host addresses")]
    HostAddresses(#[source] std::io::Error),
}

impl NetworkError {
    fn invalid(text: impl Into<String>) -> Self {
        Self::Invalid(text.into())
    }
    fn conflict(text: impl Into<String>) -> Self {
        Self::Conflict(text.into())
    }
}

pub struct NetworkService {
    incus: IncusClient,
    db: Arc<Repository>,
    changes: Mutex<()>,
    mtu: Option<u16>,
    default_bridge: String,
    listen: Option<std::net::Ipv4Addr>,
}

#[derive(Serialize, Deserialize)]
pub struct Resource<T> {
    pub state: String,
    #[serde(flatten)]
    pub value: T,
}

impl NetworkService {
    pub fn new(
        incus: IncusClient,
        db: Arc<Repository>,
        mtu: Option<u16>,
        default_bridge: String,
        listen: Option<std::net::Ipv4Addr>,
    ) -> Self {
        Self {
            incus,
            db,
            mtu,
            default_bridge,
            listen,
            changes: Mutex::new(()),
        }
    }

    pub(super) async fn target_mtu(&self) -> Option<u32> {
        match self.mtu {
            Some(mtu) => Some(mtu.into()),
            None => mtu::detect().await.map(|v| v.min(1500)),
        }
    }

    pub(super) async fn guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.changes.lock().await
    }

    async fn entry(&self, id: &str, subject: &'static str) -> Result<Entry, NetworkError> {
        self.db
            .networking
            .get(id)
            .await?
            .ok_or(NetworkError::NotFound(subject))
    }

    async fn insert<T: Serialize>(
        &self,
        id: String,
        kind: &str,
        instance: Option<&str>,
        state: &str,
        value: &T,
        claims: &[String],
    ) -> Result<Entry, NetworkError> {
        let entry = Entry {
            id,
            kind: kind.into(),
            instance_id: instance.map(str::to_owned),
            state: state.into(),
            data: serde_json::to_string(value)?,
        };
        if !self.db.networking.insert(&entry, claims).await? {
            return Err(NetworkError::conflict(
                "A resource or allocation with this address, name or port already exists",
            ));
        }
        Ok(entry)
    }

    async fn state(&self, entry: &Entry, state: &str) -> Result<(), NetworkError> {
        if entry.state != state {
            self.db.networking.update(&entry.id, state, None).await?;
        }
        Ok(())
    }

    pub async fn reconcile(&self) -> Result<(), NetworkError> {
        let _guard = self.guard().await;
        for entry in self.db.networking.entries(None, None).await? {
            let result = match entry.kind.as_str() {
                "bridge" => self.reconcile_bridge(&entry).await,
                "interface" | "port" => self.reconcile_device(&entry).await,
                _ => continue,
            };
            if let Err(error) = result {
                tracing::debug!(resource = %entry.id, %error, "Could not reconcile networking resource");
            }
        }
        Ok(())
    }

    pub async fn track(self: Arc<Self>) {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if let Err(error) = self.reconcile().await {
                tracing::warn!(%error, "Networking reconciliation failed");
            }
        }
    }
}

fn stored<T: DeserializeOwned>(entry: &Entry) -> Result<T, NetworkError> {
    Ok(serde_json::from_str(&entry.data)?)
}

fn resource<T>(entry: &Entry, value: T) -> Resource<T> {
    Resource {
        state: entry.state.clone(),
        value,
    }
}

fn valid_name(name: &str, max: usize) -> bool {
    !name.is_empty()
        && name.len() <= max
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn require_name(name: &str, max: usize) -> Result<(), NetworkError> {
    if !valid_name(name, max) {
        return Err(NetworkError::invalid(
            "Use a short identifier containing letters, digits, hyphens or underscores",
        ));
    }
    Ok(())
}
