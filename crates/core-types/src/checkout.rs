use crate::cart::{CartItem, Promo};
use serde::{Deserialize, Serialize};

/// HTTP body for `POST /v1/checkout`.
///
/// `arm` and `signed_cart_id` are not part of this contract. If a client sends
/// them, serde ignores the unknown fields and the store must not trust them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CheckoutHttpRequest {
    pub checkout_key: String,
    pub purchase_id: String,
    pub items: Vec<CartItem>,
    pub tax_cents: i64,
    #[serde(default)]
    pub promo: Option<Promo>,
    pub total_cents: i64,
    pub currency: String,
}

/// HTTP 200 body. A cart-lock refusal is `rejected_reason` set and `order_id` null,
/// still HTTP 200, so a replay of the same checkout key returns the same JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutHttpResponse {
    pub checkout_key: String,
    pub purchase_id: String,
    pub order_id: Option<String>,
    pub total_cents: i64,
    pub rejected_reason: Option<String>,
    pub receipt_canonical_json: Option<String>,
    pub store_signature: Option<String>,
}
