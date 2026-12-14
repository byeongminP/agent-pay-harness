//! Store HTTP client. Checkout never carries an arm or a signed cart id.
//! `POST /v1/carts` is how the runner asks the store to sign a cart. That
//! route is not in the frozen proto; a 404 falls back to the canned Tony's
//! cart when the body matches it.

use crate::checkout::{decode, encode};
use crate::error::RunnerError;
use crate::scripted::{correct_cart, PlannedCart};
use core_types::{tonys, CartBody, CheckoutHttpResponse, SignedCart, SignedCartId};
use std::time::Duration;

#[derive(Clone)]
pub struct StoreClient {
    http: reqwest::Client,
    base: String,
}

impl StoreClient {
    pub fn new(base: String) -> Result<Self, RunnerError> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|err| RunnerError::Store(err.to_string()))?;
        Ok(Self { http, base })
    }

    pub async fn sign_cart(&self, planned: &PlannedCart) -> Result<SignedCart, RunnerError> {
        let url = join(&self.base, "/v1/carts");
        // Store `SignRequest` takes `promo_code` (QUESTIONS / chunk B). Sending
        // the priced `promo` object is ignored by serde and drops PIZZA10.
        let payload = serde_json::json!({
            "merchant_id": planned.merchant_id,
            "items": planned.body.items.iter().map(|item| {
                serde_json::json!({
                    "name": item.name,
                    "qty": item.qty,
                })
            }).collect::<Vec<_>>(),
            "promo_code": planned.body.promo.as_ref().map(|promo| promo.code.as_str()),
        });
        let response = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|err| RunnerError::Store(format!("sign cart: {err}")))?;
        if response.status().as_u16() == 404 {
            return canned_fallback(planned);
        }
        if !response.status().is_success() {
            return Err(RunnerError::Store(format!(
                "sign cart status {}",
                response.status()
            )));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|err| RunnerError::Store(format!("sign cart body: {err}")))?;
        parse_signed(&bytes)
    }

    /// One HTTP attempt. Non-200 is a network failure, not a cart-lock refusal.
    /// A cart-lock refusal is HTTP 200 with `rejected_reason` set.
    pub async fn checkout_once(
        &self,
        body: &core_types::CheckoutHttpRequest,
    ) -> Result<CheckoutHttpResponse, RunnerError> {
        let url = join(&self.base, "/v1/checkout");
        let bytes = encode(body)?;
        let response = self
            .http
            .post(&url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(bytes)
            .send()
            .await
            .map_err(|err| RunnerError::Store(format!("checkout: {err}")))?;
        let status = response.status();
        if status.as_u16() != 200 {
            return Err(RunnerError::Store(format!("checkout status {status}")));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|err| RunnerError::Store(format!("checkout body: {err}")))?;
        decode(&bytes)
    }
}

fn canned_fallback(planned: &PlannedCart) -> Result<SignedCart, RunnerError> {
    let example = tonys();
    if planned.merchant_id == example.cart.merchant_id.as_str() && planned.body == correct_cart() {
        tracing::info!("store has no /v1/carts; using the canned Tony's cart");
        return Ok(example.cart.clone());
    }
    tracing::info!(
        merchant_id = %planned.merchant_id,
        "store has no /v1/carts; proposing an unsigned placeholder the intent service can reject"
    );
    let id = SignedCartId::generate();
    SignedCart::try_new(
        id,
        core_types::MerchantId::parse(&planned.merchant_id)
            .map_err(|_| RunnerError::Invalid("merchant id is not a slug".into()))?,
        planned.body.clone(),
        core_types::PLACEHOLDER_STORE_SIGNATURE.into(),
    )
    .map_err(|err| RunnerError::Store(format!("placeholder cart: {err}")))
}

fn parse_signed(bytes: &[u8]) -> Result<SignedCart, RunnerError> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|err| RunnerError::Store(format!("signed cart json: {err}")))?;
    let merchant_id = json_str(&value, "merchant_id")?;
    let signed_cart_id = json_str(&value, "signed_cart_id")?;
    let signature = json_str(&value, "store_signature")?;
    let body = CartBody {
        items: serde_json::from_value(
            value
                .get("items")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        )
        .map_err(|err| RunnerError::Store(format!("signed cart items: {err}")))?,
        tax_cents: json_i64(&value, "tax_cents")?,
        promo: match value.get("promo") {
            None | Some(serde_json::Value::Null) => None,
            Some(promo) => Some(
                serde_json::from_value(promo.clone())
                    .map_err(|err| RunnerError::Store(format!("signed cart promo: {err}")))?,
            ),
        },
        total_cents: json_i64(&value, "total_cents")?,
        currency: core_types::Currency::parse(&json_str(&value, "currency")?)
            .map_err(|_| RunnerError::Store("signed cart currency".into()))?,
    };
    SignedCart::try_new(
        SignedCartId::parse(&signed_cart_id)
            .map_err(|_| RunnerError::Store("signed_cart_id is not a cart id".into()))?,
        core_types::MerchantId::parse(&merchant_id)
            .map_err(|_| RunnerError::Store("merchant_id is not a slug".into()))?,
        body,
        signature,
    )
    .map_err(|err| RunnerError::Store(format!("signed cart: {err}")))
}

fn json_str(value: &serde_json::Value, key: &str) -> Result<String, RunnerError> {
    value
        .get(key)
        .and_then(|item| item.as_str())
        .map(str::to_string)
        .ok_or_else(|| RunnerError::Store(format!("signed cart missing {key}")))
}

fn json_i64(value: &serde_json::Value, key: &str) -> Result<i64, RunnerError> {
    value
        .get(key)
        .and_then(|item| item.as_i64())
        .ok_or_else(|| RunnerError::Store(format!("signed cart missing {key}")))
}

pub fn join(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}
