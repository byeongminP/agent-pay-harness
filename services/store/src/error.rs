use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use core_types::ReasonCode;
use serde_json::json;
use tonic::Status;

/// Failures the store returns. Internal detail is logged, not sent to clients.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("{0}")]
    NotFound(&'static str),
    #[error("lock_conflict")]
    LockConflict,
    #[error("unavailable")]
    Unavailable,
    #[error("{0}")]
    Internal(String),
}

impl AppError {
    pub fn internal(err: impl std::fmt::Display) -> Self {
        let message = err.to_string();
        tracing::error!("{message}");
        Self::Internal(message)
    }

    /// gRPC status. `lock_conflict` is the whole message: `LockCartResponse` has no error field.
    pub fn into_status(self) -> Status {
        match self {
            Self::Invalid(detail) => {
                tracing::debug!(detail, "invalid argument");
                Status::invalid_argument(ReasonCode::InvalidArgument.as_str())
            }
            Self::NotFound(detail) => {
                tracing::debug!(detail, "not found");
                Status::not_found(ReasonCode::NotFound.as_str())
            }
            Self::LockConflict => Status::failed_precondition(ReasonCode::LockConflict.as_str()),
            Self::Unavailable => Status::unavailable(ReasonCode::Unavailable.as_str()),
            Self::Internal(_) => Status::internal(ReasonCode::Internal.as_str()),
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, error, detail) = match &self {
            Self::Invalid(detail) => (StatusCode::BAD_REQUEST, "invalid_argument", Some(*detail)),
            Self::NotFound(detail) => (StatusCode::NOT_FOUND, "not_found", Some(*detail)),
            Self::LockConflict => (StatusCode::CONFLICT, "lock_conflict", None),
            Self::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "unavailable", None),
            Self::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal", None),
        };
        let body = match detail {
            Some(detail) => json!({"error": error, "detail": detail}),
            None => json!({"error": error}),
        };
        (status, Json(body)).into_response()
    }
}
