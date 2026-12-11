use std::{collections::HashMap, time::Duration};

use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{BASE_URL, IncusClient, endpoint, types::ErrorResponse};

pub type ProfileDevices = HashMap<String, HashMap<String, String>>;

#[derive(Deserialize)]
struct Metadata<T> {
    metadata: T,
}

#[derive(Deserialize)]
pub struct StoragePool {
    pub config: HashMap<String, String>,
    pub driver: String,
    pub status: String,
}

#[derive(Deserialize)]
struct Profile {
    devices: ProfileDevices,
}

#[derive(Deserialize)]
struct Server {
    auth: String,
    environment: Option<ServerEnvironment>,
}

#[derive(Deserialize)]
struct ServerEnvironment {
    #[serde(default)]
    storage_supported_drivers: Vec<StorageDriver>,
}

#[derive(Deserialize)]
struct StorageDriver {
    #[serde(rename = "Name", alias = "name")]
    name: String,
}

#[derive(Serialize)]
struct CreatePool<'a> {
    name: &'a str,
    driver: &'a str,
    config: HashMap<&'static str, &'a str>,
}

#[derive(Debug, Error)]
pub enum CreatePoolError {
    #[error(transparent)]
    Request(#[from] reqwest::Error),
    #[error("Incus rejected storage pool creation ({status}): {message}")]
    Rejected { status: StatusCode, message: String },
}

impl IncusClient {
    /// Returns the enabled storage drivers for a trusted local connection.
    pub async fn trusted_storage_drivers(&self) -> Result<Option<Vec<String>>, reqwest::Error> {
        let response: Metadata<Server> = self
            .client
            .get(BASE_URL)
            .timeout(Duration::from_secs(5))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(response
            .metadata
            .environment
            .filter(|_| response.metadata.auth == "trusted")
            .map(|environment| {
                environment
                    .storage_supported_drivers
                    .into_iter()
                    .map(|driver| driver.name)
                    .collect()
            }))
    }

    pub async fn storage_pool(&self, name: &str) -> Result<Option<StoragePool>, reqwest::Error> {
        let response = self
            .client
            .get(endpoint("storage-pools", name))
            .timeout(Duration::from_secs(5))
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response: Metadata<StoragePool> = response.error_for_status()?.json().await?;
        Ok(Some(response.metadata))
    }

    pub async fn create_storage_pool(
        &self,
        name: &str,
        driver: &str,
        config: HashMap<&'static str, &str>,
    ) -> Result<(), CreatePoolError> {
        let response = self
            .client
            .post(format!("{BASE_URL}/storage-pools"))
            .timeout(Duration::from_secs(30))
            .json(&CreatePool {
                name,
                driver,
                config,
            })
            .send()
            .await?;
        if let Err(error) = response.error_for_status_ref() {
            let status = response.status();
            let message = response
                .json::<ErrorResponse>()
                .await
                .map(|body| body.error)
                .unwrap_or_else(|_| error.to_string());
            return Err(CreatePoolError::Rejected { status, message });
        }
        Ok(())
    }

    pub async fn profile_devices(&self, name: &str) -> Result<ProfileDevices, reqwest::Error> {
        let response: Metadata<Profile> = self
            .client
            .get(endpoint("profiles", name))
            .timeout(Duration::from_secs(5))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(response.metadata.devices)
    }
}
