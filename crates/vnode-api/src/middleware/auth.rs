use std::net::SocketAddr;
use std::sync::Arc;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use subtle::ConstantTimeEq;
use vnode_core::AppState;
use crate::res_codes::{INTERNAL_SERVER_ERROR, UNAUTHORIZED};
use crate::res_type::ResType;

/// Validates the request's bearer token against the application's API token.
///
/// # Responses
///
/// Returns [`UNAUTHORIZED`] if the bearer token is missing or invalid.
///
/// Returns [`INTERNAL_SERVER_ERROR`] if the application's API token
/// is missing or empty.
///
/// Otherwise, forwards the request to the next service.
pub async fn auth(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let token = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));

    let Some(token) = token else {
        return ResType::empty(
            UNAUTHORIZED,
            StatusCode::UNAUTHORIZED,
        ).into_response();
    };

    let Some(api_token) = state.env.api_token
        .as_deref()
        .filter(|t| !t.is_empty())
    else {
        return ResType::empty(
            INTERNAL_SERVER_ERROR,
            StatusCode::INTERNAL_SERVER_ERROR,
        ).into_response();
    };

    let valid = token.as_bytes().ct_eq(api_token.as_bytes());

    if !bool::from(valid) {
        tracing::warn!(
            method = %request.method(),
            path = %request.uri().path(),
            ip = %addr.ip(),
            "Attempted request with invalid API token",
        );
        return ResType::empty(
            UNAUTHORIZED,
            StatusCode::UNAUTHORIZED,
        ).into_response();
    }

    next.run(request).await
}