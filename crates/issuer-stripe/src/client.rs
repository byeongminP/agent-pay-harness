//! Stripe Issuing HTTP calls for [`core_types::Issuer`].
//!
//! Create sends a deterministic idempotency key, an exact all-time spending limit,
//! and the merchant slug in metadata. Cancel has no idempotency key. Reveal expands
//! `number` and `cvc` and never puts either value in an error or a trace field.

use crate::webhook::strip_card_secrets;
use async_trait::async_trait;
use core_types::{
    CardStatus, CreateCardRequest, IssuedCard, Issuer, IssuerError, PurchaseId, SensitiveCard,
    StripeConfig,
};
use faults::{hit, FaultPoint};
use reqwest::header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{StatusCode, Url};
use serde_json::{Map, Value};
use std::fmt;
use std::time::Duration;
use tracing::debug;

pub const STRIPE_API_VERSION: &str = "2026-11-18.endive";
pub const DEFAULT_API_BASE: &str = "https://api.stripe.com";

/// Placeholder contact Stripe's test recipe accepts. Not a customer's address.
pub const CARDHOLDER_EMAIL: &str = "issuing-cardholder@example.com";
pub const CARDHOLDER_PHONE: &str = "+18005550100";
pub const CARDHOLDER_ADDRESS_LINE1: &str = "123 Main Street";
pub const CARDHOLDER_CITY: &str = "San Francisco";
pub const CARDHOLDER_STATE: &str = "CA";
pub const CARDHOLDER_POSTAL: &str = "94111";
pub const CARDHOLDER_COUNTRY: &str = "US";
pub const CARDHOLDER_DOB_DAY: &str = "1";
pub const CARDHOLDER_DOB_MONTH: &str = "11";
pub const CARDHOLDER_DOB_YEAR: &str = "1981";

const CREATE_TIMEOUT: Duration = Duration::from_secs(20);
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BODY: usize = 1_048_576;
const PRINTED_NAME_MAX: usize = 24;

/// Idempotency key for the cardholder create that `create_card` performs when
/// `STRIPE_CARDHOLDER_ID` is unset. The card itself uses `card:{purchase_id}`.
pub fn cardholder_idempotency_key(purchase_id: &PurchaseId) -> String {
    format!("cardholder:{}", purchase_id.as_str())
}

#[derive(Clone)]
pub struct IssuerConfig {
    pub api_key: String,
    pub webhook_secret: Option<String>,
    pub api_base: String,
    pub cardholder_id: Option<String>,
}

impl fmt::Debug for IssuerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuerConfig")
            .field("api_key", &"[redacted]")
            .field(
                "webhook_secret",
                &self.webhook_secret.as_ref().map(|_| "[redacted]"),
            )
            .field("api_base", &self.api_base)
            .field("cardholder_id", &self.cardholder_id)
            .finish()
    }
}

/// Result of a test-helper authorization. No PAN or CVC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestAuthorization {
    pub authorization_id: String,
    pub approved: bool,
    pub card_id: String,
}

#[derive(Clone)]
pub struct StripeIssuer {
    http: reqwest::Client,
    api_key: String,
    api_base: Url,
    webhook_secret: Option<String>,
    cardholder_id: Option<String>,
}

impl fmt::Debug for StripeIssuer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StripeIssuer")
            .field("api_key", &"[redacted]")
            .field(
                "webhook_secret",
                &self.webhook_secret.as_ref().map(|_| "[redacted]"),
            )
            .field("api_base", &self.api_base.as_str())
            .field("cardholder_id", &self.cardholder_id)
            .finish()
    }
}

impl StripeIssuer {
    pub fn new(config: IssuerConfig) -> Result<Self, IssuerError> {
        let api_key = check_test_key(config.api_key.trim())?;
        let api_base = validate_base(&config.api_base)?;
        let cardholder_id = match config.cardholder_id {
            Some(id) => {
                let id = id.trim().to_string();
                if !id.is_empty() {
                    check_issuer_id(&id)?;
                    Some(id)
                } else {
                    None
                }
            }
            None => None,
        };
        let webhook_secret = config
            .webhook_secret
            .map(|secret| secret.trim().to_string())
            .filter(|secret| !secret.is_empty());
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(CREATE_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| IssuerError::Unavailable)?;
        Ok(Self {
            http,
            api_key,
            api_base,
            webhook_secret,
            cardholder_id,
        })
    }

    /// `STRIPE_API_KEY` is required. `STRIPE_WEBHOOK_SECRET`, `STRIPE_API_BASE`,
    /// and `STRIPE_CARDHOLDER_ID` are optional. Live keys are refused.
    pub fn from_env() -> Result<Self, IssuerError> {
        let stripe = StripeConfig::from_env();
        let api_key = stripe
            .api_key
            .ok_or_else(|| IssuerError::Rejected("STRIPE_API_KEY is not set".into()))?;
        let api_base = std::env::var("STRIPE_API_BASE")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_API_BASE.to_string());
        let cardholder_id = std::env::var("STRIPE_CARDHOLDER_ID")
            .ok()
            .filter(|value| !value.trim().is_empty());
        Self::new(IssuerConfig {
            api_key,
            webhook_secret: stripe.webhook_secret,
            api_base,
            cardholder_id,
        })
    }

    pub fn webhook_secret(&self) -> Option<&str> {
        self.webhook_secret.as_deref()
    }

    pub fn verify_async_webhook(
        &self,
        payload: &[u8],
        signature_header: &str,
    ) -> Result<crate::AsyncWebhook, crate::WebhookError> {
        let secret = self
            .webhook_secret
            .as_deref()
            .ok_or(crate::WebhookError::EmptySecret)?;
        crate::verify_and_parse_async_webhook(payload, signature_header, secret, crate::unix_now())
    }

    async fn ensure_cardholder(&self, request: &CreateCardRequest) -> Result<String, IssuerError> {
        if let Some(id) = &self.cardholder_id {
            return Ok(id.clone());
        }
        let (first, last) = split_printed_name(&request.cardholder_name)?;
        let name = request.cardholder_name.trim();
        let purchase_id = request.purchase_id.as_str().to_string();
        let fields = vec![
            ("name".into(), name.to_string()),
            ("email".into(), CARDHOLDER_EMAIL.into()),
            ("phone_number".into(), CARDHOLDER_PHONE.into()),
            ("status".into(), "active".into()),
            ("type".into(), "individual".into()),
            ("individual[first_name]".into(), first),
            ("individual[last_name]".into(), last),
            ("individual[dob][day]".into(), CARDHOLDER_DOB_DAY.into()),
            ("individual[dob][month]".into(), CARDHOLDER_DOB_MONTH.into()),
            ("individual[dob][year]".into(), CARDHOLDER_DOB_YEAR.into()),
            (
                "billing[address][line1]".into(),
                CARDHOLDER_ADDRESS_LINE1.into(),
            ),
            ("billing[address][city]".into(), CARDHOLDER_CITY.into()),
            ("billing[address][state]".into(), CARDHOLDER_STATE.into()),
            (
                "billing[address][postal_code]".into(),
                CARDHOLDER_POSTAL.into(),
            ),
            (
                "billing[address][country]".into(),
                CARDHOLDER_COUNTRY.into(),
            ),
            ("metadata[purchase_id]".into(), purchase_id),
        ];
        let url = self.endpoint("/v1/issuing/cardholders")?;
        let key = cardholder_idempotency_key(&request.purchase_id);
        let (status, body) = self
            .post_form(url, &fields, Some(&key), CREATE_TIMEOUT)
            .await?;
        if !(200..300).contains(&status.as_u16()) {
            return Err(map_status(status, &body));
        }
        let value: Value = serde_json::from_slice(&body).map_err(|_| IssuerError::Unavailable)?;
        if let Some(holder_status) = value.get("status").and_then(Value::as_str) {
            if holder_status != "active" {
                return Err(IssuerError::Rejected("cardholder is not active".into()));
            }
        }
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| IssuerError::Rejected("issuer omitted the cardholder id".into()))?;
        check_issuer_id(id)?;
        Ok(id.to_string())
    }

    async fn post_form(
        &self,
        url: Url,
        fields: &[(String, String)],
        idempotency_key: Option<&str>,
        timeout: Duration,
    ) -> Result<(StatusCode, Vec<u8>), IssuerError> {
        let body = form_body(fields);
        let builder = self
            .http
            .post(url)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body);
        self.send(builder, idempotency_key, timeout).await
    }

    async fn send(
        &self,
        builder: reqwest::RequestBuilder,
        idempotency_key: Option<&str>,
        timeout: Duration,
    ) -> Result<(StatusCode, Vec<u8>), IssuerError> {
        let mut auth =
            HeaderValue::from_str(&format!("Bearer {}", self.api_key)).map_err(|_| {
                IssuerError::Rejected("STRIPE_API_KEY is not a valid header value".into())
            })?;
        auth.set_sensitive(true);
        let mut builder = builder
            .timeout(timeout)
            .header(AUTHORIZATION, auth)
            .header("stripe-version", STRIPE_API_VERSION)
            .header("accept", "application/json")
            .header("user-agent", "agent-pay-harness-issuer-stripe/0.1");
        if let Some(key) = idempotency_key {
            let header = HeaderValue::from_str(key).map_err(|_| {
                IssuerError::Rejected("idempotency key is not a valid header value".into())
            })?;
            builder = builder.header("idempotency-key", header);
        }
        let response = builder.send().await.map_err(map_transport)?;
        read_limited(response).await
    }

    async fn read_card_status(&self, card_id: &str) -> Result<CardStatus, IssuerError> {
        let url = self.endpoint(&format!("/v1/issuing/cards/{card_id}"))?;
        let (status, body) = self.send(self.http.get(url), None, READ_TIMEOUT).await?;
        if !(200..300).contains(&status.as_u16()) {
            return Err(map_status(status, &body));
        }
        parse_status_only(&body)
    }

    /// Create a test-mode authorization. Stripe calls the realtime webhook, then
    /// returns the authorization object. There is no live card network in this path.
    pub async fn create_test_authorization(
        &self,
        card_id: &str,
        amount_cents: i64,
        currency: &str,
        merchant_id: &str,
        idempotency_key: &str,
    ) -> Result<TestAuthorization, IssuerError> {
        check_issuer_id(card_id)?;
        if amount_cents < 0 || currency.is_empty() || merchant_id.is_empty() {
            return Err(IssuerError::Rejected("invalid test authorization".into()));
        }
        let url = self.endpoint("/v1/test_helpers/issuing/authorizations")?;
        let fields = vec![
            ("card".to_string(), card_id.to_string()),
            ("amount".to_string(), amount_cents.to_string()),
            ("currency".to_string(), currency.to_string()),
            ("merchant_data[name]".to_string(), merchant_id.to_string()),
            (
                "merchant_data[category]".to_string(),
                "eating_places_restaurants".to_string(),
            ),
        ];
        let (status, body) = self
            .post_form(url, &fields, Some(idempotency_key), READ_TIMEOUT)
            .await?;
        if !(200..300).contains(&status.as_u16()) {
            return Err(map_status(status, &body));
        }
        let value: Value = serde_json::from_slice(&body).map_err(|_| IssuerError::Unavailable)?;
        let authorization_id = value
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| IssuerError::Rejected("issuer omitted the authorization id".into()))?
            .to_string();
        check_issuer_id(&authorization_id)?;
        let approved = value
            .get("approved")
            .and_then(Value::as_bool)
            .ok_or_else(|| IssuerError::Rejected("issuer omitted approved".into()))?;
        let returned_card = value
            .get("card")
            .and_then(|card| card.get("id"))
            .and_then(Value::as_str)
            .unwrap_or(card_id);
        if returned_card != card_id {
            return Err(IssuerError::Rejected(
                "test authorization card did not match".into(),
            ));
        }
        Ok(TestAuthorization {
            authorization_id,
            approved,
            card_id: card_id.to_string(),
        })
    }

    fn endpoint(&self, path: &str) -> Result<Url, IssuerError> {
        let mut url = self.api_base.clone();
        url.set_path(path);
        if url.scheme() == "http" && !host_is_loopback(&url) {
            return Err(IssuerError::Rejected(
                "refusing to send the Stripe key over cleartext".into(),
            ));
        }
        Ok(url)
    }
}

#[async_trait]
impl Issuer for StripeIssuer {
    async fn create_card(&self, request: CreateCardRequest) -> Result<IssuedCard, IssuerError> {
        request.validate()?;
        if self.cardholder_id.is_none() {
            // Stripe's printed-name rules are local. A crash fault should not
            // fire on a name we are going to reject.
            split_printed_name(&request.cardholder_name)?;
        }
        // Drop and crash apply to the Stripe call. Invalid requests never reach it.
        hit(FaultPoint::IssuerCreateCard)
            .await
            .map_err(|_| IssuerError::Unavailable)?;
        debug!(
            purchase_id = %request.purchase_id,
            merchant_lock = %request.merchant_lock,
            spending_limit_cents = request.spending_limit_cents,
            "creating issuing card"
        );
        let cardholder = self.ensure_cardholder(&request).await?;
        let amount = request.spending_limit_cents.to_string();
        let fields = vec![
            ("cardholder".into(), cardholder),
            ("currency".into(), request.currency.as_str().to_string()),
            ("type".into(), "virtual".into()),
            ("status".into(), "active".into()),
            (
                "spending_controls[spending_limits][0][amount]".into(),
                amount,
            ),
            (
                "spending_controls[spending_limits][0][interval]".into(),
                "all_time".into(),
            ),
            (
                "spending_controls[spending_limits_currency]".into(),
                request.currency.as_str().to_string(),
            ),
            (
                "metadata[purchase_id]".into(),
                request.purchase_id.as_str().to_string(),
            ),
            (
                "metadata[merchant_lock]".into(),
                request.merchant_lock.as_str().to_string(),
            ),
        ];
        let url = self.endpoint("/v1/issuing/cards")?;
        let (status, body) = self
            .post_form(
                url,
                &fields,
                Some(request.idempotency_key.as_str()),
                CREATE_TIMEOUT,
            )
            .await?;
        if !(200..300).contains(&status.as_u16()) {
            return Err(map_status(status, &body));
        }
        parse_issued(&body, &request)
    }

    async fn cancel_card(&self, card_id: &str) -> Result<(), IssuerError> {
        check_issuer_id(card_id)?;
        debug!(card_id, "canceling issuing card");
        let url = self.endpoint(&format!("/v1/issuing/cards/{card_id}"))?;
        // Stripe only accepts lost or stolen. End of purchase is not theft.
        let fields = vec![
            ("status".into(), "canceled".into()),
            ("cancellation_reason".into(), "lost".into()),
        ];
        let (status, body) = self.post_form(url, &fields, None, READ_TIMEOUT).await?;
        if (200..300).contains(&status.as_u16()) {
            return match parse_status_only(&body)? {
                CardStatus::Canceled => Ok(()),
                _ => Err(IssuerError::Rejected(
                    "issuer did not cancel the card".into(),
                )),
            };
        }
        if retryable(status) {
            return Err(map_status(status, &body));
        }
        match self.read_card_status(card_id).await {
            Ok(CardStatus::Canceled) => Ok(()),
            Ok(_) => Err(IssuerError::Rejected(safe_stripe_error(&body))),
            Err(IssuerError::Timeout) | Err(IssuerError::Unavailable) => {
                Err(IssuerError::Unavailable)
            }
            Err(err) => Err(err),
        }
    }

    async fn reveal_card(&self, card_id: &str) -> Result<SensitiveCard, IssuerError> {
        check_issuer_id(card_id)?;
        debug!(card_id, "retrieving issuing card details");
        let mut url = self.endpoint(&format!("/v1/issuing/cards/{card_id}"))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("expand[]", "number");
            pairs.append_pair("expand[]", "cvc");
        }
        let (status, body) = self.send(self.http.get(url), None, READ_TIMEOUT).await?;
        if !(200..300).contains(&status.as_u16()) {
            return Err(map_status(status, &body));
        }
        parse_sensitive(&body, card_id)
    }
}

fn parse_issued(body: &[u8], request: &CreateCardRequest) -> Result<IssuedCard, IssuerError> {
    let mut value: Value = serde_json::from_slice(body).map_err(|_| IssuerError::Unavailable)?;
    strip_card_secrets(&mut value);
    let map = value.as_object().ok_or(IssuerError::Unavailable)?;
    if map.contains_key("error") {
        return Err(IssuerError::Rejected(safe_stripe_error(body)));
    }
    if map.get("object").and_then(Value::as_str) != Some("issuing.card") {
        return Err(IssuerError::Rejected("issuer did not return a card".into()));
    }
    let card_id = map
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| IssuerError::Rejected("issuer omitted the card id".into()))?;
    check_issuer_id(card_id)?;
    if map.get("type").and_then(Value::as_str) != Some("virtual") {
        return Err(IssuerError::Rejected(
            "issuer did not create a virtual card".into(),
        ));
    }
    let status = CardStatus::parse(map.get("status").and_then(Value::as_str).unwrap_or(""))
        .ok_or_else(|| IssuerError::Rejected("card status is not recognized".into()))?;
    if status != CardStatus::Active {
        return Err(IssuerError::Rejected(
            "issuer did not activate the card".into(),
        ));
    }
    if !map
        .get("currency")
        .and_then(Value::as_str)
        .is_some_and(|currency| currency.eq_ignore_ascii_case(request.currency.as_str()))
    {
        return Err(IssuerError::Rejected("card currency was not usd".into()));
    }
    let last4 = map.get("last4").and_then(Value::as_str).unwrap_or("");
    if last4.len() != 4 || !last4.bytes().all(|b| b.is_ascii_digit()) {
        return Err(IssuerError::Rejected("issuer omitted last4".into()));
    }
    let controls = map
        .get("spending_controls")
        .ok_or_else(|| IssuerError::Rejected("spending controls missing".into()))?;
    spending_limit_ok(
        controls,
        request.spending_limit_cents,
        request.currency.as_str(),
    )?;
    require_meta(map, "merchant_lock", request.merchant_lock.as_str())?;
    require_meta(map, "purchase_id", request.purchase_id.as_str())?;
    Ok(IssuedCard {
        card_id: card_id.to_string(),
        last4: last4.to_string(),
        status,
        spending_limit_cents: request.spending_limit_cents,
        merchant_lock: request.merchant_lock.clone(),
    })
}

fn spending_limit_ok(controls: &Value, expected: i64, currency: &str) -> Result<(), IssuerError> {
    let controls = controls
        .as_object()
        .ok_or_else(|| IssuerError::Rejected("spending controls missing".into()))?;
    if let Some(limit_currency) = controls
        .get("spending_limits_currency")
        .and_then(Value::as_str)
    {
        if !limit_currency.eq_ignore_ascii_case(currency) {
            return Err(IssuerError::Rejected(
                "spending limit currency mismatch".into(),
            ));
        }
    }
    let limits = controls
        .get("spending_limits")
        .and_then(Value::as_array)
        .ok_or_else(|| IssuerError::Rejected("spending limit missing".into()))?;
    let mut saw_all_time = false;
    for limit in limits {
        let amount = limit
            .get("amount")
            .and_then(Value::as_i64)
            .ok_or_else(|| IssuerError::Rejected("spending limit amount missing".into()))?;
        let interval = limit
            .get("interval")
            .and_then(Value::as_str)
            .ok_or_else(|| IssuerError::Rejected("spending limit interval missing".into()))?;
        if amount < expected {
            return Err(IssuerError::Rejected(
                "spending limit is below the exact total".into(),
            ));
        }
        if interval == "all_time" {
            if !categories_open(limit) {
                return Err(IssuerError::Rejected(
                    "all-time spending limit is category scoped".into(),
                ));
            }
            if amount != expected {
                return Err(IssuerError::Rejected(
                    "all-time spending limit is not the exact total".into(),
                ));
            }
            saw_all_time = true;
        }
    }
    if !saw_all_time {
        return Err(IssuerError::Rejected(
            "all-time spending limit is missing".into(),
        ));
    }
    Ok(())
}

fn categories_open(limit: &Value) -> bool {
    match limit.get("categories") {
        None | Some(Value::Null) => true,
        Some(Value::Array(items)) => items.is_empty(),
        Some(_) => false,
    }
}

fn require_meta(map: &Map<String, Value>, key: &str, expected: &str) -> Result<(), IssuerError> {
    let got = map
        .get("metadata")
        .and_then(Value::as_object)
        .and_then(|meta| meta.get(key))
        .and_then(Value::as_str);
    match got {
        Some(value) if value == expected => Ok(()),
        Some(_) => Err(IssuerError::Rejected(format!(
            "card {key} was not the requested value"
        ))),
        None => Err(IssuerError::Rejected(format!("card {key} was not echoed"))),
    }
}

fn parse_status_only(body: &[u8]) -> Result<CardStatus, IssuerError> {
    let mut value: Value = serde_json::from_slice(body).map_err(|_| IssuerError::Unavailable)?;
    strip_card_secrets(&mut value);
    let map = value.as_object().ok_or(IssuerError::Unavailable)?;
    if let Some(object) = map.get("object").and_then(Value::as_str) {
        if object != "issuing.card" {
            return Err(IssuerError::Rejected("issuer did not return a card".into()));
        }
    }
    let status = map
        .get("status")
        .and_then(Value::as_str)
        .ok_or(IssuerError::Unavailable)?;
    CardStatus::parse(status)
        .ok_or_else(|| IssuerError::Rejected("card status is not recognized".into()))
}

fn parse_sensitive(body: &[u8], requested_id: &str) -> Result<SensitiveCard, IssuerError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|_| IssuerError::Rejected("card details were not returned".into()))?;
    let map = value
        .as_object()
        .ok_or_else(|| IssuerError::Rejected("card details were not returned".into()))?;
    let card_id = map
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let pan = map
        .get("number")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let cvc = map
        .get("cvc")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let exp_month = map.get("exp_month").and_then(Value::as_u64);
    let exp_year = map.get("exp_year").and_then(Value::as_u64);
    let last4 = map.get("last4").and_then(Value::as_str).map(str::to_string);
    drop(value);
    if card_id != requested_id {
        return Err(IssuerError::Rejected("card id did not match".into()));
    }
    if !digits_between(&pan, 12, 19) || !digits_between(&cvc, 3, 4) {
        return Err(IssuerError::Rejected(
            "card number or cvc was not returned".into(),
        ));
    }
    if let Some(last4) = last4 {
        if pan.len() < 4 || &pan[pan.len() - 4..] != last4 {
            return Err(IssuerError::Rejected("card details did not match".into()));
        }
    }
    let (Some(exp_month), Some(exp_year)) = (exp_month, exp_year) else {
        return Err(IssuerError::Rejected(
            "card number or cvc was not returned".into(),
        ));
    };
    if !(1..=12).contains(&exp_month) || !(2000..=2100).contains(&exp_year) {
        return Err(IssuerError::Rejected("card expiry was not returned".into()));
    }
    Ok(SensitiveCard {
        card_id,
        pan,
        cvc,
        exp_month: exp_month as u32,
        exp_year: exp_year as u32,
    })
}

fn digits_between(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit())
}

fn split_printed_name(name: &str) -> Result<(String, String), IssuerError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(IssuerError::Rejected(
            "cardholder name needs a first and last name".into(),
        ));
    }
    if name.chars().count() > PRINTED_NAME_MAX {
        return Err(IssuerError::Rejected(
            "cardholder name is longer than Stripe's 24 character printed name".into(),
        ));
    }
    if name.contains("  ")
        || !name
            .chars()
            .all(|c| c.is_ascii_alphabetic() || c == ' ' || c == '-' || c == '\'')
    {
        return Err(IssuerError::Rejected(
            "cardholder name has characters Stripe will not print".into(),
        ));
    }
    let mut parts = name.split(' ');
    let Some(first) = parts.next() else {
        return Err(IssuerError::Rejected(
            "cardholder name needs a first and last name".into(),
        ));
    };
    let last = parts.collect::<Vec<_>>().join(" ");
    if last.is_empty() || !has_letter(first) || !has_letter(&last) {
        return Err(IssuerError::Rejected(
            "cardholder name needs a first and last name".into(),
        ));
    }
    Ok((first.to_string(), last))
}

fn has_letter(value: &str) -> bool {
    value.chars().any(|c| c.is_ascii_alphabetic())
}

fn check_test_key(key: &str) -> Result<String, IssuerError> {
    if key.is_empty() || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(IssuerError::Rejected(
            "STRIPE_API_KEY is empty or has whitespace".into(),
        ));
    }
    if key.starts_with("sk_live") || key.starts_with("rk_live") {
        return Err(IssuerError::Rejected("live Stripe keys are refused".into()));
    }
    if !(key.starts_with("sk_test_") || key.starts_with("rk_test_")) {
        return Err(IssuerError::Rejected(
            "STRIPE_API_KEY must be a Stripe test key".into(),
        ));
    }
    Ok(key.to_string())
}

fn check_issuer_id(id: &str) -> Result<(), IssuerError> {
    if id.is_empty()
        || id.len() > 255
        || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(IssuerError::Rejected("invalid issuer id".into()));
    }
    Ok(())
}

fn validate_base(raw: &str) -> Result<Url, IssuerError> {
    let url = Url::parse(raw.trim())
        .map_err(|_| IssuerError::Rejected("STRIPE_API_BASE is not a url".into()))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(IssuerError::Rejected(
            "STRIPE_API_BASE must not contain credentials".into(),
        ));
    }
    match url.scheme() {
        "https" => {}
        "http" if host_is_loopback(&url) => {}
        _ => {
            return Err(IssuerError::Rejected(
                "STRIPE_API_BASE must be https, or http on localhost".into(),
            ))
        }
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err(IssuerError::Rejected(
            "STRIPE_API_BASE must not include a path".into(),
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(IssuerError::Rejected(
            "STRIPE_API_BASE must not include a query".into(),
        ));
    }
    Ok(url)
}

fn host_is_loopback(url: &Url) -> bool {
    match url.host_str() {
        Some("localhost") => true,
        Some(host) => {
            let host = host.trim_matches(|c| c == '[' || c == ']');
            host.parse::<std::net::Ipv4Addr>()
                .map(|ip| ip.is_loopback())
                .unwrap_or(false)
                || host
                    .parse::<std::net::Ipv6Addr>()
                    .map(|ip| ip.is_loopback())
                    .unwrap_or(false)
        }
        None => false,
    }
}

fn form_body(fields: &[(String, String)]) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (key, value) in fields {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

async fn read_limited(
    mut response: reqwest::Response,
) -> Result<(StatusCode, Vec<u8>), IssuerError> {
    let status = response.status();
    if response
        .content_length()
        .is_some_and(|len| len > MAX_BODY as u64)
    {
        return Err(IssuerError::Rejected("issuer response is too large".into()));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(map_transport)? {
        if buf.len().saturating_add(chunk.len()) > MAX_BODY {
            return Err(IssuerError::Rejected("issuer response is too large".into()));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok((status, buf))
}

fn map_transport(err: reqwest::Error) -> IssuerError {
    if err.is_timeout() {
        IssuerError::Timeout
    } else {
        IssuerError::Unavailable
    }
}

fn map_status(status: StatusCode, body: &[u8]) -> IssuerError {
    match status.as_u16() {
        408 => IssuerError::Timeout,
        429 | 500..=599 => IssuerError::Unavailable,
        _ => IssuerError::Rejected(safe_stripe_error(body)),
    }
}

fn retryable(status: StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500..=599)
}

fn safe_stripe_error(body: &[u8]) -> String {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return "issuer rejected the request".into();
    };
    let Some(err) = value.get("error") else {
        return "issuer rejected the request".into();
    };
    let code = err.get("code").and_then(Value::as_str).unwrap_or("");
    let message = err.get("message").and_then(Value::as_str).unwrap_or("");
    let message = redact_long_digits(message);
    let mut text = String::new();
    if !code.is_empty() {
        text.push_str(&safe_token(code));
    }
    if !message.is_empty() {
        if !text.is_empty() {
            text.push_str(": ");
        }
        text.extend(
            message
                .chars()
                .filter(|c| c.is_ascii() && !c.is_control())
                .take(180),
        );
    }
    if text.is_empty() {
        "issuer rejected the request".into()
    } else {
        text
    }
}

fn safe_token(raw: &str) -> String {
    let token: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    if token.is_empty() {
        "issuer_error".into()
    } else {
        token
    }
}

fn redact_long_digits(raw: &str) -> String {
    let mut out = String::new();
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.len() >= 12 {
            out.push_str("[redacted]");
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for ch in raw.chars() {
        if ch.is_ascii_digit() {
            run.push(ch);
        } else {
            flush(&mut run, &mut out);
            out.push(ch);
        }
    }
    flush(&mut run, &mut out);
    out
}
