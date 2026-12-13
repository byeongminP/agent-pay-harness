use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use core_types::{Arm, PurchaseId, PurchaseState, UserId, LEASE_TTL, SWEEP_INTERVAL};
use faults::{hit, FaultPoint};
use sqlx::Row;

use crate::append::{EventRecord, PgEventLog};
use crate::db::{
    check_owner, parse_arm, parse_attempt, parse_state, parse_user, terminal_names, ttl_secs,
};
use crate::error::EventLogError;
use crate::reconcile::{DecisionSource, NoDecisions, ReconcilePass};

/// How many purchases one claim statement takes.
const CLAIM_BATCH: i64 = 32;
/// Cap on claims in a single tick, including rows we could not parse.
const MAX_CLAIMS_PER_TICK: i64 = 256;

/// A non-terminal purchase whose lease this sweep now holds.
#[derive(Debug, Clone)]
pub struct ClaimedPurchase {
    pub purchase_id: PurchaseId,
    pub user_id: UserId,
    pub arm: Arm,
    pub state: PurchaseState,
    pub attempt_no: u32,
    pub simulated: bool,
    pub lease_owner: String,
    pub lease_until: DateTime<Utc>,
    pub last_event: Option<EventRecord>,
    /// Set if renew loses the compare-and-set or the database stays unreachable.
    pub lease_lost: Arc<AtomicBool>,
}

#[async_trait]
pub trait PurchaseDriver: Send + Sync {
    /// Drive one claimed purchase from `last_event`. Idempotent: the sweep may call it again.
    async fn resume(&self, claimed: &ClaimedPurchase) -> Result<(), EventLogError>;
}

/// Placeholder until the purchase state machine (chunk I2) is wired.
pub struct NopDriver;

#[async_trait]
impl PurchaseDriver for NopDriver {
    async fn resume(&self, _claimed: &ClaimedPurchase) -> Result<(), EventLogError> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepReport {
    pub reconcile: Option<ReconcilePass>,
    pub reconcile_error: Option<String>,
    pub claimed: u64,
    pub resumed: u64,
    pub resume_errors: u64,
}

pub struct SweepLoop {
    pub(crate) log: PgEventLog,
    owner: String,
    driver: Arc<dyn PurchaseDriver>,
    pub(crate) decisions: Arc<dyn DecisionSource>,
}

impl SweepLoop {
    pub fn new(
        log: PgEventLog,
        owner: impl Into<String>,
        driver: Arc<dyn PurchaseDriver>,
        decisions: Arc<dyn DecisionSource>,
    ) -> Result<Self, EventLogError> {
        let owner = owner.into();
        check_owner(&owner)?;
        Ok(Self {
            log,
            owner,
            driver,
            decisions,
        })
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// One startup/interval pass: reconciler, then claim and resume.
    pub async fn run_once(&self) -> Result<SweepReport, EventLogError> {
        let (reconcile, reconcile_error) = match self.reconcile_once().await {
            Ok(pass) => (Some(pass), None),
            Err(err) => {
                tracing::error!(%err, "reconcile pass failed");
                (None, Some(err.to_string()))
            }
        };
        let mut report = SweepReport {
            reconcile,
            reconcile_error,
            claimed: 0,
            resumed: 0,
            resume_errors: 0,
        };
        let mut attempts = 0_i64;
        while attempts < MAX_CLAIMS_PER_TICK {
            let limit = CLAIM_BATCH.min(MAX_CLAIMS_PER_TICK - attempts);
            let batch = self.claim_batch(limit).await?;
            if batch.is_empty() {
                break;
            }
            attempts += i64::try_from(batch.len()).unwrap_or(CLAIM_BATCH);
            for raw in batch {
                report.claimed += 1;
                self.resume_one(&raw, &mut report).await;
            }
        }
        tracing::info!(
            owner = %self.owner,
            claimed = report.claimed,
            resumed = report.resumed,
            resume_errors = report.resume_errors,
            "sweep tick"
        );
        Ok(report)
    }

    /// Run immediately, then every `SWEEP_INTERVAL` (10s), until `shutdown` is true
    /// or the sender is dropped.
    pub async fn run(&self, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        loop {
            if *shutdown.borrow() {
                break;
            }
            if let Err(err) = self.run_once().await {
                tracing::error!(%err, "sweep tick failed");
            }
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(SWEEP_INTERVAL) => {}
            }
        }
    }

    async fn resume_one(&self, raw: &RawClaim, report: &mut SweepReport) {
        let purchase_id = match PurchaseId::parse(&raw.purchase_id) {
            Ok(id) => id,
            Err(err) => {
                tracing::error!(%err, purchase_id = %raw.purchase_id, "claimed row has a bad id");
                report.resume_errors += 1;
                let _ = self.log.finish_claim(&raw.purchase_id, &self.owner).await;
                return;
            }
        };
        let keep = match self.log.keep_lease(purchase_id.clone(), self.owner.clone()) {
            Ok(keep) => keep,
            Err(err) => {
                tracing::error!(%err, %purchase_id, "lease keep failed to start");
                report.resume_errors += 1;
                let _ = self.log.finish_claim(&raw.purchase_id, &self.owner).await;
                return;
            }
        };
        let claimed = match self.claimed_from(raw, &purchase_id, keep.flag()).await {
            Ok(claimed) => claimed,
            Err(err) => {
                tracing::error!(%err, %purchase_id, "claimed row is unreadable");
                keep.disarm().await;
                report.resume_errors += 1;
                let _ = self.log.finish_claim(&raw.purchase_id, &self.owner).await;
                return;
            }
        };
        if let Err(dropped) = hit(FaultPoint::AfterSweepClaimed).await {
            tracing::warn!(%dropped, %purchase_id, "sweep claim dropped");
            keep.disarm().await;
            report.resume_errors += 1;
            let _ = self.log.finish_claim(&raw.purchase_id, &self.owner).await;
            return;
        }
        let resume_result = self.driver.resume(&claimed).await;
        keep.disarm().await;
        if let Err(err) = self.log.finish_claim(&raw.purchase_id, &self.owner).await {
            tracing::error!(%err, %purchase_id, "failed to finish sweep claim");
        }
        match resume_result {
            Ok(()) => report.resumed += 1,
            Err(err) => {
                tracing::warn!(%err, %purchase_id, "resume failed");
                report.resume_errors += 1;
            }
        }
    }

    async fn claimed_from(
        &self,
        raw: &RawClaim,
        purchase_id: &PurchaseId,
        lease_lost: Arc<AtomicBool>,
    ) -> Result<ClaimedPurchase, EventLogError> {
        let last_event = self.log.last_event(purchase_id).await?;
        Ok(ClaimedPurchase {
            purchase_id: purchase_id.clone(),
            user_id: parse_user(&raw.user_id)?,
            arm: parse_arm(&raw.arm)?,
            state: parse_state(&raw.state)?,
            attempt_no: parse_attempt(raw.attempt_no)?,
            simulated: raw.simulated,
            lease_owner: self.owner.clone(),
            lease_until: raw.lease_until,
            last_event,
            lease_lost,
        })
    }

    async fn claim_batch(&self, limit: i64) -> Result<Vec<RawClaim>, EventLogError> {
        let mut tx = self.log.pool().begin().await?;
        let rows = sqlx::query(
            "WITH picked AS (
                SELECT purchase_id
                FROM intent.purchases
                WHERE state <> ALL($1::text[])
                  AND (lease_until IS NULL OR lease_until <= now())
                ORDER BY lease_until NULLS FIRST, created_at, purchase_id
                LIMIT $2
                FOR UPDATE SKIP LOCKED
             )
             UPDATE intent.purchases AS p
             SET lease_owner = $3,
                 lease_until = now() + ($4::bigint * interval '1 second'),
                 updated_at = now()
             FROM picked
             WHERE p.purchase_id = picked.purchase_id
             RETURNING p.purchase_id, p.user_id, p.arm, p.state, p.attempt_no, p.simulated, p.lease_until",
        )
        .bind(terminal_names())
        .bind(limit)
        .bind(&self.owner)
        .bind(ttl_secs(LEASE_TTL))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut claimed = Vec::with_capacity(rows.len());
        for row in rows {
            claimed.push(RawClaim {
                purchase_id: row.try_get("purchase_id")?,
                user_id: row.try_get("user_id")?,
                arm: row.try_get("arm")?,
                state: row.try_get("state")?,
                attempt_no: row.try_get("attempt_no")?,
                simulated: row.try_get("simulated")?,
                lease_until: row.try_get("lease_until")?,
            });
        }
        Ok(claimed)
    }
}

struct RawClaim {
    purchase_id: String,
    user_id: String,
    arm: String,
    state: String,
    attempt_no: i32,
    simulated: bool,
    lease_until: DateTime<Utc>,
}

/// Build a loop that reconciles nothing and resumes nothing, for wiring checks.
pub fn idle_loop(log: PgEventLog, owner: impl Into<String>) -> Result<SweepLoop, EventLogError> {
    SweepLoop::new(log, owner, Arc::new(NopDriver), Arc::new(NoDecisions))
}
