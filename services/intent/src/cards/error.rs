use core_types::{IssuerError, PurchaseState, ReasonCode};
use tonic::Code;

/// Failures from issue, reveal, and cancel.
///
/// `Display` never includes a PAN or CVC. Issuer rejection text is dropped in
/// [`map_issuer`] because that string is allowed to echo card data.
#[derive(Debug, thiserror::Error)]
pub enum CardError {
    #[error("purchase not found")]
    NotFound,
    #[error("purchase state is not a legal terminal state")]
    BadTerminal,
    #[error("{action} is not legal from purchase state {state}")]
    WrongState {
        action: &'static str,
        state: PurchaseState,
    },
    #[error("cart lock is not confirmed")]
    LockNotConfirmed,
    #[error("card_requested has not been written")]
    NotRequested,
    #[error("mandate is missing")]
    MandateMissing,
    #[error("mandate has expired")]
    MandateExpired,
    #[error("mandate currency is not usd")]
    Currency,
    #[error("merchant id is invalid")]
    Merchant,
    #[error("cardholder name is empty")]
    Cardholder,
    #[error("arm A agent cart total is not known yet")]
    AgentCartUnknown,
    #[error("spending limit is invalid")]
    Limit,
    #[error("card is not issued")]
    NotIssued,
    #[error("card cannot be revealed")]
    NotRevealable,
    #[error("issuer rejected the card request")]
    Rejected,
    #[error("issuer card did not match the request")]
    IssuerMismatch,
    #[error("a different card is already stored for this purchase")]
    Conflict,
    #[error("card records disagree; refusing to continue")]
    Inconsistent,
    #[error("issuer unavailable")]
    Unavailable,
    #[error("issuer timed out")]
    Timeout,
    #[error("fault dropped the card call")]
    Dropped,
    #[error("event sequence overflowed")]
    SeqOverflow,
    #[error("database error: {0}")]
    Db(String),
}

impl CardError {
    pub(crate) fn from_db(err: tokio_postgres::Error) -> Self {
        let mut detail = err.to_string();
        let mut source = std::error::Error::source(&err);
        while let Some(next) = source {
            detail.push_str(": ");
            detail.push_str(&next.to_string());
            source = next.source();
        }
        Self::Db(detail)
    }

    /// True when the purchase was left in place and a later call can succeed.
    ///
    /// `Rejected` and `IssuerMismatch` are not retryable: the same request fails
    /// again. The purchase state machine decides when `issuing_card` or `canceling_card` becomes
    /// `agent_failed`. `MandateExpired` is not retryable either; the state machine moves an
    /// unissued purchase to `expired`.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Unavailable
                | Self::Timeout
                | Self::Dropped
                | Self::AgentCartUnknown
                | Self::Db(_)
        )
    }

    pub fn reason(&self) -> ReasonCode {
        match self {
            Self::NotFound | Self::MandateMissing => ReasonCode::NotFound,
            Self::BadTerminal
            | Self::Currency
            | Self::Merchant
            | Self::Cardholder
            | Self::Limit => ReasonCode::InvalidArgument,
            Self::Unavailable
            | Self::Timeout
            | Self::Dropped
            | Self::AgentCartUnknown
            | Self::Db(_) => ReasonCode::Unavailable,
            Self::NotIssued
            | Self::NotRevealable
            | Self::NotRequested
            | Self::LockNotConfirmed
            | Self::WrongState { .. } => ReasonCode::CardNotIssued,
            Self::MandateExpired => ReasonCode::MandateExpired,
            Self::Rejected
            | Self::IssuerMismatch
            | Self::Conflict
            | Self::Inconsistent
            | Self::SeqOverflow => ReasonCode::Internal,
        }
    }

    pub fn grpc_status(&self) -> tonic::Status {
        tonic::Status::new(self.grpc_code(), self.reason().as_str())
    }

    fn grpc_code(&self) -> Code {
        match self {
            Self::NotFound | Self::MandateMissing => Code::NotFound,
            Self::BadTerminal
            | Self::Currency
            | Self::Merchant
            | Self::Cardholder
            | Self::Limit => Code::InvalidArgument,
            Self::Unavailable
            | Self::Timeout
            | Self::Dropped
            | Self::AgentCartUnknown
            | Self::Db(_) => Code::Unavailable,
            Self::Rejected
            | Self::IssuerMismatch
            | Self::Conflict
            | Self::Inconsistent
            | Self::SeqOverflow
            | Self::NotIssued
            | Self::NotRevealable
            | Self::NotRequested
            | Self::LockNotConfirmed
            | Self::WrongState { .. }
            | Self::MandateExpired => Code::FailedPrecondition,
        }
    }
}

/// Drop the issuer message. It is not logged and not stored.
pub(crate) fn map_issuer(err: IssuerError) -> CardError {
    match err {
        IssuerError::Unavailable => CardError::Unavailable,
        IssuerError::Timeout => CardError::Timeout,
        IssuerError::Rejected(_) => CardError::Rejected,
    }
}
