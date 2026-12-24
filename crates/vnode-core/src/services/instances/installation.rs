use std::{sync::Arc, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Serialize;
use tokio::{
    task::JoinSet,
    time::{self, Instant, MissedTickBehavior},
};
use vertex_blueprint::{ResolvedApplication, ResolvedInstallation};
use vnode_agent::{Request, Shutdown};
use vnode_db::{
    DbError,
    repositories::installations::{InstallConfig, InstallJob, InstallStatus, QueueResult},
};

use super::{
    ApplicationConfig, ExecOutput, InstanceActionError, InstancePowerAction, InstanceService,
    ProvisioningStatus, agent::ChangeGuard, applications::encode,
};

pub use vertex_blueprint::{Instructions, MAX_INSTRUCTIONS_BODY};

const MAX_WORKERS: usize = 4;
const MAX_OUTPUT: usize = 64 * 1024;
const READINESS: Duration = Duration::from_secs(75);
const SHORT_COMMAND: Duration = Duration::from_secs(12);

#[derive(Serialize)]
pub struct InstallationStatus {
    pub blueprint: vertex_blueprint::BlueprintReference,
    pub application_id: Option<String>,
    pub attempt: String,
    pub state: String,
    pub stage: String,
    pub output: String,
    pub truncated: bool,
    pub message: Option<String>,
    pub updated_at: String,
}

impl From<InstallStatus> for InstallationStatus {
    fn from(value: InstallStatus) -> Self {
        Self {
            blueprint: vertex_blueprint::BlueprintReference {
                identifier: value.identifier,
                version: value.version,
            },
            application_id: value.application_id,
            attempt: value.attempt,
            state: value.state,
            stage: value.stage,
            output: value.output,
            truncated: value.truncated,
            message: value.message,
            updated_at: value.updated_at,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum InstallationError {
    #[error("{0}")]
    Invalid(String),
    #[error("No installation configuration exists for this instance")]
    Missing,
    #[error(transparent)]
    Instance(#[from] InstanceActionError),
    #[error(transparent)]
    Database(#[from] DbError),
}

impl InstanceService {
    pub async fn installation_status(
        &self,
        id: &str,
    ) -> Result<Option<InstallationStatus>, InstallationError> {
        self.record(id).await?;
        Ok(self.db.installations.status(id).await?.map(Into::into))
    }

    pub async fn reinstall(
        &self,
        id: &str,
        replacement: Option<Instructions>,
    ) -> Result<String, InstallationError> {
        let instructions = replacement.as_ref().map(serialize).transpose()?;
        let _guard = self.idle_installation(id).await?;
        if self.db.backups.active(id).await? {
            return Err(InstanceActionError::ResourceConflict(
                "Wait for the backup or restore to finish before reinstalling",
            )
            .into());
        }
        let record = self.record(id).await?;
        if !matches!(record.status, ProvisioningStatus::Ready) {
            return Err(InstallationError::Invalid(
                "The Incus instance must be ready before reinstalling".into(),
            ));
        }
        let details = self
            .incus
            .instance_details(&record.incus_name)
            .await
            .map_err(InstanceActionError::from)?
            .ok_or(InstanceActionError::NotFound)?;
        if details.ephemeral {
            return Err(InstallationError::Invalid(
                "Ephemeral instances cannot be provisioned".into(),
            ));
        }

        let attempt = uuid::Uuid::new_v4().simple().to_string();
        match self
            .db
            .installations
            .queue(id, &attempt, instructions.as_ref())
            .await?
        {
            QueueResult::Queued => Ok(attempt),
            QueueResult::Missing => Err(InstallationError::Missing),
            QueueResult::Busy => Err(InstanceActionError::Installing.into()),
        }
    }

    pub(super) async fn idle_installation(
        &self,
        id: &str,
    ) -> Result<ChangeGuard<'_>, InstanceActionError> {
        let guard = ChangeGuard::acquire(&self.installation_changes, id)
            .map_err(|_| InstanceActionError::Installing)?;
        if self.db.installations.active(id).await? {
            return Err(InstanceActionError::Installing);
        }
        Ok(guard)
    }

    pub async fn track_installations(self: Arc<Self>) {
        let mut jobs = JoinSet::new();
        let mut interval = time::interval(Duration::from_secs(2));
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    let available = MAX_WORKERS - jobs.len();
                    if available == 0 { continue; }
                    match self.db.installations.queued(available as u32).await {
                        Ok(queued) => for id in queued {
                            let service = self.clone();
                            jobs.spawn(async move { service.process_installation(id).await; });
                        },
                        Err(error) => tracing::warn!(%error, "Could not read the installation queue"),
                    }
                }
                Some(result) = jobs.join_next(), if !jobs.is_empty() => {
                    if let Err(error) = result {
                        tracing::error!(%error, "Installation worker exited unexpectedly");
                    }
                }
            }
        }
    }

    async fn process_installation(&self, id: String) {
        let Ok(_guard) = ChangeGuard::acquire(&self.installation_changes, &id) else {
            return;
        };
        let job = match self.db.installations.claim(&id).await {
            Ok(Some(job)) => job,
            Ok(None) => return,
            Err(error) => {
                tracing::error!(instance_id = id, %error, "Could not claim the installation");
                return;
            }
        };
        let failure = self.install(&id, &job).await.err();
        if let Err(error) = self
            .db
            .installations
            .finish(&id, &job.attempt, failure.as_deref())
            .await
        {
            tracing::error!(instance_id = id, %error, "Could not save the installation result");
        }
    }

    async fn install(&self, id: &str, job: &InstallJob) -> Result<(), String> {
        let instructions: Instructions = serde_json::from_str(&job.instructions)
            .map_err(|_| "Stored installation is invalid")?;
        let record = self
            .record(id)
            .await
            .map_err(|_| "Could not find the Incus instance")?;
        if matches!(record.status, ProvisioningStatus::Failed) {
            return Err("Incus instance creation failed".into());
        }
        let name = record.incus_name;
        let details = self
            .incus
            .instance_details(&name)
            .await
            .map_err(|_| "Could not look up the Incus instance")?
            .ok_or("Incus instance not found")?;
        if details.status == "Stopped" {
            let _guard = self.networking.guard().await;
            self.networking
                .check_start(id)
                .await
                .map_err(|error| error.to_string())?;
            self.incus
                .change_instance_power(&name, InstancePowerAction::Start)
                .await
                .map_err(|error| format!("Could not start the Incus instance: {error}"))?;
        } else if details.status != "Running" {
            return Err("The Incus instance is neither stopped nor running".into());
        }

        self.install_stage(id, job, "waiting_for_guest").await?;
        let applications = instructions
            .ordered_applications()
            .map_err(|error| error.to_string())?;
        let network_environment = self
            .networking
            .environment(id)
            .await
            .map_err(|_| "Could not read the applied networking allocations")?;
        let existing = self
            .db
            .applications
            .list(id)
            .await
            .map_err(|_| "Could not read managed applications")?;
        let mut records = Vec::new();
        let mut startup = Vec::new();
        for application in applications {
            let app_id = application.id(id);
            let mut config = app_config(application);
            // Allocation variables only belong to the running process.
            records.push(
                encode(&app_id, &config).map_err(|_| "Could not encode the managed application")?,
            );
            if application.start_automatically {
                config.environment.extend(network_environment.clone());
                config
                    .validate()
                    .map_err(|error| format!("{}: {error}", application.name))?;
                startup.push((app_id, config));
            }
        }
        let mut stop_ids = Vec::new();
        // Stop dependents first. A reinstall only touches keys declared by this package.
        for record in records.iter().rev() {
            if existing.iter().any(|app| app.id == record.id) {
                stop_ids.push(record.id.clone());
            }
        }
        // Preserve the original installer-only behavior for the reserved primary slot.
        if records.is_empty() && existing.iter().any(|app| app.id == id) {
            stop_ids.push(id.to_owned());
        }
        let needs_systemd = !stop_ids.is_empty() || !records.is_empty();
        let ready_command = if needs_systemd {
            strings(&[
                "/bin/sh",
                "-ec",
                "test -d /run/systemd/system && systemctl show -p SystemState >/dev/null",
            ])
        } else {
            strings(&["/bin/true"])
        };
        time::timeout(READINESS, async {
            loop {
                if self
                    .collect_exec(&name, &ready_command, &[], SHORT_COMMAND)
                    .await
                    .is_ok_and(|reply| reply.exit_code == 0)
                {
                    break;
                }
                time::sleep(Duration::from_secs(1)).await;
            }
        })
        .await
        .map_err(|_| "Guest command execution or systemd did not become ready")?;
        self.apply_profile_mtu(&details).await;

        if !stop_ids.is_empty() {
            self.install_stage(id, job, "stopping_application").await?;
            // A missing agent can be reinstalled. An unhealthy agent requires explicit repair.
            self.ensure_agent(&name)
                .await
                .map_err(|_| "Could not ensure the agent before stopping the application")?;
            for app_id in stop_ids {
                self.agent_rpc(&name, Request::Stop { id: app_id })
                    .await
                    .map_err(|_| "Could not stop a managed application")?;
            }
        }

        if let Some(config) = &instructions.installation {
            self.install_stage(id, job, "transferring_assets").await?;
            let dir = format!("/run/vnode-install-{}", job.attempt);
            self.install_command(&name, &[
                "/bin/sh", "-ec",
                r#"test -x /usr/bin/timeout && test -x /usr/bin/base64 && /usr/bin/flock -n /run/lock/vnode-installation.lock /bin/true && mkdir -m 0700 -- "$1""#,
                "vnode-install", &dir,
            ]).await?;
            let result = self
                .install_script(id, job, &name, &dir, config, &network_environment)
                .await;
            let _ = self
                .install_command(&name, &["/bin/rm", "-rf", "--", &dir])
                .await;
            result?;
        }

        if !records.is_empty() {
            self.install_stage(id, job, "configuring_agent").await?;
            self.ensure_agent(&name)
                .await
                .map_err(|_| "Could not install or verify vnode-agent")?;
            self.install_stage(id, job, "registering_application")
                .await?;
            self.db
                .applications
                .save_provisioned(id, &records)
                .await
                .map_err(|_| "Could not save managed applications")?;
        }
        if !startup.is_empty() {
            self.install_stage(id, job, "starting_application").await?;
            for (app_id, config) in startup {
                let app_name = config.name.clone();
                let status = self.agent_rpc(&name, Request::Start { id: app_id, config }).await
                    .map_err(|_| format!("Could not start {app_name}. Check the guest account, group and permissions"))?;
                if !matches!(status.state.as_str(), "starting" | "running") {
                    return Err(format!("{app_name} exited during startup"));
                }
            }
        }
        Ok(())
    }

    async fn install_stage(&self, id: &str, job: &InstallJob, stage: &str) -> Result<(), String> {
        self.db
            .installations
            .stage(id, &job.attempt, stage)
            .await
            .map_err(|_| "Could not save installation progress".into())
    }

    async fn install_command(&self, name: &str, command: &[&str]) -> Result<(), String> {
        let reply = self
            .collect_exec(name, &strings(command), &[], SHORT_COMMAND)
            .await
            .map_err(|_| "Could not prepare or clean up guest staging")?;
        if reply.exit_code != 0 {
            return Err("Guest staging command failed".into());
        }
        Ok(())
    }

    async fn install_script(
        &self,
        id: &str,
        job: &InstallJob,
        name: &str,
        dir: &str,
        config: &ResolvedInstallation,
        network_environment: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), String> {
        let assets = config
            .decode_assets()
            .map_err(|_| "Stored installation assets are invalid")?;
        let asset_root = format!("{dir}/Assets");
        self.install_command(name, &["/bin/mkdir", "-m", "0700", "--", &asset_root])
            .await?;
        let script = format!("{dir}/Install");
        self.incus
            .upload_instance_file(name, &script, config.script.as_bytes().to_vec())
            .await
            .map_err(|_| "Could not transfer the installation script")?;
        for (path, data) in assets {
            let path = format!("{dir}/Assets/{path}");
            if let Some((parent, _)) = path.rsplit_once('/') {
                self.install_command(name, &["/bin/mkdir", "-p", "--", parent])
                    .await?;
            }
            self.incus
                .upload_instance_file(name, &path, data)
                .await
                .map_err(|_| "Could not transfer an installation asset")?;
        }
        self.install_stage(id, job, "running_script").await?;
        let timeout = format!("{}s", config.timeout_seconds);
        let command = strings(&[
            "/usr/bin/flock",
            "-n",
            "-E",
            "75",
            "/run/lock/vnode-installation.lock",
            "/usr/bin/timeout",
            "--kill-after=5s",
            &timeout,
            "/bin/sh",
            "-ec",
            INSTALL_WRAPPER,
            "vnode-install",
            &config.shell,
            &script,
            &asset_root,
        ]);
        let mut input = String::new();
        for (key, value) in config.environment.iter().chain(network_environment) {
            input.push_str(key);
            input.push(' ');
            STANDARD.encode_string(value, &mut input);
            input.push('\n');
        }

        let mut output = InstallOutput::default();
        let run = async {
            let mut session = self
                .incus
                .open_exec_with_input(name, &command, input.as_bytes())
                .await
                .map_err(|_| "Could not open the installation command")?;
            let mut flush = time::interval(Duration::from_millis(500));
            flush.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let mut changed = false;
            loop {
                tokio::select! {
                    frame = session.next_output() => match frame.map_err(|_| "Installation output was disconnected")? {
                        Some(ExecOutput::Stdout(data) | ExecOutput::Stderr(data)) => {
                            output.append(&data);
                            changed = true;
                        }
                        None => break,
                    },
                    _ = flush.tick(), if changed => {
                        output.save(self, id, job).await?;
                        changed = false;
                    }
                }
            }
            session
                .exit_code()
                .await
                .map_err(|_| "Installation command did not report an exit code")
        };
        let result = time::timeout_at(
            Instant::now() + Duration::from_secs(u64::from(config.timeout_seconds) + 10),
            run,
        )
        .await;
        output.save(self, id, job).await?;
        match result {
            Ok(Ok(0)) => Ok(()),
            Ok(Ok(124 | 137)) | Err(_) => Err("Installation script exceeded its timeout or was killed".into()),
            Ok(Ok(75)) => Err("Installation script exited with code 75 or the guest is still running another installer".into()),
            Ok(Ok(code)) => Err(format!("Installation script exited with code {code}")),
            Ok(Err(message)) => Err(message.into()),
        }
    }
}

// Variable values arrive on stdin as data, never in the guest command arguments or shell source.
const INSTALL_WRAPPER: &str = r#"
shell=$1
script=$2
assets=$3
shift 3
while IFS=' ' read -r key encoded; do
    value=$(printf '%s' "$encoded" | /usr/bin/base64 -d && printf '.')
    set -- "$@" "$key=${value%.}"
done
cd -- "$assets"
exec /usr/bin/env -- "$@" "VNODE_ASSET_DIR=$assets" "$shell" "$script"
"#;

#[derive(Default)]
struct InstallOutput {
    data: Vec<u8>,
    truncated: bool,
}

impl InstallOutput {
    fn append(&mut self, data: &[u8]) {
        let recent = &data[data.len().saturating_sub(MAX_OUTPUT)..];
        let discard = (self.data.len() + recent.len()).saturating_sub(MAX_OUTPUT);
        self.data.drain(..discard);
        self.data.extend_from_slice(recent);
        self.truncated |= discard > 0 || data.len() > MAX_OUTPUT;
    }

    async fn save(
        &self,
        service: &InstanceService,
        id: &str,
        job: &InstallJob,
    ) -> Result<(), &'static str> {
        let text = String::from_utf8_lossy(&self.data);
        let mut cutoff = text.len().saturating_sub(MAX_OUTPUT);
        while !text.is_char_boundary(cutoff) {
            cutoff += 1;
        }
        service
            .db
            .installations
            .output(
                id,
                &job.attempt,
                &text[cutoff..],
                self.truncated || cutoff > 0,
            )
            .await
            .map_err(|_| "Could not save installation output")
    }
}

pub(super) fn serialize(config: &Instructions) -> Result<InstallConfig, InstallationError> {
    config
        .validate()
        .map_err(|error| InstallationError::Invalid(error.to_string()))?;
    for application in config.application.iter().chain(&config.applications) {
        app_config(application)
            .validate()
            .map_err(|error| InstallationError::Invalid(error.into()))?;
    }
    let body = serde_json::to_string(config)
        .map_err(|_| InstallationError::Invalid("Invalid installation instructions".into()))?;
    if body.len() > MAX_INSTRUCTIONS_BODY {
        return Err(InstallationError::Invalid(
            "Installation instructions exceed the request size limit".into(),
        ));
    }
    Ok(InstallConfig {
        instructions: body,
        identifier: config.blueprint.identifier.clone(),
        version: config.blueprint.version.clone(),
    })
}

fn app_config(application: &ResolvedApplication) -> ApplicationConfig {
    ApplicationConfig {
        name: application.name.clone(),
        user: application.user.clone(),
        group: application.group.clone(),
        command: application.command.clone(),
        args: application.args.clone(),
        working_directory: application.working_directory.clone(),
        environment: application.environment.clone(),
        shutdown: Shutdown {
            stdin: application.stop_command.clone(),
            ..Shutdown::default()
        },
    }
}

fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}
