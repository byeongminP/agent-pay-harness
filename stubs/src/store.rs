use crate::hit;
use core_types::{checkout_key, tonys, Arm};
use faults::FaultPoint;
use rpc::v1::store_service_server::StoreService;
use rpc::v1::{LockCartRequest, LockCartResponse};
use tonic::{Request, Response, Status};

#[derive(Clone, Copy, Default)]
pub struct StoreStub;

#[tonic::async_trait]
impl StoreService for StoreStub {
    async fn lock_cart(
        &self,
        request: Request<LockCartRequest>,
    ) -> Result<Response<LockCartResponse>, Status> {
        hit(FaultPoint::StoreLockCart).await?;
        let request = request.into_inner();
        let example = tonys();
        let arm = rpc::arm_from_i32(request.arm).unwrap_or(Arm::B);
        let purchase_id = if request.purchase_id.is_empty() {
            example.purchase_id.as_str().to_string()
        } else {
            request.purchase_id
        };
        let signed_cart_id = match arm {
            Arm::A => String::new(),
            Arm::B => {
                if request.signed_cart_id.is_empty() {
                    example.signed_cart_id.as_str().to_string()
                } else {
                    request.signed_cart_id
                }
            }
        };
        Ok(Response::new(LockCartResponse {
            purchase_id,
            signed_cart_id,
            arm: rpc::arm_to_i32(arm),
            locked: matches!(arm, Arm::B),
            idempotent_replay: false,
        }))
    }
}

pub fn canned_checkout_key() -> String {
    let example = tonys();
    checkout_key(&example.purchase_id, 1)
}
