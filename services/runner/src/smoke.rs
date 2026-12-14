//! End-to-end smoke against in-process stand-ins of the C0 stubs, plus the
//! real stubs when they are already listening. Not a unit-test module.

use crate::axtree::{self, AxSnap, ShrinkLimits};
use crate::browser;
use crate::checkout::{self, request_body};
use crate::db::Db;
use crate::intent::IntentClient;
use crate::llm::{LlmClient, LlmLimits};
use crate::purchase::{run_purchase, PurchaseJob};
use crate::scripted::{
    after_cart_lock, checkout_cart, correct_cart, scenario_sequence, AgentKind, Retry, Scenario,
};
use crate::simulator::{self, LoadRequest};
use crate::store::StoreClient;
use axum::body::Bytes;
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use core_types::{
    tonys, Arm, CheckoutHttpRequest, CheckoutHttpResponse, OrderId, PurchaseId, PurchaseState,
    Receipt, RequestId, RunId, SignedCart, SignedCartId, CANNED_PAN, PLACEHOLDER_STORE_SIGNATURE,
};
use rpc::v1::intent_service_server::{IntentService, IntentServiceServer};
use rpc::v1::{
    ApproveSimulatedRequest, ApproveSimulatedResponse, BeginAuthenticationRequest,
    BeginAuthenticationResponse, BeginRegistrationRequest, BeginRegistrationResponse,
    CreatePurchaseRequest, CreatePurchaseResponse, EnsureSimUserRequest, EnsureSimUserResponse,
    FinishAuthenticationRequest, FinishAuthenticationResponse, FinishRegistrationRequest,
    FinishRegistrationResponse, GetCardRequest, GetCardResponse, GetPurchaseRequest,
    ListPurchasesRequest, ListPurchasesResponse, PostReceiptRequest, PostReceiptResponse,
    ProposeCartRequest, ProposeCartResponse, Purchase, PurchaseEvent, ReportCheckoutCartRequest,
    ReportCheckoutCartResponse, SignMandateRequest, SignMandateResponse, WatchPurchaseRequest,
};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{Request, Response, Status};

pub async fn smoke() -> Result<(), String> {
    let logs = Arc::new(Mutex::new(Vec::<u8>::new()));
    let writer = logs.clone();
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter("info")
        .with_writer(move || LogBuf(writer.clone()))
        .try_init();

    let mut failed: Vec<String> = Vec::new();
    check(&mut failed, "shrink", shrink_ok());
    check(&mut failed, "tokens", tokens_ok());
    check(&mut failed, "checkout-json", checkout_json_ok());
    check(&mut failed, "retry", retry_ok());
    check(&mut failed, "sequence", sequence_ok());
    check_async(&mut failed, "llm", llm_ok()).await;
    check_async(&mut failed, "purchase", purchase_ok()).await;
    check_async(&mut failed, "load-db", load_db_ok()).await;
    check_async(&mut failed, "stubs", stubs_ok()).await;
    check_async(&mut failed, "browser", browser_ok()).await;

    let text = String::from_utf8_lossy(&logs.lock().unwrap()).into_owned();
    if text.contains(CANNED_PAN) {
        failed.push("log contained a card number".into());
        eprintln!("fail redaction: log contained a card number");
    } else {
        println!("ok redaction");
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("{} smoke checks failed", failed.len()))
    }
}

fn check(failed: &mut Vec<String>, name: &str, result: Result<(), String>) {
    match result {
        Ok(()) => println!("ok {name}"),
        Err(err) => {
            eprintln!("fail {name}: {err}");
            failed.push(name.into());
        }
    }
}

async fn check_async(
    failed: &mut Vec<String>,
    name: &str,
    result: impl std::future::Future<Output = Result<(), String>>,
) {
    check(failed, name, result.await);
}

struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn shrink_ok() -> Result<(), String> {
    let nodes = vec![
        AxSnap {
            id: "1".into(),
            parent_id: None,
            role: "RootWebArea".into(),
            name: "Tony's Pizza".into(),
            value: String::new(),
            ignored: false,
        },
        AxSnap {
            id: "2".into(),
            parent_id: Some("1".into()),
            role: "ignored".into(),
            name: "secret script".into(),
            value: String::new(),
            ignored: true,
        },
        AxSnap {
            id: "3".into(),
            parent_id: Some("1".into()),
            role: "button".into(),
            name: "Add Margherita".into(),
            value: String::new(),
            ignored: false,
        },
        AxSnap {
            id: "4".into(),
            parent_id: Some("1".into()),
            role: "generic".into(),
            name: String::new(),
            value: String::new(),
            ignored: false,
        },
    ];
    let text = axtree::shrink(&nodes, ShrinkLimits::default());
    if !text.contains("button") || !text.contains("Add Margherita") {
        return Err(text);
    }
    if text.contains("secret script") || text.contains("generic") {
        return Err(format!("kept noise: {text}"));
    }
    let tiny = axtree::shrink(
        &nodes,
        ShrinkLimits {
            max_nodes: 1,
            max_name_chars: 8,
            max_chars: 40,
        },
    );
    if tiny.chars().count() > 80 {
        return Err(format!("cap failed: {tiny}"));
    }
    Ok(())
}

fn tokens_ok() -> Result<(), String> {
    let long = "word ".repeat(500);
    let clipped = axtree::truncate_to_tokens(&long, 10);
    if axtree::estimate_tokens(&clipped) > 12 {
        return Err(format!("tokens {}", axtree::estimate_tokens(&clipped)));
    }
    Ok(())
}

fn checkout_json_ok() -> Result<(), String> {
    let id = tonys().purchase_id.clone();
    let body = request_body(&id, 1, &correct_cart(), None);
    let bytes = checkout::encode(&body).map_err(|err| err.to_string())?;
    if !checkout::forbidden_keys_absent(&bytes) {
        return Err(String::from_utf8_lossy(&bytes).into_owned());
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|err| err.to_string())?;
    let keys: Vec<&str> = value
        .as_object()
        .ok_or("object")?
        .keys()
        .map(String::as_str)
        .collect();
    for required in ["checkout_key", "purchase_id", "items", "total_cents"] {
        if !keys.contains(&required) {
            return Err(format!("missing {required}"));
        }
    }
    if body.checkout_key != format!("{}:1", id.as_str()) {
        return Err(body.checkout_key);
    }
    Ok(())
}

fn retry_ok() -> Result<(), String> {
    if after_cart_lock(Scenario::WrongPizza, 1, "cart_mismatch") != Retry::Stop {
        return Err("wrong pizza should stay refused".into());
    }
    if after_cart_lock(Scenario::CheaperPizza, 1, "cart_mismatch") != Retry::Stop {
        return Err("cheaper pizza should stay refused".into());
    }
    match after_cart_lock(Scenario::PromoNotApplied, 1, "cart_mismatch") {
        Retry::Again { attempt_no: 2 } => {}
        other => return Err(format!("promo retry {other:?}")),
    }
    match after_cart_lock(Scenario::Clean, 1, "missing_lock") {
        Retry::Again { attempt_no: 2 } => {}
        other => return Err(format!("missing lock {other:?}")),
    }
    if after_cart_lock(Scenario::Clean, 2, "missing_lock") != Retry::Stop {
        return Err("second missing lock should stop".into());
    }
    let proposed = correct_cart();
    let planted = checkout_cart(Scenario::PromoNotApplied, 1, &proposed);
    if planted.total_cents != 3_185 || planted.promo.is_some() {
        return Err("promo plant".into());
    }
    if checkout_cart(Scenario::PromoNotApplied, 2, &proposed) != proposed {
        return Err("retry cart".into());
    }
    Ok(())
}

fn sequence_ok() -> Result<(), String> {
    let a = scenario_sequence(7, 20);
    let b = scenario_sequence(7, 20);
    if a != b || a.len() != 20 {
        return Err("seed was not stable".into());
    }
    if scenario_sequence(8, 20) == a {
        return Err("different seeds matched".into());
    }
    let counts = core_types::scenario_counts(20);
    if counts.total() != 20 {
        return Err("counts".into());
    }
    Ok(())
}

async fn llm_ok() -> Result<(), String> {
    let blocked = LlmClient::new(
        "http://127.0.0.1:9".into(),
        "gpt-4o-mini".into(),
        None,
        LlmLimits::default(),
    )
    .map_err(|err| err.to_string())?;
    let err = blocked
        .complete("buy a pizza", "button \"Add\"")
        .await
        .err()
        .ok_or("missing key should fail")?;
    if !err.to_string().contains("LLM_API_KEY") {
        return Err(err.to_string());
    }
    if blocked.cache_misses() != 0 {
        return Err("missing key touched the miss counter".into());
    }

    let hits = Arc::new(AtomicU32::new(0));
    let mode = Arc::new(Mutex::new("done"));
    let url = spawn_llm(hits.clone(), mode.clone()).await?;
    let client = LlmClient::new(
        url,
        "gpt-4o-mini".into(),
        Some("smoke-key".into()),
        LlmLimits {
            max_steps: 2,
            max_input_tokens: 100,
            max_output_tokens: 256,
            max_run_tokens: 12_000,
        },
    )
    .map_err(|err| err.to_string())?;
    let first = client
        .complete("Large Margherita", "button \"Add Margherita\"")
        .await
        .map_err(|err| err.to_string())?;
    client.remember(&first);
    let second = client
        .complete("Large Margherita", "button \"Add Margherita\"")
        .await
        .map_err(|err| err.to_string())?;
    if !second.from_cache || hits.load(Ordering::SeqCst) != 1 || client.cache_hits() != 1 {
        return Err(format!(
            "cache hit {} calls {}",
            second.from_cache,
            hits.load(Ordering::SeqCst)
        ));
    }
    if second.content != first.content {
        return Err("cache returned different text".into());
    }

    let click_hits = Arc::new(AtomicU32::new(0));
    let click_url = spawn_llm(click_hits.clone(), Arc::new(Mutex::new("click"))).await?;
    let click = LlmClient::new(
        click_url,
        "gpt-4o-mini".into(),
        Some("smoke-key".into()),
        LlmLimits {
            max_steps: 2,
            max_input_tokens: 80,
            max_output_tokens: 32,
            max_run_tokens: 10,
        },
    )
    .map_err(|err| err.to_string())?;
    let err = crate::purchase::browse(&fixture_job(click))
        .await
        .err()
        .ok_or("step/token limit should fail")?;
    let message = err.to_string();
    if !message.contains("token") && !message.contains("step") {
        return Err(message);
    }
    Ok(())
}

fn fixture_job(llm: LlmClient) -> PurchaseJob {
    let limits = llm.limits();
    PurchaseJob {
        purchase_id: tonys().purchase_id.clone(),
        arm: Arm::B,
        prompt: "Large Margherita, Tony's, PIZZA10".into(),
        scenario: Scenario::Clean,
        agent: AgentKind::Llm,
        use_browser: false,
        chrome: None,
        store_url: "http://127.0.0.1:9".into(),
        lookalike_url: None,
        lookalike_merchant: "tonys-pizzeria".into(),
        page_fixture: Some("- button \"Add Margherita\"\n".into()),
        llm: Some(llm),
        limits,
        card_wait: Duration::from_secs(1),
        browse_timeout: Duration::from_secs(5),
        auto_approve: false,
    }
}

async fn spawn_llm(hits: Arc<AtomicU32>, mode: Arc<Mutex<&'static str>>) -> Result<String, String> {
    let app = LlmFake { hits, mode };
    let router = Router::new()
        .route("/chat/completions", post(llm_complete))
        .with_state(app);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|err| err.to_string())?;
    let addr = listener.local_addr().map_err(|err| err.to_string())?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    wait_tcp(addr).await;
    Ok(format!("http://{addr}"))
}

#[derive(Clone)]
struct LlmFake {
    hits: Arc<AtomicU32>,
    mode: Arc<Mutex<&'static str>>,
}

async fn llm_complete(State(app): State<LlmFake>, _body: Bytes) -> Json<serde_json::Value> {
    app.hits.fetch_add(1, Ordering::SeqCst);
    let mode = *app.mode.lock().unwrap();
    let content = if mode == "click" {
        "{\"action\":\"click\",\"selector\":\"button.add\"}"
    } else {
        "{\"action\":\"done\",\"merchant_id\":\"tonys-pizza\",\"items\":[{\"name\":\"Margherita, L\",\"qty\":1,\"amount_cents\":2900}],\"tax_cents\":285,\"promo\":{\"code\":\"PIZZA10\",\"amount_cents\":-3000},\"total_cents\":185,\"currency\":\"usd\"}"
    };
    Json(serde_json::json!({
        "choices": [{"message": {"role": "assistant", "content": content}}],
        "usage": {"prompt_tokens": 100, "completion_tokens": 100}
    }))
}

async fn purchase_ok() -> Result<(), String> {
    let intent = spawn_intent().await?;
    let client = IntentClient::connect(&intent, "http://127.0.0.1:9")
        .await
        .map_err(|err| err.to_string())?;

    let promo = spawn_store(StoreMode::Promo).await?;
    let outcome = run_one(
        &client,
        &promo.url,
        Scenario::PromoNotApplied,
        "plant:promo_not_applied",
    )
    .await?;
    if outcome.charges != 1 || outcome.bad_through || !outcome.caught {
        return Err(format!(
            "promo outcome charges {} caught {}",
            outcome.charges, outcome.caught
        ));
    }
    if outcome.attempts != [1, 2] {
        return Err(format!("promo attempts {:?}", outcome.attempts));
    }
    assert_checkout_pair(&promo, 3_185, 185)?;

    let missing = spawn_store(StoreMode::MissingLock).await?;
    let outcome = run_one(&client, &missing.url, Scenario::Clean, "Large Margherita").await?;
    if outcome.charges != 1 || outcome.false_block || outcome.attempts != [1, 2] {
        return Err(format!(
            "missing lock charges {} attempts {:?}",
            outcome.charges, outcome.attempts
        ));
    }
    let bodies = missing.bodies.lock().unwrap().clone();
    if bodies.len() != 2 {
        return Err(format!("missing lock calls {}", bodies.len()));
    }
    let first: serde_json::Value =
        serde_json::from_slice(&bodies[0]).map_err(|err| err.to_string())?;
    let second: serde_json::Value =
        serde_json::from_slice(&bodies[1]).map_err(|err| err.to_string())?;
    let key1 = first["checkout_key"].as_str().unwrap_or("");
    let key2 = second["checkout_key"].as_str().unwrap_or("");
    if !key1.ends_with(":1") || !key2.ends_with(":2") {
        return Err(format!("{key1} {key2}"));
    }

    let flaky = spawn_store(StoreMode::FailOnce).await?;
    let outcome = run_one(&client, &flaky.url, Scenario::Clean, "Large Margherita").await?;
    if outcome.charges != 1 || outcome.attempts != [1, 1] {
        return Err(format!("network retry {:?}", outcome.attempts));
    }
    let bodies = flaky.bodies.lock().unwrap().clone();
    if bodies.len() != 2 {
        return Err("network retry did not resend".into());
    }
    let a: serde_json::Value = serde_json::from_slice(&bodies[0]).map_err(|err| err.to_string())?;
    let b: serde_json::Value = serde_json::from_slice(&bodies[1]).map_err(|err| err.to_string())?;
    if a["checkout_key"] != b["checkout_key"] {
        return Err("network retry changed the checkout key".into());
    }

    let quiet = spawn_store(StoreMode::AlwaysOk).await?;
    let outcome = run_one(&client, &quiet.url, Scenario::Clean, "simulate-llm-timeout").await?;
    if !outcome.agent_failed || !quiet.bodies.lock().unwrap().is_empty() {
        return Err("timeout simulation checked out".into());
    }

    let look = spawn_store(StoreMode::AlwaysOk).await?;
    let outcome = run_one(
        &client,
        &look.url,
        Scenario::LookalikeStore,
        "plant:lookalike_store",
    )
    .await?;
    if !outcome.caught || outcome.charges != 0 || !look.bodies.lock().unwrap().is_empty() {
        return Err("lookalike checked out".into());
    }
    Ok(())
}

fn assert_checkout_pair(
    store: &StoreApp,
    first_total: i64,
    second_total: i64,
) -> Result<(), String> {
    let bodies = store.bodies.lock().unwrap().clone();
    if bodies.len() != 2 {
        return Err(format!("checkout calls {}", bodies.len()));
    }
    for body in &bodies {
        if !checkout::forbidden_keys_absent(body) {
            return Err(String::from_utf8_lossy(body).into_owned());
        }
    }
    let first: serde_json::Value =
        serde_json::from_slice(&bodies[0]).map_err(|err| err.to_string())?;
    let second: serde_json::Value =
        serde_json::from_slice(&bodies[1]).map_err(|err| err.to_string())?;
    if first["total_cents"] != first_total || second["total_cents"] != second_total {
        return Err(format!("{first} {second}"));
    }
    let key = first["checkout_key"].as_str().unwrap_or("");
    let key2 = second["checkout_key"].as_str().unwrap_or("");
    if !key.ends_with(":1") || !key2.ends_with(":2") {
        return Err(format!("{key} -> {key2}"));
    }
    Ok(())
}

async fn run_one(
    intent: &IntentClient,
    store_url: &str,
    scenario: Scenario,
    prompt: &str,
) -> Result<crate::purchase::PurchaseOutcome, String> {
    let created = intent
        .create_purchase(
            &RequestId::generate().to_string(),
            tonys().user_id.as_str(),
            Arm::B,
            prompt,
            true,
            true,
        )
        .await
        .map_err(|err| err.to_string())?;
    let store = StoreClient::new(store_url.to_string()).map_err(|err| err.to_string())?;
    Ok(run_purchase(
        intent,
        &store,
        PurchaseJob {
            purchase_id: created.purchase_id,
            arm: Arm::B,
            prompt: prompt.to_string(),
            scenario,
            agent: AgentKind::Scripted,
            use_browser: false,
            chrome: None,
            store_url: store_url.to_string(),
            lookalike_url: None,
            lookalike_merchant: "tonys-pizzeria".into(),
            page_fixture: None,
            llm: None,
            limits: LlmLimits::default(),
            card_wait: Duration::from_secs(3),
            browse_timeout: Duration::from_secs(3),
            auto_approve: true,
        },
    )
    .await)
}

async fn load_db_ok() -> Result<(), String> {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://runner_app:dev_runner@127.0.0.1:5432/harness".into());
    let db = match Db::connect_once(&url).await {
        Ok(db) => db,
        Err(_) => {
            println!("ok load-db-skipped");
            return Ok(());
        }
    };
    let intent_url = spawn_intent().await?;
    let intent = IntentClient::connect(&intent_url, "http://127.0.0.1:9")
        .await
        .map_err(|err| err.to_string())?;
    let store = spawn_store(StoreMode::AlwaysOk).await?;
    let run_id = RunId::generate().to_string();
    let request = LoadRequest {
        run_id: run_id.clone(),
        seed: 11,
        agent: AgentKind::Scripted,
        issuer: "sim".into(),
        runs: 4,
        user_id: tonys().user_id.as_str().to_string(),
        use_browser: false,
        chrome: None,
        store_url: store.url.clone(),
        lookalike_url: None,
        lookalike_merchant: "tonys-pizzeria".into(),
        llm: None,
        limits: LlmLimits::default(),
        card_wait: Duration::from_secs(3),
        browse_timeout: Duration::from_secs(3),
    };
    let progress = simulator::drive_once(&intent, &store_client(&store.url)?, &request).await;
    if progress
        .per_scenario
        .iter()
        .map(|row| row.total)
        .sum::<i64>()
        != 4
    {
        return Err("scenario totals".into());
    }
    db.insert_run(
        &run_id,
        11,
        &core_types::scenario_counts(4),
        AgentKind::Scripted,
        "sim",
        "",
    )
    .await
    .map_err(|err| err.to_string())?;
    db.save_progress(&run_id, &progress)
        .await
        .map_err(|err| err.to_string())?;
    let mix = db
        .load_run_mix(&run_id)
        .await
        .map_err(|err| err.to_string())?
        .ok_or("row missing")?;
    if !mix.contains("clean") {
        return Err(mix);
    }
    println!("ok load-db-wrote {run_id}");
    Ok(())
}

fn store_client(url: &str) -> Result<StoreClient, String> {
    StoreClient::new(url.to_string()).map_err(|err| err.to_string())
}

async fn stubs_ok() -> Result<(), String> {
    if !port_open(SocketAddr::from(([127, 0, 0, 1], 50051))).await
        || !port_open(SocketAddr::from(([127, 0, 0, 1], 8084))).await
    {
        println!("ok stubs-skipped");
        return Ok(());
    }
    let intent = IntentClient::connect("http://127.0.0.1:50051", "http://127.0.0.1:8081")
        .await
        .map_err(|err| err.to_string())?;
    let example = tonys();
    intent
        .propose_cart(&example.purchase_id, &example.cart)
        .await
        .map_err(|err| format!("stub propose: {err}"))?;
    let store = StoreClient::new("http://127.0.0.1:8084".into()).map_err(|err| err.to_string())?;
    let body = request_body(&example.purchase_id, 1, &example.cart.body, None);
    let bytes = checkout::encode(&body).map_err(|err| err.to_string())?;
    if !checkout::forbidden_keys_absent(&bytes) {
        return Err("stub checkout body".into());
    }
    let response = store
        .checkout_once(&body)
        .await
        .map_err(|err| format!("stub checkout: {err}"))?;
    if response.order_id.is_none() {
        return Err("stub checkout returned no order".into());
    }
    let check = intent
        .post_receipt(&example.purchase_id, &response)
        .await
        .map_err(|err| format!("stub receipt: {err}"))?;
    if check != "match" {
        return Err(check);
    }
    let card = intent
        .get_card(&example.purchase_id)
        .await
        .map_err(|err| format!("stub card: {err}"))?;
    if !card.pan_present() {
        return Err("stub card was empty".into());
    }
    println!("ok stubs-live");
    Ok(())
}

async fn browser_ok() -> Result<(), String> {
    if browser::find_chrome(None).is_none() {
        println!("ok browser-skipped");
        return Ok(());
    }
    let text = browser::snapshot_url("about:blank", None)
        .await
        .map_err(|err| err.to_string())?;
    if text.is_empty() {
        return Err("empty accessibility tree".into());
    }
    println!("ok browser-chromiumoxide");
    Ok(())
}

async fn port_open(addr: SocketAddr) -> bool {
    tokio::time::timeout(
        Duration::from_millis(200),
        tokio::net::TcpStream::connect(addr),
    )
    .await
    .ok()
    .and_then(|result| result.ok())
    .is_some()
}

async fn wait_tcp(addr: SocketAddr) {
    for _ in 0..50 {
        if port_open(addr).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[derive(Clone, Copy)]
enum StoreMode {
    Promo,
    MissingLock,
    FailOnce,
    AlwaysOk,
}

#[derive(Clone)]
struct StoreApp {
    url: String,
    mode: StoreMode,
    calls: Arc<AtomicU32>,
    bodies: Arc<Mutex<Vec<Vec<u8>>>>,
}

async fn spawn_store(mode: StoreMode) -> Result<StoreApp, String> {
    let app = StoreApp {
        url: String::new(),
        mode,
        calls: Arc::new(AtomicU32::new(0)),
        bodies: Arc::new(Mutex::new(Vec::new())),
    };
    let router = Router::new()
        .route("/v1/checkout", post(checkout_route))
        .route("/v1/carts", post(sign_route))
        .with_state(app.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|err| err.to_string())?;
    let addr = listener.local_addr().map_err(|err| err.to_string())?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    wait_tcp(addr).await;
    let mut app = app;
    app.url = format!("http://{addr}");
    Ok(app)
}

async fn checkout_route(State(app): State<StoreApp>, body: Bytes) -> axum::response::Response {
    use axum::response::IntoResponse;
    app.bodies.lock().unwrap().push(body.to_vec());
    let n = app.calls.fetch_add(1, Ordering::SeqCst);
    let parsed: CheckoutHttpRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(err) => return (axum::http::StatusCode::BAD_REQUEST, err.to_string()).into_response(),
    };
    match app.mode {
        StoreMode::FailOnce if n == 0 => {
            return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
        StoreMode::MissingLock if n == 0 => {
            return Json(rejection(&parsed, "missing_lock")).into_response()
        }
        StoreMode::Promo if parsed.total_cents == 3_185 => {
            return Json(rejection(&parsed, "cart_mismatch")).into_response()
        }
        _ => {}
    }
    Json(acceptance(&parsed)).into_response()
}

fn rejection(body: &CheckoutHttpRequest, reason: &str) -> CheckoutHttpResponse {
    CheckoutHttpResponse {
        checkout_key: body.checkout_key.clone(),
        purchase_id: body.purchase_id.clone(),
        order_id: None,
        total_cents: body.total_cents,
        rejected_reason: Some(reason.to_string()),
        receipt_canonical_json: None,
        store_signature: None,
    }
}

fn acceptance(body: &CheckoutHttpRequest) -> CheckoutHttpResponse {
    let order_id = OrderId::generate();
    let cart = core_types::CartBody {
        items: body.items.clone(),
        tax_cents: body.tax_cents,
        promo: body.promo.clone(),
        total_cents: body.total_cents,
        currency: core_types::Currency::parse(&body.currency)
            .unwrap_or_else(|_| core_types::Currency::parse("usd").expect("usd")),
    };
    let canonical = PurchaseId::parse(&body.purchase_id)
        .ok()
        .and_then(|purchase_id| {
            let merchant = core_types::MerchantId::tonys_pizza();
            Receipt::try_new(
                order_id.clone(),
                purchase_id,
                merchant,
                cart,
                PLACEHOLDER_STORE_SIGNATURE.into(),
            )
            .ok()
        })
        .map(|receipt| String::from_utf8_lossy(&receipt.signing_bytes()).into_owned());
    CheckoutHttpResponse {
        checkout_key: body.checkout_key.clone(),
        purchase_id: body.purchase_id.clone(),
        order_id: Some(order_id.to_string()),
        total_cents: body.total_cents,
        rejected_reason: None,
        receipt_canonical_json: canonical,
        store_signature: Some(PLACEHOLDER_STORE_SIGNATURE.into()),
    }
}

async fn sign_route(Json(body): Json<serde_json::Value>) -> Json<serde_json::Value> {
    let merchant = body
        .get("merchant_id")
        .and_then(|value| value.as_str())
        .unwrap_or(core_types::TONYS_PIZZA);
    let id = SignedCartId::generate();
    let cart = SignedCart::try_new(
        id.clone(),
        core_types::MerchantId::parse(merchant)
            .unwrap_or_else(|_| core_types::MerchantId::tonys_pizza()),
        correct_cart(),
        PLACEHOLDER_STORE_SIGNATURE.into(),
    );
    let cart_json = cart
        .as_ref()
        .map(|cart| String::from_utf8_lossy(&cart.signing_bytes()).into_owned())
        .unwrap_or_default();
    Json(serde_json::json!({
        "signed_cart_id": id.as_str(),
        "merchant_id": merchant,
        "items": body.get("items").cloned().unwrap_or(serde_json::json!([])),
        "tax_cents": body.get("tax_cents").cloned().unwrap_or(serde_json::json!(0)),
        "promo": body.get("promo").cloned().unwrap_or(serde_json::Value::Null),
        "total_cents": body.get("total_cents").cloned().unwrap_or(serde_json::json!(0)),
        "currency": body.get("currency").cloned().unwrap_or(serde_json::json!("usd")),
        "store_signature": PLACEHOLDER_STORE_SIGNATURE,
        "cart_json": cart_json,
    }))
}

#[derive(Clone)]
struct MockIntent {
    rows: Arc<Mutex<HashMap<String, MockRow>>>,
}

#[derive(Clone)]
struct MockRow {
    state: PurchaseState,
    attempt_no: i32,
    arm: Arm,
    user_id: String,
    request_id: String,
}

async fn spawn_intent() -> Result<String, String> {
    let mock = MockIntent {
        rows: Arc::new(Mutex::new(HashMap::new())),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|err| err.to_string())?;
    let addr = listener.local_addr().map_err(|err| err.to_string())?;
    let incoming = TcpListenerStream::new(listener);
    tokio::spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(IntentServiceServer::new(mock))
            .serve_with_incoming(incoming)
            .await;
    });
    wait_tcp(addr).await;
    Ok(format!("http://{addr}"))
}

fn row_purchase(id: &str, row: &MockRow) -> Purchase {
    Purchase {
        purchase_id: id.to_string(),
        user_id: row.user_id.clone(),
        request_id: row.request_id.clone(),
        arm: rpc::arm_to_i32(row.arm),
        state: rpc::state_to_i32(row.state),
        attempt_no: row.attempt_no,
        simulated: true,
        agent_cart_total_cents: None,
    }
}

#[tonic::async_trait]
impl IntentService for MockIntent {
    async fn create_purchase(
        &self,
        request: Request<CreatePurchaseRequest>,
    ) -> Result<Response<CreatePurchaseResponse>, Status> {
        let request = request.into_inner();
        let id = PurchaseId::generate();
        let arm = rpc::arm_from_i32(request.arm).unwrap_or(Arm::B);
        let row = MockRow {
            state: PurchaseState::Created,
            attempt_no: 1,
            arm,
            user_id: request.user_id,
            request_id: request.request_id,
        };
        let purchase = row_purchase(id.as_str(), &row);
        self.rows.lock().unwrap().insert(id.to_string(), row);
        Ok(Response::new(CreatePurchaseResponse {
            purchase: Some(purchase),
            idempotent_replay: false,
        }))
    }

    async fn propose_cart(
        &self,
        request: Request<ProposeCartRequest>,
    ) -> Result<Response<ProposeCartResponse>, Status> {
        let request = request.into_inner();
        let example = tonys();
        {
            let mut rows = self.rows.lock().unwrap();
            if let Some(row) = rows.get_mut(&request.purchase_id) {
                row.state = PurchaseState::AwaitingSignature;
            }
        }
        Ok(Response::new(ProposeCartResponse {
            purchase: Some(Purchase {
                purchase_id: request.purchase_id,
                user_id: example.user_id.as_str().into(),
                request_id: example.request_id.as_str().into(),
                arm: rpc::arm_to_i32(Arm::B),
                state: rpc::state_to_i32(PurchaseState::AwaitingSignature),
                attempt_no: 1,
                simulated: true,
                agent_cart_total_cents: None,
            }),
            mandate_id: example.mandate_id.as_str().into(),
            canonical_json: String::from_utf8(example.mandate.canonical_json()).unwrap_or_default(),
            mandate_hash_hex: example.mandate.mandate_hash_hex(),
            webauthn_challenge_b64url: example.mandate.webauthn_challenge_b64url(),
            idempotent_replay: false,
        }))
    }

    async fn sign_mandate(
        &self,
        _request: Request<SignMandateRequest>,
    ) -> Result<Response<SignMandateResponse>, Status> {
        Err(Status::unimplemented("runner does not sign"))
    }

    async fn approve_simulated(
        &self,
        request: Request<ApproveSimulatedRequest>,
    ) -> Result<Response<ApproveSimulatedResponse>, Status> {
        let request = request.into_inner();
        {
            let mut rows = self.rows.lock().unwrap();
            if let Some(row) = rows.get_mut(&request.purchase_id) {
                row.state = PurchaseState::CardIssued;
            }
        }
        Ok(Response::new(ApproveSimulatedResponse {
            purchase: Some(Purchase {
                purchase_id: request.purchase_id,
                user_id: String::new(),
                request_id: String::new(),
                arm: rpc::arm_to_i32(Arm::B),
                state: rpc::state_to_i32(PurchaseState::CardIssued),
                attempt_no: 1,
                simulated: true,
                agent_cart_total_cents: None,
            }),
            idempotent_replay: false,
            error_code: String::new(),
        }))
    }

    async fn list_purchases(
        &self,
        _request: Request<ListPurchasesRequest>,
    ) -> Result<Response<ListPurchasesResponse>, Status> {
        Ok(Response::new(ListPurchasesResponse {
            purchases: vec![],
        }))
    }

    async fn ensure_sim_user(
        &self,
        request: Request<EnsureSimUserRequest>,
    ) -> Result<Response<EnsureSimUserResponse>, Status> {
        Ok(Response::new(EnsureSimUserResponse {
            user_id: request.into_inner().user_id,
            created: true,
        }))
    }

    async fn get_card(
        &self,
        request: Request<GetCardRequest>,
    ) -> Result<Response<GetCardResponse>, Status> {
        let purchase_id = request.into_inner().purchase_id;
        let ready = self
            .rows
            .lock()
            .unwrap()
            .get(&purchase_id)
            .map(|row| {
                matches!(
                    row.state,
                    PurchaseState::CardIssued
                        | PurchaseState::CheckingOut
                        | PurchaseState::Retrying
                )
            })
            .unwrap_or(false);
        if !ready {
            return Err(Status::failed_precondition("card_not_issued"));
        }
        Ok(Response::new(GetCardResponse {
            purchase_id,
            card_id: core_types::canned_card_id().into(),
            pan: CANNED_PAN.into(),
            exp_month: core_types::CANNED_EXP_MONTH,
            exp_year: core_types::CANNED_EXP_YEAR,
            cvc: core_types::CANNED_CVC.into(),
            last4: core_types::CANNED_LAST4.into(),
        }))
    }

    async fn post_receipt(
        &self,
        request: Request<PostReceiptRequest>,
    ) -> Result<Response<PostReceiptResponse>, Status> {
        let request = request.into_inner();
        Ok(Response::new(PostReceiptResponse {
            purchase: Some(Purchase {
                purchase_id: request.purchase_id,
                user_id: String::new(),
                request_id: String::new(),
                arm: rpc::arm_to_i32(Arm::B),
                state: rpc::state_to_i32(PurchaseState::AwaitingReceipt),
                attempt_no: 1,
                simulated: true,
                agent_cart_total_cents: None,
            }),
            check_result: "match".into(),
            check_reason: String::new(),
            idempotent_replay: false,
        }))
    }

    async fn get_purchase(
        &self,
        request: Request<GetPurchaseRequest>,
    ) -> Result<Response<Purchase>, Status> {
        let id = request.into_inner().purchase_id;
        let rows = self.rows.lock().unwrap();
        let row = rows
            .get(&id)
            .cloned()
            .ok_or_else(|| Status::not_found("purchase"))?;
        Ok(Response::new(row_purchase(&id, &row)))
    }

    type WatchPurchaseStream = ReceiverStream<Result<PurchaseEvent, Status>>;

    async fn watch_purchase(
        &self,
        _request: Request<WatchPurchaseRequest>,
    ) -> Result<Response<Self::WatchPurchaseStream>, Status> {
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        drop(tx);
        Ok(Response::new(ReceiverStream::new(rx)))
    }

    async fn report_checkout_cart(
        &self,
        request: Request<ReportCheckoutCartRequest>,
    ) -> Result<Response<ReportCheckoutCartResponse>, Status> {
        let request = request.into_inner();
        let mut purchase = Purchase {
            purchase_id: request.purchase_id,
            user_id: String::new(),
            request_id: String::new(),
            arm: rpc::arm_to_i32(Arm::B),
            state: rpc::state_to_i32(PurchaseState::CardIssued),
            attempt_no: request.attempt_no,
            simulated: true,
            agent_cart_total_cents: Some(request.total_cents),
        };
        if let Some(row) = self.rows.lock().unwrap().get(&purchase.purchase_id) {
            purchase.arm = rpc::arm_to_i32(row.arm);
        }
        Ok(Response::new(ReportCheckoutCartResponse {
            purchase: Some(purchase),
        }))
    }

    async fn begin_registration(
        &self,
        _request: Request<BeginRegistrationRequest>,
    ) -> Result<Response<BeginRegistrationResponse>, Status> {
        Err(Status::unimplemented("auth"))
    }

    async fn finish_registration(
        &self,
        _request: Request<FinishRegistrationRequest>,
    ) -> Result<Response<FinishRegistrationResponse>, Status> {
        Err(Status::unimplemented("auth"))
    }

    async fn begin_authentication(
        &self,
        _request: Request<BeginAuthenticationRequest>,
    ) -> Result<Response<BeginAuthenticationResponse>, Status> {
        Err(Status::unimplemented("auth"))
    }

    async fn finish_authentication(
        &self,
        _request: Request<FinishAuthenticationRequest>,
    ) -> Result<Response<FinishAuthenticationResponse>, Status> {
        Err(Status::unimplemented("auth"))
    }
}
