//! Real-time authorization. The saved row is the decision: the HTTP body is
//! `approved: true` only when that row says so. A repeat of the same
//! authorization id returns the row and does not call `Decide` again.

use crate::db::{self, AuthRow, DbError, MandateRow, NewAuth, PgPool};
use crate::decide_adapter;
use crate::respond::HttpReply;
use crate::stripe::{self, RealtimeAuth, RealtimeBody};
use chrono::Utc;
use core_types::{CardStatus, DecideInput, ReasonCode, GATEWAY_DEADLINE};
use faults::{Dropped, FaultPoint};
use std::time::{Duration, Instant};

pub async fn handle(
    db: &PgPool,
    secret: Option<&str>,
    tolerance: Duration,
    body: &[u8],
    signature: Option<&str>,
) -> HttpReply {
    let started = Instant::now();
    if let Some(secret) = secret {
        if let Err(err) = stripe::verify(secret, signature, body, Utc::now().timestamp(), tolerance)
        {
            tracing::warn!(error = ?err, "rejected realtime signature");
            return HttpReply::BadRequest;
        }
    }
    let request = match stripe::parse_realtime(body) {
        RealtimeBody::Auth(request) => request,
        RealtimeBody::WrongType => return HttpReply::BadRequest,
        RealtimeBody::Invalid => return unpersisted_decline(),
    };
    if let Err(dropped) = faults::hit(FaultPoint::GatewayDbQuery).await {
        return db_fault_decline(&request.authorization_id, dropped);
    }
    let mut conn = match db.get().await {
        Ok(conn) => conn,
        Err(err) => return db_decline(&request.authorization_id, &err),
    };
    match db::load_authorization(&mut conn, &request.authorization_id).await {
        Ok(Some(row)) => return reply_saved(row).await,
        Ok(None) => {}
        Err(err) => return db_decline(&request.authorization_id, &err),
    }
    let mandate = match db::load_mandate(&mut conn, &request.card_id).await {
        Ok(Some(mandate)) => mandate,
        Ok(None) => {
            tracing::info!(
                authorization_id = %request.authorization_id,
                card_id = %request.card_id,
                "unknown card declined"
            );
            return unpersisted_decline();
        }
        Err(err) => return db_decline(&request.authorization_id, &err),
    };

    let (approved, reason, deadline_hit) = if past_deadline(started) {
        (
            false,
            ReasonCode::DeadlineExceeded.as_str().to_string(),
            true,
        )
    } else if !currency_ok(request.currency.as_deref()) || request.amount_cents < 0 {
        (
            false,
            ReasonCode::InvalidArgument.as_str().to_string(),
            false,
        )
    } else {
        let Some(card_status) = CardStatus::parse(&mandate.card_status) else {
            return persist_and_reply(
                &mut conn,
                &request,
                &mandate,
                false,
                ReasonCode::CardNotIssued.as_str(),
                false,
                started,
            )
            .await;
        };
        let decision = decide_adapter::decide(&DecideInput {
            arm: mandate.arm,
            amount_cents: request.amount_cents,
            merchant: request.merchant.clone(),
            mandate_total_cents: mandate.mandate_total_cents,
            mandate_merchant_id: mandate.merchant_id.clone(),
            mandate_expires_at: mandate.expires_at,
            agent_cart_total_cents: mandate.agent_cart_total_cents,
            card_status,
            now: Utc::now(),
            prior_approval_exists: mandate.prior_approval,
        });
        if past_deadline(started) {
            (
                false,
                ReasonCode::DeadlineExceeded.as_str().to_string(),
                true,
            )
        } else {
            (decision.approved, decision.reason, false)
        }
    };
    persist_and_reply(
        &mut conn,
        &request,
        &mandate,
        approved,
        &reason,
        deadline_hit,
        started,
    )
    .await
}

async fn persist_and_reply(
    conn: &mut db::Pooled,
    request: &RealtimeAuth,
    mandate: &MandateRow,
    approved: bool,
    reason: &str,
    deadline_hit: bool,
    started: Instant,
) -> HttpReply {
    let new_row = NewAuth {
        authorization_id: request.authorization_id.clone(),
        card_id: request.card_id.clone(),
        purchase_id: mandate.purchase_id.clone(),
        arm: mandate.arm,
        amount_cents: request.amount_cents,
        merchant: request.merchant.clone(),
        approved,
        reason: reason.to_string(),
        decide_ms: elapsed_ms(started),
        deadline_hit,
    };
    // An approval is returned only from the row that was actually stored.
    // A losing insert on the one-approval index is recorded as a decline.
    match db::insert_decision(conn, &new_row).await {
        Ok(row) => reply_saved(row).await,
        Err(err) => db_decline(&request.authorization_id, &err),
    }
}

async fn reply_saved(row: AuthRow) -> HttpReply {
    if let Err(dropped) = faults::hit(FaultPoint::GatewayBeforeReply).await {
        tracing::warn!(
            error = %dropped,
            authorization_id = %row.authorization_id,
            approved = row.approved,
            "reply dropped after the decision was stored"
        );
        return HttpReply::Unavailable;
    }
    tracing::info!(
        authorization_id = %row.authorization_id,
        approved = row.approved,
        reason = %row.reason,
        decide_ms = row.decide_ms,
        deadline_hit = row.deadline_hit,
        "realtime authorization"
    );
    HttpReply::Decision(row.approved)
}

fn unpersisted_decline() -> HttpReply {
    tracing::info!(
        approved = false,
        persisted = false,
        "realtime authorization declined"
    );
    HttpReply::Decision(false)
}

fn db_decline(authorization_id: &str, err: &DbError) -> HttpReply {
    tracing::warn!(authorization_id, error = %err, "realtime decision failed closed");
    HttpReply::Decision(false)
}

fn db_fault_decline(authorization_id: &str, dropped: Dropped) -> HttpReply {
    tracing::warn!(authorization_id, error = %dropped, "realtime decision failed closed");
    HttpReply::Decision(false)
}

fn past_deadline(started: Instant) -> bool {
    started.elapsed() >= GATEWAY_DEADLINE
}

fn elapsed_ms(started: Instant) -> i32 {
    i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX)
}

fn currency_ok(currency: Option<&str>) -> bool {
    match currency {
        None => true,
        Some(currency) => currency.trim().eq_ignore_ascii_case("usd"),
    }
}
