use std::{future::pending, io, time::Duration};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::{net::UnixStream, time::timeout};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{self, Message, protocol::WebSocketConfig},
};

use crate::{IncusClient, InstanceRequestError, endpoint, instance::check_response};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const MESSAGE_LIMIT: usize = 1024 * 1024;
type Socket = WebSocketStream<UnixStream>;

#[derive(Serialize)]
struct ExecRequest<'a> {
    command: &'a [String],
    #[serde(rename = "wait-for-websocket")]
    wait_for_websocket: bool,
    interactive: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    width: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    height: Option<u16>,
}

#[derive(Deserialize)]
struct ExecReply {
    metadata: ExecOperation,
}

#[derive(Deserialize)]
struct ExecOperation {
    id: String,
    metadata: ExecMetadata,
}

#[derive(Deserialize)]
struct ExecMetadata {
    fds: ExecChannels,
}

#[derive(Deserialize)]
struct ExecChannels {
    control: String,
    #[serde(rename = "0")]
    stdin: String,
    #[serde(rename = "1")]
    stdout: Option<String>,
    #[serde(rename = "2")]
    stderr: Option<String>,
}

#[derive(Debug, Error)]
pub enum ExecError {
    #[error(transparent)]
    Incus(#[from] InstanceRequestError),
    #[error("Could not connect to the Incus exec socket: {0}")]
    SocketIo(#[from] io::Error),
    #[error("Incus exec WebSocket error: {0}")]
    Socket(#[from] tungstenite::Error),
    #[error("Timed out connecting to the Incus exec streams")]
    ConnectTimeout,
    #[error("Incus did not return a command exit code")]
    MissingExitCode,
    #[error("Incus did not return the requested exec streams")]
    MissingStreams,
}

pub enum ExecOutput {
    Stdout(Bytes),
    Stderr(Bytes),
}

/// Owns the guest command's streams. Incus stops the command when its control socket is dropped.
pub struct ExecSession {
    client: IncusClient,
    id: String,
    control: Option<Socket>,
    stdin: Option<Socket>,
    stdout: Option<Socket>,
    stderr: Option<Socket>,
}

pub struct InteractiveSession {
    control: Option<Socket>,
    terminal: Option<Socket>,
}

impl IncusClient {
    pub async fn open_exec(
        &self,
        name: &str,
        command: &[String],
    ) -> Result<ExecSession, ExecError> {
        self.open_exec_with_input(name, command, &[]).await
    }

    pub async fn open_exec_with_input(
        &self,
        name: &str,
        command: &[String],
        input: &[u8],
    ) -> Result<ExecSession, ExecError> {
        let mut session = self
            .open_exec_stream(name, command, CONNECT_TIMEOUT)
            .await?;
        timeout(CONNECT_TIMEOUT, async {
            for chunk in input.chunks(32 * 1024) {
                session.write(Bytes::copy_from_slice(chunk)).await?;
            }
            session.finish_input().await
        })
        .await
        .map_err(|_| ExecError::ConnectTimeout)??;
        Ok(session)
    }

    pub async fn open_exec_stream(
        &self,
        name: &str,
        command: &[String],
        connect_timeout: Duration,
    ) -> Result<ExecSession, ExecError> {
        let ExecOperation { id, metadata } = self
            .submit_exec(
                name,
                ExecRequest {
                    command,
                    interactive: false,
                    wait_for_websocket: true,
                    width: None,
                    height: None,
                },
            )
            .await?;
        let channels = metadata.fds;
        let stdout = channels
            .stdout
            .as_deref()
            .ok_or(ExecError::MissingStreams)?;
        let stderr = channels
            .stderr
            .as_deref()
            .ok_or(ExecError::MissingStreams)?;

        timeout(connect_timeout, async {
            let control = self.exec_socket(&id, &channels.control).await?;
            let (stdin, stdout, stderr) = tokio::try_join!(
                self.exec_socket(&id, &channels.stdin),
                self.exec_socket(&id, stdout),
                self.exec_socket(&id, stderr),
            )?;
            Ok(ExecSession {
                client: self.clone(),
                id,
                control: Some(control),
                stdin: Some(stdin),
                stdout: Some(stdout),
                stderr: Some(stderr),
            })
        })
        .await
        .map_err(|_| ExecError::ConnectTimeout)?
    }

    pub async fn open_terminal(
        &self,
        name: &str,
        command: &[String],
        cols: u16,
        rows: u16,
    ) -> Result<InteractiveSession, ExecError> {
        let ExecOperation { id, metadata } = self
            .submit_exec(
                name,
                ExecRequest {
                    command,
                    interactive: true,
                    wait_for_websocket: true,
                    width: Some(cols),
                    height: Some(rows),
                },
            )
            .await?;
        timeout(CONNECT_TIMEOUT, async {
            let (control, terminal) = tokio::try_join!(
                self.exec_socket(&id, &metadata.fds.control),
                self.exec_socket(&id, &metadata.fds.stdin),
            )?;
            Ok(InteractiveSession {
                control: Some(control),
                terminal: Some(terminal),
            })
        })
        .await
        .map_err(|_| ExecError::ConnectTimeout)?
    }

    async fn submit_exec(
        &self,
        name: &str,
        input: ExecRequest<'_>,
    ) -> Result<ExecOperation, ExecError> {
        let mut url = endpoint("instances", name);
        url.path_segments_mut()
            .expect("Incus URL supports path segments")
            .push("exec");
        let reply = self
            .client
            .post(url)
            .timeout(CONNECT_TIMEOUT)
            .json(&input)
            .send()
            .await
            .map_err(InstanceRequestError::from)?;
        let operation: ExecReply = check_response(reply)
            .await?
            .json()
            .await
            .map_err(InstanceRequestError::from)?;
        Ok(operation.metadata)
    }

    async fn exec_socket(&self, operation: &str, secret: &str) -> Result<Socket, ExecError> {
        let mut url = endpoint("operations", operation);
        url.set_scheme("ws").expect("valid WebSocket scheme");
        url.path_segments_mut()
            .expect("Incus URL supports path segments")
            .push("websocket");
        url.query_pairs_mut().append_pair("secret", secret);
        let stream = UnixStream::connect(self.socket_path.as_ref()).await?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MESSAGE_LIMIT))
            .max_frame_size(Some(MESSAGE_LIMIT));
        let (socket, _) = client_async_with_config(url.as_str(), stream, Some(config)).await?;
        Ok(socket)
    }
}

impl InteractiveSession {
    pub async fn output(&mut self) -> Result<Option<Bytes>, ExecError> {
        tokio::select! {
            output = read_output(&mut self.terminal) => Ok(output?),
            _ = drain_channel(&mut self.control) => {
                self.control = None;
                Ok(read_output(&mut self.terminal).await?)
            }
        }
    }

    pub async fn write(&mut self, data: Bytes) -> Result<(), ExecError> {
        self.terminal
            .as_mut()
            .ok_or(ExecError::MissingStreams)?
            .send(Message::Binary(data))
            .await?;
        Ok(())
    }

    pub async fn resize(&mut self, cols: u16, rows: u16) -> Result<(), ExecError> {
        let message = serde_json::json!({"command":"window-resize", "args": {
            "width": cols.to_string(), "height": rows.to_string()
        }});
        self.control
            .as_mut()
            .ok_or(ExecError::MissingStreams)?
            .send(Message::Text(message.to_string().into()))
            .await?;
        Ok(())
    }
}

impl ExecSession {
    pub async fn write(&mut self, data: Bytes) -> Result<(), ExecError> {
        self.stdin
            .as_mut()
            .ok_or(ExecError::MissingStreams)?
            .send(Message::Binary(data))
            .await?;
        Ok(())
    }

    pub async fn finish_input(&mut self) -> Result<(), ExecError> {
        // Incus reads an empty text frame as end-of-input.
        self.stdin
            .as_mut()
            .ok_or(ExecError::MissingStreams)?
            .send(Message::Text("".into()))
            .await?;
        Ok(())
    }

    pub async fn next_output(&mut self) -> Result<Option<ExecOutput>, ExecError> {
        while self.stdout.is_some() || self.stderr.is_some() {
            tokio::select! {
                output = read_output(&mut self.stdout) => {
                    if let Some(data) = output? { return Ok(Some(ExecOutput::Stdout(data))); }
                    self.stdout = None;
                }
                output = read_output(&mut self.stderr) => {
                    if let Some(data) = output? { return Ok(Some(ExecOutput::Stderr(data))); }
                    self.stderr = None;
                }
                _ = drain_channel(&mut self.control) => { self.control = None; }
                _ = drain_channel(&mut self.stdin) => { self.stdin = None; }
            }
        }
        Ok(None)
    }

    pub async fn exit_code(&self) -> Result<i32, ExecError> {
        self.client
            .wait_for_operation(&self.id)
            .await?
            .metadata
            .and_then(|metadata| metadata.exit_code)
            .ok_or(ExecError::MissingExitCode)
    }
}

async fn read_output(socket: &mut Option<Socket>) -> Result<Option<Bytes>, tungstenite::Error> {
    let Some(socket) = socket else {
        return pending().await;
    };
    while let Some(message) = socket.next().await {
        match message? {
            Message::Binary(data) => return Ok(Some(data)),
            Message::Text(_) | Message::Close(_) => return Ok(None),
            Message::Ping(_) => socket.flush().await?,
            _ => {}
        }
    }
    Ok(None)
}

async fn drain_channel(socket: &mut Option<Socket>) {
    let Some(socket) = socket else {
        return pending().await;
    };
    while let Some(Ok(message)) = socket.next().await {
        match message {
            Message::Close(_) => break,
            Message::Ping(_) if socket.flush().await.is_err() => break,
            _ => {}
        }
    }
}
