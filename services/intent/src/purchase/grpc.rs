use super::error::PurchaseError;
use super::model::{
    Assertion, CheckoutCart, CreatePurchase, CreateResult, PostReceipt, ProposeCart, ProposeResult,
    PurchaseEventRecord, PurchaseRecord, ReceiptResult, SignMandate, SignResult,
};
use super::verify::{self, ItemJson, PromoJson};
use core_types::{
    MerchantId, OrderId, PurchaseId, ReasonCode, Receipt, RequestId, SignedCart, SignedCartId,
    UserId,
};
use rpc::v1::{
    CreatePurchaseRequest, CreatePurchaseResponse, PostReceiptRequest, PostReceiptResponse,
    ProposeCartRequest, ProposeCartResponse, PurchaseEvent, ReportCheckoutCartRequest,
    ReportCheckoutCartResponse, SignMandateRequest, SignMandateResponse,
};

pub fn parse_create(request: &CreatePurchaseRequest) -> Result<CreatePurchase, PurchaseError> {
    Ok(CreatePurchase {
        request_id: RequestId::parse(&request.request_id)
            .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?,
        user_id: UserId::parse(&request.user_id)
            .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?,
        arm: rpc::arm_from_i32(request.arm)
            .ok_or(PurchaseError::Reason(ReasonCode::InvalidArgument))?,
        prompt: request.prompt.clone(),
        simulated: request.simulated,
        defer_runner: request.defer_runner,
    })
}

pub fn parse_propose(request: &ProposeCartRequest) -> Result<ProposeCart, PurchaseError> {
    let purchase_id = PurchaseId::parse(&request.purchase_id)
        .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?;
    let proto = request
        .cart
        .as_ref()
        .ok_or(PurchaseError::Reason(ReasonCode::InvalidArgument))?;
    let cart = parse_proto_cart(proto)?;
    Ok(ProposeCart {
        purchase_id,
        cart_json: verify::stored_cart_json(&cart),
        cart,
    })
}

pub fn parse_sign(request: &SignMandateRequest) -> Result<SignMandate, PurchaseError> {
    let assertion = request
        .assertion
        .as_ref()
        .ok_or(PurchaseError::Reason(ReasonCode::InvalidArgument))?;
    Ok(SignMandate {
        purchase_id: PurchaseId::parse(&request.purchase_id)
            .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?,
        signed_cart_id: SignedCartId::parse(&request.signed_cart_id)
            .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?,
        mandate_id: core_types::MandateId::parse(&request.mandate_id)
            .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?,
        assertion: Assertion {
            credential_id: assertion.credential_id.clone(),
            authenticator_data: assertion.authenticator_data.to_vec(),
            client_data_json: assertion.client_data_json.to_vec(),
            signature: assertion.signature.to_vec(),
        },
        passkey_verified: false,
    })
}

pub fn parse_checkout(request: &ReportCheckoutCartRequest) -> Result<CheckoutCart, PurchaseError> {
    let items = request
        .items
        .iter()
        .map(|item| ItemJson {
            name: item.name.clone(),
            qty: item.qty,
            amount_cents: item.amount_cents,
        })
        .collect();
    let promo = promo_from(request.promo.as_ref())?;
    let body = verify::cart_body(
        items,
        request.tax_cents,
        promo,
        request.total_cents,
        if request.currency.is_empty() {
            "usd"
        } else {
            &request.currency
        },
    )?;
    Ok(CheckoutCart {
        purchase_id: PurchaseId::parse(&request.purchase_id)
            .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?,
        attempt_no: request.attempt_no,
        body,
    })
}

pub fn parse_receipt(request: &PostReceiptRequest) -> Result<PostReceipt, PurchaseError> {
    let purchase_id = PurchaseId::parse(&request.purchase_id)
        .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?;
    let proto = request
        .receipt
        .as_ref()
        .ok_or(PurchaseError::Reason(ReasonCode::InvalidArgument))?;
    if !proto.purchase_id.is_empty() && proto.purchase_id != purchase_id.as_str() {
        return Err(PurchaseError::Reason(ReasonCode::InvalidArgument));
    }
    let items: Vec<ItemJson> = proto
        .items
        .iter()
        .map(|item| ItemJson {
            name: item.name.clone(),
            qty: item.qty,
            amount_cents: item.amount_cents,
        })
        .collect();
    let promo = promo_from(proto.promo.as_ref())?;
    let currency = if proto.currency.is_empty() {
        "usd"
    } else {
        proto.currency.as_str()
    };
    let body = verify::cart_body(items, proto.tax_cents, promo, proto.total_cents, currency)?;
    let order_id = OrderId::parse(&proto.order_id)
        .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?;
    let merchant_id = MerchantId::parse(&proto.merchant_id)
        .map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))?;
    let receipt = Receipt::try_new(
        order_id,
        purchase_id.clone(),
        merchant_id,
        body,
        proto.store_signature.clone(),
    )
    .map_err(PurchaseError::Reason)?;
    let receipt_json = verify::stored_receipt_json(&receipt);
    Ok(PostReceipt {
        purchase_id,
        receipt,
        receipt_json,
    })
}

pub fn parse_purchase_id(raw: &str) -> Result<PurchaseId, PurchaseError> {
    PurchaseId::parse(raw).map_err(|_| PurchaseError::Reason(ReasonCode::InvalidArgument))
}

pub fn purchase_message(row: &PurchaseRecord) -> rpc::v1::Purchase {
    rpc::v1::Purchase {
        purchase_id: row.purchase_id.as_str().to_string(),
        user_id: row.user_id.as_str().to_string(),
        request_id: row.request_id.as_str().to_string(),
        arm: rpc::arm_to_i32(row.arm),
        state: rpc::state_to_i32(row.state),
        attempt_no: row.attempt_no,
        simulated: row.simulated,
        agent_cart_total_cents: row.agent_cart_total_cents,
    }
}

pub fn create_response(result: &CreateResult) -> CreatePurchaseResponse {
    CreatePurchaseResponse {
        purchase: Some(purchase_message(&result.purchase)),
        idempotent_replay: result.idempotent_replay,
    }
}

pub fn propose_response(result: &ProposeResult) -> ProposeCartResponse {
    ProposeCartResponse {
        purchase: Some(purchase_message(&result.purchase)),
        mandate_id: result.mandate_id.clone(),
        canonical_json: result.canonical_json.clone(),
        mandate_hash_hex: result.mandate_hash_hex.clone(),
        webauthn_challenge_b64url: result.webauthn_challenge_b64url.clone(),
        idempotent_replay: result.idempotent_replay,
    }
}

pub fn sign_response(result: &SignResult) -> SignMandateResponse {
    SignMandateResponse {
        purchase: Some(purchase_message(&result.purchase)),
        idempotent_replay: result.idempotent_replay,
        error_code: result
            .error
            .map(|code| code.as_str().to_string())
            .unwrap_or_default(),
    }
}

pub fn checkout_response(row: &PurchaseRecord) -> ReportCheckoutCartResponse {
    ReportCheckoutCartResponse {
        purchase: Some(purchase_message(row)),
    }
}

pub fn receipt_response(result: &ReceiptResult) -> PostReceiptResponse {
    PostReceiptResponse {
        purchase: Some(purchase_message(&result.purchase)),
        check_result: result.check_result.as_str().to_string(),
        check_reason: result.check_reason.clone(),
        idempotent_replay: result.idempotent_replay,
    }
}

pub fn event_message(event: &PurchaseEventRecord) -> PurchaseEvent {
    PurchaseEvent {
        purchase_id: event.purchase_id.clone(),
        seq: event.seq,
        event_type: event.event_type.clone(),
        idem_key: event.idem_key.clone(),
        payload_json: event.payload_json.clone(),
        at: event.at.clone(),
        state: rpc::state_to_i32(event.state),
    }
}

fn parse_proto_cart(proto: &rpc::v1::SignedCart) -> Result<SignedCart, PurchaseError> {
    let from_json = if proto.cart_json.trim().is_empty() {
        None
    } else {
        Some(verify::signed_cart_from_json(
            proto.cart_json.as_bytes(),
            if proto.store_signature.is_empty() {
                None
            } else {
                Some(proto.store_signature.as_str())
            },
        )?)
    };
    let from_fields = if proto.signed_cart_id.is_empty() && proto.items.is_empty() {
        None
    } else {
        let items = proto
            .items
            .iter()
            .map(|item| ItemJson {
                name: item.name.clone(),
                qty: item.qty,
                amount_cents: item.amount_cents,
            })
            .collect();
        Some(verify::build_signed_cart(
            &proto.signed_cart_id,
            &proto.merchant_id,
            items,
            proto.tax_cents,
            promo_from(proto.promo.as_ref())?,
            proto.total_cents,
            if proto.currency.is_empty() {
                "usd"
            } else {
                &proto.currency
            },
            &proto.store_signature,
        )?)
    };
    match (from_json, from_fields) {
        (Some(json_cart), Some(field_cart)) => {
            if json_cart != field_cart {
                Err(PurchaseError::Reason(ReasonCode::InvalidArgument))
            } else {
                Ok(json_cart)
            }
        }
        (Some(cart), None) | (None, Some(cart)) => Ok(cart),
        (None, None) => Err(PurchaseError::Reason(ReasonCode::InvalidArgument)),
    }
}

fn promo_from(promo: Option<&rpc::v1::Promo>) -> Result<Option<PromoJson>, PurchaseError> {
    let Some(promo) = promo else {
        return Ok(None);
    };
    if promo.code.is_empty() && promo.amount_cents == 0 {
        return Ok(None);
    }
    if promo.code.is_empty() {
        return Err(PurchaseError::Reason(ReasonCode::InvalidArgument));
    }
    Ok(Some(PromoJson {
        code: promo.code.clone(),
        amount_cents: promo.amount_cents,
    }))
}
