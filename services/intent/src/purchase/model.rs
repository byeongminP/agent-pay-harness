use super::error::PurchaseError;
use core_types::{
    Arm, CartBody, CartMandate, PurchaseId, PurchaseState, ReasonCode, Receipt, RequestId,
    SignedCart, UserId,
};
use std::time::Duration;

/// The 14 purchase states frozen on [`PurchaseState`].
pub fn frozen_states() -> &'static [PurchaseState] {
    PurchaseState::all()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurchaseRecord {
    pub purchase_id: PurchaseId,
    pub user_id: UserId,
    pub request_id: RequestId,
    pub arm: Arm,
    pub state: PurchaseState,
    pub attempt_no: i32,
    pub simulated: bool,
    pub agent_cart_total_cents: Option<i64>,
}

#[derive(Debug, Clone)]
pub(crate) struct PurchaseRow {
    pub purchase_id: PurchaseId,
    pub user_id: UserId,
    pub request_id: RequestId,
    pub arm: Arm,
    pub state: PurchaseState,
    pub attempt_no: i32,
    pub simulated: bool,
    pub agent_cart_total_cents: Option<i64>,
}

impl PurchaseRow {
    pub(crate) fn record(&self) -> PurchaseRecord {
        PurchaseRecord {
            purchase_id: self.purchase_id.clone(),
            user_id: self.user_id.clone(),
            request_id: self.request_id.clone(),
            arm: self.arm,
            state: self.state,
            attempt_no: self.attempt_no,
            simulated: self.simulated,
            agent_cart_total_cents: self.agent_cart_total_cents,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CreatePurchase {
    pub request_id: RequestId,
    pub user_id: UserId,
    pub arm: Arm,
    pub prompt: String,
    pub simulated: bool,
    /// Load runner owns the purchase loop; do not call StartPurchase.
    pub defer_runner: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateResult {
    pub purchase: PurchaseRecord,
    pub idempotent_replay: bool,
}

#[derive(Debug, Clone)]
pub struct PurchaseSummaryRow {
    pub purchase: PurchaseRecord,
    pub title: String,
    pub amount_label: String,
    pub status_label: String,
    pub tone: String,
    pub payload_json: String,
}

#[derive(Debug, Clone)]
pub struct ProposeCart {
    pub purchase_id: PurchaseId,
    pub cart: SignedCart,
    /// Parsed cart stored in `signed_carts.cart_json`.
    pub cart_json: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposeResult {
    pub purchase: PurchaseRecord,
    pub mandate_id: String,
    pub canonical_json: String,
    pub mandate_hash_hex: String,
    pub webauthn_challenge_b64url: String,
    pub idempotent_replay: bool,
}

#[derive(Debug, Clone)]
pub struct Assertion {
    pub credential_id: String,
    pub authenticator_data: Vec<u8>,
    pub client_data_json: Vec<u8>,
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct SignMandate {
    pub purchase_id: PurchaseId,
    pub signed_cart_id: core_types::SignedCartId,
    pub mandate_id: core_types::MandateId,
    pub assertion: Assertion,
    /// Set only after `auth.verify_mandate_assertion` accepted this assertion.
    /// Required when `passkey_credentials.public_key` is a webauthn-rs document.
    pub passkey_verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignResult {
    pub purchase: PurchaseRecord,
    pub idempotent_replay: bool,
    pub error: Option<ReasonCode>,
}

#[derive(Debug, Clone)]
pub struct CheckoutCart {
    pub purchase_id: PurchaseId,
    pub attempt_no: i32,
    pub body: CartBody,
}

#[derive(Debug, Clone)]
pub struct PostReceipt {
    pub purchase_id: PurchaseId,
    pub receipt: Receipt,
    pub receipt_json: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckResult {
    Match,
    Mismatch,
}

impl CheckResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Match => "match",
            Self::Mismatch => "mismatch",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "match" => Some(Self::Match),
            "mismatch" => Some(Self::Mismatch),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptResult {
    pub purchase: PurchaseRecord,
    pub check_result: CheckResult,
    pub check_reason: String,
    pub idempotent_replay: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeResult {
    pub purchase: PurchaseRecord,
    pub progressed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurchaseEventRecord {
    pub purchase_id: String,
    pub seq: i64,
    pub event_type: String,
    pub idem_key: String,
    pub payload_json: String,
    pub at: String,
    pub state: PurchaseState,
}

#[derive(Debug, Clone)]
pub struct PurchaseConfig {
    pub lease_owner: String,
    pub rp_id: String,
    pub origin: String,
    /// Store `LockCart` calls per drive, including the first.
    pub lock_attempts: u32,
    pub lock_backoff: Duration,
}

impl Default for PurchaseConfig {
    fn default() -> Self {
        Self {
            lease_owner: default_lease_owner(),
            rp_id: "localhost".into(),
            origin: "http://localhost:3000".into(),
            lock_attempts: 3,
            lock_backoff: Duration::from_millis(200),
        }
    }
}

impl PurchaseConfig {
    /// Unset variables use the defaults. A set variable that does not parse is an error.
    pub fn from_env() -> Result<Self, PurchaseError> {
        let mut config = Self::default();
        if let Ok(owner) = std::env::var("LEASE_OWNER") {
            if !owner.trim().is_empty() {
                config.lease_owner = owner;
            }
        }
        if let Ok(rp_id) = std::env::var("WEBAUTHN_RP_ID") {
            if !rp_id.trim().is_empty() {
                config.rp_id = rp_id;
            }
        }
        if let Ok(origin) = std::env::var("WEBAUTHN_ORIGIN") {
            if !origin.trim().is_empty() {
                config.origin = origin;
            }
        } else if let Ok(origin) = std::env::var("WEBAUTHN_RP_ORIGIN") {
            if !origin.trim().is_empty() {
                config.origin = origin;
            }
        }
        if let Ok(raw) = std::env::var("LOCK_ATTEMPTS") {
            config.lock_attempts = parse_env_u32("LOCK_ATTEMPTS", &raw)?;
        }
        if let Ok(raw) = std::env::var("LOCK_BACKOFF_MS") {
            config.lock_backoff =
                Duration::from_millis(u64::from(parse_env_u32("LOCK_BACKOFF_MS", &raw)?));
        }
        if config.lock_attempts == 0 {
            return Err(PurchaseError::Db("LOCK_ATTEMPTS must be at least 1".into()));
        }
        Ok(config)
    }

    pub(crate) fn attempts(&self) -> u32 {
        self.lock_attempts.max(1)
    }
}

fn parse_env_u32(name: &str, raw: &str) -> Result<u32, PurchaseError> {
    raw.trim()
        .parse::<u32>()
        .map_err(|_| PurchaseError::Db(format!("{name} is not an integer")))
}

pub(crate) fn default_lease_owner() -> String {
    let host = std::env::var("HOSTNAME").unwrap_or_else(|_| "intent".into());
    format!("intent:{host}:{}", std::process::id())
}

pub(crate) fn payload(state: PurchaseState, mut extra: serde_json::Value) -> serde_json::Value {
    let Some(map) = extra.as_object_mut() else {
        return serde_json::json!({
            "state": state.as_str(),
            "detail": extra,
        });
    };
    map.insert(
        "state".to_string(),
        serde_json::Value::String(state.as_str().to_string()),
    );
    extra
}

/// Pending mandate carried in the `cart_proposed` event until the user signs.
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct ProposedMandate {
    pub signed_cart_id: String,
    pub mandate_id: String,
    pub expires_at: String,
    pub mandate_hash: String,
    pub canonical_json: String,
    pub webauthn_challenge_b64url: String,
}

pub(crate) fn proposed_from(value: &serde_json::Value) -> Result<ProposedMandate, PurchaseError> {
    serde_json::from_value(value.clone()).map_err(|_| PurchaseError::Reason(ReasonCode::Internal))
}

pub(crate) fn mandate_wire(mandate: &CartMandate) -> (String, String, String) {
    let canonical = String::from_utf8(mandate.canonical_json())
        .unwrap_or_else(|_| String::from_utf8_lossy(&mandate.canonical_json()).into_owned());
    (
        canonical,
        mandate.mandate_hash_hex(),
        mandate.webauthn_challenge_b64url(),
    )
}
