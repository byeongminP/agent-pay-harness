use core_types::{scenario_counts, tonys};
use rpc::v1::intent_service_client::IntentServiceClient;
use rpc::v1::intent_service_server::IntentServiceServer;
use rpc::v1::CreatePurchaseRequest;
use std::process::ExitCode;
use stubs::intent::IntentStub;
use stubs::{
    addrs, database_url, flag, health_exit, install_faults_or_exit, probe_exit, serve_http,
    shutdown, Addrs,
};
use tonic::transport::Endpoint;

#[tokio::main]
async fn main() -> ExitCode {
    if flag("--parse-faults") {
        return faults::parse_faults_and_exit();
    }
    if flag("--print-canned") {
        return print_canned();
    }
    let addrs = addrs(50051, 8081);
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

fn print_canned() -> ExitCode {
    let example = tonys();
    let counts = scenario_counts(10_000);
    assert_eq!(counts.promo_not_applied, 240);
    assert_eq!(counts.wrong_pizza, 180);
    assert_eq!(counts.cheaper_pizza, 150);
    assert_eq!(counts.lookalike_store, 130);
    assert_eq!(counts.double_charge, 60);
    assert_eq!(counts.injected_page, 50);
    assert_eq!(counts.clean, 9_190);
    let _ = scenario_counts(1);
    println!(
        "{}",
        String::from_utf8(example.mandate.canonical_json()).expect("utf-8")
    );
    println!("{}", example.mandate.mandate_hash_hex());
    println!("{}", example.mandate.webauthn_challenge_b64url());
    println!(
        "{}",
        String::from_utf8(example.cart.signing_bytes()).expect("utf-8")
    );
    println!(
        "{}",
        String::from_utf8(example.receipt.signing_bytes()).expect("utf-8")
    );
    ExitCode::SUCCESS
}

async fn serve(addrs: Addrs) -> Result<(), String> {
    install_faults_or_exit();
    let _guard = telemetry::init("intent");
    let client = stubs::connect(&database_url()?).await?;
    stubs::assert_access(
        &client,
        "SELECT purchase_id FROM intent.purchases LIMIT 0",
        "SELECT authorization_id FROM gateway.authorizations LIMIT 0",
        None,
    )
    .await?;
    let (mut reporter, health) = tonic_health::server::health_reporter();
    reporter
        .set_serving::<IntentServiceServer<IntentStub>>()
        .await;
    let grpc = tonic::transport::Server::builder()
        .add_service(health)
        .add_service(IntentServiceServer::new(IntentStub))
        .serve(addrs.grpc);
    let http = serve_http(addrs.http, stubs::health_router("intent"));
    eprintln!("intent grpc {} http {}", addrs.grpc, addrs.http);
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

async fn canned(addrs: Addrs) -> Result<String, String> {
    let endpoint =
        Endpoint::from_shared(stubs::grpc_client_url(addrs.grpc)).map_err(|err| err.to_string())?;
    let channel = endpoint.connect().await.map_err(|err| err.to_string())?;
    let mut client = IntentServiceClient::new(channel);
    let response = client
        .create_purchase(CreatePurchaseRequest {
            request_id: String::new(),
            arm: rpc::arm_to_i32(core_types::Arm::B),
            user_id: String::new(),
            prompt: "Large Margherita, Tony's, PIZZA10".into(),
            simulated: false,
        })
        .await
        .map_err(|err| err.to_string())?;
    let purchase = response
        .into_inner()
        .purchase
        .ok_or_else(|| "missing purchase".to_string())?;
    Ok(format!(
        "{{\"rpc\":\"CreatePurchase\",\"purchase_id\":\"{}\"}}",
        purchase.purchase_id
    ))
}
