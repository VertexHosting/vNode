use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Serialize;
use vnode_core::{
    AppState,
    services::networking::{
        AddressPoolInput, BridgeInput, BridgeSettings, InterfaceInput, NetworkError, PortInput,
        PortPoolInput,
    },
};

use crate::{res_codes, res_type::ResType};

type App = State<Arc<AppState>>;

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/networks", get(networks).post(create_network))
        .route(
            "/networks/{name}",
            get(network).put(update_network).delete(delete_network),
        )
        .route("/ip-pools", get(address_pools).post(create_address_pool))
        .route(
            "/ip-pools/{name}",
            get(address_pool)
                .put(update_address_pool)
                .delete(delete_address_pool),
        )
        .route("/port-pools", get(port_pools).post(create_port_pool))
        .route(
            "/port-pools/{name}",
            get(port_pool)
                .put(update_port_pool)
                .delete(delete_port_pool),
        )
        .route("/networking/capacity", get(capacity))
        .route("/networking/reconcile", post(reconcile))
        .route("/instances/{id}/networking", get(instance))
        .route("/instances/{id}/networking/interfaces", post(attach))
        .route(
            "/instances/{id}/networking/interfaces/{name}",
            axum::routing::delete(detach),
        )
        .route("/instances/{id}/networking/ports", post(forward))
        .route(
            "/instances/{id}/networking/ports/{name}",
            axum::routing::delete(release),
        )
        .layer(DefaultBodyLimit::max(64 * 1024))
}

async fn networks(State(app): App) -> Response {
    reply(app.services.networking.bridges().await, StatusCode::OK)
}

async fn network(State(app): App, Path(name): Path<String>) -> Response {
    reply(app.services.networking.bridge(&name).await, StatusCode::OK)
}

async fn create_network(State(app): App, Json(input): Json<BridgeInput>) -> Response {
    reply(
        app.services.networking.create_bridge(input).await,
        StatusCode::CREATED,
    )
}

async fn update_network(
    State(app): App,
    Path(name): Path<String>,
    Json(input): Json<BridgeSettings>,
) -> Response {
    reply(
        app.services.networking.update_bridge(&name, input).await,
        StatusCode::OK,
    )
}

async fn delete_network(State(app): App, Path(name): Path<String>) -> Response {
    empty(app.services.networking.delete_bridge(&name).await)
}

async fn address_pools(State(app): App) -> Response {
    reply(
        app.services.networking.address_pools().await,
        StatusCode::OK,
    )
}

async fn address_pool(State(app): App, Path(name): Path<String>) -> Response {
    reply(
        app.services.networking.address_pool(&name).await,
        StatusCode::OK,
    )
}

async fn create_address_pool(State(app): App, Json(input): Json<AddressPoolInput>) -> Response {
    reply(
        app.services.networking.add_address_pool(input).await,
        StatusCode::CREATED,
    )
}

async fn update_address_pool(
    State(app): App,
    Path(name): Path<String>,
    Json(input): Json<AddressPoolInput>,
) -> Response {
    reply(
        app.services
            .networking
            .update_address_pool(&name, input)
            .await,
        StatusCode::OK,
    )
}

async fn delete_address_pool(State(app): App, Path(name): Path<String>) -> Response {
    empty(app.services.networking.delete_address_pool(&name).await)
}

async fn port_pools(State(app): App) -> Response {
    reply(app.services.networking.port_pools().await, StatusCode::OK)
}

async fn port_pool(State(app): App, Path(name): Path<String>) -> Response {
    reply(
        app.services.networking.port_pool(&name).await,
        StatusCode::OK,
    )
}

async fn create_port_pool(State(app): App, Json(input): Json<PortPoolInput>) -> Response {
    reply(
        app.services.networking.add_port_pool(input).await,
        StatusCode::CREATED,
    )
}

async fn update_port_pool(
    State(app): App,
    Path(name): Path<String>,
    Json(input): Json<PortPoolInput>,
) -> Response {
    reply(
        app.services.networking.update_port_pool(&name, input).await,
        StatusCode::OK,
    )
}

async fn delete_port_pool(State(app): App, Path(name): Path<String>) -> Response {
    empty(app.services.networking.delete_port_pool(&name).await)
}

async fn capacity(State(app): App) -> Response {
    let service = &app.services.networking;
    let data = async {
        Ok(serde_json::json!({
            "ip_pools": service.address_pools().await?,
            "port_pools": service.port_pools().await?,
        }))
    }
    .await;
    reply(data, StatusCode::OK)
}

async fn reconcile(State(app): App) -> Response {
    empty(app.services.networking.reconcile().await)
}

async fn instance(State(app): App, Path(id): Path<String>) -> Response {
    reply(
        app.services.networking.instance_networking(&id).await,
        StatusCode::OK,
    )
}

async fn attach(
    State(app): App,
    Path(id): Path<String>,
    Json(input): Json<InterfaceInput>,
) -> Response {
    reply(
        app.services.networking.attach(&id, input).await,
        StatusCode::CREATED,
    )
}

async fn forward(
    State(app): App,
    Path(id): Path<String>,
    Json(input): Json<PortInput>,
) -> Response {
    reply(
        app.services.networking.forward(&id, input).await,
        StatusCode::CREATED,
    )
}

async fn detach(State(app): App, Path((id, name)): Path<(String, String)>) -> Response {
    empty(
        app.services
            .networking
            .release(&id, "interface", &name)
            .await,
    )
}

async fn release(State(app): App, Path((id, name)): Path<(String, String)>) -> Response {
    empty(app.services.networking.release(&id, "port", &name).await)
}

#[derive(Serialize)]
struct Message {
    message: String,
}

fn reply<T: Serialize>(result: Result<T, NetworkError>, status: StatusCode) -> Response {
    let response = match result {
        Ok(value) => ResType::new(
            if status == StatusCode::CREATED {
                res_codes::CREATED
            } else {
                res_codes::OK
            },
            status,
            Some(value),
        )
        .into_response(),
        Err(error) => failed(&error),
    };
    ([(CACHE_CONTROL, "no-store")], response).into_response()
}

fn empty(result: Result<(), NetworkError>) -> Response {
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => failed(&error),
    }
}

pub(crate) fn failed(error: &NetworkError) -> Response {
    let (code, status) = match error {
        NetworkError::Invalid(_) => (res_codes::INVALID_INPUT, StatusCode::BAD_REQUEST),
        NetworkError::NotFound(_) => (res_codes::NOT_FOUND, StatusCode::NOT_FOUND),
        NetworkError::Conflict(_) | NetworkError::Exhausted => {
            (res_codes::CONFLICT, StatusCode::CONFLICT)
        }
        NetworkError::Incus(source) if source.is_conflict() => {
            (res_codes::CONFLICT, StatusCode::CONFLICT)
        }
        NetworkError::Incus(source) if source.is_timeout() => {
            (res_codes::TIMEOUT, StatusCode::GATEWAY_TIMEOUT)
        }
        NetworkError::Incus(_) => (res_codes::OPERATION_FAILED, StatusCode::BAD_GATEWAY),
        _ => {
            tracing::error!(%error, "Networking operation failed");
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
        Some(Message {
            message: error.to_string(),
        }),
    )
    .into_response()
}
