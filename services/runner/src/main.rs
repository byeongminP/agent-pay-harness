#![forbid(unsafe_code)]

use runner::{serve, server_probe, smoke, Config};
use std::process::ExitCode;
use std::time::Duration;

#[tokio::main]
async fn main() -> ExitCode {
    if flag("--parse-faults") {
        return faults::parse_faults_and_exit();
    }
    if flag("--smoke") {
        return match smoke().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("{err}");
                ExitCode::from(1)
            }
        };
    }
    if let Err(err) = faults::install_from_env() {
        eprintln!("{err}");
        return ExitCode::from(2);
    }
    let config = match Config::from_env() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(1);
        }
    };
    if flag("--healthcheck") {
        return health(config.grpc_addr).await;
    }
    if flag("--probe") {
        return probe(config.grpc_addr, config.http_addr).await;
    }
    let _guard = telemetry::init("runner");
    match serve(config).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}

fn flag(name: &str) -> bool {
    std::env::args().any(|arg| arg == name)
}

async fn health(addr: std::net::SocketAddr) -> ExitCode {
    match check_grpc(addr).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("grpc health: {err}");
            ExitCode::from(1)
        }
    }
}

async fn probe(grpc: std::net::SocketAddr, http: std::net::SocketAddr) -> ExitCode {
    if let Err(err) = check_grpc(grpc).await {
        eprintln!("grpc health: {err}");
        return ExitCode::from(1);
    }
    if let Err(err) = check_http(http).await {
        eprintln!("http health: {err}");
        return ExitCode::from(1);
    }
    match server_probe(grpc).await {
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

async fn check_grpc(addr: std::net::SocketAddr) -> Result<(), String> {
    let endpoint = tonic::transport::Endpoint::from_shared(format!("http://{}", local(addr)))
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

async fn check_http(addr: std::net::SocketAddr) -> Result<(), String> {
    let url = format!("http://{}/health", local(addr));
    let body = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .map_err(|err| err.to_string())?
        .get(url)
        .send()
        .await
        .map_err(|err| err.to_string())?
        .text()
        .await
        .map_err(|err| err.to_string())?;
    if body.contains("\"status\":\"ok\"") {
        Ok(())
    } else {
        Err(body)
    }
}

fn local(addr: std::net::SocketAddr) -> std::net::SocketAddr {
    if addr.ip().is_unspecified() {
        std::net::SocketAddr::new(std::net::IpAddr::from([127, 0, 0, 1]), addr.port())
    } else {
        addr
    }
}
