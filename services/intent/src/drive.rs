//! Live worker: claim a lease, resume, then issue/cancel cards.
//!
//! Spec §9: sweep and live worker exclude each other with `lease_owner` /
//! `lease_until`. This loop is the fast path (200ms) for `issuing_card` and
//! `canceling_card` after the live sign path leaves a purchase there.

use core_types::PurchaseState;
use eventlog::{AcquireOutcome, PgEventLog};
use faults::FaultPoint;
use std::time::Duration;

use crate::cards::CardBroker;
use crate::issuer::LiveIssuer;
use crate::purchase::PurchaseService;

pub async fn run(
    log: PgEventLog,
    owner: String,
    purchases: PurchaseService,
    cards: CardBroker<LiveIssuer>,
) {
    loop {
        if let Err(err) = tick(&log, &owner, &purchases, &cards).await {
            tracing::warn!(error = %err, "purchase drive failed");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn tick(
    log: &PgEventLog,
    owner: &str,
    purchases: &PurchaseService,
    cards: &CardBroker<LiveIssuer>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let ids = purchases.list_sweep_candidates(50).await?;
    for id in ids {
        match log.try_acquire(&id, owner).await? {
            AcquireOutcome::Acquired { .. } => {}
            AcquireOutcome::Held { .. }
            | AcquireOutcome::Terminal { .. }
            | AcquireOutcome::NotFound
            | AcquireOutcome::Contended => continue,
        }
        if let Err(dropped) = faults::hit(FaultPoint::AfterSweepClaimed).await {
            tracing::warn!(purchase_id = %id, error = %dropped, "sweep claim dropped");
            let _ = log.release(&id, owner).await;
            continue;
        }
        let keep = match log.keep_lease(id.clone(), owner.to_string()) {
            Ok(keep) => keep,
            Err(err) => {
                tracing::warn!(purchase_id = %id, error = %err, "drive could not keep lease");
                let _ = log.release(&id, owner).await;
                continue;
            }
        };
        match purchases.resume(&id).await {
            Ok(_) => {}
            Err(crate::purchase::PurchaseError::Reason(core_types::ReasonCode::LeaseHeld)) => {
                keep.disarm().await;
                continue;
            }
            Err(err) => {
                tracing::warn!(purchase_id = %id, error = %err, "drive resume failed");
                let _ = keep.release().await;
                continue;
            }
        }
        if keep.is_lost() {
            keep.disarm().await;
            continue;
        }
        let _ = advance_cards(purchases, cards, &id).await;
        let _ = keep.release().await;
    }
    Ok(())
}

pub(crate) async fn advance_cards(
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
