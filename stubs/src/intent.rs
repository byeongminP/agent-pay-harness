use crate::hit;
use core_types::canned_card_id;
use core_types::{
    tonys, EventType, PurchaseState, CANNED_CVC, CANNED_EXP_MONTH, CANNED_EXP_YEAR, CANNED_LAST4,
    CANNED_PAN,
};
use faults::FaultPoint;
use rpc::v1::intent_service_server::IntentService;
use rpc::v1::{
    ApproveSimulatedRequest, ApproveSimulatedResponse, BeginAuthenticationRequest,
    BeginAuthenticationResponse, BeginRegistrationRequest, BeginRegistrationResponse,
    CreatePurchaseRequest, CreatePurchaseResponse, EnsureSimUserRequest, EnsureSimUserResponse,
    FinishAuthenticationRequest, FinishAuthenticationResponse, FinishRegistrationRequest,
    FinishRegistrationResponse, GetCardRequest, GetCardResponse, GetPurchaseRequest,
    ListPurchasesRequest, ListPurchasesResponse, PostReceiptRequest, PostReceiptResponse,
    ProposeCartRequest, ProposeCartResponse, Purchase, PurchaseEvent, PurchaseSummary,
    ReportCheckoutCartRequest, ReportCheckoutCartResponse, SignMandateRequest, SignMandateResponse,
    WatchPurchaseRequest,
};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

#[derive(Clone, Copy, Default)]
pub struct IntentStub;

pub fn purchase(state: PurchaseState, agent_cart_total_cents: Option<i64>) -> Purchase {
    let example = tonys();
    Purchase {
        purchase_id: example.purchase_id.as_str().into(),
        user_id: example.user_id.as_str().into(),
        request_id: example.request_id.as_str().into(),
        arm: rpc::arm_to_i32(core_types::Arm::B),
        state: rpc::state_to_i32(state),
        attempt_no: 1,
        simulated: false,
        agent_cart_total_cents,
    }
}

fn echo_purchase(purchase_id: String, state: PurchaseState) -> Purchase {
    let mut purchase = purchase(state, None);
    if !purchase_id.is_empty() {
        purchase.purchase_id = purchase_id;
    }
    purchase
}

#[tonic::async_trait]
impl IntentService for IntentStub {
    async fn create_purchase(
        &self,
        _request: Request<CreatePurchaseRequest>,
    ) -> Result<Response<CreatePurchaseResponse>, Status> {
        hit(FaultPoint::AfterPurchaseCreated).await?;
        Ok(Response::new(CreatePurchaseResponse {
            purchase: Some(purchase(PurchaseState::Created, None)),
            idempotent_replay: false,
        }))
    }

    async fn propose_cart(
        &self,
        request: Request<ProposeCartRequest>,
    ) -> Result<Response<ProposeCartResponse>, Status> {
        hit(FaultPoint::AfterCartProposed).await?;
        let example = tonys();
        let request = request.into_inner();
        Ok(Response::new(ProposeCartResponse {
            purchase: Some(echo_purchase(
                request.purchase_id,
                PurchaseState::AwaitingSignature,
            )),
            mandate_id: example.mandate_id.as_str().into(),
            canonical_json: String::from_utf8(example.mandate.canonical_json())
                .expect("canonical json is utf-8"),
            mandate_hash_hex: example.mandate.mandate_hash_hex(),
            webauthn_challenge_b64url: example.mandate.webauthn_challenge_b64url(),
            idempotent_replay: false,
        }))
    }

    async fn sign_mandate(
        &self,
        request: Request<SignMandateRequest>,
    ) -> Result<Response<SignMandateResponse>, Status> {
        hit(FaultPoint::AfterMandateSigned).await?;
        let request = request.into_inner();
        Ok(Response::new(SignMandateResponse {
            purchase: Some(echo_purchase(
                request.purchase_id,
                PurchaseState::LockingCart,
            )),
            idempotent_replay: false,
            error_code: String::new(),
        }))
    }

    async fn get_card(
        &self,
        request: Request<GetCardRequest>,
    ) -> Result<Response<GetCardResponse>, Status> {
        // Do not log this response. It carries the canned PAN and CVC.
        let purchase_id = request.into_inner().purchase_id;
        tracing::info!(purchase_id = %purchase_id, "get_card");
        hit(FaultPoint::AfterCardIssued).await?;
        let example = tonys();
        Ok(Response::new(GetCardResponse {
            purchase_id: if purchase_id.is_empty() {
                example.purchase_id.as_str().into()
            } else {
                purchase_id
            },
            card_id: canned_card_id().into(),
            pan: CANNED_PAN.into(),
            exp_month: CANNED_EXP_MONTH,
            exp_year: CANNED_EXP_YEAR,
            cvc: CANNED_CVC.into(),
            last4: CANNED_LAST4.into(),
        }))
    }

    async fn post_receipt(
        &self,
        request: Request<PostReceiptRequest>,
    ) -> Result<Response<PostReceiptResponse>, Status> {
        hit(FaultPoint::AfterReceiptPosted).await?;
        let request = request.into_inner();
        Ok(Response::new(PostReceiptResponse {
            purchase: Some(echo_purchase(
                request.purchase_id,
                PurchaseState::AwaitingReceipt,
            )),
            check_result: "match".into(),
            check_reason: String::new(),
            idempotent_replay: false,
        }))
    }

    async fn get_purchase(
        &self,
        request: Request<GetPurchaseRequest>,
    ) -> Result<Response<Purchase>, Status> {
        let request = request.into_inner();
        Ok(Response::new(echo_purchase(
            request.purchase_id,
            PurchaseState::Created,
        )))
    }

    async fn list_purchases(
        &self,
        request: Request<ListPurchasesRequest>,
    ) -> Result<Response<ListPurchasesResponse>, Status> {
        let _ = request;
        let example = tonys();
        Ok(Response::new(ListPurchasesResponse {
            purchases: vec![PurchaseSummary {
                purchase: Some(purchase(PurchaseState::AwaitingSignature, None)),
                title: "Margherita, L".into(),
                amount_label: "$1.85".into(),
                status_label: "Awaiting approval".into(),
                tone: "a".into(),
                payload_json: "{}".into(),
            }],
        }))
    }

    async fn approve_simulated(
        &self,
        request: Request<ApproveSimulatedRequest>,
    ) -> Result<Response<ApproveSimulatedResponse>, Status> {
        let request = request.into_inner();
        Ok(Response::new(ApproveSimulatedResponse {
            purchase: Some(echo_purchase(
                request.purchase_id,
                PurchaseState::LockingCart,
            )),
            idempotent_replay: false,
            error_code: String::new(),
        }))
    }

    async fn ensure_sim_user(
        &self,
        request: Request<EnsureSimUserRequest>,
    ) -> Result<Response<EnsureSimUserResponse>, Status> {
        let request = request.into_inner();
        let example = tonys();
        Ok(Response::new(EnsureSimUserResponse {
            user_id: if request.user_id.is_empty() {
                example.user_id.as_str().into()
            } else {
                request.user_id
            },
            created: true,
        }))
    }

    type WatchPurchaseStream = ReceiverStream<Result<PurchaseEvent, Status>>;

    async fn watch_purchase(
        &self,
        request: Request<WatchPurchaseRequest>,
    ) -> Result<Response<Self::WatchPurchaseStream>, Status> {
        let request = request.into_inner();
        let example = tonys();
        let purchase_id = if request.purchase_id.is_empty() {
            example.purchase_id.as_str().to_string()
        } else {
            request.purchase_id
        };
        let idem_key = EventType::PurchaseCreated
            .idem_key(&example.purchase_id, 1, None)
            .expect("purchase_created key");
        let event = PurchaseEvent {
            purchase_id,
            seq: 1,
            event_type: EventType::PurchaseCreated.as_str().into(),
            idem_key,
            payload_json: "{}".into(),
            at: "2026-12-13T12:00:00Z".into(),
            state: rpc::state_to_i32(PurchaseState::Created),
        };
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        tokio::spawn(async move {
            let _ = tx.send(Ok(event)).await;
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }

    async fn report_checkout_cart(
        &self,
        request: Request<ReportCheckoutCartRequest>,
    ) -> Result<Response<ReportCheckoutCartResponse>, Status> {
        let request = request.into_inner();
        let total = if request.total_cents == 0 {
            185
        } else {
            request.total_cents
        };
        let mut purchase = echo_purchase(request.purchase_id, PurchaseState::CardIssued);
        purchase.agent_cart_total_cents = Some(total);
        Ok(Response::new(ReportCheckoutCartResponse {
            purchase: Some(purchase),
        }))
    }

    async fn begin_registration(
        &self,
        _request: Request<BeginRegistrationRequest>,
    ) -> Result<Response<BeginRegistrationResponse>, Status> {
        let example = tonys();
        let ceremony = serde_json::json!({
            "stub": true,
            "user": {"id": example.user_id.as_str(), "name": "Demo", "displayName": "Demo"}
        });
        Ok(Response::new(BeginRegistrationResponse {
            user_id: example.user_id.as_str().into(),
            ceremony_json: ceremony.to_string(),
        }))
    }

    async fn finish_registration(
        &self,
        request: Request<FinishRegistrationRequest>,
    ) -> Result<Response<FinishRegistrationResponse>, Status> {
        let request = request.into_inner();
        let example = tonys();
        Ok(Response::new(FinishRegistrationResponse {
            user_id: if request.user_id.is_empty() {
                example.user_id.as_str().into()
            } else {
                request.user_id
            },
            credential_id: "canned-credential".into(),
        }))
    }

    async fn begin_authentication(
        &self,
        request: Request<BeginAuthenticationRequest>,
    ) -> Result<Response<BeginAuthenticationResponse>, Status> {
        let request = request.into_inner();
        let example = tonys();
        let user_id = if request.user_id.is_empty() {
            example.user_id.as_str().to_string()
        } else {
            request.user_id
        };
        let ceremony = serde_json::json!({"stub": true, "user_id": user_id});
        Ok(Response::new(BeginAuthenticationResponse {
            user_id,
            ceremony_json: ceremony.to_string(),
        }))
    }

    async fn finish_authentication(
        &self,
        request: Request<FinishAuthenticationRequest>,
    ) -> Result<Response<FinishAuthenticationResponse>, Status> {
        let request = request.into_inner();
        let example = tonys();
        Ok(Response::new(FinishAuthenticationResponse {
            user_id: if request.user_id.is_empty() {
                example.user_id.as_str().into()
            } else {
                request.user_id
            },
        }))
    }
}
