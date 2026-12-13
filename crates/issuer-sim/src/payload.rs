use serde_json::{json, Value};

pub const STRIPE_API_VERSION: &str = "2026-11-18.endive";
pub const EVENT_REQUEST: &str = "issuing_authorization.request";
pub const EVENT_CREATED: &str = "issuing_authorization.created";
pub const EVENT_UPDATED: &str = "issuing_authorization.updated";

pub const REASON_WEBHOOK_APPROVED: &str = "webhook_approved";
pub const REASON_WEBHOOK_DECLINED: &str = "webhook_declined";
pub const REASON_WEBHOOK_TIMEOUT: &str = "webhook_timeout";
pub const REASON_SPENDING_CONTROLS: &str = "spending_controls";
pub const REASON_CARD_CANCELED: &str = "card_canceled";
pub const REASON_VERIFICATION_FAILED: &str = "verification_failed";

pub(crate) const AUTH_PENDING: &str = "pending";
pub(crate) const AUTH_CLOSED: &str = "closed";

/// Fields the gateway needs. No PAN and no CVC.
#[derive(Clone)]
pub(crate) struct Snapshot {
    pub auth_id: String,
    pub amount_cents: i64,
    pub merchant_id: String,
    pub purchase_id: String,
    pub idempotency_key: String,
    pub approved: bool,
    pub status: &'static str,
    pub reason: Option<&'static str>,
    pub pending: bool,
    pub auth_created: u64,
    pub card_id: String,
    pub last4: String,
    pub exp_month: u32,
    pub exp_year: u32,
    pub card_status: &'static str,
    pub spending_limit_cents: i64,
    pub merchant_lock: String,
    pub currency: String,
}

#[derive(Clone)]
pub(crate) struct BuiltEvent {
    pub event_id: String,
    pub timestamp: u64,
    pub body: Vec<u8>,
}

pub(crate) fn event(
    snapshot: &Snapshot,
    event_id: &str,
    event_type: &str,
    created: u64,
) -> BuiltEvent {
    let pending_request = if snapshot.pending {
        json!({
            "amount": snapshot.amount_cents,
            "currency": snapshot.currency,
            "is_amount_controllable": false,
            "merchant_amount": snapshot.amount_cents,
            "merchant_currency": snapshot.currency,
        })
    } else {
        Value::Null
    };
    let request_history = if let Some(reason) = snapshot.reason {
        json!([{
            "amount": snapshot.amount_cents,
            "approved": snapshot.approved,
            "created": snapshot.auth_created,
            "currency": snapshot.currency,
            "merchant_amount": snapshot.amount_cents,
            "merchant_currency": snapshot.currency,
            "reason": reason,
            "reason_message": Value::Null,
        }])
    } else {
        json!([])
    };
    let authorization = json!({
        "id": snapshot.auth_id,
        "object": "issuing.authorization",
        "amount": snapshot.amount_cents,
        "approved": snapshot.approved,
        "authorization_method": "online",
        "card": {
            "id": snapshot.card_id,
            "object": "issuing.card",
            "brand": "Visa",
            "currency": snapshot.currency,
            "exp_month": snapshot.exp_month,
            "exp_year": snapshot.exp_year,
            "last4": snapshot.last4,
            "metadata": {
                "merchant_lock": snapshot.merchant_lock,
                "purchase_id": snapshot.purchase_id,
            },
            "spending_controls": {
                "spending_limits": [{
                    "amount": snapshot.spending_limit_cents,
                    "interval": "all_time",
                }],
                "spending_limits_currency": snapshot.currency,
            },
            "status": snapshot.card_status,
            "type": "virtual",
        },
        "created": snapshot.auth_created,
        "currency": snapshot.currency,
        "livemode": false,
        "merchant_amount": snapshot.amount_cents,
        "merchant_currency": snapshot.currency,
        "merchant_data": {
            "category": "eating_places_restaurants",
            "category_code": "5812",
            "name": snapshot.merchant_id,
            "network_id": snapshot.merchant_id,
        },
        "metadata": {
            "idempotency_key": snapshot.idempotency_key,
            "merchant_id": snapshot.merchant_id,
            "purchase_id": snapshot.purchase_id,
        },
        "pending_request": pending_request,
        "request_history": request_history,
        "status": snapshot.status,
    });
    let value = json!({
        "id": event_id,
        "object": "event",
        "api_version": STRIPE_API_VERSION,
        "created": created,
        "data": { "object": authorization },
        "livemode": false,
        "pending_webhooks": 1,
        "request": { "id": Value::Null, "idempotency_key": Value::Null },
        "type": event_type,
    });
    BuiltEvent {
        event_id: event_id.to_string(),
        timestamp: created,
        body: serde_json::to_vec(&value).expect("authorization event is json"),
    }
}
