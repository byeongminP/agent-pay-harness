use core_types::{IdError, IdempotencyError};

#[derive(Debug, thiserror::Error)]
pub enum EventLogError {
    #[error("purchase not found")]
    NotFound,
    #[error("authorization not found")]
    AuthorizationNotFound,
    #[error("lease owner is empty, too long, or has control characters")]
    BadOwner,
    #[error("webhook event id is empty or invalid")]
    BadEventId,
    #[error("webhook type is empty or invalid")]
    BadEventTypeName,
    #[error("final status is empty or invalid")]
    BadStatus,
    #[error("stored event type {0} is not in the frozen set")]
    UnknownEventType(String),
    #[error("stored purchase state {0} is not in the frozen set")]
    UnknownState(String),
    #[error("stored arm {0} is not in the frozen set")]
    UnknownArm(String),
    #[error("attempt_no {0} is out of range")]
    BadAttempt(i32),
    #[error("event seq overflow")]
    SeqOverflow,
    #[error(transparent)]
    Idempotency(#[from] IdempotencyError),
    #[error(transparent)]
    Id(#[from] IdError),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    Fault(#[from] faults::Dropped),
    /// Transport or adapter failures outside sqlx (e.g. gateway gRPC).
    #[error("{0}")]
    Other(String),
}
