use super::error::PurchaseError;
use super::model::{CreatePurchase, PurchaseRow};
use chrono::{DateTime, Utc};
use core_types::{
    Arm, EventType, MandateId, PurchaseId, PurchaseState, ReasonCode, RequestId, SignedCartId,
    UserId,
};
use deadpool_postgres::GenericClient;
use serde_json::Value;
use std::time::SystemTime;
use tokio_postgres::Row;

const COLUMNS: &str = "\
    purchase_id, user_id, request_id, arm, state, attempt_no, simulated, \
    agent_cart_total_cents";

pub(crate) struct MandateRow {
    pub mandate_id: MandateId,
    pub signed_cart_id: SignedCartId,
    pub expires_at: DateTime<Utc>,
}

pub(crate) struct CredentialRow {
    pub user_id: UserId,
    pub public_key: Vec<u8>,
    pub sign_count: i64,
}

pub(crate) struct StoredReceipt {
    pub purchase_id: PurchaseId,
    pub check_result: String,
    pub check_reason: String,
}

pub(crate) struct WatchRow {
    pub seq: Option<i64>,
    pub idem_key: Option<String>,
    pub event_type: Option<String>,
    pub payload_json: Option<String>,
    pub at: Option<SystemTime>,
    pub state: PurchaseState,
}

pub(crate) async fn fetch_purchase(
    client: &impl GenericClient,
    purchase_id: &str,
    for_update: bool,
) -> Result<Option<PurchaseRow>, PurchaseError> {
    let sql = if for_update {
        format!("SELECT {COLUMNS} FROM intent.purchases WHERE purchase_id = $1 FOR UPDATE")
    } else {
        format!("SELECT {COLUMNS} FROM intent.purchases WHERE purchase_id = $1")
    };
    let row = client.query_opt(&sql, &[&purchase_id]).await?;
    row.as_ref().map(map_purchase).transpose()
}

pub(crate) async fn lock_by_request(
    tx: &impl GenericClient,
    request_id: &str,
) -> Result<Option<PurchaseRow>, PurchaseError> {
    let sql = format!("SELECT {COLUMNS} FROM intent.purchases WHERE request_id = $1 FOR UPDATE");
    let row = tx.query_opt(&sql, &[&request_id]).await?;
    row.as_ref().map(map_purchase).transpose()
}

pub(crate) async fn insert_purchase(
    tx: &impl GenericClient,
    purchase_id: &PurchaseId,
    input: &CreatePurchase,
) -> Result<bool, PurchaseError> {
    let inserted = tx
        .query_opt(
            "INSERT INTO intent.purchases (
                purchase_id, user_id, request_id, arm, state, attempt_no, simulated
             ) VALUES ($1, $2, $3, $4, 'created', 1, $5)
             ON CONFLICT (request_id) DO NOTHING
             RETURNING purchase_id",
            &[
                &purchase_id.as_str(),
                &input.user_id.as_str(),
                &input.request_id.as_str(),
                &input.arm.as_str(),
                &input.simulated,
            ],
        )
        .await?;
    Ok(inserted.is_some())
}

/// Compare-and-set the purchase row. Caller holds `FOR UPDATE`.
/// `hold_lease` false clears the lease in the same write.
pub(crate) async fn cas_update(
    tx: &impl GenericClient,
    row: &PurchaseRow,
    expected: PurchaseState,
    owner: &str,
    lease_secs: i64,
    hold_lease: bool,
) -> Result<bool, PurchaseError> {
    let updated = tx
        .execute(
            "UPDATE intent.purchases
             SET state = $2,
                 attempt_no = $3,
                 agent_cart_total_cents = $4,
                 lease_owner = CASE WHEN $6 THEN $5 ELSE NULL END,
                 lease_until = CASE
                     WHEN $6 THEN now() + ($7::bigint * interval '1 second')
                     ELSE NULL
                 END,
                 updated_at = now()
             WHERE purchase_id = $1
               AND state = $8
               AND (
                   lease_owner IS NULL
                   OR lease_owner = $5
                   OR lease_until < now()
               )",
            &[
                &row.purchase_id.as_str(),
                &row.state.as_str(),
                &row.attempt_no,
                &row.agent_cart_total_cents,
                &owner,
                &hold_lease,
                &lease_secs,
                &expected.as_str(),
            ],
        )
        .await?;
    Ok(updated == 1)
}

pub(crate) async fn clear_lease(
    tx: &impl GenericClient,
    purchase_id: &PurchaseId,
    owner: &str,
) -> Result<(), PurchaseError> {
    tx.execute(
        "UPDATE intent.purchases
         SET lease_owner = NULL, lease_until = NULL, updated_at = now()
         WHERE purchase_id = $1 AND lease_owner = $2",
        &[&purchase_id.as_str(), &owner],
    )
    .await?;
    Ok(())
}

/// Append one event. Caller holds the purchase row lock so `seq` has no gaps.
pub(crate) async fn append_event(
    tx: &impl GenericClient,
    purchase_id: &PurchaseId,
    event: EventType,
    attempt_no: i32,
    external_id: Option<&str>,
    payload: &serde_json::Value,
) -> Result<i64, PurchaseError> {
    if attempt_no < 1 {
        return Err(PurchaseError::Reason(ReasonCode::InvalidArgument));
    }
    let key = event
        .idem_key(purchase_id, attempt_no as u32, external_id)
        .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?;
    let body = payload.to_string();
    let inserted = tx
        .query_opt(
            "INSERT INTO intent.events (purchase_id, seq, idem_key, type, payload)
             SELECT $1,
                    COALESCE((SELECT MAX(seq) FROM intent.events WHERE purchase_id = $1), 0) + 1,
                    $2,
                    $3,
                    $4::text::jsonb
             ON CONFLICT (purchase_id, idem_key) DO NOTHING
             RETURNING seq",
            &[&purchase_id.as_str(), &key, &event.as_str(), &body],
        )
        .await?;
    if let Some(row) = inserted {
        return Ok(row.try_get(0)?);
    }
    let existing = tx
        .query_one(
            "SELECT seq FROM intent.events WHERE purchase_id = $1 AND idem_key = $2",
            &[&purchase_id.as_str(), &key],
        )
        .await?;
    Ok(existing.try_get(0)?)
}

pub(crate) async fn event_payload(
    tx: &impl GenericClient,
    purchase_id: &PurchaseId,
    event: EventType,
    attempt_no: i32,
    external_id: Option<&str>,
) -> Result<Option<serde_json::Value>, PurchaseError> {
    if attempt_no < 1 {
        return Err(PurchaseError::Reason(ReasonCode::InvalidArgument));
    }
    let key = event
        .idem_key(purchase_id, attempt_no as u32, external_id)
        .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?;
    let row = tx
        .query_opt(
            "SELECT payload::text FROM intent.events WHERE purchase_id = $1 AND idem_key = $2",
            &[&purchase_id.as_str(), &key],
        )
        .await?;
    match row {
        None => Ok(None),
        Some(row) => {
            let text: String = row.try_get(0)?;
            let value = serde_json::from_str(&text)
                .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?;
            Ok(Some(value))
        }
    }
}

pub(crate) async fn latest_cart_proposed(
    tx: &impl GenericClient,
    purchase_id: &PurchaseId,
) -> Result<Option<serde_json::Value>, PurchaseError> {
    let row = tx
        .query_opt(
            "SELECT payload::text
             FROM intent.events
             WHERE purchase_id = $1 AND type = 'cart_proposed'
             ORDER BY seq DESC
             LIMIT 1",
            &[&purchase_id.as_str()],
        )
        .await?;
    match row {
        None => Ok(None),
        Some(row) => {
            let text: String = row.try_get(0)?;
            let value = serde_json::from_str(&text)
                .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?;
            Ok(Some(value))
        }
    }
}

pub(crate) async fn proposal_expired(
    tx: &impl GenericClient,
    purchase_id: &PurchaseId,
) -> Result<Option<bool>, PurchaseError> {
    let row = tx
        .query_opt(
            "SELECT (payload->>'expires_at')::timestamptz <= now()
             FROM intent.events
             WHERE purchase_id = $1 AND type = 'cart_proposed'
             ORDER BY seq DESC
             LIMIT 1",
            &[&purchase_id.as_str()],
        )
        .await?;
    match row {
        None => Ok(None),
        Some(row) => {
            let expired: Option<bool> = row.try_get(0)?;
            Ok(Some(expired.unwrap_or(true)))
        }
    }
}

pub(crate) async fn store_public_key(
    tx: &impl GenericClient,
    merchant_id: &str,
) -> Result<Option<Vec<u8>>, PurchaseError> {
    let row = tx
        .query_opt(
            "SELECT ed25519_public_key FROM intent.store_keys WHERE merchant_id = $1",
            &[&merchant_id],
        )
        .await?;
    match row {
        None => Ok(None),
        Some(row) => Ok(Some(row.try_get(0)?)),
    }
}

pub(crate) async fn insert_signed_cart(
    tx: &impl GenericClient,
    purchase_id: &PurchaseId,
    signed_cart_id: &str,
    merchant_id: &str,
    cart_json: &serde_json::Value,
    store_signature: &str,
    total_cents: i64,
) -> Result<(), PurchaseError> {
    let body = cart_json.to_string();
    tx.execute(
        "INSERT INTO intent.signed_carts (
            signed_cart_id, purchase_id, merchant_id, cart_json, store_signature, total_cents
         ) VALUES ($1, $2, $3, $4::text::jsonb, $5, $6)",
        &[
            &signed_cart_id,
            &purchase_id.as_str(),
            &merchant_id,
            &body,
            &store_signature,
            &total_cents,
        ],
    )
    .await?;
    Ok(())
}

pub(crate) async fn signed_cart_owner(
    tx: &impl GenericClient,
    signed_cart_id: &str,
) -> Result<Option<PurchaseId>, PurchaseError> {
    let row = tx
        .query_opt(
            "SELECT purchase_id FROM intent.signed_carts WHERE signed_cart_id = $1",
            &[&signed_cart_id],
        )
        .await?;
    match row {
        None => Ok(None),
        Some(row) => {
            let raw: String = row.try_get(0)?;
            PurchaseId::parse(&raw)
                .map(Some)
                .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))
        }
    }
}

pub(crate) async fn load_cart_json(
    tx: &impl GenericClient,
    signed_cart_id: &str,
) -> Result<Option<serde_json::Value>, PurchaseError> {
    let row = tx
        .query_opt(
            "SELECT cart_json::text FROM intent.signed_carts WHERE signed_cart_id = $1",
            &[&signed_cart_id],
        )
        .await?;
    match row {
        None => Ok(None),
        Some(row) => {
            let text: String = row.try_get(0)?;
            let value = serde_json::from_str(&text)
                .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?;
            Ok(Some(value))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_mandate(
    tx: &impl GenericClient,
    mandate_id: &str,
    purchase_id: &PurchaseId,
    signed_cart_id: &str,
    canonical_json: &str,
    mandate_hash: &str,
    passkey_signature: &serde_json::Value,
    total_cents: i64,
    merchant_id: &str,
    expires_at: SystemTime,
) -> Result<(), PurchaseError> {
    let signature = passkey_signature.to_string();
    tx.execute(
        "INSERT INTO intent.mandates (
            mandate_id, purchase_id, signed_cart_id, canonical_json, mandate_hash,
            passkey_signature, total_cents, merchant_id, expires_at
         ) VALUES ($1, $2, $3, $4, $5, $6::text::jsonb, $7, $8, $9)",
        &[
            &mandate_id,
            &purchase_id.as_str(),
            &signed_cart_id,
            &canonical_json,
            &mandate_hash,
            &signature,
            &total_cents,
            &merchant_id,
            &expires_at,
        ],
    )
    .await?;
    Ok(())
}

pub(crate) async fn load_mandate(
    tx: &impl GenericClient,
    purchase_id: &PurchaseId,
) -> Result<Option<MandateRow>, PurchaseError> {
    let row = tx
        .query_opt(
            "SELECT mandate_id, signed_cart_id, expires_at
             FROM intent.mandates WHERE purchase_id = $1",
            &[&purchase_id.as_str()],
        )
        .await?;
    match row {
        None => Ok(None),
        Some(row) => {
            let expires: SystemTime = row.try_get(2)?;
            Ok(Some(MandateRow {
                mandate_id: MandateId::parse(&row.try_get::<_, String>(0)?)
                    .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?,
                signed_cart_id: SignedCartId::parse(&row.try_get::<_, String>(1)?)
                    .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?,
                expires_at: DateTime::<Utc>::from(expires),
            }))
        }
    }
}

pub(crate) async fn mandate_expired(
    tx: &impl GenericClient,
    purchase_id: &PurchaseId,
) -> Result<Option<bool>, PurchaseError> {
    let row = tx
        .query_opt(
            "SELECT expires_at <= now() FROM intent.mandates WHERE purchase_id = $1",
            &[&purchase_id.as_str()],
        )
        .await?;
    match row {
        None => Ok(None),
        Some(row) => Ok(Some(row.try_get(0)?)),
    }
}

pub(crate) async fn lock_credential(
    tx: &impl GenericClient,
    credential_id: &str,
) -> Result<Option<CredentialRow>, PurchaseError> {
    let row = tx
        .query_opt(
            "SELECT user_id, public_key, sign_count
             FROM intent.passkey_credentials
             WHERE credential_id = $1
             FOR UPDATE",
            &[&credential_id],
        )
        .await?;
    match row {
        None => Ok(None),
        Some(row) => {
            let user_raw: String = row.try_get(0)?;
            Ok(Some(CredentialRow {
                user_id: UserId::parse(&user_raw)
                    .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?,
                public_key: row.try_get(1)?,
                sign_count: row.try_get(2)?,
            }))
        }
    }
}

pub(crate) async fn update_sign_count(
    tx: &impl GenericClient,
    credential_id: &str,
    new_count: i64,
    expected: i64,
) -> Result<bool, PurchaseError> {
    let updated = tx
        .execute(
            "UPDATE intent.passkey_credentials
             SET sign_count = $2
             WHERE credential_id = $1 AND sign_count = $3",
            &[&credential_id, &new_count, &expected],
        )
        .await?;
    Ok(updated == 1)
}

pub(crate) async fn lease_blocks(
    tx: &impl GenericClient,
    purchase_id: &PurchaseId,
    owner: &str,
) -> Result<bool, PurchaseError> {
    let row = tx
        .query_one(
            "SELECT COALESCE(
                lease_owner IS NOT NULL AND lease_owner <> $2 AND lease_until > now(),
                false
             )
             FROM intent.purchases
             WHERE purchase_id = $1",
            &[&purchase_id.as_str(), &owner],
        )
        .await?;
    Ok(row.try_get(0)?)
}

pub(crate) async fn card_exists(
    tx: &impl GenericClient,
    purchase_id: &PurchaseId,
) -> Result<bool, PurchaseError> {
    let row = tx
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM intent.cards WHERE purchase_id = $1)",
            &[&purchase_id.as_str()],
        )
        .await?;
    Ok(row.try_get(0)?)
}

pub(crate) async fn insert_receipt(
    tx: &impl GenericClient,
    order_id: &str,
    purchase_id: &PurchaseId,
    receipt_json: &serde_json::Value,
    store_signature: &str,
    check_result: &str,
    check_reason: &str,
) -> Result<(), PurchaseError> {
    let body = receipt_json.to_string();
    tx.execute(
        "INSERT INTO intent.receipts (
            order_id, purchase_id, receipt_json, store_signature, check_result, check_reason
         ) VALUES ($1, $2, $3::text::jsonb, $4, $5, $6)",
        &[
            &order_id,
            &purchase_id.as_str(),
            &body,
            &store_signature,
            &check_result,
            &check_reason,
        ],
    )
    .await?;
    Ok(())
}

pub(crate) async fn load_receipt(
    tx: &impl GenericClient,
    order_id: &str,
) -> Result<Option<StoredReceipt>, PurchaseError> {
    let row = tx
        .query_opt(
            "SELECT purchase_id, check_result, check_reason
             FROM intent.receipts WHERE order_id = $1",
            &[&order_id],
        )
        .await?;
    match row {
        None => Ok(None),
        Some(row) => {
            let raw: String = row.try_get(0)?;
            Ok(Some(StoredReceipt {
                purchase_id: PurchaseId::parse(&raw)
                    .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?,
                check_result: row.try_get(1)?,
                check_reason: row.try_get(2)?,
            }))
        }
    }
}

pub(crate) async fn signing_deadline(
    tx: &impl GenericClient,
    ttl_secs: i64,
) -> Result<DateTime<Utc>, PurchaseError> {
    let row = tx
        .query_one(
            "SELECT date_trunc('second', now() + ($1::bigint * interval '1 second'))",
            &[&ttl_secs],
        )
        .await?;
    let ts: SystemTime = row.try_get(0)?;
    let dt = DateTime::<Utc>::from(ts);
    DateTime::from_timestamp(dt.timestamp(), 0).ok_or(PurchaseError::Reason(ReasonCode::Internal))
}

pub(crate) async fn list_purchases_for_user(
    client: &impl GenericClient,
    user_id: &str,
    limit: i64,
) -> Result<Vec<super::model::PurchaseSummaryRow>, PurchaseError> {
    let rows = client
        .query(
            "SELECT p.purchase_id, p.user_id, p.request_id, p.arm, p.state, p.attempt_no,
                    p.simulated, p.agent_cart_total_cents,
                    (
                      SELECT e.payload::text
                      FROM intent.events e
                      WHERE e.purchase_id = p.purchase_id
                      ORDER BY e.seq DESC
                      LIMIT 1
                    ) AS payload_json
             FROM intent.purchases p
             WHERE p.user_id = $1
               AND p.simulated = false
             ORDER BY p.created_at DESC
             LIMIT $2",
            &[&user_id, &limit],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let purchase = map_purchase(row)?;
            let payload_json: Option<String> = row.try_get("payload_json")?;
            let payload_json = payload_json.unwrap_or_else(|| "{}".into());
            let (title, amount_label, status_label, tone) =
                summarize_purchase(&purchase, &payload_json);
            Ok(super::model::PurchaseSummaryRow {
                purchase: purchase.record(),
                title,
                amount_label,
                status_label,
                tone,
                payload_json,
            })
        })
        .collect()
}

fn summarize_purchase(row: &PurchaseRow, payload_json: &str) -> (String, String, String, String) {
    let ui = serde_json::from_str::<Value>(payload_json)
        .ok()
        .and_then(|v| v.get("ui").cloned());
    let title = ui
        .as_ref()
        .and_then(|u| u.get("title"))
        .and_then(|v| v.as_str())
        .unwrap_or("Purchase")
        .to_string();
    let amount_label = ui
        .as_ref()
        .and_then(|u| u.get("total_cents").or_else(|| u.get("charged_cents")))
        .and_then(|v| v.as_i64())
        .map(|cents| format!("${}.{:02}", cents / 100, (cents % 100).abs()))
        .or_else(|| {
            ui.as_ref()
                .and_then(|u| u.get("amount"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "—".into());
    let (status_label, tone) = match row.state {
        PurchaseState::AwaitingSignature => ("Awaiting approval".into(), "a".into()),
        PurchaseState::Confirmed => ("Confirmed".into(), "g".into()),
        PurchaseState::BadBuy => ("Bad buy".into(), "r".into()),
        PurchaseState::Expired => ("Expired".into(), "gray".into()),
        PurchaseState::Retrying => ("Retrying".into(), "a".into()),
        PurchaseState::CheckingOut | PurchaseState::CardIssued | PurchaseState::IssuingCard => {
            ("Checking out…".into(), "a".into())
        }
        PurchaseState::AgentFailed => ("Failed".into(), "a".into()),
        _ => (row.state.as_str().to_string(), "a".into()),
    };
    let status_label = ui
        .as_ref()
        .and_then(|u| u.get("reason"))
        .and_then(|v| v.as_str())
        .map(|reason| format!("Blocked · {reason}"))
        .unwrap_or(status_label);
    (title, amount_label, status_label, tone)
}

/// Fast-path candidates only: purchases waiting on a cart lock, a card or a cancel,
/// plus ones at checkout, retrying or awaiting a receipt that are flagged bad buy,
/// so a flagged card is canceled within the 200ms loop rather than at the next sweep.
/// Unflagged checkout/retrying purchases are re-attached by the durability sweep and
/// must stay out of this list, or the loop re-drives them and slows the load runs.
pub(crate) async fn list_candidates(
    client: &impl GenericClient,
    owner: &str,
    limit: i64,
) -> Result<Vec<PurchaseId>, PurchaseError> {
    let rows = client
        .query(
            "SELECT purchase_id
             FROM intent.purchases
             WHERE state NOT IN ('confirmed', 'bad_buy', 'expired', 'agent_failed')
               AND (lease_owner IS NULL OR lease_owner = $1 OR lease_until < now())
               AND (
                 state IN ('locking_cart', 'issuing_card', 'canceling_card')
                 OR (
                   state IN ('checking_out', 'retrying', 'awaiting_receipt')
                   AND EXISTS (
                     SELECT 1 FROM intent.events e
                     WHERE e.purchase_id = intent.purchases.purchase_id
                       AND e.type = 'bad_buy_flagged'
                   )
                 )
               )
             ORDER BY updated_at ASC
             LIMIT $2",
            &[&owner, &limit],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let raw: String = row.try_get(0)?;
            PurchaseId::parse(&raw).map_err(|_| PurchaseError::Reason(ReasonCode::Internal))
        })
        .collect()
}

pub(crate) async fn watch_rows(
    client: &impl GenericClient,
    purchase_id: &str,
    after_seq: i64,
) -> Result<Vec<WatchRow>, PurchaseError> {
    let rows = client
        .query(
            "SELECT e.seq, e.idem_key, e.type, e.payload::text, e.at, p.state
             FROM intent.purchases p
             LEFT JOIN intent.events e
               ON e.purchase_id = p.purchase_id
              AND e.seq > $2
             WHERE p.purchase_id = $1
             ORDER BY e.seq ASC NULLS FIRST",
            &[&purchase_id, &after_seq],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let state_raw: String = row.try_get(5)?;
            let state = PurchaseState::parse(&state_raw)
                .ok_or(PurchaseError::Reason(ReasonCode::Internal))?;
            Ok(WatchRow {
                seq: row.try_get(0)?,
                idem_key: row.try_get(1)?,
                event_type: row.try_get(2)?,
                payload_json: row.try_get(3)?,
                at: row.try_get(4)?,
                state,
            })
        })
        .collect()
}

fn map_purchase(row: &Row) -> Result<PurchaseRow, PurchaseError> {
    let purchase_raw: String = row.try_get("purchase_id")?;
    let user_raw: String = row.try_get("user_id")?;
    let request_raw: String = row.try_get("request_id")?;
    let arm_raw: String = row.try_get("arm")?;
    let state_raw: String = row.try_get("state")?;
    Ok(PurchaseRow {
        purchase_id: PurchaseId::parse(&purchase_raw)
            .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?,
        user_id: UserId::parse(&user_raw)
            .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?,
        request_id: RequestId::parse(&request_raw)
            .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?,
        arm: Arm::parse(&arm_raw).ok_or(PurchaseError::Reason(ReasonCode::Internal))?,
        state: PurchaseState::parse(&state_raw)
            .ok_or(PurchaseError::Reason(ReasonCode::Internal))?,
        attempt_no: row.try_get("attempt_no")?,
        simulated: row.try_get("simulated")?,
        agent_cart_total_cents: row.try_get("agent_cart_total_cents")?,
    })
}

pub(crate) fn require_row(row: Option<PurchaseRow>) -> Result<PurchaseRow, PurchaseError> {
    row.ok_or(PurchaseError::Reason(ReasonCode::NotFound))
}
