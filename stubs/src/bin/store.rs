use axum::routing::post;
use axum::Json;
use core_types::{tonys, CheckoutHttpRequest, CheckoutHttpResponse};
use faults::FaultPoint;
use rpc::v1::store_service_client::StoreServiceClient;
use rpc::v1::store_service_server::StoreServiceServer;
use rpc::v1::LockCartRequest;
use std::process::ExitCode;
use stubs::store::{canned_checkout_key, StoreStub};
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
    let addrs = addrs(50054, 8084);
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
    let _guard = telemetry::init("store");
    let client = stubs::connect(&database_url()?).await?;
    stubs::assert_access(
        &client,
        "SELECT purchase_id FROM store.cart_locks LIMIT 0",
        "SELECT purchase_id FROM intent.purchases LIMIT 0",
        None,
    )
    .await?;
    let (mut reporter, health) = tonic_health::server::health_reporter();
    reporter
        .set_serving::<StoreServiceServer<StoreStub>>()
        .await;
    let grpc = tonic::transport::Server::builder()
        .add_service(health)
        .add_service(StoreServiceServer::new(StoreStub))
        .serve(addrs.grpc);
    let router = stubs::health_router("store")
        .route("/", axum::routing::get(|| async { "Tony's Pizza" }))
        .route("/v1/checkout", post(checkout));
    let http = serve_http(addrs.http, router);
    eprintln!("store grpc {} http {}", addrs.grpc, addrs.http);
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

async fn checkout(
    Json(body): Json<CheckoutHttpRequest>,
) -> Result<Json<CheckoutHttpResponse>, axum::http::StatusCode> {
    hit(FaultPoint::AfterStoreCheckoutSent)
        .await
        .map_err(|_| axum::http::StatusCode::SERVICE_UNAVAILABLE)?;
    hit(FaultPoint::StoreBeforeCharge)
        .await
        .map_err(|_| axum::http::StatusCode::SERVICE_UNAVAILABLE)?;
    let example = tonys();
    let canonical = String::from_utf8(example.receipt.signing_bytes())
        .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(CheckoutHttpResponse {
        checkout_key: if body.checkout_key.is_empty() {
            canned_checkout_key()
        } else {
            body.checkout_key
        },
        purchase_id: if body.purchase_id.is_empty() {
            example.purchase_id.as_str().into()
        } else {
            body.purchase_id
        },
        order_id: Some(example.order_id.as_str().into()),
        total_cents: example.receipt.body.total_cents,
        rejected_reason: None,
        receipt_canonical_json: Some(canonical),
        store_signature: Some(example.receipt.store_signature.clone()),
    }))
}

async fn canned(addrs: Addrs) -> Result<String, String> {
    let endpoint =
        Endpoint::from_shared(stubs::grpc_client_url(addrs.grpc)).map_err(|err| err.to_string())?;
    let channel = endpoint.connect().await.map_err(|err| err.to_string())?;
    let mut client = StoreServiceClient::new(channel);
    let response = client
        .lock_cart(LockCartRequest {
            purchase_id: String::new(),
            signed_cart_id: String::new(),
            arm: rpc::arm_to_i32(core_types::Arm::B),
        })
        .await
        .map_err(|err| err.to_string())?;
    let body = response.into_inner();
    if !body.locked {
        return Err("expected arm B lock".into());
    }
    let checkout = stubs::http_exchange(
        addrs.http,
        "POST /v1/checkout HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    )
    .await?;
    if !checkout.contains("200") {
        return Err(checkout);
    }
    Ok(format!(
        "{{\"rpc\":\"LockCart\",\"purchase_id\":\"{}\",\"locked\":true}}",
        body.purchase_id
    ))
}
