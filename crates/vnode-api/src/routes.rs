use crate::http::*;
use crate::res_type::ResType;
use crate::{middleware, res_codes};
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use std::sync::Arc;
use vnode_core::{AppState, services::instances::MAX_INSTRUCTIONS_BODY};

// Health check route
async fn ping() -> impl IntoResponse {
    ResType::empty(res_codes::OK, StatusCode::OK)
}

/// Returns the main vNode API [Router]
pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        // Main v1 routes
        .nest(
            "/v1",
            Router::new()
                .nest("/instances", instance_routes())
                .merge(files::routes())
                .merge(backups::routes())
                .merge(stats::routes())
                .merge(networking::routes()),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            middleware::auth::auth,
        ))
        .route("/", get(ping))
        .with_state(state)
}

fn instance_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/",
            post(instances::create_instance)
                .layer(DefaultBodyLimit::max(MAX_INSTRUCTIONS_BODY + 128 * 1024)),
        )
        .route("/{id}/provisioning", get(instances::installation::status))
        .route(
            "/{id}/reinstall",
            post(instances::installation::reinstall)
                .layer(DefaultBodyLimit::max(MAX_INSTRUCTIONS_BODY + 1024)),
        )
        .route(
            "/{id}",
            get(instances::get_instance).delete(instances::delete_instance),
        )
        .route(
            "/{id}/resources",
            axum::routing::patch(instances::update_resources),
        )
        .route("/{id}/details", get(instances::instance_details))
        .route("/{id}/start", post(instances::start_instance))
        .route("/{id}/stop", post(instances::stop_instance))
        .route("/{id}/force-stop", post(instances::force_stop_instance))
        .route(
            "/{id}/exec",
            post(instances::execute_instance).layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route("/{id}/logs", get(instances::instance_logs))
        .route("/{id}/terminal", get(instances::instance_terminal))
        .route(
            "/{id}/agent",
            get(instances::applications::agent_status)
                .delete(instances::applications::remove_agent),
        )
        .route(
            "/{id}/agent/{change}",
            post(instances::applications::change_agent),
        )
        .route(
            "/{id}/applications",
            get(instances::applications::list)
                .post(instances::applications::create)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/{id}/applications/{app}",
            get(instances::applications::get)
                .put(instances::applications::update)
                .delete(instances::applications::delete)
                .layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/{id}/applications/{app}/{action}",
            post(instances::applications::action),
        )
        .route(
            "/{id}/applications/{app}/console",
            get(instances::applications::console),
        )
}
