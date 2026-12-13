//! End-to-end harness against the compose test profile.
//!
//! From the repo root:
//!   cargo test --manifest-path tests/Cargo.toml --test e2e
//!
//! Inside `tests/`: `cargo test --test e2e`.
//!
//! Scenarios that need the real services are `#[ignore]` and panic if run.
//! Spec §10 catalog, §13 chunk H.

use base64::Engine;
use core_types::{checkout_key, tonys, Arm, CheckoutHttpResponse, PurchaseState};
use faults::FaultPoint;
use harness_e2e::compose::{env_value, wait_until, Compose};
use harness_e2e::crash_matrix::crash_points;
use harness_e2e::faults::{FaultSpec, Restore, SimFault, StoreFault};
use harness_e2e::http::{self, expect_ok};
use harness_e2e::invariants;
use harness_e2e::passkey::{challenge_b64url, SoftwarePasskey};
use rpc::v1::gateway_service_client::GatewayServiceClient;
use rpc::v1::intent_service_client::IntentServiceClient;
use rpc::v1::runner_service_client::RunnerServiceClient;
use rpc::v1::store_service_client::StoreServiceClient;
use rpc::v1::{
    BeginRegistrationRequest, CartItem, CreatePurchaseRequest, FinishRegistrationRequest,
    GetAuthorizationRequest, ListAuthorizationsRequest, LockCartRequest, PasskeyAssertion, Promo,
    ProposeCartRequest, SignMandateRequest, SignedCart, StartPurchaseRequest, WatchPurchaseRequest,
};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio_stream::StreamExt;

fn http_addr(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
}

#[tokio::test]
async fn e2e_harness_against_stubs() {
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

    smoke_public_apis().await.expect("stub public APIs");

    let mut client = invariants::connect().await.expect("postgres");
    invariants::assert_hold(&client)
        .await
        .expect("invariants on the stub database");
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
            purchase_id: String::new(),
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

    let example = tonys();
    let mut intent = IntentServiceClient::connect("http://127.0.0.1:50051").await?;
    let created = intent
        .create_purchase(CreatePurchaseRequest {
            request_id: example.request_id.as_str().into(),
            arm: rpc::arm_to_i32(Arm::B),
            user_id: example.user_id.as_str().into(),
            prompt: "Large Margherita, Tony's, PIZZA10".into(),
            simulated: false,
        })
        .await?
        .into_inner();
    let purchase = created.purchase.expect("purchase");
    assert_eq!(purchase.purchase_id, example.purchase_id.as_str());

    let proposed = intent
        .propose_cart(ProposeCartRequest {
            purchase_id: example.purchase_id.as_str().into(),
            cart: Some(signed_cart()),
        })
        .await?
        .into_inner();
    assert_eq!(
        proposed.mandate_hash_hex,
        example.mandate.mandate_hash_hex()
    );
    assert_eq!(
        proposed.webauthn_challenge_b64url,
        example.mandate.webauthn_challenge_b64url()
    );
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(proposed.webauthn_challenge_b64url.as_bytes())?;
    assert_eq!(challenge, example.mandate.mandate_hash());

    let begin = intent
        .begin_registration(BeginRegistrationRequest {
            display_name: "Demo".into(),
        })
        .await?
        .into_inner();
    let mut passkey = SoftwarePasskey::from_env()?;
    match passkey.register_ceremony(&begin.ceremony_json) {
        Ok(credential_json) => {
            intent
                .finish_registration(FinishRegistrationRequest {
                    user_id: begin.user_id,
                    credential_json,
                })
                .await?;
        }
        Err(_) => passkey.enroll_local(&begin.user_id, "Demo")?,
    }
    let assertion = passkey.sign_challenge(&challenge)?;
    let client_data = assertion.client_data()?;
    assert_eq!(client_data["type"], "webauthn.get");
    assert_eq!(
        client_data["challenge"].as_str(),
        Some(challenge_b64url(&challenge).as_str())
    );
    assert!(!assertion.signature.is_empty());

    let signed = intent
        .sign_mandate(SignMandateRequest {
            purchase_id: example.purchase_id.as_str().into(),
            signed_cart_id: example.signed_cart_id.as_str().into(),
            mandate_id: proposed.mandate_id,
            assertion: Some(PasskeyAssertion {
                credential_id: assertion.credential_id,
                authenticator_data: assertion.authenticator_data,
                client_data_json: assertion.client_data_json,
                signature: assertion.signature,
            }),
        })
        .await?
        .into_inner();
    assert!(signed.error_code.is_empty(), "{}", signed.error_code);
    let signed_purchase = signed.purchase.expect("signed purchase");
    assert_eq!(
        signed_purchase.state,
        rpc::state_to_i32(PurchaseState::LockingCart)
    );

    let mut watch = intent
        .watch_purchase(WatchPurchaseRequest {
            purchase_id: example.purchase_id.as_str().into(),
            after_seq: 0,
        })
        .await?
        .into_inner();
    let event = watch.next().await.expect("purchase event")?;
    assert_eq!(event.seq, 1);
    assert_eq!(event.event_type, "purchase_created");

    let mut store = StoreServiceClient::connect("http://127.0.0.1:50054").await?;
    let locked = store
        .lock_cart(LockCartRequest {
            purchase_id: example.purchase_id.as_str().into(),
            signed_cart_id: example.signed_cart_id.as_str().into(),
            arm: rpc::arm_to_i32(Arm::B),
        })
        .await?
        .into_inner();
    assert!(locked.locked);
    assert_eq!(locked.signed_cart_id, example.signed_cart_id.as_str());

    let checkout = http::post_json(http_addr(8084), "/v1/checkout", &checkout_body()).await?;
    expect_ok(&checkout, "checkout")?;
    let checkout: CheckoutHttpResponse = serde_json::from_str(&checkout.body)?;
    assert_eq!(checkout.checkout_key, checkout_key(&example.purchase_id, 1));
    assert!(checkout.rejected_reason.is_none());
    assert!(checkout.order_id.is_some());

    let realtime =
        http::post_bytes(http_addr(8082), "/stripe/realtime-authorization", b"{}").await?;
    expect_ok(&realtime, "realtime authorization")?;
    assert!(
        realtime.body.contains("\"approved\":false")
            || realtime.body.contains("\"approved\": false")
    );

    let mut gateway = GatewayServiceClient::connect("http://127.0.0.1:50152").await?;
    let listed = gateway
        .list_authorizations(ListAuthorizationsRequest {
            purchase_id: example.purchase_id.as_str().into(),
        })
        .await?
        .into_inner();
    assert_eq!(listed.authorizations.len(), 1);
    let auth_id = listed.authorizations[0].authorization_id.clone();
    let fetched = gateway
        .get_authorization(GetAuthorizationRequest {
            authorization_id: auth_id,
        })
        .await?
        .into_inner();
    assert!(!fetched.approved);

    let mut runner = RunnerServiceClient::connect("http://127.0.0.1:50053").await?;
    let started = runner
        .start_purchase(StartPurchaseRequest {
            purchase_id: example.purchase_id.as_str().into(),
            arm: rpc::arm_to_i32(Arm::B),
            prompt: "Large Margherita, Tony's, PIZZA10".into(),
            simulated: false,
        })
        .await?
        .into_inner();
    assert!(started.accepted);

    // GetCard returns a PAN. The harness does not call it and does not log it.
    Ok(())
}

fn signed_cart() -> SignedCart {
    let example = tonys();
    SignedCart {
        signed_cart_id: example.signed_cart_id.as_str().into(),
        merchant_id: example.cart.merchant_id.as_str().into(),
        items: example
            .cart
            .body
            .items
            .iter()
            .map(|item| CartItem {
                name: item.name.clone(),
                qty: item.qty,
                amount_cents: item.amount_cents,
            })
            .collect(),
        tax_cents: example.cart.body.tax_cents,
        promo: example.cart.body.promo.as_ref().map(|promo| Promo {
            code: promo.code.clone(),
            amount_cents: promo.amount_cents,
        }),
        total_cents: example.cart.body.total_cents,
        currency: example.cart.body.currency.as_str().into(),
        store_signature: example.cart.store_signature.clone(),
        cart_json: String::from_utf8(example.cart.signing_bytes()).unwrap_or_default(),
    }
}

fn checkout_body() -> core_types::CheckoutHttpRequest {
    let example = tonys();
    core_types::CheckoutHttpRequest {
        checkout_key: checkout_key(&example.purchase_id, 1),
        purchase_id: example.purchase_id.as_str().into(),
        items: example.cart.body.items.clone(),
        tax_cents: example.cart.body.tax_cents,
        promo: example.cart.body.promo.clone(),
        total_cents: example.cart.body.total_cents,
        currency: example.cart.body.currency.as_str().into(),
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
    happy_arm_b_approves,
    "pending: needs real services (spec §10 happy path, arm B)"
);
pending!(
    happy_arm_a_approves,
    "pending: needs real services (spec §10 happy path, arm A)"
);
pending!(
    happy_changed_cart_reapproval,
    "pending: needs real services (spec §10 changed cart re-approval)"
);
pending!(
    happy_retry_after_decline,
    "pending: needs real services (spec §10 retry on a higher attempt_no)"
);
pending!(
    happy_mandate_timeout_expired,
    "pending: needs real services (spec §10 mandate timeout)"
);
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
    idempotency_crash_matrix_end_state,
    "pending: needs real purchase recovery (spec §10 crash matrix end state)"
);
pending!(
    idempotency_replay_writes,
    "pending: needs real services (spec §10 replay)"
);
