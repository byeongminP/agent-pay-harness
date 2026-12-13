use crate::errors::ReasonCode;
use crate::ids::{MandateId, MerchantId, OrderId, PurchaseId, SignedCartId};
use crate::jcs::{self, array, integer, object, string};
use crate::money::Currency;
use base64::Engine;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CartItem {
    pub name: String,
    pub qty: i64,
    pub amount_cents: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Promo {
    pub code: String,
    pub amount_cents: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CartBody {
    pub items: Vec<CartItem>,
    pub tax_cents: i64,
    pub promo: Option<Promo>,
    pub total_cents: i64,
    pub currency: Currency,
}

impl CartBody {
    pub fn computed_total(&self) -> Result<i64, ReasonCode> {
        if self.items.is_empty() {
            return Err(ReasonCode::TotalMismatch);
        }
        let mut sum: i64 = 0;
        for item in &self.items {
            if item.name.is_empty() || item.qty < 1 || item.amount_cents < 0 {
                return Err(ReasonCode::TotalMismatch);
            }
            let line = item
                .amount_cents
                .checked_mul(item.qty)
                .ok_or(ReasonCode::TotalMismatch)?;
            sum = sum.checked_add(line).ok_or(ReasonCode::TotalMismatch)?;
        }
        if self.tax_cents < 0 {
            return Err(ReasonCode::TotalMismatch);
        }
        sum = sum
            .checked_add(self.tax_cents)
            .ok_or(ReasonCode::TotalMismatch)?;
        if let Some(promo) = &self.promo {
            if promo.code.is_empty() {
                return Err(ReasonCode::InvalidArgument);
            }
            sum = sum
                .checked_add(promo.amount_cents)
                .ok_or(ReasonCode::TotalMismatch)?;
        }
        if sum < 0 {
            return Err(ReasonCode::TotalMismatch);
        }
        Ok(sum)
    }

    pub fn validate(&self) -> Result<(), ReasonCode> {
        let computed = self.computed_total()?;
        if computed != self.total_cents {
            return Err(ReasonCode::TotalMismatch);
        }
        Ok(())
    }
}

fn money_fields(body: &CartBody) -> Vec<(&'static str, Vec<u8>)> {
    let mut fields = vec![
        ("currency", string(body.currency.as_str())),
        ("items", items_json(&body.items)),
        ("tax_cents", integer(body.tax_cents)),
        ("total_cents", integer(body.total_cents)),
    ];
    if let Some(promo) = &body.promo {
        fields.push(("promo", promo_json(promo)));
    }
    fields
}

fn items_json(items: &[CartItem]) -> Vec<u8> {
    let encoded: Vec<Vec<u8>> = items
        .iter()
        .map(|item| {
            object(vec![
                ("amount_cents", integer(item.amount_cents)),
                ("name", string(&item.name)),
                ("qty", integer(item.qty)),
            ])
        })
        .collect();
    array(&encoded)
}

fn promo_json(promo: &Promo) -> Vec<u8> {
    object(vec![
        ("amount_cents", integer(promo.amount_cents)),
        ("code", string(&promo.code)),
    ])
}

fn decode_signature(raw: &str) -> Result<[u8; 64], ReasonCode> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|_| ReasonCode::StoreSignatureInvalid)?;
    bytes
        .try_into()
        .map_err(|_| ReasonCode::StoreSignatureInvalid)
}

/// Cart the store signed. `signing_bytes` excludes `store_signature`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedCart {
    pub signed_cart_id: SignedCartId,
    pub merchant_id: MerchantId,
    pub body: CartBody,
    pub store_signature: String,
}

impl SignedCart {
    pub fn try_new(
        signed_cart_id: SignedCartId,
        merchant_id: MerchantId,
        body: CartBody,
        store_signature: String,
    ) -> Result<Self, ReasonCode> {
        body.validate()?;
        decode_signature(&store_signature)?;
        Ok(Self {
            signed_cart_id,
            merchant_id,
            body,
            store_signature,
        })
    }

    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut fields = money_fields(&self.body);
        fields.push(("merchant_id", string(self.merchant_id.as_str())));
        fields.push(("signed_cart_id", string(self.signed_cart_id.as_str())));
        object(fields)
    }
}

/// User-signed cart. Hash is SHA-256 of these JCS bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CartMandate {
    pub mandate_id: MandateId,
    pub purchase_id: PurchaseId,
    pub signed_cart_id: SignedCartId,
    pub merchant_id: MerchantId,
    pub body: CartBody,
    pub store_signature: String,
    pub expires_at: DateTime<Utc>,
}

impl CartMandate {
    pub fn try_new(
        mandate_id: MandateId,
        purchase_id: PurchaseId,
        cart: &SignedCart,
        expires_at: DateTime<Utc>,
    ) -> Result<Self, ReasonCode> {
        if expires_at.timestamp_subsec_nanos() != 0 {
            return Err(ReasonCode::InvalidArgument);
        }
        Ok(Self {
            mandate_id,
            purchase_id,
            signed_cart_id: cart.signed_cart_id.clone(),
            merchant_id: cart.merchant_id.clone(),
            body: cart.body.clone(),
            store_signature: cart.store_signature.clone(),
            expires_at,
        })
    }

    pub fn canonical_json(&self) -> Vec<u8> {
        let mut fields = money_fields(&self.body);
        fields.push(("expires_at", string(&self.expires_at_string())));
        fields.push(("mandate_id", string(self.mandate_id.as_str())));
        fields.push(("merchant_id", string(self.merchant_id.as_str())));
        fields.push(("purchase_id", string(self.purchase_id.as_str())));
        fields.push(("signed_cart_id", string(self.signed_cart_id.as_str())));
        fields.push(("store_signature", string(&self.store_signature)));
        object(fields)
    }

    pub fn expires_at_string(&self) -> String {
        self.expires_at.to_rfc3339_opts(SecondsFormat::Secs, true)
    }

    pub fn mandate_hash(&self) -> [u8; 32] {
        let digest = Sha256::digest(self.canonical_json());
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        out
    }

    pub fn mandate_hash_hex(&self) -> String {
        hex::encode(self.mandate_hash())
    }

    /// Raw SHA-256 bytes, base64url without padding. This is the WebAuthn challenge.
    pub fn webauthn_challenge_b64url(&self) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(self.mandate_hash())
    }
}

/// Store receipt. `signing_bytes` excludes `store_signature`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub order_id: OrderId,
    pub purchase_id: PurchaseId,
    pub merchant_id: MerchantId,
    pub body: CartBody,
    pub store_signature: String,
}

impl Receipt {
    pub fn try_new(
        order_id: OrderId,
        purchase_id: PurchaseId,
        merchant_id: MerchantId,
        body: CartBody,
        store_signature: String,
    ) -> Result<Self, ReasonCode> {
        body.validate()?;
        decode_signature(&store_signature)?;
        Ok(Self {
            order_id,
            purchase_id,
            merchant_id,
            body,
            store_signature,
        })
    }

    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut fields = money_fields(&self.body);
        fields.push(("merchant_id", string(self.merchant_id.as_str())));
        fields.push(("order_id", string(self.order_id.as_str())));
        fields.push(("purchase_id", string(self.purchase_id.as_str())));
        object(fields)
    }
}

/// Re-canonicalize arbitrary JSON. Rejects non-integer numbers.
pub fn canonicalize_json_bytes(bytes: &[u8]) -> Result<Vec<u8>, crate::jcs::JcsError> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| crate::jcs::JcsError::InvalidJson)?;
    jcs::canonicalize(&value)
}
