//! Durability for the Agent Pay Harness (spec §7, §9, §13 chunk D).
//!
//! Write the event before the side effect. Idempotency keys come from
//! `core_types` (`purchase_id`, `attempt_no`, or an external id). The intent
//! sweep claims non-terminal purchases with a lease, resumes from the last
//! event, and runs the reconciler. Async Stripe webhooks go through
//! `gateway.processed_webhooks`.
//!
//! Frozen timing, from `core_types`: sweep 10s, lease TTL 45s, renew 15s.
//!
//! `PgEventLog` and `SweepLoop` use the `intent_app` role. `PgInbox` uses
//! `gateway_app`. Gateway decisions enter the reconciler through
//! [`DecisionSource`]; this crate does not read `gateway.authorizations` from intent.

#![forbid(unsafe_code)]

mod append;
mod db;
mod error;
mod inbox;
mod lease;
mod reconcile;
mod sweep;

const _: () = {
    assert!(core_types::SWEEP_INTERVAL.as_secs() == 10);
    assert!(core_types::LEASE_TTL.as_secs() == 45);
    assert!(core_types::LEASE_RENEW_INTERVAL.as_secs() == 15);
    assert!(core_types::RECEIPT_FLAG_AFTER.as_secs() == 5 * 60);
};

pub use append::{ActionOutcome, AppendRequest, AppendResult, EventRecord, PgEventLog};
pub use error::EventLogError;
pub use inbox::{AuthorizationFinal, InboxOutcome, InboxTx, PgInbox};
pub use lease::{AcquireOutcome, LeaseKeep, RenewOutcome};
pub use reconcile::{
    classify_final_status, findings_for, missing_receipt, AuthorizationSnapshot, DecisionSource,
    FindingKind, NoDecisions, ReconcileFinding, ReconcilePass, SharedDecisions, StatusAgreement,
};
pub use sweep::{idle_loop, ClaimedPurchase, NopDriver, PurchaseDriver, SweepLoop, SweepReport};

pub use core_types::{LEASE_RENEW_INTERVAL, LEASE_TTL, RECEIPT_FLAG_AFTER, SWEEP_INTERVAL};
