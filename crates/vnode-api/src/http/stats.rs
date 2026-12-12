use crate::{res_codes, res_type::ResType};
use axum::{
    Router,
    extract::{
        Path, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use std::{sync::Arc, time::Duration};
use vnode_core::{
    AppState,
    services::stats::{Snapshot, Subscription},
};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/host/stats", get(host))
        .route("/instances/stats", get(bulk))
        .route("/instances/{id}/stats", get(instance))
        .route("/stats/ws", get(stream))
}

fn unavailable() -> Response {
    ResType::empty(res_codes::UNAVAILABLE, StatusCode::SERVICE_UNAVAILABLE).into_response()
}

async fn latest(state: &AppState) -> Option<Arc<Snapshot>> {
    state.services.stats.subscribe().await?.borrow().clone()
}

fn ok<T: Serialize>(data: T) -> Response {
    (
        [(CACHE_CONTROL, "no-store")],
        ResType::new(res_codes::OK, StatusCode::OK, Some(data)),
    )
        .into_response()
}

#[derive(Serialize)]
struct HostFrame<T> {
    sampled_at_ms: u64,
    host: T,
}
#[derive(Serialize)]
struct BulkFrame<T> {
    sampled_at_ms: u64,
    instances: T,
}
#[derive(Serialize)]
struct GuestFrame<T> {
    sampled_at_ms: u64,
    id: String,
    instance: T,
}

async fn host(State(state): State<Arc<AppState>>) -> Response {
    let Some(s) = latest(&state).await else {
        return unavailable();
    };
    ok(HostFrame {
        sampled_at_ms: s.sampled_at_ms,
        host: &s.host,
    })
}

async fn bulk(State(state): State<Arc<AppState>>) -> Response {
    let Some(s) = latest(&state).await else {
        return unavailable();
    };
    let Some(instances) = &s.instances else {
        return unavailable();
    };
    ok(BulkFrame {
        sampled_at_ms: s.sampled_at_ms,
        instances,
    })
}

async fn instance(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let Some(s) = latest(&state).await else {
        return unavailable();
    };
    let Some(instances) = &s.instances else {
        return unavailable();
    };
    let Some(instance) = instances.get(&id) else {
        return ResType::empty(res_codes::NOT_FOUND, StatusCode::NOT_FOUND).into_response();
    };
    ok(GuestFrame {
        sampled_at_ms: s.sampled_at_ms,
        id,
        instance,
    })
}

async fn stream(State(state): State<Arc<AppState>>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(1024)
        .max_frame_size(1024)
        .on_upgrade(move |socket| async move {
            if let Some(rx) = state.services.stats.subscribe().await {
                send_stats(socket, rx).await
            }
        })
}

async fn send_stats(mut socket: WebSocket, mut rx: Subscription) {
    loop {
        let Some(snapshot) = rx.borrow_and_update().clone() else {
            return;
        };
        let frame = ResType::new(res_codes::OK, StatusCode::OK, Some(snapshot.as_ref()));
        let Ok(payload) = serde_json::to_string(&frame) else {
            return;
        };
        if !matches!(
            tokio::time::timeout(
                Duration::from_secs(10),
                socket.send(Message::Text(payload.into()))
            )
            .await,
            Ok(Ok(()))
        ) {
            return;
        }
        loop {
            tokio::select! {
                changed=rx.changed()=>if changed.is_ok(){break}else{return},
                message=socket.recv()=>match message{
                    Some(Ok(Message::Ping(_)|Message::Pong(_)))=>continue,
                    _=>{let _=socket.send(Message::Close(None)).await;return}
                }
            }
        }
    }
}
