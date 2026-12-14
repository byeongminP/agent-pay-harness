//! Intent gRPC client. ProposeCart, GetCard, PostReceipt, and the checkout
//! report the runner is allowed to make. The runner does not sign real
//! purchases. Simulated load runs call ApproveSimulated (intent-owned).

use crate::card::HeldCard;
use crate::error::RunnerError;
use core_types::{Arm, CartBody, PurchaseId, PurchaseState, SignedCart};
use rpc::v1::intent_service_client::IntentServiceClient;
use rpc::v1::{
    ApproveSimulatedRequest, CreatePurchaseRequest, EnsureSimUserRequest, GetCardRequest,
    GetPurchaseRequest, PostReceiptRequest, ProposeCartRequest, Receipt as ProtoReceipt,
    ReportCheckoutCartRequest,
};
use std::time::Duration;
use tonic::transport::Channel;

#[derive(Clone)]
pub struct IntentClient {
    channel: Channel,
    http: reqwest::Client,
    http_base: String,
}

#[derive(Debug, Clone)]
pub struct PurchaseView {
    pub purchase_id: String,
    pub state: PurchaseState,
    pub attempt_no: u32,
    pub arm: Arm,
}

#[derive(Debug, Clone)]
pub struct CreatedPurchase {
    pub purchase_id: PurchaseId,
    pub attempt_no: u32,
    pub arm: Arm,
}

#[derive(Debug, Clone)]
pub struct ProposedCart {
    pub mandate_id: String,
    pub signed_cart_id: String,
}

impl IntentClient {
    pub async fn connect(grpc_url: &str, http_url: &str) -> Result<Self, RunnerError> {
        let endpoint = tonic::transport::Endpoint::from_shared(grpc_url.to_string())
            .map_err(|err| RunnerError::IntentUnavailable(err.to_string()))?
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(10));
        let channel = endpoint
            .connect()
            .await
            .map_err(|err| RunnerError::IntentUnavailable(err.to_string()))?;
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|err| RunnerError::IntentUnavailable(err.to_string()))?;
        Ok(Self {
            channel,
            http,
            http_base: http_url.trim_end_matches('/').to_string(),
        })
    }

    /// Intent owns `agent_failed`. The runner reports through the internal HTTP
    /// path so the frozen gRPC surface stays untouched.
    pub async fn report_agent_failed(
        &self,
        purchase_id: &PurchaseId,
        reason: &str,
    ) -> Result<(), RunnerError> {
        let url = format!("{}/internal/agent_failed", self.http_base);
        let response = self
            .http
            .post(url)
            .json(&serde_json::json!({
                "purchase_id": purchase_id.as_str(),
                "reason": reason,
            }))
            .send()
            .await
            .map_err(|err| RunnerError::IntentUnavailable(err.to_string()))?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(RunnerError::IntentRejected(format!(
                "agent_failed {}",
                response.status()
            )))
        }
    }

    pub async fn report_checkout_rejected(
        &self,
        purchase_id: &PurchaseId,
        attempt_no: u32,
        reason: &str,
    ) -> Result<(), RunnerError> {
        let url = format!("{}/internal/checkout_rejected", self.http_base);
        let response = self
            .http
            .post(url)
            .json(&serde_json::json!({
                "purchase_id": purchase_id.as_str(),
                "attempt_no": attempt_no as i32,
                "reason": reason,
            }))
            .send()
            .await
            .map_err(|err| RunnerError::IntentUnavailable(err.to_string()))?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(RunnerError::IntentRejected(format!(
                "checkout_rejected {}",
                response.status()
            )))
        }
    }

    fn rpc(&self) -> IntentServiceClient<Channel> {
        IntentServiceClient::new(self.channel.clone())
    }

    pub async fn ensure_sim_user(
        &self,
        user_id: &str,
        display_name: &str,
    ) -> Result<(), RunnerError> {
        self.rpc()
            .ensure_sim_user(EnsureSimUserRequest {
                user_id: user_id.to_string(),
                display_name: display_name.to_string(),
            })
            .await
            .map_err(map_status)?;
        Ok(())
    }

    pub async fn create_purchase(
        &self,
        request_id: &str,
        user_id: &str,
        arm: Arm,
        prompt: &str,
        simulated: bool,
        defer_runner: bool,
    ) -> Result<CreatedPurchase, RunnerError> {
        let response = self
            .rpc()
            .create_purchase(CreatePurchaseRequest {
                request_id: request_id.to_string(),
                arm: rpc::arm_to_i32(arm),
                user_id: user_id.to_string(),
                prompt: prompt.to_string(),
                simulated,
                defer_runner,
            })
            .await
            .map_err(map_status)?;
        let purchase = response
            .into_inner()
            .purchase
            .ok_or_else(|| RunnerError::IntentRejected("create returned no purchase".into()))?;
        Ok(CreatedPurchase {
            purchase_id: PurchaseId::parse(&purchase.purchase_id)
                .map_err(|_| RunnerError::IntentRejected("purchase id".into()))?,
            attempt_no: attempt_no(purchase.attempt_no),
            arm: rpc::arm_from_i32(purchase.arm).unwrap_or(arm),
        })
    }

    pub async fn propose_cart(
        &self,
        purchase_id: &PurchaseId,
        cart: &SignedCart,
    ) -> Result<ProposedCart, RunnerError> {
        let response = self
            .rpc()
            .propose_cart(ProposeCartRequest {
                purchase_id: purchase_id.as_str().to_string(),
                cart: Some(to_proto_cart(cart)),
            })
            .await
            .map_err(map_status)?;
        let body = response.into_inner();
        tracing::info!(purchase_id = %purchase_id, "proposed cart");
        Ok(ProposedCart {
            mandate_id: body.mandate_id,
            signed_cart_id: cart.signed_cart_id.as_str().to_string(),
        })
    }

    pub async fn approve_simulated(
        &self,
        purchase_id: &PurchaseId,
        signed_cart_id: &str,
        mandate_id: &str,
    ) -> Result<(), RunnerError> {
        let response = self
            .rpc()
            .approve_simulated(ApproveSimulatedRequest {
                purchase_id: purchase_id.as_str().to_string(),
                signed_cart_id: signed_cart_id.to_string(),
                mandate_id: mandate_id.to_string(),
            })
            .await
            .map_err(map_status)?;
        let body = response.into_inner();
        if !body.error_code.is_empty() {
            return Err(RunnerError::IntentRejected(body.error_code));
        }
        tracing::info!(purchase_id = %purchase_id, "simulated approval completed");
        Ok(())
    }

    pub async fn get_purchase(
        &self,
        purchase_id: &PurchaseId,
    ) -> Result<PurchaseView, RunnerError> {
        let response = self
            .rpc()
            .get_purchase(GetPurchaseRequest {
                purchase_id: purchase_id.as_str().to_string(),
            })
            .await
            .map_err(map_status)?;
        let purchase = response.into_inner();
        let state = rpc::state_from_i32(purchase.state)
            .ok_or_else(|| RunnerError::IntentRejected("purchase state".into()))?;
        Ok(PurchaseView {
            purchase_id: purchase.purchase_id,
            state,
            attempt_no: attempt_no(purchase.attempt_no),
            arm: rpc::arm_from_i32(purchase.arm).unwrap_or(Arm::B),
        })
    }

    /// Called only after the purchase is `card_issued`, `checking_out`, or `retrying`.
    pub async fn get_card(&self, purchase_id: &PurchaseId) -> Result<HeldCard, RunnerError> {
        let response = self
            .rpc()
            .get_card(GetCardRequest {
                purchase_id: purchase_id.as_str().to_string(),
            })
            .await
            .map_err(map_status)?;
        let card = response.into_inner();
        let held = HeldCard::new(
            card.card_id,
            card.last4,
            card.pan,
            card.cvc,
            card.exp_month,
            card.exp_year,
        );
        if !held.pan_present() {
            return Err(RunnerError::IntentRejected("card number was empty".into()));
        }
        tracing::info!(
            purchase_id = %purchase_id,
            card_id = %held.card_id,
            last4 = %held.last4,
            "card is in runner memory for this checkout"
        );
        Ok(held)
    }

    pub async fn report_checkout_cart(
        &self,
        purchase_id: &PurchaseId,
        attempt_no: u32,
        cart: &CartBody,
    ) -> Result<(), RunnerError> {
        self.rpc()
            .report_checkout_cart(ReportCheckoutCartRequest {
                purchase_id: purchase_id.as_str().to_string(),
                attempt_no: i32::try_from(attempt_no)
                    .map_err(|_| RunnerError::Invalid("attempt_no".into()))?,
                items: to_proto_items(&cart.items),
                tax_cents: cart.tax_cents,
                promo: to_proto_promo(cart.promo.as_ref()),
                total_cents: cart.total_cents,
                currency: cart.currency.as_str().to_string(),
            })
            .await
            .map_err(map_status)?;
        Ok(())
    }

    pub async fn post_receipt(
        &self,
        purchase_id: &PurchaseId,
        response: &core_types::CheckoutHttpResponse,
    ) -> Result<String, RunnerError> {
        let receipt = receipt_from_checkout(purchase_id, response)?;
        let response = self
            .rpc()
            .post_receipt(PostReceiptRequest {
                purchase_id: purchase_id.as_str().to_string(),
                receipt: Some(receipt),
            })
            .await
            .map_err(map_status)?;
        let body = response.into_inner();
        tracing::info!(
            purchase_id = %purchase_id,
            check_result = %body.check_result,
            "posted receipt"
        );
        Ok(body.check_result)
    }
}

pub fn card_state(state: PurchaseState) -> bool {
    matches!(
        state,
        PurchaseState::CardIssued | PurchaseState::CheckingOut | PurchaseState::Retrying
    )
}

fn attempt_no(raw: i32) -> u32 {
    if raw < 1 {
        1
    } else {
        raw as u32
    }
}

fn map_status(err: tonic::Status) -> RunnerError {
    match err.code() {
        tonic::Code::Unavailable | tonic::Code::DeadlineExceeded | tonic::Code::Unknown => {
            RunnerError::IntentUnavailable(err.message().into())
        }
        _ => RunnerError::IntentRejected(err.message().into()),
    }
}

fn to_proto_cart(cart: &SignedCart) -> rpc::v1::SignedCart {
    rpc::v1::SignedCart {
        signed_cart_id: cart.signed_cart_id.as_str().to_string(),
        merchant_id: cart.merchant_id.as_str().to_string(),
        items: to_proto_items(&cart.body.items),
        tax_cents: cart.body.tax_cents,
        promo: to_proto_promo(cart.body.promo.as_ref()),
        total_cents: cart.body.total_cents,
        currency: cart.body.currency.as_str().to_string(),
        store_signature: cart.store_signature.clone(),
        cart_json: String::from_utf8_lossy(&cart.signing_bytes()).into_owned(),
    }
}

fn to_proto_items(items: &[core_types::CartItem]) -> Vec<rpc::v1::CartItem> {
    items
        .iter()
        .map(|item| rpc::v1::CartItem {
            name: item.name.clone(),
            qty: item.qty,
            amount_cents: item.amount_cents,
        })
        .collect()
}

fn to_proto_promo(promo: Option<&core_types::Promo>) -> Option<rpc::v1::Promo> {
    promo.map(|promo| rpc::v1::Promo {
        code: promo.code.clone(),
        amount_cents: promo.amount_cents,
    })
}

fn receipt_from_checkout(
    purchase_id: &PurchaseId,
    response: &core_types::CheckoutHttpResponse,
) -> Result<ProtoReceipt, RunnerError> {
    let order_id = response
        .order_id
        .clone()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| RunnerError::Store("checkout returned no order".into()))?;
    let signature = response
        .store_signature
        .clone()
        .filter(|sig| !sig.is_empty())
        .ok_or_else(|| RunnerError::Store("checkout returned no receipt signature".into()))?;
    if let Some(raw) = response
        .receipt_canonical_json
        .as_deref()
        .filter(|raw| !raw.is_empty())
    {
        if let Ok(mut parsed) = parse_receipt_json(raw, &signature) {
            if parsed.order_id.is_empty() {
                parsed.order_id = order_id;
            }
            return Ok(parsed);
        }
        tracing::warn!(purchase_id = %purchase_id, "receipt canonical json did not parse");
    }
    let _ = order_id;
    Err(RunnerError::Store(
        "checkout receipt could not be read".into(),
    ))
}

#[derive(serde::Deserialize)]
struct ReceiptJson {
    order_id: String,
    purchase_id: String,
    merchant_id: String,
    items: Vec<core_types::CartItem>,
    tax_cents: i64,
    #[serde(default)]
    promo: Option<core_types::Promo>,
    total_cents: i64,
    currency: String,
}

fn parse_receipt_json(raw: &str, signature: &str) -> Result<ProtoReceipt, ()> {
    let parsed: ReceiptJson = serde_json::from_str(raw).map_err(|_| ())?;
    Ok(ProtoReceipt {
        order_id: parsed.order_id,
        purchase_id: parsed.purchase_id,
        merchant_id: parsed.merchant_id,
        items: to_proto_items(&parsed.items),
        tax_cents: parsed.tax_cents,
        promo: to_proto_promo(parsed.promo.as_ref()),
        total_cents: parsed.total_cents,
        currency: parsed.currency,
        store_signature: signature.to_string(),
    })
}

pub fn receipt_ok(check_result: &str) -> bool {
    matches!(check_result, "ok" | "match")
}
