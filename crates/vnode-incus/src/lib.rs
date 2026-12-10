mod create_instance;
pub mod types;

pub use create_instance::{
    CreateInstanceInput,
    CreateInstanceOutput,
    CreateInstanceError
};

pub const BASE_URL: &str = "http://incus/1.0";

pub struct IncusClient {
    client: reqwest::Client,
}

impl IncusClient {
    pub fn new(socket: &str) -> Result<Self, reqwest::Error> {
        Ok(
            IncusClient {
                client: reqwest::Client::builder()
                    .unix_socket(socket)
                    .build()?
            }
        )
    }

    pub async fn ping(&self) -> Result<(), reqwest::Error> {
        let res = self.client
            .get(format!("{BASE_URL}/instances"))
            .send()
            .await?
            .error_for_status()?;

        let body = res.text().await?;
        tracing::debug!(%body, "Received Incus response");

        Ok(())
    }

    pub async fn connect(socket: &str) -> Result<Self, reqwest::Error> {
        let client = Self::new(socket)?;
        client.ping().await?;
        Ok(client)
    }
}