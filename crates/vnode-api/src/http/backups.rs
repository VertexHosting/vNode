use crate::{res_codes as codes, res_type::ResType};
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, State},
    http::{StatusCode as Status, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use futures_util::stream;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use vnode_core::{
    AppState,
    services::instances::{
        InstanceActionError,
        backups::{Create, Error, SlotConfig},
    },
};

type App = State<Arc<AppState>>;
type Reply = Result<Response, Failure>;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/instances/{id}/backups", get(list).post(create))
        .route("/instances/{id}/backups/slots", post(add_slot))
        .route(
            "/instances/{id}/backups/slots/{slot}",
            put(edit_slot).delete(delete_slot),
        )
        .route("/instances/{id}/backups/{key}", delete(remove))
        .route("/instances/{id}/backups/{key}/download", get(download))
        .route("/instances/{id}/backups/{key}/restore", post(restore))
        .layer(DefaultBodyLimit::max(64 * 1024))
}

struct Failure(Error);
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self(error)
    }
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            Error::Invalid | Error::Files(_) => (Status::BAD_REQUEST, codes::INVALID_INPUT),
            Error::Missing | Error::Instance(InstanceActionError::NotFound) => {
                (Status::NOT_FOUND, codes::NOT_FOUND)
            }
            Error::Unavailable => (Status::SERVICE_UNAVAILABLE, codes::UNAVAILABLE),
            Error::TooLarge => (Status::PAYLOAD_TOO_LARGE, codes::INSUFFICIENT_RESOURCES),
            Error::Busy => (Status::CONFLICT, codes::OPERATION_IN_PROGRESS),
            Error::Instance(_) => (Status::CONFLICT, codes::INVALID_STATE),
            Error::Storage(_) | Error::Database(_) | Error::Integrity => {
                tracing::error!(error=?self.0, "Backup request failed");
                (Status::INTERNAL_SERVER_ERROR, codes::OPERATION_FAILED)
            }
        };
        ResType::new(code, status, Some(json!({"message":self.0.to_string()}))).into_response()
    }
}

async fn list(State(s): App, Path(id): Path<String>) -> Reply {
    let inventory = s.services.backups.list(&id).await?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        ResType::new(codes::OK, Status::OK, Some(inventory)),
    )
        .into_response())
}

async fn add_slot(State(s): App, Path(id): Path<String>, Json(input): Json<SlotConfig>) -> Reply {
    let slot = s.services.backups.configure(&id, None, input).await?;
    Ok(ResType::new(codes::CREATED, Status::CREATED, Some(slot)).into_response())
}

async fn edit_slot(
    State(s): App,
    Path((id, key)): Path<(String, String)>,
    Json(input): Json<SlotConfig>,
) -> Reply {
    let slot = s.services.backups.configure(&id, Some(key), input).await?;
    Ok(ResType::new(codes::OK, Status::OK, Some(slot)).into_response())
}

async fn delete_slot(State(s): App, Path((id, key)): Path<(String, String)>) -> Reply {
    s.services.backups.delete_slot(&id, &key).await?;
    Ok(Status::NO_CONTENT.into_response())
}

async fn create(State(s): App, Path(id): Path<String>, Json(input): Json<Create>) -> Reply {
    let key = s.services.backups.create(id, input).await?;
    Ok(ResType::new(codes::ACCEPTED, Status::ACCEPTED, Some(json!({"id":key}))).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Restore {
    destination: String,
}

async fn restore(
    State(s): App,
    Path((id, key)): Path<(String, String)>,
    Json(input): Json<Restore>,
) -> Reply {
    s.services
        .backups
        .restore(id, key.clone(), input.destination)
        .await?;
    Ok(ResType::new(codes::ACCEPTED, Status::ACCEPTED, Some(json!({"id":key}))).into_response())
}

async fn remove(State(s): App, Path((id, key)): Path<(String, String)>) -> Reply {
    s.services.backups.delete(&id, &key).await?;
    Ok(Status::NO_CONTENT.into_response())
}

async fn download(State(s): App, Path((id, key)): Path<(String, String)>) -> Reply {
    let (reader, size) = s.services.backups.download(&id, &key).await?;
    let data = stream::try_unfold((reader, size), |(mut reader, left)| async move {
        if left == 0 {
            return Ok::<_, std::io::Error>(None);
        }
        let length = left.min(65536);
        let mut chunk = vec![0; length as usize];
        reader.read_exact(&mut chunk).await?;
        Ok(Some((chunk, (reader, left - length))))
    });
    Ok((
        [
            (header::CONTENT_TYPE, "application/gzip".to_string()),
            (header::CACHE_CONTROL, "private, no-store".to_string()),
            (header::CONTENT_LENGTH, size.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{key}.tar.gz\""),
            ),
        ],
        Body::from_stream(data),
    )
        .into_response())
}
