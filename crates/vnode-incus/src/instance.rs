use std::{collections::HashMap, time::Duration};

use reqwest::{RequestBuilder, Response, StatusCode, header};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{IncusClient, Operation, ProfileDevices, endpoint, types::ErrorResponse};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: u16 = 30;
const WAIT_TIMEOUT: Duration = Duration::from_secs(35);

#[derive(Deserialize, Serialize)]
pub struct InstanceDetails {
    pub name: String,
    pub status: String,
    pub status_code: u16,
    #[serde(rename = "type")]
    pub kind: String,
    pub architecture: String,
    pub description: String,
    pub created_at: String,
    pub last_used_at: String,
    pub ephemeral: bool,
    pub profiles: Option<Vec<String>>,
    pub config: Option<HashMap<String, String>>,
    pub expanded_config: Option<HashMap<String, String>>,
    pub devices: Option<ProfileDevices>,
    pub expanded_devices: Option<ProfileDevices>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InstancePowerAction {
    Start,
    Stop,
    // Both stop modes use the Incus "stop" action with different state options.
    #[serde(rename = "stop")]
    ForceStop,
}

impl InstancePowerAction {
    pub fn target_status(self) -> &'static str {
        match self {
            Self::Start => "Running",
            Self::Stop | Self::ForceStop => "Stopped",
        }
    }
}

#[derive(Serialize)]
struct ChangeState {
    action: InstancePowerAction,
    timeout: u16,
    force: bool,
}

#[derive(Deserialize)]
struct Metadata<T> {
    metadata: T,
}

#[derive(Deserialize)]
struct SubmittedOperation {
    id: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WaitResponse {
    Finished(Metadata<Operation>),
    Failed(ErrorResponse),
}

#[derive(Debug, Error)]
pub enum InstanceRequestError {
    #[error(transparent)]
    Request(#[from] reqwest::Error),
    #[error("Incus rejected the request ({status}): {message}")]
    Rejected { status: StatusCode, message: String },
    #[error("Incus operation failed: {0}")]
    OperationFailed(String),
    #[error("Incus no longer has the operation record")]
    MissingOperation,
}

impl InstanceRequestError {
    pub fn is_not_found(&self) -> bool {
        matches!(
            self,
            Self::Rejected {
                status: StatusCode::NOT_FOUND,
                ..
            }
        )
    }

    pub fn is_conflict(&self) -> bool {
        matches!(
            self,
            Self::Rejected {
                status: StatusCode::CONFLICT | StatusCode::PRECONDITION_FAILED,
                ..
            }
        )
    }

    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::Request(error) if error.is_timeout())
    }
}

impl IncusClient {
    pub async fn read_instance_file(
        &self,
        name: &str,
        path: &str,
        limit: usize,
    ) -> Result<Vec<u8>, InstanceRequestError> {
        let mut url = endpoint("instances", name);
        url.path_segments_mut()
            .expect("Incus URL supports path segments")
            .push("files");
        url.query_pairs_mut().append_pair("path", path);
        let response = self
            .client
            .get(url)
            .timeout(Duration::from_secs(30))
            .send()
            .await?;
        let mut response = check_response(response).await?;
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > limit - data.len() {
                return Err(InstanceRequestError::OperationFailed(
                    "Guest file exceeds the read limit".into(),
                ));
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }

    pub async fn upload_instance_file(
        &self,
        name: &str,
        path: &str,
        contents: impl Into<reqwest::Body>,
    ) -> Result<(), InstanceRequestError> {
        let mut url = endpoint("instances", name);
        url.path_segments_mut()
            .expect("Incus URL supports path segments")
            .push("files");
        url.query_pairs_mut().append_pair("path", path);
        let response = self
            .client
            .post(url)
            .timeout(Duration::from_secs(30))
            .header("X-Incus-type", "file")
            .header("X-Incus-mode", "0700")
            .header("X-Incus-uid", "0")
            .header("X-Incus-gid", "0")
            .body(contents)
            .send()
            .await?;
        check_response(response).await?;
        Ok(())
    }

    pub async fn remove_instance_file(&self, name: &str, path: &str) -> Result<(), reqwest::Error> {
        let mut url = endpoint("instances", name);
        url.path_segments_mut().unwrap().push("files");
        url.query_pairs_mut().append_pair("path", path);
        self.client
            .delete(url)
            .timeout(Duration::from_secs(5))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn instance_details(
        &self,
        name: &str,
    ) -> Result<Option<InstanceDetails>, InstanceRequestError> {
        Ok(self
            .instance_details_with_etag(name)
            .await?
            .map(|(details, _)| details))
    }

    pub async fn instance_details_with_etag(
        &self,
        name: &str,
    ) -> Result<Option<(InstanceDetails, String)>, InstanceRequestError> {
        let response = self
            .client
            .get(endpoint("instances", name))
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response = check_response(response).await?;
        let etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let response: Metadata<InstanceDetails> = response.json().await?;
        Ok(Some((response.metadata, etag)))
    }

    pub async fn patch_instance(
        &self,
        name: &str,
        etag: &str,
        config: HashMap<String, String>,
        devices: ProfileDevices,
    ) -> Result<(), InstanceRequestError> {
        if etag.is_empty() {
            return Err(InstanceRequestError::OperationFailed(
                "Missing instance ETag".into(),
            ));
        }
        let mut patch = serde_json::json!({});
        if !config.is_empty() {
            patch["config"] = serde_json::json!(config);
        }
        if !devices.is_empty() {
            patch["devices"] = serde_json::json!(devices);
        }
        self.apply_mutation(
            self.client
                .patch(endpoint("instances", name))
                .header(header::IF_MATCH, etag)
                .json(&patch),
        )
        .await
    }

    pub async fn change_instance_power(
        &self,
        name: &str,
        action: InstancePowerAction,
    ) -> Result<(), InstanceRequestError> {
        let mut url = endpoint("instances", name);
        url.path_segments_mut()
            .expect("Incus URL supports path segments")
            .push("state");
        let force = matches!(action, InstancePowerAction::ForceStop);
        self.submit_and_wait(self.client.put(url).json(&ChangeState {
            action,
            timeout: if force { 0 } else { STOP_TIMEOUT },
            force,
        }))
        .await
    }

    pub async fn delete_instance(&self, name: &str) -> Result<(), InstanceRequestError> {
        self.submit_and_wait(self.client.delete(endpoint("instances", name)))
            .await
    }

    async fn submit_and_wait(&self, request: RequestBuilder) -> Result<(), InstanceRequestError> {
        let reply = request.timeout(REQUEST_TIMEOUT).send().await?;
        let operation: Metadata<SubmittedOperation> = check_response(reply).await?.json().await?;
        self.wait_for_operation(&operation.metadata.id).await?;
        Ok(())
    }

    pub async fn remove_probe(&self, name: &str, marker: &str) -> Result<(), InstanceRequestError> {
        let Some(details) = self.instance_details(name).await? else {
            return Ok(());
        };
        if !details.ephemeral
            || details
                .config
                .as_ref()
                .and_then(|c| c.get("user.vnode.probe"))
                .map(String::as_str)
                != Some(marker)
        {
            return Err(InstanceRequestError::OperationFailed(
                "Refusing to remove an unrelated guest".into(),
            ));
        }
        if details.status == "Stopped" {
            return self.delete_instance(name).await;
        }
        // Incus deletes an ephemeral instance as part of stopping it.
        self.change_instance_power(name, InstancePowerAction::ForceStop)
            .await
    }

    pub async fn wait_for_operation(&self, id: &str) -> Result<Operation, InstanceRequestError> {
        let mut url = endpoint("operations", id);
        url.path_segments_mut()
            .expect("Incus URL supports path segments")
            .push("wait");
        let reply = self.client.get(url).timeout(WAIT_TIMEOUT).send().await?;
        if reply.status() == StatusCode::NOT_FOUND {
            return Err(InstanceRequestError::MissingOperation);
        }
        match check_response(reply).await?.json().await? {
            WaitResponse::Finished(response) if response.metadata.status_code == 200 => {
                Ok(response.metadata)
            }
            WaitResponse::Finished(response) => {
                Err(InstanceRequestError::OperationFailed(response.metadata.err))
            }
            WaitResponse::Failed(response) => {
                Err(InstanceRequestError::OperationFailed(response.error))
            }
        }
    }
}

pub(crate) async fn check_response(response: Response) -> Result<Response, InstanceRequestError> {
    if let Err(error) = response.error_for_status_ref() {
        let status = response.status();
        let message = response
            .json::<ErrorResponse>()
            .await
            .map(|body| body.error)
            .unwrap_or_else(|_| error.to_string());
        return Err(InstanceRequestError::Rejected { status, message });
    }
    Ok(response)
}
