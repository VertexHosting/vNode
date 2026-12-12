use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const MAX_INPUT: usize = 8192;
pub const MAX_CONFIG: usize = 32 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationConfig {
    pub user: Option<String>,
    pub group: Option<String>,
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub working_directory: String,
    #[serde(default)]
    pub environment: BTreeMap<String, String>,
    #[serde(default)]
    pub shutdown: Shutdown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Shutdown {
    pub timeout_seconds: u16,
    pub signal: StopSignal,
    pub stdin: Option<String>,
}

impl Default for Shutdown {
    fn default() -> Self {
        Self {
            timeout_seconds: 15,
            signal: StopSignal::Term,
            stdin: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StopSignal {
    #[default]
    Term,
    Int,
}

impl ApplicationConfig {
    pub fn validate(&self) -> Result<(), &'static str> {
        vertex_blueprint::validate_identity(self.user.as_deref(), self.group.as_deref())
            .map_err(|_| "Use a non-root application user and optional group")?;
        if self.name.trim().is_empty()
            || self.name.len() > 100
            || self.name.chars().any(char::is_control)
        {
            return Err("Use a nonempty application name of at most 100 bytes");
        }
        if self.command.trim().is_empty()
            || self.command.contains('\0')
            || self.args.iter().any(|arg| arg.contains('\0'))
        {
            return Err("Use a nonempty command and arguments without NUL bytes");
        }
        if !self.working_directory.starts_with('/') || self.working_directory.contains('\0') {
            return Err("Use an absolute guest working directory");
        }
        if self
            .environment
            .iter()
            .any(|(key, value)| key.is_empty() || key.contains(['=', '\0']) || value.contains('\0'))
        {
            return Err("Invalid application environment variable");
        }
        if !(1..=60).contains(&self.shutdown.timeout_seconds)
            || self
                .shutdown
                .stdin
                .as_ref()
                .is_some_and(|text| text.len() >= MAX_INPUT)
        {
            return Err(
                "Use a shutdown timeout of 1–60 seconds and a stdin command shorter than 8 KiB",
            );
        }
        if serde_json::to_vec(self).map_or(true, |data| data.len() > MAX_CONFIG) {
            return Err("Application configuration must fit within 32 KiB");
        }
        Ok(())
    }
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Start,
    Stop,
    Restart,
    Kill,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Status {
        id: String,
    },
    Start {
        id: String,
        config: ApplicationConfig,
    },
    Stop {
        id: String,
    },
    Restart {
        id: String,
        config: ApplicationConfig,
    },
    Kill {
        id: String,
    },
    Input {
        id: String,
        data: String,
    },
    Remove {
        id: String,
    },
}

#[derive(Serialize, Deserialize)]
pub struct VersionInfo {
    #[serde(default)]
    pub supports_run_as: bool,
    pub version: String,
    pub protocol: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status {
    pub state: String,
    pub exit_code: Option<i32>,
}

#[derive(Serialize, Deserialize)]
pub struct ConsoleOutput {
    pub stream: Stream,
    pub data: String,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stream {
    Stdout,
    Stderr,
}
