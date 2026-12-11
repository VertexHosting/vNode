use std::{sync::Arc, time::Duration};

use axum::{
    extract::{
        Path, Query, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code},
    },
    response::Response,
};
use serde::Deserialize;
use tokio::time::{self, Instant};
use vnode_core::{AppState, services::instances::InteractiveSession};

use super::{exec::send, lifecycle::error_response};

#[derive(Deserialize)]
pub struct TerminalSize {
    cols: Option<u16>,
    rows: Option<u16>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TerminalControl {
    Resize { cols: u16, rows: u16 },
}

pub async fn instance_terminal(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(size): Query<TerminalSize>,
    upgrade: WebSocketUpgrade,
) -> Response {
    match state
        .services
        .instances
        .terminal(&id, size.cols.unwrap_or(80), size.rows.unwrap_or(24))
        .await
    {
        Ok(session) => upgrade
            .max_message_size(32 * 1024)
            .max_frame_size(32 * 1024)
            .on_upgrade(move |socket| forward_terminal(socket, session, id)),
        Err(error) => error_response(&id, error),
    }
}

async fn forward_terminal(mut socket: WebSocket, mut session: InteractiveSession, id: String) {
    let interval = Duration::from_secs(20);
    let mut last_pong = Instant::now();
    let mut heartbeat = time::interval_at(last_pong + interval, interval);
    loop {
        let message = tokio::select! {
            output = session.output() => match output {
                Ok(Some(bytes)) => Message::Binary(bytes),
                Ok(None) => {
                    send(&mut socket, Message::Close(None)).await;
                    return;
                }
                Err(error) => {
                    tracing::debug!(instance_id = %id, %error, "Terminal stream ended");
                    send(&mut socket, Message::Close(Some(CloseFrame { code: close_code::ERROR, reason: "Terminal disconnected".into() }))).await;
                    return;
                }
            },
            input = socket.recv() => {
                let result = match input {
                    Some(Ok(Message::Binary(data))) => time::timeout(Duration::from_secs(5), session.write(data)).await,
                    Some(Ok(Message::Text(text))) => match serde_json::from_str::<TerminalControl>(text.as_str()) {
                        Ok(TerminalControl::Resize { cols, rows }) if (1..=1000).contains(&cols) && (1..=1000).contains(&rows) => {
                            time::timeout(Duration::from_secs(5), session.resize(cols, rows)).await
                        }
                        _ => {
                            send(&mut socket, Message::Close(Some(CloseFrame { code: close_code::POLICY, reason: "Invalid terminal resize frame".into() }))).await;
                            return;
                        }
                    },
                    Some(Ok(Message::Pong(_))) => { last_pong = Instant::now(); continue; }
                    Some(Ok(Message::Ping(_))) => continue,
                    _ => return,
                };
                if !matches!(result, Ok(Ok(()))) { return; }
                continue;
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
