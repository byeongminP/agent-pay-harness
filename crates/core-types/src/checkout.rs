use crate::cart::{CartItem, Promo};
use serde::{Deserialize, Serialize};

/// HTTP body for `POST /v1/checkout`.
///
/// `arm` and `signed_cart_id` are not part of this contract. If a client sends
/// them, serde ignores the unknown fields and the store must not trust them.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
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
    /// Presented to the issuer for the charge. Not stored and not logged.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub card_number: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub card_exp_month: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub card_exp_year: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub card_cvc: String,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl std::fmt::Debug for CheckoutHttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckoutHttpRequest")
            .field("checkout_key", &self.checkout_key)
            .field("purchase_id", &self.purchase_id)
            .field("items", &self.items)
            .field("tax_cents", &self.tax_cents)
            .field("promo", &self.promo)
            .field("total_cents", &self.total_cents)
            .field("currency", &self.currency)
            .field(
                "card_number",
                &redacted(self.card_number.is_empty()),
            )
            .field("card_exp_month", &self.card_exp_month)
            .field("card_exp_year", &self.card_exp_year)
            .field("card_cvc", &redacted(self.card_cvc.is_empty()))
            .finish()
    }
}

fn redacted(empty: bool) -> &'static str {
    if empty {
        ""
    } else {
        "[redacted]"
    }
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
