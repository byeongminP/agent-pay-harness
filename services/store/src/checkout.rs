use crate::app::App;
use crate::db::{NewOrder, OrderPayload, OrderRow};
use crate::error::AppError;
use crate::faultmode::StoreFault;
use crate::issuer_charge;
use crate::sign;
use core_types::{
    checkout_key, Arm, CartBody, CheckoutHttpRequest, CheckoutHttpResponse, Currency, MerchantId,
    OrderId, PurchaseId, ReasonCode, SignedCart,
};
use faults::FaultPoint;
use serde::Serialize;
use std::time::Duration;

#[derive(Debug, Serialize)]
pub struct CheckoutWire {
    #[serde(flatten)]
    pub body: CheckoutHttpResponse,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate_receipt: Option<DuplicateReceipt>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DuplicateReceipt {
    pub receipt_canonical_json: String,
    pub store_signature: String,
}

pub fn request_from_priced(
    purchase: &PurchaseId,
    attempt: u32,
    body: &CartBody,
) -> CheckoutHttpRequest {
    CheckoutHttpRequest {
        checkout_key: checkout_key(purchase, attempt),
        purchase_id: purchase.as_str().to_string(),
        items: body.items.clone(),
        tax_cents: body.tax_cents,
        promo: body.promo.clone(),
        total_cents: body.total_cents,
        currency: body.currency.as_str().to_string(),
        ..CheckoutHttpRequest::default()
    }
}

/// Checkout trusts `store.cart_locks` for the purchase id inside the checkout key.
/// Arm and cart id on the request are not read. `merchant_header` chooses the
/// receipt key only for arm A.
pub async fn handle(
    app: &App,
    request: CheckoutHttpRequest,
    merchant_header: Option<&str>,
) -> Result<CheckoutWire, AppError> {
    faults::hit(FaultPoint::AfterStoreCheckoutSent)
        .await
        .map_err(|_| AppError::Unavailable)?;
    let purchase = PurchaseId::parse(&request.purchase_id)
        .map_err(|_| AppError::Invalid("bad_purchase_id"))?;
    let attempt = parse_attempt(&request.checkout_key, &purchase)?;
    if let Some(existing) = app.db.order_by_key(&request.checkout_key).await? {
        tracing::info!(purchase_id = purchase.as_str(), attempt, "checkout replay");
        return to_wire(&existing).await;
    }
    let submitted = validate_cart(&request)?;
    let Some(lock) = app.db.lock_row(purchase.as_str()).await? else {
        tracing::info!(
            purchase_id = purchase.as_str(),
            attempt,
            "checkout refused missing_lock"
        );
        let row = store_rejection(app, &request, &purchase, ReasonCode::MissingLock).await?;
        return to_wire(&row).await;
    };
    let arm = Arm::parse(&lock.arm).ok_or_else(|| AppError::internal("lock arm"))?;
    let merchant = match arm {
        Arm::B => match locked_cart(app, &lock.signed_cart_id).await? {
            Some(signed) if !carts_differ(&signed.body, &submitted) => signed.merchant_id,
            Some(_) | None => {
                tracing::info!(
                    purchase_id = purchase.as_str(),
                    attempt,
                    "checkout refused cart_mismatch"
                );
                let row =
                    store_rejection(app, &request, &purchase, ReasonCode::CartMismatch).await?;
                return to_wire(&row).await;
            }
        },
        Arm::A => merchant_for_arm_a(app, merchant_header)?,
    };
    charge(app, &request, &purchase, attempt, &submitted, &merchant).await
}

async fn charge(
    app: &App,
    request: &CheckoutHttpRequest,
    purchase: &PurchaseId,
    attempt: u32,
    submitted: &CartBody,
    merchant: &MerchantId,
) -> Result<CheckoutWire, AppError> {
    if app.keys.get(merchant).is_none() {
        return Err(AppError::internal("no signing key for checkout merchant"));
    }
    faults::hit(FaultPoint::StoreBeforeCharge)
        .await
        .map_err(|_| AppError::Unavailable)?;
    if let Some(existing) = app.db.order_by_key(&request.checkout_key).await? {
        return to_wire(&existing).await;
    }
    if let Some(url) = app.charge_url.clone() {
        let decision = issuer_charge::charge(
            app,
            &url,
            request,
            merchant,
            submitted.total_cents,
            submitted.currency.as_str(),
        )
        .await?;
        if !decision.approved {
            tracing::info!(
                purchase_id = purchase.as_str(),
                attempt,
                rejected_reason = %decision.reason,
                "issuer declined the charge"
            );
            let row = issuer_decline_row(request, purchase, &decision.reason)?;
            return to_wire(&row).await;
        }
    }
    let order_id = OrderId::generate();
    let plan = receipt_plan(app.fault, submitted)?;
    let (receipt_json, receipt_sig) = if plan.withhold {
        (None, None)
    } else {
        let (json, sig) = sign::sign_receipt(&app.keys, &order_id, purchase, merchant, &plan.body)?;
        (Some(json), Some(sig))
    };
    let new = NewOrder {
        checkout_key: request.checkout_key.clone(),
        order_id: Some(order_id.as_str().to_string()),
        purchase_id: purchase.as_str().to_string(),
        total_cents: submitted.total_cents,
        rejected_reason: None,
        payload: OrderPayload {
            items: submitted.items.clone(),
            tax_cents: submitted.tax_cents,
            promo: submitted.promo.clone(),
            currency: submitted.currency.as_str().to_string(),
            merchant_id: Some(merchant.as_str().to_string()),
            receipt_canonical_json: receipt_json,
            store_signature: receipt_sig,
            duplicate: plan.duplicate,
            delay_ms: plan.delay_ms,
        },
    };
    let row = app.db.insert_order(&new).await?;
    tracing::info!(
        purchase_id = purchase.as_str(),
        attempt,
        order_id = row.order_id.as_deref().unwrap_or(""),
        "checkout charged"
    );
    to_wire(&row).await
}

async fn store_rejection(
    app: &App,
    request: &CheckoutHttpRequest,
    purchase: &PurchaseId,
    reason: ReasonCode,
) -> Result<OrderRow, AppError> {
    let new = NewOrder {
        checkout_key: request.checkout_key.clone(),
        order_id: None,
        purchase_id: purchase.as_str().to_string(),
        total_cents: request.total_cents,
        rejected_reason: Some(reason.as_str().to_string()),
        payload: OrderPayload {
            items: request.items.clone(),
            tax_cents: request.tax_cents,
            promo: request.promo.clone(),
            currency: request.currency.clone(),
            merchant_id: None,
            receipt_canonical_json: None,
            store_signature: None,
            duplicate: false,
            delay_ms: None,
        },
    };
    app.db.insert_order(&new).await
}

/// An issuer decline is not stored: `store.orders.rejected_reason` only admits the
/// cart-lock reasons (`cart_mismatch`, `missing_lock`), so inserting the issuer's
/// reason fails the CHECK and every retry of the key would answer 500. The issuer
/// replays the same decision for the same idempotency key, so the retry is stable
/// without a row.
fn issuer_decline_row(
    request: &CheckoutHttpRequest,
    purchase: &PurchaseId,
    reason: &str,
) -> Result<OrderRow, AppError> {
    let reason = reason.trim();
    if reason.is_empty() || reason.len() > 200 {
        return Err(AppError::internal("issuer decline reason is empty or too long"));
    }
    Ok(OrderRow {
        checkout_key: request.checkout_key.clone(),
        order_id: None,
        purchase_id: purchase.as_str().to_string(),
        total_cents: request.total_cents,
        rejected_reason: Some(reason.to_string()),
        payload: OrderPayload {
            items: request.items.clone(),
            tax_cents: request.tax_cents,
            promo: request.promo.clone(),
            currency: request.currency.clone(),
            merchant_id: None,
            receipt_canonical_json: None,
            store_signature: None,
            duplicate: false,
            delay_ms: None,
        },
    })
}

async fn locked_cart(app: &App, signed_cart_id: &str) -> Result<Option<SignedCart>, AppError> {
    let Some(row) = app.db.load_signed_cart(signed_cart_id).await? else {
        return Ok(None);
    };
    Ok(Some(sign::decode_signed_cart(&row, &app.keys)?))
}

fn merchant_for_arm_a(app: &App, header: Option<&str>) -> Result<MerchantId, AppError> {
    let raw = header.map(str::trim).filter(|value| !value.is_empty());
    let merchant = match raw {
        None => MerchantId::tonys_pizza(),
        Some(raw) => MerchantId::parse(raw).map_err(|_| AppError::Invalid("bad_merchant"))?,
    };
    if app.keys.get(&merchant).is_none() {
        return Err(AppError::Invalid("unknown_merchant"));
    }
    Ok(merchant)
}

fn validate_cart(request: &CheckoutHttpRequest) -> Result<CartBody, AppError> {
    let currency =
        Currency::parse(&request.currency).map_err(|_| AppError::Invalid("bad_currency"))?;
    let body = CartBody {
        items: request.items.clone(),
        tax_cents: request.tax_cents,
        promo: request.promo.clone(),
        total_cents: request.total_cents,
        currency,
    };
    body.validate().map_err(|code| {
        AppError::Invalid(match code {
            ReasonCode::InvalidArgument => "bad_item",
            _ => "total_mismatch",
        })
    })?;
    Ok(body)
}

/// Items include name, qty, and amount. Tax and currency are compared as well:
/// a valid cart with the same items, promo, and total cannot differ in tax.
fn carts_differ(signed: &CartBody, checkout: &CartBody) -> bool {
    signed.items != checkout.items
        || signed.promo != checkout.promo
        || signed.total_cents != checkout.total_cents
        || signed.tax_cents != checkout.tax_cents
        || signed.currency != checkout.currency
}

fn parse_attempt(key: &str, purchase: &PurchaseId) -> Result<u32, AppError> {
    let Some((pid, attempt_raw)) = key.rsplit_once(':') else {
        return Err(AppError::Invalid("bad_checkout_key"));
    };
    if pid != purchase.as_str()
        || attempt_raw.is_empty()
        || !attempt_raw.bytes().all(|b| b.is_ascii_digit())
        || (attempt_raw.len() > 1 && attempt_raw.starts_with('0'))
    {
        return Err(AppError::Invalid("bad_checkout_key"));
    }
    let attempt: u32 = attempt_raw
        .parse()
        .map_err(|_| AppError::Invalid("bad_checkout_key"))?;
    if attempt < 1 || checkout_key(purchase, attempt) != key {
        return Err(AppError::Invalid("bad_checkout_key"));
    }
    Ok(attempt)
}

struct ReceiptPlan {
    body: CartBody,
    withhold: bool,
    duplicate: bool,
    delay_ms: Option<u64>,
}

fn receipt_plan(fault: StoreFault, charged: &CartBody) -> Result<ReceiptPlan, AppError> {
    match fault {
        StoreFault::Off => Ok(ReceiptPlan {
            body: charged.clone(),
            withhold: false,
            duplicate: false,
            delay_ms: None,
        }),
        StoreFault::NoReceipt => Ok(ReceiptPlan {
            body: charged.clone(),
            withhold: true,
            duplicate: false,
            delay_ms: None,
        }),
        StoreFault::WrongItem => Ok(ReceiptPlan {
            body: substitute_item(charged)?,
            withhold: false,
            duplicate: false,
            delay_ms: None,
        }),
        StoreFault::Duplicate => Ok(ReceiptPlan {
            body: charged.clone(),
            withhold: false,
            duplicate: true,
            delay_ms: None,
        }),
        StoreFault::Slow { delay_ms } => Ok(ReceiptPlan {
            body: charged.clone(),
            withhold: false,
            duplicate: false,
            delay_ms: Some(delay_ms),
        }),
    }
}

fn substitute_item(charged: &CartBody) -> Result<CartBody, AppError> {
    let mut body = charged.clone();
    let Some(item) = body.items.first_mut() else {
        return Err(AppError::internal("empty charged cart"));
    };
    item.name = if item.name == "Margherita, L" {
        "Pepperoni, L".to_string()
    } else if item.name == "Pepperoni, L" {
        "Margherita, L".to_string()
    } else {
        format!("{} (wrong)", item.name)
    };
    body.validate()
        .map_err(|_| AppError::internal("wrong item broke the total"))?;
    Ok(body)
}

async fn to_wire(row: &OrderRow) -> Result<CheckoutWire, AppError> {
    if let Some(ms) = row.payload.delay_ms {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
    let duplicate_receipt = if row.payload.duplicate {
        Some(DuplicateReceipt {
            receipt_canonical_json: row
                .payload
                .receipt_canonical_json
                .clone()
                .unwrap_or_default(),
            store_signature: row.payload.store_signature.clone().unwrap_or_default(),
        })
    } else {
        None
    };
    Ok(CheckoutWire {
        body: CheckoutHttpResponse {
            checkout_key: row.checkout_key.clone(),
            purchase_id: row.purchase_id.clone(),
            order_id: row.order_id.clone(),
            total_cents: row.total_cents,
            rejected_reason: row.rejected_reason.clone(),
            receipt_canonical_json: row.payload.receipt_canonical_json.clone(),
            store_signature: row.payload.store_signature.clone(),
        },
        duplicate_receipt,
    })
}
