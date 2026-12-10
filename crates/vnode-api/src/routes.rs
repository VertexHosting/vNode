use std::sync::Arc;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Router;
use axum::routing::get;
use vnode_core::AppState;
use crate::res_codes;
use crate::res_type::ResType;

// Health check route
async fn ping() -> impl IntoResponse {
    ResType::empty(
        res_codes::OK,
        StatusCode::OK,
    )
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(ping))
        .with_state(state)
}