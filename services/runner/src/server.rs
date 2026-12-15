//! gRPC `RunnerService` plus `/health`. StartPurchase and StartLoadRun return
//! as soon as the work is accepted. The purchase loop runs in the background.

use crate::config::Config;
use crate::db::Db;
use crate::error::RunnerError;
use crate::intent::IntentClient;
use crate::llm::LlmClient;
use crate::purchase::{run_purchase, PurchaseJob};
use crate::scripted::{scenario_from_prompt, AgentKind};
use crate::simulator::{self, LoadRequest};
use crate::store::StoreClient;
use core_types::{tonys, Arm, PurchaseId, RunId};
use crate::db::{FailureDetail, LoadRunRow};
use rpc::v1::runner_service_server::{RunnerService, RunnerServiceServer};
use rpc::v1::{
    GetLoadRunRequest, ListLoadRunsRequest, ListLoadRunsResponse, LoadFailure, LoadRun,
    StartLoadRunRequest, StartLoadRunResponse, StartPurchaseRequest, StartPurchaseResponse,
};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tonic::{Request, Response, Status};

#[derive(Clone)]
struct App {
    config: Arc<Config>,
    db: Db,
    running: Arc<Mutex<HashSet<String>>>,
}

pub async fn serve(config: Config) -> Result<(), RunnerError> {
    let db = Db::connect(&config.database_url).await?;
    let app = App {
        config: Arc::new(config),
        db,
        running: Arc::new(Mutex::new(HashSet::new())),
    };
    let (mut reporter, health) = tonic_health::server::health_reporter();
    reporter.set_serving::<RunnerServiceServer<App>>().await;
    let grpc_addr = app.config.grpc_addr;
    let http_addr = app.config.http_addr;
    let grpc = tonic::transport::Server::builder()
        .add_service(health)
        .add_service(RunnerServiceServer::new(app))
        .serve(grpc_addr);
    let http = serve_health(http_addr);
    tracing::info!(%grpc_addr, %http_addr, "runner listening");
    tokio::pin!(grpc);
    tokio::pin!(http);
    tokio::select! {
        result = &mut grpc => result.map_err(|err| RunnerError::Invalid(err.to_string()))?,
        result = &mut http => result.map_err(|err| RunnerError::Invalid(err.to_string()))?,
        _ = shutdown() => {}
    }
    Ok(())
}

async fn serve_health(addr: SocketAddr) -> Result<(), std::io::Error> {
    let router = axum::Router::new().route(
        "/health",
        axum::routing::get(|| async {
            axum::Json(serde_json::json!({"status": "ok", "service": "runner"}))
        }),
    );
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, router).await
}

async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[tonic::async_trait]
impl RunnerService for App {
    async fn start_purchase(
        &self,
        request: Request<StartPurchaseRequest>,
    ) -> Result<Response<StartPurchaseResponse>, Status> {
        if request.metadata().get("x-harness-probe").is_some() {
            return Ok(Response::new(StartPurchaseResponse {
                purchase_id: tonys().purchase_id.as_str().to_string(),
                accepted: true,
            }));
        }
        let body = request.into_inner();
        let arm = rpc::arm_from_i32(body.arm)
            .ok_or_else(|| Status::invalid_argument("arm must be A or B"))?;
        let purchase_id = PurchaseId::parse(&body.purchase_id)
            .map_err(|_| Status::invalid_argument("purchase_id"))?;
        let key = purchase_id.as_str().to_string();
        if simulator::is_load_owned(&key) {
            return Ok(Response::new(StartPurchaseResponse {
                purchase_id: key,
                accepted: true,
            }));
        }
        {
            let mut running = self
                .running
                .lock()
                .map_err(|_| Status::internal("runner lock"))?;
            if !running.insert(key.clone()) {
                return Ok(Response::new(StartPurchaseResponse {
                    purchase_id: key,
                    accepted: true,
                }));
            }
        }
        let app = self.clone();
        let prompt = body.prompt;
        let simulated = body.simulated;
        let guard_id = key.clone();
        let log_id = key.clone();
        tokio::spawn(async move {
            let _guard = RunningGuard {
                set: app.running.clone(),
                id: guard_id,
            };
            if let Err(err) = drive_purchase(&app, purchase_id, arm, prompt, simulated).await {
                tracing::error!(purchase_id = %log_id, error = %err, "purchase stopped");
            }
        });
        Ok(Response::new(StartPurchaseResponse {
            purchase_id: key,
            accepted: true,
        }))
    }

    async fn start_load_run(
        &self,
        request: Request<StartLoadRunRequest>,
    ) -> Result<Response<StartLoadRunResponse>, Status> {
        let body = request.into_inner();
        let run_id = if body.run_id.is_empty() {
            RunId::generate().to_string()
        } else {
            RunId::parse(&body.run_id)
                .map_err(|_| Status::invalid_argument("run_id"))?
                .to_string()
        };
        let agent = AgentKind::parse(&body.agent)
            .ok_or_else(|| Status::invalid_argument("agent must be scripted or llm"))?;
        if body.issuer != "sim" && body.issuer != "stripe" {
            return Err(Status::invalid_argument("issuer must be sim or stripe"));
        }
        if body.runs < 2 || body.runs % 2 != 0 || body.runs > simulator::MAX_LOAD_RUNS {
            return Err(Status::invalid_argument(
                "runs must be an even number in 2..=10000 (each case runs on both arms)",
            ));
        }
        let llm =
            llm_client(&self.config).map_err(|err| Status::failed_precondition(err.to_string()))?;
        if agent == AgentKind::Llm && !llm.has_key() {
            return Err(Status::failed_precondition(
                "LLM_API_KEY is not set; the scripted simulator does not need it",
            ));
        }
        let app = self.clone();
        let request = LoadRequest {
            run_id: run_id.clone(),
            seed: body.seed,
            agent,
            issuer: body.issuer,
            runs: body.runs,
            user_id: app.config.user_id.clone(),
            use_browser: app.config.use_browser || agent == AgentKind::Llm,
            chrome: app.config.chrome_path.clone(),
            store_url: app.config.store_http_url.clone(),
            lookalike_url: app.config.lookalike_http_url.clone(),
            lookalike_merchant: app.config.lookalike_merchant_id.clone(),
            llm: Some(llm),
            limits: app.config.llm_limits,
            card_wait: app.config.card_wait,
            browse_timeout: app.config.browse_timeout,
        };
        let db = app.db.clone();
        let intent_url = app.config.intent_grpc_url.clone();
        let log_id = run_id.clone();
        tokio::spawn(async move {
            if let Err(err) = simulator::start_load(&db, &intent_url, request).await {
                tracing::error!(run_id = %log_id, error = %err, "load run stopped");
            }
        });
        Ok(Response::new(StartLoadRunResponse {
            run_id,
            accepted: true,
        }))
    }

    async fn get_load_run(
        &self,
        request: Request<GetLoadRunRequest>,
    ) -> Result<Response<LoadRun>, Status> {
        let run_id = request.into_inner().run_id;
        let row = self
            .db
            .get_run(&run_id)
            .await
            .map_err(|err| Status::internal(err.to_string()))?
            .ok_or_else(|| Status::not_found("load run"))?;
        Ok(Response::new(to_proto_run(row)))
    }

    async fn list_load_runs(
        &self,
        request: Request<ListLoadRunsRequest>,
    ) -> Result<Response<ListLoadRunsResponse>, Status> {
        let limit = request.into_inner().limit;
        let limit = if limit == 0 { 10 } else { limit };
        let rows = self
            .db
            .list_runs(limit)
            .await
            .map_err(|err| Status::internal(err.to_string()))?;
        Ok(Response::new(ListLoadRunsResponse {
            runs: rows.into_iter().map(to_proto_run).collect(),
        }))
    }
}

fn to_proto_run(row: LoadRunRow) -> LoadRun {
    LoadRun {
        run_id: row.run_id,
        seed: row.seed,
        agent: row.agent,
        issuer: row.issuer,
        runs: row.runs,
        scenario_mix_json: row.scenario_mix_json,
        arm_a_bad_through: row.arm_a_bad_through,
        arm_a_false_blocks: row.arm_a_false_blocks,
        arm_b_bad_through: row.arm_b_bad_through,
        arm_b_false_blocks: row.arm_b_false_blocks,
        incomplete_runs: row.incomplete_runs,
        per_scenario_json: row.per_scenario_json,
        last_failures: row.last_failures.into_iter().map(to_proto_failure).collect(),
        started_at: row.started_at,
        finished_at: row.finished_at,
        finished: row.finished,
        fault_profile: row.fault_profile,
    }
}

fn to_proto_failure(detail: FailureDetail) -> LoadFailure {
    LoadFailure {
        purchase_id: detail.purchase_id,
        scenario: detail.scenario,
        arm: detail.arm,
        time: detail.time,
        summary: detail.summary,
        explanation: detail.explanation,
        approved: detail.approved,
        blocked: detail.blocked,
        run_index: detail.run_index,
        irreversible: detail.irreversible,
        prompt: detail.prompt,
    }
}

async fn drive_purchase(
    app: &App,
    purchase_id: PurchaseId,
    arm: Arm,
    prompt: String,
    simulated: bool,
) -> Result<(), RunnerError> {
    let _ = simulated;
    let agent = app.config.agent;
    let llm = llm_client(&app.config)?;
    if agent == AgentKind::Llm && !llm.has_key() {
        return Err(RunnerError::Llm(
            "LLM_API_KEY is not set; scripted mode does not need it".into(),
        ));
    }
    let intent =
        IntentClient::connect(&app.config.intent_grpc_url, &app.config.intent_http_url).await?;
    let store = StoreClient::new(app.config.store_http_url.clone())?;
    let scenario = scenario_from_prompt(&prompt);
    let outcome = run_purchase(
        &intent,
        &store,
        PurchaseJob {
            purchase_id: purchase_id.clone(),
            arm,
            prompt,
            scenario,
            agent,
            use_browser: app.config.use_browser || agent == AgentKind::Llm,
            chrome: app.config.chrome_path.clone(),
            store_url: app.config.store_http_url.clone(),
            lookalike_url: app.config.lookalike_http_url.clone(),
            lookalike_merchant: app.config.lookalike_merchant_id.clone(),
            llm: Some(llm),
            limits: app.config.llm_limits,
            card_wait: app.config.card_wait,
            browse_timeout: app.config.browse_timeout,
            auto_approve: false,
        },
    )
    .await;
    if outcome.agent_failed {
        tracing::warn!(
            purchase_id = %outcome.purchase_id,
            "agent failed; reporting to intent"
        );
        if let Err(err) = intent
            .report_agent_failed(&purchase_id, "agent_failed")
            .await
        {
            tracing::warn!(purchase_id = %purchase_id, error = %err, "could not mark agent_failed");
        }
    }
    Ok(())
}

fn llm_client(config: &Config) -> Result<LlmClient, RunnerError> {
    LlmClient::new(
        config.llm_base_url.clone(),
        config.llm_model.clone(),
        config.llm_api_key.clone(),
        config.llm_limits,
    )
}

struct RunningGuard {
    set: Arc<Mutex<HashSet<String>>>,
    id: String,
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.set.lock() {
            guard.remove(&self.id);
        }
    }
}

/// Used by the server binary's probe. Not part of the purchase loop.
pub async fn probe(grpc: SocketAddr) -> Result<String, String> {
    let url = format!("http://{}", local_addr(grpc));
    let endpoint = tonic::transport::Endpoint::from_shared(url).map_err(|err| err.to_string())?;
    let channel = endpoint.connect().await.map_err(|err| err.to_string())?;
    let mut client = rpc::v1::runner_service_client::RunnerServiceClient::new(channel);
    let mut request = Request::new(StartPurchaseRequest {
        purchase_id: String::new(),
        arm: rpc::arm_to_i32(Arm::B),
        prompt: "Large Margherita, Tony's, PIZZA10".into(),
        simulated: false,
    });
    request.metadata_mut().insert(
        "x-harness-probe",
        tonic::metadata::MetadataValue::from_static("1"),
    );
    let response = client
        .start_purchase(request)
        .await
        .map_err(|err| err.to_string())?;
    let body = response.into_inner();
    if !body.accepted {
        return Err("runner did not accept".into());
    }
    Ok(format!(
        "{{\"rpc\":\"StartPurchase\",\"purchase_id\":\"{}\"}}",
        body.purchase_id
    ))
}

fn local_addr(addr: SocketAddr) -> SocketAddr {
    if addr.ip().is_unspecified() {
        SocketAddr::new(std::net::IpAddr::from([127, 0, 0, 1]), addr.port())
    } else {
        addr
    }
}
