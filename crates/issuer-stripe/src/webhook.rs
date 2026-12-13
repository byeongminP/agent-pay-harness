//! Stripe webhook signatures and async Issuing event parsing.
//!
//! The signature scheme is Stripe's v1: HMAC-SHA256 over `{unix_seconds}.{raw body}`,
//! keyed with the endpoint secret as raw bytes (the `whsec_` prefix is part of the
//! key, not a base64 wrapper). Unsigned header entries are ignored.

use core_types::CardStatus;
use hmac::{Hmac, Mac};
use serde_json::{Map, Value};
use sha2::Sha256;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

/// Stripe's libraries use five minutes. A zero tolerance skips the recency check.
pub const DEFAULT_WEBHOOK_TOLERANCE: Duration = Duration::from_secs(300);

/// Refuse to hash or parse a body larger than this.
pub const MAX_WEBHOOK_BYTES: usize = 1_048_576;

const FALLBACK_REASONS: &[&str] = &["webhook_timeout", "webhook_error"];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WebhookError {
    #[error("webhook secret is empty")]
    EmptySecret,
    #[error("webhook payload is too large")]
    TooLarge,
    #[error("stripe signature header is missing a timestamp")]
    MissingTimestamp,
    #[error("stripe signature header has a duplicate timestamp")]
    DuplicateTimestamp,
    #[error("webhook timestamp is invalid")]
    BadTimestamp,
    #[error("stripe signature header has no v1 signature")]
    MissingSignature,
    #[error("webhook signature does not match")]
    BadSignature,
    #[error("webhook timestamp is outside the tolerance window")]
    StaleTimestamp,
    #[error("webhook payload is not a stripe event")]
    NotAnEvent,
    #[error("webhook payload is missing {0}")]
    MissingField(&'static str),
    #[error("webhook field {0} is not usable")]
    BadId(&'static str),
    #[error("webhook status is not recognized")]
    UnknownStatus,
}

/// One verified or parsed Stripe event. `previous_attributes` is not applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsyncWebhook {
    pub event_id: String,
    pub event_type: String,
    pub created_unix: i64,
    pub livemode: bool,
    pub object: IssuingObject,
}

impl AsyncWebhook {
    pub fn authorization(&self) -> Option<&AuthorizationSnapshot> {
        match &self.object {
            IssuingObject::Authorization(auth) => Some(auth),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssuingObject {
    Authorization(AuthorizationSnapshot),
    Card(CardSnapshot),
    Transaction(TransactionSnapshot),
    /// Not an Issuing object this crate acts on. The event id is still here so an
    /// inbox can record it.
    Other {
        object_type: String,
        id: Option<String>,
    },
}

/// Current authorization, as carried on the event object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationSnapshot {
    pub authorization_id: String,
    pub card_id: String,
    pub amount_cents: i64,
    pub currency: String,
    pub approved: bool,
    pub status: AuthorizationStatus,
    pub merchant_name: Option<String>,
    pub merchant_network_id: Option<String>,
    pub merchant_category: Option<String>,
    /// Present when the card is expanded and metadata includes `merchant_lock`.
    pub merchant_lock: Option<String>,
    pub purchase_id: Option<String>,
    /// `request_history` reasons, oldest first.
    pub request_reasons: Vec<String>,
    /// Any reason is `webhook_timeout` or `webhook_error`.
    pub webhook_fallback: bool,
    /// `issuing_authorization.request` is the synchronous webhook, not an async final status.
    pub realtime: bool,
}

/// Lifecycle status Stripe puts on the authorization object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthorizationStatus {
    Pending,
    Closed,
    Reversed,
    Expired,
}

impl AuthorizationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Closed => "closed",
            Self::Reversed => "reversed",
            Self::Expired => "expired",
        }
    }

    /// Pending is still open. Closed, reversed, and expired are the object's current end states.
    pub fn is_final(self) -> bool {
        !matches!(self, Self::Pending)
    }

    fn parse(raw: &str) -> Result<Self, WebhookError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "closed" => Ok(Self::Closed),
            "reversed" => Ok(Self::Reversed),
            "expired" => Ok(Self::Expired),
            _ => Err(WebhookError::UnknownStatus),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardSnapshot {
    pub card_id: String,
    pub status: CardStatus,
    pub last4: Option<String>,
    pub spending_limit_cents: Option<i64>,
    pub merchant_lock: Option<String>,
    pub purchase_id: Option<String>,
}

/// Transaction amounts keep Stripe's sign. A capture is negative in Issuing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionSnapshot {
    pub transaction_id: String,
    pub card_id: Option<String>,
    pub authorization_id: Option<String>,
    pub amount_cents: i64,
    pub currency: String,
    pub type_name: Option<String>,
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Hex-encoded v1 signature. Used by the offline verifier to build fixtures.
pub fn v1_signature(secret: &str, timestamp_unix: i64, payload: &[u8]) -> String {
    let mac = hmac_sha256(secret, &signed_payload(timestamp_unix, payload));
    hex::encode(mac)
}

/// Check `Stripe-Signature` against the raw body.
///
/// `tolerance` of zero disables the recency check, which is Stripe's own rule for
/// that value. Any other tolerance rejects timestamps that differ from `now_unix`
/// by more than that amount in either direction.
pub fn verify_stripe_signature(
    payload: &[u8],
    signature_header: &str,
    secret: &str,
    tolerance: Duration,
    now_unix: i64,
) -> Result<(), WebhookError> {
    if payload.len() > MAX_WEBHOOK_BYTES {
        return Err(WebhookError::TooLarge);
    }
    let secret = secret.trim();
    if secret.is_empty() {
        return Err(WebhookError::EmptySecret);
    }
    let header = parse_signature_header(signature_header)?;
    let expected = hmac_sha256(secret, &signed_payload(header.timestamp, payload));
    let mut matched = false;
    for signature in &header.v1 {
        let Ok(got) = hex::decode(signature) else {
            continue;
        };
        if got.len() == expected.len() && bool::from(expected.ct_eq(&got)) {
            matched = true;
            break;
        }
    }
    if !matched {
        return Err(WebhookError::BadSignature);
    }
    let tolerance_ms = tolerance.as_millis();
    if tolerance_ms > 0 {
        let delta_ms = (now_unix as i128 - header.timestamp as i128)
            .unsigned_abs()
            .saturating_mul(1000);
        if delta_ms > tolerance_ms {
            return Err(WebhookError::StaleTimestamp);
        }
    }
    Ok(())
}

pub fn parse_async_webhook(payload: &[u8]) -> Result<AsyncWebhook, WebhookError> {
    if payload.len() > MAX_WEBHOOK_BYTES {
        return Err(WebhookError::TooLarge);
    }
    let mut value: Value = serde_json::from_slice(payload).map_err(|_| WebhookError::NotAnEvent)?;
    strip_card_secrets(&mut value);
    let obj = value.as_object().ok_or(WebhookError::NotAnEvent)?;
    if obj.get("object").and_then(Value::as_str) != Some("event") {
        return Err(WebhookError::NotAnEvent);
    }
    let event_id = required_str(obj, "id")?;
    require_opaque(&event_id, "id")?;
    let event_type = required_str(obj, "type")?;
    if event_type.len() > 128
        || event_type
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(WebhookError::BadId("type"));
    }
    let created_unix = required_i64(obj, "created")?;
    let livemode = obj
        .get("livemode")
        .and_then(Value::as_bool)
        .ok_or(WebhookError::MissingField("livemode"))?;
    let data = obj
        .get("data")
        .and_then(Value::as_object)
        .ok_or(WebhookError::MissingField("data"))?;
    let object = data
        .get("object")
        .ok_or(WebhookError::MissingField("data.object"))?;
    let parsed = parse_object(&event_type, object)?;
    Ok(AsyncWebhook {
        event_id,
        event_type,
        created_unix,
        livemode,
        object: parsed,
    })
}

pub fn verify_and_parse_async_webhook(
    payload: &[u8],
    signature_header: &str,
    secret: &str,
    now_unix: i64,
) -> Result<AsyncWebhook, WebhookError> {
    verify_stripe_signature(
        payload,
        signature_header,
        secret,
        DEFAULT_WEBHOOK_TOLERANCE,
        now_unix,
    )?;
    parse_async_webhook(payload)
}

pub(crate) fn strip_card_secrets(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("number");
            map.remove("cvc");
            map.remove("pan");
            for child in map.values_mut() {
                strip_card_secrets(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_card_secrets(item);
            }
        }
        _ => {}
    }
}

struct SignatureHeader {
    timestamp: i64,
    v1: Vec<String>,
}

fn parse_signature_header(header: &str) -> Result<SignatureHeader, WebhookError> {
    let mut timestamp = None;
    let mut v1 = Vec::new();
    if header.trim().is_empty() {
        return Err(WebhookError::MissingTimestamp);
    }
    for part in header.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        match key.trim() {
            "t" => {
                if timestamp.is_some() {
                    return Err(WebhookError::DuplicateTimestamp);
                }
                timestamp = Some(parse_timestamp(value.trim())?);
            }
            "v1" => {
                let value = value.trim();
                if !value.is_empty() {
                    v1.push(value.to_string());
                }
            }
            _ => {}
        }
    }
    let timestamp = timestamp.ok_or(WebhookError::MissingTimestamp)?;
    if v1.is_empty() {
        return Err(WebhookError::MissingSignature);
    }
    Ok(SignatureHeader { timestamp, v1 })
}

fn parse_timestamp(raw: &str) -> Result<i64, WebhookError> {
    if raw.is_empty() || raw.len() > 18 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(WebhookError::BadTimestamp);
    }
    raw.parse().map_err(|_| WebhookError::BadTimestamp)
}

fn signed_payload(timestamp: i64, payload: &[u8]) -> Vec<u8> {
    let mut out = timestamp.to_string().into_bytes();
    out.push(b'.');
    out.extend_from_slice(payload);
    out
}

fn hmac_sha256(secret: &str, message: &[u8]) -> Vec<u8> {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac-sha256 accepts any key length");
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

fn parse_object(event_type: &str, object: &Value) -> Result<IssuingObject, WebhookError> {
    let object_type = object.get("object").and_then(Value::as_str).unwrap_or("");
    if event_type.starts_with("issuing_authorization.") {
        if object_type != "issuing.authorization" {
            return Err(WebhookError::NotAnEvent);
        }
        return Ok(IssuingObject::Authorization(parse_authorization(
            event_type, object,
        )?));
    }
    if event_type.starts_with("issuing_card.") {
        if object_type != "issuing.card" {
            return Err(WebhookError::NotAnEvent);
        }
        return Ok(IssuingObject::Card(parse_card(object)?));
    }
    if event_type.starts_with("issuing_transaction.") {
        if object_type != "issuing.transaction" {
            return Err(WebhookError::NotAnEvent);
        }
        return Ok(IssuingObject::Transaction(parse_transaction(object)?));
    }
    let id = match object.get("id") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => {
            require_opaque(id, "data.object.id")?;
            Some(id.clone())
        }
        Some(_) => return Err(WebhookError::MissingField("data.object.id")),
    };
    Ok(IssuingObject::Other {
        object_type: object_type.to_string(),
        id,
    })
}

fn parse_authorization(
    event_type: &str,
    object: &Value,
) -> Result<AuthorizationSnapshot, WebhookError> {
    let map = object.as_object().ok_or(WebhookError::NotAnEvent)?;
    let authorization_id = required_str(map, "id")?;
    require_opaque(&authorization_id, "id")?;
    let card = map.get("card").ok_or(WebhookError::MissingField("card"))?;
    let (card_id, merchant_lock, purchase_id) = card_fields(card)?;
    let amount_cents = required_i64(map, "amount")?;
    let currency = parse_currency(&required_str(map, "currency")?)?;
    let approved = map
        .get("approved")
        .and_then(Value::as_bool)
        .ok_or(WebhookError::MissingField("approved"))?;
    let status = AuthorizationStatus::parse(&required_str(map, "status")?)?;
    let merchant = map.get("merchant_data").and_then(Value::as_object);
    let merchant_name = match merchant {
        Some(merchant) => optional_label(merchant.get("name"), "merchant_data.name")?,
        None => None,
    };
    let merchant_network_id = match merchant {
        Some(merchant) => optional_token(merchant.get("network_id"), "merchant_data.network_id")?,
        None => None,
    };
    let merchant_category = match merchant {
        Some(merchant) => optional_token(merchant.get("category"), "merchant_data.category")?,
        None => None,
    };
    let request_reasons = parse_reasons(map.get("request_history"))?;
    let webhook_fallback = request_reasons
        .iter()
        .any(|reason| FALLBACK_REASONS.contains(&reason.as_str()));
    Ok(AuthorizationSnapshot {
        authorization_id,
        card_id,
        amount_cents,
        currency,
        approved,
        status,
        merchant_name,
        merchant_network_id,
        merchant_category,
        merchant_lock,
        purchase_id,
        request_reasons,
        webhook_fallback,
        realtime: event_type == "issuing_authorization.request",
    })
}

fn parse_card(object: &Value) -> Result<CardSnapshot, WebhookError> {
    let map = object.as_object().ok_or(WebhookError::NotAnEvent)?;
    let card_id = required_str(map, "id")?;
    require_opaque(&card_id, "id")?;
    let status =
        CardStatus::parse(&required_str(map, "status")?).ok_or(WebhookError::UnknownStatus)?;
    let last4 = optional_token(map.get("last4"), "last4")?;
    if let Some(last4) = &last4 {
        if last4.len() != 4 || !last4.bytes().all(|b| b.is_ascii_digit()) {
            return Err(WebhookError::BadId("last4"));
        }
    }
    let spending_limit_cents = all_time_amount(map.get("spending_controls"))?;
    Ok(CardSnapshot {
        card_id,
        status,
        last4,
        spending_limit_cents,
        merchant_lock: metadata(map, "merchant_lock"),
        purchase_id: metadata(map, "purchase_id"),
    })
}

fn parse_transaction(object: &Value) -> Result<TransactionSnapshot, WebhookError> {
    let map = object.as_object().ok_or(WebhookError::NotAnEvent)?;
    let transaction_id = required_str(map, "id")?;
    require_opaque(&transaction_id, "id")?;
    let amount_cents = required_i64(map, "amount")?;
    let currency = parse_currency(&required_str(map, "currency")?)?;
    let card_id = match map.get("card") {
        None | Some(Value::Null) => None,
        Some(card) => Some(card_fields(card)?.0),
    };
    let authorization_id = match map.get("authorization") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => {
            require_opaque(id, "authorization")?;
            Some(id.clone())
        }
        Some(Value::Object(obj)) => {
            let id = required_str(obj, "id")?;
            require_opaque(&id, "authorization")?;
            Some(id)
        }
        Some(_) => return Err(WebhookError::MissingField("authorization")),
    };
    let type_name = optional_token(map.get("type"), "type")?;
    Ok(TransactionSnapshot {
        transaction_id,
        card_id,
        authorization_id,
        amount_cents,
        currency,
        type_name,
    })
}

fn card_fields(card: &Value) -> Result<(String, Option<String>, Option<String>), WebhookError> {
    match card {
        Value::String(id) => {
            require_opaque(id, "card")?;
            Ok((id.clone(), None, None))
        }
        Value::Object(map) => {
            let id = required_str(map, "id")?;
            require_opaque(&id, "card")?;
            Ok((
                id,
                metadata(map, "merchant_lock"),
                metadata(map, "purchase_id"),
            ))
        }
        _ => Err(WebhookError::MissingField("card")),
    }
}

fn metadata(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get("metadata")
        .and_then(Value::as_object)
        .and_then(|meta| meta.get(key))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn parse_reasons(value: Option<&Value>) -> Result<Vec<String>, WebhookError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let entries = value
        .as_array()
        .ok_or(WebhookError::MissingField("request_history"))?;
    if entries.len() > 32 {
        return Err(WebhookError::BadId("request_history"));
    }
    let mut reasons = Vec::with_capacity(entries.len());
    for entry in entries {
        let reason = entry
            .get("reason")
            .and_then(Value::as_str)
            .ok_or(WebhookError::MissingField("request_history.reason"))?;
        if reason.is_empty()
            || reason.len() > 64
            || reason.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(WebhookError::BadId("request_history.reason"));
        }
        reasons.push(reason.to_string());
    }
    Ok(reasons)
}

fn all_time_amount(controls: Option<&Value>) -> Result<Option<i64>, WebhookError> {
    let Some(controls) = controls else {
        return Ok(None);
    };
    if controls.is_null() {
        return Ok(None);
    }
    let limits = controls
        .get("spending_limits")
        .and_then(Value::as_array)
        .ok_or(WebhookError::MissingField("spending_limits"))?;
    let mut amount = None;
    for limit in limits {
        if limit.get("interval").and_then(Value::as_str) != Some("all_time") {
            continue;
        }
        let next = limit
            .get("amount")
            .and_then(Value::as_i64)
            .ok_or(WebhookError::MissingField("spending_limits.amount"))?;
        if amount.is_some_and(|current| current != next) {
            return Err(WebhookError::BadId("spending_limits"));
        }
        amount = Some(next);
    }
    Ok(amount)
}

fn required_str(map: &Map<String, Value>, key: &'static str) -> Result<String, WebhookError> {
    map.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or(WebhookError::MissingField(key))
}

fn required_i64(map: &Map<String, Value>, key: &'static str) -> Result<i64, WebhookError> {
    map.get(key)
        .and_then(Value::as_i64)
        .ok_or(WebhookError::MissingField(key))
}

fn require_opaque(raw: &str, field: &'static str) -> Result<(), WebhookError> {
    if raw.is_empty() || raw.len() > 256 || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(WebhookError::BadId(field));
    }
    Ok(())
}

fn parse_currency(raw: &str) -> Result<String, WebhookError> {
    if raw.len() != 3 || !raw.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(WebhookError::BadId("currency"));
    }
    Ok(raw.to_ascii_lowercase())
}

fn optional_token(
    value: Option<&Value>,
    field: &'static str,
) -> Result<Option<String>, WebhookError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(raw) = value.as_str() else {
        return Err(WebhookError::MissingField(field));
    };
    if raw.is_empty() {
        return Ok(None);
    }
    require_opaque(raw, field)?;
    Ok(Some(raw.to_string()))
}

fn optional_label(
    value: Option<&Value>,
    field: &'static str,
) -> Result<Option<String>, WebhookError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(raw) = value.as_str() else {
        return Err(WebhookError::MissingField(field));
    };
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.len() > 128 || raw.chars().any(|c| c.is_control()) {
        return Err(WebhookError::BadId(field));
    }
    Ok(Some(raw.to_string()))
}
