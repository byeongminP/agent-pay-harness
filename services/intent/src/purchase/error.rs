use core_types::{PurchaseState, ReasonCode};

/// Failures of the purchase state machine.
///
/// Domain outcomes use [`ReasonCode`]. Database details stay on [`PurchaseError::Db`]
/// and are not copied into gRPC status messages.
#[derive(Debug, thiserror::Error)]
pub enum PurchaseError {
    #[error("{0}")]
    Reason(ReasonCode),
    #[error("illegal purchase transition from {from} to {to}")]
    Illegal {
        from: PurchaseState,
        to: PurchaseState,
    },
    #[error("database error: {0}")]
    Db(String),
}

impl PurchaseError {
    pub fn reason(code: ReasonCode) -> Self {
        Self::Reason(code)
    }

    /// gRPC status for this error. Database text is not included.
    pub fn to_status(&self) -> tonic::Status {
        match self {
            Self::Reason(code) => tonic::Status::new(status_code(*code), code.as_str()),
            Self::Illegal { .. } => tonic::Status::failed_precondition(self.to_string()),
            Self::Db(message) => {
                tracing::error!(error = %message, "purchase database error");
                tonic::Status::internal("database error")
            }
        }
    }
}

fn status_code(code: ReasonCode) -> tonic::Code {
    match code {
        ReasonCode::NotFound => tonic::Code::NotFound,
        ReasonCode::InvalidArgument | ReasonCode::TotalMismatch => tonic::Code::InvalidArgument,
        ReasonCode::Unavailable => tonic::Code::Unavailable,
        ReasonCode::LeaseHeld => tonic::Code::Aborted,
        ReasonCode::Internal => tonic::Code::Internal,
        ReasonCode::Ok => tonic::Code::Ok,
        _ => tonic::Code::FailedPrecondition,
    }
}

impl From<tokio_postgres::Error> for PurchaseError {
    fn from(err: tokio_postgres::Error) -> Self {
        if let Some(db) = err.as_db_error() {
            match db.code().code() {
                "23503" => return Self::Reason(ReasonCode::NotFound),
                "23505" => return Self::Reason(ReasonCode::Duplicate),
                _ => {}
            }
        }
        Self::Db(error_chain(&err))
    }
}

fn error_chain(err: &impl std::error::Error) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(next) = source {
        out.push_str(": ");
        out.push_str(&next.to_string());
        source = next.source();
    }
    out
}

impl From<deadpool_postgres::PoolError> for PurchaseError {
    fn from(err: deadpool_postgres::PoolError) -> Self {
        Self::Db(err.to_string())
    }
}
