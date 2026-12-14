//! Move purchases the state machine left mid-flight, and run the reconciler.

use core_types::PurchaseState;
use eventlog::{DecisionSource, PgEventLog, SweepLoop};
use faults::FaultPoint;
use std::sync::Arc;
use std::time::Duration;

use crate::cards::CardBroker;
use crate::issuer::LiveIssuer;
use crate::purchase::PurchaseService;

pub async fn run(
    purchases: PurchaseService,
    cards: CardBroker<LiveIssuer>,
    log: PgEventLog,
    decisions: Arc<dyn DecisionSource>,
) {
    let owner = purchases.config().lease_owner.clone();
    // Reconcile-only sweep: resume stays on the short drive tick so card issue
    // does not wait a full SWEEP_INTERVAL after lock_confirmed.
    let reconcile = match SweepLoop::new(
        log,
        owner,
        Arc::new(eventlog::NopDriver),
        decisions,
    ) {
        Ok(sweep) => Some(sweep),
        Err(err) => {
            tracing::error!(error = %err, "reconciler failed to start");
            None
        }
    };
    let mut last_reconcile = tokio::time::Instant::now() - Duration::from_secs(30);
    loop {
        if let Some(sweep) = reconcile.as_ref() {
            if last_reconcile.elapsed() >= Duration::from_secs(10) {
                if let Err(err) = sweep.reconcile_once().await {
                    tracing::warn!(error = %err, "reconcile pass failed");
                }
                last_reconcile = tokio::time::Instant::now();
            }
        }
        if let Err(err) = tick(&purchases, &cards).await {
            tracing::warn!(error = %err, "purchase drive failed");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn tick(
    purchases: &PurchaseService,
    cards: &CardBroker<LiveIssuer>,
) -> Result<(), crate::purchase::PurchaseError> {
    let ids = purchases.list_sweep_candidates(50).await?;
    for id in ids {
        if let Err(dropped) = faults::hit(FaultPoint::AfterSweepClaimed).await {
            tracing::warn!(purchase_id = %id, error = %dropped, "sweep claim dropped");
            continue;
        }
        let _ = purchases.resume(&id).await;
        let _ = advance_cards(purchases, cards, &id).await;
    }
    Ok(())
}

async fn advance_cards(
    purchases: &PurchaseService,
    cards: &CardBroker<LiveIssuer>,
    id: &core_types::PurchaseId,
) -> Result<(), crate::purchase::PurchaseError> {
    let row = match purchases.get_purchase(id).await {
        Ok(row) => row,
        Err(err) => {
            tracing::warn!(purchase_id = %id, error = %err, "drive could not read purchase");
            return Ok(());
        }
    };
    let flagged = purchases.bad_buy_flagged(id).await.unwrap_or(false);
    match row.state {
        PurchaseState::IssuingCard => {
            if let Err(err) = cards.issue(id).await {
                if err.is_retryable() {
                    tracing::info!(purchase_id = %id, error = %err, "card issue will retry");
                } else {
                    tracing::warn!(purchase_id = %id, error = %err, "card issue failed");
                }
            }
        }
        PurchaseState::CheckingOut | PurchaseState::AwaitingReceipt | PurchaseState::Retrying
            if flagged =>
        {
            match purchases.begin_cancel_for_flag(id).await {
                Ok(updated) if updated.state == PurchaseState::CancelingCard => {
                    if let Err(err) = cards.cancel_on_end(id, PurchaseState::BadBuy).await {
                        tracing::warn!(purchase_id = %id, error = %err, "flagged cancel will retry");
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(purchase_id = %id, error = %err, "could not begin cancel for flag");
                }
            }
        }
        PurchaseState::CancelingCard => {
            let terminal = if flagged {
                PurchaseState::BadBuy
            } else {
                PurchaseState::Confirmed
            };
            if let Err(err) = cards.cancel_on_end(id, terminal).await {
                tracing::warn!(purchase_id = %id, error = %err, "card cancel will retry");
            }
        }
        _ => {}
    }
    Ok(())
}
