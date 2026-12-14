use crate::app::App;
use crate::catalog::LOOKALIKE_ID;
use crate::client;
use crate::http;
use crate::lock;
use core_types::TONYS_PIZZA;
use rpc::v1::store_service_server::{StoreService, StoreServiceServer};
use rpc::v1::LockCartRequest;
use std::future::IntoFuture;
use std::net::SocketAddr;
use std::process::ExitCode;
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Request, Response, Status};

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

#[derive(Clone)]
struct StoreGrpc {
    app: App,
}

#[tonic::async_trait]
impl StoreService for StoreGrpc {
    async fn lock_cart(
        &self,
        request: Request<LockCartRequest>,
    ) -> Result<Response<rpc::v1::LockCartResponse>, Status> {
        match lock::lock_cart(&self.app, request.into_inner()).await {
            Ok(body) => Ok(Response::new(body)),
            Err(err) => Err(err.into_status()),
        }
    }
}

pub async fn serve(app: App, addrs: Addrs) -> Result<(), String> {
    let grpc_listener = TcpListener::bind(addrs.grpc)
        .await
        .map_err(|err| err.to_string())?;
    let http_listener = TcpListener::bind(addrs.http)
        .await
        .map_err(|err| err.to_string())?;
    eprintln!("store grpc {} http {}", addrs.grpc, addrs.http);
    serve_listeners(app, grpc_listener, http_listener, shutdown_signal()).await
}

async fn serve_listeners(
    app: App,
    grpc_listener: TcpListener,
    http_listener: TcpListener,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    let (mut reporter, health) = tonic_health::server::health_reporter();
    reporter
        .set_serving::<StoreServiceServer<StoreGrpc>>()
        .await;
    let grpc = tonic::transport::Server::builder()
        .add_service(health)
        .add_service(StoreServiceServer::new(StoreGrpc { app: app.clone() }))
        .serve_with_incoming(TcpListenerStream::new(grpc_listener));
    let router = http::router(app);
    let http = axum::serve(http_listener, router).into_future();
    tokio::pin!(grpc);
    tokio::pin!(http);
    tokio::select! {
        result = &mut grpc => {
            result.map_err(|err| err.to_string())?;
        }
        result = &mut http => {
            result.map_err(|err| err.to_string())?;
        }
        _ = shutdown => {}
    }
    Ok(())
}

async fn shutdown_signal() {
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

pub async fn health_exit(grpc: SocketAddr) -> ExitCode {
    match check_grpc(grpc).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("grpc health: {err}");
            ExitCode::from(1)
        }
    }
}

pub async fn probe_exit(addrs: Addrs) -> ExitCode {
    if let Err(err) = check_grpc(addrs.grpc).await {
        eprintln!("grpc health: {err}");
        return ExitCode::from(1);
    }
    if let Err(err) = check_http(addrs.http).await {
        eprintln!("http health: {err}");
        return ExitCode::from(1);
    }
    match client::get(client_addr(addrs.http), "/v1/merchants").await {
        Ok(response)
            if response.status == 200
                && response.body.contains(TONYS_PIZZA)
                && response.body.contains(LOOKALIKE_ID) =>
        {
            println!("{{\"probe\":\"store\",\"merchants\":true}}");
            ExitCode::SUCCESS
        }
        Ok(response) => {
            eprintln!("probe merchants: {}", client::snippet(&response.body));
            ExitCode::from(1)
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}

async fn check_grpc(addr: SocketAddr) -> Result<(), String> {
    let endpoint =
        tonic::transport::Endpoint::from_shared(grpc_url(addr)).map_err(|err| err.to_string())?;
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

async fn check_http(addr: SocketAddr) -> Result<(), String> {
    let response = client::get(client_addr(addr), "/health").await?;
    if response.status == 200 && response.body.contains("\"status\":\"ok\"") {
        Ok(())
    } else {
        Err(format!("http health {}", response.status))
    }
}

fn grpc_url(addr: SocketAddr) -> String {
    let ip = if addr.ip().is_unspecified() {
        "127.0.0.1".to_string()
    } else {
        addr.ip().to_string()
    };
    format!("http://{ip}:{}", addr.port())
}

fn client_addr(addr: SocketAddr) -> SocketAddr {
    if addr.ip().is_unspecified() {
        SocketAddr::from(([127, 0, 0, 1], addr.port()))
    } else {
        addr
    }
}
