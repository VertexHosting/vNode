use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::{StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use vnode_core::AppState;

use crate::{
    res_codes::{INTERNAL_SERVER_ERROR, NOT_FOUND, OK},
    res_type::ResType,
};

#[derive(Serialize)]
struct InstanceResponse {
    id: String,
    status: &'static str,
}

pub async fn get_instance(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let response = match state.services.instances.provisioning_status(&id).await {
        Ok(Some(status)) => ResType::new(
            OK,
            StatusCode::OK,
            Some(InstanceResponse {
                id,
                status: status.as_str(),
            }),
        )
        .into_response(),
        Ok(None) => ResType::empty(NOT_FOUND, StatusCode::NOT_FOUND).into_response(),
        Err(error) => {
            tracing::error!(instance_id = %id, %error, "Could not read provisioning status");
            ResType::empty(INTERNAL_SERVER_ERROR, StatusCode::INTERNAL_SERVER_ERROR).into_response()
        }
    };

    ([(CACHE_CONTROL, "no-store")], response).into_response()
}
