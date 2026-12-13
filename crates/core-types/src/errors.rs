use crate::money::format_usd;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReasonCode {
    Ok,
    CartMismatch,
    MissingLock,
    LockConflict,
    AmountMismatch,
    MerchantMismatch,
    MandateExpired,
    NewerCart,
    AlreadySigned,
    CardNotIssued,
    NotFound,
    DeadlineExceeded,
    StoreSignatureInvalid,
    Duplicate,
    AgentFailed,
    LeaseHeld,
    TotalMismatch,
    InvalidArgument,
    Unavailable,
    Internal,
}

impl ReasonCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::CartMismatch => "cart_mismatch",
            Self::MissingLock => "missing_lock",
            Self::LockConflict => "lock_conflict",
            Self::AmountMismatch => "amount_mismatch",
            Self::MerchantMismatch => "merchant_mismatch",
            Self::MandateExpired => "mandate_expired",
            Self::NewerCart => "newer_cart",
            Self::AlreadySigned => "already_signed",
            Self::CardNotIssued => "card_not_issued",
            Self::NotFound => "not_found",
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::StoreSignatureInvalid => "store_signature_invalid",
            Self::Duplicate => "duplicate",
            Self::AgentFailed => "agent_failed",
            Self::LeaseHeld => "lease_held",
            Self::TotalMismatch => "total_mismatch",
            Self::InvalidArgument => "invalid_argument",
            Self::Unavailable => "unavailable",
            Self::Internal => "internal",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "ok" => Self::Ok,
            "cart_mismatch" => Self::CartMismatch,
            "missing_lock" => Self::MissingLock,
            "lock_conflict" => Self::LockConflict,
            "amount_mismatch" => Self::AmountMismatch,
            "merchant_mismatch" => Self::MerchantMismatch,
            "mandate_expired" => Self::MandateExpired,
            "newer_cart" => Self::NewerCart,
            "already_signed" => Self::AlreadySigned,
            "card_not_issued" => Self::CardNotIssued,
            "not_found" => Self::NotFound,
            "deadline_exceeded" => Self::DeadlineExceeded,
            "store_signature_invalid" => Self::StoreSignatureInvalid,
            "duplicate" => Self::Duplicate,
            "agent_failed" => Self::AgentFailed,
            "lease_held" => Self::LeaseHeld,
            "total_mismatch" => Self::TotalMismatch,
            "invalid_argument" => Self::InvalidArgument,
            "unavailable" => Self::Unavailable,
            "internal" => Self::Internal,
            _ => return None,
        })
    }
}

impl std::fmt::Display for ReasonCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Wireframe text after "Blocked · ". Example: `$31.85 ≠ $1.85`.
pub fn amount_mismatch_reason(charged_cents: i64, signed_cents: i64) -> String {
    format!(
        "{} ≠ {}",
        format_usd(charged_cents),
        format_usd(signed_cents)
    )
}
