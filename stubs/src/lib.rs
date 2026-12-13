#![forbid(unsafe_code)]

use axum::routing::get;
use axum::Json;
use axum::Router;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_postgres::Client;
use tokio_postgres::NoTls;
use tonic::Status;

pub mod gateway;
pub mod intent;
pub mod runner;
pub mod store;

#[derive(Clone, Copy)]
pub struct Addrs {
    pub grpc: SocketAddr,
    pub http: SocketAddr,
}

pub fn addrs(default_grpc: u16, default_http: u16) -> Addrs {
    Addrs {
        grpc: parse_addr("GRPC_ADDR", default_grpc),
        http: parse_addr("HTTP_ADDR", default_http),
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

pub fn grpc_client_url(bind: SocketAddr) -> String {
    let ip = if bind.ip().is_unspecified() {
        "127.0.0.1".to_string()
    } else {
        bind.ip().to_string()
    };
    format!("http://{ip}:{}", bind.port())
}

pub fn health_router(service: &'static str) -> Router {
    Router::new().route(
        "/health",
        get(move || async move { Json(serde_json::json!({"status": "ok", "service": service})) }),
    )
}

pub async fn connect(url: &str) -> Result<Client, String> {
    let mut last = String::from("no attempt");
    for _ in 0..30 {
        match tokio_postgres::connect(url, NoTls).await {
            Ok((client, connection)) => {
                tokio::spawn(async move {
                    if let Err(err) = connection.await {
                        eprintln!("postgres connection closed: {err}");
                    }
                });
                return Ok(client);
            }
            Err(err) => {
                last = err.to_string();
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
    Err(format!("postgres unavailable: {last}"))
}

pub async fn assert_access(
    client: &Client,
    own_sql: &str,
    denied_sql: &str,
    extra_sql: Option<&str>,
) -> Result<(), String> {
    client
        .query(own_sql, &[])
        .await
        .map_err(|err| format!("own schema probe failed: {err}"))?;
    if let Some(sql) = extra_sql {
        client
            .query(sql, &[])
            .await
            .map_err(|err| format!("grant probe failed: {err}"))?;
    }
    match client.query(denied_sql, &[]).await {
        Ok(_) => Err(format!("cross-schema read succeeded: {denied_sql}")),
        Err(err) => {
            let denied = err.as_db_error().is_some_and(|db| {
                db.code() == &tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE
            });
            if denied {
                Ok(())
            } else {
                let detail = err
                    .as_db_error()
                    .map(|db| db.message().to_string())
                    .unwrap_or_else(|| err.to_string());
                Err(format!("expected permission denied, got {detail}"))
            }
        }
    }
}

pub async fn serve_http(addr: SocketAddr, router: Router) -> Result<(), std::io::Error> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, router).await
}

pub async fn shutdown() {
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

pub async fn hit(point: faults::FaultPoint) -> Result<(), Status> {
    faults::hit(point)
        .await
        .map_err(|dropped| Status::unavailable(dropped.to_string()))
}

pub async fn check_grpc_health(addr: SocketAddr) -> Result<(), String> {
    let endpoint = tonic::transport::Endpoint::from_shared(grpc_client_url(addr))
        .map_err(|err| err.to_string())?;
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

pub async fn check_http_health(addr: SocketAddr) -> Result<(), String> {
    let body = http_exchange(
        addr,
        "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await?;
    if body.contains("200") && body.contains("\"status\":\"ok\"") {
        Ok(())
    } else {
        Err(body)
    }
}

pub async fn http_exchange(addr: SocketAddr, request: &str) -> Result<String, String> {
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
    stream
        .read_to_end(&mut buf)
        .await
        .map_err(|err| err.to_string())?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub fn database_url() -> Result<String, String> {
    std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required".into())
}

pub fn install_faults_or_exit() {
    if let Err(err) = faults::install_from_env() {
        eprintln!("{err}");
        std::process::exit(2);
    }
}

pub async fn health_exit(addrs: Addrs) -> ExitCode {
    match check_grpc_health(addrs.grpc).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("grpc health: {err}");
            ExitCode::from(1)
        }
    }
}

pub async fn probe_exit<F, Fut>(addrs: Addrs, canned: F) -> ExitCode
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<String, String>>,
{
    if let Err(err) = check_grpc_health(addrs.grpc).await {
        eprintln!("grpc health: {err}");
        return ExitCode::from(1);
    }
    if let Err(err) = check_http_health(addrs.http).await {
        eprintln!("http health: {err}");
        return ExitCode::from(1);
    }
    match canned().await {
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

pub fn flag(name: &str) -> bool {
    std::env::args().any(|arg| arg == name)
}
