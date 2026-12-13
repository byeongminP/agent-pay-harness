//! End-to-end harness for the Agent Pay Harness.
//!
//! Spec §10 and §13 chunk H. No unit tests live here; `cargo test --test e2e`
//! drives the compose test profile.

#![forbid(unsafe_code)]

pub mod compose;
pub mod crash_matrix;
pub mod faults;
pub mod http;
pub mod invariants;
pub mod passkey;
