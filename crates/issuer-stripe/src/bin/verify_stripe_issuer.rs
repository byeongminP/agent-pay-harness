//! Offline check for the Stripe issuer.
//!
//! Binds a mock Issuing API on localhost, issues and cancels a card against it,
//! and checks webhook signatures. No Stripe key and no network beyond 127.0.0.1.
//!
//! The fixed HMAC vector was produced independently:
//! `printf '%s' '1492774577.{"id":"evt_test_webhook","object":"event"}' | openssl dgst -sha256 -hmac 'whsec_test_secret'`

#![forbid(unsafe_code)]

use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use core_types::{
    card_idempotency_key, CreateCardRequest, Currency, Issuer, IssuerError, MerchantId, PurchaseId,
};
use issuer_stripe::{
    parse_async_webhook, v1_signature, verify_and_parse_async_webhook, verify_stripe_signature,
    AuthorizationStatus, IssuerConfig, IssuingObject, StripeIssuer, WebhookError,
    CARDHOLDER_ADDRESS_LINE1, CARDHOLDER_COUNTRY, CARDHOLDER_DOB_YEAR, CARDHOLDER_EMAIL,
    CARDHOLDER_PHONE, DEFAULT_WEBHOOK_TOLERANCE, STRIPE_API_VERSION,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TEST_KEY: &str = "sk_test_offline_verifier";
const EXPECTED_PAN: &str = "4000000000004242";
const EXPECTED_CVC: &str = "314";
const OMIT_PAN: &str = "5555555555554444";
const PURCHASE: &str = "pur_01ARZ3NDEKTSV4RRFFQ69G5FAV";
const VECTOR_PAYLOAD: &[u8] = br#"{"id":"evt_test_webhook","object":"event"}"#;
const VECTOR_TS: i64 = 1_492_774_577;
const VECTOR_SECRET: &str = "whsec_test_secret";
const VECTOR_SIG: &str = "88a022085c6bdb887b02cb26ff76dd681234d9675c0f22844059f55552a8883a";

#[derive(Clone)]
struct Hit {
    method: &'static str,
    path: String,
    query: String,
    idempotency_key: Option<String>,
    authorization_ok: bool,
    stripe_version: Option<String>,
    content_type: Option<String>,
    form: BTreeMap<String, String>,
}

struct StoredCard {
    id: String,
    status: String,
    pan: String,
    cvc: String,
    last4: String,
    exp_month: u32,
    exp_year: u32,
}

struct StoredCreate {
    form: BTreeMap<String, String>,
    body: Value,
}

#[derive(Clone)]
struct AppState {
    api_key: String,
    hits: Arc<Mutex<Vec<Hit>>>,
    next_card: Arc<AtomicU64>,
    next_holder: Arc<AtomicU64>,
    cardholders: Arc<Mutex<HashMap<String, String>>>,
    cards: Arc<Mutex<HashMap<String, StoredCard>>>,
    creates: Arc<Mutex<HashMap<String, StoredCreate>>>,
}

struct Report {
    passed: usize,
    failed: usize,
}

impl Report {
    fn check(&mut self, name: &str, ok: bool, detail: &str) {
        if ok {
            self.passed += 1;
            println!("ok: {name}");
        } else {
            self.failed += 1;
            println!("FAIL: {name}: {detail}");
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args().any(|arg| arg == "--fault-drop") {
        return fault_drop().await;
    }

    let mut report = Report {
        passed: 0,
        failed: 0,
    };
    check_config(&mut report);
    check_webhooks(&mut report);

    let hits = Arc::new(Mutex::new(Vec::new()));
    let state = AppState {
        api_key: TEST_KEY.to_string(),
        hits: hits.clone(),
        next_card: Arc::new(AtomicU64::new(0)),
        next_holder: Arc::new(AtomicU64::new(0)),
        cardholders: Arc::new(Mutex::new(HashMap::new())),
        cards: Arc::new(Mutex::new(HashMap::new())),
        creates: Arc::new(Mutex::new(HashMap::new())),
    };
    let app = Router::new()
        .route("/v1/issuing/cardholders", post(create_cardholder))
        .route("/v1/issuing/cards", post(create_card))
        .route("/v1/issuing/cards/:id", post(update_card).get(get_card))
        .with_state(state);
    let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
        Ok(listener) => listener,
        Err(err) => {
            println!("FAIL: bind localhost: {err}");
            return ExitCode::from(1);
        }
    };
    let addr = match listener.local_addr() {
        Ok(addr) => addr,
        Err(err) => {
            println!("FAIL: local addr: {err}");
            return ExitCode::from(1);
        }
    };
    tokio::spawn(async move {
        if let Err(err) = axum::serve(listener, app).await {
            eprintln!("mock server stopped: {err}");
        }
    });
    let base = format!("http://{addr}");
    let issuer = match StripeIssuer::new(IssuerConfig {
        api_key: TEST_KEY.into(),
        webhook_secret: Some("whsec_offline_test_secret".into()),
        api_base: base.clone(),
        cardholder_id: None,
    }) {
        Ok(issuer) => issuer,
        Err(err) => {
            println!("FAIL: build issuer: {err}");
            return ExitCode::from(1);
        }
    };
    let debug = format!("{issuer:?}");
    report.check(
        "issuer debug redacts the api key",
        !debug.contains(TEST_KEY) && debug.contains("[redacted]"),
        "debug output was not redacted",
    );

    check_rejected_before_http(&issuer, &hits, &mut report).await;
    check_issue_cancel_reveal(&issuer, &base, &hits, &mut report).await;

    let before_fault = snapshot(&hits).len();
    let child = Command::new(std::env::current_exe().expect("current exe"))
        .arg("--fault-drop")
        .env("FAULT", "issuer:create_card=drop")
        .env("STRIPE_API_KEY", TEST_KEY)
        .env("STRIPE_API_BASE", &base)
        .output();
    match child {
        Ok(output) => {
            let no_http = snapshot(&hits).len() == before_fault;
            let ok = output.status.success() && no_http;
            let detail = if no_http {
                truncate_output(&output.stdout, &output.stderr)
            } else {
                "fault drop still called Stripe".into()
            };
            report.check("fault drop skips the network", ok, &detail);
        }
        Err(err) => report.check("fault drop skips the network", false, &err.to_string()),
    }

    println!(
        "verify_stripe_issuer: {} passed, {} failed",
        report.passed, report.failed
    );
    if report.failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn check_config(report: &mut Report) {
    let live = StripeIssuer::new(IssuerConfig {
        api_key: "sk_live_not_a_real_key".into(),
        webhook_secret: None,
        api_base: "https://api.stripe.com".into(),
        cardholder_id: None,
    });
    report.check(
        "live keys are refused",
        matches!(live, Err(IssuerError::Rejected(_))),
        "live key was accepted",
    );
    let cleartext = StripeIssuer::new(IssuerConfig {
        api_key: TEST_KEY.into(),
        webhook_secret: None,
        api_base: "http://example.com".into(),
        cardholder_id: None,
    });
    report.check(
        "cleartext remote api base is refused",
        matches!(cleartext, Err(IssuerError::Rejected(_))),
        "http example.com was accepted",
    );
    let creds = StripeIssuer::new(IssuerConfig {
        api_key: TEST_KEY.into(),
        webhook_secret: None,
        api_base: "https://user:pass@api.stripe.com".into(),
        cardholder_id: None,
    });
    report.check(
        "credentials in the api base are refused",
        matches!(creds, Err(IssuerError::Rejected(_))),
        "userinfo url was accepted",
    );
    let https = StripeIssuer::new(IssuerConfig {
        api_key: TEST_KEY.into(),
        webhook_secret: None,
        api_base: "https://api.stripe.com".into(),
        cardholder_id: None,
    });
    report.check(
        "https api.stripe.com is accepted",
        https.is_ok(),
        "default host was rejected",
    );
}

fn check_webhooks(report: &mut Report) {
    let signed = v1_signature(VECTOR_SECRET, VECTOR_TS, VECTOR_PAYLOAD);
    report.check(
        "v1 signature matches the independent hmac vector",
        signed == VECTOR_SIG,
        "signature bytes differed",
    );
    let header =
        format!("t={VECTOR_TS},v1={VECTOR_SIG},v0=deadbeef,secret=whsec_attacker,payload=abcd");
    let fresh = verify_stripe_signature(
        VECTOR_PAYLOAD,
        &header,
        VECTOR_SECRET,
        DEFAULT_WEBHOOK_TOLERANCE,
        VECTOR_TS,
    );
    report.check(
        "signed payload verifies and ignores unsigned header entries",
        fresh.is_ok(),
        &format!("{fresh:?}"),
    );
    let stale = verify_stripe_signature(
        VECTOR_PAYLOAD,
        &header,
        VECTOR_SECRET,
        DEFAULT_WEBHOOK_TOLERANCE,
        VECTOR_TS + 301,
    );
    report.check(
        "timestamps outside 300s are rejected",
        stale == Err(WebhookError::StaleTimestamp),
        &format!("{stale:?}"),
    );
    let skipped =
        verify_stripe_signature(VECTOR_PAYLOAD, &header, VECTOR_SECRET, Duration::ZERO, 0);
    report.check(
        "a zero tolerance skips the recency check",
        skipped.is_ok(),
        &format!("{skipped:?}"),
    );
    let bad_header = format!(
        "t={VECTOR_TS},v1=0000000000000000000000000000000000000000000000000000000000000000"
    );
    let bad = verify_stripe_signature(
        VECTOR_PAYLOAD,
        &bad_header,
        VECTOR_SECRET,
        DEFAULT_WEBHOOK_TOLERANCE,
        VECTOR_TS + 10_000,
    );
    report.check(
        "a bad signature is not reported as stale",
        bad == Err(WebhookError::BadSignature),
        &format!("{bad:?}"),
    );
    let rotated = format!(
        "t={VECTOR_TS},v1=0000000000000000000000000000000000000000000000000000000000000000,v1={VECTOR_SIG}"
    );
    let second = verify_stripe_signature(
        VECTOR_PAYLOAD,
        &rotated,
        VECTOR_SECRET,
        DEFAULT_WEBHOOK_TOLERANCE,
        VECTOR_TS,
    );
    report.check(
        "any matching v1 signature is accepted",
        second.is_ok(),
        &format!("{second:?}"),
    );
    let mut tampered = VECTOR_PAYLOAD.to_vec();
    if let Some(byte) = tampered.last_mut() {
        *byte ^= 0x01;
    }
    let tamper = verify_stripe_signature(
        &tampered,
        &header,
        VECTOR_SECRET,
        DEFAULT_WEBHOOK_TOLERANCE,
        VECTOR_TS,
    );
    report.check(
        "a tampered body fails verification",
        tamper == Err(WebhookError::BadSignature),
        &format!("{tamper:?}"),
    );
    let missing = verify_stripe_signature(
        VECTOR_PAYLOAD,
        &format!("t={VECTOR_TS}"),
        VECTOR_SECRET,
        DEFAULT_WEBHOOK_TOLERANCE,
        VECTOR_TS,
    );
    report.check(
        "a header without v1 is rejected",
        missing == Err(WebhookError::MissingSignature),
        &format!("{missing:?}"),
    );
    let empty = verify_stripe_signature(
        VECTOR_PAYLOAD,
        &header,
        "  ",
        DEFAULT_WEBHOOK_TOLERANCE,
        VECTOR_TS,
    );
    report.check(
        "an empty webhook secret is rejected",
        empty == Err(WebhookError::EmptySecret),
        &format!("{empty:?}"),
    );
    let duplicate = verify_stripe_signature(
        VECTOR_PAYLOAD,
        &format!("t={VECTOR_TS},t={VECTOR_TS},v1={VECTOR_SIG}"),
        VECTOR_SECRET,
        DEFAULT_WEBHOOK_TOLERANCE,
        VECTOR_TS,
    );
    report.check(
        "a duplicate timestamp is rejected",
        duplicate == Err(WebhookError::DuplicateTimestamp),
        &format!("{duplicate:?}"),
    );

    let now = 1_700_000_000_i64;
    let secret = "whsec_offline_test_secret";
    let async_body = serde_json::to_vec(&json!({
        "id": "evt_offline_auth",
        "object": "event",
        "type": "issuing_authorization.updated",
        "created": now,
        "livemode": false,
        "data": {
            "object": {
                "id": "iauth_offline_1",
                "object": "issuing.authorization",
                "amount": 185,
                "approved": false,
                "currency": "usd",
                "status": "closed",
                "card": {
                    "id": "ic_offline_1",
                    "object": "issuing.card",
                    "metadata": {
                        "merchant_lock": "tonys-pizza",
                        "purchase_id": PURCHASE
                    }
                },
                "merchant_data": {
                    "name": "Tony's Pizza",
                    "network_id": "1234567890",
                    "category": "eating_places_restaurants"
                },
                "request_history": [
                    {"amount": 185, "approved": false, "reason": "webhook_timeout"}
                ]
            },
            "previous_attributes": {"status": "pending", "approved": true}
        }
    }))
    .expect("fixture");
    let sig = v1_signature(secret, now, &async_body);
    let parsed =
        verify_and_parse_async_webhook(&async_body, &format!("t={now},v1={sig}"), secret, now);
    match parsed {
        Ok(event) => {
            let auth = event.authorization();
            let ok = event.event_id == "evt_offline_auth"
                && auth.is_some_and(|auth| {
                    auth.status == AuthorizationStatus::Closed
                        && auth.status.is_final()
                        && !auth.approved
                        && auth.amount_cents == 185
                        && auth.currency == "usd"
                        && auth.merchant_lock.as_deref() == Some("tonys-pizza")
                        && auth.purchase_id.as_deref() == Some(PURCHASE)
                        && auth.merchant_name.as_deref() == Some("Tony's Pizza")
                        && auth.webhook_fallback
                        && !auth.realtime
                        && auth.card_id == "ic_offline_1"
                });
            report.check(
                "async authorization uses current status, not previous_attributes",
                ok,
                "parsed authorization did not match the current object",
            );
        }
        Err(err) => report.check(
            "async authorization uses current status, not previous_attributes",
            false,
            &err.to_string(),
        ),
    }

    let pending = json!({
        "id": "evt_offline_pending",
        "object": "event",
        "type": "issuing_authorization.created",
        "created": now,
        "livemode": false,
        "data": {
            "object": {
                "id": "iauth_offline_2",
                "object": "issuing.authorization",
                "amount": 185,
                "approved": true,
                "currency": "USD",
                "status": "pending",
                "card": "ic_offline_1"
            }
        }
    });
    match parse_async_webhook(&serde_json::to_vec(&pending).expect("pending")) {
        Ok(event) => {
            let auth = event.authorization();
            report.check(
                "a pending authorization is not final and has no merchant lock until expanded",
                auth.is_some_and(|auth| {
                    !auth.status.is_final()
                        && auth.merchant_lock.is_none()
                        && auth.currency == "usd"
                        && !auth.realtime
                        && !auth.webhook_fallback
                }),
                "pending snapshot was wrong",
            );
        }
        Err(err) => report.check(
            "a pending authorization is not final and has no merchant lock until expanded",
            false,
            &err.to_string(),
        ),
    }

    let realtime = json!({
        "id": "evt_offline_rt",
        "object": "event",
        "type": "issuing_authorization.request",
        "created": now,
        "livemode": false,
        "data": {
            "object": {
                "id": "iauth_offline_rt",
                "object": "issuing.authorization",
                "amount": 185,
                "approved": false,
                "currency": "usd",
                "status": "pending",
                "card": "ic_offline_1",
                "request_history": [{"reason": "webhook_error", "approved": false}]
            }
        }
    });
    match parse_async_webhook(&serde_json::to_vec(&realtime).expect("realtime")) {
        Ok(event) => report.check(
            "the synchronous authorization request is marked realtime",
            event.authorization().is_some_and(|auth| {
                auth.realtime && auth.webhook_fallback && !auth.status.is_final()
            }),
            "realtime flag was wrong",
        ),
        Err(err) => report.check(
            "the synchronous authorization request is marked realtime",
            false,
            &err.to_string(),
        ),
    }

    let unknown_status = json!({
        "id": "evt_bad_status",
        "object": "event",
        "type": "issuing_authorization.updated",
        "created": now,
        "livemode": false,
        "data": {
            "object": {
                "id": "iauth_bad",
                "object": "issuing.authorization",
                "amount": 185,
                "approved": false,
                "currency": "usd",
                "status": "captured",
                "card": "ic_offline_1"
            }
        }
    });
    report.check(
        "an unknown authorization status is rejected",
        matches!(
            parse_async_webhook(&serde_json::to_vec(&unknown_status).expect("status")),
            Err(WebhookError::UnknownStatus)
        ),
        "unknown status was accepted",
    );

    let other = json!({
        "id": "evt_other",
        "object": "event",
        "type": "charge.succeeded",
        "created": now,
        "livemode": false,
        "data": {"object": {"id": "ch_1", "object": "charge"}}
    });
    match parse_async_webhook(&serde_json::to_vec(&other).expect("other")) {
        Ok(event) => report.check(
            "an unrelated event still exposes its event id",
            event.event_id == "evt_other" && matches!(event.object, IssuingObject::Other { .. }),
            "other event was dropped",
        ),
        Err(err) => report.check(
            "an unrelated event still exposes its event id",
            false,
            &err.to_string(),
        ),
    }

    let card = json!({
        "id": "evt_card",
        "object": "event",
        "type": "issuing_card.updated",
        "created": now,
        "livemode": false,
        "data": {
            "object": {
                "id": "ic_offline_1",
                "object": "issuing.card",
                "status": "canceled",
                "last4": "4242",
                "metadata": {"merchant_lock": "tonys-pizza", "purchase_id": PURCHASE},
                "spending_controls": {
                    "spending_limits": [{"amount": 185, "interval": "all_time"}]
                }
            }
        }
    });
    match parse_async_webhook(&serde_json::to_vec(&card).expect("card")) {
        Ok(event) => report.check(
            "a card update exposes canceled status and the merchant lock",
            matches!(
                event.object,
                IssuingObject::Card(ref card)
                    if card.status == core_types::CardStatus::Canceled
                        && card.merchant_lock.as_deref() == Some("tonys-pizza")
                        && card.spending_limit_cents == Some(185)
            ),
            "card snapshot was wrong",
        ),
        Err(err) => report.check(
            "a card update exposes canceled status and the merchant lock",
            false,
            &err.to_string(),
        ),
    }
}

async fn check_rejected_before_http(
    issuer: &StripeIssuer,
    hits: &Arc<Mutex<Vec<Hit>>>,
    report: &mut Report,
) {
    let purchase = PurchaseId::parse(PURCHASE).expect("purchase id");
    let negative = issuer
        .create_card(request(
            &purchase,
            -1,
            "Jenny Rosen",
            &card_idempotency_key(&purchase),
        ))
        .await;
    let bad_key = issuer
        .create_card(request(&purchase, 185, "Jenny Rosen", "card:nope"))
        .await;
    let one_word = issuer
        .create_card(request(
            &purchase,
            185,
            "Jenny",
            &card_idempotency_key(&purchase),
        ))
        .await;
    let non_ascii = issuer
        .create_card(request(
            &purchase,
            185,
            "José Rosen",
            &card_idempotency_key(&purchase),
        ))
        .await;
    let long_name = issuer
        .create_card(request(
            &purchase,
            185,
            "Abcdefghijklmnopqrst Uvwx",
            &card_idempotency_key(&purchase),
        ))
        .await;
    report.check(
        "invalid creates are rejected before any http call",
        snapshot(hits).is_empty()
            && matches!(negative, Err(IssuerError::Rejected(_)))
            && matches!(bad_key, Err(IssuerError::Rejected(_)))
            && matches!(one_word, Err(IssuerError::Rejected(_)))
            && matches!(non_ascii, Err(IssuerError::Rejected(_)))
            && matches!(long_name, Err(IssuerError::Rejected(_))),
        "a rejected create reached the mock or returned the wrong error",
    );
}

async fn check_issue_cancel_reveal(
    issuer: &StripeIssuer,
    base: &str,
    hits: &Arc<Mutex<Vec<Hit>>>,
    report: &mut Report,
) {
    let purchase = PurchaseId::parse(PURCHASE).expect("purchase id");
    let key = card_idempotency_key(&purchase);
    let first = issuer
        .create_card(request(&purchase, 185, "Jenny Rosen", &key))
        .await;
    let second = issuer
        .create_card(request(&purchase, 185, "Jenny Rosen", &key))
        .await;
    let log = snapshot(hits);
    let holders = paths(&log, "POST", "/v1/issuing/cardholders");
    let creates = paths(&log, "POST", "/v1/issuing/cards");
    let (Ok(first), Ok(second)) = (&first, &second) else {
        report.check(
            "create card against the mock",
            false,
            &format!("create_card returned an error ({first:?} / {second:?})"),
        );
        return;
    };
    let first = first.clone();
    let second = second.clone();
    report.check(
        "replay returns the same card id",
        first.card_id == second.card_id && first.card_id.starts_with("ic_"),
        "card ids differed",
    );
    report.check(
        "issued card is active with last4 and the requested limit",
        first.last4 == "4242"
            && first.status == core_types::CardStatus::Active
            && first.spending_limit_cents == 185
            && first.merchant_lock.as_str() == "tonys-pizza",
        "issued card fields were wrong",
    );
    let create_ok = creates.len() == 2
        && creates.iter().all(|hit| {
            hit.authorization_ok
                && hit.idempotency_key.as_deref() == Some(key.as_str())
                && hit.stripe_version.as_deref() == Some(STRIPE_API_VERSION)
                && hit
                    .content_type
                    .as_deref()
                    .is_some_and(|value| value.starts_with("application/x-www-form-urlencoded"))
                && hit.form.get("currency").map(String::as_str) == Some("usd")
                && hit.form.get("type").map(String::as_str) == Some("virtual")
                && hit.form.get("status").map(String::as_str) == Some("active")
                && hit
                    .form
                    .get("spending_controls[spending_limits][0][amount]")
                    .map(String::as_str)
                    == Some("185")
                && hit
                    .form
                    .get("spending_controls[spending_limits][0][interval]")
                    .map(String::as_str)
                    == Some("all_time")
                && hit
                    .form
                    .get("spending_controls[spending_limits_currency]")
                    .map(String::as_str)
                    == Some("usd")
                && hit.form.get("metadata[merchant_lock]").map(String::as_str)
                    == Some("tonys-pizza")
                && hit.form.get("metadata[purchase_id]").map(String::as_str) == Some(PURCHASE)
                && !hit
                    .form
                    .keys()
                    .any(|field| field.contains("[1]") || field == "number" || field == "cvc")
                && hit
                    .form
                    .get("cardholder")
                    .is_some_and(|id| id.starts_with("ich_"))
        })
        && creates[0].form.get("cardholder") == creates[1].form.get("cardholder");
    report.check(
        "card create sends the idempotency key, exact limit, and merchant lock",
        create_ok,
        "card request form did not match",
    );
    let holder_ok = holders.len() == 2
        && holders.iter().all(|hit| {
            hit.authorization_ok
                && hit.idempotency_key.as_deref() == Some(format!("cardholder:{PURCHASE}").as_str())
                && hit.form.get("type").map(String::as_str) == Some("individual")
                && hit.form.get("name").map(String::as_str) == Some("Jenny Rosen")
                && hit.form.get("individual[first_name]").map(String::as_str) == Some("Jenny")
                && hit.form.get("individual[last_name]").map(String::as_str) == Some("Rosen")
                && hit.form.get("email").map(String::as_str) == Some(CARDHOLDER_EMAIL)
                && hit.form.get("phone_number").map(String::as_str) == Some(CARDHOLDER_PHONE)
                && hit.form.get("billing[address][line1]").map(String::as_str)
                    == Some(CARDHOLDER_ADDRESS_LINE1)
                && hit
                    .form
                    .get("billing[address][country]")
                    .map(String::as_str)
                    == Some(CARDHOLDER_COUNTRY)
                && hit.form.get("individual[dob][year]").map(String::as_str)
                    == Some(CARDHOLDER_DOB_YEAR)
                && hit.form.get("metadata[purchase_id]").map(String::as_str) == Some(PURCHASE)
        });
    report.check(
        "cardholder create is idempotent on cardholder:{purchase_id}",
        holder_ok,
        "cardholder request form did not match",
    );
    report.check(
        "pinned stripe api version is the sandbox version",
        STRIPE_API_VERSION == "2026-11-18.endive",
        STRIPE_API_VERSION,
    );

    let other = PurchaseId::generate();
    let holders_before = snapshot(hits)
        .iter()
        .filter(|hit| hit.path == "/v1/issuing/cardholders")
        .count();
    let preset = match StripeIssuer::new(IssuerConfig {
        api_key: TEST_KEY.into(),
        webhook_secret: None,
        api_base: base.into(),
        cardholder_id: Some("ich_preset_1".into()),
    }) {
        Ok(issuer) => {
            issuer
                .create_card(request(
                    &other,
                    50,
                    "José Rosen",
                    &card_idempotency_key(&other),
                ))
                .await
        }
        Err(err) => Err(err),
    };
    let after = snapshot(hits);
    let holder_count = after
        .iter()
        .filter(|hit| hit.path == "/v1/issuing/cardholders")
        .count();
    let preset_create = after.iter().find(|hit| {
        hit.method == "POST"
            && hit.path == "/v1/issuing/cards"
            && hit.idempotency_key.as_deref() == Some(card_idempotency_key(&other).as_str())
    });
    report.check(
        "STRIPE_CARDHOLDER_ID skips cardholder create and still locks the merchant",
        preset.is_ok()
            && holder_count == holders_before
            && preset_create.is_some_and(|hit| {
                hit.form.get("cardholder").map(String::as_str) == Some("ich_preset_1")
                    && hit
                        .form
                        .get("spending_controls[spending_limits][0][amount]")
                        .map(String::as_str)
                        == Some("50")
                    && hit.form.get("metadata[merchant_lock]").map(String::as_str)
                        == Some("tonys-pizza")
            }),
        "preset cardholder path was wrong",
    );

    let mismatch_id = PurchaseId::generate();
    let mismatch = issuer
        .create_card(request(
            &mismatch_id,
            99_999,
            "Jenny Rosen",
            &card_idempotency_key(&mismatch_id),
        ))
        .await;
    report.check(
        "a spending limit other than the request is refused",
        matches!(mismatch, Err(IssuerError::Rejected(ref message)) if message.contains("exact")),
        "wrong limit was accepted",
    );

    let cancel_path = format!("/v1/issuing/cards/{}", first.card_id);
    let first_cancel = issuer.cancel_card(&first.card_id).await;
    let second_cancel = issuer.cancel_card(&first.card_id).await;
    let log = snapshot(hits);
    let cancels: Vec<_> = log
        .iter()
        .filter(|hit| hit.method == "POST" && hit.path == cancel_path)
        .collect();
    let status_gets: Vec<_> = log
        .iter()
        .filter(|hit| hit.method == "GET" && hit.path == cancel_path && hit.query.is_empty())
        .collect();
    report.check(
        "cancel sends status=canceled and cancellation_reason=lost with no idempotency key",
        first_cancel.is_ok()
            && second_cancel.is_ok()
            && cancels.len() == 2
            && cancels.iter().all(|hit| {
                hit.idempotency_key.is_none()
                    && hit.form.get("status").map(String::as_str) == Some("canceled")
                    && hit.form.get("cancellation_reason").map(String::as_str) == Some("lost")
            })
            && status_gets.len() == 1,
        "cancel request was wrong",
    );

    let revealed = issuer.reveal_card(&first.card_id).await;
    match revealed {
        Ok(card) => {
            let debug = format!("{card:?}");
            let leaked = debug.contains(EXPECTED_PAN) || debug.contains(EXPECTED_CVC);
            report.check(
                "reveal returns card details and debug redacts them",
                !leaked
                    && debug.contains("[redacted]")
                    && card.card_id == first.card_id
                    && card.pan == EXPECTED_PAN
                    && card.cvc == EXPECTED_CVC
                    && card.exp_month == 12
                    && card.exp_year == 2030,
                if leaked {
                    "debug output contained a card secret"
                } else {
                    "revealed details did not match the mock"
                },
            );
        }
        Err(_) => report.check(
            "reveal returns card details and debug redacts them",
            false,
            "reveal failed",
        ),
    }
    let reveal_get = snapshot(hits)
        .into_iter()
        .find(|hit| hit.method == "GET" && hit.path == cancel_path && !hit.query.is_empty());
    let expands = reveal_get
        .as_ref()
        .map(|hit| expand_values(&hit.query))
        .unwrap_or_default();
    let reveal_query_ok = reveal_get.is_some_and(|hit| hit.idempotency_key.is_none())
        && expands == ["cvc".to_string(), "number".to_string()];
    report.check(
        "reveal expands number and cvc and sends no idempotency key",
        reveal_query_ok,
        "reveal query was wrong",
    );

    let omitted = issuer.reveal_card("ic_omit_cvc").await;
    let message = match &omitted {
        Err(err) => err.to_string(),
        Ok(_) => String::new(),
    };
    report.check(
        "missing cvc is a rejection that does not include the card number",
        matches!(omitted, Err(IssuerError::Rejected(_))) && !message.contains(OMIT_PAN),
        "omit path leaked or succeeded",
    );
}

async fn fault_drop() -> ExitCode {
    if let Err(err) = faults::install_from_env() {
        eprintln!("FAIL: install faults: {err}");
        return ExitCode::from(1);
    }
    let issuer = match StripeIssuer::from_env() {
        Ok(issuer) => issuer,
        Err(err) => {
            eprintln!("FAIL: issuer from env: {err}");
            return ExitCode::from(1);
        }
    };
    let purchase = PurchaseId::parse(PURCHASE).expect("purchase id");
    match issuer
        .create_card(request(
            &purchase,
            185,
            "Jenny Rosen",
            &card_idempotency_key(&purchase),
        ))
        .await
    {
        Err(IssuerError::Unavailable) => {
            println!("ok: fault drop returned unavailable");
            ExitCode::SUCCESS
        }
        Ok(_) => {
            eprintln!("FAIL: fault drop issued a card");
            ExitCode::from(1)
        }
        Err(err) => {
            eprintln!("FAIL: fault drop error: {err}");
            ExitCode::from(1)
        }
    }
}

fn request(purchase: &PurchaseId, amount: i64, name: &str, key: &str) -> CreateCardRequest {
    CreateCardRequest {
        purchase_id: purchase.clone(),
        idempotency_key: key.to_string(),
        spending_limit_cents: amount,
        currency: Currency::parse("usd").expect("usd"),
        merchant_lock: MerchantId::tonys_pizza(),
        cardholder_name: name.to_string(),
    }
}

fn snapshot(hits: &Arc<Mutex<Vec<Hit>>>) -> Vec<Hit> {
    hits.lock().expect("hits").clone()
}

fn paths<'a>(hits: &'a [Hit], method: &str, path: &str) -> Vec<&'a Hit> {
    hits.iter()
        .filter(|hit| hit.method == method && hit.path == path)
        .collect()
}

fn expand_values(query: &str) -> Vec<String> {
    let mut values: Vec<String> = form_urlencoded::parse(query.as_bytes())
        .filter(|(key, _)| key == "expand[]")
        .map(|(_, value)| value.into_owned())
        .collect();
    values.sort();
    values
}

fn truncate_output(stdout: &[u8], stderr: &[u8]) -> String {
    let mut text = String::new();
    text.push_str(&String::from_utf8_lossy(stdout));
    text.push_str(&String::from_utf8_lossy(stderr));
    text.chars().take(500).collect()
}

fn header_string(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

fn auth_ok(headers: &HeaderMap, expected: &str) -> bool {
    header_string(headers, "authorization")
        .is_some_and(|value| value == format!("Bearer {expected}"))
}

fn parse_form(body: &str) -> BTreeMap<String, String> {
    form_urlencoded::parse(body.as_bytes())
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

fn record(
    state: &AppState,
    method: &'static str,
    path: &str,
    query: &str,
    headers: &HeaderMap,
    form: &BTreeMap<String, String>,
) {
    state.hits.lock().expect("hits").push(Hit {
        method,
        path: path.to_string(),
        query: query.to_string(),
        idempotency_key: header_string(headers, "idempotency-key"),
        authorization_ok: auth_ok(headers, &state.api_key),
        stripe_version: header_string(headers, "stripe-version"),
        content_type: header_string(headers, "content-type"),
        form: form.clone(),
    });
}

fn json_response(status: StatusCode, body: Value) -> Response {
    (
        status,
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

fn stripe_error(status: StatusCode, message: &str) -> Response {
    json_response(
        status,
        json!({
            "error": {
                "type": "invalid_request_error",
                "code": "invalid_request_error",
                "message": message
            }
        }),
    )
}

async fn create_cardholder(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let form = parse_form(&body);
    record(
        &state,
        "POST",
        "/v1/issuing/cardholders",
        "",
        &headers,
        &form,
    );
    if !auth_ok(&headers, &state.api_key) {
        return stripe_error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let Some(idem) = header_string(&headers, "idempotency-key") else {
        return stripe_error(StatusCode::BAD_REQUEST, "missing idempotency key");
    };
    let mut holders = state.cardholders.lock().expect("cardholders");
    let id = if let Some(id) = holders.get(&idem) {
        id.clone()
    } else {
        let n = state.next_holder.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("ich_offline_{n}");
        holders.insert(idem, id.clone());
        id
    };
    json_response(
        StatusCode::OK,
        json!({"id": id, "object": "issuing.cardholder", "status": "active"}),
    )
}

async fn create_card(State(state): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let form = parse_form(&body);
    record(&state, "POST", "/v1/issuing/cards", "", &headers, &form);
    if !auth_ok(&headers, &state.api_key) {
        return stripe_error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let Some(idem) = header_string(&headers, "idempotency-key") else {
        return stripe_error(StatusCode::BAD_REQUEST, "missing idempotency key");
    };
    let mut creates = state.creates.lock().expect("creates");
    if let Some(previous) = creates.get(&idem) {
        if previous.form == form {
            return json_response(StatusCode::OK, previous.body.clone());
        }
        return stripe_error(StatusCode::BAD_REQUEST, "idempotency parameters differ");
    }
    let amount = form
        .get("spending_controls[spending_limits][0][amount]")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let returned = if amount == 99_999 { 100_000 } else { amount };
    let n = state.next_card.fetch_add(1, Ordering::SeqCst) + 1;
    let id = format!("ic_offline_{n}");
    let merchant = form
        .get("metadata[merchant_lock]")
        .cloned()
        .unwrap_or_default();
    let purchase = form
        .get("metadata[purchase_id]")
        .cloned()
        .unwrap_or_default();
    let mut limits = vec![json!({
        "amount": returned,
        "interval": "all_time",
        "categories": []
    })];
    if amount != 99_999 {
        limits.push(json!({"amount": 50000, "interval": "daily"}));
    }
    let body = json!({
        "id": id,
        "object": "issuing.card",
        "type": "virtual",
        "status": "active",
        "currency": "usd",
        "last4": "4242",
        "exp_month": 12,
        "exp_year": 2030,
        "spending_controls": {
            "spending_limits": limits,
            "spending_limits_currency": "usd"
        },
        "metadata": {
            "merchant_lock": merchant,
            "purchase_id": purchase
        }
    });
    creates.insert(
        idem,
        StoredCreate {
            form,
            body: body.clone(),
        },
    );
    drop(creates);
    state.cards.lock().expect("cards").insert(
        id.clone(),
        StoredCard {
            id,
            status: "active".into(),
            pan: EXPECTED_PAN.into(),
            cvc: EXPECTED_CVC.into(),
            last4: "4242".into(),
            exp_month: 12,
            exp_year: 2030,
        },
    );
    json_response(StatusCode::OK, body)
}

async fn update_card(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let form = parse_form(&body);
    let path = format!("/v1/issuing/cards/{id}");
    record(&state, "POST", &path, "", &headers, &form);
    if !auth_ok(&headers, &state.api_key) {
        return stripe_error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let mut cards = state.cards.lock().expect("cards");
    let Some(card) = cards.get_mut(&id) else {
        return stripe_error(StatusCode::NOT_FOUND, "no such card");
    };
    if card.status == "canceled" {
        return stripe_error(StatusCode::BAD_REQUEST, "The card is already canceled.");
    }
    if form.get("status").map(String::as_str) != Some("canceled") {
        return stripe_error(StatusCode::BAD_REQUEST, "unsupported update");
    }
    card.status = "canceled".into();
    json_response(
        StatusCode::OK,
        json!({
            "id": id,
            "object": "issuing.card",
            "status": "canceled",
            "last4": "4242"
        }),
    )
}

async fn get_card(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.unwrap_or_default();
    let path = format!("/v1/issuing/cards/{id}");
    record(&state, "GET", &path, &query, &headers, &BTreeMap::new());
    if !auth_ok(&headers, &state.api_key) {
        return stripe_error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if id == "ic_omit_cvc" {
        return json_response(
            StatusCode::OK,
            json!({
                "id": "ic_omit_cvc",
                "object": "issuing.card",
                "status": "active",
                "last4": "4444",
                "exp_month": 12,
                "exp_year": 2030,
                "number": OMIT_PAN
            }),
        );
    }
    let cards = state.cards.lock().expect("cards");
    let Some(card) = cards.get(&id) else {
        return stripe_error(StatusCode::NOT_FOUND, "no such card");
    };
    let mut body = json!({
        "id": card.id,
        "object": "issuing.card",
        "status": card.status,
        "last4": card.last4,
        "exp_month": card.exp_month,
        "exp_year": card.exp_year
    });
    let expands = expand_values(&query);
    if expands.iter().any(|value| value == "number") && expands.iter().any(|value| value == "cvc") {
        body["number"] = json!(card.pan);
        body["cvc"] = json!(card.cvc);
    }
    json_response(StatusCode::OK, body)
}
