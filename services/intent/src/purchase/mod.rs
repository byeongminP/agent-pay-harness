//! Purchase state machine for intent chunk I2.
//!
//! Spec §4 CartMandate, §6 signing and `LockCart`, §7 event-before-action,
//! §8 expiry and receipt mismatch, §9 compare-and-set, §13 chunk I2.
//! Builds on the frozen `PurchaseState` edges, idempotency keys, and JCS hash.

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
