mod create_instance;
mod exec;
mod instance;
pub mod network;
mod operations;
pub mod stats;
mod storage;
pub mod types;
pub use exec::{ExecError, ExecOutput, ExecSession, InteractiveSession};
pub use instance::{InstanceDetails, InstancePowerAction, InstanceRequestError};
pub use operations::Operation;
pub use storage::{CreatePoolError, ProfileDevices, StoragePool};

pub use create_instance::{CreateInstanceError, CreateInstanceInput, CreateInstanceOutput};

pub const BASE_URL: &str = "http://incus/1.0";

fn endpoint(resource: &str, name: &str) -> reqwest::Url {
    let mut url = reqwest::Url::parse(BASE_URL).expect("valid Incus base URL");
    url.path_segments_mut()
        .expect("Incus URL supports path segments")
        .extend([resource, name]);
    url
}

#[derive(Clone)]
pub struct IncusClient {
    client: reqwest::Client,
    socket_path: std::sync::Arc<str>,
}

impl IncusClient {
    pub fn new(socket: &str) -> Result<Self, reqwest::Error> {
        Ok(IncusClient {
            client: reqwest::Client::builder().unix_socket(socket).build()?,
            socket_path: socket.into(),
        })
    }

    pub async fn ping(&self) -> Result<(), reqwest::Error> {
        self.client
            .get(format!("{BASE_URL}/instances"))
            .send()
            .await?
            .error_for_status()?;

        Ok(())
    }

    pub async fn connect(socket: &str) -> Result<Self, reqwest::Error> {
        let client = Self::new(socket)?;
        client.ping().await?;
        Ok(client)
    }
}
