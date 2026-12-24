use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::{StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use vnode_core::{
    AppState,
    services::instances::{InstanceActionError, InstancePowerAction, ResourcePatch},
};

use crate::{res_codes, res_type::ResType};

pub async fn instance_details(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let response = match state.services.instances.details(&id).await {
        Ok(details) => ResType::new(res_codes::OK, StatusCode::OK, Some(details)).into_response(),
        Err(error) => error_response(&id, error),
    };
    ([(CACHE_CONTROL, "no-store")], response).into_response()
}

pub async fn update_resources(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Result<axum::Json<ResourcePatch>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(axum::Json(patch)) = body else {
        return error_response(
            &id,
            InstanceActionError::InvalidInput(
                "Provide only cpu, memory_mib and disk_mib as positive JSON integers",
            ),
        );
    };
    action_response(
        &id,
        state.services.instances.update_resources(&id, patch).await,
    )
}

pub async fn start_instance(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    action_response(
        &id,
        state
            .services
            .instances
            .change_power(&id, InstancePowerAction::Start)
            .await,
    )
}

pub async fn stop_instance(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    action_response(
        &id,
        state
            .services
            .instances
            .change_power(&id, InstancePowerAction::Stop)
            .await,
    )
}

pub async fn force_stop_instance(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    action_response(
        &id,
        state
            .services
            .instances
            .change_power(&id, InstancePowerAction::ForceStop)
            .await,
    )
}

pub async fn delete_instance(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    action_response(&id, state.services.instances.delete(&id).await)
}

fn action_response(id: &str, result: Result<(), InstanceActionError>) -> Response {
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => error_response(id, error),
    }
}

#[derive(Serialize)]
struct ErrorResponse {
    message: String,
}

pub(super) fn error_response(id: &str, error: InstanceActionError) -> Response {
    let (code, status) = match &error {
        InstanceActionError::Network(source) => return crate::http::networking::failed(source),
        InstanceActionError::NotFound => (res_codes::NOT_FOUND, StatusCode::NOT_FOUND),
        InstanceActionError::Pleccative | InstanceActionError::Installing => {
            (res_codes::OPERATION_IN_PROGRESS, StatusCode::CONFLICT)
        }
        InstanceActionError::HasBackups => {
            return ResType::new(
                res_codes::CONFLICT,
                StatusCode::CONFLICT,
                Some(serde_json::json!({"message":error.to_string(),"reason":"backups_present"})),
            )
            .into_response();
        }
        InstanceActionError::ResourceConflict(_) => (res_codes::CONFLICT, StatusCode::CONFLICT),
        InstanceActionError::Running | InstanceActionError::NotRunning => {
            (res_codes::INVALID_STATE, StatusCode::CONFLICT)
        }
        InstanceActionError::InvalidInput(_) => (res_codes::INVALID_INPUT, StatusCode::BAD_REQUEST),
        InstanceActionError::ExecTimeout => (res_codes::TIMEOUT, StatusCode::GATEWAY_TIMEOUT),
        InstanceActionError::Incus(error) if error.is_conflict() => {
            return ResType::empty(res_codes::CONFLICT, StatusCode::CONFLICT).into_response();
        }
        InstanceActionError::Incus(error) if error.is_timeout() => {
            return ResType::empty(res_codes::TIMEOUT, StatusCode::GATEWAY_TIMEOUT).into_response();
        }
        InstanceActionError::Incus(_) | InstanceActionError::Exec(_) => {
            tracing::warn!(instance_id = id, %error, "Incus instance request failed");
            return ResType::empty(res_codes::OPERATION_FAILED, StatusCode::BAD_GATEWAY)
                .into_response();
        }
        InstanceActionError::Database(_) => {
            tracing::error!(instance_id = id, %error, "Instance lookup or update failed");
            return ResType::empty(
                res_codes::INTERNAL_SERVER_ERROR,
                StatusCode::INTERNAL_SERVER_ERROR,
            )
            .into_response();
        }
    };
    ResType::new(
        code,
        status,
        Some(ErrorResponse {
            message: error.to_string(),
        }),
    )
    .into_response()
}
