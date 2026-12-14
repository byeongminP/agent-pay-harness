//! End-to-end harness for the Agent Pay Harness.
//!
//! Spec §10 and §13 chunk H. No unit tests live here; `cargo test --test e2e`
//! drives the compose test profile.

#![forbid(unsafe_code)]

pub mod compose;
pub mod crash_matrix;
pub mod faults;
pub mod flow;
pub mod http;
pub mod invariants;
pub mod local;
pub mod passkey;

use std::sync::{Mutex, OnceLock};

/// Compose project is shared; serialize tests that call `Compose::up`.
pub fn compose_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
