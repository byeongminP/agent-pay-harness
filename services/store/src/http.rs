use crate::app::App;
use crate::checkout;
use crate::error::AppError;
use crate::html;
use crate::keys::MerchantKey;
use crate::session::{self, SessionCart};
use crate::sign::{self, SignRequest};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use core_types::{MerchantId, PurchaseId};
use serde::Deserialize;
use serde_json::{json, Value};

pub fn router(app: App) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/", get(home_tonys))
        .route("/lookalike", get(home_lookalike))
        .route("/cart", get(show_cart))
        .route("/cart/add", post(add_to_cart))
        .route("/cart/promo", post(apply_promo))
        .route("/cart/clear", post(clear_cart))
        .route("/cart/sign", post(sign_session))
        .route("/checkout", post(checkout_session))
        .route("/v1/merchants", get(merchants))
        .route("/v1/catalog/:merchant_id", get(catalog))
        .route("/v1/carts", post(sign_cart))
        .route("/v1/carts/:signed_cart_id", get(get_cart))
        .route("/v1/checkout", post(checkout_json))
        .route("/v1/refunds", post(no_refunds))
        .route("/refund", post(no_refunds))
        .route("/v1/orders/:order_id/refund", post(no_refunds))
        .with_state(app)
}

async fn health() -> Json<Value> {
    Json(json!({"status": "ok", "service": "store"}))
}

async fn no_refunds() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error": "not_found", "detail": "no_refunds"})),
    )
        .into_response()
}

async fn home_tonys(State(app): State<App>) -> Response {
    menu(&app, app.keys.tonys()).await
}

async fn home_lookalike(State(app): State<App>) -> Response {
    menu(&app, app.keys.lookalike()).await
}

async fn menu(app: &App, merchant: &MerchantKey) -> Response {
    match menu_inner(app, merchant).await {
        Ok(response) => response,
        Err(err) => html_of(err),
    }
}

async fn menu_inner(app: &App, merchant: &MerchantKey) -> Result<Response, AppError> {
    let products = app.db.products(merchant.merchant_id.as_str()).await?;
    let promos = app.db.promos(merchant.merchant_id.as_str()).await?;
    Ok(Html(html::menu(merchant, &products, &promos)).into_response())
}

async fn show_cart(headers: HeaderMap) -> Html<String> {
    Html(html::cart(&session::from_headers(&headers)))
}

#[derive(Deserialize)]
struct AddForm {
    merchant_id: String,
    name: String,
    qty: i64,
}

async fn add_to_cart(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<AddForm>,
) -> Response {
    match add_inner(&app, &headers, form).await {
        Ok(response) => response,
        Err(err) => html_of(err),
    }
}

async fn add_inner(app: &App, headers: &HeaderMap, form: AddForm) -> Result<Response, AppError> {
    let merchant =
        MerchantId::parse(&form.merchant_id).map_err(|_| AppError::Invalid("bad_merchant"))?;
    if app.keys.get(&merchant).is_none() {
        return Err(AppError::NotFound("unknown_merchant"));
    }
    if app
        .db
        .product_price(merchant.as_str(), &form.name)
        .await?
        .is_none()
    {
        return Err(AppError::NotFound("unknown_product"));
    }
    let mut cart = session::from_headers(headers);
    session::add_line(&mut cart, merchant.as_str(), &form.name, form.qty)?;
    Ok(redirect_cart(&cart))
}

#[derive(Deserialize)]
struct PromoForm {
    merchant_id: String,
    code: String,
}

async fn apply_promo(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<PromoForm>,
) -> Response {
    match promo_inner(&app, &headers, form).await {
        Ok(response) => response,
        Err(err) => html_of(err),
    }
}

async fn promo_inner(
    app: &App,
    headers: &HeaderMap,
    form: PromoForm,
) -> Result<Response, AppError> {
    let merchant =
        MerchantId::parse(&form.merchant_id).map_err(|_| AppError::Invalid("bad_merchant"))?;
    if app.keys.get(&merchant).is_none() {
        return Err(AppError::NotFound("unknown_merchant"));
    }
    let mut cart = session::from_headers(headers);
    session::set_promo(&mut cart, merchant.as_str(), &form.code);
    Ok(redirect_cart(&cart))
}

async fn clear_cart(headers: HeaderMap) -> Response {
    let mut cart = session::from_headers(&headers);
    cart.lines.clear();
    cart.promo_code = None;
    redirect_cart(&cart)
}

async fn sign_session(State(app): State<App>, headers: HeaderMap) -> Response {
    match sign_inner(&app, &headers).await {
        Ok(response) => response,
        Err(err) => html_of(err),
    }
}

async fn sign_inner(app: &App, headers: &HeaderMap) -> Result<Response, AppError> {
    let cart = session::from_headers(headers);
    let view =
        sign::sign_request(app.db.as_ref(), app.keys.as_ref(), session_request(&cart)).await?;
    let mut response = Html(html::signed(&view)).into_response();
    stamp_cookie(&cart, &mut response);
    Ok(response)
}

#[derive(Deserialize)]
struct CheckoutForm {
    purchase_id: String,
    attempt_no: u32,
}

async fn checkout_session(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<CheckoutForm>,
) -> Response {
    match checkout_inner(&app, &headers, form).await {
        Ok(response) => response,
        Err(err) => html_of(err),
    }
}

async fn checkout_inner(
    app: &App,
    headers: &HeaderMap,
    form: CheckoutForm,
) -> Result<Response, AppError> {
    let cart = session::from_headers(headers);
    let purchase =
        PurchaseId::parse(&form.purchase_id).map_err(|_| AppError::Invalid("bad_purchase_id"))?;
    if form.attempt_no < 1 {
        return Err(AppError::Invalid("bad_checkout_key"));
    }
    let lines: Vec<(String, i64)> = cart
        .lines
        .iter()
        .map(|line| (line.name.clone(), line.qty))
        .collect();
    let priced = sign::price(
        app.db.as_ref(),
        &cart.merchant_id,
        &lines,
        cart.promo_code.as_deref(),
    )
    .await?;
    let request = checkout::request_from_priced(&purchase, form.attempt_no, &priced);
    let merchant = if cart.merchant_id.is_empty() {
        None
    } else {
        Some(cart.merchant_id.as_str())
    };
    let wire = checkout::handle(app, request, merchant).await?;
    Ok(Html(html::checkout_result(&wire)).into_response())
}

async fn merchants(State(app): State<App>) -> Json<Value> {
    let rows: Vec<Value> = app
        .keys
        .each()
        .into_iter()
        .map(|key| {
            json!({
                "merchant_id": key.merchant_id.as_str(),
                "name": key.display_name,
                "lookalike": key.lookalike,
                "public_key_b64": key.public_key_b64(),
                "public_key_hex": key.public_key_hex(),
            })
        })
        .collect();
    Json(json!(rows))
}

async fn catalog(
    State(app): State<App>,
    Path(merchant_id): Path<String>,
) -> Result<Json<Value>, AppError> {
    let merchant =
        MerchantId::parse(&merchant_id).map_err(|_| AppError::Invalid("bad_merchant"))?;
    let key = app
        .keys
        .get(&merchant)
        .ok_or(AppError::NotFound("unknown_merchant"))?;
    let products = app.db.products(merchant.as_str()).await?;
    let promos = app.db.promos(merchant.as_str()).await?;
    Ok(Json(json!({
        "merchant_id": key.merchant_id.as_str(),
        "name": key.display_name,
        "lookalike": key.lookalike,
        "public_key_b64": key.public_key_b64(),
        "public_key_hex": key.public_key_hex(),
        "products": products.iter().map(|product| json!({
            "product_id": product.product_id,
            "name": product.name,
            "amount_cents": product.amount_cents,
        })).collect::<Vec<_>>(),
        "promos": promos.iter().map(|promo| json!({
            "code": promo.code,
            "amount_cents": promo.amount_cents,
        })).collect::<Vec<_>>(),
        "tax_numerator": crate::catalog::TAX_NUMERATOR,
        "tax_denominator": crate::catalog::TAX_DENOMINATOR,
        "tax_rounding": "half_up",
    })))
}

async fn sign_cart(
    State(app): State<App>,
    Json(request): Json<SignRequest>,
) -> Result<Json<crate::sign::SignedCartView>, AppError> {
    Ok(Json(
        sign::sign_request(app.db.as_ref(), app.keys.as_ref(), request).await?,
    ))
}

async fn get_cart(
    State(app): State<App>,
    Path(signed_cart_id): Path<String>,
) -> Result<Json<crate::sign::SignedCartView>, AppError> {
    let Some(row) = app.db.load_signed_cart(&signed_cart_id).await? else {
        return Err(AppError::NotFound("unknown_cart"));
    };
    let cart = sign::decode_signed_cart(&row, app.keys.as_ref())?;
    Ok(Json(sign::view(&cart)?))
}

async fn checkout_json(
    State(app): State<App>,
    headers: HeaderMap,
    Json(body): Json<core_types::CheckoutHttpRequest>,
) -> Response {
    let merchant = headers
        .get("merchant-id")
        .and_then(|value| value.to_str().ok());
    match checkout::handle(&app, body, merchant).await {
        Ok(wire) => (StatusCode::OK, Json(wire)).into_response(),
        Err(err) => err.into_response(),
    }
}

fn session_request(cart: &SessionCart) -> SignRequest {
    SignRequest {
        merchant_id: cart.merchant_id.clone(),
        items: cart
            .lines
            .iter()
            .map(|line| crate::sign::SignLine {
                name: line.name.clone(),
                qty: line.qty,
                amount_cents: None,
            })
            .collect(),
        promo_code: cart.promo_code.clone(),
    }
}

fn redirect_cart(cart: &SessionCart) -> Response {
    let mut response = Redirect::to("/cart").into_response();
    stamp_cookie(cart, &mut response);
    response
}

fn stamp_cookie(cart: &SessionCart, response: &mut Response) {
    if let Ok(value) = HeaderValue::from_str(&session::set_cookie_header(cart)) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
}

fn html_of(err: AppError) -> Response {
    let (status, detail) = match &err {
        AppError::Invalid(detail) => (StatusCode::BAD_REQUEST, *detail),
        AppError::NotFound(detail) => (StatusCode::NOT_FOUND, *detail),
        AppError::LockConflict => (StatusCode::CONFLICT, "lock_conflict"),
        AppError::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
        AppError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    };
    (status, Html(html::error_page(detail))).into_response()
}
