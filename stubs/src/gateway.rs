use crate::hit;
use core_types::{canned_card_id, tonys, Arm, CANNED_AUTHORIZATION_ID};
use faults::FaultPoint;
use rpc::v1::gateway_service_server::GatewayService;
use rpc::v1::{
    AuthorizationRecord, GetAuthorizationRequest, ListAuthorizationsRequest,
    ListAuthorizationsResponse,
};
use tonic::{Request, Response, Status};

#[derive(Clone, Copy, Default)]
pub struct GatewayStub;

pub fn canned_authorization() -> AuthorizationRecord {
    let example = tonys();
    AuthorizationRecord {
        authorization_id: CANNED_AUTHORIZATION_ID.into(),
        card_id: canned_card_id().into(),
        purchase_id: example.purchase_id.as_str().into(),
        arm: rpc::arm_to_i32(Arm::B),
        amount_cents: 185,
        merchant: core_types::TONYS_PIZZA.into(),
        approved: false,
        reason: "canned_stub".into(),
        decide_ms: 0,
        deadline_hit: false,
        final_status: None,
    }
}

#[tonic::async_trait]
impl GatewayService for GatewayStub {
    async fn list_authorizations(
        &self,
        request: Request<ListAuthorizationsRequest>,
    ) -> Result<Response<ListAuthorizationsResponse>, Status> {
        hit(FaultPoint::GatewayDbQuery).await?;
        let mut record = canned_authorization();
        let purchase_id = request.into_inner().purchase_id;
        if !purchase_id.is_empty() {
            record.purchase_id = purchase_id;
        }
        Ok(Response::new(ListAuthorizationsResponse {
            authorizations: vec![record],
        }))
    }

    async fn get_authorization(
        &self,
        request: Request<GetAuthorizationRequest>,
    ) -> Result<Response<AuthorizationRecord>, Status> {
        hit(FaultPoint::GatewayDbQuery).await?;
        let mut record = canned_authorization();
        let authorization_id = request.into_inner().authorization_id;
        if !authorization_id.is_empty() {
            record.authorization_id = authorization_id;
        }
        Ok(Response::new(record))
    }
}
