//! Intent process: passkeys, purchases, and the card broker.

mod auth;
mod cards;
mod charge;
mod decisions;
mod drive;
mod issuer;
mod keys;
mod grpc_api;
mod outcome;
mod purchase;
mod sweep;

use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

use axum::routing::{get, post};
use axum::{Json, Router};
use eventlog::PgEventLog;
use rpc::v1::intent_service_server::IntentServiceServer;
use std::sync::Arc;
use tokio_postgres::NoTls;
use tonic::transport::Endpoint;

use crate::cards::CardBroker;
use crate::charge::ChargeState;
use crate::decisions::GatewayDecisions;
use crate::issuer::LiveIssuer;
use crate::outcome::OutcomeState;
use crate::purchase::{GrpcCartLocker, GrpcRunner, PurchaseService};
use crate::grpc_api::IntentRpc;

#[tokio::main]
async fn main() -> ExitCode {
    if flag("--parse-faults") {
        return faults::parse_faults_and_exit();
    }
    let grpc_addr = parse_addr("GRPC_ADDR", 50051);
    let http_addr = parse_addr("HTTP_ADDR", 8081);
    if flag("--healthcheck") {
        return health_exit(grpc_addr).await;
    }
    if let Err(err) = faults::install_from_env() {
        eprintln!("{err}");
        return ExitCode::from(2);
    }
    let _guard = telemetry::init("intent");
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is required");
        return ExitCode::from(1);
    };
    let auth_config = match auth::AuthConfig::from_env() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("webauthn config: {err}");
            return ExitCode::from(2);
        }
    };
    let purchase_config = match purchase::PurchaseConfig::from_env() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("purchase config: {err}");
            return ExitCode::from(2);
        }
    };
    let issuer = match LiveIssuer::from_env() {
        Ok(issuer) => issuer,
        Err(err) => {
            eprintln!("issuer: {err}");
            return ExitCode::from(2);
        }
    };
    let pool = match PurchaseService::postgres_pool(&database_url) {
        Ok(pool) => pool,
        Err(err) => {
            eprintln!("purchase pool: {err}");
            return ExitCode::from(1);
        }
    };
    if let Err(err) = wait_pool(&pool).await {
        eprintln!("intent database: {err}");
        return ExitCode::from(1);
    }
    let store_http = env_or("STORE_HTTP_URL", "http://127.0.0.1:8084");
    if let Err(err) = keys::sync_tonys_key(&pool, &store_http).await {
        eprintln!("store key: {err}");
        return ExitCode::from(1);
    }
    let store_grpc = env_or("STORE_GRPC_URL", "http://127.0.0.1:50054");
    let runner_grpc = env_or("RUNNER_GRPC_URL", "http://127.0.0.1:50053");
    let locker = match wait_store(&store_grpc).await {
        Ok(locker) => locker,
        Err(err) => {
            eprintln!("store grpc: {err}");
            return ExitCode::from(1);
        }
    };
    let runner = match wait_runner(&runner_grpc).await {
        Ok(runner) => runner,
        Err(err) => {
            eprintln!("runner grpc: {err}");
            return ExitCode::from(1);
        }
    };
    let card_client = match connect_client(&database_url).await {
        Ok(client) => client,
        Err(err) => {
            eprintln!("card database: {err}");
            return ExitCode::from(1);
        }
    };
    let auth = match auth::Auth::new(
        auth_config,
        auth::PostgresAuthStore::new(pool.clone()),
    ) {
        Ok(auth) => auth,
        Err(err) => {
            eprintln!("webauthn: {err}");
            return ExitCode::from(2);
        }
    };
    let kind = issuer.kind();
    let cards = CardBroker::new(issuer.clone(), card_client, kind);
    let live_owner = purchase_config.lease_owner.clone();
    let purchases = PurchaseService::new(
        pool.clone(),
        std::sync::Arc::new(locker),
        std::sync::Arc::new(runner),
        purchase_config,
    );
    let event_log = match PgEventLog::connect(&database_url).await {
        Ok(log) => log,
        Err(err) => {
            eprintln!("eventlog: {err}");
            return ExitCode::from(1);
        }
    };
    let rpc = IntentRpc::new(auth, purchases.clone(), cards.clone());
    let gateway_grpc = env_or("GATEWAY_GRPC_URL", "http://gateway:50052");
    let decisions = match wait_gateway_decisions(&gateway_grpc, pool.clone()).await {
        Ok(decisions) => decisions,
        Err(err) => {
            eprintln!("gateway decisions: {err}; reconciler will see no auths");
            Arc::new(eventlog::NoDecisions) as Arc<dyn eventlog::DecisionSource>
        }
    };
    tokio::spawn(drive::run(
        event_log.clone(),
        live_owner.clone(),
        purchases.clone(),
        cards.clone(),
    ));
    // PurchaseService writes and the runner's callbacks run as `live_owner`, so the
    // sweep must claim under the same owner. A different owner would hold the
    // lease against its own resume and make the runner's ProposeCart return
    // `lease_held`. Other intent processes still exclude this one by owner id.
    tokio::spawn(sweep::run(event_log, live_owner, purchases.clone(), cards, decisions));
    let charge_state = ChargeState { issuer, pool };
    let outcome_state = OutcomeState { purchases };
    match serve(grpc_addr, http_addr, rpc, charge_state, outcome_state).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}

async fn serve(
    grpc_addr: SocketAddr,
    http_addr: SocketAddr,
    rpc: IntentRpc,
    charge_state: ChargeState,
    outcome_state: OutcomeState,
) -> Result<(), String> {
    let (mut reporter, health) = tonic_health::server::health_reporter();
    reporter
        .set_serving::<IntentServiceServer<IntentRpc>>()
        .await;
    let grpc = tonic::transport::Server::builder()
        .add_service(health)
        .add_service(IntentServiceServer::new(rpc))
        .serve(grpc_addr);
    let charge = Router::new()
        .route("/internal/charge", post(charge::charge))
        .with_state(charge_state);
    let outcomes = Router::new()
        .route("/internal/agent_failed", post(outcome::agent_failed))
        .route(
            "/internal/checkout_rejected",
            post(outcome::checkout_rejected),
        )
        .with_state(outcome_state);
    let router = Router::new()
        .route("/health", get(health_http))
        .merge(charge)
        .merge(outcomes);
    let listener = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpListener::bind(http_addr))
        .await
        .map_err(|_| "http bind timed out".to_string())?
        .map_err(|err| err.to_string())?;
    let http = axum::serve(listener, router);
    tracing::info!(%grpc_addr, %http_addr, "intent listening");
    tokio::select! {
        result = grpc => result.map_err(|err| err.to_string())?,
        result = http => result.map_err(|err| err.to_string())?,
        _ = shutdown() => {}
    }
    Ok(())
}

async fn health_http() -> Json<serde_json::Value> {
    Json(serde_json::json!({"status": "ok", "service": "intent"}))
}

async fn wait_pool(pool: &deadpool_postgres::Pool) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match pool.get().await {
            Ok(client) => {
                client
                    .simple_query("SELECT 1")
                    .await
                    .map_err(|err| err.to_string())?;
                return Ok(());
            }
            Err(err) if tokio::time::Instant::now() < deadline => {
                tracing::warn!(error = %err, "waiting for postgres");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(err) => return Err(err.to_string()),
        }
    }
}

async fn wait_store(url: &str) -> Result<GrpcCartLocker, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match GrpcCartLocker::connect(url).await {
            Ok(locker) => return Ok(locker),
            Err(err) if tokio::time::Instant::now() < deadline => {
                tracing::warn!(error = %err, "waiting for store");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(err) => return Err(err.to_string()),
        }
    }
}

async fn wait_runner(url: &str) -> Result<GrpcRunner, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match GrpcRunner::connect(url).await {
            Ok(runner) => return Ok(runner),
            Err(err) if tokio::time::Instant::now() < deadline => {
                tracing::warn!(error = %err, "waiting for runner");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(err) => return Err(err.to_string()),
        }
    }
}

async fn wait_gateway_decisions(
    url: &str,
    pool: deadpool_postgres::Pool,
) -> Result<Arc<dyn eventlog::DecisionSource>, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        match GatewayDecisions::connect(url, pool.clone()).await {
            Ok(decisions) => {
                return Ok(Arc::new(decisions) as Arc<dyn eventlog::DecisionSource>);
            }
            Err(err) if tokio::time::Instant::now() < deadline => {
                tracing::warn!(error = %err, "waiting for gateway decisions");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(err) => return Err(err),
        }
    }
}

async fn connect_client(url: &str) -> Result<tokio_postgres::Client, String> {
    let (client, connection) = tokio_postgres::connect(url, NoTls)
        .await
        .map_err(|err| err.to_string())?;
    tokio::spawn(async move {
        if let Err(err) = connection.await {
            tracing::error!(error = %err, "postgres connection closed");
        }
    });
    Ok(client)
}

fn flag(name: &str) -> bool {
    std::env::args().any(|arg| arg == name)
}

fn env_or(name: &str, default: &str) -> String {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => value,
        _ => default.to_string(),
    }
}

fn parse_addr(name: &str, port: u16) -> SocketAddr {
    match std::env::var(name) {
        Ok(raw) => raw
            .parse()
            .unwrap_or_else(|_| panic!("{name} is not a socket address")),
        Err(_) => SocketAddr::from(([0, 0, 0, 0], port)),
    }
}

async fn health_exit(addr: SocketAddr) -> ExitCode {
    match check_grpc(addr).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("grpc health: {err}");
            ExitCode::from(1)
        }
    }
}

async fn check_grpc(addr: SocketAddr) -> Result<(), String> {
    let endpoint = Endpoint::from_shared(format!("http://{addr}")).map_err(|err| err.to_string())?;
    let channel = tokio::time::timeout(Duration::from_secs(2), endpoint.connect())
        .await
        .map_err(|_| "grpc health timed out".to_string())?
        .map_err(|err| err.to_string())?;
    let mut client = tonic_health::pb::health_client::HealthClient::new(channel);
    let response = client
        .check(tonic_health::pb::HealthCheckRequest {
            service: String::new(),
        })
        .await
        .map_err(|err| err.to_string())?;
    let status = response.into_inner().status;
    let serving = tonic_health::pb::health_check_response::ServingStatus::Serving as i32;
    if status == serving {
        Ok(())
    } else {
        Err(format!("grpc health status {status}"))
    }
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
