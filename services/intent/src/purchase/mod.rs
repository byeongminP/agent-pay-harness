//! Purchase state machine for the intent service.
//!
//! Covers the CartMandate, signing and `LockCart`, event-before-action,
//! expiry and receipt mismatch, and compare-and-set transitions.
//! Builds on the `PurchaseState` edges, idempotency keys, and JCS hash in core-types.

mod db;
mod error;
mod grpc;
mod machine;
mod model;
mod ports;
mod service;
mod verify;

pub use error::PurchaseError;
pub use grpc::{
    checkout_response, create_response, event_message, parse_checkout, parse_create, parse_propose,
    parse_purchase_id, parse_receipt, parse_sign, propose_response, purchase_message,
    receipt_response, sign_response,
};
pub use model::PurchaseConfig;
pub use ports::{GrpcCartLocker, GrpcRunner};
pub use service::PurchaseService;
