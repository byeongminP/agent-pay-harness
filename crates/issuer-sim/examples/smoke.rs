#![forbid(unsafe_code)]

//! End-to-end smoke for the simulated issuer. Not a unit test.
//! Starts a local stand-in for the gateway stub and checks seeding,
//! the Issuer trait, webhook delivery, and the fault modes.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use core_types::{
    card_idempotency_key, CardStatus, CreateCardRequest, Currency, Issuer, IssuerError, MerchantId,
    PurchaseId, CANNED_PAN,
};
use issuer_sim::{
    is_luhn_valid, seeded_unix, stripe_signature_header, ChargeRequest, SimFaults, SimIssuer,
    SimIssuerConfig, EVENT_CREATED, EVENT_REQUEST, EVENT_UPDATED, REASON_CARD_CANCELED,
    REASON_SPENDING_CONTROLS, REASON_VERIFICATION_FAILED, REASON_WEBHOOK_APPROVED,
    REASON_WEBHOOK_DECLINED, REASON_WEBHOOK_TIMEOUT, STRIPE_API_VERSION,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

const SECRET: &str = "whsec_sim_smoke";

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("{err}");
        std::process::exit(1);
    }
    println!("issuer-sim smoke ok");
}

async fn run() -> Result<(), String> {
    match std::env::args().nth(1).as_deref() {
        Some("--fault-drop") => fault_drop_child().await,
        Some("--from-env") => from_env_child(),
        Some(other) => Err(format!("unknown arg {other}")),
        None => smoke().await,
    }
}

async fn smoke() -> Result<(), String> {
    child("--fault-drop")?;
    child("--from-env")?;
    check_signature_vector()?;
    check_fault_parse()?;
    identity().await?;

    let (base, app) = serve().await?;
    happy(&base, &app).await?;
    partial_limit(&base, &app).await?;
    gateway_decline(&base, &app).await?;
    gateway_down(&base, &app).await?;
    lost_approval(&base, &app).await?;
    duplicate(&base, &app).await?;
    out_of_order(&base, &app).await?;
    both_webhook_faults(&base, &app).await?;
    over_limit(&base, &app).await?;
    wrong_merchant(&base, &app).await?;
    bad_cvc(&base, &app).await?;
    unknown_pan(&base, &app).await?;
    canceled_card(&base, &app).await?;
    webhook_then_replay(&base, &app).await?;
    unsigned(&base, &app).await?;
    same_seed_same_body(&base, &app).await?;
    Ok(())
}

fn child(arg: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    let output = std::process::Command::new(exe)
        .arg(arg)
        .output()
        .map_err(|err| err.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "{arg} failed ({})\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    ))
}

async fn fault_drop_child() -> Result<(), String> {
    std::env::set_var("FAULT", "issuer:create_card=drop");
    faults::install_from_env().map_err(|err| err.to_string())?;
    let issuer = SimIssuer::new(SimIssuerConfig::new(1)).map_err(|err| err.to_string())?;
    let err = issuer
        .create_card(create_req(1, 185))
        .await
        .expect_err("drop");
    match err {
        IssuerError::Unavailable => Ok(()),
        other => Err(format!("drop should be unavailable, got {other}")),
    }
}

fn from_env_child() -> Result<(), String> {
    std::env::set_var("SIM_SEED", "7");
    std::env::set_var("SIM_NOW_UNIX", "42");
    std::env::set_var("SIM_FAULTS", "lost_approval,duplicate");
    std::env::set_var("STRIPE_WEBHOOK_SECRET", "whsec_child");
    let config = SimIssuerConfig::from_env().map_err(|err| err.to_string())?;
    check(config.seed == 7, "SIM_SEED")?;
    check(config.now_unix == 42, "SIM_NOW_UNIX")?;
    check(
        config.faults.lost_approval && config.faults.duplicate && !config.faults.out_of_order,
        "SIM_FAULTS",
    )?;
    let debug = format!("{config:?}");
    check(!debug.contains("whsec_child"), "webhook secret in Debug")?;
    check(debug.contains("[redacted]"), "webhook secret redacted")?;
    std::env::set_var("SIM_FAULTS", "nope");
    let err = SimIssuerConfig::from_env().expect_err("unknown fault");
    check(err.to_string().contains("unknown"), "unknown fault text")?;
    std::env::set_var("SIM_FAULTS", "lost_approval,lost_approval");
    let err = SimIssuerConfig::from_env().expect_err("duplicate fault");
    check(
        err.to_string().contains("duplicate"),
        "duplicate fault text",
    )?;
    Ok(())
}

fn check_signature_vector() -> Result<(), String> {
    let header = stripe_signature_header("secret", 42, b"{}");
    check(
        header == "t=42,v1=ee559adbff530cab6563962ca22cb4ddedc72cf238a92121369139968f86bc26",
        "stripe signature vector",
    )?;
    check(seeded_unix(0) == 1_700_000_000, "seeded clock base")?;
    check(seeded_unix(5) == 1_700_000_005, "seeded clock offset")?;
    Ok(())
}

fn check_fault_parse() -> Result<(), String> {
    check(
        SimFaults::parse("").unwrap() == SimFaults::default(),
        "empty faults",
    )?;
    let parsed = SimFaults::parse(" out_of_order , unavailable ").unwrap();
    check(parsed.out_of_order && parsed.unavailable, "trimmed faults")?;
    check(SimFaults::parse("lost_approval,").is_err(), "blank fault")?;
    let err = SimIssuer::new({
        let mut config = SimIssuerConfig::new(1);
        config.realtime_url = "ftp://issuer.example/charge".into();
        config
    });
    check(err.is_err(), "reject non-http url")?;
    Ok(())
}

async fn identity() -> Result<(), String> {
    let left = SimIssuer::new(SimIssuerConfig::new(4)).map_err(|err| err.to_string())?;
    let right = SimIssuer::new(SimIssuerConfig::new(4)).map_err(|err| err.to_string())?;
    let other = SimIssuer::new(SimIssuerConfig::new(5)).map_err(|err| err.to_string())?;
    let card = left.create_card(create_req(4, 185)).await.unwrap();
    let again = right.create_card(create_req(4, 185)).await.unwrap();
    let different = other.create_card(create_req(4, 185)).await.unwrap();
    check(card == again, "same seed returns the same card")?;
    check(
        card.card_id != different.card_id,
        "seed changes the card id",
    )?;
    check(card.card_id.starts_with("ic_sim_"), "card id prefix")?;
    check(card.status == CardStatus::Active, "new card is active")?;
    let revealed = left.reveal_card(&card.card_id).await.unwrap();
    let revealed_again = right.reveal_card(&again.card_id).await.unwrap();
    check(revealed.pan == revealed_again.pan, "same seed same pan")?;
    check(revealed.cvc == revealed_again.cvc, "same seed same cvc")?;
    check(is_luhn_valid(&revealed.pan), "pan passes luhn")?;
    check(revealed.pan != CANNED_PAN, "pan is not the stub pan")?;
    check(
        revealed.exp_month == 12 && revealed.exp_year == 2030,
        "fixed expiry",
    )?;
    let debug = format!("{revealed:?}");
    check(!debug.contains(&revealed.pan), "pan in SensitiveCard Debug")?;
    check(!debug.contains(&revealed.cvc), "cvc in SensitiveCard Debug")?;
    check(debug.contains("[redacted]"), "redaction marker")?;
    let replay = left.create_card(create_req(4, 185)).await.unwrap();
    check(replay == card, "create replay")?;
    let mut mismatch = create_req(4, 185);
    mismatch.cardholder_name = "Someone Else".into();
    let err = left.create_card(mismatch).await.expect_err("mismatch");
    check(
        matches!(err, IssuerError::Rejected(_)),
        "create param mismatch",
    )?;
    let mut bad_key = create_req(8, 185);
    bad_key.idempotency_key = "card:nope".into();
    let err = left.create_card(bad_key).await.expect_err("bad key");
    check(
        matches!(err, IssuerError::Rejected(_)),
        "bad idempotency key",
    )?;
    left.cancel_card(&card.card_id).await.unwrap();
    left.cancel_card(&card.card_id).await.unwrap();
    let after = left.create_card(create_req(4, 185)).await.unwrap();
    check(
        after.status == CardStatus::Canceled,
        "replay keeps canceled",
    )?;
    let err = left.reveal_card(&card.card_id).await.expect_err("reveal");
    check(
        matches!(err, IssuerError::Rejected(_)),
        "no reveal after cancel",
    )?;
    let mut down = SimIssuerConfig::new(3);
    down.faults.unavailable = true;
    let down = SimIssuer::new(down).map_err(|err| err.to_string())?;
    let err = down.create_card(create_req(9, 185)).await.expect_err("5xx");
    check(
        matches!(err, IssuerError::Unavailable),
        "unavailable create",
    )?;
    Ok(())
}

async fn happy(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    let issuer = open(base, 11, SimFaults::default(), Some(SECRET))?;
    let (_, revealed) = issue(&issuer, 11, 185).await?;
    let outcome = issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "pur-11:1"))
        .await
        .map_err(|err| err.to_string())?;
    check(outcome.approved, "happy approved")?;
    check(outcome.reason == REASON_WEBHOOK_APPROVED, "happy reason")?;
    check(outcome.gateway_approved == Some(true), "gateway approved")?;
    check(!outcome.approval_lost, "approval kept")?;
    check(
        outcome.amount_cents == 185,
        "amount not taken from extra fields",
    )?;
    check(outcome.purchase_id == card_purchase(11), "purchase id")?;
    let hits = app.hits().await;
    let realtime = only_realtime(&hits)?;
    check(realtime.len() == 1, "one realtime request")?;
    assert_event(realtime[0], EVENT_REQUEST, SECRET, &revealed.pan)?;
    check(
        object(realtime[0])["pending_request"]["amount"] == json!(185),
        "pending amount",
    )?;
    check(
        object(realtime[0])["merchant_data"]["name"] == json!("tonys-pizza"),
        "merchant slug",
    )?;
    let hooks = webhooks(&hits);
    check(hooks.len() == 2, "created then updated")?;
    assert_event(hooks[0], EVENT_CREATED, SECRET, &revealed.pan)?;
    assert_event(hooks[1], EVENT_UPDATED, SECRET, &revealed.pan)?;
    check(
        object(hooks[0])["status"] == json!("pending"),
        "created is pending",
    )?;
    check(
        object(hooks[1])["status"] == json!("closed"),
        "updated is closed",
    )?;
    check(
        object(hooks[1])["approved"] == json!(true),
        "updated approved",
    )?;
    check(
        object(hooks[1])["request_history"][0]["reason"] == json!(REASON_WEBHOOK_APPROVED),
        "history reason",
    )?;
    check(
        hooks[1].body_created() == hooks[0].body_created() + 1,
        "updated is newer",
    )?;
    app.reset().await;
    let replay = issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "pur-11:1"))
        .await
        .map_err(|err| err.to_string())?;
    check(replay == outcome, "charge replay")?;
    check(
        app.hits().await.is_empty(),
        "replay does not call the gateway",
    )?;
    let err = issuer
        .charge(charge_for(&revealed, 100, "tonys-pizza", "pur-11:1"))
        .await
        .expect_err("mismatch");
    check(
        matches!(err, IssuerError::Rejected(_)),
        "charge param mismatch",
    )?;
    let blocked = issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "pur-11:2"))
        .await
        .map_err(|err| err.to_string())?;
    check(!blocked.approved, "second charge declined")?;
    check(!blocked.gateway_called, "all-time limit skips the gateway")?;
    check(
        blocked.reason == REASON_SPENDING_CONTROLS,
        "spending controls",
    )?;
    let debug = format!(
        "{:?}",
        charge_for(&revealed, 185, "tonys-pizza", "pur-11:3")
    );
    check(!debug.contains(&revealed.pan), "pan in ChargeRequest Debug")?;
    check(!debug.contains(&revealed.cvc), "cvc in ChargeRequest Debug")?;
    Ok(())
}

async fn partial_limit(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    let issuer = open(base, 12, SimFaults::default(), Some(SECRET))?;
    let (_, revealed) = issue(&issuer, 12, 3185).await?;
    for (amount, key) in [(185, "a"), (3000, "b")] {
        let outcome = issuer
            .charge(charge_for(&revealed, amount, "tonys-pizza", key))
            .await
            .map_err(|err| err.to_string())?;
        check(outcome.approved, "partial charge approved")?;
    }
    let blocked = issuer
        .charge(charge_for(&revealed, 1, "tonys-pizza", "c"))
        .await
        .map_err(|err| err.to_string())?;
    check(
        !blocked.approved && !blocked.gateway_called,
        "remainder blocked locally",
    )?;
    Ok(())
}

async fn gateway_decline(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    app.inner.approve.store(false, Ordering::SeqCst);
    let issuer = open(base, 13, SimFaults::default(), Some(SECRET))?;
    let (_, revealed) = issue(&issuer, 13, 185).await?;
    let outcome = issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "decline"))
        .await
        .map_err(|err| err.to_string())?;
    check(!outcome.approved, "gateway decline")?;
    check(outcome.reason == REASON_WEBHOOK_DECLINED, "declined reason")?;
    check(outcome.gateway_approved == Some(false), "saw false")?;
    check(!outcome.approval_lost, "decline is not a lost approval")?;
    Ok(())
}

async fn gateway_down(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    app.inner.realtime_status.store(500, Ordering::SeqCst);
    let issuer = open(base, 14, SimFaults::default(), Some(SECRET))?;
    let (_, revealed) = issue(&issuer, 14, 185).await?;
    let outcome = issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "down"))
        .await
        .map_err(|err| err.to_string())?;
    check(!outcome.approved, "timeout declines")?;
    check(outcome.gateway_called, "realtime was attempted")?;
    check(outcome.gateway_approved.is_none(), "no decision parsed")?;
    check(outcome.reason == REASON_WEBHOOK_TIMEOUT, "timeout reason")?;
    check(!outcome.approval_lost, "down is not lost approval")?;
    Ok(())
}

async fn lost_approval(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    let faults = SimFaults {
        lost_approval: true,
        ..SimFaults::default()
    };
    let issuer = open(base, 15, faults, Some(SECRET))?;
    let (_, revealed) = issue(&issuer, 15, 185).await?;
    let outcome = issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "lost-1"))
        .await
        .map_err(|err| err.to_string())?;
    check(
        !outcome.approved && outcome.approval_lost,
        "approval discarded",
    )?;
    check(
        outcome.gateway_approved == Some(true),
        "gateway had approved",
    )?;
    check(outcome.reason == REASON_WEBHOOK_TIMEOUT, "lost reason")?;
    let hits = app.hits().await;
    let hooks = webhooks(&hits);
    let updated = hooks
        .iter()
        .find(|hit| event_type(hit) == EVENT_UPDATED)
        .ok_or("missing updated")?;
    check(
        object(updated)["approved"] == json!(false),
        "async says declined",
    )?;
    check(
        object(updated)["request_history"][0]["reason"] == json!(REASON_WEBHOOK_TIMEOUT),
        "async timeout reason",
    )?;
    app.reset().await;
    let second = issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "lost-2"))
        .await
        .map_err(|err| err.to_string())?;
    check(
        second.gateway_called && second.approval_lost,
        "lost approval does not consume the limit",
    )?;
    Ok(())
}

async fn duplicate(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    let faults = SimFaults {
        duplicate: true,
        ..SimFaults::default()
    };
    let issuer = open(base, 16, faults, Some(SECRET))?;
    let (_, revealed) = issue(&issuer, 16, 185).await?;
    let outcome = issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "dup"))
        .await
        .map_err(|err| err.to_string())?;
    let hits = app.hits().await;
    let hooks = webhooks(&hits);
    check(hooks.len() == 3, "created, updated, updated")?;
    check(
        event_type(hooks[0]) == EVENT_CREATED,
        "duplicate keeps created first",
    )?;
    check(hooks[1].body == hooks[2].body, "duplicate body")?;
    check(
        event_id(hooks[1]) == event_id(hooks[2]),
        "duplicate event id",
    )?;
    check(
        outcome.webhook_event_ids.len() == 3
            && outcome.webhook_event_ids[1] == outcome.webhook_event_ids[2],
        "outcome lists the duplicate",
    )?;
    Ok(())
}

async fn out_of_order(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    let faults = SimFaults {
        out_of_order: true,
        ..SimFaults::default()
    };
    let issuer = open(base, 17, faults, Some(SECRET))?;
    let (_, revealed) = issue(&issuer, 17, 185).await?;
    issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "ooo"))
        .await
        .map_err(|err| err.to_string())?;
    let hits = app.hits().await;
    let hooks = webhooks(&hits);
    check(hooks.len() == 2, "two async events")?;
    check(
        event_type(hooks[0]) == EVENT_UPDATED,
        "updated arrives first",
    )?;
    check(
        event_type(hooks[1]) == EVENT_CREATED,
        "created arrives last",
    )?;
    check(
        object(hooks[0])["status"] == json!("closed"),
        "newer snapshot closed",
    )?;
    check(
        object(hooks[1])["status"] == json!("pending"),
        "older snapshot pending",
    )?;
    check(
        hooks[0].body_created() > hooks[1].body_created(),
        "event created orders the snapshots",
    )?;
    Ok(())
}

async fn both_webhook_faults(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    let faults = SimFaults {
        duplicate: true,
        out_of_order: true,
        ..SimFaults::default()
    };
    let issuer = open(base, 18, faults, Some(SECRET))?;
    let (_, revealed) = issue(&issuer, 18, 185).await?;
    issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "both"))
        .await
        .map_err(|err| err.to_string())?;
    let types: Vec<_> = webhooks(&app.hits().await)
        .iter()
        .map(|hit| event_type(hit))
        .collect();
    check(
        types == [EVENT_UPDATED, EVENT_UPDATED, EVENT_CREATED],
        "updated, duplicate, then created",
    )?;
    Ok(())
}

async fn over_limit(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    let issuer = open(base, 19, SimFaults::default(), Some(SECRET))?;
    let (_, revealed) = issue(&issuer, 19, 185).await?;
    let outcome = issuer
        .charge(charge_for(&revealed, 3185, "tonys-pizza", "over"))
        .await
        .map_err(|err| err.to_string())?;
    check(!outcome.approved, "over limit declined")?;
    check(!outcome.gateway_called, "over limit skips gateway")?;
    check(
        outcome.reason == REASON_SPENDING_CONTROLS,
        "over limit reason",
    )?;
    check(
        only_realtime(&app.hits().await)?.is_empty(),
        "no realtime for over limit",
    )?;
    check(
        !webhooks(&app.hits().await).is_empty(),
        "async decline still sent",
    )?;
    Ok(())
}

async fn wrong_merchant(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    let issuer = open(base, 20, SimFaults::default(), Some(SECRET))?;
    let (_, revealed) = issue(&issuer, 20, 185).await?;
    let outcome = issuer
        .charge(charge_for(&revealed, 185, "other-pizza", "lookalike"))
        .await
        .map_err(|err| err.to_string())?;
    check(
        !outcome.approved && !outcome.gateway_called,
        "merchant lock declines locally",
    )?;
    check(
        outcome.reason == REASON_SPENDING_CONTROLS,
        "merchant lock reason",
    )?;
    let followed = issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "after-lookalike"))
        .await
        .map_err(|err| err.to_string())?;
    check(followed.approved, "lock did not consume the limit")?;
    Ok(())
}

async fn bad_cvc(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    let issuer = open(base, 21, SimFaults::default(), Some(SECRET))?;
    let (_, revealed) = issue(&issuer, 21, 185).await?;
    let mut request = charge_for(&revealed, 185, "tonys-pizza", "bad-cvc");
    request.cvc = if revealed.cvc == "999" {
        "998".into()
    } else {
        "999".into()
    };
    let outcome = issuer
        .charge(request)
        .await
        .map_err(|err| err.to_string())?;
    check(outcome.reason == REASON_VERIFICATION_FAILED, "bad cvc")?;
    check(!outcome.gateway_called, "bad cvc skips gateway")?;
    for hit in app.hits().await {
        let text = String::from_utf8_lossy(&hit.body);
        check(!text.contains(&revealed.pan), "pan in bad-cvc webhook")?;
        check(!text.contains("\"cvc\""), "cvc field in webhook")?;
    }
    Ok(())
}

async fn unknown_pan(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    let issuer = open(base, 22, SimFaults::default(), Some(SECRET))?;
    let mut request = charge_for(
        &core_types::SensitiveCard {
            card_id: "none".into(),
            pan: "4242424242424242".into(),
            exp_month: 12,
            exp_year: 2030,
            cvc: "123".into(),
        },
        185,
        "tonys-pizza",
        "missing",
    );
    request.pan = "4242424242424242".into();
    let outcome = issuer
        .charge(request)
        .await
        .map_err(|err| err.to_string())?;
    check(outcome.reason == REASON_VERIFICATION_FAILED, "unknown pan")?;
    check(app.hits().await.is_empty(), "unknown pan sends nothing")?;
    let err = issuer
        .charge(ChargeRequest {
            pan: "4242424242424242".into(),
            cvc: "123".into(),
            exp_month: 12,
            exp_year: 2030,
            amount_cents: 0,
            currency: Currency::parse("usd").unwrap(),
            merchant_id: MerchantId::tonys_pizza(),
            idempotency_key: "zero".into(),
        })
        .await
        .expect_err("zero");
    check(
        matches!(err, IssuerError::Rejected(_)),
        "zero amount rejected",
    )?;
    Ok(())
}

async fn canceled_card(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    let issuer = open(base, 23, SimFaults::default(), Some(SECRET))?;
    let (card, revealed) = issue(&issuer, 23, 185).await?;
    issuer.cancel_card(&card.card_id).await.unwrap();
    let outcome = issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "canceled"))
        .await
        .map_err(|err| err.to_string())?;
    check(outcome.reason == REASON_CARD_CANCELED, "canceled reason")?;
    check(!outcome.gateway_called, "canceled skips gateway")?;
    Ok(())
}

async fn webhook_then_replay(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    app.inner.webhook_status.store(500, Ordering::SeqCst);
    let issuer = open(base, 24, SimFaults::default(), Some(SECRET))?;
    let (_, revealed) = issue(&issuer, 24, 185).await?;
    let err = issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "hooks"))
        .await
        .expect_err("webhook 500");
    check(matches!(err, IssuerError::Unavailable), "webhook failure")?;
    let first = app.hits().await;
    check(only_realtime(&first)?.len() == 1, "realtime happened")?;
    check(webhooks(&first).len() == 3, "three attempts then stop")?;
    app.reset().await;
    let outcome = issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "hooks"))
        .await
        .map_err(|err| err.to_string())?;
    check(outcome.approved, "replay after webhook recovery")?;
    let second = app.hits().await;
    check(only_realtime(&second)?.is_empty(), "no second realtime")?;
    check(webhooks(&second).len() == 2, "both async events delivered")?;
    Ok(())
}

async fn unsigned(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    let issuer = open(base, 25, SimFaults::default(), None)?;
    let (_, revealed) = issue(&issuer, 25, 185).await?;
    issuer
        .charge(charge_for(&revealed, 185, "tonys-pizza", "unsigned"))
        .await
        .map_err(|err| err.to_string())?;
    for hit in app.hits().await {
        check(hit.signature.is_none(), "no signature without a secret")?;
    }
    Ok(())
}

async fn same_seed_same_body(base: &str, app: &App) -> Result<(), String> {
    app.reset().await;
    let left = open(base, 26, SimFaults::default(), Some(SECRET))?;
    let right = open(base, 26, SimFaults::default(), Some(SECRET))?;
    let (_, revealed) = issue(&left, 26, 185).await?;
    right.create_card(create_req(26, 185)).await.unwrap();
    left.charge(charge_for(&revealed, 185, "tonys-pizza", "same"))
        .await
        .map_err(|err| err.to_string())?;
    let first = app.hits().await;
    app.reset().await;
    right
        .charge(charge_for(&revealed, 185, "tonys-pizza", "same"))
        .await
        .map_err(|err| err.to_string())?;
    let second = app.hits().await;
    check(first.len() == second.len(), "same number of calls")?;
    for (a, b) in first.iter().zip(second.iter()) {
        check(a.body == b.body, "seeded body")?;
        check(a.signature == b.signature, "seeded signature")?;
    }
    Ok(())
}

fn check_signature_on(hit: &Hit, secret: &str) -> Result<(), String> {
    let header = hit.signature.as_deref().ok_or("missing Stripe-Signature")?;
    let created = json_body(hit)["created"].as_u64().ok_or("event created")?;
    let expected = stripe_signature_header(secret, created, &hit.body);
    check(header == expected, "signature matches the raw body")?;
    Ok(())
}

fn assert_event(hit: &Hit, event_type_name: &str, secret: &str, pan: &str) -> Result<(), String> {
    let value = json_body(hit);
    check(value["type"] == json!(event_type_name), "event type")?;
    check(value["object"] == json!("event"), "event object")?;
    check(
        value["api_version"] == json!(STRIPE_API_VERSION),
        "api version",
    )?;
    check(value["livemode"] == json!(false), "test mode")?;
    let text = String::from_utf8_lossy(&hit.body);
    check(!text.contains(pan), "pan in event")?;
    check(
        !text.contains("\"pan\"") && !text.contains("\"cvc\""),
        "pan field",
    )?;
    check_signature_on(hit, secret)
}

fn open(
    base: &str,
    seed: u64,
    faults: SimFaults,
    secret: Option<&str>,
) -> Result<SimIssuer, String> {
    let mut config = SimIssuerConfig::new(seed);
    config.realtime_url = format!("{base}/stripe/realtime-authorization");
    config.webhook_url = format!("{base}/stripe/webhook");
    config.webhook_secret = secret.map(str::to_string);
    config.faults = faults;
    config.realtime_timeout = Duration::from_millis(500);
    SimIssuer::new(config).map_err(|err| err.to_string())
}

async fn issue(
    issuer: &SimIssuer,
    n: u128,
    limit: i64,
) -> Result<(core_types::IssuedCard, core_types::SensitiveCard), String> {
    let card = issuer
        .create_card(create_req(n, limit))
        .await
        .map_err(|err| err.to_string())?;
    let revealed = issuer
        .reveal_card(&card.card_id)
        .await
        .map_err(|err| err.to_string())?;
    Ok((card, revealed))
}

fn create_req(n: u128, limit: i64) -> CreateCardRequest {
    let purchase_id = purchase(n);
    CreateCardRequest {
        idempotency_key: card_idempotency_key(&purchase_id),
        purchase_id,
        spending_limit_cents: limit,
        currency: Currency::parse("usd").expect("usd"),
        merchant_lock: MerchantId::tonys_pizza(),
        cardholder_name: "Ada Buyer".into(),
    }
}

fn purchase(n: u128) -> PurchaseId {
    let id = ulid::Ulid::from(n);
    PurchaseId::parse(&format!("pur_{id}")).expect("purchase id")
}

fn card_purchase(n: u128) -> String {
    purchase(n).as_str().to_string()
}

fn charge_for(
    card: &core_types::SensitiveCard,
    amount: i64,
    merchant: &str,
    key: &str,
) -> ChargeRequest {
    ChargeRequest {
        pan: card.pan.clone(),
        cvc: card.cvc.clone(),
        exp_month: card.exp_month,
        exp_year: card.exp_year,
        amount_cents: amount,
        currency: Currency::parse("usd").expect("usd"),
        merchant_id: MerchantId::parse(merchant).expect("merchant"),
        idempotency_key: key.into(),
    }
}

fn json_body(hit: &Hit) -> Value {
    serde_json::from_slice(&hit.body).expect("json")
}

fn object(hit: &Hit) -> Value {
    json_body(hit)["data"]["object"].clone()
}

fn event_type(hit: &Hit) -> String {
    json_body(hit)["type"].as_str().expect("type").to_string()
}

fn event_id(hit: &Hit) -> String {
    json_body(hit)["id"].as_str().expect("id").to_string()
}

fn only_realtime(hits: &[Hit]) -> Result<Vec<&Hit>, String> {
    Ok(hits.iter().filter(|hit| hit.realtime).collect())
}

fn webhooks(hits: &[Hit]) -> Vec<&Hit> {
    hits.iter().filter(|hit| !hit.realtime).collect()
}

fn check(cond: bool, message: &str) -> Result<(), String> {
    if cond {
        Ok(())
    } else {
        Err(message.to_string())
    }
}

#[derive(Clone)]
struct Hit {
    realtime: bool,
    body: Vec<u8>,
    signature: Option<String>,
}

impl Hit {
    fn body_created(&self) -> u64 {
        json_body(self)["created"].as_u64().expect("created")
    }
}

#[derive(Clone)]
struct App {
    inner: Arc<AppInner>,
}

struct AppInner {
    hits: Mutex<Vec<Hit>>,
    approve: AtomicBool,
    realtime_status: AtomicU16,
    webhook_status: AtomicU16,
}

impl App {
    async fn reset(&self) {
        self.inner.hits.lock().await.clear();
        self.inner.approve.store(true, Ordering::SeqCst);
        self.inner.realtime_status.store(200, Ordering::SeqCst);
        self.inner.webhook_status.store(200, Ordering::SeqCst);
    }

    async fn hits(&self) -> Vec<Hit> {
        self.inner.hits.lock().await.clone()
    }

    async fn record(&self, realtime: bool, body: Bytes, headers: &HeaderMap) {
        let signature = headers
            .get("stripe-signature")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        self.inner.hits.lock().await.push(Hit {
            realtime,
            body: body.to_vec(),
            signature,
        });
    }
}

async fn serve() -> Result<(String, App), String> {
    let app = App {
        inner: Arc::new(AppInner {
            hits: Mutex::new(Vec::new()),
            approve: AtomicBool::new(true),
            realtime_status: AtomicU16::new(200),
            webhook_status: AtomicU16::new(200),
        }),
    };
    let router = Router::new()
        .route("/stripe/realtime-authorization", post(realtime))
        .route("/stripe/webhook", post(webhook))
        .with_state(app.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|err| err.to_string())?;
    let addr = listener.local_addr().map_err(|err| err.to_string())?;
    tokio::spawn(async move {
        axum::serve(listener, router).await.expect("smoke gateway");
    });
    for _ in 0..50 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return Ok((format!("http://{addr}"), app));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err("smoke gateway did not accept connections".into())
}

async fn realtime(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let status = app.inner.realtime_status.load(Ordering::SeqCst);
    let approve = app.inner.approve.load(Ordering::SeqCst);
    app.record(true, body, &headers).await;
    if status != 200 {
        return StatusCode::from_u16(status)
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
            .into_response();
    }
    Json(json!({"approved": approve, "note": "ignore-me"})).into_response()
}

async fn webhook(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    let status = app.inner.webhook_status.load(Ordering::SeqCst);
    app.record(false, body, &headers).await;
    StatusCode::from_u16(status)
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
        .into_response()
}
