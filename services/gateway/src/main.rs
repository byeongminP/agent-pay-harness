#![forbid(unsafe_code)]

mod db;
mod decide_adapter;
mod grpc_api;
mod inbox;
mod realtime;
mod respond;
mod stripe;

use crate::db::PgPool;
use crate::grpc_api::GatewayRpc;
use eventlog::PgInbox;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use rpc::v1::gateway_service_client::GatewayServiceClient;
use rpc::v1::gateway_service_server::GatewayServiceServer;
use rpc::v1::ListAuthorizationsRequest;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tonic::transport::Endpoint;

struct App {
    db: PgPool,
    inbox: PgInbox,
    secret: Option<String>,
    signature_tolerance: std::time::Duration,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--parse-faults") {
        return faults::parse_faults_and_exit();
    }
    let addrs = addrs();
    if grpc_api::wants_client(&args) {
        let _guard = telemetry::init("gateway");
        return match grpc_api::fetch_json(addrs.grpc, &args).await {
            Ok(body) => {
                println!("{body}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("{err}");
                ExitCode::from(1)
            }
        };
    }
    if args.iter().any(|arg| arg == "--healthcheck") {
        return health_exit(addrs.grpc).await;
    }
    if args.iter().any(|arg| arg == "--probe") {
        return probe_exit(addrs).await;
    }
    if let Err(err) = faults::install_from_env() {
        eprintln!("{err}");
        return ExitCode::from(2);
    }
    let _guard = telemetry::init("gateway");
    let secret = webhook_secret();
    if secret.is_none() {
        tracing::warn!("STRIPE_WEBHOOK_SECRET is empty; webhook signatures are not checked");
    } else {
        tracing::info!("stripe webhook signatures enabled");
    }
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is required");
        return ExitCode::from(1);
    };
    let tolerance = match signature_tolerance() {
        Ok(tolerance) => tolerance,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(2);
        }
    };
    let db = PgPool::new(database_url.clone());
    if let Err(err) = db.wait_ready().await {
        eprintln!("gateway database: {err}");
        return ExitCode::from(1);
    }
    let inbox = match PgInbox::connect(&database_url).await {
        Ok(inbox) => inbox,
        Err(err) => {
            eprintln!("gateway inbox: {err}");
            return ExitCode::from(1);
        }
    };
    let app = Arc::new(App {
        db: db.clone(),
        inbox,
        secret,
        signature_tolerance: tolerance,
    });
    match serve(addrs, app, db).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}

async fn serve(addrs: Addrs, app: Arc<App>, db: PgPool) -> Result<(), String> {
    let rpc = GatewayRpc::new(db);
    let (mut reporter, health) = tonic_health::server::health_reporter();
    reporter
        .set_serving::<GatewayServiceServer<GatewayRpc>>()
        .await;
    let grpc = tonic::transport::Server::builder()
        .add_service(health)
        .add_service(GatewayServiceServer::new(rpc))
        .serve(addrs.grpc);
    let router = Router::new()
        .route("/health", get(health_http))
        .route("/stripe/realtime-authorization", post(realtime))
        .route("/stripe/webhook", post(webhook))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .with_state(app);
    let listener = tokio::net::TcpListener::bind(addrs.http)
        .await
        .map_err(|err| err.to_string())?;
    let http = axum::serve(listener, router);
    eprintln!("gateway grpc {} http {}", addrs.grpc, addrs.http);
    tokio::select! {
        result = grpc => result.map_err(|err| err.to_string())?,
        result = http => result.map_err(|err| err.to_string())?,
        _ = shutdown() => {}
    }
    Ok(())
}

async fn health_http() -> Json<serde_json::Value> {
    Json(serde_json::json!({"status": "ok", "service": "gateway"}))
}

async fn realtime(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    realtime::handle(
        &app.db,
        app.secret.as_deref(),
        app.signature_tolerance,
        &body,
        signature(&headers),
    )
        .await
        .into_response()
}

async fn webhook(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    inbox::handle(
        &app.inbox,
        app.secret.as_deref(),
        app.signature_tolerance,
        &body,
        signature(&headers),
    )
        .await
        .into_response()
}

fn signature(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("stripe-signature")
        .and_then(|value| value.to_str().ok())
}

fn signature_tolerance() -> Result<std::time::Duration, String> {
    let Ok(raw) = std::env::var("STRIPE_SIGNATURE_TOLERANCE_SECS") else {
        return Ok(crate::stripe::SIGNATURE_TOLERANCE);
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(crate::stripe::SIGNATURE_TOLERANCE);
    }
    let secs: u64 = raw
        .parse()
        .map_err(|_| "STRIPE_SIGNATURE_TOLERANCE_SECS is not a u64".to_string())?;
    Ok(std::time::Duration::from_secs(secs))
}

fn webhook_secret() -> Option<String> {
    let Ok(value) = std::env::var("STRIPE_WEBHOOK_SECRET") else {
        return None;
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

struct Addrs {
    grpc: SocketAddr,
    http: SocketAddr,
}

fn addrs() -> Addrs {
    Addrs {
        grpc: parse_addr("GRPC_ADDR", 50052),
        http: parse_addr("HTTP_ADDR", 8082),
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

async fn health_exit(addr: SocketAddr) -> ExitCode {
    match check_grpc_health(addr).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("grpc health: {err}");
            ExitCode::from(1)
        }
    }
}

async fn probe_exit(addrs: Addrs) -> ExitCode {
    if let Err(err) = check_grpc_health(addrs.grpc).await {
        eprintln!("grpc health: {err}");
        return ExitCode::from(1);
    }
    if let Err(err) = check_http_health(addrs.http).await {
        eprintln!("http health: {err}");
        return ExitCode::from(1);
    }
    match probe_decision(addrs).await {
        Ok(summary) => {
            println!("{summary}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}

async fn probe_decision(addrs: Addrs) -> Result<String, String> {
    let (status, body) = http_exchange(
        addrs.http,
        "POST /stripe/realtime-authorization HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    )
    .await?;
    if body.contains("\"approved\":true") {
        return Err(format!("probe approved a charge: {status} {body}"));
    }
    let declined = status == 400 || body.contains("\"approved\":false");
    if !declined {
        return Err(format!("probe expected a decline, got {status} {body}"));
    }
    let url = grpc_api::grpc_url(addrs.grpc);
    let endpoint = Endpoint::from_shared(url).map_err(|err| err.to_string())?;
    let channel = endpoint.connect().await.map_err(|err| err.to_string())?;
    let response = GatewayServiceClient::new(channel)
        .list_authorizations(ListAuthorizationsRequest {
            purchase_id: "pur_probe".into(),
        })
        .await
        .map_err(|err| err.to_string())?;
    let count = response.into_inner().authorizations.len();
    Ok(format!(
        "{{\"rpc\":\"ListAuthorizations\",\"count\":{count}}}"
    ))
}

async fn check_grpc_health(addr: SocketAddr) -> Result<(), String> {
    let endpoint =
        Endpoint::from_shared(grpc_api::grpc_url(addr)).map_err(|err| err.to_string())?;
    let channel = endpoint.connect().await.map_err(|err| err.to_string())?;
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

async fn check_http_health(addr: SocketAddr) -> Result<(), String> {
    let (status, body) = http_exchange(
        addr,
        "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await?;
    if status == 200 && body.contains("\"status\":\"ok\"") {
        Ok(())
    } else {
        Err(format!("{status} {body}"))
    }
}

async fn http_exchange(addr: SocketAddr, request: &str) -> Result<(u16, String), String> {
    let ip = if addr.ip().is_unspecified() {
        std::net::IpAddr::from([127, 0, 0, 1])
    } else {
        addr.ip()
    };
    let mut stream = TcpStream::connect(SocketAddr::new(ip, addr.port()))
        .await
        .map_err(|err| err.to_string())?;
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|err| err.to_string())?;
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut buf))
        .await
        .map_err(|_| "http probe timed out".to_string())?
        .map_err(|err| err.to_string())?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    Ok((status, text))
}
