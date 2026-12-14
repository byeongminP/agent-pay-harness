//! Stripe Issuing adapter for the frozen [`Issuer`](core_types::Issuer) trait.
//!
//! Card creates send `Idempotency-Key: card:{purchase_id}`, one all-time spending
//! limit equal to the requested cents, and `metadata[merchant_lock]` set to the
//! merchant slug. Stripe's public API has no slug-shaped merchant control; the
//! reading is recorded in `docs/QUESTIONS.md` (C1-Q1).
//!
//! No Stripe key is required to build this crate. `verify_stripe_issuer` checks
//! request construction and webhook signatures against a local mock.

#![forbid(unsafe_code)]

mod client;
mod webhook;

pub use client::{
    cardholder_idempotency_key, IssuerConfig, StripeIssuer, TestAuthorization,
    CARDHOLDER_ADDRESS_LINE1,
    CARDHOLDER_CITY, CARDHOLDER_COUNTRY, CARDHOLDER_DOB_DAY, CARDHOLDER_DOB_MONTH,
    CARDHOLDER_DOB_YEAR, CARDHOLDER_EMAIL, CARDHOLDER_PHONE, CARDHOLDER_POSTAL, CARDHOLDER_STATE,
    DEFAULT_API_BASE, STRIPE_API_VERSION,
};
pub use webhook::{
    parse_async_webhook, unix_now, v1_signature, verify_and_parse_async_webhook,
    verify_stripe_signature, AsyncWebhook, AuthorizationSnapshot, AuthorizationStatus,
    CardSnapshot, IssuingObject, TransactionSnapshot, WebhookError, DEFAULT_WEBHOOK_TOLERANCE,
    MAX_WEBHOOK_BYTES,
};
