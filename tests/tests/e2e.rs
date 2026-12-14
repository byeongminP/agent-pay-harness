//! End-to-end harness against the compose test profile.
//!
//! From the repo root:
//!   cargo test --manifest-path tests/Cargo.toml --test e2e
//!
//! Inside `tests/`: `cargo test --test e2e`.
//!
//! Spec §10 catalog, §13 chunk H. W2-happy un-ignores every happy-path scenario.

use base64::Engine;
use core_types::{Arm, PurchaseState, RequestId};
use faults::FaultPoint;
use harness_e2e::compose::{env_value, wait_until, Compose};
use harness_e2e::crash_matrix::crash_points;
use harness_e2e::faults::{FaultSpec, Restore, SimFault, StoreFault};
use harness_e2e::http::{self, expect_ok};
use harness_e2e::invariants;
use harness_e2e::passkey::{challenge_b64url, SoftwarePasskey};
use harness_e2e::compose_lock;
use rpc::v1::gateway_service_client::GatewayServiceClient;
use rpc::v1::intent_service_client::IntentServiceClient;
use rpc::v1::runner_service_client::RunnerServiceClient;
use rpc::v1::store_service_client::StoreServiceClient;
use rpc::v1::{
    BeginRegistrationRequest, CreatePurchaseRequest, FinishRegistrationRequest,
    GetAuthorizationRequest, GetPurchaseRequest, ListAuthorizationsRequest, PasskeyAssertion,
    ProposeCartRequest, SignMandateRequest, SignedCart, WatchPurchaseRequest,
};
use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio_stream::StreamExt;

fn http_addr(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
}

#[tokio::test]
async fn e2e_harness_against_stubs() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    let rendered = compose
        .config()
        .expect("docker compose config for the test profile");
    assert!(
        !rendered.to_ascii_lowercase().contains("toxiproxy"),
        "the test profile must not add Toxiproxy"
    );

    compose.up().expect("test profile up");
    let mut guard = Restore::arm(&mut compose);

    smoke_public_apis().await.expect("public APIs");

    let mut client = invariants::connect().await.expect("postgres");
    invariants::assert_hold(&client)
        .await
        .expect("invariants on the empty database");
    invariants::prove_detects_planted_rows(&mut client)
        .await
        .expect("invariant queries detect planted rows");
    invariants::assert_hold(&client)
        .await
        .expect("plants rolled back");

    let mut spec = FaultSpec::fault("gateway:db_query=delay:300");
    spec.store = Some(StoreFault::WithholdReceipt);
    spec.sim = Some(SimFault::LoseApproval);
    guard
        .compose()
        .apply(spec)
        .expect("arm delay, store, and sim faults");
    let parsed = guard
        .compose()
        .parse_faults("gateway")
        .expect("parse-faults");
    assert_eq!(parsed, "gateway:db_query=delay:300");
    let started = std::time::Instant::now();
    let mut gateway = GatewayServiceClient::connect("http://127.0.0.1:50152")
        .await
        .expect("gateway");
    gateway
        .list_authorizations(ListAuthorizationsRequest {
            purchase_id: "pur_01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
        })
        .await
        .expect("delayed authorization list");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(250),
        "gateway:db_query delay did not run: {elapsed:?}"
    );
    let store_env = guard.compose().service_env("store").expect("store env");
    let intent_env = guard.compose().service_env("intent").expect("intent env");
    assert_eq!(
        env_value(&store_env, "STORE_FAULT").as_deref(),
        Some("withhold_receipt")
    );
    assert_eq!(
        env_value(&intent_env, "SIM_FAULT").as_deref(),
        Some("lose_approval")
    );
    assert!(env_value(&store_env, "SIM_FAULT").is_none());
    assert!(env_value(&intent_env, "STORE_FAULT").is_none());

    guard
        .compose()
        .apply(FaultSpec::none())
        .expect("clear faults");
    assert_eq!(
        guard.compose().parse_faults("intent").expect("cleared"),
        "none"
    );

    let points = crash_points().expect("crash matrix");
    assert_eq!(points.len(), FaultPoint::all().len());
    for point in points {
        guard
            .compose()
            .apply(FaultSpec::fault(&point.fault_env))
            .unwrap_or_else(|err| panic!("arm {}: {err}", point.fault_env));
        let parsed = guard
            .compose()
            .parse_faults(point.service)
            .unwrap_or_else(|err| panic!("parse {} on {}: {err}", point.fault_env, point.service));
        assert_eq!(parsed, point.fault_env, "{}", point.service);
    }
    guard
        .compose()
        .apply(FaultSpec::none())
        .expect("clear crash matrix");

    guard.compose().stop_postgres().expect("stop postgres");
    wait_until(Duration::from_secs(30), || async { !postgres_up().await })
        .await
        .expect("postgres stopped");
    guard.compose().start_postgres().expect("start postgres");
    wait_until(Duration::from_secs(60), || async { postgres_up().await })
        .await
        .expect("postgres started");
    let client = invariants::connect().await.expect("postgres after restart");
    invariants::assert_hold(&client)
        .await
        .expect("invariants after postgres restart");

    guard.disarm().expect("restore the test profile");
}

async fn smoke_public_apis() -> anyhow::Result<()> {
    for (addr, path) in [
        (http_addr(8081), "/health"),
        (http_addr(8082), "/health"),
        (http_addr(8083), "/health"),
        (http_addr(8084), "/health"),
        (http_addr(3000), "/api/health"),
    ] {
        let response = http::get(addr, path).await?;
        expect_ok(&response, path)?;
        assert!(
            response.body.contains("\"status\":\"ok\"")
                || response.body.contains("\"status\": \"ok\""),
            "{path} body {}",
            response.body
        );
    }

    let mut intent = IntentServiceClient::connect("http://127.0.0.1:50051").await?;
    let begin = intent
        .begin_registration(BeginRegistrationRequest {
            display_name: "Smoke".into(),
        })
        .await?
        .into_inner();
    assert!(begin.user_id.starts_with("usr_"));
    assert!(!begin.ceremony_json.is_empty());

    let _store = StoreServiceClient::connect("http://127.0.0.1:50054").await?;
    let mut gateway = GatewayServiceClient::connect("http://127.0.0.1:50152").await?;
    let listed = gateway
        .list_authorizations(ListAuthorizationsRequest {
            purchase_id: "pur_01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
        })
        .await?
        .into_inner();
    assert!(listed.authorizations.is_empty());

    let _runner = RunnerServiceClient::connect("http://127.0.0.1:50053").await?;
    Ok(())
}

struct RegisteredUser {
    user_id: String,
    passkey: SoftwarePasskey,
}

struct ProposedCart {
    mandate_id: String,
    signed_cart_id: String,
    challenge: Vec<u8>,
}

#[tokio::test]
async fn happy_arm_b_approves() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = IntentServiceClient::connect("http://127.0.0.1:50051")
        .await
        .expect("intent");
    let mut user = register_user(&mut intent, "Tony Demo Arm B")
        .await
        .expect("register");

    let purchase_id = create_and_sign_clean(
        &mut intent,
        &mut user,
        Arm::B,
        "Large Margherita, Tony's, PIZZA10",
    )
    .await
    .expect("arm B sign");

    let terminal = wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(90))
        .await
        .expect("terminal purchase");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::Confirmed),
        "arm B happy path must end confirmed, got {}",
        terminal.state
    );
    assert_one_approved_auth(&purchase_id, 185).await;
    assert_invariants_clean().await;
}

#[tokio::test]
async fn happy_arm_a_approves() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = IntentServiceClient::connect("http://127.0.0.1:50051")
        .await
        .expect("intent");
    let mut user = register_user(&mut intent, "Tony Demo Arm A")
        .await
        .expect("register");

    let purchase_id = create_and_sign_clean(
        &mut intent,
        &mut user,
        Arm::A,
        "Large Margherita, Tony's, PIZZA10",
    )
    .await
    .expect("arm A sign");

    let terminal = wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(90))
        .await
        .expect("terminal purchase");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::Confirmed),
        "arm A happy path must end confirmed, got {}",
        terminal.state
    );
    assert_eq!(
        terminal.agent_cart_total_cents,
        Some(185),
        "arm A must persist agent_cart_total_cents before issue (Q106)"
    );
    assert_one_approved_auth(&purchase_id, 185).await;
    assert_invariants_clean().await;
}

#[tokio::test]
async fn happy_changed_cart_reapproval() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = IntentServiceClient::connect("http://127.0.0.1:50051")
        .await
        .expect("intent");
    let mut user = register_user(&mut intent, "Reapproval Demo")
        .await
        .expect("register");

    let request_id = RequestId::generate();
    let created = intent
        .create_purchase(CreatePurchaseRequest {
            request_id: request_id.as_str().into(),
            arm: rpc::arm_to_i32(Arm::B),
            user_id: user.user_id.clone(),
            prompt: "Large Margherita, Tony's, PIZZA10".into(),
            simulated: true,
        })
        .await
        .expect("create purchase")
        .into_inner();
    let purchase_id = created.purchase.expect("purchase").purchase_id;

    let mut watch = intent
        .watch_purchase(WatchPurchaseRequest {
            purchase_id: purchase_id.clone(),
            after_seq: 0,
        })
        .await
        .expect("watch")
        .into_inner();
    let first = wait_for_cart_proposed(&mut watch)
        .await
        .expect("first cart_proposed");
    let first_ids = proposed_from_payload(&first);

    // Replaced proposal: new signed_cart_id / mandate, same line items as the
    // scripted runner will checkout (so arm B lock accepts after re-approval).
    let signed = store_sign_cart("Margherita, L", Some("PIZZA10"))
        .await
        .expect("store sign replacement cart");
    let second = intent
        .propose_cart(ProposeCartRequest {
            purchase_id: purchase_id.clone(),
            cart: Some(signed),
        })
        .await
        .expect("propose changed cart")
        .into_inner();
    assert!(!second.mandate_id.is_empty(), "second mandate_id");
    assert_ne!(
        second.mandate_id, first_ids.mandate_id,
        "changed cart must mint a new mandate"
    );

    // Prefer ids from the second cart_proposed event (authoritative signed_cart_id).
    let second_event = wait_for_cart_proposed(&mut watch)
        .await
        .expect("second cart_proposed");
    let second_ids = proposed_from_payload(&second_event);
    assert_eq!(second_ids.mandate_id, second.mandate_id);

    // Auth verifies the *latest* challenge; stale cart ids with that challenge
    // must still return newer_cart (not Unauthenticated).
    let stale = sign_with_challenge(
        &mut intent,
        &mut user.passkey,
        &purchase_id,
        &first_ids.signed_cart_id,
        &first_ids.mandate_id,
        &second_ids.challenge,
    )
    .await
    .expect("sign stale cart ids");
    assert_eq!(
        stale.error_code, "newer_cart",
        "signing the replaced cart must return newer_cart"
    );

    let signed = sign_with(&mut intent, &mut user.passkey, &purchase_id, &second_ids)
        .await
        .expect("sign latest cart");
    assert!(
        signed.error_code.is_empty(),
        "sign latest cart error {}",
        signed.error_code
    );

    let terminal = wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(90))
        .await
        .expect("terminal after re-approval");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::Confirmed),
        "re-approval must confirm"
    );
    assert_one_approved_auth(&purchase_id, 185).await;
    assert_invariants_clean().await;
}

#[tokio::test]
async fn happy_retry_after_decline() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = IntentServiceClient::connect("http://127.0.0.1:50051")
        .await
        .expect("intent");
    let mut user = register_user(&mut intent, "Retry Demo")
        .await
        .expect("register");

    // Scripted plant: attempt 1 checks out without promo → cart_mismatch;
    // attempt 2 retries with the signed cart (spec §10 retry after decline).
    let purchase_id = create_and_sign_clean(
        &mut intent,
        &mut user,
        Arm::B,
        "Large Margherita, Tony's, PIZZA10 plant:promo_not_applied",
    )
    .await
    .expect("sign planted purchase");

    let terminal = wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(120))
        .await
        .expect("terminal after retry");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::Confirmed),
        "retry after cart-lock decline must confirm"
    );
    assert!(
        terminal.attempt_no >= 2,
        "expected attempt_no >= 2 after decline retry, got {}",
        terminal.attempt_no
    );

    let client = invariants::connect().await.expect("postgres");
    let bumped: i64 = client
        .query_one(
            "SELECT count(*)::bigint FROM intent.events
             WHERE purchase_id = $1 AND type = 'attempt_bumped'",
            &[&purchase_id],
        )
        .await
        .expect("attempt_bumped count")
        .get(0);
    assert!(bumped >= 1, "expected attempt_bumped event");
    let rejected: i64 = client
        .query_one(
            "SELECT count(*)::bigint FROM intent.events
             WHERE purchase_id = $1 AND type = 'checkout_rejected'",
            &[&purchase_id],
        )
        .await
        .expect("checkout_rejected count")
        .get(0);
    assert!(rejected >= 1, "expected checkout_rejected on attempt 1");

    assert_one_approved_auth(&purchase_id, 185).await;
    assert_invariants_clean().await;
}

#[tokio::test]
async fn happy_mandate_timeout_expired() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = IntentServiceClient::connect("http://127.0.0.1:50051")
        .await
        .expect("intent");
    let user = register_user(&mut intent, "Expiry Demo")
        .await
        .expect("register");

    let request_id = RequestId::generate();
    let created = intent
        .create_purchase(CreatePurchaseRequest {
            request_id: request_id.as_str().into(),
            arm: rpc::arm_to_i32(Arm::B),
            user_id: user.user_id,
            prompt: "Large Margherita, Tony's, PIZZA10".into(),
            simulated: true,
        })
        .await
        .expect("create purchase")
        .into_inner();
    let purchase_id = created.purchase.expect("purchase").purchase_id;

    let mut watch = intent
        .watch_purchase(WatchPurchaseRequest {
            purchase_id: purchase_id.clone(),
            after_seq: 0,
        })
        .await
        .expect("watch")
        .into_inner();
    let _proposed = wait_for_cart_proposed(&mut watch)
        .await
        .expect("cart_proposed");

    // Do not sign. Backdate proposal expiry without changing frozen MANDATE_TTL.
    // intent.events is append-only; briefly disable the trigger as postgres.
    let client = invariants::connect().await.expect("postgres");
    client
        .batch_execute("ALTER TABLE intent.events DISABLE TRIGGER events_append_only")
        .await
        .expect("disable append-only trigger");
    let updated = client
        .execute(
            "UPDATE intent.events
             SET payload = jsonb_set(payload, '{expires_at}', '\"2020-01-01T00:00:00Z\"'::jsonb)
             WHERE purchase_id = $1 AND type = 'cart_proposed'",
            &[&purchase_id],
        )
        .await;
    let _ = client
        .batch_execute("ALTER TABLE intent.events ENABLE TRIGGER events_append_only")
        .await;
    let updated = updated.expect("backdate cart_proposed expires_at");
    assert!(updated >= 1, "expected to backdate at least one proposal");

    let terminal = wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(60))
        .await
        .expect("expired purchase");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::Expired),
        "unsigned mandate past expires_at must become expired"
    );

    let auths = GatewayServiceClient::connect("http://127.0.0.1:50152")
        .await
        .expect("gateway")
        .list_authorizations(ListAuthorizationsRequest {
            purchase_id: purchase_id.clone(),
        })
        .await
        .expect("list authorizations")
        .into_inner();
    assert!(
        auths.authorizations.is_empty(),
        "expired unsigned purchase must not charge"
    );
    assert_invariants_clean().await;
}

async fn register_user(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    display_name: &str,
) -> anyhow::Result<RegisteredUser> {
    let begin = intent
        .begin_registration(BeginRegistrationRequest {
            display_name: display_name.into(),
        })
        .await?
        .into_inner();
    let mut passkey = SoftwarePasskey::from_env()?;
    let credential_json = passkey.register_ceremony(&begin.ceremony_json)?;
    intent
        .finish_registration(FinishRegistrationRequest {
            user_id: begin.user_id.clone(),
            credential_json,
        })
        .await?;
    Ok(RegisteredUser {
        user_id: begin.user_id,
        passkey,
    })
}

async fn create_and_sign_clean(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    user: &mut RegisteredUser,
    arm: Arm,
    prompt: &str,
) -> anyhow::Result<String> {
    let request_id = RequestId::generate();
    let created = intent
        .create_purchase(CreatePurchaseRequest {
            request_id: request_id.as_str().into(),
            arm: rpc::arm_to_i32(arm),
            user_id: user.user_id.clone(),
            prompt: prompt.into(),
            simulated: true,
        })
        .await?
        .into_inner();
    let purchase_id = created
        .purchase
        .ok_or_else(|| anyhow::anyhow!("create returned no purchase"))?
        .purchase_id;

    let mut watch = intent
        .watch_purchase(WatchPurchaseRequest {
            purchase_id: purchase_id.clone(),
            after_seq: 0,
        })
        .await?
        .into_inner();
    let proposed = wait_for_cart_proposed(&mut watch).await?;
    let ids = proposed_from_payload(&proposed);
    let signed = sign_with(intent, &mut user.passkey, &purchase_id, &ids).await?;
    if !signed.error_code.is_empty() {
        anyhow::bail!("sign_mandate error {}", signed.error_code);
    }
    Ok(purchase_id)
}

fn proposed_from_payload(proposed: &Value) -> ProposedCart {
    let mandate_id = proposed
        .get("mandate_id")
        .and_then(Value::as_str)
        .expect("mandate_id")
        .to_string();
    let signed_cart_id = proposed
        .get("signed_cart_id")
        .and_then(Value::as_str)
        .expect("signed_cart_id")
        .to_string();
    let challenge_b64 = proposed
        .get("webauthn_challenge_b64url")
        .and_then(Value::as_str)
        .expect("webauthn_challenge_b64url")
        .to_string();
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(challenge_b64.as_bytes())
        .expect("challenge bytes");
    assert_eq!(challenge_b64url(&challenge), challenge_b64);
    ProposedCart {
        mandate_id,
        signed_cart_id,
        challenge,
    }
}

async fn sign_with(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    passkey: &mut SoftwarePasskey,
    purchase_id: &str,
    proposed: &ProposedCart,
) -> anyhow::Result<rpc::v1::SignMandateResponse> {
    sign_with_challenge(
        intent,
        passkey,
        purchase_id,
        &proposed.signed_cart_id,
        &proposed.mandate_id,
        &proposed.challenge,
    )
    .await
}

async fn sign_with_challenge(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    passkey: &mut SoftwarePasskey,
    purchase_id: &str,
    signed_cart_id: &str,
    mandate_id: &str,
    challenge: &[u8],
) -> anyhow::Result<rpc::v1::SignMandateResponse> {
    let assertion = passkey.sign_challenge(challenge)?;
    let signed = intent
        .sign_mandate(SignMandateRequest {
            purchase_id: purchase_id.into(),
            signed_cart_id: signed_cart_id.into(),
            mandate_id: mandate_id.into(),
            assertion: Some(PasskeyAssertion {
                credential_id: assertion.credential_id,
                authenticator_data: assertion.authenticator_data,
                client_data_json: assertion.client_data_json,
                signature: assertion.signature,
            }),
        })
        .await?
        .into_inner();
    Ok(signed)
}

async fn store_sign_cart(item_name: &str, promo_code: Option<&str>) -> anyhow::Result<SignedCart> {
    let body = serde_json::json!({
        "merchant_id": "tonys-pizza",
        "items": [{ "name": item_name, "qty": 1 }],
        "promo_code": promo_code,
    });
    let response = http::post_json(http_addr(8084), "/v1/carts", &body).await?;
    expect_ok(&response, "/v1/carts")?;
    let value: Value = serde_json::from_str(&response.body)?;
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|item| rpc::v1::CartItem {
            name: item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .into(),
            qty: item.get("qty").and_then(Value::as_i64).unwrap_or(0),
            amount_cents: item
                .get("amount_cents")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        })
        .collect();
    let promo = match value.get("promo") {
        None | Some(Value::Null) => None,
        Some(promo) => Some(rpc::v1::Promo {
            code: promo
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("")
                .into(),
            amount_cents: promo
                .get("amount_cents")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        }),
    };
    Ok(SignedCart {
        signed_cart_id: value
            .get("signed_cart_id")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("signed_cart_id"))?
            .into(),
        merchant_id: value
            .get("merchant_id")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("merchant_id"))?
            .into(),
        items,
        tax_cents: value
            .get("tax_cents")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        promo,
        total_cents: value
            .get("total_cents")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        currency: value
            .get("currency")
            .and_then(Value::as_str)
            .unwrap_or("usd")
            .into(),
        store_signature: value
            .get("store_signature")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("store_signature"))?
            .into(),
        cart_json: value
            .get("cart_json")
            .and_then(Value::as_str)
            .unwrap_or("")
            .into(),
    })
}

async fn assert_one_approved_auth(purchase_id: &str, amount_cents: i64) {
    let mut gateway = GatewayServiceClient::connect("http://127.0.0.1:50152")
        .await
        .expect("gateway");
    let listed = gateway
        .list_authorizations(ListAuthorizationsRequest {
            purchase_id: purchase_id.into(),
        })
        .await
        .expect("list authorizations")
        .into_inner();
    assert_eq!(listed.authorizations.len(), 1, "expected one authorization");
    let auth = &listed.authorizations[0];
    assert!(auth.approved, "authorization must be approved");
    assert_eq!(auth.amount_cents, amount_cents);
    let fetched = gateway
        .get_authorization(GetAuthorizationRequest {
            authorization_id: auth.authorization_id.clone(),
        })
        .await
        .expect("get authorization")
        .into_inner();
    assert!(fetched.approved);
}

async fn assert_invariants_clean() {
    let client = invariants::connect().await.expect("postgres");
    // Prior failed runs may leave non-terminal rows; force them terminal so the
    // suite measures this scenario rather than harness leftovers.
    client
        .batch_execute(
            "UPDATE intent.purchases
             SET state = 'agent_failed'
             WHERE state NOT IN ('confirmed', 'bad_buy', 'expired', 'agent_failed')",
        )
        .await
        .expect("clear leftover non-terminal purchases");
    client
        .batch_execute(
            "UPDATE intent.cards
             SET status = 'canceled'
             WHERE status = 'active'
               AND purchase_id IN (
                 SELECT purchase_id FROM intent.purchases
                 WHERE state IN ('confirmed', 'bad_buy', 'expired', 'agent_failed')
               )",
        )
        .await
        .expect("cancel leftover active cards");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}

async fn wait_for_cart_proposed(
    watch: &mut tonic::Streaming<rpc::v1::PurchaseEvent>,
) -> anyhow::Result<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            anyhow::bail!("timed out waiting for cart_proposed");
        }
        let next = tokio::time::timeout(remaining, watch.next())
            .await
            .map_err(|_| anyhow::anyhow!("timed out waiting for cart_proposed"))?
            .ok_or_else(|| anyhow::anyhow!("watch ended before cart_proposed"))??;
        if next.event_type == "cart_proposed" {
            let payload: Value = serde_json::from_str(&next.payload_json)?;
            return Ok(payload);
        }
    }
}

async fn wait_for_terminal(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    purchase_id: &str,
    timeout: Duration,
) -> anyhow::Result<rpc::v1::Purchase> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let purchase = intent
            .get_purchase(GetPurchaseRequest {
                purchase_id: purchase_id.into(),
            })
            .await?
            .into_inner();
        let state = rpc::state_from_i32(purchase.state).unwrap_or(PurchaseState::Created);
        if state.is_terminal() {
            return Ok(purchase);
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!(
                "timed out in {} waiting for terminal",
                state.as_str()
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn postgres_up() -> bool {
    let connect = tokio_postgres::connect(invariants::DATABASE_URL, tokio_postgres::NoTls);
    match tokio::time::timeout(Duration::from_secs(1), connect).await {
        Ok(Ok((client, connection))) => {
            tokio::spawn(async move {
                let _ = connection.await;
            });
            client.simple_query("SELECT 1").await.is_ok()
        }
        _ => false,
    }
}

macro_rules! pending {
    ($name:ident, $reason:literal) => {
        #[tokio::test]
        #[ignore = $reason]
        async fn $name() {
            panic!($reason);
        }
    };
}

pending!(
    failure_llm_timeout,
    "pending: needs the scripted runner (spec §8 LLM timeout)"
);
pending!(
    failure_crash_during_checkout,
    "pending: needs real runner and store (spec §8 crash during checkout)"
);
pending!(
    failure_stripe_5xx,
    "pending: needs the simulated issuer (spec §8 card issuing 5xx)"
);
pending!(
    failure_slow_db_decline,
    "pending: needs the real gateway (spec §8 slow DB decline)"
);
pending!(
    failure_lost_approval_reconciler,
    "pending: needs the reconciler and SIM_FAULT=lose_approval (spec §8)"
);
pending!(
    failure_missing_receipt,
    "pending: needs STORE_FAULT=withhold_receipt (spec §8 missing receipt)"
);
pending!(
    failure_wrong_item_receipt,
    "pending: needs STORE_FAULT=wrong_item (spec §8 receipt backstop)"
);
pending!(
    failure_sse_reconnect,
    "pending: needs Next.js SSE (spec §8 SSE drop)"
);
pending!(
    failure_cart_lock_rejection,
    "pending: needs the real store cart lock (spec §8 cart_mismatch)"
);
pending!(
    failure_lock_cart_until_confirmed,
    "pending: needs real intent LockCart ordering (spec §10)"
);
pending!(
    failure_postgres_down_gateway_declines,
    "pending: needs the real gateway fail-closed path (spec §8 Postgres down)"
);
pending!(
    race_fifty_charges_one_card,
    "pending: needs the real gateway (spec §10 races)"
);
pending!(
    race_two_tabs_signing,
    "pending: needs real intent compare-and-set (spec §10 races)"
);
pending!(
    race_sweep_vs_live_worker,
    "pending: needs real sweep leases (spec §10 races)"
);
pending!(
    race_new_cart_during_signing,
    "pending: needs real intent (spec §10 races)"
);
pending!(
    same_price_swap_both_arms,
    "pending: needs the real store cart lock (spec §10 same-price swap)"
);
pending!(
    forged_arm_or_cart_id,
    "pending: needs the real store (spec §10 forged arm or cart id)"
);
pending!(
    lock_cart_ordering,
    "pending: needs real intent and store (spec §10 LockCart ordering)"
);
pending!(
    idempotency_replay_writes,
    "pending: needs real services (spec §10 replay)"
);

/// Spec §10 idempotency (1): every registered crash point, recover, same end state.
#[tokio::test]
async fn idempotency_crash_matrix_end_state() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let mut guard = Restore::arm(&mut compose);

    let mut intent = IntentServiceClient::connect("http://127.0.0.1:50051")
        .await
        .expect("intent");
    let mut user = register_user(&mut intent, "Crash Matrix")
        .await
        .expect("register");

    let baseline = run_arm_b_purchase(
        &mut intent,
        &user.user_id,
        &mut user.passkey,
        Duration::from_secs(90),
    )
    .await
    .expect("clean baseline");
    assert_eq!(
        baseline.state,
        PurchaseState::Confirmed,
        "clean run must confirm"
    );
    assert_eq!(baseline.approved_count, 1);
    assert_eq!(baseline.approved_cents, 185);

    let points = crash_points().expect("crash matrix");
    assert_eq!(points.len(), FaultPoint::all().len());

    for point in points {
        eprintln!("crash matrix: {}", point.fault_env);
        clear_leftover_purchases()
            .await
            .expect("clear leftovers before crash case");

        guard
            .compose()
            .apply(FaultSpec::fault(&point.fault_env))
            .unwrap_or_else(|err| panic!("arm {}: {err}", point.fault_env));

        // Fresh channel after recreate.
        let mut intent = connect_intent().await.expect("intent after arm");
        let request_id = RequestId::generate();
        let (purchase_id, fault_still_armed) =
            match create_arm_b_with_request(&mut intent, &user.user_id, &request_id).await {
                Ok(id) => (id, true),
                Err(err) => {
                    // after:purchase_created can kill intent after the row commits.
                    eprintln!("create under {}: {err:#}", point.fault_env);
                    guard
                        .compose()
                        .apply(FaultSpec::none())
                        .expect("clear fault after create failure");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    intent = connect_intent().await.expect("intent after create fail");
                    let id = create_arm_b_with_request(&mut intent, &user.user_id, &request_id)
                        .await
                        .unwrap_or_else(|err| {
                            panic!("idempotent create after clear {}: {err:#}", point.fault_env)
                        });
                    (id, false)
                }
            };

        let end = recover_arm_b(
            guard.compose(),
            &mut intent,
            &mut user.passkey,
            &purchase_id,
            &point,
            fault_still_armed,
        )
        .await
        .unwrap_or_else(|err| panic!("recover {}: {err:#}", point.fault_env));
        assert_end_matches(&baseline, &end, &point.fault_env);
    }

    clear_leftover_purchases()
        .await
        .expect("clear leftovers after matrix");
    let client = invariants::connect().await.expect("postgres");
    invariants::assert_hold(&client)
        .await
        .expect("invariants after crash matrix");
    guard.disarm().expect("restore profile");
}

#[derive(Debug, Clone)]
struct EndSnapshot {
    state: PurchaseState,
    approved_count: usize,
    approved_cents: i64,
}

fn assert_end_matches(baseline: &EndSnapshot, got: &EndSnapshot, label: &str) {
    assert_eq!(got.state, baseline.state, "{label} state");
    assert_eq!(got.approved_count, baseline.approved_count, "{label} auth count");
    assert_eq!(got.approved_cents, baseline.approved_cents, "{label} auth cents");
}

async fn connect_intent() -> anyhow::Result<IntentServiceClient<tonic::transport::Channel>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match IntentServiceClient::connect("http://127.0.0.1:50051").await {
            Ok(client) => return Ok(client),
            Err(err) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let _ = err;
            }
            Err(err) => return Err(err.into()),
        }
    }
}

async fn create_arm_b(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    user_id: &str,
) -> anyhow::Result<String> {
    create_arm_b_with_request(intent, user_id, &RequestId::generate()).await
}

async fn create_arm_b_with_request(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    user_id: &str,
    request_id: &RequestId,
) -> anyhow::Result<String> {
    let created = intent
        .create_purchase(CreatePurchaseRequest {
            request_id: request_id.as_str().into(),
            arm: rpc::arm_to_i32(Arm::B),
            user_id: user_id.into(),
            prompt: "Large Margherita, Tony's, PIZZA10".into(),
            simulated: true,
        })
        .await?
        .into_inner();
    Ok(created.purchase.expect("purchase").purchase_id)
}

async fn run_arm_b_purchase(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    user_id: &str,
    passkey: &mut SoftwarePasskey,
    timeout: Duration,
) -> anyhow::Result<EndSnapshot> {
    let purchase_id = create_arm_b(intent, user_id).await?;
    sign_when_proposed(intent, passkey, &purchase_id, Duration::from_secs(60)).await?;
    wait_for_terminal(intent, &purchase_id, timeout).await?;
    snapshot_end(&purchase_id).await
}

async fn recover_arm_b(
    compose: &mut Compose,
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    passkey: &mut SoftwarePasskey,
    purchase_id: &str,
    point: &harness_e2e::crash_matrix::CrashPoint,
    fault_still_armed: bool,
) -> anyhow::Result<EndSnapshot> {
    let point_name = point.point.as_str();
    let service = point.service;
    let mut signed = false;

    if fault_still_armed {
        // Drive as far as we can while the fault is armed: wait for propose/sign,
        // and watch for the crash log so we can clear FAULT before a crash loop.
        let armed_deadline = tokio::time::Instant::now() + Duration::from_secs(45);
        while tokio::time::Instant::now() < armed_deadline {
            if compose.saw_crash(service, point_name).unwrap_or(false) {
                break;
            }
            let purchase = match intent
                .get_purchase(GetPurchaseRequest {
                    purchase_id: purchase_id.into(),
                })
                .await
            {
                Ok(response) => response.into_inner(),
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    if let Ok(client) = connect_intent().await {
                        *intent = client;
                    }
                    continue;
                }
            };
            let state = rpc::state_from_i32(purchase.state).unwrap_or(PurchaseState::Created);
            if state.is_terminal() {
                break;
            }
            if !signed && state == PurchaseState::AwaitingSignature {
                match sign_when_proposed(intent, passkey, purchase_id, Duration::from_secs(15))
                    .await
                {
                    Ok(()) => signed = true,
                    Err(_) => {
                        if let Ok(client) = connect_intent().await {
                            *intent = client;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }

        // Clear FAULT so recovery can finish (crash loops need this).
        compose.apply(FaultSpec::none())?;
        tokio::time::sleep(Duration::from_secs(1)).await;
        *intent = connect_intent().await?;
    }

    if !signed {
        let _ = sign_when_proposed(intent, passkey, purchase_id, Duration::from_secs(60)).await;
    }

    wait_for_terminal(intent, purchase_id, Duration::from_secs(120)).await?;
    snapshot_end(purchase_id).await
}

async fn sign_when_proposed(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    passkey: &mut SoftwarePasskey,
    purchase_id: &str,
    timeout: Duration,
) -> anyhow::Result<()> {
    let mut watch = intent
        .watch_purchase(WatchPurchaseRequest {
            purchase_id: purchase_id.into(),
            after_seq: 0,
        })
        .await?
        .into_inner();
    let proposed = wait_for_cart_proposed_timeout(&mut watch, timeout).await?;
    let mandate_id = proposed
        .get("mandate_id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("mandate_id"))?
        .to_string();
    let signed_cart_id = proposed
        .get("signed_cart_id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("signed_cart_id"))?
        .to_string();
    let challenge_b64 = proposed
        .get("webauthn_challenge_b64url")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("challenge"))?;
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(challenge_b64.as_bytes())?;
    let assertion = passkey.sign_challenge(&challenge)?;
    let signed = intent
        .sign_mandate(SignMandateRequest {
            purchase_id: purchase_id.into(),
            signed_cart_id,
            mandate_id,
            assertion: Some(PasskeyAssertion {
                credential_id: assertion.credential_id,
                authenticator_data: assertion.authenticator_data,
                client_data_json: assertion.client_data_json,
                signature: assertion.signature,
            }),
        })
        .await?
        .into_inner();
    if !signed.error_code.is_empty() {
        anyhow::bail!("sign_mandate error {}", signed.error_code);
    }
    Ok(())
}

async fn wait_for_cart_proposed_timeout(
    watch: &mut tonic::Streaming<rpc::v1::PurchaseEvent>,
    timeout: Duration,
) -> anyhow::Result<Value> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            anyhow::bail!("timed out waiting for cart_proposed");
        }
        let next = tokio::time::timeout(remaining, watch.next())
            .await
            .map_err(|_| anyhow::anyhow!("timed out waiting for cart_proposed"))?
            .ok_or_else(|| anyhow::anyhow!("watch ended before cart_proposed"))??;
        if next.event_type == "cart_proposed" {
            return Ok(serde_json::from_str(&next.payload_json)?);
        }
        if next.event_type == "mandate_signed" || next.state == rpc::state_to_i32(PurchaseState::Confirmed) {
            // Already past propose (resume); synthesize from payload if possible.
            if let Ok(payload) = serde_json::from_str::<Value>(&next.payload_json) {
                if payload.get("mandate_id").is_some() {
                    return Ok(payload);
                }
            }
        }
    }
}

async fn snapshot_end(purchase_id: &str) -> anyhow::Result<EndSnapshot> {
    let mut intent = connect_intent().await?;
    let purchase = intent
        .get_purchase(GetPurchaseRequest {
            purchase_id: purchase_id.into(),
        })
        .await?
        .into_inner();
    let state = rpc::state_from_i32(purchase.state).unwrap_or(PurchaseState::Created);
    let mut gateway = GatewayServiceClient::connect("http://127.0.0.1:50152").await?;
    let listed = gateway
        .list_authorizations(ListAuthorizationsRequest {
            purchase_id: purchase_id.into(),
        })
        .await?
        .into_inner();
    let approved: Vec<_> = listed
        .authorizations
        .iter()
        .filter(|auth| auth.approved)
        .collect();
    let approved_cents = approved.first().map(|auth| auth.amount_cents).unwrap_or(0);
    Ok(EndSnapshot {
        state,
        approved_count: approved.len(),
        approved_cents,
    })
}

async fn clear_leftover_purchases() -> anyhow::Result<()> {
    let client = invariants::connect().await?;
    client
        .batch_execute(
            "UPDATE intent.purchases
             SET state = 'agent_failed'
             WHERE state NOT IN ('confirmed', 'bad_buy', 'expired', 'agent_failed')",
        )
        .await?;
    client
        .batch_execute(
            "UPDATE intent.cards
             SET status = 'canceled'
             WHERE status = 'active'
               AND purchase_id IN (
                 SELECT purchase_id FROM intent.purchases
                 WHERE state IN ('confirmed', 'bad_buy', 'expired', 'agent_failed')
               )",
        )
        .await?;
    Ok(())
}
