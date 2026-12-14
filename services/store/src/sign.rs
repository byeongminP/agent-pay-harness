use crate::db::{Db, SignedCartRow};
use crate::error::AppError;
use crate::keys::KeyRing;
use core_types::{
    CartBody, CartItem, Currency, MerchantId, OrderId, Promo, PurchaseId, Receipt, SignedCart,
    SignedCartId, PLACEHOLDER_STORE_SIGNATURE,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Deserialize)]
pub struct SignRequest {
    pub merchant_id: String,
    pub items: Vec<SignLine>,
    #[serde(default)]
    pub promo_code: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SignLine {
    pub name: String,
    pub qty: i64,
    /// Ignored. Prices come from the catalog.
    #[serde(default)]
    pub amount_cents: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SignedCartView {
    pub signed_cart_id: String,
    pub merchant_id: String,
    pub items: Vec<CartItem>,
    pub tax_cents: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promo: Option<Promo>,
    pub total_cents: i64,
    pub currency: String,
    pub store_signature: String,
    /// RFC 8785 bytes the signature covers, without `store_signature`.
    pub cart_json: String,
}

pub async fn price(
    db: &Db,
    merchant: &str,
    lines: &[(String, i64)],
    promo_code: Option<&str>,
) -> Result<CartBody, AppError> {
    if lines.is_empty() {
        return Err(AppError::Invalid("empty_cart"));
    }
    let mut items = Vec::with_capacity(lines.len());
    let mut subtotal: i64 = 0;
    for (name, qty) in lines {
        if name.is_empty() || *qty < 1 {
            return Err(AppError::Invalid("bad_qty"));
        }
        let unit = db
            .product_price(merchant, name)
            .await?
            .ok_or(AppError::NotFound("unknown_product"))?;
        let line_total = unit
            .checked_mul(*qty)
            .ok_or(AppError::Invalid("total_mismatch"))?;
        subtotal = subtotal
            .checked_add(line_total)
            .ok_or(AppError::Invalid("total_mismatch"))?;
        items.push(CartItem {
            name: name.clone(),
            qty: *qty,
            amount_cents: unit,
        });
    }
    let tax =
        crate::catalog::tax_cents(subtotal).map_err(|_| AppError::Invalid("total_mismatch"))?;
    let promo = match promo_code.map(str::trim).filter(|code| !code.is_empty()) {
        None => None,
        Some(code) => {
            let amount = db
                .promo_amount(merchant, code)
                .await?
                .ok_or(AppError::Invalid("unknown_promo"))?;
            Some(Promo {
                code: code.to_string(),
                amount_cents: amount,
            })
        }
    };
    let mut total = subtotal
        .checked_add(tax)
        .ok_or(AppError::Invalid("total_mismatch"))?;
    if let Some(promo) = &promo {
        total = total
            .checked_add(promo.amount_cents)
            .ok_or(AppError::Invalid("total_mismatch"))?;
    }
    if total < 0 {
        return Err(AppError::Invalid("promo_exceeds_total"));
    }
    let body = CartBody {
        items,
        tax_cents: tax,
        promo,
        total_cents: total,
        currency: Currency::parse("usd").map_err(|_| AppError::internal("usd"))?,
    };
    body.validate()
        .map_err(|_| AppError::Invalid("total_mismatch"))?;
    Ok(body)
}

pub async fn sign_request(
    db: &Db,
    keys: &KeyRing,
    req: SignRequest,
) -> Result<SignedCartView, AppError> {
    let merchant =
        MerchantId::parse(&req.merchant_id).map_err(|_| AppError::Invalid("bad_merchant"))?;
    if keys.get(&merchant).is_none() {
        return Err(AppError::NotFound("unknown_merchant"));
    }
    if req.items.is_empty() {
        return Err(AppError::Invalid("empty_cart"));
    }
    let mut seen = BTreeSet::new();
    let mut lines = Vec::new();
    for item in &req.items {
        if !seen.insert(item.name.clone()) {
            return Err(AppError::Invalid("duplicate_item"));
        }
        let _catalog_price = item.amount_cents;
        lines.push((item.name.clone(), item.qty));
    }
    let body = price(db, merchant.as_str(), &lines, req.promo_code.as_deref()).await?;
    let cart = seal_cart(keys, SignedCartId::generate(), merchant, body)?;
    let bytes = cart.signing_bytes();
    db.insert_signed_cart(
        cart.signed_cart_id.as_str(),
        cart.merchant_id.as_str(),
        &bytes,
        &cart.store_signature,
        cart.body.total_cents,
    )
    .await?;
    view(&cart)
}

pub fn decode_signed_cart(row: &SignedCartRow, keys: &KeyRing) -> Result<SignedCart, AppError> {
    #[derive(Deserialize)]
    struct Stored {
        currency: String,
        items: Vec<CartItem>,
        merchant_id: String,
        signed_cart_id: String,
        tax_cents: i64,
        total_cents: i64,
        #[serde(default)]
        promo: Option<Promo>,
    }
    let stored: Stored =
        serde_json::from_value(row.cart_json.clone()).map_err(AppError::internal)?;
    if stored.total_cents != row.total_cents
        || stored.signed_cart_id != row.signed_cart_id
        || stored.merchant_id != row.merchant_id
    {
        return Err(AppError::internal(
            "signed cart row does not match cart_json",
        ));
    }
    let id = SignedCartId::parse(&stored.signed_cart_id).map_err(AppError::internal)?;
    let merchant = MerchantId::parse(&stored.merchant_id).map_err(AppError::internal)?;
    let currency = Currency::parse(&stored.currency).map_err(|_| AppError::internal("currency"))?;
    let body = CartBody {
        items: stored.items,
        tax_cents: stored.tax_cents,
        promo: stored.promo,
        total_cents: stored.total_cents,
        currency,
    };
    let cart = SignedCart::try_new(id, merchant.clone(), body, row.store_signature.clone())
        .map_err(AppError::internal)?;
    keys.verify(&merchant, &cart.signing_bytes(), &cart.store_signature)?;
    Ok(cart)
}

pub fn sign_receipt(
    keys: &KeyRing,
    order_id: &OrderId,
    purchase_id: &PurchaseId,
    merchant: &MerchantId,
    body: &CartBody,
) -> Result<(String, String), AppError> {
    let draft = Receipt::try_new(
        order_id.clone(),
        purchase_id.clone(),
        merchant.clone(),
        body.clone(),
        PLACEHOLDER_STORE_SIGNATURE.to_string(),
    )
    .map_err(AppError::internal)?;
    let bytes = draft.signing_bytes();
    let signature = keys.sign(merchant, &bytes)?;
    let signed = Receipt::try_new(
        order_id.clone(),
        purchase_id.clone(),
        merchant.clone(),
        body.clone(),
        signature.clone(),
    )
    .map_err(AppError::internal)?;
    keys.verify(merchant, &signed.signing_bytes(), &signed.store_signature)?;
    Ok((canonical_string(&bytes)?, signature))
}

pub fn view(cart: &SignedCart) -> Result<SignedCartView, AppError> {
    Ok(SignedCartView {
        signed_cart_id: cart.signed_cart_id.as_str().to_string(),
        merchant_id: cart.merchant_id.as_str().to_string(),
        items: cart.body.items.clone(),
        tax_cents: cart.body.tax_cents,
        promo: cart.body.promo.clone(),
        total_cents: cart.body.total_cents,
        currency: cart.body.currency.as_str().to_string(),
        store_signature: cart.store_signature.clone(),
        cart_json: canonical_string(&cart.signing_bytes())?,
    })
}

fn seal_cart(
    keys: &KeyRing,
    id: SignedCartId,
    merchant: MerchantId,
    body: CartBody,
) -> Result<SignedCart, AppError> {
    let draft = SignedCart::try_new(
        id.clone(),
        merchant.clone(),
        body.clone(),
        PLACEHOLDER_STORE_SIGNATURE.to_string(),
    )
    .map_err(AppError::internal)?;
    let signature = keys.sign(&merchant, &draft.signing_bytes())?;
    let cart =
        SignedCart::try_new(id, merchant.clone(), body, signature).map_err(AppError::internal)?;
    keys.verify(&merchant, &cart.signing_bytes(), &cart.store_signature)?;
    Ok(cart)
}

fn canonical_string(bytes: &[u8]) -> Result<String, AppError> {
    String::from_utf8(bytes.to_vec()).map_err(AppError::internal)
}
