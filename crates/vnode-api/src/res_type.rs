use axum::http::StatusCode;
use axum::Json;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

#[derive(Serialize)]
pub struct ResType<T = ()> {
    pub code: &'static str,

    #[serde(serialize_with = "serialize_status")]
    pub status: StatusCode,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
}

impl<T> ResType<T> {
    pub fn new(
        code: &'static str,
        status: StatusCode,
        data: Option<T>,
    ) -> Self {
        Self {
            code,
            status,
            data,
        }
    }
}

impl ResType<()> {
    pub fn empty(
        code: &'static str,
        status: StatusCode,
    ) -> Self {
        Self {
            code,
            status,
            data: None,
        }
    }
}

impl<T: Serialize> IntoResponse for ResType<T> {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(self)
        )
            .into_response()
    }
}

fn serialize_status<S: serde::Serializer>(
    status: &StatusCode,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_u16(status.as_u16())
}