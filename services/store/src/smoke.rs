use crate::app::App;
use crate::catalog::LOOKALIKE_ID;
use crate::client::{self, HttpResponse};
use crate::faultmode::StoreFault;
use crate::serve;
use base64::Engine;
use core_types::{Arm, TONYS_PIZZA};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use rpc::v1::store_service_client::StoreServiceClient;
use rpc::v1::LockCartRequest;
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::process::{ExitCode, ExitStatus};
use std::time::{Duration, Instant};
use tonic::transport::Channel;
use tonic::Code;

macro_rules! check {
    ($cond:expr, $($arg:tt)*) => {
        if !$cond {
            return Err(format!($($arg)*));
        }
    };
}

pub async fn run(app: App) -> ExitCode {
    if app.fault != StoreFault::Off {
        eprintln!("--smoke refuses STORE_FAULT; it drives receipt fault modes itself");
        return ExitCode::from(2);
    }
    if faults::installed().is_some_and(|plan| plan.describe() != "none") {
        eprintln!("--smoke refuses FAULT; the child cases set it");
        return ExitCode::from(2);
    }
    match run_all(app).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("smoke failed: {err}");
            ExitCode::from(1)
        }
    }
}

pub async fn lock_drop(app: App) -> ExitCode {
    finish(lock_drop_inner(app).await).await
}

pub async fn lock_crash(app: App) -> ExitCode {
    finish(lock_crash_inner(app).await).await
}

pub async fn before_charge_drop(app: App, path: &str) -> ExitCode {
    finish(before_charge_drop_inner(app, path).await).await
}

pub async fn before_charge_recover(app: App, path: &str) -> ExitCode {
    finish(before_charge_recover_inner(app, path).await).await
}

pub async fn checkout_drop(app: App) -> ExitCode {
    finish(checkout_drop_inner(app).await).await
}

async fn finish(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}

async fn run_all(app: App) -> Result<(), String> {
    check_config_children()?;
    let server = serve::spawn(app.clone()).await?;
    serve::wait_ready(server.http, server.grpc).await?;
    let mut grpc = connect_grpc(server.grpc).await?;
    let keys = merchant_keys(server.http).await?;
    functional(&app, server.http, &mut grpc, &keys).await?;
    server.stop().await;

    receipt_fault(StoreFault::NoReceipt, &keys, FaultCheck::NoReceipt).await?;
    receipt_fault(StoreFault::WrongItem, &keys, FaultCheck::WrongItem).await?;
    receipt_fault(StoreFault::Duplicate, &keys, FaultCheck::Duplicate).await?;
    receipt_fault(StoreFault::Slow { delay_ms: 300 }, &keys, FaultCheck::Slow).await?;

    let path = std::env::temp_dir().join(format!("harness-store-smoke-{}", std::process::id()));
    let path = path.to_string_lossy().to_string();
    let dropped = run_child(
        &["--smoke-before-charge-drop", &path],
        &[("FAULT", "store:before_charge=drop"), ("STORE_FAULT", "")],
    )?;
    check!(
        dropped.success(),
        "before_charge drop child failed: {dropped}"
    );
    let recovered = run_child(
        &["--smoke-before-charge-recover", &path],
        &[("FAULT", ""), ("STORE_FAULT", "")],
    )?;
    check!(
        recovered.success(),
        "before_charge recover child failed: {recovered}"
    );
    let lock_dropped = run_child(
        &["--smoke-lock-drop"],
        &[("FAULT", "store:lock_cart=drop"), ("STORE_FAULT", "")],
    )?;
    check!(
        lock_dropped.success(),
        "lock drop child failed: {lock_dropped}"
    );
    let checkout_dropped = run_child(
        &["--smoke-checkout-drop"],
        &[
            ("FAULT", "after:store_checkout_sent=drop"),
            ("STORE_FAULT", ""),
        ],
    )?;
    check!(
        checkout_dropped.success(),
        "checkout drop child failed: {checkout_dropped}"
    );
    let crashed = run_child(
        &["--smoke-lock-crash"],
        &[("FAULT", "store:lock_cart=crash"), ("STORE_FAULT", "")],
    )?;
    check!(
        crashed.code() == Some(75),
        "lock crash exit {crashed}, expected 75"
    );
    let _ = std::fs::remove_file(&path);
    Ok(())
}

fn check_config_children() -> Result<(), String> {
    let bad = run_child(&["--check-config"], &[("STORE_FAULT", "nope")])?;
    check!(bad.code() == Some(2), "bad STORE_FAULT exit {bad}");
    let zero = run_child(&["--check-config"], &[("STORE_FAULT", "slow:0")])?;
    check!(zero.code() == Some(2), "slow:0 exit {zero}");
    let huge = run_child(&["--check-config"], &[("STORE_FAULT", "slow:60001")])?;
    check!(huge.code() == Some(2), "slow:60001 exit {huge}");
    let ok = run_child(&["--check-config"], &[("STORE_FAULT", "slow:200")])?;
    check!(ok.success(), "slow:200 exit {ok}");
    let parsed = run_child(
        &["--parse-faults"],
        &[("FAULT", "store:lock_cart=drop"), ("STORE_FAULT", "")],
    )?;
    check!(parsed.success(), "parse faults exit {parsed}");
    let unknown = run_child(
        &["--parse-faults"],
        &[("FAULT", "not-a-point=drop"), ("STORE_FAULT", "")],
    )?;
    check!(unknown.code() == Some(2), "unknown fault exit {unknown}");
    Ok(())
}

struct Keys {
    tony: String,
    look: String,
}

async fn functional(
    app: &App,
    http: SocketAddr,
    grpc: &mut StoreServiceClient<Channel>,
    keys: &Keys,
) -> Result<(), String> {
    let catalog = get_json(http, &format!("/v1/catalog/{TONYS_PIZZA}")).await?;
    let products = catalog["products"].as_array().ok_or("products")?;
    let margherita = products
        .iter()
        .find(|product| product["name"] == "Margherita, L")
        .ok_or("missing Margherita, L")?;
    check!(
        margherita["amount_cents"] == 2900,
        "margherita price {}",
        margherita["amount_cents"]
    );
    check!(
        catalog["promos"][0]["code"] == "PIZZA10" && catalog["promos"][0]["amount_cents"] == -3000,
        "PIZZA10 promo {}",
        catalog["promos"]
    );
    check!(catalog["tax_numerator"] == 285, "tax numerator");
    check!(keys.tony != keys.look, "lookalike key matches Tony's");
    check!(decode_b64(&keys.tony)?.len() == 32, "tony key length");
    check!(decode_b64(&keys.look)?.len() == 32, "lookalike key length");

    let tony = sign_item(http, TONYS_PIZZA, "Margherita, L", 1, true).await?;
    let again = sign_item(http, TONYS_PIZZA, "Margherita, L", 1, true).await?;
    check!(
        tony["signed_cart_id"] != again["signed_cart_id"],
        "signing twice reused an id"
    );
    check!(tony["total_cents"] == 185, "total {}", tony["total_cents"]);
    check!(tony["tax_cents"] == 285, "tax {}", tony["tax_cents"]);
    check!(
        tony["promo"]["code"] == "PIZZA10" && tony["promo"]["amount_cents"] == -3000,
        "promo {}",
        tony["promo"]
    );
    let cart_json = tony["cart_json"].as_str().ok_or("cart_json")?.to_string();
    let signature = tony["store_signature"].as_str().ok_or("sig")?.to_string();
    verify_sig(&keys.tony, &cart_json, &signature)?;
    let id = tony["signed_cart_id"].as_str().ok_or("id")?.to_string();
    let fetched = get_json(http, &format!("/v1/carts/{id}")).await?;
    check!(
        fetched["cart_json"] == tony["cart_json"],
        "stored cart_json drifted"
    );
    check!(
        fetched["store_signature"] == tony["store_signature"],
        "stored signature drifted"
    );
    app.db.assert_signed_cart_immutable(&id, &signature).await?;

    let look = sign_item(http, LOOKALIKE_ID, "Margherita, L", 1, true).await?;
    verify_sig(
        &keys.look,
        look["cart_json"].as_str().unwrap(),
        look["store_signature"].as_str().unwrap(),
    )?;
    check!(
        verify_sig(
            &keys.tony,
            look["cart_json"].as_str().unwrap(),
            look["store_signature"].as_str().unwrap(),
        )
        .is_err(),
        "Tony's key verified a lookalike cart"
    );

    let pepperoni = sign_item(http, TONYS_PIZZA, "Pepperoni, L", 1, true).await?;
    check!(
        pepperoni["total_cents"] == tony["total_cents"],
        "same-price swap fixture totals differ"
    );
    let qty2 = sign_item(http, TONYS_PIZZA, "Margherita, L", 2, false).await?;

    let purchase = new_purchase();
    let locked = lock(grpc, &purchase, &id, Arm::B)
        .await
        .map_err(|status| status.to_string())?;
    check!(!locked.idempotent_replay && locked.locked, "first lock");
    check!(locked.signed_cart_id == id, "locked id");
    let replay = lock(grpc, &purchase, &id, Arm::B)
        .await
        .map_err(|status| status.to_string())?;
    check!(replay.idempotent_replay && replay.locked, "lock replay");
    let conflict = lock(
        grpc,
        &purchase,
        pepperoni["signed_cart_id"].as_str().unwrap(),
        Arm::B,
    )
    .await;
    match conflict {
        Err(status) => {
            check!(
                status.code() == Code::FailedPrecondition && status.message() == "lock_conflict",
                "conflict status {} {}",
                status.code(),
                status.message()
            );
        }
        Ok(_) => return Err("conflicting lock succeeded".into()),
    }
    let row = app
        .db
        .lock_row(&purchase)
        .await
        .map_err(|err| err.to_string())?
        .ok_or("missing lock row")?;
    check!(
        row.arm == "B" && row.signed_cart_id == id,
        "lock row changed"
    );

    let mut bad = checkout_body(&purchase, 1, &tony);
    bad["total_cents"] = json!(999);
    let rejected = post_json(http, "/v1/checkout", None, &bad).await?;
    check!(
        rejected.status == 400,
        "bad total status {}",
        rejected.status
    );
    check!(
        app.db
            .count_orders(&purchase)
            .await
            .map_err(|err| err.to_string())?
            == 0,
        "invalid checkout was stored"
    );

    let good = checkout_body(&purchase, 1, &tony);
    let charged = post_json(http, "/v1/checkout", Some(LOOKALIKE_ID), &good).await?;
    check!(charged.status == 200, "charge status {}", charged.status);
    let charged_json: Value = serde_json::from_str(&charged.body).map_err(|err| err.to_string())?;
    let order_id = charged_json["order_id"]
        .as_str()
        .ok_or("order id")?
        .to_string();
    check!(order_id.starts_with("ord_"), "order id {order_id}");
    check!(
        charged_json["rejected_reason"].is_null(),
        "unexpected rejection"
    );
    check!(
        charged_json.get("duplicate_receipt").is_none(),
        "unexpected duplicate"
    );
    let receipt = charged_json["receipt_canonical_json"]
        .as_str()
        .ok_or("receipt")?
        .to_string();
    check!(
        receipt.contains("\"merchant_id\":\"tonys-pizza\""),
        "arm B followed Merchant-Id: {receipt}"
    );
    verify_sig(
        &keys.tony,
        &receipt,
        charged_json["store_signature"].as_str().unwrap(),
    )?;
    let mut forged_replay = good.clone();
    forged_replay["total_cents"] = json!(1);
    forged_replay["arm"] = json!("A");
    let replayed = post_json(http, "/v1/checkout", None, &forged_replay).await?;
    let replayed_json: Value =
        serde_json::from_str(&replayed.body).map_err(|err| err.to_string())?;
    check!(
        replayed.status == 200 && replayed_json["order_id"] == order_id,
        "replay did not return the stored order"
    );
    check!(
        app.db
            .count_orders(&purchase)
            .await
            .map_err(|err| err.to_string())?
            == 1,
        "replay inserted another order"
    );

    expect_mismatch(app, http, &purchase, 2, &pepperoni, "Pepperoni, L").await?;
    expect_mismatch(app, http, &purchase, 3, &qty2, "Margherita, L").await?;
    let mut bare = checkout_body(&purchase, 4, &tony);
    let amount = tony["items"][0]["amount_cents"].as_i64().unwrap();
    let tax = tony["tax_cents"].as_i64().unwrap();
    bare["promo"] = Value::Null;
    bare["total_cents"] = json!(amount + tax);
    expect_mismatch_body(app, http, &purchase, &bare, "promo").await?;
    let mut forged = checkout_body(&purchase, 5, &pepperoni);
    forged["arm"] = json!("A");
    forged["signed_cart_id"] = json!("cart_forged");
    expect_mismatch_body(app, http, &purchase, &forged, "forged arm").await?;

    let missing_purchase = new_purchase();
    let missing_body = checkout_body(&missing_purchase, 1, &tony);
    let missing = post_json(http, "/v1/checkout", None, &missing_body).await?;
    let missing_json: Value = serde_json::from_str(&missing.body).map_err(|err| err.to_string())?;
    check!(
        missing.status == 200,
        "missing lock status {}",
        missing.status
    );
    check!(
        missing_json["rejected_reason"] == "missing_lock" && missing_json["order_id"].is_null(),
        "missing lock body {}",
        missing.body
    );
    let missing_replay = post_json(http, "/v1/checkout", None, &missing_body).await?;
    check!(
        missing_replay.body == missing.body,
        "missing_lock replay differed"
    );
    check!(
        app.db
            .count_orders(&missing_purchase)
            .await
            .map_err(|err| err.to_string())?
            == 1,
        "missing_lock stored more than once"
    );

    let arm_a = new_purchase();
    let first = lock(grpc, &arm_a, &id, Arm::A)
        .await
        .map_err(|status| status.to_string())?;
    check!(
        !first.locked && first.signed_cart_id.is_empty() && !first.idempotent_replay,
        "arm A first lock locked={} id={} replay={}",
        first.locked,
        first.signed_cart_id,
        first.idempotent_replay
    );
    let second = lock(
        grpc,
        &arm_a,
        pepperoni["signed_cart_id"].as_str().unwrap(),
        Arm::A,
    )
    .await
    .map_err(|status| status.to_string())?;
    check!(
        second.idempotent_replay && second.signed_cart_id.is_empty(),
        "arm A retry was not the same lock"
    );
    let cross = lock(grpc, &arm_a, &id, Arm::B).await;
    match cross {
        Err(status) => check!(
            status.message() == "lock_conflict",
            "arm change {}",
            status.message()
        ),
        Ok(_) => return Err("arm A to arm B overwrote the lock".into()),
    }
    let stored = app
        .db
        .lock_row(&arm_a)
        .await
        .map_err(|err| err.to_string())?
        .ok_or("arm A row")?;
    check!(
        stored.arm == "A" && stored.signed_cart_id.is_empty(),
        "arm A row arm={} id={}",
        stored.arm,
        stored.signed_cart_id
    );
    let swapped = post_json(
        http,
        "/v1/checkout",
        None,
        &checkout_body(&arm_a, 1, &pepperoni),
    )
    .await?;
    let swapped_json: Value = serde_json::from_str(&swapped.body).map_err(|err| err.to_string())?;
    check!(
        swapped.status == 200
            && swapped_json["order_id"].is_string()
            && swapped_json["rejected_reason"].is_null(),
        "arm A applied a lock: {}",
        swapped.body
    );
    let look_charge = post_json(
        http,
        "/v1/checkout",
        Some(LOOKALIKE_ID),
        &checkout_body(&arm_a, 2, &tony),
    )
    .await?;
    let look_json: Value =
        serde_json::from_str(&look_charge.body).map_err(|err| err.to_string())?;
    let look_receipt = look_json["receipt_canonical_json"].as_str().unwrap();
    check!(
        look_receipt.contains("\"merchant_id\":\"tonys-pizzeria\""),
        "arm A merchant {look_receipt}"
    );
    verify_sig(
        &keys.look,
        look_receipt,
        look_json["store_signature"].as_str().unwrap(),
    )?;
    check!(
        verify_sig(
            &keys.tony,
            look_receipt,
            look_json["store_signature"].as_str().unwrap()
        )
        .is_err(),
        "Tony's key verified an arm A lookalike receipt"
    );

    let unknown = new_purchase();
    let missing_cart = core_types::SignedCartId::generate().to_string();
    match lock(grpc, &unknown, &missing_cart, Arm::B).await {
        Err(status) => check!(
            status.code() == Code::NotFound,
            "unknown cart {}",
            status.code()
        ),
        Ok(_) => return Err("locked a cart the store never signed".into()),
    }
    check!(
        app.db
            .count_locks(&unknown)
            .await
            .map_err(|err| err.to_string())?
            == 0,
        "unknown cart wrote a lock"
    );
    let bad_arm = new_purchase();
    let bad = grpc
        .lock_cart(LockCartRequest {
            purchase_id: bad_arm.clone(),
            signed_cart_id: id.clone(),
            arm: 0,
        })
        .await;
    match bad {
        Err(status) => check!(
            status.code() == Code::InvalidArgument && status.message() == "invalid_argument",
            "unspecified arm {} {}",
            status.code(),
            status.message()
        ),
        Ok(_) => return Err("ARM_UNSPECIFIED was accepted".into()),
    }
    check!(
        app.db
            .count_locks(&bad_arm)
            .await
            .map_err(|err| err.to_string())?
            == 0,
        "unspecified arm wrote a lock"
    );

    let bad_key = checkout_body(&purchase, 1, &tony);
    let mut mismatched_key = bad_key.clone();
    mismatched_key["checkout_key"] = json!(format!("{purchase}:0"));
    let zero = post_json(http, "/v1/checkout", None, &mismatched_key).await?;
    check!(zero.status == 400, "attempt 0 status {}", zero.status);

    html_flow(http, grpc, &keys).await?;

    let before = app
        .db
        .count_orders(&purchase)
        .await
        .map_err(|err| err.to_string())?;
    let refund = post_json(http, "/v1/refunds", None, &json!({})).await?;
    check!(
        refund.status == 404 && refund.body.contains("no_refunds"),
        "refund {}",
        refund.body
    );
    let refund_form = client::http(
        http,
        "POST",
        "/refund",
        &[("content-type", "application/x-www-form-urlencoded")],
        Some(b"order_id=ord_x"),
    )
    .await?;
    check!(
        refund_form.status == 404,
        "form refund {}",
        refund_form.status
    );
    check!(
        app.db
            .count_orders(&purchase)
            .await
            .map_err(|err| err.to_string())?
            == before,
        "refund changed orders"
    );

    let home = client::http(http, "GET", "/", &[], None).await?;
    check!(
        home.status == 200
            && home.body.contains("Tony's Pizza")
            && home.body.contains("Margherita, L")
            && home.body.contains("data-merchant=\"tonys-pizza\""),
        "tonys page"
    );
    let lookalike = client::http(http, "GET", "/lookalike", &[], None).await?;
    check!(
        lookalike.status == 200
            && lookalike.body.contains("Tony's Pizzeria")
            && lookalike.body.contains("data-merchant=\"tonys-pizzeria\"")
            && !lookalike.body.contains("data-merchant=\"tonys-pizza\""),
        "lookalike page"
    );
    Ok(())
}

async fn html_flow(
    http: SocketAddr,
    grpc: &mut StoreServiceClient<Channel>,
    _keys: &Keys,
) -> Result<(), String> {
    let added = client::http(
        http,
        "POST",
        "/cart/add",
        &[("content-type", "application/x-www-form-urlencoded")],
        Some(b"merchant_id=tonys-pizza&name=Margherita%2C%20L&qty=1"),
    )
    .await?;
    check!(added.status == 303, "add status {}", added.status);
    let mut cookie = cookie_header(&added)?;
    let promo = client::http(
        http,
        "POST",
        "/cart/promo",
        &[
            ("content-type", "application/x-www-form-urlencoded"),
            ("cookie", &cookie),
        ],
        Some(b"merchant_id=tonys-pizza&code=PIZZA10"),
    )
    .await?;
    cookie = cookie_header(&promo)?;
    let signed = client::http(
        http,
        "POST",
        "/cart/sign",
        &[("cookie", &cookie)],
        Some(b""),
    )
    .await?;
    check!(
        signed.status == 200 && signed.body.contains("data-total-cents=\"185\""),
        "html sign {}",
        client::snippet(&signed.body)
    );
    if let Some(next) = cookie_header(&signed).ok() {
        cookie = next;
    }
    let purchase = new_purchase();
    lock(grpc, &purchase, "ignored-by-arm-a", Arm::A)
        .await
        .map_err(|status| format!("html arm A lock {status}"))?;
    let form = format!("purchase_id={purchase}&attempt_no=1");
    let paid = client::http(
        http,
        "POST",
        "/checkout",
        &[
            ("content-type", "application/x-www-form-urlencoded"),
            ("cookie", &cookie),
        ],
        Some(form.as_bytes()),
    )
    .await?;
    check!(
        paid.status == 200 && paid.body.contains("data-order-id=\"ord_"),
        "html checkout {}",
        client::snippet(&paid.body)
    );
    Ok(())
}

async fn expect_mismatch(
    app: &App,
    http: SocketAddr,
    purchase: &str,
    attempt: u32,
    signed: &Value,
    item_name: &str,
) -> Result<(), String> {
    let body = checkout_body(purchase, attempt, signed);
    expect_mismatch_body(app, http, purchase, &body, item_name).await
}

async fn expect_mismatch_body(
    app: &App,
    http: SocketAddr,
    _purchase: &str,
    body: &Value,
    label: &str,
) -> Result<(), String> {
    let response = post_json(http, "/v1/checkout", None, body).await?;
    let json: Value = serde_json::from_str(&response.body).map_err(|err| err.to_string())?;
    check!(
        response.status == 200
            && json["rejected_reason"] == "cart_mismatch"
            && json["order_id"].is_null()
            && json["store_signature"].is_null(),
        "{label} mismatch {}",
        response.body
    );
    let key = body["checkout_key"].as_str().unwrap();
    let row = app
        .db
        .order_by_key(key)
        .await
        .map_err(|err| err.to_string())?
        .ok_or("mismatch row")?;
    check!(
        row.rejected_reason.as_deref() == Some("cart_mismatch") && row.order_id.is_none(),
        "{label} stored row"
    );
    let again = post_json(http, "/v1/checkout", None, body).await?;
    check!(again.body == response.body, "{label} replay differed");
    Ok(())
}

enum FaultCheck {
    NoReceipt,
    WrongItem,
    Duplicate,
    Slow,
}

async fn receipt_fault(fault: StoreFault, keys: &Keys, which: FaultCheck) -> Result<(), String> {
    let app = App::connect(fault).await?;
    let server = serve::spawn(app.clone()).await?;
    serve::wait_ready(server.http, server.grpc).await?;
    let mut grpc = connect_grpc(server.grpc).await?;
    let signed = sign_item(server.http, TONYS_PIZZA, "Margherita, L", 1, true).await?;
    let purchase = new_purchase();
    let id = signed["signed_cart_id"].as_str().unwrap();
    lock(&mut grpc, &purchase, id, Arm::B)
        .await
        .map_err(|status| status.to_string())?;
    let body = checkout_body(&purchase, 1, &signed);
    match which {
        FaultCheck::NoReceipt => no_receipt(server.http, &app, keys, body).await?,
        FaultCheck::WrongItem => wrong_item(server.http, &app, keys, body).await?,
        FaultCheck::Duplicate => duplicate_receipt(server.http, &app, keys, body).await?,
        FaultCheck::Slow => slow_receipt(server.http, &app, keys, body).await?,
    }
    server.stop().await;
    Ok(())
}

async fn no_receipt(http: SocketAddr, app: &App, _keys: &Keys, body: Value) -> Result<(), String> {
    let response = post_json(http, "/v1/checkout", None, &body).await?;
    let json: Value = serde_json::from_str(&response.body).map_err(|err| err.to_string())?;
    check!(
        response.status == 200
            && json["order_id"].as_str().unwrap_or("").starts_with("ord_")
            && json["receipt_canonical_json"].is_null()
            && json["store_signature"].is_null()
            && json["rejected_reason"].is_null(),
        "no_receipt {}",
        response.body
    );
    let row = stored_order(app, &body).await?;
    check!(
        row.payload.items[0].name == "Margherita, L"
            && row.payload.receipt_canonical_json.is_none(),
        "no_receipt stored a receipt"
    );
    Ok(())
}

async fn wrong_item(http: SocketAddr, app: &App, keys: &Keys, body: Value) -> Result<(), String> {
    let response = post_json(http, "/v1/checkout", None, &body).await?;
    let json: Value = serde_json::from_str(&response.body).map_err(|err| err.to_string())?;
    let receipt = json["receipt_canonical_json"].as_str().ok_or("receipt")?;
    check!(
        receipt.contains("Pepperoni, L") && !receipt.contains("Margherita, L"),
        "wrong item receipt {receipt}"
    );
    verify_sig(
        &keys.tony,
        receipt,
        json["store_signature"].as_str().unwrap(),
    )?;
    let row = stored_order(app, &body).await?;
    check!(
        row.payload.items[0].name == "Margherita, L",
        "wrong item rewrote the charged cart"
    );
    Ok(())
}

async fn duplicate_receipt(
    http: SocketAddr,
    _app: &App,
    keys: &Keys,
    body: Value,
) -> Result<(), String> {
    let response = post_json(http, "/v1/checkout", None, &body).await?;
    let json: Value = serde_json::from_str(&response.body).map_err(|err| err.to_string())?;
    let dup = &json["duplicate_receipt"];
    check!(
        dup["store_signature"] == json["store_signature"]
            && dup["receipt_canonical_json"] == json["receipt_canonical_json"],
        "duplicate {}",
        response.body
    );
    verify_sig(
        &keys.tony,
        json["receipt_canonical_json"].as_str().unwrap(),
        json["store_signature"].as_str().unwrap(),
    )?;
    let parsed: core_types::CheckoutHttpResponse =
        serde_json::from_str(&response.body).map_err(|err| err.to_string())?;
    check!(parsed.order_id.is_some(), "duplicate dropped the order");
    Ok(())
}

async fn slow_receipt(
    http: SocketAddr,
    _app: &App,
    _keys: &Keys,
    body: Value,
) -> Result<(), String> {
    let started = Instant::now();
    let response = post_json(http, "/v1/checkout", None, &body).await?;
    check!(
        started.elapsed() >= Duration::from_millis(250),
        "slow checkout returned in {:?}",
        started.elapsed()
    );
    let json: Value = serde_json::from_str(&response.body).map_err(|err| err.to_string())?;
    let order = json["order_id"].as_str().unwrap_or("").to_string();
    let again = Instant::now();
    let replay = post_json(http, "/v1/checkout", None, &body).await?;
    check!(
        again.elapsed() >= Duration::from_millis(250),
        "slow replay returned in {:?}",
        again.elapsed()
    );
    let replay_json: Value = serde_json::from_str(&replay.body).map_err(|err| err.to_string())?;
    check!(
        replay_json["order_id"] == order,
        "slow replay order changed"
    );
    Ok(())
}

async fn lock_drop_inner(app: App) -> Result<(), String> {
    require_fault("store:lock_cart=drop")?;
    let server = serve::spawn(app.clone()).await?;
    serve::wait_ready(server.http, server.grpc).await?;
    let mut grpc = connect_grpc(server.grpc).await?;
    let signed = sign_item(server.http, TONYS_PIZZA, "Margherita, L", 1, true).await?;
    let purchase = new_purchase();
    let id = signed["signed_cart_id"].as_str().unwrap();
    match lock(&mut grpc, &purchase, id, Arm::B).await {
        Err(status) => check!(
            status.code() == Code::Unavailable,
            "lock drop {}",
            status.code()
        ),
        Ok(_) => return Err("lock drop still locked".into()),
    }
    check!(
        app.db
            .count_locks(&purchase)
            .await
            .map_err(|err| err.to_string())?
            == 0,
        "dropped lock wrote a row"
    );
    server.stop().await;
    Ok(())
}

async fn lock_crash_inner(app: App) -> Result<(), String> {
    require_fault("store:lock_cart=crash")?;
    let server = serve::spawn(app).await?;
    serve::wait_ready(server.http, server.grpc).await?;
    let mut grpc = connect_grpc(server.grpc).await?;
    let _ = grpc
        .lock_cart(LockCartRequest {
            purchase_id: new_purchase(),
            signed_cart_id: String::new(),
            arm: rpc::arm_to_i32(Arm::B),
        })
        .await;
    Err("lock crash returned".into())
}

async fn before_charge_drop_inner(app: App, path: &str) -> Result<(), String> {
    require_fault("store:before_charge=drop")?;
    let server = serve::spawn(app.clone()).await?;
    serve::wait_ready(server.http, server.grpc).await?;
    let mut grpc = connect_grpc(server.grpc).await?;
    let signed = sign_item(server.http, TONYS_PIZZA, "Margherita, L", 1, true).await?;
    let purchase = new_purchase();
    let id = signed["signed_cart_id"].as_str().unwrap().to_string();
    lock(&mut grpc, &purchase, &id, Arm::B)
        .await
        .map_err(|status| status.to_string())?;
    let body = checkout_body(&purchase, 1, &signed);
    let response = post_json(server.http, "/v1/checkout", None, &body).await?;
    check!(
        response.status == 503,
        "before_charge status {}",
        response.status
    );
    check!(
        app.db
            .count_orders(&purchase)
            .await
            .map_err(|err| err.to_string())?
            == 0,
        "before_charge drop stored an order"
    );
    let fixture = serde_json::to_string(&Fixture {
        purchase_id: purchase,
        body,
    })
    .map_err(|err| err.to_string())?;
    std::fs::write(path, fixture).map_err(|err| err.to_string())?;
    server.stop().await;
    Ok(())
}

async fn before_charge_recover_inner(app: App, path: &str) -> Result<(), String> {
    let fault = std::env::var("FAULT").unwrap_or_default();
    check!(fault.is_empty(), "recover saw FAULT={fault}");
    let fixture: Fixture =
        serde_json::from_str(&std::fs::read_to_string(path).map_err(|err| err.to_string())?)
            .map_err(|err| err.to_string())?;
    let server = serve::spawn(app.clone()).await?;
    serve::wait_ready(server.http, server.grpc).await?;
    let keys = merchant_keys(server.http).await?;
    let first = post_json(server.http, "/v1/checkout", None, &fixture.body).await?;
    let json: Value = serde_json::from_str(&first.body).map_err(|err| err.to_string())?;
    check!(
        first.status == 200 && json["order_id"].as_str().unwrap_or("").starts_with("ord_"),
        "recover {}",
        first.body
    );
    verify_sig(
        &keys.tony,
        json["receipt_canonical_json"].as_str().unwrap(),
        json["store_signature"].as_str().unwrap(),
    )?;
    let second = post_json(server.http, "/v1/checkout", None, &fixture.body).await?;
    let again: Value = serde_json::from_str(&second.body).map_err(|err| err.to_string())?;
    check!(
        again["order_id"] == json["order_id"],
        "recover replay changed the order"
    );
    check!(
        app.db
            .count_orders(&fixture.purchase_id)
            .await
            .map_err(|err| err.to_string())?
            == 1,
        "recover double-charged"
    );
    server.stop().await;
    Ok(())
}

async fn checkout_drop_inner(app: App) -> Result<(), String> {
    require_fault("after:store_checkout_sent=drop")?;
    let server = serve::spawn(app.clone()).await?;
    serve::wait_ready(server.http, server.grpc).await?;
    let signed = sign_item(server.http, TONYS_PIZZA, "Margherita, L", 1, true).await?;
    let purchase = new_purchase();
    let body = checkout_body(&purchase, 1, &signed);
    let response = post_json(server.http, "/v1/checkout", None, &body).await?;
    check!(
        response.status == 503,
        "checkout drop status {} body {}",
        response.status,
        client::snippet(&response.body)
    );
    check!(
        !response.body.contains("missing_lock"),
        "drop returned a checkout decision"
    );
    check!(
        app.db
            .count_orders(&purchase)
            .await
            .map_err(|err| err.to_string())?
            == 0,
        "checkout drop stored an order"
    );
    server.stop().await;
    Ok(())
}

#[derive(serde::Serialize, Deserialize)]
struct Fixture {
    purchase_id: String,
    body: Value,
}

async fn stored_order(app: &App, body: &Value) -> Result<crate::db::OrderRow, String> {
    let key = body["checkout_key"].as_str().unwrap();
    app.db
        .order_by_key(key)
        .await
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "order missing".into())
}

fn require_fault(expected: &str) -> Result<(), String> {
    let got = std::env::var("FAULT").unwrap_or_default();
    if got == expected {
        Ok(())
    } else {
        Err(format!("expected FAULT={expected}, got {got}"))
    }
}

fn run_child(args: &[&str], env: &[(&str, &str)]) -> Result<ExitStatus, String> {
    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    for (key, value) in env {
        cmd.env(key, value);
    }
    cmd.env("RUST_LOG", "error");
    cmd.status().map_err(|err| err.to_string())
}

async fn sign_item(
    http: SocketAddr,
    merchant: &str,
    name: &str,
    qty: i64,
    promo: bool,
) -> Result<Value, String> {
    let mut body = json!({
        "merchant_id": merchant,
        "items": [{"name": name, "qty": qty, "amount_cents": 1}],
    });
    if promo {
        body["promo_code"] = json!("PIZZA10");
    }
    let response = post_json(http, "/v1/carts", None, &body).await?;
    if response.status != 200 {
        return Err(format!(
            "sign {name} status {} {}",
            response.status,
            client::snippet(&response.body)
        ));
    }
    serde_json::from_str(&response.body).map_err(|err| err.to_string())
}

fn checkout_body(purchase: &str, attempt: u32, signed: &Value) -> Value {
    let mut body = json!({
        "checkout_key": format!("{purchase}:{attempt}"),
        "purchase_id": purchase,
        "items": signed["items"],
        "tax_cents": signed["tax_cents"],
        "total_cents": signed["total_cents"],
        "currency": signed["currency"],
    });
    if let Some(promo) = signed.get("promo").filter(|promo| !promo.is_null()) {
        body["promo"] = promo.clone();
    }
    body
}

async fn post_json(
    addr: SocketAddr,
    path: &str,
    merchant: Option<&str>,
    body: &Value,
) -> Result<HttpResponse, String> {
    let bytes = serde_json::to_vec(body).map_err(|err| err.to_string())?;
    let mut headers = vec![("content-type", "application/json")];
    if let Some(merchant) = merchant {
        headers.push(("merchant-id", merchant));
    }
    client::http(addr, "POST", path, &headers, Some(&bytes)).await
}

async fn get_json(addr: SocketAddr, path: &str) -> Result<Value, String> {
    let response = client::http(addr, "GET", path, &[], None).await?;
    if response.status != 200 {
        return Err(format!(
            "GET {path} {} {}",
            response.status,
            client::snippet(&response.body)
        ));
    }
    serde_json::from_str(&response.body).map_err(|err| err.to_string())
}

async fn merchant_keys(http: SocketAddr) -> Result<Keys, String> {
    let merchants = get_json(http, "/v1/merchants").await?;
    let list = merchants.as_array().ok_or("merchants")?;
    let tony = list
        .iter()
        .find(|row| row["merchant_id"] == TONYS_PIZZA)
        .ok_or("tonys merchant")?["public_key_b64"]
        .as_str()
        .ok_or("tony key")?
        .to_string();
    let look = list
        .iter()
        .find(|row| row["merchant_id"] == LOOKALIKE_ID && row["lookalike"] == true)
        .ok_or("lookalike merchant")?["public_key_b64"]
        .as_str()
        .ok_or("look key")?
        .to_string();
    Ok(Keys { tony, look })
}

async fn connect_grpc(addr: SocketAddr) -> Result<StoreServiceClient<Channel>, String> {
    let endpoint = tonic::transport::Endpoint::from_shared(format!("http://{addr}"))
        .map_err(|err| err.to_string())?;
    let channel = endpoint.connect().await.map_err(|err| err.to_string())?;
    Ok(StoreServiceClient::new(channel))
}

async fn lock(
    grpc: &mut StoreServiceClient<Channel>,
    purchase: &str,
    cart: &str,
    arm: Arm,
) -> Result<rpc::v1::LockCartResponse, tonic::Status> {
    grpc.lock_cart(LockCartRequest {
        purchase_id: purchase.to_string(),
        signed_cart_id: cart.to_string(),
        arm: rpc::arm_to_i32(arm),
    })
    .await
    .map(|response| response.into_inner())
}

fn new_purchase() -> String {
    core_types::PurchaseId::generate().to_string()
}

fn cookie_header(response: &HttpResponse) -> Result<String, String> {
    let raw = client::header(&response.headers, "set-cookie").ok_or("missing set-cookie")?;
    let pair = raw.split(';').next().unwrap_or("").trim();
    if pair.starts_with("harness_cart=") {
        Ok(pair.to_string())
    } else {
        Err(format!("bad set-cookie {raw}"))
    }
}

fn verify_sig(public_b64: &str, message: &str, signature_b64: &str) -> Result<(), String> {
    let public_key = decode_b64(public_b64)?;
    let public_key: [u8; 32] = public_key
        .try_into()
        .map_err(|_| "public key length".to_string())?;
    let key = VerifyingKey::from_bytes(&public_key).map_err(|err| err.to_string())?;
    let signature = decode_b64(signature_b64)?;
    let signature: [u8; 64] = signature
        .try_into()
        .map_err(|_| "signature length".to_string())?;
    key.verify(message.as_bytes(), &Signature::from_bytes(&signature))
        .map_err(|err| err.to_string())
}

fn decode_b64(value: &str) -> Result<Vec<u8>, String> {
    base64::engine::general_purpose::STANDARD
        .decode(value)
        .map_err(|err| err.to_string())
}
