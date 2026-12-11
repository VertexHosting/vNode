use std::collections::HashMap;
use serde::{Serialize, Deserialize};
use thiserror::Error;
use crate::{IncusClient, BASE_URL};
use crate::types::{Architecture, ErrorResponse, InstanceSource, InstanceType};

#[derive(Serialize)]
pub struct CreateInstanceInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    pub source: InstanceSource,

    #[serde(rename = "type")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_type: Option<InstanceType>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub architecture: Option<Architecture>,

    #[serde(rename = "start")]
    pub start_after_creation: bool,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<HashMap<String, String>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub devices: Option<HashMap<String, HashMap<String, String>>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub profiles: Option<Vec<String>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub ephemeral: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct CreateInstanceResMetadata {
    pub id: String,
    pub status_code: u16,
    pub resources: Option<HashMap<String, Vec<String>>>,
}

#[derive(Debug, Deserialize)]
pub struct CreateInstanceOutput {
    pub metadata: CreateInstanceResMetadata,
}

#[derive(Debug, Error)]
pub enum CreateInstanceError {
    #[error("Request error: {0}")]
    RequestError(#[from] reqwest::Error),

    #[error("Response deserialization error: {0}")]
    DeserializationError(#[source] reqwest::Error),

    #[error("Incus error: {}", .0.error)]
    IncusError(ErrorResponse)
}

impl IncusClient {
    pub async fn create_instance(
        &self,
        i: &mut CreateInstanceInput,
    ) -> Result<CreateInstanceOutput, CreateInstanceError> {
        if let Some(name) = &i.name {
            i.name = Some(name.replace(' ', "-"));
        }

        let res = self.client
            .post(format!("{BASE_URL}/instances"))
            .timeout(std::time::Duration::from_secs(15))
            .json(i)
            .send()
            .await?;

        if !res.status().is_success() {
            let err = res.json::<ErrorResponse>().await?;
            return Err(CreateInstanceError::IncusError(err));
        }

        Ok(res.json::<CreateInstanceOutput>().await?)
    }
}
