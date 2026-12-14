//! Crash-matrix runner. Enumerates every registered fault point, arms
//! `FAULT=<point>=crash`, and (when the services are real) compares the
//! recovered purchase with a clean run. Spec §10 idempotency (1).

use anyhow::{anyhow, Result};
use faults::{FaultAction, FaultPlan, FaultPoint};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashPoint {
    pub point: FaultPoint,
    /// Compose service whose process calls `faults::hit` for this point.
    pub service: &'static str,
    /// Value of `FAULT=` that crashes only this point.
    pub fault_env: String,
}

/// One crash plan per `FaultPoint::all()` entry. The set is closed in `crates/faults`.
pub fn crash_points() -> Result<Vec<CrashPoint>> {
    let mut points = Vec::new();
    for point in FaultPoint::all() {
        let fault_env = format!("{point}=crash");
        let plan = FaultPlan::parse(&fault_env)?;
        if plan.action(*point) != Some(FaultAction::Crash) {
            return Err(anyhow!("crash plan for {point} did not arm crash"));
        }
        if plan.describe() != fault_env {
            return Err(anyhow!("FAULT describe {} != {fault_env}", plan.describe()));
        }
        points.push(CrashPoint {
            point: *point,
            service: service_for(*point),
            fault_env,
        });
    }
    Ok(points)
}

/// Where the stub (and the spec's owner of the side effect) hits the point.
///
/// `FAULT=` is still set on every Rust process. The service name is which
/// binary `--parse-faults` is checked against, and which process exits when
/// the point is hit.
pub fn service_for(point: FaultPoint) -> &'static str {
    match point {
        FaultPoint::AfterPurchaseCreated
        | FaultPoint::AfterCartProposed
        | FaultPoint::AfterMandateSigned
        | FaultPoint::AfterLockConfirmed
        | FaultPoint::AfterCardRequested
        | FaultPoint::IssuerCreateCard
        | FaultPoint::AfterCardIssued
        | FaultPoint::AfterReceiptPosted
        | FaultPoint::AfterCardCanceled
        | FaultPoint::AfterSweepClaimed => "intent",
        FaultPoint::StoreLockCart
        | FaultPoint::AfterStoreCheckoutSent
        | FaultPoint::StoreBeforeCharge => "store",
        FaultPoint::RunnerBeforeCheckout => "runner",
        FaultPoint::GatewayDbQuery
        | FaultPoint::GatewayBeforeReply
        | FaultPoint::GatewayWebhookInbox => "gateway",
    }
}
