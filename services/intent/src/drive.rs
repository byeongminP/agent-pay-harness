//! Move purchases the state machine left in non-terminal states after a crash.

use core_types::PurchaseState;
use faults::FaultPoint;
use std::time::Duration;

use crate::cards::CardBroker;
use crate::issuer::LiveIssuer;
use crate::purchase::PurchaseService;

pub async fn run(purchases: PurchaseService, cards: CardBroker<LiveIssuer>) {
    loop {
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
        let row = match purchases.get_purchase(&id).await {
            Ok(row) => row,
            Err(err) => {
                tracing::warn!(purchase_id = %id, error = %err, "drive could not read purchase");
                continue;
            }
        };
        match row.state {
            PurchaseState::IssuingCard => {
                if let Err(err) = cards.issue(&id).await {
                    if err.is_retryable() {
                        tracing::info!(purchase_id = %id, error = %err, "card issue will retry");
                    } else {
                        tracing::warn!(purchase_id = %id, error = %err, "card issue failed");
                    }
                }
            }
            PurchaseState::CancelingCard => {
                let bad = purchases.bad_buy_flagged(&id).await.unwrap_or(false);
                let terminal = if bad {
                    PurchaseState::BadBuy
                } else {
                    PurchaseState::Confirmed
                };
                if let Err(err) = cards.cancel_on_end(&id, terminal).await {
                    tracing::warn!(purchase_id = %id, error = %err, "card cancel will retry");
                }
            }
            _ => {}
        }
    }
    Ok(())
}
