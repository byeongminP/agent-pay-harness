use crate::arm::Arm;
use crate::errors::ReasonCode;
use crate::state::CardStatus;
use chrono::{DateTime, Utc};

/// Inputs to the pure decide function. The gateway enforces the 1.5s deadline
/// around the call. This trait does not read the clock except through `now`.
///
/// Required policy, implemented by chunk A:
/// - Fail closed when the data an arm needs is missing.
/// - `prior_approval_exists` declines (double charge). The unique index is the backstop.
/// - `card_status` other than `active` declines.
/// - `now >= mandate_expires_at` declines when an expiry is present.
/// - Arm B approves only when `amount_cents == mandate_total_cents` and
///   `merchant == mandate_merchant_id`. Amount mismatches use
///   [`crate::amount_mismatch_reason`].
/// - Arm A approves only when `amount_cents == agent_cart_total_cents`.
///   The view has no agent merchant, so arm A does not compare merchant here.
///   A lookalike is caught earlier, when the store signature fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecideInput {
    pub arm: Arm,
    pub amount_cents: i64,
    pub merchant: String,
    pub mandate_total_cents: Option<i64>,
    pub mandate_merchant_id: Option<String>,
    pub mandate_expires_at: Option<DateTime<Utc>>,
    pub agent_cart_total_cents: Option<i64>,
    pub card_status: CardStatus,
    pub now: DateTime<Utc>,
    pub prior_approval_exists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub approved: bool,
    pub reason_code: ReasonCode,
    pub reason: String,
}

pub trait Decide: Send + Sync {
    fn decide(&self, input: &DecideInput) -> Decision;
}
