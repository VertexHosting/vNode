use std::{collections::HashMap, time::Duration};

use reqwest::StatusCode;
use serde::Deserialize;

use crate::{BASE_URL, IncusClient, endpoint};

const QUERY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct Response<T> {
    metadata: T,
}

#[derive(Deserialize)]
pub struct Operation {
    pub id: String,
    pub status_code: u16,
    pub err: String,
    description: String,
    resources: Option<HashMap<String, Vec<String>>>,
    pub(crate) metadata: Option<OperationMetadata>,
}

#[derive(Deserialize)]
pub(crate) struct OperationMetadata {
    #[serde(rename = "return")]
    pub(crate) exit_code: Option<i32>,
}

impl Operation {
    pub fn creates_instance(&self, name: &str) -> bool {
        let path = endpoint("instances", name);
        self.description == "Creating instance"
            && self
                .resources
                .as_ref()
                .and_then(|resources| resources.get("instances"))
                .is_some_and(|instances| {
                    instances
                        .iter()
                        .any(|resource| resource.split('?').next() == Some(path.path()))
                })
    }
}

impl IncusClient {
    pub async fn operation(&self, id: &str) -> Result<Option<Operation>, reqwest::Error> {
        let response = self
            .client
            .get(endpoint("operations", id))
            .timeout(QUERY_TIMEOUT)
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response: Response<Operation> = response.error_for_status()?.json().await?;
        Ok(Some(response.metadata))
    }

    pub async fn operations(&self) -> Result<Vec<Operation>, reqwest::Error> {
        let response: Response<HashMap<String, Vec<Operation>>> = self
            .client
            .get(format!("{BASE_URL}/operations?recursion=1"))
            .timeout(QUERY_TIMEOUT)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(response.metadata.into_values().flatten().collect())
    }

    pub async fn instance_exists(&self, name: &str) -> Result<bool, reqwest::Error> {
        let response = self
            .client
            .get(endpoint("instances", name))
            .timeout(QUERY_TIMEOUT)
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        response.error_for_status()?;
        Ok(true)
    }
}
