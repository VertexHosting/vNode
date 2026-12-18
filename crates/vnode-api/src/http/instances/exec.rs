use std::{sync::Arc, time::Duration};

use axum::{
    Json,
    extract::{
        Path, Query, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code},
    },
    http::{StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use tokio::time::{self, Instant};
use vnode_core::{
    AppState,
    services::instances::{ExecOutput, ExecSession},
};

use super::lifecycle::error_response;
use crate::{res_codes, res_type::ResType};

#[derive(Deserialize)]
pub struct ExecRequest {
    command: Vec<String>,
    #[serde(default)]
    stdin: String,
    timeout_seconds: Option<u16>,
}

pub async fn execute_instance(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<ExecRequest>,
) -> Response {
    let response = match state
        .services
        .instances
        .execute(
            &id,
            &request.command,
            &request.stdin,
            request.timeout_seconds,
        )
        .await
    {
        Ok(output) => ResType::new(res_codes::OK, StatusCode::OK, Some(output)).into_response(),
        Err(error) => error_response(&id, error),
    };
    ([(CACHE_CONTROL, "no-store")], response).into_response()
}

#[derive(Deserialize)]
pub struct LogQuery {
    path: String,
    lines: Option<u16>,
}

pub async fn instance_logs(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<LogQuery>,
    upgrade: WebSocketUpgrade,
) -> Response {
    match state
        .services
        .instances
        .open_log_stream(&id, query.path, query.lines.unwrap_or(100))
        .await
    {
        Ok(session) => upgrade
            .max_message_size(1024)
            .max_frame_size(1024)
            .on_upgrade(move |socket| forward_logs(socket, session, id)),
        Err(error) => error_response(&id, error),
    }
}

async fn forward_logs(mut socket: WebSocket, mut session: ExecSession, id: String) {
    let mut last_pong = Instant::now();
    let interval = Duration::from_secs(20);
    let mut heartbeat = time::interval_at(last_pong + interval, interval);

    loop {
        let message = tokio::select! {
            output = session.next_output() => match output {
                Ok(Some(ExecOutput::Stdout(bytes))) => Message::Binary(bytes),
                Ok(Some(ExecOutput::Stderr(bytes))) => Message::Text(String::from_utf8_lossy(&bytes).into_owned().into()),
                Ok(None) => {
                    let exit = session.exit_code().await;
                    let frame = match exit {
                        Ok(0) => CloseFrame { code: close_code::NORMAL, reason: "Log stream ended".into() },
                        Ok(code) => CloseFrame { code: close_code::ERROR, reason: format!("Log command exited with code {code}").into() },
                        Err(error) => {
                            tracing::warn!(instance_id = %id, %error, "Could not read log command result");
                            CloseFrame { code: close_code::ERROR, reason: "Log stream failed".into() }
                        }
                    };
                    send(&mut socket, Message::Close(Some(frame))).await;
                    return;
                }
                Err(error) => {
                    tracing::warn!(instance_id = %id, %error, "Could not read log output");
                    send(&mut socket, Message::Close(Some(CloseFrame { code: close_code::ERROR, reason: "Log stream failed".into() }))).await;
                    return;
                }
            },
            incoming = socket.recv() => match incoming {
                None | Some(Err(_) | Ok(Message::Close(_))) => return,
                Some(Ok(Message::Pong(_))) => { last_pong = Instant::now(); continue; }
                _ => continue,
            },
            _ = heartbeat.tick() => {
                if last_pong.elapsed() >= 3 * interval { return; }
                Message::Ping(Default::default())
            }
        };
        if !send(&mut socket, message).await {
            return;
        }
    }
}

pub(super) async fn send(socket: &mut WebSocket, message: Message) -> bool {
    matches!(
        time::timeout(Duration::from_secs(5), socket.send(message)).await,
        Ok(Ok(()))
    )
}
