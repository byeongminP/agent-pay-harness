use core_types::{Arm, CardStatus, EventType, MerchantId, PurchaseId, PurchaseState};
use tokio_postgres::Transaction;

use super::error::CardError;
use super::model::{CardRecord, IssuerKind, MandateSnap, Snapshot};

pub(super) async fn load(
    tx: &Transaction<'_>,
    purchase_id: &PurchaseId,
) -> Result<Snapshot, CardError> {
    let purchase = tx
        .query_opt(
            "SELECT p.state, p.arm, p.attempt_no, p.agent_cart_total_cents, u.display_name
             FROM intent.purchases p
             JOIN intent.users u ON u.user_id = p.user_id
             WHERE p.purchase_id = $1
             FOR UPDATE OF p",
            &[&purchase_id.as_str()],
        )
        .await
        .map_err(CardError::from_db)?;
    let Some(purchase) = purchase else {
        return Err(CardError::NotFound);
    };
    let state_raw: String = purchase.get(0);
    let arm_raw: String = purchase.get(1);
    let attempt_raw: i32 = purchase.get(2);
    let agent_cart_total_cents: Option<i64> = purchase.get(3);
    let display_name: String = purchase.get(4);
    let state = PurchaseState::parse(&state_raw).ok_or(CardError::Inconsistent)?;
    let arm = Arm::parse(&arm_raw).ok_or(CardError::Inconsistent)?;
    let attempt_no = attempt_no(attempt_raw)?;

    let mandate = load_mandate(tx, purchase_id).await?;
    let card = load_card(tx, purchase_id).await?;
    let events = load_events(tx, purchase_id).await?;

    Ok(Snapshot {
        state,
        arm,
        attempt_no,
        agent_cart_total_cents,
        display_name,
        mandate,
        card,
        lock_confirmed: events.lock_confirmed,
        card_requested: events.card_requested,
        card_issued: events.card_issued,
        card_canceled: events.card_canceled,
        issued_card_id: events.issued_card_id,
    })
}

fn attempt_no(raw: i32) -> Result<u32, CardError> {
    u32::try_from(raw)
        .ok()
        .filter(|n| *n >= 1)
        .ok_or(CardError::Inconsistent)
}

async fn load_mandate(
    tx: &Transaction<'_>,
    purchase_id: &PurchaseId,
) -> Result<Option<MandateSnap>, CardError> {
    let row = tx
        .query_opt(
            "SELECT total_cents, merchant_id, (expires_at <= now()) AS expired, canonical_json
             FROM intent.mandates
             WHERE purchase_id = $1",
            &[&purchase_id.as_str()],
        )
        .await
        .map_err(CardError::from_db)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let total_cents: i64 = row.get(0);
    let merchant_raw: String = row.get(1);
    let expired: bool = row.get(2);
    let canonical_json: String = row.get(3);
    let merchant_id = MerchantId::parse(&merchant_raw).map_err(|_| CardError::Merchant)?;
    Ok(Some(MandateSnap {
        total_cents,
        merchant_id,
        expired,
        currency_usd: currency_is_usd(&canonical_json),
    }))
}

fn currency_is_usd(canonical_json: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(canonical_json) else {
        return false;
    };
    value.get("currency").and_then(|c| c.as_str()) == Some("usd")
}

async fn load_card(
    tx: &Transaction<'_>,
    purchase_id: &PurchaseId,
) -> Result<Option<CardRecord>, CardError> {
    let row = tx
        .query_opt(
            "SELECT card_id, issuer, last4, spending_limit_cents, merchant_lock, status
             FROM intent.cards
             WHERE purchase_id = $1",
            &[&purchase_id.as_str()],
        )
        .await
        .map_err(CardError::from_db)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let card_id: String = row.get(0);
    let issuer_raw: String = row.get(1);
    let last4: String = row.get(2);
    let spending_limit_cents: i64 = row.get(3);
    let merchant_lock: String = row.get(4);
    let status_raw: String = row.get(5);
    let issuer = IssuerKind::parse(&issuer_raw).ok_or(CardError::Inconsistent)?;
    let status = CardStatus::parse(&status_raw).ok_or(CardError::Inconsistent)?;
    Ok(Some(CardRecord {
        card_id,
        last4,
        spending_limit_cents,
        merchant_lock,
        status,
        issuer,
    }))
}

struct EventFlags {
    lock_confirmed: bool,
    card_requested: bool,
    card_issued: bool,
    card_canceled: bool,
    issued_card_id: Option<String>,
}

async fn load_events(
    tx: &Transaction<'_>,
    purchase_id: &PurchaseId,
) -> Result<EventFlags, CardError> {
    let lock_confirmed = EventType::LockConfirmed.as_str();
    let card_requested = EventType::CardRequested.as_str();
    let card_issued = EventType::CardIssued.as_str();
    let card_canceled = EventType::CardCanceled.as_str();
    let rows = tx
        .query(
            "SELECT \"type\", payload::text
             FROM intent.events
             WHERE purchase_id = $1
               AND \"type\" IN ($2, $3, $4, $5)",
            &[
                &purchase_id.as_str(),
                &lock_confirmed,
                &card_requested,
                &card_issued,
                &card_canceled,
            ],
        )
        .await
        .map_err(CardError::from_db)?;
    let mut flags = EventFlags {
        lock_confirmed: false,
        card_requested: false,
        card_issued: false,
        card_canceled: false,
        issued_card_id: None,
    };
    for row in rows {
        let kind: String = row.get(0);
        let payload: String = row.get(1);
        match kind.as_str() {
            "lock_confirmed" => flags.lock_confirmed = true,
            "card_requested" => flags.card_requested = true,
            "card_issued" => {
                flags.card_issued = true;
                flags.issued_card_id = payload_card_id(&payload);
            }
            "card_canceled" => flags.card_canceled = true,
            _ => {}
        }
    }
    Ok(flags)
}

fn payload_card_id(payload: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    let id = value.get("card_id")?.as_str()?;
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

/// Insert `card_issued` or `card_canceled` only. Returns whether a new row was inserted.
///
/// The purchase row is already locked by [`load`]. `seq` is `max+1`. A repeat of the
/// same idempotency key inserts nothing and does not consume a seq.
pub(crate) async fn append_once(
    tx: &Transaction<'_>,
    purchase_id: &PurchaseId,
    attempt_no: u32,
    event_type: EventType,
    payload: serde_json::Value,
) -> Result<bool, CardError> {
    match event_type {
        EventType::CardIssued | EventType::CardCanceled => {}
        _ => return Err(CardError::Inconsistent),
    }
    reject_secrets(&payload)?;
    let idem_key = event_type
        .idem_key(purchase_id, attempt_no, None)
        .map_err(|_| CardError::Inconsistent)?;
    let payload_text = serde_json::to_string(&payload).map_err(|_| CardError::Inconsistent)?;

    let max_seq: i64 = tx
        .query_one(
            "SELECT COALESCE(MAX(seq), 0)::bigint FROM intent.events WHERE purchase_id = $1",
            &[&purchase_id.as_str()],
        )
        .await
        .map_err(CardError::from_db)?
        .get(0);
    let seq = max_seq.checked_add(1).ok_or(CardError::SeqOverflow)?;
    // `::text::jsonb` keeps the parameter type as text. A bare `::jsonb` cast
    // makes tokio-postgres send jsonb, which needs a feature this crate does not have.
    let inserted = tx
        .query_opt(
            "INSERT INTO intent.events (purchase_id, seq, idem_key, \"type\", payload)
             VALUES ($1, $2, $3, $4, $5::text::jsonb)
             ON CONFLICT (purchase_id, idem_key) DO NOTHING
             RETURNING seq",
            &[
                &purchase_id.as_str(),
                &seq,
                &idem_key,
                &event_type.as_str(),
                &payload_text,
            ],
        )
        .await
        .map_err(CardError::from_db)?;
    Ok(inserted.is_some())
}

pub(crate) fn issued_payload(record: &CardRecord) -> Result<serde_json::Value, CardError> {
    let payload = serde_json::json!({
        "card_id": record.card_id,
        "issuer": record.issuer.as_str(),
        "last4": record.last4,
        "merchant_lock": record.merchant_lock,
        "spending_limit_cents": record.spending_limit_cents,
        "status": record.status.as_str(),
    });
    reject_secrets(&payload)?;
    Ok(payload)
}

pub(crate) fn canceled_payload(card_id: &str) -> Result<serde_json::Value, CardError> {
    let payload = serde_json::json!({
        "card_id": card_id,
        "status": CardStatus::Canceled.as_str(),
    });
    reject_secrets(&payload)?;
    Ok(payload)
}

fn reject_secrets(value: &serde_json::Value) -> Result<(), CardError> {
    if has_secret(value) {
        Err(CardError::Inconsistent)
    } else {
        Ok(())
    }
}

fn has_secret(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map
            .iter()
            .any(|(key, child)| secret_key(key) || has_secret(child)),
        serde_json::Value::Array(items) => items.iter().any(has_secret),
        serde_json::Value::String(text) => {
            text.len() >= 12 && text.bytes().all(|byte| byte.is_ascii_digit())
        }
        _ => false,
    }
}

fn secret_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "pan" | "cvc" | "cvv" | "number" | "card_number" | "primary_account_number"
    )
}

pub(crate) async fn insert_card(
    tx: &Transaction<'_>,
    purchase_id: &PurchaseId,
    record: &CardRecord,
) -> Result<bool, CardError> {
    if !last4_ok(&record.last4) {
        return Err(CardError::IssuerMismatch);
    }
    let inserted = tx
        .query_opt(
            "INSERT INTO intent.cards
                (card_id, purchase_id, issuer, last4, spending_limit_cents, merchant_lock, status)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (purchase_id) DO NOTHING
             RETURNING card_id",
            &[
                &record.card_id,
                &purchase_id.as_str(),
                &record.issuer.as_str(),
                &record.last4,
                &record.spending_limit_cents,
                &record.merchant_lock,
                &record.status.as_str(),
            ],
        )
        .await
        .map_err(CardError::from_db)?;
    Ok(inserted.is_some())
}

pub(crate) fn last4_ok(last4: &str) -> bool {
    last4.len() == 4 && last4.bytes().all(|byte| byte.is_ascii_digit())
}

/// Compare-and-set `purchases.state`. Returns rows updated (0 or 1).
pub(crate) async fn cas_state(
    tx: &Transaction<'_>,
    purchase_id: &PurchaseId,
    from: PurchaseState,
    to: PurchaseState,
) -> Result<u64, CardError> {
    if !from.can_transition(to) {
        return Err(CardError::WrongState {
            action: "transition",
            state: from,
        });
    }
    let n = tx
        .execute(
            "UPDATE intent.purchases
             SET state = $2, updated_at = now()
             WHERE purchase_id = $1 AND state = $3",
            &[&purchase_id.as_str(), &to.as_str(), &from.as_str()],
        )
        .await
        .map_err(CardError::from_db)?;
    Ok(n)
}

pub(crate) async fn mark_canceled(
    tx: &Transaction<'_>,
    purchase_id: &PurchaseId,
    card_id: &str,
) -> Result<(), CardError> {
    let n = tx
        .execute(
            "UPDATE intent.cards
             SET status = 'canceled'
             WHERE purchase_id = $1 AND card_id = $2",
            &[&purchase_id.as_str(), &card_id],
        )
        .await
        .map_err(CardError::from_db)?;
    if n == 0 {
        Err(CardError::Inconsistent)
    } else {
        Ok(())
    }
}
