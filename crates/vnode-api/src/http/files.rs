use crate::{res_codes as codes, res_type::ResType};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::time::timeout_at;
use vnode_core::{
    AppState,
    services::files::{Action, Error, Progress, Request, Transfer},
};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/instances/{id}/files", get(list).post(action))
        .route("/instances/{id}/files/download", get(download))
        .route("/instances/{id}/files/upload", put(upload))
        .route("/instances/{id}/files/text", get(text).put(edit))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Location {
    path: String,
    application_id: Option<String>,
    mode: Option<String>,
    #[serde(default)]
    overwrite: bool,
}

impl Location {
    fn request(self, action: Action) -> Request {
        Request {
            action,
            path: self.path,
            application_id: self.application_id,
            destination: None,
            mode: self.mode,
            overwrite: self.overwrite,
            recursive: false,
        }
    }
}
type Params = Result<Query<Location>, QueryRejection>;
type Reply = Result<Response, Failure>;
struct Failure(Error);
impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Self(e)
    }
}
fn failed(error: &Error) -> ResType<Value> {
    use StatusCode as S;
    let (status, code) = match error {
        Error::Invalid | Error::InvalidPath | Error::Interrupted => {
            (S::BAD_REQUEST, codes::INVALID_INPUT)
        }
        Error::Missing => (S::NOT_FOUND, codes::NOT_FOUND),
        Error::Denied => (S::FORBIDDEN, codes::FORBIDDEN),
        Error::Conflict => (S::CONFLICT, codes::CONFLICT),
        Error::Offline => (S::CONFLICT, codes::INVALID_STATE),
        Error::Limit => (S::PAYLOAD_TOO_LARGE, codes::INSUFFICIENT_RESOURCES),
        Error::Full => (S::INSUFFICIENT_STORAGE, codes::INSUFFICIENT_RESOURCES),
        Error::Timeout => (S::GATEWAY_TIMEOUT, codes::TIMEOUT),
        Error::Busy => (S::TOO_MANY_REQUESTS, codes::RATE_LIMITED),
        Error::Guest => (S::BAD_GATEWAY, codes::OPERATION_FAILED),
    };
    ResType::new(code, status, Some(json!({"message":error.to_string()})))
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        failed(&self.0).into_response()
    }
}
fn ok(data: impl Serialize) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        ResType::new(codes::OK, StatusCode::OK, Some(data)),
    )
        .into_response()
}
fn body_error(error: JsonRejection) -> Error {
    if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
        Error::Limit
    } else {
        Error::Invalid
    }
}

async fn begin(state: &AppState, id: &str, q: Params, action: Action) -> Result<Transfer, Error> {
    let Query(location) = q.map_err(|_| Error::InvalidPath)?;
    state
        .services
        .files
        .start(id, location.request(action))
        .await
}

async fn list(State(s): State<Arc<AppState>>, Path(id): Path<String>, q: Params) -> Reply {
    let entries = begin(&s, &id, q, Action::List).await?.list().await?;
    Ok(ok(json!({"entries":entries})))
}

async fn text(State(s): State<Arc<AppState>>, Path(id): Path<String>, q: Params) -> Reply {
    let text = begin(&s, &id, q, Action::Text).await?.text().await?;
    Ok(ok(json!({"text":text})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    text: String,
}
async fn edit(
    State(s): State<Arc<AppState>>,
    Path(id): Path<String>,
    q: Params,
    body: Result<Json<Edit>, JsonRejection>,
) -> Reply {
    let Json(edit) = body.map_err(body_error)?;
    if edit.text.len() > 1024 * 1024 {
        return Err(Error::Limit.into());
    }
    write(&s, id, q, Body::from(edit.text)).await
}

async fn upload(
    State(s): State<Arc<AppState>>,
    Path(id): Path<String>,
    q: Params,
    headers: HeaderMap,
    body: Body,
) -> Reply {
    if headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|n| n > s.services.files.upload_bytes)
    {
        return Err(Error::Limit.into());
    }
    write(&s, id, q, body).await
}

async fn write(s: &AppState, id: String, q: Params, body: Body) -> Reply {
    let mut transfer = begin(s, &id, q, Action::Upload).await?;
    let size = timeout_at(transfer.deadline, async {
        let mut input = body.into_data_stream();
        while let Some(data) = input.next().await {
            transfer.send(data.map_err(|_| Error::Interrupted)?).await?;
        }
        transfer.commit().await
    })
    .await
    .map_err(|_| Error::Timeout)??;
    Ok(ok(json!({"bytes":size})))
}

async fn download(State(s): State<Arc<AppState>>, Path(id): Path<String>, q: Params) -> Reply {
    let mut transfer = begin(&s, &id, q, Action::Download).await?;
    let size = transfer.download_size().await?;
    let data = stream::try_unfold(transfer, |mut t| async move {
        Ok::<_, Error>(t.read().await?.map(|chunk| (chunk, t)))
    });
    let mut response = Body::from_stream(data).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, size.into());
    headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        header::HeaderValue::from_static("attachment"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

async fn action(
    State(s): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Result<Json<Request>, JsonRejection>,
) -> Reply {
    let Json(request) = body.map_err(body_error)?;
    let progress = request.action.reports_progress() || request.recursive;
    let mut transfer = s.services.files.start(&id, request).await?;
    if !progress {
        transfer.complete().await?;
        return Ok(ok(json!({"state":"complete"})));
    }
    let first = transfer.progress().await?;
    let frames = stream::unfold(Some((transfer, first)), |state| async move {
        let (mut t, first) = state?;
        let result = if first.is_some() {
            Ok(first)
        } else {
            t.progress().await
        };
        let more = matches!(result, Ok(Some(_)));
        let frame = progress_frame(result);
        Some((
            Ok::<_, std::convert::Infallible>(frame),
            more.then_some((t, None)),
        ))
    });
    Ok((
        [
            (header::CONTENT_TYPE, "application/x-ndjson"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(frames),
    )
        .into_response())
}

fn progress_frame(result: Result<Option<Progress>, Error>) -> Bytes {
    let frame = match result {
        Ok(Some(p)) => ResType::new(
            codes::ACCEPTED,
            StatusCode::ACCEPTED,
            Some(json!({"state":"running","progress":p})),
        ),
        Ok(None) => ResType::new(codes::OK, StatusCode::OK, Some(json!({"state":"complete"}))),
        Err(e) => failed(&e),
    };
    let mut bytes = serde_json::to_vec(&frame).expect("serializable file progress");
    bytes.push(b'\n');
    bytes.into()
}
