//! Stripe Issuing adapter for the [`Issuer`](core_types::Issuer) trait.
//!
//! Card creates send `Idempotency-Key: card:{purchase_id}`, one all-time spending
//! limit equal to the requested cents, and `metadata[merchant_lock]` set to the
//! merchant slug. Stripe's public API has no slug-shaped merchant control; the
//! reading is recorded here.
//!
//! No Stripe key is required to build this crate.

#![forbid(unsafe_code)]

mod client;

pub use client::{
    cardholder_idempotency_key, IssuerConfig, StripeIssuer, TestAuthorization,
    CARDHOLDER_ADDRESS_LINE1,
    CARDHOLDER_CITY, CARDHOLDER_COUNTRY, CARDHOLDER_DOB_DAY, CARDHOLDER_DOB_MONTH,
    CARDHOLDER_DOB_YEAR, CARDHOLDER_EMAIL, CARDHOLDER_PHONE, CARDHOLDER_POSTAL, CARDHOLDER_STATE,
    DEFAULT_API_BASE, STRIPE_API_VERSION,
};
