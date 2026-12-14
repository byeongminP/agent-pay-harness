//! Stripe webhook signatures and the authorization payloads the gateway accepts.
//!
//! The signing secret is the whole string, including a `whsec_` prefix. The
//! signed message is `timestamp + "." + raw body`. Debug header entries
//! (`v0`, `secret`, `destination`, `payload`) are ignored.

use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;
use std::time::Duration;

type HmacSha256 = Hmac<Sha256>;

/// Stripe's documented default. A tolerance of zero skips the recency check
/// and still verifies the HMAC. The simulator uses zero because its timestamps
/// come from the seed.
pub const SIGNATURE_TOLERANCE: Duration = Duration::from_secs(300);

const MAX_ID_LEN: usize = 255;
const MAX_MERCHANT_LEN: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureError {
    Missing,
    Malformed,
    Stale,
    Mismatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealtimeAuth {
    pub authorization_id: String,
    pub card_id: String,
    pub amount_cents: i64,
    pub currency: Option<String>,
    pub merchant: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RealtimeBody {
    Auth(RealtimeAuth),
    /// Signed event that belongs on the async webhook route.
    WrongType,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookEvent {
    pub event_id: String,
    pub event_type: String,
    pub authorization_id: Option<String>,
    pub status: Option<String>,
}

pub fn verify(
    secret: &str,
    header: Option<&str>,
    body: &[u8],
    now_unix: i64,
    tolerance: Duration,
) -> Result<(), SignatureError> {
    let header = header.ok_or(SignatureError::Missing)?;
    let mut timestamp: Option<&str> = None;
    let mut signatures: Vec<&str> = Vec::new();
    for part in header.split(',') {
        let Some((key, value)) = part.trim().split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "t" => match timestamp {
                Some(prev) if prev != value => return Err(SignatureError::Malformed),
                Some(_) => {}
                None => timestamp = Some(value),
            },
            "v1" if !value.is_empty() => signatures.push(value),
            _ => {}
        }
    }
    let timestamp = timestamp.ok_or(SignatureError::Malformed)?;
    if signatures.is_empty() {
        return Err(SignatureError::Malformed);
    }
    let ts: i64 = timestamp.parse().map_err(|_| SignatureError::Malformed)?;
    if !tolerance.is_zero() && ts.abs_diff(now_unix) > tolerance.as_secs() {
        return Err(SignatureError::Stale);
    }
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).map_err(|_| SignatureError::Malformed)?;
    mac.update(timestamp.as_bytes());
    mac.update(b".");
    mac.update(body);
    let expected = mac.finalize().into_bytes();
    let expected = expected.as_slice();
    let mut matched = false;
    for signature in signatures {
        let Ok(bytes) = hex::decode(signature) else {
            continue;
        };
        if bytes.len() == expected.len() {
            matched |= constant_time_eq(&bytes, expected);
        }
    }
    if matched {
        Ok(())
    } else {
        Err(SignatureError::Mismatch)
    }
}

pub fn parse_realtime(body: &[u8]) -> RealtimeBody {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return RealtimeBody::Invalid;
    };
    if !value.is_object() {
        return RealtimeBody::Invalid;
    }
    if let Some(event_type) = value.get("type").and_then(Value::as_str) {
        if event_type != "issuing_authorization.request" {
            return RealtimeBody::WrongType;
        }
    }
    let object = if value.get("data").is_some() {
        match value.pointer("/data/object") {
            Some(object) if object.is_object() => object,
            _ => return RealtimeBody::Invalid,
        }
    } else {
        &value
    };
    match extract_auth(object) {
        Some(auth) => RealtimeBody::Auth(auth),
        None => RealtimeBody::Invalid,
    }
}

pub fn parse_webhook(body: &[u8]) -> Result<WebhookEvent, ()> {
    let value: Value = serde_json::from_slice(body).map_err(|_| ())?;
    if !value.is_object() {
        return Err(());
    }
    let event_id = text(value.get("id"))
        .or_else(|| text(value.get("event_id")))
        .filter(|id| valid_opaque_id(id))
        .ok_or(())?;
    let event_type = text(value.get("type")).unwrap_or_default();
    if !valid_event_type(&event_type) {
        return Err(());
    }
    let object = if value.get("data").is_some() {
        value.pointer("/data/object")
    } else {
        None
    };
    let (authorization_id, status) = if let Some(object) = object {
        let authorization_id = authorization_id(object).filter(|id| valid_opaque_id(id));
        // Prefer request_history webhook fallback reasons so the reconciler can
        // treat lost approvals as decision mismatches (Q29 / Q37 / §15).
        let status = fallback_reason(object)
            .or_else(|| text(object.get("status")));
        (authorization_id, status)
    } else {
        let authorization_id = text(value.get("authorization_id")).filter(|id| valid_opaque_id(id));
        let status = text(value.get("status"));
        (authorization_id, status)
    };
    let status = status
        .map(|status| status.to_ascii_lowercase())
        .filter(|status| valid_status(status));
    Ok(WebhookEvent {
        event_id,
        event_type,
        authorization_id,
        status,
    })
}

fn fallback_reason(object: &Value) -> Option<String> {
    let history = object.get("request_history")?.as_array()?;
    for entry in history {
        let reason = text(entry.get("reason"))?.to_ascii_lowercase();
        if reason == "webhook_timeout" || reason == "webhook_error" {
            return Some(reason);
        }
    }
    None
}

pub fn updates_authorization(event_type: &str) -> bool {
    matches!(
        event_type,
        "issuing_authorization.created" | "issuing_authorization.updated"
    )
}

pub fn valid_opaque_id(id: &str) -> bool {
    (1..=MAX_ID_LEN).contains(&id.len()) && id.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

/// Map a Stripe statement descriptor, or a simulator slug, to a merchant id.
///
/// Display names become slugs (`Tony's Pizza` → `tonys-pizza`). The mandate's
/// own merchant id is never substituted: a lookalike must stay a different id.
pub fn merchant_slug(raw: &str) -> String {
    let mut lowered = String::new();
    for ch in raw.trim().chars() {
        if ch == '\'' || ch == '\u{2019}' {
            continue;
        }
        lowered.push(ch.to_ascii_lowercase());
    }
    if is_slug(&lowered) {
        return lowered;
    }
    let mut out = String::new();
    let mut hyphen = true;
    for ch in lowered.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            hyphen = false;
        } else if !hyphen {
            out.push('-');
            hyphen = true;
        }
    }
    if out.ends_with('-') {
        out.pop();
    }
    out
}

fn extract_auth(object: &Value) -> Option<RealtimeAuth> {
    let authorization_id = authorization_id(object).filter(|id| valid_opaque_id(id))?;
    let card_id = card_id(object).filter(|id| valid_opaque_id(id))?;
    let (amount_cents, currency) = amount_currency(object)?;
    let raw_merchant = raw_merchant(object);
    if raw_merchant
        .as_ref()
        .is_some_and(|merchant| merchant.chars().count() > MAX_MERCHANT_LEN)
    {
        return None;
    }
    let merchant = raw_merchant
        .as_deref()
        .map(merchant_slug)
        .unwrap_or_default();
    Some(RealtimeAuth {
        authorization_id,
        card_id,
        amount_cents,
        currency,
        merchant,
    })
}

fn authorization_id(object: &Value) -> Option<String> {
    if let Some(id) = text(object.get("authorization_id")) {
        return Some(id);
    }
    let id = text(object.get("id"))?;
    if id.starts_with("evt_") {
        return None;
    }
    Some(id)
}

fn card_id(object: &Value) -> Option<String> {
    if let Some(id) = text(object.get("card_id")) {
        return Some(id);
    }
    match object.get("card")? {
        Value::String(id) => Some(id.clone()),
        Value::Object(_) => text(object.pointer("/card/id")),
        _ => None,
    }
}

fn amount_currency(object: &Value) -> Option<(i64, Option<String>)> {
    if let Some(cents) = json_i64(object.get("amount_cents")) {
        return Some((cents, text(object.get("currency"))));
    }
    if let Some(pending) = object
        .get("pending_request")
        .filter(|value| value.is_object())
    {
        if let Some(amount) = json_i64(pending.get("amount")) {
            let currency = text(pending.get("currency")).or_else(|| text(object.get("currency")));
            return Some((amount, currency));
        }
    }
    Some((
        json_i64(object.get("amount"))?,
        text(object.get("currency")),
    ))
}

fn raw_merchant(object: &Value) -> Option<String> {
    for key in ["merchant", "merchant_id"] {
        if let Some(value) = text(object.get(key)) {
            if !value.trim().is_empty() {
                return Some(value);
            }
        }
    }
    text(object.pointer("/merchant_data/name")).filter(|value| !value.trim().is_empty())
}

fn text(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_string)
}

fn json_i64(value: Option<&Value>) -> Option<i64> {
    value.and_then(Value::as_i64)
}

fn is_slug(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value.ends_with('-')
        && !value.contains("--")
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

fn valid_event_type(value: &str) -> bool {
    (1..=MAX_ID_LEN).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.')
}

fn valid_status(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}
