//! Intent gRPC. Auth checks a mandate assertion before the purchase machine signs it.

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

use crate::auth::{self, Auth};
use crate::cards::CardBroker;
use crate::issuer::LiveIssuer;
use crate::purchase::{self, PurchaseService};
use core_types::PurchaseState;

#[derive(Clone)]
pub struct IntentRpc {
    auth: Auth<auth::PostgresAuthStore>,
    purchases: PurchaseService,
    cards: CardBroker<LiveIssuer>,
}

impl IntentRpc {
    pub fn new(
        auth: Auth<auth::PostgresAuthStore>,
        purchases: PurchaseService,
        cards: CardBroker<LiveIssuer>,
    ) -> Self {
        Self {
            auth,
            purchases,
            cards,
        }
    }
}

#[tonic::async_trait]
impl IntentService for IntentRpc {
    async fn create_purchase(
        &self,
        request: Request<CreatePurchaseRequest>,
    ) -> Result<Response<CreatePurchaseResponse>, Status> {
        let input = purchase::parse_create(request.get_ref()).map_err(|err| err.to_status())?;
        let result = self
            .purchases
            .create_purchase(input)
            .await
            .map_err(|err| err.to_status())?;
        Ok(Response::new(purchase::create_response(&result)))
    }

    async fn propose_cart(
        &self,
        request: Request<ProposeCartRequest>,
    ) -> Result<Response<ProposeCartResponse>, Status> {
        let input = purchase::parse_propose(request.get_ref()).map_err(|err| err.to_status())?;
        let result = self
            .purchases
            .propose_cart(input)
            .await
            .map_err(|err| err.to_status())?;
        Ok(Response::new(purchase::propose_response(&result)))
    }

    async fn sign_mandate(
        &self,
        request: Request<SignMandateRequest>,
    ) -> Result<Response<SignMandateResponse>, Status> {
        let mut input = purchase::parse_sign(request.get_ref()).map_err(|err| err.to_status())?;
        let current = self
            .purchases
            .get_purchase(&input.purchase_id)
            .await
            .map_err(|err| err.to_status())?;
        if current.state == PurchaseState::AwaitingSignature {
            let challenge = self
                .purchases
                .mandate_challenge(&input.purchase_id)
                .await
                .map_err(|err| err.to_status())?;
            self.auth
                .verify_mandate_assertion(
                    current.user_id.as_str(),
                    auth::Assertion {
                        credential_id: &input.assertion.credential_id,
                        authenticator_data: &input.assertion.authenticator_data,
                        client_data_json: &input.assertion.client_data_json,
                        signature: &input.assertion.signature,
                    },
                    &challenge,
                )
                .await
                .map_err(auth_status)?;
            input.passkey_verified = true;
        }
        let result = self
            .purchases
            .sign_mandate(input)
            .await
            .map_err(|err| err.to_status())?;
        Ok(Response::new(purchase::sign_response(&result)))
    }

    async fn approve_simulated(
        &self,
        request: Request<ApproveSimulatedRequest>,
    ) -> Result<Response<ApproveSimulatedResponse>, Status> {
        let request = request.into_inner();
        let purchase_id = purchase::parse_purchase_id(&request.purchase_id)
            .map_err(|err| err.to_status())?;
        let signed_cart_id = core_types::SignedCartId::parse(&request.signed_cart_id)
            .map_err(|_| Status::invalid_argument("signed_cart_id"))?;
        let mandate_id = core_types::MandateId::parse(&request.mandate_id)
            .map_err(|_| Status::invalid_argument("mandate_id"))?;
        let result = self
            .purchases
            .approve_simulated(&purchase_id, &signed_cart_id, &mandate_id)
            .await
            .map_err(|err| err.to_status())?;
        let signed = purchase::sign_response(&result);
        Ok(Response::new(ApproveSimulatedResponse {
            purchase: signed.purchase,
            idempotent_replay: signed.idempotent_replay,
            error_code: signed.error_code,
        }))
    }

    async fn list_purchases(
        &self,
        request: Request<ListPurchasesRequest>,
    ) -> Result<Response<ListPurchasesResponse>, Status> {
        let request = request.into_inner();
        let user_id = core_types::UserId::parse(&request.user_id)
            .map_err(|_| Status::invalid_argument("user_id"))?;
        let limit = if request.limit == 0 { 40 } else { request.limit };
        let rows = self
            .purchases
            .list_purchases(&user_id, limit)
            .await
            .map_err(|err| err.to_status())?;
        Ok(Response::new(ListPurchasesResponse {
            purchases: rows
                .into_iter()
                .map(|row| PurchaseSummary {
                    purchase: Some(purchase::purchase_message(&row.purchase)),
                    title: row.title,
                    amount_label: row.amount_label,
                    status_label: row.status_label,
                    tone: row.tone,
                    payload_json: row.payload_json,
                })
                .collect(),
        }))
    }

    async fn ensure_sim_user(
        &self,
        request: Request<EnsureSimUserRequest>,
    ) -> Result<Response<EnsureSimUserResponse>, Status> {
        let request = request.into_inner();
        let user_id = core_types::UserId::parse(&request.user_id)
            .map_err(|_| Status::invalid_argument("user_id"))?;
        let created = self
            .purchases
            .ensure_sim_user(&user_id, &request.display_name)
            .await
            .map_err(|err| err.to_status())?;
        Ok(Response::new(EnsureSimUserResponse {
            user_id: user_id.as_str().to_string(),
            created,
        }))
    }

    async fn get_card(
        &self,
        request: Request<GetCardRequest>,
    ) -> Result<Response<GetCardResponse>, Status> {
        let id = purchase::parse_purchase_id(&request.get_ref().purchase_id)
            .map_err(|err| err.to_status())?;
        let card = self.cards.get_card(&id).await.map_err(|err| err.grpc_status())?;
        Ok(Response::new(card.into_proto()))
    }

    async fn post_receipt(
        &self,
        request: Request<PostReceiptRequest>,
    ) -> Result<Response<PostReceiptResponse>, Status> {
        let input = purchase::parse_receipt(request.get_ref()).map_err(|err| err.to_status())?;
        let result = self
            .purchases
            .post_receipt(input)
            .await
            .map_err(|err| err.to_status())?;
        Ok(Response::new(purchase::receipt_response(&result)))
    }

    async fn get_purchase(
        &self,
        request: Request<GetPurchaseRequest>,
    ) -> Result<Response<Purchase>, Status> {
        let id = purchase::parse_purchase_id(&request.get_ref().purchase_id)
            .map_err(|err| err.to_status())?;
        let row = self
            .purchases
            .get_purchase(&id)
            .await
            .map_err(|err| err.to_status())?;
        Ok(Response::new(purchase::purchase_message(&row)))
    }

    type WatchPurchaseStream = ReceiverStream<Result<PurchaseEvent, Status>>;

    async fn watch_purchase(
        &self,
        request: Request<WatchPurchaseRequest>,
    ) -> Result<Response<Self::WatchPurchaseStream>, Status> {
        let request = request.into_inner();
        let id = purchase::parse_purchase_id(&request.purchase_id).map_err(|err| err.to_status())?;
        let mut incoming = self
            .purchases
            .watch(id, request.after_seq)
            .await
            .map_err(|err| err.to_status())?;
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        tokio::spawn(async move {
            while let Some(item) = incoming.recv().await {
                let message = match item {
                    Ok(event) => Ok(purchase::event_message(&event)),
                    Err(err) => Err(err.to_status()),
                };
                if tx.send(message).await.is_err() {
                    break;
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }

    async fn report_checkout_cart(
        &self,
        request: Request<ReportCheckoutCartRequest>,
    ) -> Result<Response<ReportCheckoutCartResponse>, Status> {
        let input = purchase::parse_checkout(request.get_ref()).map_err(|err| err.to_status())?;
        let row = self
            .purchases
            .report_checkout_cart(input)
            .await
            .map_err(|err| err.to_status())?;
        Ok(Response::new(purchase::checkout_response(&row)))
    }

    async fn begin_registration(
        &self,
        request: Request<BeginRegistrationRequest>,
    ) -> Result<Response<BeginRegistrationResponse>, Status> {
        let started = self
            .auth
            .begin_registration(&request.get_ref().display_name)
            .await
            .map_err(auth_status)?;
        Ok(Response::new(BeginRegistrationResponse {
            user_id: started.user_id.as_str().to_string(),
            ceremony_json: started.ceremony_json,
        }))
    }

    async fn finish_registration(
        &self,
        request: Request<FinishRegistrationRequest>,
    ) -> Result<Response<FinishRegistrationResponse>, Status> {
        let request = request.into_inner();
        let registered = self
            .auth
            .finish_registration(&request.user_id, &request.credential_json)
            .await
            .map_err(auth_status)?;
        Ok(Response::new(FinishRegistrationResponse {
            user_id: registered.user_id.as_str().to_string(),
            credential_id: registered.credential_id,
        }))
    }

    async fn begin_authentication(
        &self,
        request: Request<BeginAuthenticationRequest>,
    ) -> Result<Response<BeginAuthenticationResponse>, Status> {
        let started = self
            .auth
            .begin_authentication(&request.get_ref().user_id)
            .await
            .map_err(auth_status)?;
        Ok(Response::new(BeginAuthenticationResponse {
            user_id: started.user_id.as_str().to_string(),
            ceremony_json: started.ceremony_json,
        }))
    }

    async fn finish_authentication(
        &self,
        request: Request<FinishAuthenticationRequest>,
    ) -> Result<Response<FinishAuthenticationResponse>, Status> {
        let request = request.into_inner();
        let user_id = self
            .auth
            .finish_authentication(&request.user_id, &request.credential_json)
            .await
            .map_err(auth_status)?;
        Ok(Response::new(FinishAuthenticationResponse {
            user_id: user_id.as_str().to_string(),
        }))
    }
}

fn auth_status(err: auth::AuthError) -> Status {
    match auth::grpc_status(&err) {
        "invalid_argument" => Status::invalid_argument(err.to_string()),
        "not_found" => Status::not_found(err.to_string()),
        "unauthenticated" => Status::unauthenticated(err.to_string()),
        "already_exists" => Status::already_exists(err.to_string()),
        "unavailable" => Status::unavailable(err.to_string()),
        _ => Status::internal(err.to_string()),
    }
}
