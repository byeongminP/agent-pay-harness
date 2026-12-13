use crate::error::AppError;
use axum::http::HeaderMap;
use base64::Engine;
use serde::{Deserialize, Serialize};

pub const COOKIE_NAME: &str = "harness_cart";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionCart {
    pub merchant_id: String,
    pub lines: Vec<SessionLine>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promo_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionLine {
    pub name: String,
    pub qty: i64,
}

pub fn from_headers(headers: &HeaderMap) -> SessionCart {
    let Some(raw) = headers
        .get(axum::http::header::COOKIE)
        .and_then(|value| value.to_str().ok())
    else {
        return SessionCart::default();
    };
    for part in raw.split(';') {
        let Some((name, value)) = part.trim().split_once('=') else {
            continue;
        };
        if name == COOKIE_NAME {
            return decode(value).unwrap_or_default();
        }
    }
    SessionCart::default()
}

pub fn set_cookie_header(cart: &SessionCart) -> String {
    let value = encode(cart);
    format!("{COOKIE_NAME}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age=86400")
}

pub fn add_line(
    cart: &mut SessionCart,
    merchant: &str,
    name: &str,
    qty: i64,
) -> Result<(), AppError> {
    if qty < 1 {
        return Err(AppError::Invalid("bad_qty"));
    }
    if cart.merchant_id != merchant {
        cart.merchant_id = merchant.to_string();
        cart.lines.clear();
        cart.promo_code = None;
    }
    if let Some(line) = cart.lines.iter_mut().find(|line| line.name == name) {
        line.qty = line
            .qty
            .checked_add(qty)
            .ok_or(AppError::Invalid("bad_qty"))?;
    } else {
        cart.lines.push(SessionLine {
            name: name.to_string(),
            qty,
        });
    }
    Ok(())
}

pub fn set_promo(cart: &mut SessionCart, merchant: &str, code: &str) {
    if cart.merchant_id != merchant {
        cart.merchant_id = merchant.to_string();
        cart.lines.clear();
    }
    let code = code.trim();
    cart.promo_code = if code.is_empty() {
        None
    } else {
        Some(code.to_string())
    };
}

fn encode(cart: &SessionCart) -> String {
    let bytes = serde_json::to_vec(cart).unwrap_or_default();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn decode(value: &str) -> Option<SessionCart> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}
