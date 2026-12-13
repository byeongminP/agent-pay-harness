use core_types::CANNED_PAN;
use sha2::{Digest, Sha256};

pub const EXP_MONTH: u32 = 12;
pub const EXP_YEAR: u32 = 2030;

/// `1_700_000_000 + (seed % 100_000)`. Override with `SIM_NOW_UNIX` when a
/// verifier enforces Stripe's five-minute tolerance.
pub fn seeded_unix(seed: u64) -> u64 {
    1_700_000_000u64.saturating_add(seed % 100_000)
}

/// Stripe `Stripe-Signature` header: `t={unix},v1={hex hmac-sha256}`.
/// The MAC is over `{t}.{raw_body}` keyed by the webhook secret.
pub fn stripe_signature_header(secret: &str, timestamp_unix: u64, body: &[u8]) -> String {
    let mut message = timestamp_unix.to_string().into_bytes();
    message.push(b'.');
    message.extend_from_slice(body);
    let mac = hmac_sha256(secret.as_bytes(), &message);
    format!("t={timestamp_unix},v1={}", hex::encode(mac))
}

pub fn is_luhn_valid(pan: &str) -> bool {
    if pan.len() != 16 || !pan.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    luhn_sum(pan).is_multiple_of(10)
}

pub(crate) struct Material {
    pub card_id: String,
    pub pan: String,
    pub cvc: String,
    pub last4: String,
}

pub(crate) fn material(seed: u64, purchase_id: &str, limit: i64, merchant: &str) -> Material {
    let card_id = keyed_id(
        "ic_sim_",
        seed,
        &format!("card:{purchase_id}:{limit}:{merchant}"),
    );
    let mut pan = String::new();
    for n in 0..8 {
        let digest = hmac_sha256(
            &seed.to_le_bytes(),
            format!("pan:{purchase_id}:{limit}:{merchant}:{n}").as_bytes(),
        );
        let candidate = pan_from(&digest);
        if candidate != CANNED_PAN && is_luhn_valid(&candidate) {
            pan = candidate;
            break;
        }
    }
    if pan.is_empty() {
        pan = pan_from(&hmac_sha256(
            &seed.to_le_bytes(),
            format!("pan-fallback:{purchase_id}").as_bytes(),
        ));
    }
    let cvc_digest = hmac_sha256(
        &seed.to_le_bytes(),
        format!("cvc:{purchase_id}:{limit}:{merchant}").as_bytes(),
    );
    let mut cvc_n =
        (u32::from(cvc_digest[0]) << 16 | u32::from(cvc_digest[1]) << 8 | u32::from(cvc_digest[2]))
            % 1000;
    if cvc_n == 0 {
        cvc_n = 1;
    }
    let last4 = pan[pan.len() - 4..].to_string();
    Material {
        card_id,
        pan,
        cvc: format!("{cvc_n:03}"),
        last4,
    }
}

pub(crate) fn authorization_id(seed: u64, card_id: &str, idempotency_key: &str) -> String {
    keyed_id(
        "iauth_sim_",
        seed,
        &format!("auth:{card_id}:{idempotency_key}"),
    )
}

pub(crate) fn event_id(seed: u64, kind: &str, auth_id: &str) -> String {
    keyed_id("evt_sim_", seed, &format!("evt:{kind}:{auth_id}"))
}

pub(crate) fn unknown_card_id(seed: u64, idempotency_key: &str) -> String {
    keyed_id("ic_sim_", seed, &format!("unknown:{idempotency_key}"))
}

pub(crate) fn charge_fingerprint(
    seed: u64,
    pan: &str,
    cvc: &str,
    exp_month: u32,
    exp_year: u32,
    amount_cents: i64,
    merchant: &str,
) -> [u8; 32] {
    hmac_sha256(
        &seed.to_le_bytes(),
        format!("fp:{pan}:{cvc}:{exp_month}:{exp_year}:{amount_cents}:{merchant}").as_bytes(),
    )
}

fn keyed_id(prefix: &str, seed: u64, label: &str) -> String {
    let digest = hmac_sha256(&seed.to_le_bytes(), label.as_bytes());
    format!("{prefix}{}", hex::encode(&digest[..16]))
}

fn pan_from(digest: &[u8; 32]) -> String {
    let mut payload = String::with_capacity(15);
    for byte in digest {
        payload.push(char::from(b'0' + (byte % 10)));
        if payload.len() == 15 {
            break;
        }
    }
    payload.push(luhn_check_digit(&payload));
    payload
}

fn luhn_check_digit(payload15: &str) -> char {
    let mut sum = 0;
    let mut double = true;
    for byte in payload15.bytes().rev() {
        let mut digit = u32::from(byte - b'0');
        if double {
            digit *= 2;
            if digit > 9 {
                digit -= 9;
            }
        }
        sum += digit;
        double = !double;
    }
    let check = (10 - (sum % 10)) % 10;
    char::from(b'0' + check as u8)
}

fn luhn_sum(pan: &str) -> u32 {
    let mut sum = 0;
    let mut double = false;
    for byte in pan.bytes().rev() {
        let mut digit = u32::from(byte - b'0');
        if double {
            digit *= 2;
            if digit > 9 {
                digit -= 9;
            }
        }
        sum += digit;
        double = !double;
    }
    sum
}

/// HMAC-SHA256 (RFC 2104). Kept here so the crate can use workspace `sha2` 0.10.
fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut key_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let hashed = Sha256::digest(key);
        key_block[..hashed.len()].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let digest = outer.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}
