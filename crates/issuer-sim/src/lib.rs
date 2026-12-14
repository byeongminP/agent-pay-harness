#![forbid(unsafe_code)]

//! Simulated issuer (spec §13 chunk C2).
//!
//! [`SimIssuer`] implements the frozen [`core_types::Issuer`] trait. [`SimIssuer::charge`]
//! is the card-network call the store makes: it posts an `issuing_authorization.request`
//! event to the gateway and then the async `created` / `updated` events. PAN and CVC
//! stay in memory and out of logs, traces, and webhook bodies.
//!
//! Readings the spec left open are documented in `docs/QUESTIONS.md` (Q18–Q23).

mod config;
mod crypto;
mod issuer;
mod payload;

pub use config::{
    SimConfigError, SimFaults, SimIssuerConfig, DEFAULT_REALTIME_URL, DEFAULT_WEBHOOK_URL,
};
pub use crypto::{is_luhn_valid, seeded_unix, stripe_signature_header};
pub use issuer::{ChargeOutcome, ChargeRequest, SimIssuer};
pub use payload::{
    EVENT_CREATED, EVENT_REQUEST, EVENT_UPDATED, REASON_CARD_CANCELED, REASON_SPENDING_CONTROLS,
    REASON_VERIFICATION_FAILED, REASON_WEBHOOK_APPROVED, REASON_WEBHOOK_DECLINED,
    REASON_WEBHOOK_TIMEOUT, STRIPE_API_VERSION,
};
