use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use core_types::{EventType, PurchaseId, RECEIPT_FLAG_AFTER};
use sqlx::Row;

use crate::append::{AppendRequest, PgEventLog};
use crate::db::age_reached;
use crate::error::EventLogError;
use crate::sweep::SweepLoop;

/// Gateway authorization as the intent sweep sees it over gRPC.
///
/// This crate does not open a gateway connection. `gateway_app` is the only
/// role that can read `gateway.authorizations`, and the reconciler runs in intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationSnapshot {
    pub authorization_id: String,
    pub purchase_id: PurchaseId,
    pub card_id: String,
    pub approved: bool,
    pub final_status: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusAgreement {
    /// No final status yet, or a status this crate does not treat as decisive.
    Inconclusive,
    Agrees,
    Disagrees,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FindingKind {
    DecisionMismatch,
    ChargedNoReceipt,
}

impl FindingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DecisionMismatch => "decision_mismatch",
            Self::ChargedNoReceipt => "charged_no_receipt",
        }
    }

    /// Stable text stored on the `bad_buy_flagged` event.
    pub fn reason(self) -> &'static str {
        match self {
            Self::DecisionMismatch => "decision mismatch",
            Self::ChargedNoReceipt => "charged, no receipt",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileFinding {
    pub purchase_id: PurchaseId,
    pub authorization_id: String,
    pub card_id: String,
    pub kind: FindingKind,
    pub reason: String,
    pub approved: bool,
    pub final_status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcilePass {
    pub findings: Vec<ReconcileFinding>,
    pub flags_written: u64,
    pub flag_errors: u64,
}

/// Issuer final statuses that contradict an approval, or confirm a decline.
///
/// `webhook_timeout` and `webhook_error` are mismatches when we approved
/// (spec §15). `pending` and `closed` are not decisive on their own.
const ISSUER_REJECTED: &[&str] = &["declined", "reversed", "webhook_error", "webhook_timeout"];
const ISSUER_APPROVED: &[&str] = &["approved", "webhook_approved"];

#[async_trait]
pub trait DecisionSource: Send + Sync {
    async fn authorizations(&self) -> Result<Vec<AuthorizationSnapshot>, EventLogError>;
}

/// Used until the intent service wires `GatewayService.ListAuthorizations`.
pub struct NoDecisions;

#[async_trait]
impl DecisionSource for NoDecisions {
    async fn authorizations(&self) -> Result<Vec<AuthorizationSnapshot>, EventLogError> {
        Ok(Vec::new())
    }
}

pub fn classify_final_status(approved: bool, final_status: Option<&str>) -> StatusAgreement {
    let Some(raw) = final_status else {
        return StatusAgreement::Inconclusive;
    };
    let status = raw.trim().to_ascii_lowercase();
    if status.is_empty() {
        return StatusAgreement::Inconclusive;
    }
    if ISSUER_REJECTED.iter().any(|item| *item == status) {
        return if approved {
            StatusAgreement::Disagrees
        } else {
            StatusAgreement::Agrees
        };
    }
    if ISSUER_APPROVED.iter().any(|item| *item == status) {
        return if approved {
            StatusAgreement::Agrees
        } else {
            StatusAgreement::Disagrees
        };
    }
    tracing::debug!(%status, "final status is not a disagreement signal");
    StatusAgreement::Inconclusive
}

/// Approved charge, issuer has not contradicted it, no receipt, older than 5 minutes.
pub fn missing_receipt(
    approved: bool,
    agreement: StatusAgreement,
    created_at: DateTime<Utc>,
    now: DateTime<Utc>,
    has_receipt: bool,
) -> bool {
    approved
        && !matches!(agreement, StatusAgreement::Disagrees)
        && !has_receipt
        && age_reached(now, created_at, RECEIPT_FLAG_AFTER)
}

pub fn findings_for(
    snapshots: &[AuthorizationSnapshot],
    now: DateTime<Utc>,
    receipts: &HashSet<String>,
) -> Vec<ReconcileFinding> {
    let mut seen = BTreeSet::new();
    let mut findings = Vec::new();
    for snap in snapshots {
        if snap.authorization_id.is_empty() || snap.card_id.is_empty() {
            tracing::warn!("skipping authorization snapshot with an empty id");
            continue;
        }
        let agreement = classify_final_status(snap.approved, snap.final_status.as_deref());
        let has_receipt = receipts.contains(snap.purchase_id.as_str());
        if agreement == StatusAgreement::Disagrees {
            push_finding(
                &mut seen,
                &mut findings,
                snap,
                FindingKind::DecisionMismatch,
            );
        }
        if missing_receipt(snap.approved, agreement, snap.created_at, now, has_receipt) {
            push_finding(
                &mut seen,
                &mut findings,
                snap,
                FindingKind::ChargedNoReceipt,
            );
        }
    }
    findings.sort_by(|left, right| {
        (
            left.purchase_id.as_str(),
            left.authorization_id.as_str(),
            left.kind,
        )
            .cmp(&(
                right.purchase_id.as_str(),
                right.authorization_id.as_str(),
                right.kind,
            ))
    });
    findings
}

fn push_finding(
    seen: &mut BTreeSet<(String, String, FindingKind)>,
    findings: &mut Vec<ReconcileFinding>,
    snap: &AuthorizationSnapshot,
    kind: FindingKind,
) {
    let key = (
        snap.purchase_id.as_str().to_string(),
        snap.authorization_id.clone(),
        kind,
    );
    if !seen.insert(key) {
        return;
    }
    findings.push(ReconcileFinding {
        purchase_id: snap.purchase_id.clone(),
        authorization_id: snap.authorization_id.clone(),
        card_id: snap.card_id.clone(),
        kind,
        reason: kind.reason().to_string(),
        approved: snap.approved,
        final_status: snap.final_status.clone(),
    });
}

impl SweepLoop {
    /// Compare gateway decisions with issuer final status, and flag approved
    /// charges that still have no receipt after 5 minutes.
    ///
    /// The flag is an append-only `bad_buy_flagged` event. This does not change
    /// `purchases.state`; the purchase driver cancels the card before a terminal state.
    pub async fn reconcile_once(&self) -> Result<ReconcilePass, EventLogError> {
        let snapshots = self.decisions.authorizations().await?;
        let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()")
            .fetch_one(self.log.pool())
            .await?;
        let receipts = load_receipts(&self.log, &snapshots).await?;
        let findings = findings_for(&snapshots, now, &receipts);
        let mut flags_written = 0;
        let mut flag_errors = 0;
        let mut grouped: BTreeMap<String, Vec<ReconcileFinding>> = BTreeMap::new();
        for finding in &findings {
            grouped
                .entry(finding.purchase_id.as_str().to_string())
                .or_default()
                .push(finding.clone());
        }
        for (purchase_id, group) in grouped {
            let purchase_id = match PurchaseId::parse(&purchase_id) {
                Ok(id) => id,
                Err(err) => {
                    tracing::error!(%err, "reconcile finding has a bad purchase id");
                    flag_errors += 1;
                    continue;
                }
            };
            let payload = serde_json::json!({
                "findings": group.iter().map(finding_json).collect::<Vec<_>>(),
            });
            match self
                .log
                .append(AppendRequest::new(purchase_id, EventType::BadBuyFlagged).payload(payload))
                .await
            {
                Ok(result) if result.inserted => flags_written += 1,
                Ok(_) => {}
                Err(err) => {
                    tracing::error!(%err, "failed to append bad_buy_flagged");
                    flag_errors += 1;
                }
            }
        }
        tracing::info!(
            findings = findings.len(),
            flags_written,
            flag_errors,
            "reconcile pass"
        );
        Ok(ReconcilePass {
            findings,
            flags_written,
            flag_errors,
        })
    }
}

fn finding_json(finding: &ReconcileFinding) -> serde_json::Value {
    serde_json::json!({
        "kind": finding.kind.as_str(),
        "reason": finding.reason,
        "authorization_id": finding.authorization_id,
        "card_id": finding.card_id,
        "approved": finding.approved,
        "final_status": finding.final_status,
    })
}

async fn load_receipts(
    log: &PgEventLog,
    snapshots: &[AuthorizationSnapshot],
) -> Result<HashSet<String>, EventLogError> {
    let ids: Vec<String> = snapshots
        .iter()
        .map(|snap| snap.purchase_id.as_str().to_string())
        .collect();
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let rows = sqlx::query(
        "SELECT DISTINCT purchase_id FROM intent.receipts WHERE purchase_id = ANY($1::text[])",
    )
    .bind(&ids)
    .fetch_all(log.pool())
    .await?;
    let mut receipts = HashSet::new();
    for row in rows {
        receipts.insert(row.try_get::<String, _>("purchase_id")?);
    }
    Ok(receipts)
}

/// Helper so callers can hold the trait object without naming the concrete source.
pub type SharedDecisions = Arc<dyn DecisionSource>;
