mod stream;
use super::instances::{InstanceActionError, InstanceService, ManagedError};
use crate::env::Env;
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
pub use stream::{Progress, Transfer};
use thiserror::Error;
use tokio::{
    sync::Semaphore,
    time::{Instant, timeout_at},
};

static WORKER: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/",
    env!("WORKER_TARGET"),
    "/release/vnode-file-worker"
));

#[derive(Debug, Error)]
pub enum Error {
    #[error("Use an absolute guest path without traversal, reserved components or symlinks")]
    InvalidPath,
    #[error("Invalid operation, file type, mode, text or archive")]
    Invalid,
    #[error("Instance, application or path not found")]
    Missing,
    #[error("Access denied by file policy or guest filesystem")]
    Denied,
    #[error("Destination exists or directory is not empty")]
    Conflict,
    #[error("File size, operation or directory limit exceeded")]
    Limit,
    #[error("Guest storage is full")]
    Full,
    #[error("File operation timed out")]
    Timeout,
    #[error("Instance must be ready and running")]
    Offline,
    #[error("Too many concurrent file operations")]
    Busy,
    #[error("Guest file operation failed")]
    Guest,
    #[error("File transfer interrupted")]
    Interrupted,
}

impl From<vnode_incus::ExecError> for Error {
    fn from(error: vnode_incus::ExecError) -> Self {
        tracing::warn!(%error,"Incus file stream failed");
        match error {
            vnode_incus::ExecError::ConnectTimeout => Self::Timeout,
            vnode_incus::ExecError::Incus(e) if e.is_timeout() => Self::Timeout,
            _ => Self::Guest,
        }
    }
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Create,
    Mkdir,
    Move,
    Copy,
    Chmod,
    Delete,
    Compress,
    Extract,
    #[serde(skip)]
    List,
    #[serde(skip)]
    Upload,
    #[serde(skip)]
    Download,
    #[serde(skip)]
    Text,
    #[serde(skip)]
    Backup,
    #[serde(skip)]
    Restore,
}

impl Action {
    pub fn reports_progress(self) -> bool {
        matches!(self, Self::Copy | Self::Compress | Self::Extract)
    }
    fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Mkdir => "mkdir",
            Self::Move => "move",
            Self::Copy => "copy",
            Self::Chmod => "chmod",
            Self::Delete => "delete",
            Self::Compress => "compress",
            Self::Extract => "extract",
            Self::List => "list",
            Self::Upload => "upload",
            Self::Download => "download",
            Self::Text => "text",
            Self::Backup => "backup",
            Self::Restore => "restore",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub action: Action,
    pub path: String,
    pub application_id: Option<String>,
    pub destination: Option<String>,
    pub mode: Option<String>,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default)]
    pub recursive: bool,
}

#[derive(Deserialize, Serialize)]
pub struct Entry {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    mode: String,
    size_bytes: u64,
    uid: u32,
    gid: u32,
    modified_at: i64,
}

pub(crate) fn path(value: &str, allow_root: bool) -> Result<&str, Error> {
    if value == "/" && allow_root {
        return Ok(".");
    }
    let value = value.strip_prefix('/').ok_or(Error::InvalidPath)?;
    if value.len() > 4095
        || value.split('/').count() > 64
        || value.split('/').any(|p| {
            matches!(p, "" | "." | "..")
                || p.starts_with(".vnode-files-")
                || p.len() > 255
                || p.contains('\\')
                || p.chars().any(char::is_control)
        })
    {
        return Err(Error::InvalidPath);
    }
    Ok(value)
}

pub struct FileService {
    instances: Arc<InstanceService>,
    root: String,
    require_app: bool,
    pub upload_bytes: u64,
    operation_bytes: u64,
    timeout: Duration,
    slots: Arc<Semaphore>,
}

impl FileService {
    pub fn new(instances: Arc<InstanceService>, env: &Env) -> Result<Self, Error> {
        let root = env.vnode_files_root.as_deref().unwrap_or("/");
        path(root, true)?;
        Ok(Self {
            instances,
            root: root.into(),
            require_app: env.vnode_files_require_app,
            upload_bytes: env.vnode_files_upload_bytes.map_or(1 << 30, Into::into),
            operation_bytes: env.vnode_files_operation_bytes.map_or(2 << 30, Into::into),
            timeout: Duration::from_secs(
                env.vnode_files_timeout_seconds
                    .map_or(300, |n| n.get().into()),
            ),
            slots: Arc::new(Semaphore::new(16)),
        })
    }

    async fn scope(&self, id: &str, app: Option<&str>) -> Result<String, Error> {
        let Some(app) = app else {
            if self.require_app {
                return Err(Error::Denied);
            }
            return Ok(self.root.clone());
        };
        let record = self
            .instances
            .load_application(id, app)
            .await
            .map_err(|e| match e {
                ManagedError::NotFound => Error::Missing,
                _ => Error::Guest,
            })?;
        let root = record.config.working_directory;
        let root = root
            .strip_suffix('/')
            .filter(|v| !v.is_empty())
            .unwrap_or(&root);
        path(root, true)?;
        if !std::path::Path::new(root).starts_with(&self.root) {
            return Err(Error::Denied);
        }
        Ok(root.to_owned())
    }

    pub async fn start(&self, id: &str, r: Request) -> Result<Transfer, Error> {
        let deadline = Instant::now() + self.timeout;
        timeout_at(deadline, self.open(id, r, deadline, None))
            .await
            .map_err(|_| Error::Timeout)?
    }

    // Only the backup service can use these worker operations. A normal file
    // request cannot ask for the longer deadline or larger byte budget.
    pub(crate) async fn archive(
        &self,
        id: &str,
        application_id: Option<String>,
        selection: Option<&str>,
        destination: Option<&str>,
        max: u64,
    ) -> Result<Transfer, Error> {
        let deadline = Instant::now() + Duration::from_secs(3600);
        let request = Request {
            action: if destination.is_some() {
                Action::Restore
            } else {
                Action::Backup
            },
            path: destination.unwrap_or("/").into(),
            application_id,
            destination: None,
            mode: None,
            overwrite: false,
            recursive: false,
        };
        timeout_at(
            deadline,
            self.open(id, request, deadline, Some((selection.unwrap_or(""), max))),
        )
        .await
        .map_err(|_| Error::Timeout)?
    }

    async fn open(
        &self,
        id: &str,
        r: Request,
        deadline: Instant,
        archive: Option<(&str, u64)>,
    ) -> Result<Transfer, Error> {
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        let action = r.action;
        let source = path(&r.path, matches!(action, Action::List | Action::Backup))?;
        let destination = r
            .destination
            .as_deref()
            .map(|p| path(p, false))
            .transpose()?;
        if destination.is_some()
            != matches!(
                action,
                Action::Move | Action::Copy | Action::Compress | Action::Extract
            )
            || r.recursive && action != Action::Delete
            || r.overwrite
                && !matches!(
                    action,
                    Action::Create
                        | Action::Upload
                        | Action::Move
                        | Action::Copy
                        | Action::Compress
                )
            || action == Action::Chmod && r.mode.is_none()
            || r.mode.is_some()
                && !matches!(
                    action,
                    Action::Chmod | Action::Create | Action::Mkdir | Action::Upload
                )
        {
            return Err(Error::Invalid);
        }
        let mode = r.mode.as_deref().unwrap_or(if action == Action::Mkdir {
            "0755"
        } else {
            "0644"
        });
        if !(3..=4).contains(&mode.len())
            || !mode.bytes().all(|b| matches!(b, b'0'..=b'7'))
            || mode.len() == 4 && !mode.starts_with('0')
        {
            return Err(Error::Invalid);
        }
        let name = self
            .instances
            .running_target(id)
            .await
            .map_err(|e| match e {
                InstanceActionError::NotFound => Error::Missing,
                InstanceActionError::Pleccative | InstanceActionError::NotRunning => Error::Offline,
                _ => {
                    tracing::error!(%e,"File target lookup failed");
                    Error::Guest
                }
            })?;
        let root = self.scope(id, r.application_id.as_deref()).await?;
        let executable = format!("/.vnode-files-{}", uuid::Uuid::new_v4().simple());
        let limit = if let Some((_, max)) = archive {
            max
        } else if action == Action::Upload {
            self.upload_bytes
        } else {
            self.operation_bytes
        };
        let args = [
            executable.clone(),
            action.name().into(),
            root,
            source.into(),
            archive
                .map(|(selection, _)| selection)
                .or(destination)
                .unwrap_or("")
                .into(),
            r.overwrite.to_string(),
            if r.mode.is_none() && matches!(action, Action::Upload | Action::Create) {
                String::new()
            } else {
                mode.into()
            },
            limit.to_string(),
            uuid::Uuid::new_v4().simple().to_string(),
            r.recursive.to_string(),
        ];
        let client = &self.instances.incus;
        client
            .upload_instance_file(&name, &executable, WORKER)
            .await
            .map_err(|error| {
                tracing::warn!(%error,"Cannot prepare guest file operation");
                if error.is_timeout() {
                    Error::Timeout
                } else {
                    Error::Guest
                }
            })?;
        let mut session = match client
            .open_exec_stream(&name, &args, Duration::from_secs(15))
            .await
        {
            Ok(s) => s,
            Err(error) => {
                let _ = client.remove_instance_file(&name, &executable).await;
                return Err(error.into());
            }
        };
        let input = matches!(action, Action::Upload | Action::Restore);
        if !input {
            session.finish_input().await?;
        }
        let wire_limit = if archive.is_some() {
            limit.saturating_add(128 << 20)
        } else {
            limit
        };
        let mut transfer = Transfer::new(session, deadline, wire_limit, permit);
        if input {
            transfer.ready().await?;
        }
        Ok(transfer)
    }
}

#[test]
fn rejects_ambiguous_or_reserved_paths() {
    for p in [
        "relative",
        "/",
        "/../x",
        "/a/./b",
        "/a//b",
        "/a/",
        "/.vnode-files-abc",
        "/a\0b",
        "/a\\b",
    ] {
        assert!(path(p, false).is_err(), "{p}");
    }
    assert_eq!(path("/", true).unwrap(), ".");
    assert_eq!(path("/a/b c", false).unwrap(), "a/b c");
}
