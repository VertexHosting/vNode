use std::{sync::Arc, time::Duration};

use axum::{
    Json,
    extract::{
        Path, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code},
    },
    http::{StatusCode, header::CACHE_CONTROL},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use tokio::time::{self, Instant};
use vnode_core::{
    AppState,
    services::instances::{
        AgentChange, ApplicationConfig, ApplicationStatus, ConsoleOutput, ExecOutput, ExecSession,
        ManagedAction, ManagedError,
    },
};

use super::{exec::send, lifecycle::error_response};
use crate::{res_codes, res_type::ResType};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Maintenance {
    Install,
    Repair,
    Update,
}

pub async fn agent_status(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    reply(
        &id,
        StatusCode::OK,
        state.services.instances.agent_status(&id).await,
    )
}

pub async fn change_agent(
    State(state): State<Arc<AppState>>,
    Path((id, change)): Path<(String, Maintenance)>,
) -> Response {
    let change = match change {
        Maintenance::Install => AgentChange::Install,
        Maintenance::Repair => AgentChange::Repair,
        Maintenance::Update => AgentChange::Update,
    };
    reply(
        &id,
        StatusCode::OK,
        state.services.instances.change_agent(&id, change).await,
    )
}

pub async fn remove_agent(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    empty(
        &id,
        state
            .services
            .instances
            .change_agent(&id, AgentChange::Remove)
            .await,
    )
}

pub async fn list(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    reply(
        &id,
        StatusCode::OK,
        state.services.instances.list_applications(&id).await,
    )
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(config): Json<ApplicationConfig>,
) -> Response {
    reply(
        &id,
        StatusCode::CREATED,
        state
            .services
            .instances
            .create_application(&id, config)
            .await,
    )
}

pub async fn get(
    State(state): State<Arc<AppState>>,
    Path((id, app)): Path<(String, String)>,
) -> Response {
    reply(
        &id,
        StatusCode::OK,
        state.services.instances.application(&id, &app).await,
    )
}

pub async fn update(
    State(state): State<Arc<AppState>>,
    Path((id, app)): Path<(String, String)>,
    Json(config): Json<ApplicationConfig>,
) -> Response {
    reply(
        &id,
        StatusCode::OK,
        state
            .services
            .instances
            .update_application(&id, &app, config)
            .await,
    )
}

pub async fn delete(
    State(state): State<Arc<AppState>>,
    Path((id, app)): Path<(String, String)>,
) -> Response {
    empty(
        &id,
        state.services.instances.delete_application(&id, &app).await,
    )
}

pub async fn action(
    State(state): State<Arc<AppState>>,
    Path((id, app, action)): Path<(String, String, ManagedAction)>,
) -> Response {
    reply(
        &id,
        StatusCode::OK,
        state
            .services
            .instances
            .application_action(&id, &app, action)
            .await,
    )
}

pub async fn console(
    State(state): State<Arc<AppState>>,
    Path((id, app)): Path<(String, String)>,
    upgrade: WebSocketUpgrade,
) -> Response {
    match state
        .services
        .instances
        .open_application_console(&id, &app)
        .await
    {
        Ok((status, session)) => upgrade
            .max_message_size(64 * 1024)
            .max_frame_size(64 * 1024)
            .on_upgrade(move |socket| forward_console(socket, session, state, id, app, status)),
        Err(error) => managed_error(&id, error),
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ConsoleInput {
    Input { data: String },
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ConsoleEvent<'a> {
    Status { status: &'a ApplicationStatus },
    Output(ConsoleOutput),
    Error { message: &'a str },
}

fn event(event: ConsoleEvent<'_>) -> Message {
    Message::Text(
        serde_json::to_string(&event)
            .expect("serializable console event")
            .into(),
    )
}

async fn forward_console(
    mut socket: WebSocket,
    mut session: ExecSession,
    state: Arc<AppState>,
    id: String,
    app: String,
    status: ApplicationStatus,
) {
    if !send(&mut socket, event(ConsoleEvent::Status { status: &status })).await {
        return;
    }
    let interval = Duration::from_secs(20);
    let mut last_pong = Instant::now();
    let mut heartbeat = time::interval_at(last_pong + interval, interval);
    let mut pending = Vec::new();
    loop {
        tokio::select! {
            output = session.next_output() => match output {
                Ok(Some(ExecOutput::Stdout(data))) => {
                    for segment in data.split_inclusive(|byte| *byte == b'\n') {
                        if pending.len() + segment.len() > 32 * 1024 { return; }
                        pending.extend_from_slice(segment);
                        if segment.ends_with(b"\n") {
                            if let Ok(output) = serde_json::from_slice::<ConsoleOutput>(&pending)
                                && !send(&mut socket, event(ConsoleEvent::Output(output))).await { return; }
                            pending.clear();
                        }
                    }
                }
                Ok(Some(ExecOutput::Stderr(_))) => {
                    if !send(&mut socket, event(ConsoleEvent::Error { message: "Guest journal reported an error" })).await { return; }
                }
                Ok(None) => {
                    send(&mut socket, Message::Close(None)).await;
                    return;
                }
                Err(error) => {
                    tracing::debug!(instance_id = %id, application_id = %app, %error, "Application console disconnected");
                    send(&mut socket, Message::Close(Some(CloseFrame { code: close_code::ERROR, reason: "Application console disconnected".into() }))).await;
                    return;
                }
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    let result = match serde_json::from_str::<ConsoleInput>(text.as_str()) {
                        Ok(ConsoleInput::Input { data }) => time::timeout(Duration::from_secs(5), state.services.instances.application_input(&id, &app, data)).await,
                        Err(_) => {
                            if !send(&mut socket, event(ConsoleEvent::Error { message: "Expected a console input message" })).await { return; }
                            continue;
                        }
                    };
                    if !matches!(result, Ok(Ok(()))) && !send(&mut socket, event(ConsoleEvent::Error { message: "Application input was not accepted" })).await { return; }
                }
                Some(Ok(Message::Pong(_))) => last_pong = Instant::now(),
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                _ => {}
            },
            _ = heartbeat.tick() => {
                if last_pong.elapsed() >= 3 * interval || !send(&mut socket, Message::Ping(Default::default())).await { return; }
            }
        }
    }
}

fn reply<T: Serialize>(id: &str, status: StatusCode, result: Result<T, ManagedError>) -> Response {
    let response = match result {
        Ok(data) => ResType::new(
            if status == StatusCode::CREATED {
                res_codes::CREATED
            } else {
                res_codes::OK
            },
            status,
            Some(data),
        )
        .into_response(),
        Err(error) => managed_error(id, error),
    };
    ([(CACHE_CONTROL, "no-store")], response).into_response()
}

fn empty<T>(id: &str, result: Result<T, ManagedError>) -> Response {
    match result {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => managed_error(id, error),
    }
}

fn managed_error(id: &str, error: ManagedError) -> Response {
    if let ManagedError::Instance(error) = error {
        return error_response(id, error);
    }
    let (code, status) = match &error {
        ManagedError::NotFound => (res_codes::NOT_FOUND, StatusCode::NOT_FOUND),
        ManagedError::Invalid(_) => (res_codes::INVALID_INPUT, StatusCode::BAD_REQUEST),
        ManagedError::Busy | ManagedError::Running => (res_codes::CONFLICT, StatusCode::CONFLICT),
        ManagedError::AgentUnavailable => (res_codes::UNAVAILABLE, StatusCode::SERVICE_UNAVAILABLE),
        ManagedError::Guest => (res_codes::OPERATION_FAILED, StatusCode::BAD_GATEWAY),
        ManagedError::Database(_) | ManagedError::Local(_) => {
            tracing::error!(instance_id = id, %error, "Managed application operation failed");
            return ResType::empty(
                res_codes::INTERNAL_SERVER_ERROR,
                StatusCode::INTERNAL_SERVER_ERROR,
            )
            .into_response();
        }
        ManagedError::Instance(_) => unreachable!(),
    };
    ResType::new(
        code,
        status,
        Some(serde_json::json!({"message":error.to_string()})),
    )
    .into_response()
}
