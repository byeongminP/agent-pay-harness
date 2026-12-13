//! Charge the card through intent's issuer. The PAN and CVC are not logged.

use crate::app::App;
use crate::error::AppError;
use core_types::{CheckoutHttpRequest, MerchantId, ReasonCode};
use serde_json::{json, Value};

pub struct IssuerDecision {
    pub approved: bool,
    pub reason: String,
}

pub fn card_present(request: &CheckoutHttpRequest) -> bool {
    request.card_number.len() >= 12
        && !request.card_cvc.is_empty()
        && request.card_exp_month > 0
        && request.card_exp_year > 0
}

pub async fn charge(
    app: &App,
    url: &str,
    request: &CheckoutHttpRequest,
    merchant: &MerchantId,
    amount_cents: i64,
    currency: &str,
) -> Result<IssuerDecision, AppError> {
    if !card_present(request) {
        return Ok(IssuerDecision {
            approved: false,
            reason: ReasonCode::CardNotIssued.as_str().to_string(),
        });
    }
    let payload = json!({
        "purchase_id": request.purchase_id,
        "pan": request.card_number,
        "cvc": request.card_cvc,
        "exp_month": request.card_exp_month,
        "exp_year": request.card_exp_year,
        "amount_cents": amount_cents,
        "currency": currency,
        "merchant_id": merchant.as_str(),
        "idempotency_key": request.checkout_key,
    });
    let response = app
        .http
        .post(url)
        .json(&payload)
        .send()
        .await
        .map_err(|err| {
            tracing::warn!(error = %err, "issuer charge was not delivered");
            AppError::Unavailable
        })?;
    if !response.status().is_success() {
        tracing::warn!(status = %response.status(), "issuer charge unavailable");
        return Err(AppError::Unavailable);
    }
    let body: Value = response.json().await.map_err(|err| {
        tracing::warn!(error = %err, "issuer charge response was not json");
        AppError::Unavailable
    })?;
    let Some(approved) = body.get("approved").and_then(Value::as_bool) else {
        tracing::warn!("issuer charge response had no approved boolean");
        return Err(AppError::Unavailable);
    };
    let reason = body
        .get("reason")
        .and_then(Value::as_str)
        .filter(|reason| !reason.is_empty())
        .unwrap_or(if approved { "ok" } else { "declined" })
        .to_string();
    Ok(IssuerDecision { approved, reason })
}
