mod s3;
mod storage;
mod transfer;

use super::{InstanceActionError, InstanceService};
use crate::{
    env::Env,
    services::files::{self, FileService},
};
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf, sync::Arc};
use storage::{BackupStorage, LocalStorage, Reader};
use thiserror::Error;
use tokio::sync::Semaphore;
use vnode_db::{
    DbError,
    repositories::backups::{Backup, BackupRepository, Slot},
};

use std::collections::BTreeMap;

pub struct BackupService {
    instances: Arc<InstanceService>,
    files: Arc<FileService>,
    stores: BTreeMap<String, Box<dyn BackupStorage>>,
    max: u64,
    jobs: Arc<Semaphore>,
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("Check the backup name, paths and selections")]
    Invalid,
    #[error("Instance or backup not found")]
    Missing,
    #[error(
        "The archive exceeds this slot’s size limit. Select fewer files or choose a larger slot."
    )]
    TooLarge,
    #[error("Storage engine unavailable")]
    Unavailable,
    #[error("Slot unavailable or another job is in progress")]
    Busy,
    #[error("Backup storage is unavailable or full")]
    Storage(#[from] io::Error),
    #[error("Backup data is incomplete or damaged")]
    Integrity,
    #[error("Backup database error")]
    Database(#[from] DbError),
    #[error("The instance must be running and available")]
    Instance(#[from] InstanceActionError),
    #[error(transparent)]
    Files(#[from] files::Error),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotConfig {
    name: String,
    storage_engine: String,
    max_bytes: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    slot_id: String,
    name: String,
    application_id: Option<String>,
    include: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
}

#[derive(Serialize)]
pub struct Item {
    #[serde(flatten)]
    entry: Backup,
    include: Vec<String>,
    exclude: Vec<String>,
}

#[derive(Serialize)]
pub struct Inventory {
    slots: Vec<Slot>,
    storage_engines: Vec<String>,
    max_bytes: u64,
    backups: Vec<Item>,
}

// Only whole files and subtrees. Never parse file names as shell syntax.
fn selection(input: &Create) -> Result<(String, String), Error> {
    let count = input.include.len() + input.exclude.len();
    if input.include.is_empty()
        || count > 256
        || input.name.trim().is_empty()
        || input.name.len() > 160
        || input.name.chars().any(char::is_control)
        || input
            .application_id
            .as_ref()
            .is_some_and(|id| id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(Error::Invalid);
    }
    let inside = |child: &str, parent: &str| std::path::Path::new(child).starts_with(parent);
    let mut includes = Vec::new();
    for (i, path) in input.include.iter().enumerate() {
        let relative = files::path(path, true)?;
        if input
            .include
            .iter()
            .enumerate()
            .any(|(j, p)| i != j && inside(path, p))
        {
            return Err(Error::Invalid);
        }
        includes.push(relative);
    }
    let mut excludes = Vec::new();
    for path in &input.exclude {
        let relative = files::path(path, false)?;
        if !input.include.iter().any(|p| p != path && inside(path, p)) {
            return Err(Error::Invalid);
        }
        excludes.push(relative);
    }
    let stored =
        serde_json::to_string(&(&input.include, &input.exclude)).map_err(|_| Error::Invalid)?;
    if stored.len() > 16 * 1024 {
        return Err(Error::Invalid);
    }
    let worker = serde_json::to_string(&(includes, excludes)).map_err(|_| Error::Invalid)?;
    Ok((stored, worker))
}

impl BackupService {
    pub async fn new(
        instances: Arc<InstanceService>,
        files: Arc<FileService>,
        env: &Env,
    ) -> Result<Self, Error> {
        let root = PathBuf::from(
            env.vnode_backups_dir
                .as_deref()
                .unwrap_or("/var/lib/vnode/backups"),
        );
        if !root.is_absolute() || root.parent().is_none() {
            return Err(io::Error::other(
                "VNODE_BACKUPS_DIR must be an absolute directory below /",
            )
            .into());
        }
        let mut stores: BTreeMap<String, Box<dyn BackupStorage>> = BTreeMap::new();
        stores.insert("local".into(), Box::new(LocalStorage(root)));
        if let Some(s3) = s3::S3::configured(env)? {
            stores.insert("s3".into(), Box::new(s3));
        }
        let service = Self {
            instances,
            files,
            stores,
            max: env.vnode_backups_max_bytes.map_or(10 << 30, |n| n.get()),
            jobs: Arc::new(Semaphore::new(4)),
        };
        for (id, state, engine) in service.db().interrupted().await? {
            if state == "creating" {
                service.cleanup(&engine, &id).await;
            }
            service
                .db()
                .settle(
                    &id,
                    Some("vNode restarted during the operation. Check your files before retrying."),
                )
                .await?;
        }
        Ok(service)
    }

    fn store(&self, engine: &str) -> Result<&dyn BackupStorage, Error> {
        self.stores
            .get(engine)
            .map(|store| store.as_ref())
            .ok_or(Error::Unavailable)
    }

    fn db(&self) -> &dyn BackupRepository {
        &*self.instances.db.backups
    }

    async fn lookup(&self, instance: &str, id: &str) -> Result<Backup, Error> {
        self.db()
            .list(instance)
            .await?
            .into_iter()
            .find(|b| b.id == id)
            .ok_or(Error::Missing)
    }

    pub async fn list(&self, instance: &str) -> Result<Inventory, Error> {
        self.instances.record(instance).await?;
        let slots = self.db().slots(instance).await?;
        let mut backups = Vec::new();
        for entry in self.db().list(instance).await? {
            let (include, exclude) =
                serde_json::from_str(&entry.selection).map_err(|_| Error::Integrity)?;
            backups.push(Item {
                entry,
                include,
                exclude,
            });
        }
        Ok(Inventory {
            slots,
            storage_engines: self.stores.keys().cloned().collect(),
            max_bytes: self.max,
            backups,
        })
    }

    pub async fn configure(
        &self,
        instance: &str,
        id: Option<String>,
        input: SlotConfig,
    ) -> Result<Slot, Error> {
        if input.name.trim().is_empty()
            || input.name.len() > 120
            || input.name.chars().any(char::is_control)
            || input.max_bytes <= 0
            || input.max_bytes as u64 > self.max
        {
            return Err(Error::Invalid);
        }
        self.store(&input.storage_engine)?;
        let _guard = self.instances.idle_installation(instance).await?;
        self.instances.record(instance).await?;
        let new = id.is_none();
        let slot = Slot {
            id: id.unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string()),
            name: input.name.trim().to_owned(),
            storage_engine: input.storage_engine,
            max_bytes: input.max_bytes,
        };
        if !self.db().configure(instance, &slot, new).await? {
            return Err(Error::Busy);
        }
        Ok(slot)
    }

    pub async fn delete_slot(&self, instance: &str, id: &str) -> Result<(), Error> {
        let _guard = self.instances.idle_installation(instance).await?;
        if !self.db().delete_slot(instance, id).await? {
            return Err(Error::Busy);
        }
        Ok(())
    }

    pub async fn create(
        self: &Arc<Self>,
        instance: String,
        input: Create,
    ) -> Result<String, Error> {
        let (stored, worker) = selection(&input)?;
        let permit = self
            .jobs
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        // Serialize admission with instance deletion. The database row keeps
        // deletion blocked after this short guard is released.
        let _guard = self.instances.idle_installation(&instance).await?;
        self.instances.running_target(&instance).await?;
        let slot = self
            .db()
            .slots(&instance)
            .await?
            .into_iter()
            .find(|s| s.id == input.slot_id)
            .ok_or(Error::Missing)?;
        let store = self.store(&slot.storage_engine)?;
        // A failed attempt holds no usable archive. Allow retry with create
        // access alone, but never replace a saved backup or interrupt a job.
        let backups = self.db().list(&instance).await?;
        if backups
            .iter()
            .any(|b| matches!(b.state.as_str(), "creating" | "restoring"))
        {
            return Err(Error::Busy);
        }
        if let Some(previous) = backups.iter().find(|b| b.slot_id == slot.id) {
            if previous.state != "failed" {
                return Err(Error::Busy);
            }
            store.delete(&previous.id).await?;
            self.db().remove(&instance, &previous.id).await?;
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        if !self
            .db()
            .reserve(
                &instance,
                &id,
                input.name.trim(),
                input.application_id.as_deref(),
                &stored,
                &slot.id,
            )
            .await?
        {
            return Err(Error::Busy);
        }
        let service = self.clone();
        let key = id.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(error) = service
                .save(&instance, &key, input.application_id, &worker, &slot)
                .await
            {
                tracing::warn!(%key, ?error, "Backup failed");
                service.cleanup(&slot.storage_engine, &key).await;
                service.settle(&key, Some(error)).await;
            }
        });
        Ok(id)
    }

    pub async fn restore(
        self: &Arc<Self>,
        instance: String,
        id: String,
        path: String,
    ) -> Result<(), Error> {
        files::path(&path, false)?;
        let permit = self
            .jobs
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        let _guard = self.instances.idle_installation(&instance).await?;
        self.instances.running_target(&instance).await?;
        let entry = self.lookup(&instance, &id).await?;
        if !self.db().restore(&instance, &id, &path).await? {
            return Err(Error::Busy);
        }
        let service = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let result = service.recover(&instance, entry, &path).await;
            service.settle(&id, result.err()).await;
        });
        Ok(())
    }

    async fn cleanup(&self, engine: &str, key: &str) {
        let Ok(store) = self.store(engine) else {
            return;
        };
        if let Err(error) = store.delete(key).await {
            tracing::warn!(%key, %error, "Cannot remove incomplete backup");
        }
    }

    async fn settle(&self, key: &str, error: Option<Error>) {
        let message = error.map(|e| match e {
            Error::Files(files::Error::Limit) => format!(
                "Choose fewer files. The node accepts up to {} bytes of source files, 100,000 entries and 10,000 items per folder.",
                self.max
            ),
            Error::Files(files::Error::Missing) =>
                "The instance, application or a selected path is missing. Refresh the file list and try again.".to_string(),
            Error::Files(files::Error::Conflict) =>
                "That folder already exists. Restore again with a different name.".to_string(),
            Error::Files(files::Error::Invalid) =>
                "Check for an empty selection, unsupported files or file names too long for the archive.".to_string(),
            other => other.to_string(),
        });
        if let Err(error) = self.db().settle(key, message.as_deref()).await {
            tracing::error!(%key, %error, "Cannot record backup result");
        }
    }

    pub async fn download(&self, instance: &str, id: &str) -> Result<(Reader, u64), Error> {
        let entry = self.lookup(instance, id).await?;
        if entry.state != "ready" {
            return Err(Error::Busy);
        }
        Ok((
            self.store(&entry.storage_engine)?
                .open(&entry.id, entry.size_bytes as u64)
                .await?,
            entry.size_bytes as u64,
        ))
    }

    pub async fn delete(&self, instance: &str, id: &str) -> Result<(), Error> {
        let _guard = self.instances.idle_installation(instance).await?;
        let entry = self.lookup(instance, id).await?;
        if !matches!(entry.state.as_str(), "ready" | "failed") {
            return Err(Error::Busy);
        }
        self.store(&entry.storage_engine)?.delete(&entry.id).await?;
        self.db().remove(instance, id).await?;
        Ok(())
    }
}
