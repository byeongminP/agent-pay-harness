use crate::hit;
use core_types::tonys;
use faults::FaultPoint;
use rpc::v1::runner_service_server::RunnerService;
use rpc::v1::{
    GetLoadRunRequest, ListLoadRunsRequest, ListLoadRunsResponse, LoadRun, StartLoadRunRequest,
    StartLoadRunResponse, StartPurchaseRequest, StartPurchaseResponse,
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

    async fn get_load_run(
        &self,
        request: Request<GetLoadRunRequest>,
    ) -> Result<Response<LoadRun>, Status> {
        let request = request.into_inner();
        let example = tonys();
        Ok(Response::new(LoadRun {
            run_id: if request.run_id.is_empty() {
                example.run_id.as_str().into()
            } else {
                request.run_id
            },
            seed: 1,
            agent: "scripted".into(),
            issuer: "sim".into(),
            runs: 10_000,
            scenario_mix_json: "{}".into(),
            arm_a_bad_through: 660,
            arm_a_false_blocks: 0,
            arm_b_bad_through: 0,
            arm_b_false_blocks: 5,
            per_scenario_json: "[]".into(),
            last_failures: vec![],
            started_at: "2026-12-13T12:00:00Z".into(),
            finished_at: "2026-12-13T12:05:00Z".into(),
            finished: true,
            fault_profile: String::new(),
        }))
    }

    async fn list_load_runs(
        &self,
        request: Request<ListLoadRunsRequest>,
    ) -> Result<Response<ListLoadRunsResponse>, Status> {
        let _ = request;
        let run = self
            .get_load_run(Request::new(GetLoadRunRequest {
                run_id: String::new(),
            }))
            .await?
            .into_inner();
        Ok(Response::new(ListLoadRunsResponse { runs: vec![run] }))
    }
}
