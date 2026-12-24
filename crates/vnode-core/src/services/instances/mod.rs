use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};
use vnode_db::repository::Repository;
use vnode_incus::IncusClient;

mod agent;
mod applications;
pub mod backups;
pub mod create;
mod exec;
mod installation;
mod lifecycle;
mod mtu;
pub use installation::{
    InstallationError, InstallationStatus, Instructions, MAX_INSTRUCTIONS_BODY,
};
mod provisioning;
mod resources;
pub use agent::{AgentChange, AgentStatus};
pub use applications::{
    Application, ApplicationConfig, ApplicationStatus, ConsoleOutput, ManagedAction, ManagedError,
};
pub use exec::{CommandOutput, ExecOutput, ExecSession, InteractiveSession};
pub use lifecycle::{InstanceActionError, InstanceInfo, InstancePowerAction};
pub use provisioning::ProvisioningStatus;
pub use resources::ResourcePatch;

pub struct InstanceService {
    pub incus: IncusClient,
    pub db: Arc<Repository>,
    storage_pool: String,
    networking: Arc<super::networking::NetworkService>,
    agent_changes: Mutex<HashSet<String>>,
    installation_changes: Mutex<HashSet<String>>,
    application_changes: Mutex<HashSet<String>>,
}

impl InstanceService {
    pub fn new(
        incus: IncusClient,
        db: Arc<Repository>,
        storage_pool: String,
        networking: Arc<super::networking::NetworkService>,
    ) -> Self {
        Self {
            incus,
            db,
            storage_pool,
            networking,
            agent_changes: Mutex::default(),
            installation_changes: Mutex::default(),
            application_changes: Mutex::default(),
        }
    }
}
