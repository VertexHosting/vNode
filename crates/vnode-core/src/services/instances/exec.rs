use std::time::Duration;

use serde::Serialize;
use vnode_incus::ExecError;

use super::{InstanceActionError, InstanceService};

pub use vnode_incus::{ExecOutput, ExecSession, InteractiveSession};

const COMMAND_TIMEOUT: u16 = 30;
const MAX_STDIN: usize = 512 * 1024;
const OUTPUT_LIMIT: usize = 1024 * 1024;

#[derive(Serialize)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

impl InstanceService {
    pub async fn execute(
        &self,
        id: &str,
        command: &[String],
        stdin: &str,
        timeout_seconds: Option<u16>,
    ) -> Result<CommandOutput, InstanceActionError> {
        if command.first().is_none_or(String::is_empty)
            || command.iter().any(|arg| arg.contains('\0'))
            || command.iter().map(|arg| arg.len() + 1).sum::<usize>() > 64 * 1024
        {
            return Err(InstanceActionError::InvalidInput(
                "Provide a command up to 64 KiB with a nonempty executable",
            ));
        }

        if stdin.len() > MAX_STDIN {
            return Err(InstanceActionError::InvalidInput(
                "Exec input exceeds 512 KiB",
            ));
        }
        let seconds = timeout_seconds.unwrap_or(COMMAND_TIMEOUT);
        if !(1..=310).contains(&seconds) {
            return Err(InstanceActionError::InvalidInput(
                "Exec timeout must be between 1 and 310 seconds",
            ));
        }

        let name = self.running_target(id).await?;
        let limit = Duration::from_secs(u64::from(seconds));
        self.collect_exec(&name, command, stdin.as_bytes(), limit)
            .await
    }

    pub(super) async fn collect_exec(
        &self,
        name: &str,
        command: &[String],
        input: &[u8],
        limit: Duration,
    ) -> Result<CommandOutput, InstanceActionError> {
        tokio::time::timeout(limit, async {
            let mut session = self
                .incus
                .open_exec_with_input(name, command, input)
                .await
                .map_err(map_exec_error)?;
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let mut truncated = false;
            while let Some(output) = session.next_output().await? {
                let (buffer, bytes) = match output {
                    ExecOutput::Stdout(bytes) => (&mut stdout, bytes),
                    ExecOutput::Stderr(bytes) => (&mut stderr, bytes),
                };
                let count = bytes.len().min(OUTPUT_LIMIT - buffer.len());
                buffer.extend_from_slice(&bytes[..count]);
                truncated |= count < bytes.len();
            }
            Ok(CommandOutput {
                exit_code: session.exit_code().await?,
                stdout: String::from_utf8_lossy(&stdout).into_owned(),
                stderr: String::from_utf8_lossy(&stderr).into_owned(),
                truncated,
            })
        })
        .await
        .map_err(|_| InstanceActionError::ExecTimeout)?
    }

    pub async fn terminal(
        &self,
        id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<InteractiveSession, InstanceActionError> {
        if !(1..=1000).contains(&cols) || !(1..=1000).contains(&rows) {
            return Err(InstanceActionError::InvalidInput(
                "Terminal dimensions must be between 1 and 1000",
            ));
        }
        let name = self.running_target(id).await?;
        self.incus
            .open_terminal(&name, &["/bin/sh".into(), "-l".into()], cols, rows)
            .await
            .map_err(map_exec_error)
    }

    pub async fn open_log_stream(
        &self,
        id: &str,
        path: String,
        lines: u16,
    ) -> Result<ExecSession, InstanceActionError> {
        if !path.starts_with('/') || path.contains('\0') || path.len() > 4096 || lines > 1000 {
            return Err(InstanceActionError::InvalidInput(
                "Use an absolute guest path and request at most 1000 lines",
            ));
        }

        self.open_guest_exec(
            id,
            &[
                "tail".into(),
                "-n".into(),
                lines.to_string(),
                "-F".into(),
                "--".into(),
                path,
            ],
        )
        .await
    }

    async fn open_guest_exec(
        &self,
        id: &str,
        command: &[String],
    ) -> Result<ExecSession, InstanceActionError> {
        let name = self.running_target(id).await?;
        self.incus
            .open_exec(&name, command)
            .await
            .map_err(map_exec_error)
    }

    pub(crate) async fn running_target(&self, id: &str) -> Result<String, InstanceActionError> {
        let name = self.action_target(id).await?;
        let details = self
            .incus
            .instance_details(&name)
            .await?
            .ok_or(InstanceActionError::NotFound)?;
        if details.status != "Running" {
            return Err(InstanceActionError::NotRunning);
        }
        Ok(name)
    }
}

fn map_exec_error(error: ExecError) -> InstanceActionError {
    match error {
        ExecError::Incus(error) if error.is_not_found() => InstanceActionError::NotFound,
        ExecError::ConnectTimeout => InstanceActionError::ExecTimeout,
        error => error.into(),
    }
}
