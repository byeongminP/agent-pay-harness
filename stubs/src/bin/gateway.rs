use axum::body::Bytes;
use axum::routing::post;
use axum::Json;
use faults::FaultPoint;
use rpc::v1::gateway_service_client::GatewayServiceClient;
use rpc::v1::gateway_service_server::GatewayServiceServer;
use rpc::v1::ListAuthorizationsRequest;
use serde_json::json;
use std::process::ExitCode;
use stubs::gateway::GatewayStub;
use stubs::{
    addrs, database_url, flag, health_exit, hit, install_faults_or_exit, probe_exit, serve_http,
    shutdown, Addrs,
};
use tonic::transport::Endpoint;

#[tokio::main]
async fn main() -> ExitCode {
    if flag("--parse-faults") {
        return faults::parse_faults_and_exit();
    }
    let addrs = addrs(50052, 8082);
    if flag("--healthcheck") {
        return health_exit(addrs).await;
    }
    if flag("--probe") {
        return probe_exit(addrs, move || canned(addrs)).await;
    }
    match serve(addrs).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}

async fn serve(addrs: Addrs) -> Result<(), String> {
    install_faults_or_exit();
    let _guard = telemetry::init("gateway");
    let client = stubs::connect(&database_url()?).await?;
    stubs::assert_access(
        &client,
        "SELECT authorization_id FROM gateway.authorizations LIMIT 0",
        "SELECT purchase_id FROM intent.purchases LIMIT 0",
        Some("SELECT card_id FROM intent.card_mandates LIMIT 0"),
    )
    .await?;
    let (mut reporter, health) = tonic_health::server::health_reporter();
    reporter
        .set_serving::<GatewayServiceServer<GatewayStub>>()
        .await;
    let grpc = tonic::transport::Server::builder()
        .add_service(health)
        .add_service(GatewayServiceServer::new(GatewayStub))
        .serve(addrs.grpc);
    let router = stubs::health_router("gateway")
        .route("/stripe/realtime-authorization", post(realtime))
        .route("/stripe/webhook", post(webhook));
    let http = serve_http(addrs.http, router);
    eprintln!("gateway grpc {} http {}", addrs.grpc, addrs.http);
    tokio::pin!(grpc);
    tokio::pin!(http);
    tokio::select! {
        result = &mut grpc => result.map_err(|err| err.to_string())?,
        result = &mut http => result.map_err(|err| err.to_string())?,
        _ = shutdown() => {}
    }
    drop(client);
    Ok(())
}

async fn realtime(_body: Bytes) -> Result<Json<serde_json::Value>, axum::http::StatusCode> {
    hit(FaultPoint::GatewayBeforeReply)
        .await
        .map_err(|_| axum::http::StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(json!({"approved": false})))
}

async fn webhook(_body: Bytes) -> Result<axum::http::StatusCode, axum::http::StatusCode> {
    hit(FaultPoint::GatewayWebhookInbox)
        .await
        .map_err(|_| axum::http::StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(axum::http::StatusCode::OK)
}

async fn canned(addrs: Addrs) -> Result<String, String> {
    let endpoint =
        Endpoint::from_shared(stubs::grpc_client_url(addrs.grpc)).map_err(|err| err.to_string())?;
    let channel = endpoint.connect().await.map_err(|err| err.to_string())?;
    let mut client = GatewayServiceClient::new(channel);
    let response = client
        .list_authorizations(ListAuthorizationsRequest {
            purchase_id: String::new(),
        })
        .await
        .map_err(|err| err.to_string())?;
    let count = response.into_inner().authorizations.len();
    let http = stubs::http_exchange(
        addrs.http,
        "POST /stripe/realtime-authorization HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    )
    .await?;
    if !http.contains("\"approved\":false") {
        return Err(http);
    }
    Ok(format!(
        "{{\"rpc\":\"ListAuthorizations\",\"count\":{count}}}"
    ))
}
