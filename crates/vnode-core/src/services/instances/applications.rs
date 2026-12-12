use std::{error::Error, time::Duration};

use serde::Serialize;
use thiserror::Error;
use vnode_agent::{MAX_INPUT, Request};
use vnode_db::{DbError, repositories::applications::ApplicationRecord};

use super::{
    ExecSession, InstanceActionError, InstanceService,
    agent::{AGENT, ChangeGuard},
};

pub use vnode_agent::{
    Action as ManagedAction, ApplicationConfig, ConsoleOutput, Status as ApplicationStatus,
};

#[derive(Debug, Error)]
pub enum ManagedError {
    #[error(transparent)]
    Instance(#[from] InstanceActionError),
    #[error("Application not found")]
    NotFound,
    #[error("{0}")]
    Invalid(&'static str),
    #[error("A management operation is already in progress")]
    Busy,
    #[error("Stop the application before removing its configuration")]
    Running,
    #[error(
        "The guest agent is missing, unhealthy or incompatible. Use its status and maintenance endpoints."
    )]
    AgentUnavailable,
    #[error(
        "The guest rejected the request. Managed applications require systemd and a compatible agent binary."
    )]
    Guest,
    #[error("Application database error: {0}")]
    Database(#[from] DbError),
    #[error("Local agent error: {0}")]
    Local(#[from] Box<dyn Error + Send + Sync>),
}

impl From<std::io::Error> for ManagedError {
    fn from(error: std::io::Error) -> Self {
        Self::Local(Box::new(error))
    }
}

#[derive(Serialize)]
pub struct Application {
    pub id: String,
    pub config: ApplicationConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<ApplicationStatus>,
}

impl InstanceService {
    pub async fn list_applications(
        &self,
        instance: &str,
    ) -> Result<Vec<Application>, ManagedError> {
        self.details_record(instance).await?;
        self.db
            .applications
            .list(instance)
            .await?
            .into_iter()
            .map(decode)
            .collect()
    }

    pub async fn create_application(
        &self,
        instance: &str,
        config: ApplicationConfig,
    ) -> Result<Application, ManagedError> {
        config.validate().map_err(ManagedError::Invalid)?;
        let _installation = self.idle_installation(instance).await?;
        let name = self.running_target(instance).await?;
        {
            let _guard = ChangeGuard::acquire(&self.agent_changes, instance)?;
            self.ensure_agent(&name).await?;
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let record = encode(&id, &config)?;
        self.db.applications.create(instance, &record).await?;
        Ok(Application {
            id,
            config,
            status: Some(stopped("stopped")),
        })
    }

    pub async fn application(&self, instance: &str, id: &str) -> Result<Application, ManagedError> {
        let mut app = self.load_application(instance, id).await?;
        app.status = Some(self.application_status(instance, id).await?);
        Ok(app)
    }

    pub async fn update_application(
        &self,
        instance: &str,
        id: &str,
        config: ApplicationConfig,
    ) -> Result<Application, ManagedError> {
        config.validate().map_err(ManagedError::Invalid)?;
        let _installation = self.idle_installation(instance).await?;
        let _guard = ChangeGuard::acquire(&self.application_changes, id)?;
        self.load_application(instance, id).await?;
        self.db
            .applications
            .update(instance, &encode(id, &config)?)
            .await?;
        Ok(Application {
            id: id.into(),
            config,
            status: None,
        })
    }

    pub async fn delete_application(&self, instance: &str, id: &str) -> Result<(), ManagedError> {
        let _installation = self.idle_installation(instance).await?;
        let _guard = ChangeGuard::acquire(&self.application_changes, id)?;
        self.load_application(instance, id).await?;
        let name = self.running_target(instance).await?;
        let state = self
            .agent_rpc(&name, Request::Status { id: id.into() })
            .await?;
        if !matches!(state.state.as_str(), "stopped" | "failed") {
            return Err(ManagedError::Running);
        }
        self.agent_rpc(&name, Request::Remove { id: id.into() })
            .await?;
        self.db.applications.delete(instance, id).await?;
        Ok(())
    }

    pub async fn application_action(
        &self,
        instance: &str,
        id: &str,
        action: ManagedAction,
    ) -> Result<ApplicationStatus, ManagedError> {
        let _installation = self.idle_installation(instance).await?;
        let _guard = ChangeGuard::acquire(&self.application_changes, id)?;
        let mut app = self.load_application(instance, id).await?;
        let name = self.running_target(instance).await?;
        if matches!(action, ManagedAction::Start | ManagedAction::Restart) {
            let _guard = ChangeGuard::acquire(&self.agent_changes, instance)?;
            self.ensure_agent(&name).await?;
            let network = self
                .networking
                .environment(instance)
                .await
                .map_err(|error| ManagedError::Local(Box::new(error)))?;
            app.config.environment.extend(network);
            app.config.validate().map_err(ManagedError::Invalid)?;
        } else if self.probe_agent(&name).await?.state != "healthy" {
            return Err(ManagedError::AgentUnavailable);
        }
        let id = id.to_owned();
        let request = match action {
            ManagedAction::Start => Request::Start {
                id,
                config: app.config,
            },
            ManagedAction::Stop => Request::Stop { id },
            ManagedAction::Restart => Request::Restart {
                id,
                config: app.config,
            },
            ManagedAction::Kill => Request::Kill { id },
        };
        self.agent_rpc(&name, request).await
    }

    pub async fn application_status(
        &self,
        instance: &str,
        id: &str,
    ) -> Result<ApplicationStatus, ManagedError> {
        self.load_application(instance, id).await?;
        let name = match self.running_target(instance).await {
            Ok(name) => name,
            Err(InstanceActionError::NotRunning) => return Ok(stopped("offline")),
            Err(error) => return Err(error.into()),
        };
        if self.probe_agent(&name).await?.state != "healthy" {
            return Ok(stopped("agent_unavailable"));
        }
        self.agent_rpc(&name, Request::Status { id: id.into() })
            .await
    }

    pub async fn application_input(
        &self,
        instance: &str,
        id: &str,
        data: String,
    ) -> Result<(), ManagedError> {
        if data.is_empty() || data.len() > MAX_INPUT {
            return Err(ManagedError::Invalid(
                "Application input must be 1–8192 bytes",
            ));
        }
        self.load_application(instance, id).await?;
        let name = self.running_target(instance).await?;
        self.agent_rpc(
            &name,
            Request::Input {
                id: id.into(),
                data,
            },
        )
        .await?;
        Ok(())
    }

    pub async fn open_application_console(
        &self,
        instance: &str,
        id: &str,
    ) -> Result<(ApplicationStatus, ExecSession), ManagedError> {
        let status = self.application_status(instance, id).await?;
        let name = self.running_target(instance).await?;
        let command = [
            "journalctl".into(),
            "--quiet".into(),
            "--no-pager".into(),
            "--output=cat".into(),
            "--lines=200".into(),
            "--follow".into(),
            format!("--unit=vnode-app-{id}.service"),
            format!("--identifier=vnode-app-{id}"),
        ];
        let session = self
            .incus
            .open_exec(&name, &command)
            .await
            .map_err(InstanceActionError::from)?;
        Ok((status, session))
    }

    pub(crate) async fn load_application(
        &self,
        instance: &str,
        id: &str,
    ) -> Result<Application, ManagedError> {
        self.details_record(instance).await?;
        if !vnode_agent::valid_id(id) {
            return Err(ManagedError::NotFound);
        }
        let record = self
            .db
            .applications
            .get(instance, id)
            .await?
            .ok_or(ManagedError::NotFound)?;
        decode(record)
    }

    async fn details_record(&self, instance: &str) -> Result<(), ManagedError> {
        if self.provisioning_status(instance).await?.is_none() {
            return Err(InstanceActionError::NotFound.into());
        }
        Ok(())
    }

    pub(super) async fn agent_rpc(
        &self,
        name: &str,
        request: Request,
    ) -> Result<ApplicationStatus, ManagedError> {
        let json =
            serde_json::to_vec(&request).map_err(|error| ManagedError::Local(Box::new(error)))?;
        let reply = self
            .collect_exec(
                name,
                &[AGENT.into(), "rpc".into()],
                &json,
                Duration::from_secs(135),
            )
            .await?;
        if reply.exit_code != 0 || reply.truncated {
            return Err(ManagedError::Guest);
        }
        let status: ApplicationStatus =
            serde_json::from_str(&reply.stdout).map_err(|_| ManagedError::Guest)?;
        if !matches!(
            status.state.as_str(),
            "starting" | "running" | "stopping" | "stopped" | "failed" | "unknown"
        ) {
            return Err(ManagedError::Guest);
        }
        Ok(status)
    }
}

fn stopped(state: &str) -> ApplicationStatus {
    ApplicationStatus {
        state: state.into(),
        exit_code: None,
    }
}

pub(super) fn encode(
    id: &str,
    config: &ApplicationConfig,
) -> Result<ApplicationRecord, ManagedError> {
    Ok(ApplicationRecord {
        id: id.into(),
        config: serde_json::to_string(config)
            .map_err(|error| ManagedError::Local(Box::new(error)))?,
    })
}

fn decode(record: ApplicationRecord) -> Result<Application, ManagedError> {
    Ok(Application {
        id: record.id,
        config: serde_json::from_str(&record.config)
            .map_err(|error| ManagedError::Local(Box::new(error)))?,
        status: None,
    })
}
