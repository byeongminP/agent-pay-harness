use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use core_types::{Arm, PurchaseId, PurchaseState, LEASE_RENEW_INTERVAL, LEASE_TTL, SWEEP_INTERVAL};
use tokio::task::JoinHandle;
use tokio::time::{interval_at, Instant, MissedTickBehavior};

use crate::append::PgEventLog;
use crate::db::{check_owner, parse_arm, parse_attempt, parse_state, terminal_names, ttl_secs};
use crate::error::EventLogError;

/// Opaque worker id. A live worker renews before `LEASE_TTL`. The sweep claims
/// with compare-and-set on `lease_owner` / `lease_until`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcquireOutcome {
    Acquired {
        state: PurchaseState,
        attempt_no: u32,
        arm: Arm,
        simulated: bool,
        lease_until: DateTime<Utc>,
    },
    /// Another worker's lease is still inside its TTL.
    Held {
        owner: String,
        lease_until: DateTime<Utc>,
    },
    Terminal {
        state: PurchaseState,
    },
    NotFound,
    /// The row looked free and the compare-and-set still missed. Retry.
    Contended,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenewOutcome {
    Renewed {
        lease_until: DateTime<Utc>,
    },
    /// The owner no longer matches. Stop driving this purchase.
    Lost,
}

/// Background renew every `LEASE_RENEW_INTERVAL` (15s) inside `LEASE_TTL` (45s).
pub struct LeaseKeep {
    log: PgEventLog,
    purchase_id: PurchaseId,
    owner: String,
    stop: tokio::sync::watch::Sender<bool>,
    lost: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}

impl LeaseKeep {
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.lost)
    }

    /// Stop renewing and clear `lease_owner` if this worker still holds it.
    pub async fn release(mut self) -> Result<bool, EventLogError> {
        self.stop_task().await;
        self.log.release(&self.purchase_id, &self.owner).await
    }

    /// Stop renewing and leave the row for `finish_claim` or TTL expiry.
    pub async fn disarm(mut self) {
        self.stop_task().await;
    }

    async fn stop_task(&mut self) {
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for LeaseKeep {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl PgEventLog {
    /// Compare-and-set. Succeeds when the lease is free, expired, or already ours.
    ///
    /// A null owner with a future `lease_until` is the sweep cooldown. A live
    /// worker may still take it. The sweep itself only claims expired leases.
    pub async fn try_acquire(
        &self,
        purchase_id: &PurchaseId,
        owner: &str,
    ) -> Result<AcquireOutcome, EventLogError> {
        check_owner(owner)?;
        if let Some(outcome) = self.acquire_update(purchase_id, owner).await? {
            return Ok(outcome);
        }
        match self.classify_lease(purchase_id).await? {
            Classify::Free => {
                if let Some(outcome) = self.acquire_update(purchase_id, owner).await? {
                    return Ok(outcome);
                }
                Ok(self.classify_lease(purchase_id).await?.into_outcome())
            }
            other => Ok(other.into_outcome()),
        }
    }

    pub async fn renew(
        &self,
        purchase_id: &PurchaseId,
        owner: &str,
    ) -> Result<RenewOutcome, EventLogError> {
        check_owner(owner)?;
        let until: Option<DateTime<Utc>> = sqlx::query_scalar(
            "UPDATE intent.purchases
             SET lease_until = now() + ($3::bigint * interval '1 second'),
                 updated_at = now()
             WHERE purchase_id = $1 AND lease_owner = $2
             RETURNING lease_until",
        )
        .bind(purchase_id.as_str())
        .bind(owner)
        .bind(ttl_secs(LEASE_TTL))
        .fetch_optional(self.pool())
        .await?;
        Ok(match until {
            Some(lease_until) => RenewOutcome::Renewed { lease_until },
            None => RenewOutcome::Lost,
        })
    }

    /// Clear the lease only when `owner` still matches.
    pub async fn release(
        &self,
        purchase_id: &PurchaseId,
        owner: &str,
    ) -> Result<bool, EventLogError> {
        check_owner(owner)?;
        let released = sqlx::query(
            "UPDATE intent.purchases
             SET lease_owner = NULL, lease_until = NULL, updated_at = now()
             WHERE purchase_id = $1 AND lease_owner = $2",
        )
        .bind(purchase_id.as_str())
        .bind(owner)
        .execute(self.pool())
        .await?
        .rows_affected();
        Ok(released == 1)
    }

    /// After a sweep step: drop the owner. Non-terminal rows stay leased until
    /// the next sweep interval so the same tick does not claim them again.
    pub(crate) async fn finish_claim(
        &self,
        purchase_id: &str,
        owner: &str,
    ) -> Result<bool, EventLogError> {
        let released = sqlx::query(
            "UPDATE intent.purchases
             SET lease_owner = NULL,
                 lease_until = CASE
                     WHEN state = ANY($3::text[]) THEN NULL
                     ELSE now() + ($4::bigint * interval '1 second')
                 END,
                 updated_at = now()
             WHERE purchase_id = $1 AND lease_owner = $2",
        )
        .bind(purchase_id)
        .bind(owner)
        .bind(terminal_names())
        .bind(ttl_secs(SWEEP_INTERVAL))
        .execute(self.pool())
        .await?
        .rows_affected();
        Ok(released == 1)
    }

    /// Renew until `release`, `disarm`, or the compare-and-set loses.
    pub fn keep_lease(
        &self,
        purchase_id: PurchaseId,
        owner: String,
    ) -> Result<LeaseKeep, EventLogError> {
        check_owner(&owner)?;
        let lost = Arc::new(AtomicBool::new(false));
        let (stop, mut stop_rx) = tokio::sync::watch::channel(false);
        let log = self.clone();
        let lost_task = Arc::clone(&lost);
        let purchase_task = purchase_id.clone();
        let owner_task = owner.clone();
        let task = tokio::spawn(async move {
            let mut ticker =
                interval_at(Instant::now() + LEASE_RENEW_INTERVAL, LEASE_RENEW_INTERVAL);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let mut last_ok = Instant::now();
            let give_up = LEASE_TTL.saturating_sub(LEASE_RENEW_INTERVAL);
            loop {
                tokio::select! {
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        match log.renew(&purchase_task, &owner_task).await {
                            Ok(RenewOutcome::Renewed { .. }) => {
                                last_ok = Instant::now();
                            }
                            Ok(RenewOutcome::Lost) => {
                                lost_task.store(true, Ordering::SeqCst);
                                tracing::warn!(
                                    purchase_id = %purchase_task,
                                    "lease lost during renew"
                                );
                                break;
                            }
                            Err(err) => {
                                tracing::warn!(
                                    %err,
                                    purchase_id = %purchase_task,
                                    "lease renew failed"
                                );
                                if last_ok.elapsed() >= give_up {
                                    lost_task.store(true, Ordering::SeqCst);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        });
        Ok(LeaseKeep {
            log: self.clone(),
            purchase_id,
            owner,
            stop,
            lost,
            task: Some(task),
        })
    }

    async fn acquire_update(
        &self,
        purchase_id: &PurchaseId,
        owner: &str,
    ) -> Result<Option<AcquireOutcome>, EventLogError> {
        let row = sqlx::query(
            "UPDATE intent.purchases
             SET lease_owner = $2,
                 lease_until = now() + ($3::bigint * interval '1 second'),
                 updated_at = now()
             WHERE purchase_id = $1
               AND state <> ALL($4::text[])
               AND (
                    lease_owner IS NULL
                    OR lease_owner = $2
                    OR lease_until <= now()
               )
             RETURNING state, attempt_no, arm, simulated, lease_until",
        )
        .bind(purchase_id.as_str())
        .bind(owner)
        .bind(ttl_secs(LEASE_TTL))
        .bind(terminal_names())
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        use sqlx::Row;
        let state_raw: String = row.try_get("state")?;
        let arm_raw: String = row.try_get("arm")?;
        let attempt: i32 = row.try_get("attempt_no")?;
        Ok(Some(AcquireOutcome::Acquired {
            state: parse_state(&state_raw)?,
            attempt_no: parse_attempt(attempt)?,
            arm: parse_arm(&arm_raw)?,
            simulated: row.try_get("simulated")?,
            lease_until: row.try_get("lease_until")?,
        }))
    }

    async fn classify_lease(&self, purchase_id: &PurchaseId) -> Result<Classify, EventLogError> {
        let row = sqlx::query(
            "SELECT state, lease_owner, lease_until, (lease_until IS NULL OR lease_until <= now()) AS free
             FROM intent.purchases
             WHERE purchase_id = $1",
        )
        .bind(purchase_id.as_str())
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else {
            return Ok(Classify::Missing);
        };
        use sqlx::Row;
        let state = parse_state(&row.try_get::<String, _>("state")?)?;
        if state.is_terminal() {
            return Ok(Classify::Done(state));
        }
        let owner: Option<String> = row.try_get("lease_owner")?;
        let until: Option<DateTime<Utc>> = row.try_get("lease_until")?;
        let free: bool = row.try_get("free")?;
        if free || owner.is_none() {
            return Ok(Classify::Free);
        }
        Ok(Classify::Busy {
            owner: owner.unwrap_or_default(),
            lease_until: until.unwrap_or_else(Utc::now),
        })
    }
}

enum Classify {
    Missing,
    Free,
    Done(PurchaseState),
    Busy {
        owner: String,
        lease_until: DateTime<Utc>,
    },
}

impl Classify {
    fn into_outcome(self) -> AcquireOutcome {
        match self {
            Self::Missing => AcquireOutcome::NotFound,
            Self::Free => AcquireOutcome::Contended,
            Self::Done(state) => AcquireOutcome::Terminal { state },
            Self::Busy { owner, lease_until } => AcquireOutcome::Held { owner, lease_until },
        }
    }
}
