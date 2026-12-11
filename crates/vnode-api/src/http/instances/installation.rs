use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{
        StatusCode,
        header::{CACHE_CONTROL, LOCATION},
    },
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use vnode_core::{
    AppState,
    services::instances::{InstallationError, Instructions},
};

use super::lifecycle::error_response;
use crate::{res_codes, res_type::ResType};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReinstallRequest {
    provisioning: Option<Instructions>,
}

#[derive(Serialize)]
struct Attempt {
    attempt: String,
}

#[derive(Serialize)]
pub(super) struct Message {
    pub message: String,
}

pub async fn status(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let response = match state.services.instances.installation_status(&id).await {
        Ok(Some(status)) => {
            ResType::new(res_codes::OK, StatusCode::OK, Some(status)).into_response()
        }
        Ok(None) => installation_error(&id, InstallationError::Missing),
        Err(error) => installation_error(&id, error),
    };
    ([(CACHE_CONTROL, "no-store")], response).into_response()
}

pub async fn reinstall(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let replacement = if body.is_empty() {
        None
    } else {
        match serde_json::from_slice::<ReinstallRequest>(&body) {
            Ok(request) => request.provisioning,
            Err(_) => {
                return installation_error(
                    &id,
                    InstallationError::Invalid(
                        "Expected a JSON object with optional provisioning instructions".into(),
                    ),
                );
            }
        }
    };
    match state.services.instances.reinstall(&id, replacement).await {
        Ok(attempt) => (
            [(LOCATION, format!("/v1/instances/{id}/provisioning"))],
            ResType::new(
                res_codes::ACCEPTED,
                StatusCode::ACCEPTED,
                Some(Attempt { attempt }),
            ),
        )
            .into_response(),
        Err(error) => installation_error(&id, error),
    }
}

fn installation_error(id: &str, error: InstallationError) -> Response {
    let message = error.to_string();
    let (code, status) = match error {
        InstallationError::Instance(error) => return error_response(id, error),
        InstallationError::Invalid(_) => (res_codes::INVALID_INPUT, StatusCode::BAD_REQUEST),
        InstallationError::Missing => (res_codes::NOT_FOUND, StatusCode::NOT_FOUND),
        InstallationError::Database(_) => {
            tracing::error!(instance_id = id, %error, "Installation lookup or update failed");
            return ResType::empty(
                res_codes::INTERNAL_SERVER_ERROR,
                StatusCode::INTERNAL_SERVER_ERROR,
            )
            .into_response();
        }
    };
    ResType::new(code, status, Some(Message { message })).into_response()
}
