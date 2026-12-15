//! Durability sweep: claim with leases, resume, then issue/cancel cards.
//!
//! Runs at startup and on an interval, then reconciles. The sweep and the live
//! worker exclude each other with the lease. Timing: interval 10s, lease TTL 45s, renew 15s.

use std::sync::Arc;

use async_trait::async_trait;
use eventlog::{
    ClaimedPurchase, DecisionSource, EventLogError, PgEventLog, PurchaseDriver, SweepLoop,
};

use crate::cards::CardBroker;
use crate::issuer::LiveIssuer;
use crate::purchase::PurchaseService;

struct IntentDriver {
    purchases: PurchaseService,
    cards: CardBroker<LiveIssuer>,
}

#[async_trait]
impl PurchaseDriver for IntentDriver {
    async fn resume(&self, claimed: &ClaimedPurchase) -> Result<(), EventLogError> {
        if claimed.lease_lost.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        match self.purchases.resume(&claimed.purchase_id).await {
            Ok(_) => {}
            Err(crate::purchase::PurchaseError::Reason(core_types::ReasonCode::LeaseHeld)) => {
                return Ok(());
            }
            Err(err) => {
                tracing::warn!(
                    purchase_id = %claimed.purchase_id,
                    error = %err,
                    "sweep resume failed"
                );
                return Ok(());
            }
        }
        if claimed.lease_lost.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        let _ = crate::drive::advance_cards(&self.purchases, &self.cards, &claimed.purchase_id).await;
        Ok(())
    }
}

/// Background sweep at `SWEEP_INTERVAL` (10s). Owner is distinct from the live
/// drive worker so leases exclude concurrent progress.
pub async fn run(
    log: PgEventLog,
    owner: String,
    purchases: PurchaseService,
    cards: CardBroker<LiveIssuer>,
    decisions: Arc<dyn DecisionSource>,
) {
    let driver = Arc::new(IntentDriver { purchases, cards });
    let sweep = match SweepLoop::new(log, owner, driver, decisions) {
        Ok(sweep) => sweep,
        Err(err) => {
            tracing::error!(error = %err, "sweep loop failed to start");
            return;
        }
    };
    let (_tx, rx) = tokio::sync::watch::channel(false);
    tracing::info!(owner = %sweep.owner(), "intent sweep started");
    sweep.run(rx).await;
}
