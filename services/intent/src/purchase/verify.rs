use super::error::PurchaseError;
use super::model::{Assertion, CheckResult};
use base64::Engine;
use core_types::{
    amount_mismatch_reason, CartBody, CartItem, CartMandate, Currency, MerchantId, Promo,
    ReasonCode, Receipt, SignedCart, SignedCartId,
};
use sha2::{Digest, Sha256};

pub struct ReceiptFinding {
    pub result: CheckResult,
    pub reason: String,
}

/// ed25519 over the cart or receipt signing bytes. The public key is raw 32 bytes.
pub fn verify_store_signature(
    public_key: &[u8],
    message: &[u8],
    signature_b64: &str,
) -> Result<(), ReasonCode> {
    use ed25519_dalek::Verifier;
    if public_key.len() != 32 {
        return Err(ReasonCode::StoreSignatureInvalid);
    }
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(signature_b64)
        .map_err(|_| ReasonCode::StoreSignatureInvalid)?;
    if sig_bytes.len() != 64 {
        return Err(ReasonCode::StoreSignatureInvalid);
    }
    let key_bytes: [u8; 32] = public_key
        .try_into()
        .map_err(|_| ReasonCode::StoreSignatureInvalid)?;
    let key = ed25519_dalek::VerifyingKey::from_bytes(&key_bytes)
        .map_err(|_| ReasonCode::StoreSignatureInvalid)?;
    let signature = ed25519_dalek::Signature::from_slice(&sig_bytes)
        .map_err(|_| ReasonCode::StoreSignatureInvalid)?;
    key.verify(message, &signature)
        .map_err(|_| ReasonCode::StoreSignatureInvalid)
}

/// WebAuthn assertion over the raw mandate hash.
///
/// Returns the new sign count when the credential row must move forward.
/// `None` means both counters are zero and the row stays put.
pub fn verify_assertion(
    rp_id: &str,
    origin: &str,
    challenge: &[u8; 32],
    assertion: &Assertion,
    public_key: &[u8],
    stored_sign_count: i64,
) -> Result<Option<i64>, ReasonCode> {
    if assertion.credential_id.is_empty()
        || assertion.credential_id.len() > 512
        || assertion
            .credential_id
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(ReasonCode::InvalidArgument);
    }
    if assertion.authenticator_data.len() < 37 || assertion.authenticator_data.len() > 1024 {
        return Err(ReasonCode::InvalidArgument);
    }
    if assertion.client_data_json.is_empty() || assertion.client_data_json.len() > 16 * 1024 {
        return Err(ReasonCode::InvalidArgument);
    }
    if assertion.signature.is_empty() || assertion.signature.len() > 256 {
        return Err(ReasonCode::InvalidArgument);
    }
    let rp_hash = Sha256::digest(rp_id.as_bytes());
    if assertion.authenticator_data[..32] != rp_hash[..] {
        return Err(ReasonCode::InvalidArgument);
    }
    let flags = assertion.authenticator_data[32];
    if flags & 0x01 == 0 {
        return Err(ReasonCode::InvalidArgument);
    }
    check_client_data(&assertion.client_data_json, origin, challenge)?;
    let client_hash = Sha256::digest(&assertion.client_data_json);
    let mut signed = Vec::with_capacity(assertion.authenticator_data.len() + 32);
    signed.extend_from_slice(&assertion.authenticator_data);
    signed.extend_from_slice(&client_hash);
    if !verify_passkey(public_key, &signed, &assertion.signature) {
        return Err(ReasonCode::InvalidArgument);
    }
    let new_count = i64::from(u32::from_be_bytes(
        assertion.authenticator_data[33..37]
            .try_into()
            .map_err(|_| ReasonCode::InvalidArgument)?,
    ));
    if new_count == 0 && stored_sign_count == 0 {
        Ok(None)
    } else if new_count > stored_sign_count {
        Ok(Some(new_count))
    } else {
        Err(ReasonCode::Duplicate)
    }
}

fn check_client_data(raw: &[u8], origin: &str, challenge: &[u8; 32]) -> Result<(), ReasonCode> {
    let value: serde_json::Value =
        serde_json::from_slice(raw).map_err(|_| ReasonCode::InvalidArgument)?;
    let ty = value
        .get("type")
        .and_then(|item| item.as_str())
        .ok_or(ReasonCode::InvalidArgument)?;
    if ty != "webauthn.get" {
        return Err(ReasonCode::InvalidArgument);
    }
    let seen_origin = value
        .get("origin")
        .and_then(|item| item.as_str())
        .ok_or(ReasonCode::InvalidArgument)?;
    if seen_origin != origin {
        return Err(ReasonCode::InvalidArgument);
    }
    if value.get("crossOrigin").and_then(|item| item.as_bool()) == Some(true) {
        return Err(ReasonCode::InvalidArgument);
    }
    let challenge_text = value
        .get("challenge")
        .and_then(|item| item.as_str())
        .ok_or(ReasonCode::InvalidArgument)?;
    let decoded = decode_b64url(challenge_text).map_err(|_| ReasonCode::InvalidArgument)?;
    if decoded.as_slice() != challenge {
        return Err(ReasonCode::InvalidArgument);
    }
    Ok(())
}

fn verify_passkey(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    if public_key.len() == 32 {
        return verify_ed25519(public_key, message, signature);
    }
    if public_key.len() == 65 && public_key.first() == Some(&0x04) {
        return verify_p256(public_key, message, signature);
    }
    match cose_public(public_key) {
        Some(CosePublic::Ed25519(raw)) => verify_ed25519(&raw, message, signature),
        Some(CosePublic::P256(sec1)) => verify_p256(&sec1, message, signature),
        None => false,
    }
}

fn verify_ed25519(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    use ed25519_dalek::Verifier;
    let Ok(raw) = <[u8; 32]>::try_from(public_key) else {
        return false;
    };
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(&raw) else {
        return false;
    };
    let Ok(sig) = ed25519_dalek::Signature::from_slice(signature) else {
        return false;
    };
    key.verify(message, &sig).is_ok()
}

fn verify_p256(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    use p256::ecdsa::signature::Verifier;
    let Ok(key) = p256::ecdsa::VerifyingKey::from_sec1_bytes(public_key) else {
        return false;
    };
    let sig = if let Ok(parsed) = p256::ecdsa::Signature::from_der(signature) {
        parsed
    } else if let Ok(parsed) = p256::ecdsa::Signature::from_slice(signature) {
        parsed
    } else {
        return false;
    };
    key.verify(message, &sig).is_ok()
}

enum CosePublic {
    Ed25519([u8; 32]),
    P256(Vec<u8>),
}

fn cose_public(bytes: &[u8]) -> Option<CosePublic> {
    let value: ciborium::Value = ciborium::de::from_reader(bytes).ok()?;
    let map = match value {
        ciborium::Value::Map(entries) => entries,
        _ => return None,
    };
    let kty = lookup_i64(&map, 1)?;
    let alg = lookup_i64(&map, 3);
    let crv = lookup_i64(&map, -1);
    let x = lookup_bytes(&map, -2)?;
    match (kty, crv, alg) {
        (1, Some(6), alg) if alg.is_none() || alg == Some(-8) => {
            let raw: [u8; 32] = x.try_into().ok()?;
            Some(CosePublic::Ed25519(raw))
        }
        (2, Some(1), alg) if alg.is_none() || alg == Some(-7) => {
            let y = lookup_bytes(&map, -3)?;
            if x.len() != 32 || y.len() != 32 {
                return None;
            }
            let mut sec1 = Vec::with_capacity(65);
            sec1.push(0x04);
            sec1.extend_from_slice(&x);
            sec1.extend_from_slice(&y);
            Some(CosePublic::P256(sec1))
        }
        _ => None,
    }
}

fn lookup_i64(map: &[(ciborium::Value, ciborium::Value)], key: i64) -> Option<i64> {
    let value = lookup(map, key)?;
    match value {
        ciborium::Value::Integer(integer) => i64::try_from(*integer).ok(),
        _ => None,
    }
}

fn lookup_bytes(map: &[(ciborium::Value, ciborium::Value)], key: i64) -> Option<Vec<u8>> {
    match lookup(map, key)? {
        ciborium::Value::Bytes(bytes) => Some(bytes.clone()),
        _ => None,
    }
}

fn lookup(map: &[(ciborium::Value, ciborium::Value)], key: i64) -> Option<&ciborium::Value> {
    let want = ciborium::value::Integer::from(key);
    map.iter()
        .find(|(candidate, _)| matches!(candidate, ciborium::Value::Integer(got) if *got == want))
        .map(|(_, value)| value)
}

pub(crate) fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn decode_b64url(value: &str) -> Result<Vec<u8>, ()> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(value))
        .map_err(|_| ())
}

/// Compare a store receipt with the signed mandate. Signature first, then contents.
pub fn assess_receipt(
    mandate: &CartMandate,
    receipt: &Receipt,
    public_key: Option<&[u8]>,
) -> ReceiptFinding {
    let Some(public_key) = public_key else {
        return mismatch(ReasonCode::StoreSignatureInvalid.as_str());
    };
    if verify_store_signature(
        public_key,
        &receipt.signing_bytes(),
        &receipt.store_signature,
    )
    .is_err()
    {
        return mismatch(ReasonCode::StoreSignatureInvalid.as_str());
    }
    if receipt.merchant_id != mandate.merchant_id {
        return mismatch(ReasonCode::MerchantMismatch.as_str());
    }
    if receipt.body.items == mandate.body.items
        && receipt.body.tax_cents == mandate.body.tax_cents
        && receipt.body.promo == mandate.body.promo
        && receipt.body.currency == mandate.body.currency
    {
        if receipt.body.total_cents == mandate.body.total_cents {
            return ReceiptFinding {
                result: CheckResult::Match,
                reason: String::new(),
            };
        }
        return mismatch(&amount_mismatch_reason(
            receipt.body.total_cents,
            mandate.body.total_cents,
        ));
    }
    mismatch(ReasonCode::CartMismatch.as_str())
}

fn mismatch(reason: &str) -> ReceiptFinding {
    ReceiptFinding {
        result: CheckResult::Mismatch,
        reason: reason.to_string(),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CartJson {
    signed_cart_id: String,
    merchant_id: String,
    items: Vec<ItemJson>,
    tax_cents: i64,
    #[serde(default)]
    promo: Option<PromoJson>,
    total_cents: i64,
    currency: String,
    #[serde(default)]
    store_signature: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ItemJson {
    pub(crate) name: String,
    pub(crate) qty: i64,
    pub(crate) amount_cents: i64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PromoJson {
    pub(crate) code: String,
    pub(crate) amount_cents: i64,
}

pub(crate) fn signed_cart_from_json(
    bytes: &[u8],
    signature_fallback: Option<&str>,
) -> Result<SignedCart, PurchaseError> {
    let parsed: CartJson = serde_json::from_slice(bytes)
        .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?;
    let signature = parsed
        .store_signature
        .filter(|value| !value.is_empty())
        .or_else(|| signature_fallback.map(str::to_string))
        .ok_or(PurchaseError::Reason(ReasonCode::InvalidArgument))?;
    build_signed_cart(
        &parsed.signed_cart_id,
        &parsed.merchant_id,
        parsed.items,
        parsed.tax_cents,
        parsed.promo,
        parsed.total_cents,
        &parsed.currency,
        &signature,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_signed_cart(
    signed_cart_id: &str,
    merchant_id: &str,
    items: Vec<ItemJson>,
    tax_cents: i64,
    promo: Option<PromoJson>,
    total_cents: i64,
    currency: &str,
    store_signature: &str,
) -> Result<SignedCart, PurchaseError> {
    let body = cart_body(items, tax_cents, promo, total_cents, currency)?;
    let cart_id = SignedCartId::parse(signed_cart_id)
        .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?;
    let merchant = MerchantId::parse(merchant_id)
        .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?;
    SignedCart::try_new(cart_id, merchant, body, store_signature.to_string())
        .map_err(PurchaseError::Reason)
}

pub(crate) fn cart_body(
    items: Vec<ItemJson>,
    tax_cents: i64,
    promo: Option<PromoJson>,
    total_cents: i64,
    currency: &str,
) -> Result<CartBody, PurchaseError> {
    let body = CartBody {
        items: items
            .into_iter()
            .map(|item| CartItem {
                name: item.name,
                qty: item.qty,
                amount_cents: item.amount_cents,
            })
            .collect(),
        tax_cents,
        promo: match promo {
            Some(promo) if promo.code.is_empty() && promo.amount_cents == 0 => None,
            Some(promo) => Some(Promo {
                code: promo.code,
                amount_cents: promo.amount_cents,
            }),
            None => None,
        },
        total_cents,
        currency: Currency::parse(currency).map_err(PurchaseError::Reason)?,
    };
    body.validate().map_err(PurchaseError::Reason)?;
    Ok(body)
}

pub(crate) fn stored_cart_json(cart: &SignedCart) -> serde_json::Value {
    let mut value = serde_json::json!({
        "signed_cart_id": cart.signed_cart_id.as_str(),
        "merchant_id": cart.merchant_id.as_str(),
        "items": cart.body.items.iter().map(|item| serde_json::json!({
            "name": item.name,
            "qty": item.qty,
            "amount_cents": item.amount_cents,
        })).collect::<Vec<_>>(),
        "tax_cents": cart.body.tax_cents,
        "total_cents": cart.body.total_cents,
        "currency": cart.body.currency.as_str(),
        "store_signature": cart.store_signature,
    });
    if let Some(promo) = &cart.body.promo {
        value["promo"] = serde_json::json!({
            "code": promo.code,
            "amount_cents": promo.amount_cents,
        });
    }
    value
}

pub(crate) fn stored_receipt_json(receipt: &Receipt) -> serde_json::Value {
    let mut value = serde_json::json!({
        "order_id": receipt.order_id.as_str(),
        "purchase_id": receipt.purchase_id.as_str(),
        "merchant_id": receipt.merchant_id.as_str(),
        "items": receipt.body.items.iter().map(|item| serde_json::json!({
            "name": item.name,
            "qty": item.qty,
            "amount_cents": item.amount_cents,
        })).collect::<Vec<_>>(),
        "tax_cents": receipt.body.tax_cents,
        "total_cents": receipt.body.total_cents,
        "currency": receipt.body.currency.as_str(),
        "store_signature": receipt.store_signature,
    });
    if let Some(promo) = &receipt.body.promo {
        value["promo"] = serde_json::json!({
            "code": promo.code,
            "amount_cents": promo.amount_cents,
        });
    }
    value
}

pub(crate) fn cart_from_value(value: &serde_json::Value) -> Result<SignedCart, PurchaseError> {
    let bytes =
        serde_json::to_vec(value).map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?;
    signed_cart_from_json(&bytes, None)
}
