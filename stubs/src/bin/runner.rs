use rpc::v1::runner_service_client::RunnerServiceClient;
use rpc::v1::runner_service_server::RunnerServiceServer;
use rpc::v1::StartPurchaseRequest;
use std::process::ExitCode;
use stubs::runner::RunnerStub;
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
    let addrs = addrs(50053, 8083);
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
    let _guard = telemetry::init("runner");
    let client = stubs::connect(&database_url()?).await?;
    stubs::assert_access(
        &client,
        "SELECT run_id FROM runner.load_runs LIMIT 0",
        "SELECT purchase_id FROM intent.purchases LIMIT 0",
        None,
    )
    .await?;
    let (mut reporter, health) = tonic_health::server::health_reporter();
    reporter
        .set_serving::<RunnerServiceServer<RunnerStub>>()
        .await;
    let grpc = tonic::transport::Server::builder()
        .add_service(health)
        .add_service(RunnerServiceServer::new(RunnerStub))
        .serve(addrs.grpc);
    let http = serve_http(addrs.http, stubs::health_router("runner"));
    eprintln!("runner grpc {} http {}", addrs.grpc, addrs.http);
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
    let mut client = RunnerServiceClient::new(channel);
    let response = client
        .start_purchase(StartPurchaseRequest {
            purchase_id: String::new(),
            arm: rpc::arm_to_i32(core_types::Arm::B),
            prompt: "Large Margherita, Tony's, PIZZA10".into(),
            simulated: false,
        })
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
