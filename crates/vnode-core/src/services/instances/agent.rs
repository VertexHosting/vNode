use std::{
    collections::HashSet, env, fs, os::unix::fs::PermissionsExt, path::PathBuf, sync::Mutex,
    time::Duration,
};

use serde::Serialize;
use sha2::{Digest, Sha256};
use vnode_agent::{PROTOCOL_VERSION, VersionInfo};

use super::{CommandOutput, InstanceActionError, InstanceService, ManagedError};

pub(super) const AGENT: &str = "/usr/local/lib/vnode-agent/vnode-agent";
const AGENT_UNIT: &str = "[Unit]\nDescription=vNode guest agent setup\n\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/usr/local/lib/vnode-agent/vnode-agent boot\n\n[Install]\nWantedBy=multi-user.target\n";
const UNIT_PATH: &str = "/etc/systemd/system/vnode-agent.service";
const MAX_ARTIFACT: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy)]
pub enum AgentChange {
    Install,
    Repair,
    Update,
    Remove,
}

#[derive(Serialize)]
pub struct AgentStatus {
    pub state: &'static str,
    pub version: Option<String>,
    pub protocol: Option<u32>,
}

impl AgentStatus {
    fn new(state: &'static str) -> Self {
        Self {
            state,
            version: None,
            protocol: None,
        }
    }
}

pub(super) struct ChangeGuard<'a> {
    set: &'a Mutex<HashSet<String>>,
    id: String,
}

impl<'a> ChangeGuard<'a> {
    pub(super) fn acquire(set: &'a Mutex<HashSet<String>>, id: &str) -> Result<Self, ManagedError> {
        if !set
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(id.into())
        {
            return Err(ManagedError::Busy);
        }
        Ok(Self { set, id: id.into() })
    }
}

impl Drop for ChangeGuard<'_> {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.id);
    }
}

impl InstanceService {
    pub async fn agent_status(&self, id: &str) -> Result<AgentStatus, ManagedError> {
        match self.running_target(id).await {
            Ok(name) => self.probe_agent(&name).await,
            Err(InstanceActionError::NotRunning) => Ok(AgentStatus::new("offline")),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn change_agent(
        &self,
        id: &str,
        change: AgentChange,
    ) -> Result<AgentStatus, ManagedError> {
        let _installation = self.idle_installation(id).await?;
        let _guard = ChangeGuard::acquire(&self.agent_changes, id)?;
        let name = self.running_target(id).await?;
        match change {
            AgentChange::Remove => {
                self.guest(&name, REMOVE, &[AGENT, UNIT_PATH], 30).await?;
                Ok(AgentStatus::new("missing"))
            }
            AgentChange::Install => self.ensure_agent(&name).await,
            AgentChange::Repair | AgentChange::Update => self.install_agent(&name).await,
        }
    }

    pub(super) async fn ensure_agent(&self, name: &str) -> Result<AgentStatus, ManagedError> {
        let status = self.probe_agent(name).await?;
        match status.state {
            "healthy" => Ok(status),
            "missing" => self.install_agent(name).await,
            _ => Err(ManagedError::AgentUnavailable),
        }
    }

    pub(super) async fn probe_agent(&self, name: &str) -> Result<AgentStatus, ManagedError> {
        let unit_hash = format!("{:x}", Sha256::digest(AGENT_UNIT.as_bytes()));
        let reply = self
            .guest(name, PROBE, &[AGENT, UNIT_PATH, &unit_hash], 15)
            .await?;
        match reply.stdout.trim() {
            "missing" => Ok(AgentStatus::new("missing")),
            "broken" => Ok(AgentStatus::new("unhealthy")),
            value => match serde_json::from_str::<VersionInfo>(value) {
                Ok(info) if info.version.len() <= 128 => Ok(AgentStatus {
                    state: if info.protocol == PROTOCOL_VERSION && info.supports_run_as {
                        "healthy"
                    } else {
                        "incompatible"
                    },
                    version: Some(info.version),
                    protocol: Some(info.protocol),
                }),
                _ => Ok(AgentStatus::new("unhealthy")),
            },
        }
    }

    async fn install_agent(&self, name: &str) -> Result<AgentStatus, ManagedError> {
        let path = env::var_os("VNODE_AGENT_PATH")
            .map(PathBuf::from)
            .unwrap_or(env::current_exe()?.with_file_name("vnode-agent"));
        let metadata = fs::metadata(&path).map_err(|error| {
            ManagedError::Local(
                format!("Cannot read agent artifact {}: {error}", path.display()).into(),
            )
        })?;
        if !metadata.is_file()
            || metadata.len() > MAX_ARTIFACT
            || metadata.permissions().mode() & 0o022 != 0
        {
            return Err(ManagedError::Local("Agent artifact must be a regular file of at most 64 MiB with no group or world write access".into()));
        }
        let bytes = fs::read(&path)?;
        if bytes.len() as u64 > MAX_ARTIFACT {
            return Err(ManagedError::Local("Agent artifact exceeds 64 MiB".into()));
        }
        let digest = format!("{:x}", Sha256::digest(&bytes));
        if let Some(expected) = env::var_os("VNODE_AGENT_SHA256")
            && !expected
                .to_str()
                .is_some_and(|expected| digest.eq_ignore_ascii_case(expected))
        {
            return Err(ManagedError::Local(
                "Agent artifact failed the configured SHA-256 integrity check".into(),
            ));
        }

        self.guest(name, PREPARE, &[], 15).await?;
        let staged = format!(
            "/usr/local/lib/vnode-agent/.incoming-{}",
            uuid::Uuid::new_v4().simple()
        );
        let result = async {
            let size = bytes.len();
            self.incus
                .upload_instance_file(name, &staged, bytes)
                .await
                .map_err(InstanceActionError::from)?;
            let uploaded = self
                .incus
                .read_instance_file(name, &staged, size)
                .await
                .map_err(InstanceActionError::from)?;
            if format!("{:x}", Sha256::digest(&uploaded)) != digest {
                return Err(ManagedError::Local(
                    "Staged agent failed the SHA-256 integrity check".into(),
                ));
            }
            let version = self
                .guest(name, CHECK_STAGE, &[&staged, &digest], 20)
                .await?;
            let info: VersionInfo =
                serde_json::from_str(&version.stdout).map_err(|_| ManagedError::Guest)?;
            if info.protocol != PROTOCOL_VERSION || !info.supports_run_as {
                return Err(ManagedError::AgentUnavailable);
            }
            self.guest(
                name,
                ACTIVATE,
                &[&staged, &digest, AGENT, UNIT_PATH, AGENT_UNIT],
                50,
            )
            .await?;
            let status = self.probe_agent(name).await?;
            if status.state != "healthy" {
                return Err(ManagedError::AgentUnavailable);
            }
            Ok(status)
        }
        .await;
        if result.is_err() {
            let _ = self.guest(name, "rm -f -- \"$1\"", &[&staged], 10).await;
        }
        result
    }

    async fn guest(
        &self,
        name: &str,
        script: &str,
        args: &[&str],
        seconds: u64,
    ) -> Result<CommandOutput, ManagedError> {
        let command = ["/bin/sh", "-ec", script, "vnode-agent"]
            .into_iter()
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let reply = self
            .collect_exec(name, &command, &[], Duration::from_secs(seconds))
            .await
            .inspect_err(|error| {
                let phase = match script {
                    PROBE => "check health",
                    PREPARE => "prepare installation",
                    CHECK_STAGE => "check staged artifact",
                    ACTIVATE => "activate installation",
                    REMOVE => "remove installation",
                    _ => "clean up staging",
                };
                tracing::warn!(instance = name, phase, %error, "Agent maintenance command failed");
            })?;
        if reply.exit_code == 0 && !reply.truncated {
            Ok(reply)
        } else {
            Err(ManagedError::Guest)
        }
    }
}

const PROBE: &str = r#"
if [ ! -e "$1" ] && [ ! -e "$2" ]; then echo missing; exit; fi
if ! [ -x "$1" ] || ! [ -f "$2" ] || ! command -v sha256sum >/dev/null; then echo broken; exit; fi
actual=$(sha256sum "$2")
if [ "${actual%% *}" != "$3" ] || ! systemctl is-enabled --quiet vnode-agent.service || ! systemctl is-active --quiet vnode-agent.service; then echo broken; exit; fi
"$1" version 2>/dev/null || echo broken
"#;

const PREPARE: &str = r#"
test -d /run/systemd/system
command -v sha256sum >/dev/null
command -v flock >/dev/null
install -d -m 0755 /usr/local/lib/vnode-agent
"#;

const CHECK_STAGE: &str = r#"
actual=$(sha256sum "$1")
test "${actual%% *}" = "$2"
"$1" version
"#;

const ACTIVATE: &str = r#"
exec 9>/usr/local/lib/vnode-agent/.install.lock
flock -n 9
actual=$(sha256sum "$1")
test "${actual%% *}" = "$2"
temporary=$(mktemp /etc/systemd/system/.vnode-agent.XXXXXX)
previous="$1.previous"
previous_unit="$temporary.previous"
published=0
success=0
cleanup() {
    if [ "$published" = 1 ] && [ "$success" = 0 ]; then
        if [ -e "$previous" ]; then mv -fT -- "$previous" "$3"; else rm -f -- "$3"; fi
        if [ -e "$previous_unit" ]; then mv -fT -- "$previous_unit" "$4"; else rm -f -- "$4"; fi
        systemctl daemon-reload || true
    fi
    rm -f -- "$1" "$previous" "$temporary" "$previous_unit"
}
trap 'cleanup "$@"' EXIT
if [ -f "$3" ]; then ln -- "$3" "$previous"; fi
if [ -f "$4" ]; then ln -- "$4" "$previous_unit"; fi
printf '%s' "$5" > "$temporary"
chmod 0644 "$temporary"
published=1
mv -fT -- "$1" "$3"
mv -fT -- "$temporary" "$4"
"$3" boot
systemctl --no-reload enable vnode-agent.service
systemctl daemon-reload
systemctl start vnode-agent.service
success=1
"#;

const REMOVE: &str = r#"
if [ ! -d /usr/local/lib/vnode-agent ] && [ ! -e "$2" ]; then exit; fi
install -d /usr/local/lib/vnode-agent
exec 9>/usr/local/lib/vnode-agent/.install.lock
flock -n 9
if [ -e "$2" ]; then
    systemctl stop vnode-agent.service || true
    systemctl disable vnode-agent.service || rm -f /etc/systemd/system/multi-user.target.wants/vnode-agent.service
fi
rm -f -- "$1" "$2"
systemctl daemon-reload
"#;
