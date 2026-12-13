//! `POST /v1/checkout`. The body is `CheckoutHttpRequest` and nothing else.
//! Arm and `signed_cart_id` are not fields of that type and are rejected if a
//! bug ever adds them.

use crate::error::RunnerError;
use core_types::checkout_key;
use core_types::PurchaseId;
use core_types::{CartBody, CheckoutHttpRequest, CheckoutHttpResponse};

const FORBIDDEN_KEYS: &[&str] = &["arm", "signed_cart_id"];

pub fn request_body(
    purchase_id: &PurchaseId,
    attempt_no: u32,
    cart: &CartBody,
    card: Option<&crate::card::HeldCard>,
) -> CheckoutHttpRequest {
    let (card_number, card_cvc, card_exp_month, card_exp_year) = match card {
        Some(card) => (
            card.pan().to_string(),
            card.cvc().to_string(),
            card.exp_month,
            card.exp_year,
        ),
        None => (String::new(), String::new(), 0, 0),
    };
    CheckoutHttpRequest {
        checkout_key: checkout_key(purchase_id, attempt_no),
        purchase_id: purchase_id.as_str().to_string(),
        items: cart.items.clone(),
        tax_cents: cart.tax_cents,
        promo: cart.promo.clone(),
        total_cents: cart.total_cents,
        currency: cart.currency.as_str().to_string(),
        card_number,
        card_cvc,
        card_exp_month,
        card_exp_year,
    }
}

pub fn encode(body: &CheckoutHttpRequest) -> Result<Vec<u8>, RunnerError> {
    let value = serde_json::to_value(body)
        .map_err(|err| RunnerError::Store(format!("checkout json: {err}")))?;
    let object = value
        .as_object()
        .ok_or_else(|| RunnerError::Store("checkout json is not an object".into()))?;
    for key in FORBIDDEN_KEYS {
        if object.contains_key(*key) {
            return Err(RunnerError::Store(format!(
                "checkout body must not include {key}"
            )));
        }
    }
    serde_json::to_vec(object).map_err(|err| RunnerError::Store(format!("checkout json: {err}")))
}

pub fn decode(bytes: &[u8]) -> Result<CheckoutHttpResponse, RunnerError> {
    serde_json::from_slice(bytes)
        .map_err(|err| RunnerError::Store(format!("checkout response: {err}")))
}

pub fn forbidden_keys_absent(bytes: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    let Some(object) = value.as_object() else {
        return false;
    };
    FORBIDDEN_KEYS.iter().all(|key| !object.contains_key(*key))
}
