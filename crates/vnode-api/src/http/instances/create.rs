use crate::res_codes::{ACCEPTED, INTERNAL_SERVER_ERROR, INVALID_INPUT};
use crate::res_type::ResType;
use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, header::LOCATION};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use vnode_core::AppState;
use vnode_core::services::instances::create::{
    Architecture, Error as CreateError, Input, InstanceSource as ServiceInstanceSource,
    InstanceType as ServiceInstanceType,
};

#[derive(Deserialize)]
pub enum InstanceType {
    #[serde(rename = "container")]
    Container,

    #[serde(rename = "virtual-machine")]
    VirtualMachine,
}

#[derive(Deserialize)]
pub struct InstanceSource {
    #[serde(rename = "type")]
    pub kind: String,
    pub alias: String,
    pub server: String,
    pub protocol: String,
    pub mode: String,
    pub certificate: String,
    pub allow_inconsistent: bool,
}

#[derive(Deserialize)]
pub struct CreateInstanceRequest {
    pub name: Option<String>,

    pub description: Option<String>,

    pub source: InstanceSource,

    #[serde(rename = "type")]
    pub instance_type: Option<InstanceType>,

    pub architecture: Option<Architecture>,

    #[serde(rename = "start")]
    pub start_after_creation: bool,

    pub config: Option<HashMap<String, String>>,

    pub devices: Option<HashMap<String, HashMap<String, String>>>,

    pub profiles: Option<Vec<String>>,

    pub ephemeral: Option<bool>,
    pub provisioning: Option<vnode_core::services::instances::Instructions>,
    pub networking: Option<vnode_core::services::networking::CreateNetworking>,
}

#[derive(Serialize)]
struct CreateInstanceResponse {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    provisioning_url: Option<String>,
}

pub async fn create_instance(
    State(state): State<Arc<AppState>>,
    Json(request): Json<CreateInstanceRequest>,
) -> Response {
    let provision = request.provisioning.is_some();
    let input = Input {
        name: request.name,
        description: request.description,
        source: ServiceInstanceSource {
            kind: request.source.kind,
            alias: request.source.alias,
            server: request.source.server,
            protocol: request.source.protocol,
            mode: request.source.mode,
            certificate: request.source.certificate,
            allow_inconsistent: request.source.allow_inconsistent,
        },
        instance_type: request
            .instance_type
            .map(|instance_type| match instance_type {
                InstanceType::Container => ServiceInstanceType::Container,
                InstanceType::VirtualMachine => ServiceInstanceType::VirtualMachine,
            }),
        architecture: request.architecture,
        start_after_creation: request.start_after_creation,
        config: request.config,
        devices: request.devices,
        profiles: request.profiles,
        ephemeral: request.ephemeral,
        provisioning: request.provisioning,
        networking: request.networking,
    };

    match state.services.instances.create(input).await {
        Ok(id) => (
            [(LOCATION, format!("/v1/instances/{id}"))],
            ResType::new(
                ACCEPTED,
                StatusCode::ACCEPTED,
                Some(CreateInstanceResponse {
                    provisioning_url: provision.then(|| format!("/v1/instances/{id}/provisioning")),
                    id,
                }),
            ),
        )
            .into_response(),
        Err(
            CreateError::InvalidInstallation(message) | CreateError::InvalidNetworking(message),
        ) => ResType::new(
            INVALID_INPUT,
            StatusCode::BAD_REQUEST,
            Some(super::installation::Message { message }),
        )
        .into_response(),
        Err(CreateError::Network(error)) => crate::http::networking::failed(&error),
        Err(CreateError::Rejected(409)) => {
            ResType::empty(crate::res_codes::CONFLICT, StatusCode::CONFLICT).into_response()
        }
        Err(CreateError::Rejected(_)) => ResType::new(
            INVALID_INPUT,
            StatusCode::BAD_REQUEST,
            Some(super::installation::Message {
                message: "Incus rejected the instance configuration".into(),
            }),
        )
        .into_response(),
        Err(CreateError::InvalidRootDisk) => {
            ResType::empty(INVALID_INPUT, StatusCode::BAD_REQUEST).into_response()
        }
        Err(error) => {
            tracing::error!(%error, "Failed to create instance");
            ResType::empty(INTERNAL_SERVER_ERROR, StatusCode::INTERNAL_SERVER_ERROR).into_response()
        }
    }
}
