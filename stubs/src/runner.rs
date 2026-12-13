use crate::hit;
use core_types::tonys;
use faults::FaultPoint;
use rpc::v1::runner_service_server::RunnerService;
use rpc::v1::{
    StartLoadRunRequest, StartLoadRunResponse, StartPurchaseRequest, StartPurchaseResponse,
};
use tonic::{Request, Response, Status};

#[derive(Clone, Copy, Default)]
pub struct RunnerStub;

#[tonic::async_trait]
impl RunnerService for RunnerStub {
    async fn start_purchase(
        &self,
        request: Request<StartPurchaseRequest>,
    ) -> Result<Response<StartPurchaseResponse>, Status> {
        hit(FaultPoint::RunnerBeforeCheckout).await?;
        let request = request.into_inner();
        let example = tonys();
        Ok(Response::new(StartPurchaseResponse {
            purchase_id: if request.purchase_id.is_empty() {
                example.purchase_id.as_str().into()
            } else {
                request.purchase_id
            },
            accepted: true,
        }))
    }

    async fn start_load_run(
        &self,
        request: Request<StartLoadRunRequest>,
    ) -> Result<Response<StartLoadRunResponse>, Status> {
        let request = request.into_inner();
        let example = tonys();
        Ok(Response::new(StartLoadRunResponse {
            run_id: if request.run_id.is_empty() {
                example.run_id.as_str().into()
            } else {
                request.run_id
            },
            accepted: true,
        }))
    }
}
