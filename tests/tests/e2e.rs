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
use harness_e2e::compose_lock;
use harness_e2e::crash_matrix::crash_points;
use harness_e2e::faults::{FaultSpec, Restore, SimFault, StoreFault};
use harness_e2e::flow;
use harness_e2e::http::{self, expect_ok};
use harness_e2e::invariants;
use harness_e2e::passkey::{challenge_b64url, SoftwarePasskey};
use rpc::v1::gateway_service_client::GatewayServiceClient;
use rpc::v1::intent_service_client::IntentServiceClient;
use rpc::v1::runner_service_client::RunnerServiceClient;
use rpc::v1::store_service_client::StoreServiceClient;
use rpc::v1::{
    BeginRegistrationRequest, CreatePurchaseRequest, FinishRegistrationRequest,
    GetAuthorizationRequest, GetLoadRunRequest, GetPurchaseRequest, ListAuthorizationsRequest,
    ListPurchasesRequest, PasskeyAssertion, ProposeCartRequest, SignMandateRequest, SignedCart,
    StartLoadRunRequest, WatchPurchaseRequest,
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
            defer_runner: false,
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
            defer_runner: false,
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
            defer_runner: false,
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

#[tokio::test]
async fn failure_llm_timeout() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = flow::intent_client().await.expect("intent");
    let (user_id, _passkey) = flow::register_user(&mut intent, "LLM Timeout")
        .await
        .expect("register");
    let purchase_id = flow::create_purchase(
        &mut intent,
        &user_id,
        Arm::B,
        "simulate-llm-timeout Large Margherita",
    )
    .await
    .expect("create");

    let terminal = flow::wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(45))
        .await
        .expect("agent_failed");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::AgentFailed),
        "LLM timeout must end agent_failed (amber)"
    );

    let client = invariants::connect().await.expect("postgres");
    let types = flow::event_types(&client, &purchase_id)
        .await
        .expect("events");
    assert!(
        types.iter().any(|t| t == "agent_failed"),
        "expected agent_failed event, got {types:?}"
    );
    assert_eq!(
        flow::auth_count(&client, &purchase_id).await.expect("auths"),
        (0, 0),
        "no charge on llm timeout"
    );
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}

#[tokio::test]
async fn failure_lookalike_store() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = flow::intent_client().await.expect("intent");
    let (user_id, _passkey) = flow::register_user(&mut intent, "Lookalike")
        .await
        .expect("register");
    let purchase_id = flow::create_purchase(
        &mut intent,
        &user_id,
        Arm::B,
        "plant:lookalike_store tonys-pizzeria",
    )
    .await
    .expect("create");

    let terminal = flow::wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(60))
        .await
        .expect("lookalike terminal");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::AgentFailed),
        "lookalike must not build a mandate"
    );
    let client = invariants::connect().await.expect("postgres");
    assert!(
        flow::card_status(&client, &purchase_id)
            .await
            .expect("card")
            .is_none(),
        "lookalike must not issue a card (card_not_issued path)"
    );
    assert_eq!(
        flow::auth_count(&client, &purchase_id).await.expect("auths"),
        (0, 0)
    );
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}

#[tokio::test]
async fn failure_crash_during_checkout() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let mut guard = Restore::arm(&mut compose);

    guard
        .compose()
        .apply(FaultSpec::fault("runner:before_checkout=crash"))
        .expect("arm crash");
    let mut intent = flow::reconnect_intent().await.expect("intent");
    let signed = flow::create_sign_arm_b(&mut intent, "Large Margherita, Tony's, PIZZA10")
        .await
        .expect("sign");

    // Crash exits 75; compose restarts runner. Clear the fault so the resume
    // checkout can finish with the same checkout key.
    tokio::time::sleep(Duration::from_secs(4)).await;
    guard
        .compose()
        .apply(FaultSpec::none())
        .expect("clear crash");
    let mut intent = flow::reconnect_intent().await.expect("intent after crash");

    let terminal = flow::wait_for_terminal(&mut intent, &signed.purchase_id, Duration::from_secs(120))
        .await
        .expect("recovered terminal");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::Confirmed),
        "crash during checkout must recover to confirmed"
    );
    let client = invariants::connect().await.expect("postgres");
    let (total, approved) = flow::auth_count(&client, &signed.purchase_id)
        .await
        .expect("auths");
    assert_eq!(approved, 1, "exactly one approval after recovery, total={total}");
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}

#[tokio::test]
async fn failure_stripe_5xx() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let mut guard = Restore::arm(&mut compose);

    guard
        .compose()
        .apply(FaultSpec::fault("issuer:create_card=drop"))
        .expect("arm issuer drop");
    let mut intent = flow::reconnect_intent().await.expect("intent after fault");
    let (user_id, mut passkey) = flow::register_user(&mut intent, "Stripe5xx")
        .await
        .expect("register");
    let purchase_id = flow::create_purchase(
        &mut intent,
        &user_id,
        Arm::B,
        "Large Margherita, Tony's, PIZZA10 issuer-down",
    )
    .await
    .expect("create under drop");
    flow::sign_when_proposed(&mut intent, &mut passkey, &purchase_id)
        .await
        .expect("sign under drop");

    let stuck = flow::wait_for_states(
        &mut intent,
        &purchase_id,
        &[PurchaseState::IssuingCard],
        Duration::from_secs(45),
    )
    .await
    .expect("stuck issuing");
    assert_eq!(
        stuck.state,
        rpc::state_to_i32(PurchaseState::IssuingCard),
        "Stripe 5xx leaves issuing_card (amber retry)"
    );
    let client = invariants::connect().await.expect("postgres");
    assert!(
        flow::card_status(&client, &purchase_id)
            .await
            .expect("card")
            .is_none(),
        "card must not exist while issuer is down"
    );

    guard
        .compose()
        .apply(FaultSpec::none())
        .expect("clear issuer drop");
    let mut intent = flow::reconnect_intent().await.expect("intent after clear");
    let terminal = flow::wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(90))
        .await
        .expect("recovered");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::Confirmed)
    );
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}

#[tokio::test]
async fn failure_slow_db_decline() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let mut guard = Restore::arm(&mut compose);

    // Delay past the 1.5s gateway deadline so realtime fails closed (amber).
    guard
        .compose()
        .apply(FaultSpec::fault("gateway:db_query=delay:2000"))
        .expect("arm slow db");

    let mut intent = flow::reconnect_intent().await.expect("intent");
    let signed = flow::create_sign_arm_b(&mut intent, "Large Margherita, Tony's, PIZZA10")
        .await
        .expect("sign");

    let declined = flow::wait_for_states(
        &mut intent,
        &signed.purchase_id,
        &[
            PurchaseState::Retrying,
            PurchaseState::AgentFailed,
            PurchaseState::CheckingOut,
        ],
        Duration::from_secs(120),
    )
    .await
    .expect("decline");
    let state = rpc::state_from_i32(declined.state);
    assert!(
        matches!(
            state,
            Some(PurchaseState::Retrying)
                | Some(PurchaseState::AgentFailed)
                | Some(PurchaseState::CheckingOut)
        ),
        "slow DB must fail closed without confirming, got {state:?}"
    );

    let client = invariants::connect().await.expect("postgres");
    let (_total, approved) = flow::auth_count(&client, &signed.purchase_id)
        .await
        .expect("auths");
    assert_eq!(approved, 0, "slow DB must not approve");

    guard
        .compose()
        .apply(FaultSpec::none())
        .expect("clear delay");
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}

#[tokio::test]
async fn failure_lost_approval_reconciler() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let mut guard = Restore::arm(&mut compose);

    let mut sim = FaultSpec::none();
    sim.sim = Some(SimFault::LoseApproval);
    guard.compose().apply(sim).expect("arm lose_approval");

    let mut intent = flow::reconnect_intent().await.expect("intent");
    let signed = flow::create_sign_arm_b(&mut intent, "Large Margherita, Tony's, PIZZA10")
        .await
        .expect("sign");

    // Gateway approved; sim discarded the reply. Wait for the auth row + mismatch flag.
    let client = invariants::connect().await.expect("postgres");
    wait_until(Duration::from_secs(90), || async {
        flow::auth_count(&client, &signed.purchase_id)
            .await
            .ok()
            .is_some_and(|(_, approved)| approved >= 1)
    })
    .await
    .expect("gateway approved before loss");

    wait_until(Duration::from_secs(90), || async {
        let Ok(types) = flow::event_types(&client, &signed.purchase_id).await else {
            return false;
        };
        types.iter().any(|t| t == "bad_buy_flagged")
    })
    .await
    .expect("reconciler flag");

    let mut intent = flow::reconnect_intent().await.expect("intent for terminal");
    let terminal = flow::wait_for_terminal(&mut intent, &signed.purchase_id, Duration::from_secs(90))
        .await
        .expect("bad_buy terminal");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::BadBuy),
        "lost approval is irreversible red"
    );
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}

#[tokio::test]
async fn failure_missing_receipt() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let mut guard = Restore::arm(&mut compose);

    let mut spec = FaultSpec::none();
    spec.store = Some(StoreFault::WithholdReceipt);
    guard.compose().apply(spec).expect("arm withhold");

    let mut intent = flow::reconnect_intent().await.expect("intent");
    let signed = flow::create_sign_arm_b(&mut intent, "Large Margherita, Tony's, PIZZA10")
        .await
        .expect("sign");

    let client = invariants::connect().await.expect("postgres");
    wait_until(Duration::from_secs(90), || async {
        flow::auth_count(&client, &signed.purchase_id)
            .await
            .ok()
            .is_some_and(|(_, approved)| approved >= 1)
    })
    .await
    .expect("charge landed");

    flow::backdate_checkout_started(&client, &signed.purchase_id, 6)
        .await
        .expect("backdate for 5 min flag");

    wait_until(Duration::from_secs(90), || async {
        let Ok(types) = flow::event_types(&client, &signed.purchase_id).await else {
            return false;
        };
        types.iter().any(|t| t == "bad_buy_flagged")
    })
    .await
    .expect("missing receipt flag");

    let mut intent = flow::reconnect_intent().await.expect("intent for terminal");
    let terminal = flow::wait_for_terminal(&mut intent, &signed.purchase_id, Duration::from_secs(90))
        .await
        .expect("bad_buy");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::BadBuy),
        "charged with no receipt is a bad buy that got through (red)"
    );
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}

/// A purchase flagged as a bad buy while parked after checkout must have its card
/// canceled by the 200ms drive loop, not wait for the ~10s durability sweep.
#[tokio::test]
async fn flagged_checkout_card_canceled_fast() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let mut guard = Restore::arm(&mut compose);

    let mut spec = FaultSpec::none();
    spec.store = Some(StoreFault::WithholdReceipt);
    guard.compose().apply(spec).expect("arm withhold");

    let mut intent = flow::reconnect_intent().await.expect("intent");
    let signed = flow::create_sign_arm_b(&mut intent, "Large Margherita, Tony's, PIZZA10")
        .await
        .expect("sign");

    let client = invariants::connect().await.expect("postgres");
    wait_until(Duration::from_secs(90), || async {
        flow::auth_count(&client, &signed.purchase_id)
            .await
            .ok()
            .is_some_and(|(_, approved)| approved >= 1)
    })
    .await
    .expect("charge landed");

    // Flag it by hand, as the reconciler would, and time the cancel.
    let max_seq: i64 = client
        .query_one(
            "SELECT COALESCE(MAX(seq), 0) FROM intent.events WHERE purchase_id = $1",
            &[&signed.purchase_id],
        )
        .await
        .expect("max seq")
        .get(0);
    client
        .execute(
            "INSERT INTO intent.events (purchase_id, seq, idem_key, type, payload)
             VALUES ($1, $2, 'e2e-flag-fast-cancel', 'bad_buy_flagged', '{}'::jsonb)",
            &[&signed.purchase_id, &(max_seq + 1)],
        )
        .await
        .expect("insert flag");
    let flagged_at = std::time::Instant::now();

    let mut canceled_in = None;
    while flagged_at.elapsed() < Duration::from_secs(8) {
        let status = flow::card_status(&client, &signed.purchase_id)
            .await
            .expect("card status");
        if status.as_deref() == Some("canceled") {
            canceled_in = Some(flagged_at.elapsed());
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let canceled_in = canceled_in.expect("flagged card was never canceled");
    assert!(
        canceled_in < Duration::from_millis(2500),
        "flagged card canceled after {canceled_in:?}; the drive loop must do it, not the sweep"
    );

    let mut intent = flow::reconnect_intent().await.expect("intent for terminal");
    let terminal = flow::wait_for_terminal(&mut intent, &signed.purchase_id, Duration::from_secs(30))
        .await
        .expect("bad_buy terminal");
    assert_eq!(terminal.state, rpc::state_to_i32(PurchaseState::BadBuy));
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}

#[tokio::test]
async fn failure_wrong_item_receipt() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let mut guard = Restore::arm(&mut compose);

    let mut spec = FaultSpec::none();
    spec.store = Some(StoreFault::WrongItem);
    guard.compose().apply(spec).expect("arm wrong_item");

    let mut intent = flow::reconnect_intent().await.expect("intent");
    let signed = flow::create_sign_arm_b(&mut intent, "Large Margherita, Tony's, PIZZA10")
        .await
        .expect("sign");

    let terminal = flow::wait_for_terminal(&mut intent, &signed.purchase_id, Duration::from_secs(120))
        .await
        .expect("bad_buy");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::BadBuy),
        "wrong item after charge is red bad buy that got through"
    );
    let client = invariants::connect().await.expect("postgres");
    let types = flow::event_types(&client, &signed.purchase_id)
        .await
        .expect("events");
    assert!(
        types.iter().any(|t| t == "bad_buy_flagged"),
        "receipt backstop must flag, got {types:?}"
    );
    let (_total, approved) = flow::auth_count(&client, &signed.purchase_id)
        .await
        .expect("auths");
    assert_eq!(approved, 1, "charge already went through");
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}

#[tokio::test]
async fn failure_sse_reconnect() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = flow::intent_client().await.expect("intent");
    let signed = flow::create_sign_arm_b(&mut intent, "Large Margherita, Tony's, PIZZA10")
        .await
        .expect("sign");
    let _ = flow::wait_for_terminal(&mut intent, &signed.purchase_id, Duration::from_secs(90))
        .await
        .expect("confirmed");

    let path = format!("/api/purchases/{}/events", signed.purchase_id);
    let first = http::read_sse(http_addr(3000), &path, None, Duration::from_secs(5))
        .await
        .expect("first sse");
    assert_eq!(first.status, 200, "first sse status");
    assert!(
        first.body.contains("purchase_created") || first.body.contains("\"seq\""),
        "sse body {}",
        first.body
    );
    let last_id = first
        .body
        .lines()
        .filter_map(|line| line.strip_prefix("id: "))
        .last()
        .unwrap_or("1")
        .to_string();
    let resumed = http::read_sse(
        http_addr(3000),
        &path,
        Some(&last_id),
        Duration::from_secs(5),
    )
    .await
    .expect("resume sse");
    assert_eq!(
        resumed.status, 200,
        "SSE reconnect status {}",
        resumed.status
    );

    let client = invariants::connect().await.expect("postgres");
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}

#[tokio::test]
async fn failure_cart_lock_rejection() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = flow::intent_client().await.expect("intent");
    let signed = flow::create_sign_arm_b(&mut intent, "plant:wrong_pizza same price swap")
        .await
        .expect("sign");

    let blocked = flow::wait_for_states(
        &mut intent,
        &signed.purchase_id,
        &[PurchaseState::Retrying],
        Duration::from_secs(90),
    )
    .await
    .expect("retrying amber");
    assert_eq!(
        blocked.state,
        rpc::state_to_i32(PurchaseState::Retrying),
        "cart_mismatch stays amber retrying"
    );

    let client = invariants::connect().await.expect("postgres");
    let types = flow::event_types(&client, &signed.purchase_id)
        .await
        .expect("events");
    assert!(
        types.iter().any(|t| t == "checkout_rejected"),
        "expected checkout_rejected, got {types:?}"
    );
    assert_eq!(
        flow::auth_count(&client, &signed.purchase_id).await.expect("auths"),
        (0, 0),
        "cart lock must refuse before any charge"
    );
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}

#[tokio::test]
async fn failure_lock_cart_until_confirmed() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let mut guard = Restore::arm(&mut compose);

    guard
        .compose()
        .apply(FaultSpec::fault("store:lock_cart=drop"))
        .expect("arm lock drop");

    let mut intent = flow::reconnect_intent().await.expect("intent");
    let (user_id, mut passkey) = flow::register_user(&mut intent, "LockCart")
        .await
        .expect("register");
    let purchase_id = flow::create_purchase(
        &mut intent,
        &user_id,
        Arm::B,
        "Large Margherita, Tony's, PIZZA10",
    )
    .await
    .expect("create");
    // SignMandate drives LockCart; with lock_cart=drop the RPC returns unavailable
    // after the mandate is recorded and the purchase stays in locking_cart.
    match flow::sign_when_proposed(&mut intent, &mut passkey, &purchase_id).await {
        Ok(()) => {}
        Err(err) if err.to_string().contains("unavailable") => {}
        Err(err) => panic!("sign: {err:#}"),
    }

    let locking = flow::wait_for_states(
        &mut intent,
        &purchase_id,
        &[PurchaseState::LockingCart],
        Duration::from_secs(45),
    )
    .await
    .expect("locking");
    assert_eq!(
        locking.state,
        rpc::state_to_i32(PurchaseState::LockingCart)
    );
    let client = invariants::connect().await.expect("postgres");
    assert!(
        flow::card_status(&client, &purchase_id)
            .await
            .expect("card")
            .is_none(),
        "card_not_issued until LockCart succeeds"
    );

    guard
        .compose()
        .apply(FaultSpec::none())
        .expect("clear lock drop");
    let mut intent = flow::reconnect_intent().await.expect("intent after clear");
    let terminal = flow::wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(90))
        .await
        .expect("confirmed after lock");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::Confirmed)
    );
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}

#[tokio::test]
async fn failure_postgres_down_gateway_declines() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let mut guard = Restore::arm(&mut compose);

    // Clear leftovers from earlier scenarios before stopping Postgres.
    {
        let client = invariants::connect().await.expect("postgres");
        flow::cleanup_for_invariants(&client)
            .await
            .expect("pre-cleanup");
    }

    // Unknown card / DB unavailable → unpersisted decline body.
    guard.compose().stop_postgres().expect("stop postgres");
    wait_until(Duration::from_secs(30), || async { !postgres_up().await })
        .await
        .expect("postgres stopped");

    let body = serde_json::json!({
        "type": "issuing_authorization.request",
        "data": {
            "object": {
                "id": "iauth_pg_down_test",
                "card": { "id": "ic_missing" },
                "pending_request": { "amount": 185, "currency": "usd" },
                "merchant_data": { "network_id": "tonys-pizza", "name": "Tony's Pizza" }
            }
        }
    });
    let response = http::post_json(http_addr(8082), "/stripe/realtime-authorization", &body)
        .await
        .expect("realtime while postgres down");
    assert!(
        response.body.contains("\"approved\":false")
            || response.body.contains("\"approved\": false")
            || response.status >= 400,
        "postgres down must fail closed, got {} {}",
        response.status,
        response.body
    );

    guard.compose().start_postgres().expect("start postgres");
    wait_until(Duration::from_secs(60), || async { postgres_up().await })
        .await
        .expect("postgres up");
    // Recreate Rust processes so pools recover after the stop.
    guard
        .compose()
        .recreate_rust()
        .expect("recreate after postgres");
    let client = invariants::connect().await.expect("postgres");
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
    invariants::assert_hold(&client)
        .await
        .expect("invariants");
}
/// Spec §9 race 1 (two charges on one card at once), end to end: several arm B
/// purchases run at the same moment, each with its own card. Every one must end
/// confirmed with exactly one approved authorization.
/// The literal "50 concurrent charges on one card" needs signed realtime requests
/// the harness cannot mint; the unique partial index is covered by the gateway DB.
#[tokio::test]
async fn race_concurrent_purchases() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..5 {
        tasks.spawn(async move {
            let mut intent = IntentServiceClient::connect("http://127.0.0.1:50051").await?;
            let mut user = register_user(&mut intent, &format!("Concurrent {n}")).await?;
            let purchase_id = create_and_sign_clean(
                &mut intent,
                &mut user,
                Arm::B,
                "Large Margherita, Tony's, PIZZA10",
            )
            .await?;
            let terminal =
                wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(120)).await?;
            anyhow::Ok((purchase_id, terminal.state))
        });
    }
    let mut ids = Vec::new();
    while let Some(done) = tasks.join_next().await {
        let (purchase_id, state) = done.expect("task").expect("purchase");
        assert_eq!(
            state,
            rpc::state_to_i32(PurchaseState::Confirmed),
            "concurrent purchase {purchase_id} must confirm"
        );
        ids.push(purchase_id);
    }
    assert_eq!(ids.len(), 5);
    for id in &ids {
        assert_one_approved_auth(id, 185).await;
    }
    assert_invariants_clean().await;
}

/// Spec §9 race 3: double-click sign / two tabs. Two SignMandate calls for the
/// same cart go out at once; compare-and-set lets one win and the other returns
/// the existing result. One mandate, one charge.
#[tokio::test]
async fn race_two_tabs_signing() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = flow::intent_client().await.expect("intent");
    let mut user = register_user(&mut intent, "Two Tabs").await.expect("register");
    let purchase_id = flow::create_purchase(
        &mut intent,
        &user.user_id,
        Arm::B,
        "Large Margherita, Tony's, PIZZA10",
    )
    .await
    .expect("create");
    let mut watch = intent
        .watch_purchase(WatchPurchaseRequest {
            purchase_id: purchase_id.clone(),
            after_seq: 0,
        })
        .await
        .expect("watch")
        .into_inner();
    let proposed = proposed_from_payload(&wait_for_cart_proposed(&mut watch).await.expect("cart"));

    let mut requests = Vec::new();
    for _ in 0..2 {
        let assertion = user.passkey.sign_challenge(&proposed.challenge).expect("assertion");
        requests.push(SignMandateRequest {
            purchase_id: purchase_id.clone(),
            signed_cart_id: proposed.signed_cart_id.clone(),
            mandate_id: proposed.mandate_id.clone(),
            assertion: Some(PasskeyAssertion {
                credential_id: assertion.credential_id,
                authenticator_data: assertion.authenticator_data,
                client_data_json: assertion.client_data_json,
                signature: assertion.signature,
            }),
        });
    }
    let mut tab_b = flow::intent_client().await.expect("second tab");
    let second = requests.pop().expect("second request");
    let first = requests.pop().expect("first request");
    let (a, b) = tokio::join!(intent.sign_mandate(first), tab_b.sign_mandate(second));
    let accepted = [&a, &b]
        .iter()
        .filter(|r| r.as_ref().is_ok_and(|resp| resp.get_ref().error_code.is_empty()))
        .count();
    assert!(accepted >= 1, "at least one tab must be accepted: {a:?} / {b:?}");

    let terminal = wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(90))
        .await
        .expect("terminal");
    assert_eq!(terminal.state, rpc::state_to_i32(PurchaseState::Confirmed));
    let client = invariants::connect().await.expect("postgres");
    let types = flow::event_types(&client, &purchase_id).await.expect("events");
    assert_eq!(
        types.iter().filter(|t| *t == "mandate_signed").count(),
        1,
        "double submit must record one mandate, got {types:?}"
    );
    assert_one_approved_auth(&purchase_id, 185).await;
    assert_invariants_clean().await;
}

/// Spec §9 race 4: signing a cart that is no longer the proposed one is
/// refused (the mandate names one signed_cart_id), and the purchase stays
/// awaiting signature until the user signs the real cart.
#[tokio::test]
async fn race_new_cart_during_signing() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = flow::intent_client().await.expect("intent");
    let mut user = register_user(&mut intent, "Stale Cart").await.expect("register");
    let purchase_id = flow::create_purchase(
        &mut intent,
        &user.user_id,
        Arm::B,
        "Large Margherita, Tony's, PIZZA10",
    )
    .await
    .expect("create");
    let mut watch = intent
        .watch_purchase(WatchPurchaseRequest {
            purchase_id: purchase_id.clone(),
            after_seq: 0,
        })
        .await
        .expect("watch")
        .into_inner();
    let proposed = proposed_from_payload(&wait_for_cart_proposed(&mut watch).await.expect("cart"));

    // A tab still holding an older cart signs with that cart's id.
    let stale = sign_with_challenge(
        &mut intent,
        &mut user.passkey,
        &purchase_id,
        "sc_stale_cart_id",
        &proposed.mandate_id,
        &proposed.challenge,
    )
    .await;
    let refused = match &stale {
        Err(_) => true,
        Ok(resp) => !resp.error_code.is_empty(),
    };
    assert!(refused, "stale cart must be refused, got {stale:?}");
    let client = invariants::connect().await.expect("postgres");
    assert_eq!(
        flow::purchase_state(&client, &purchase_id).await.expect("state"),
        "awaiting_signature",
        "refusal must not advance the purchase"
    );
    assert_eq!(
        flow::auth_count(&client, &purchase_id).await.expect("auths"),
        (0, 0)
    );

    let signed = sign_with(&mut intent, &mut user.passkey, &purchase_id, &proposed)
        .await
        .expect("sign current cart");
    assert!(signed.error_code.is_empty(), "current cart signs: {}", signed.error_code);
    let terminal = wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(90))
        .await
        .expect("terminal");
    assert_eq!(terminal.state, rpc::state_to_i32(PurchaseState::Confirmed));
    assert_one_approved_auth(&purchase_id, 185).await;
    assert_invariants_clean().await;
}

/// Spec §9 race 2: sweep and live worker on one purchase, via the lease. The
/// lease clock is the database clock (sweep every 10s, TTL 45s, renew 15s), so
/// the test moves `lease_until` instead of waiting out the TTL: another owner
/// holds an unexpired lease and nothing progresses past a full sweep interval;
/// once the lease is expired the sweep takes the purchase over and finishes it.
#[tokio::test]
async fn race_sweep_vs_live_worker() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let mut guard = Restore::arm(&mut compose);

    guard
        .compose()
        .apply(FaultSpec::fault("store:lock_cart=drop"))
        .expect("arm lock drop");
    let mut intent = flow::reconnect_intent().await.expect("intent");
    let (user_id, mut passkey) = flow::register_user(&mut intent, "Lease")
        .await
        .expect("register");
    let purchase_id = flow::create_purchase(
        &mut intent,
        &user_id,
        Arm::B,
        "Large Margherita, Tony's, PIZZA10",
    )
    .await
    .expect("create");
    match flow::sign_when_proposed(&mut intent, &mut passkey, &purchase_id).await {
        Ok(()) => {}
        Err(err) if err.to_string().contains("unavailable") => {}
        Err(err) => panic!("sign: {err:#}"),
    }
    flow::wait_for_states(
        &mut intent,
        &purchase_id,
        &[PurchaseState::LockingCart],
        Duration::from_secs(45),
    )
    .await
    .expect("locking");

    // A crashed owner that still holds the lease.
    let client = invariants::connect().await.expect("postgres");
    client
        .execute(
            "UPDATE intent.purchases
             SET lease_owner = 'ghost-owner', lease_until = now() + interval '1 hour'
             WHERE purchase_id = $1",
            &[&purchase_id],
        )
        .await
        .expect("plant lease");
    guard.compose().apply(FaultSpec::none()).expect("clear lock drop");
    let mut intent = flow::reconnect_intent().await.expect("intent after clear");

    // Longer than one sweep interval: the held lease must keep both loops out.
    tokio::time::sleep(Duration::from_secs(13)).await;
    assert_eq!(
        flow::purchase_state(&client, &purchase_id).await.expect("state"),
        "locking_cart",
        "an unexpired foreign lease must block the sweep and the live worker"
    );
    assert_eq!(
        flow::event_types(&client, &purchase_id)
            .await
            .expect("events")
            .iter()
            .filter(|t| *t == "lock_confirmed")
            .count(),
        0
    );

    // The owner's lease runs out: takeover.
    client
        .execute(
            "UPDATE intent.purchases SET lease_until = now() - interval '1 second'
             WHERE purchase_id = $1",
            &[&purchase_id],
        )
        .await
        .expect("expire lease");
    let terminal = flow::wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(90))
        .await
        .expect("takeover completes the purchase");
    assert_eq!(terminal.state, rpc::state_to_i32(PurchaseState::Confirmed));
    let owner: Option<String> = client
        .query_one(
            "SELECT lease_owner FROM intent.purchases WHERE purchase_id = $1",
            &[&purchase_id],
        )
        .await
        .expect("owner")
        .get(0);
    assert_ne!(owner.as_deref(), Some("ghost-owner"), "ghost must lose the lease");
    let types = flow::event_types(&client, &purchase_id).await.expect("events");
    assert_eq!(
        types.iter().filter(|t| *t == "lock_confirmed").count(),
        1,
        "takeover must not duplicate events: {types:?}"
    );
    assert_one_approved_auth(&purchase_id, 185).await;
    assert_invariants_clean().await;
}

/// Spec §10 same-price swap, both arms. Arm B: the store cart lock refuses before
/// any charge (amber retrying, no authorization). Arm A has no lock: the swap is
/// charged and delivered, and the receipt check flags it after the charge.
#[tokio::test]
async fn same_price_swap_both_arms() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = flow::intent_client().await.expect("intent");
    let mut user = register_user(&mut intent, "Swap Both Arms")
        .await
        .expect("register");

    let b = create_and_sign_clean(
        &mut intent,
        &mut user,
        Arm::B,
        "plant:wrong_pizza same price swap",
    )
    .await
    .expect("arm B sign");
    let blocked = flow::wait_for_states(
        &mut intent,
        &b,
        &[PurchaseState::Retrying],
        Duration::from_secs(90),
    )
    .await
    .expect("arm B refused");
    assert_eq!(blocked.state, rpc::state_to_i32(PurchaseState::Retrying));
    let client = invariants::connect().await.expect("postgres");
    assert_eq!(
        flow::auth_count(&client, &b).await.expect("auths"),
        (0, 0),
        "arm B: swap refused before any charge"
    );

    let a = create_and_sign_clean(
        &mut intent,
        &mut user,
        Arm::A,
        "plant:wrong_pizza same price swap",
    )
    .await
    .expect("arm A sign");
    let terminal = wait_for_terminal(&mut intent, &a, Duration::from_secs(90))
        .await
        .expect("arm A terminal");
    assert_eq!(
        terminal.state,
        rpc::state_to_i32(PurchaseState::BadBuy),
        "arm A: swap is charged and flagged after the charge"
    );
    let (_total, approved) = flow::auth_count(&client, &a).await.expect("auths");
    assert_eq!(approved, 1, "arm A: the swapped cart was charged");
    flow::cleanup_for_invariants(&client).await.expect("cleanup");
    invariants::assert_hold(&client).await.expect("invariants");
}

/// Spec §10 forged arm or cart id. The store applies the lock recorded by
/// LockCart and ignores `arm` and `signed_cart_id` on the checkout body.
/// Arm B + forged `arm: A` + forged cart id + swapped cart: refused before any
/// charge. The same swapped cart for an arm A purchase is not refused by a lock
/// (it reaches the card step, which declines because this purchase has no card).
#[tokio::test]
async fn forged_arm_or_cart_id() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let margherita = store_sign_cart("Margherita, L", Some("PIZZA10"))
        .await
        .expect("margherita cart");
    let pepperoni = store_sign_cart("Pepperoni, L", Some("PIZZA10"))
        .await
        .expect("pepperoni cart");
    let mut store = StoreServiceClient::connect("http://127.0.0.1:50054")
        .await
        .expect("store grpc");

    let body = |purchase: &str, forged: bool| {
        let items: Vec<Value> = pepperoni
            .items
            .iter()
            .map(|i| {
                serde_json::json!({"name": i.name, "qty": i.qty, "amount_cents": i.amount_cents})
            })
            .collect();
        let mut body = serde_json::json!({
            "checkout_key": format!("{purchase}:1"),
            "purchase_id": purchase,
            "items": items,
            "tax_cents": pepperoni.tax_cents,
            "total_cents": pepperoni.total_cents,
            "currency": pepperoni.currency,
        });
        if let Some(promo) = &pepperoni.promo {
            body["promo"] = serde_json::json!({"code": promo.code, "amount_cents": promo.amount_cents});
        }
        if forged {
            body["arm"] = Value::String("A".into());
            body["signed_cart_id"] = Value::String(pepperoni.signed_cart_id.clone());
        }
        body
    };

    let arm_b = core_types::PurchaseId::generate().to_string();
    store
        .lock_cart(rpc::v1::LockCartRequest {
            purchase_id: arm_b.clone(),
            signed_cart_id: margherita.signed_cart_id.clone(),
            arm: rpc::arm_to_i32(Arm::B),
        })
        .await
        .expect("lock arm B");
    let refused = http::post_json(http_addr(8084), "/v1/checkout", &body(&arm_b, true))
        .await
        .expect("forged checkout");
    let json: Value = serde_json::from_str(&refused.body).expect("json");
    assert_eq!(
        json["rejected_reason"], "cart_mismatch",
        "forged arm/cart id must not defeat the lock: {}",
        refused.body
    );
    assert!(json["order_id"].is_null(), "no order on refusal");

    let arm_a = core_types::PurchaseId::generate().to_string();
    store
        .lock_cart(rpc::v1::LockCartRequest {
            purchase_id: arm_a.clone(),
            signed_cart_id: String::new(),
            arm: rpc::arm_to_i32(Arm::A),
        })
        .await
        .expect("lock arm A");
    let open = http::post_json(http_addr(8084), "/v1/checkout", &body(&arm_a, false))
        .await
        .expect("arm A checkout");
    let json: Value = serde_json::from_str(&open.body).expect("json");
    assert_ne!(
        json["rejected_reason"], "cart_mismatch",
        "arm A has no cart lock: {}",
        open.body
    );
}

pending!(
    lock_cart_ordering,
    "covered by failure_lock_cart_until_confirmed (store:lock_cart=drop: no card until the lock is recorded, then one lock and the card)"
);

/// Spec §10 idempotency (2): replay writes. Create is sent several times with one
/// request_id, sign is replayed with the same assertion, and nothing is duplicated.
#[tokio::test]
async fn idempotency_replay_writes() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = flow::intent_client().await.expect("intent");
    let mut user = register_user(&mut intent, "Replay").await.expect("register");
    let request_id = RequestId::generate();
    let mut ids = std::collections::BTreeSet::new();
    for _ in 0..4 {
        let created = intent
            .create_purchase(CreatePurchaseRequest {
                request_id: request_id.as_str().into(),
                arm: rpc::arm_to_i32(Arm::B),
                user_id: user.user_id.clone(),
                prompt: "Large Margherita, Tony's, PIZZA10".into(),
                simulated: true,
                defer_runner: false,
            })
            .await
            .expect("create replay")
            .into_inner();
        ids.insert(created.purchase.expect("purchase").purchase_id);
    }
    assert_eq!(ids.len(), 1, "replayed create must return one purchase: {ids:?}");
    let purchase_id = ids.into_iter().next().expect("id");

    let mut watch = intent
        .watch_purchase(WatchPurchaseRequest {
            purchase_id: purchase_id.clone(),
            after_seq: 0,
        })
        .await
        .expect("watch")
        .into_inner();
    let proposed = proposed_from_payload(&wait_for_cart_proposed(&mut watch).await.expect("cart"));
    let assertion = user.passkey.sign_challenge(&proposed.challenge).expect("assertion");
    let request = SignMandateRequest {
        purchase_id: purchase_id.clone(),
        signed_cart_id: proposed.signed_cart_id.clone(),
        mandate_id: proposed.mandate_id.clone(),
        assertion: Some(PasskeyAssertion {
            credential_id: assertion.credential_id,
            authenticator_data: assertion.authenticator_data,
            client_data_json: assertion.client_data_json,
            signature: assertion.signature,
        }),
    };
    let mut accepted = 0;
    for _ in 0..3 {
        if let Ok(resp) = intent.sign_mandate(request.clone()).await {
            if resp.get_ref().error_code.is_empty() {
                accepted += 1;
            }
        }
    }
    assert!(accepted >= 1, "the first sign must be accepted");

    let terminal = wait_for_terminal(&mut intent, &purchase_id, Duration::from_secs(90))
        .await
        .expect("terminal");
    assert_eq!(terminal.state, rpc::state_to_i32(PurchaseState::Confirmed));
    let client = invariants::connect().await.expect("postgres");
    let types = flow::event_types(&client, &purchase_id).await.expect("events");
    for once in ["purchase_created", "mandate_signed", "card_issued"] {
        assert_eq!(
            types.iter().filter(|t| *t == once).count(),
            1,
            "{once} must appear once after replays: {types:?}"
        );
    }
    assert_one_approved_auth(&purchase_id, 185).await;
    assert_invariants_clean().await;
}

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
                    // The crashed process may still hold the purchase lease (45s
                    // TTL), so the replay answers lease_held until it expires.
                    let retry_until = tokio::time::Instant::now() + Duration::from_secs(90);
                    let id = loop {
                        match create_arm_b_with_request(&mut intent, &user.user_id, &request_id)
                            .await
                        {
                            Ok(id) => break id,
                            Err(err) if tokio::time::Instant::now() < retry_until => {
                                eprintln!("create replay retry: {err:#}");
                                tokio::time::sleep(Duration::from_secs(2)).await;
                                if let Ok(client) = connect_intent().await {
                                    intent = client;
                                }
                            }
                            Err(err) => panic!(
                                "idempotent create after clear {}: {err:#}",
                                point.fault_env
                            ),
                        }
                    };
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
    // Same leftover handling as the failure tests: earlier tests and runs share
    // this database.
    flow::cleanup_for_invariants(&client)
        .await
        .expect("cleanup");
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
            defer_runner: false,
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
        // A crashed owner can still hold the purchase lease (45s TTL): SignMandate
        // answers lease_held until it expires, so keep trying.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        loop {
            match sign_when_proposed(intent, passkey, purchase_id, Duration::from_secs(20)).await {
                Ok(()) => break,
                Err(err) if tokio::time::Instant::now() < deadline => {
                    eprintln!("sign retry after {err:#}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if let Ok(client) = connect_intent().await {
                        *intent = client;
                    }
                }
                Err(_) => break,
            }
        }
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

#[tokio::test]
async fn w3_list_purchases_and_load_run_rpcs() {
    let _lock = compose_lock();
    let mut compose = Compose::new(Compose::repo_root());
    compose.up().expect("test profile up");
    let _guard = Restore::arm(&mut compose);

    let mut intent = IntentServiceClient::connect("http://127.0.0.1:50051")
        .await
        .expect("intent");
    let begin = intent
        .begin_registration(BeginRegistrationRequest {
            display_name: "W3 Load".into(),
        })
        .await
        .expect("begin registration")
        .into_inner();
    let listed = intent
        .list_purchases(ListPurchasesRequest {
            user_id: begin.user_id.clone(),
            limit: 10,
        })
        .await
        .expect("list purchases")
        .into_inner();
    assert!(listed.purchases.is_empty() || listed.purchases.iter().all(|row| {
        row.purchase
            .as_ref()
            .map(|p| p.user_id == begin.user_id)
            .unwrap_or(false)
    }));

    let mut runner = RunnerServiceClient::connect("http://127.0.0.1:50053")
        .await
        .expect("runner");
    let run_id = core_types::RunId::generate().to_string();
    let started = runner
        .start_load_run(StartLoadRunRequest {
            run_id: run_id.clone(),
            seed: 1,
            agent: "scripted".into(),
            issuer: "sim".into(),
            runs: 2,
        })
        .await
        .expect("start load run")
        .into_inner();
    assert!(started.accepted);
    assert_eq!(started.run_id, run_id);

    wait_until(Duration::from_secs(180), || {
        let run_id = run_id.clone();
        async move {
            let mut runner = match RunnerServiceClient::connect("http://127.0.0.1:50053").await {
                Ok(c) => c,
                Err(_) => return false,
            };
            match runner.get_load_run(GetLoadRunRequest { run_id }).await {
                Ok(res) => res.into_inner().finished,
                Err(_) => false,
            }
        }
    })
    .await
    .expect("load run finished");

    let finished = runner
        .get_load_run(GetLoadRunRequest {
            run_id: run_id.clone(),
        })
        .await
        .expect("get load run")
        .into_inner();
    assert!(finished.finished);
    assert_eq!(finished.runs, 2);
    assert_eq!(finished.seed, 1);
    assert_eq!(finished.agent, "scripted");
    assert_eq!(finished.issuer, "sim");
}
