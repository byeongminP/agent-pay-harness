//! `POST /internal/charge`. The request body has a PAN and CVC and is not logged.

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use core_types::{Currency, Issuer, MerchantId, PurchaseId, ReasonCode};
use deadpool_postgres::GenericClient;
use issuer_sim::ChargeRequest;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::issuer::LiveIssuer;

#[derive(Clone)]
pub(crate) struct ChargeState {
    pub issuer: LiveIssuer,
    pub pool: deadpool_postgres::Pool,
}

#[derive(Deserialize)]
pub(crate) struct ChargeBody {
    purchase_id: String,
    pan: String,
    cvc: String,
    exp_month: u32,
    exp_year: u32,
    amount_cents: i64,
    currency: String,
    merchant_id: String,
    idempotency_key: String,
}

pub(crate) async fn charge(
    State(state): State<ChargeState>,
    Json(body): Json<ChargeBody>,
) -> (StatusCode, Json<Value>) {
    match charge_inner(&state, body).await {
        Ok(value) => (StatusCode::OK, Json(value)),
        Err(status) => (
            status,
            Json(json!({"approved": false, "reason": "unavailable"})),
        ),
    }
}

async fn charge_inner(state: &ChargeState, body: ChargeBody) -> Result<Value, StatusCode> {
    let purchase_id = PurchaseId::parse(&body.purchase_id).map_err(|_| StatusCode::BAD_REQUEST)?;
    let merchant = MerchantId::parse(&body.merchant_id).map_err(|_| StatusCode::BAD_REQUEST)?;
    let currency = Currency::parse(&body.currency).map_err(|_| StatusCode::BAD_REQUEST)?;
    if body.pan.len() < 12 || body.cvc.is_empty() || body.idempotency_key.is_empty() {
        return Ok(declined(ReasonCode::CardNotIssued.as_str(), ""));
    }
    let client = state.pool.get().await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let row = client
        .query_opt(
            "SELECT card_id FROM intent.cards WHERE purchase_id = $1",
            &[&purchase_id.as_str()],
        )
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let Some(row) = row else {
        return Ok(declined(ReasonCode::CardNotIssued.as_str(), ""));
    };
    let card_id: String = row
        .try_get(0)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let revealed = state
        .issuer
        .reveal_card(&card_id)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let matches = revealed.pan == body.pan
        && revealed.cvc == body.cvc
        && revealed.exp_month == body.exp_month
        && revealed.exp_year == body.exp_year
        && revealed.card_id == card_id;
    drop(revealed);
    if !matches {
        return Ok(declined("verification_failed", &card_id));
    }
    let reply = state
        .issuer
        .authorize(
            &card_id,
            ChargeRequest {
                pan: body.pan,
                cvc: body.cvc,
                exp_month: body.exp_month,
                exp_year: body.exp_year,
                amount_cents: body.amount_cents,
                currency,
                merchant_id: merchant,
                idempotency_key: body.idempotency_key,
            },
        )
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    tracing::info!(
        purchase_id = %purchase_id,
        card_id = %reply.card_id,
        approved = reply.approved,
        reason = %reply.reason,
        authorization_id = %reply.authorization_id,
        "issuer charge"
    );
    Ok(json!({
        "approved": reply.approved,
        "authorization_id": reply.authorization_id,
        "reason": reply.reason,
        "card_id": reply.card_id,
    }))
}

fn declined(reason: &str, card_id: &str) -> Value {
    json!({
        "approved": false,
        "authorization_id": "",
        "reason": reason,
        "card_id": card_id,
    })
}
