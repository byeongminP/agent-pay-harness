use core_types::{
    card_idempotency_key, spending_limit_cents, CardStatus, CreateCardRequest, Currency, EventType,
    IssuedCard, Issuer, MerchantId, OpaqueId, PurchaseId, PurchaseState,
};
use faults::{hit, FaultPoint};

use super::broker::CardBroker;
use super::db;
use super::error::{map_issuer, CardError};
use super::model::{CardRecord, Snapshot};

/// Result of [`CardBroker::issue`]. The record has no PAN or CVC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueOutcome {
    Issued(CardRecord),
    AlreadyIssued(CardRecord),
}

enum Plan {
    Already {
        record: CardRecord,
        repair_state: bool,
    },
    /// `card_issued` is durable and the row is missing. Replay `create_card`.
    Recover {
        expected_card_id: Option<String>,
    },
    Create(CreateCardRequest),
}

impl<I: Issuer> CardBroker<I> {
    /// Issue the card for a purchase that already has `lock_confirmed` and
    /// `card_requested` and is in `issuing_card`.
    ///
    /// The issuer call uses `card:{purchase_id}`. On success the card row,
    /// `card_issued`, and the move to `card_issued` commit in one transaction,
    /// and only then does this hit `after:card_issued`. A replay of a finished
    /// issue does not call the issuer and does not hit that fault.
    ///
    /// `issuer:create_card` is hit inside `create_card`. This method does not
    /// hit it again. Arm A is not issued until `agent_cart_total_cents` is set.
    pub async fn issue(&self, purchase_id: &PurchaseId) -> Result<IssueOutcome, CardError> {
        match self.issue_inner(purchase_id).await {
            Ok(outcome) => Ok(outcome),
            Err(err) => {
                tracing::warn!(
                    purchase_id = %purchase_id,
                    error = %err,
                    retryable = err.is_retryable(),
                    "card issue did not complete"
                );
                Err(err)
            }
        }
    }

    /// Replay `create_card` with `card:{purchase_id}` so an in-process issuer
    /// that forgot the card after a crash can serve reveal/charge again.
    pub(crate) async fn rehydrate_issuer(
        &self,
        purchase_id: &PurchaseId,
        expected_card_id: &str,
    ) -> Result<(), CardError> {
        let snap = self.read_snapshot(purchase_id).await?;
        let request = build_request(purchase_id, &snap)?;
        let issued = self
            .issuer()
            .create_card(request.clone())
            .await
            .map_err(map_issuer)?;
        screen_issued(&request, &issued, Some(expected_card_id))?;
        Ok(())
    }

    async fn issue_inner(&self, purchase_id: &PurchaseId) -> Result<IssueOutcome, CardError> {
        let snap = self.read_snapshot(purchase_id).await?;
        match plan(&snap, purchase_id, self.kind())? {
            Plan::Already {
                record,
                repair_state,
            } => {
                if repair_state {
                    self.repair_issued_state(purchase_id).await?;
                }
                Ok(IssueOutcome::AlreadyIssued(record))
            }
            Plan::Recover { expected_card_id } => {
                self.create_and_store(purchase_id, None, expected_card_id)
                    .await
            }
            Plan::Create(request) => {
                hit(FaultPoint::AfterCardRequested)
                    .await
                    .map_err(|_| CardError::Dropped)?;
                self.create_and_store(purchase_id, Some(request), None)
                    .await
            }
        }
    }

    async fn create_and_store(
        &self,
        purchase_id: &PurchaseId,
        request: Option<CreateCardRequest>,
        expected_card_id: Option<String>,
    ) -> Result<IssueOutcome, CardError> {
        let request = match request {
            Some(request) => request,
            None => {
                let snap = self.read_snapshot(purchase_id).await?;
                build_request(purchase_id, &snap)?
            }
        };
        tracing::info!(
            purchase_id = %purchase_id,
            spending_limit_cents = request.spending_limit_cents,
            merchant_lock = %request.merchant_lock,
            issuer = %self.kind(),
            "creating card"
        );
        let issued = self
            .issuer()
            .create_card(request.clone())
            .await
            .map_err(map_issuer)?;
        if let Err(err) = screen_issued(&request, &issued, expected_card_id.as_deref()) {
            if expected_card_id.is_none() {
                self.discard_unstored(&issued.card_id).await;
            }
            return Err(err);
        }
        let record = record_from_issued(&issued, self.kind());
        match self.persist_issued(purchase_id, &record).await {
            Ok(stored) => {
                if stored.wrote_event {
                    hit(FaultPoint::AfterCardIssued)
                        .await
                        .map_err(|_| CardError::Dropped)?;
                }
                tracing::info!(
                    purchase_id = %purchase_id,
                    card_id = %stored.record.card_id,
                    last4 = %stored.record.last4,
                    spending_limit_cents = stored.record.spending_limit_cents,
                    fresh = stored.fresh,
                    "card issued"
                );
                if stored.fresh {
                    Ok(IssueOutcome::Issued(stored.record))
                } else {
                    Ok(IssueOutcome::AlreadyIssued(stored.record))
                }
            }
            Err(err) if err.discard_unstored => {
                self.discard_unstored(&issued.card_id).await;
                Err(err.error)
            }
            Err(err) => Err(err.error),
        }
    }

    async fn discard_unstored(&self, card_id: &str) {
        if card_id.is_empty() {
            return;
        }
        if let Err(err) = self.issuer().cancel_card(card_id).await {
            let mapped = map_issuer(err);
            tracing::warn!(
                card_id,
                error = %mapped,
                "failed to cancel an issuer card that was not stored"
            );
        }
    }

    async fn repair_issued_state(&self, purchase_id: &PurchaseId) -> Result<(), CardError> {
        let mut client = self.db().lock().await;
        let tx = client.transaction().await.map_err(CardError::from_db)?;
        let snap = db::load(&tx, purchase_id).await?;
        if snap.state == PurchaseState::IssuingCard && snap.card.is_some() && snap.card_issued {
            let n = db::cas_state(
                &tx,
                purchase_id,
                PurchaseState::IssuingCard,
                PurchaseState::CardIssued,
            )
            .await?;
            if n == 0 {
                let _ = tx.rollback().await;
                return Err(CardError::Inconsistent);
            }
        }
        tx.commit().await.map_err(CardError::from_db)?;
        Ok(())
    }

    async fn persist_issued(
        &self,
        purchase_id: &PurchaseId,
        record: &CardRecord,
    ) -> Result<Stored, PersistFail> {
        let mut client = self.db().lock().await;
        let tx = match client.transaction().await {
            Ok(tx) => tx,
            Err(err) => {
                return Err(PersistFail {
                    error: CardError::from_db(err),
                    discard_unstored: false,
                });
            }
        };
        let result = persist_in_tx(&tx, purchase_id, record).await;
        match result {
            Ok(stored) => {
                if let Err(err) = tx.commit().await {
                    return Err(PersistFail {
                        error: CardError::from_db(err),
                        discard_unstored: false,
                    });
                }
                Ok(stored)
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }
}

struct Stored {
    record: CardRecord,
    wrote_event: bool,
    fresh: bool,
}

struct PersistFail {
    error: CardError,
    discard_unstored: bool,
}

fn plan(
    snap: &Snapshot,
    purchase_id: &PurchaseId,
    kind: super::model::IssuerKind,
) -> Result<Plan, CardError> {
    if snap.card_issued {
        if let Some(record) = snap.card.clone() {
            if record.issuer != kind {
                return Err(CardError::Inconsistent);
            }
            if record.status == CardStatus::Canceled && snap.state == PurchaseState::IssuingCard {
                return Err(CardError::Inconsistent);
            }
            let repair_state =
                snap.state == PurchaseState::IssuingCard && record.status == CardStatus::Active;
            return Ok(Plan::Already {
                record,
                repair_state,
            });
        }
        if !issued_or_later(snap.state) && snap.state != PurchaseState::IssuingCard {
            return Err(CardError::Inconsistent);
        }
        return Ok(Plan::Recover {
            expected_card_id: snap.issued_card_id.clone(),
        });
    }

    if snap.card.is_some() {
        return Err(CardError::Inconsistent);
    }
    if snap.state != PurchaseState::IssuingCard {
        return Err(CardError::WrongState {
            action: "issue",
            state: snap.state,
        });
    }
    if !snap.lock_confirmed {
        return Err(CardError::LockNotConfirmed);
    }
    if !snap.card_requested {
        return Err(CardError::NotRequested);
    }
    let mandate = snap.mandate.as_ref().ok_or(CardError::MandateMissing)?;
    if mandate.expired {
        return Err(CardError::MandateExpired);
    }
    if !mandate.currency_usd {
        return Err(CardError::Currency);
    }
    Ok(Plan::Create(build_request(purchase_id, snap)?))
}

fn issued_or_later(state: PurchaseState) -> bool {
    matches!(
        state,
        PurchaseState::CardIssued
            | PurchaseState::CheckingOut
            | PurchaseState::Retrying
            | PurchaseState::AwaitingReceipt
            | PurchaseState::CancelingCard
            | PurchaseState::Confirmed
            | PurchaseState::BadBuy
            | PurchaseState::Expired
            | PurchaseState::AgentFailed
    )
}

fn build_request(
    purchase_id: &PurchaseId,
    snap: &Snapshot,
) -> Result<CreateCardRequest, CardError> {
    let mandate = snap.mandate.as_ref().ok_or(CardError::MandateMissing)?;
    let name = snap.display_name.trim();
    if name.is_empty() {
        return Err(CardError::Cardholder);
    }
    let agent = match snap.arm {
        core_types::Arm::A => snap
            .agent_cart_total_cents
            .ok_or(CardError::AgentCartUnknown)?,
        core_types::Arm::B => snap.agent_cart_total_cents.unwrap_or(0),
    };
    if agent < 0 || mandate.total_cents < 0 {
        return Err(CardError::Limit);
    }
    let limit = spending_limit_cents(snap.arm, mandate.total_cents, agent);
    if limit < 0 {
        return Err(CardError::Limit);
    }
    let request = CreateCardRequest {
        purchase_id: purchase_id.clone(),
        idempotency_key: card_idempotency_key(purchase_id),
        spending_limit_cents: limit,
        currency: Currency::parse("usd").map_err(|_| CardError::Currency)?,
        merchant_lock: mandate.merchant_id.clone(),
        cardholder_name: name.to_string(),
    };
    request.validate().map_err(|_| CardError::Limit)?;
    Ok(request)
}

fn screen_issued(
    request: &CreateCardRequest,
    issued: &IssuedCard,
    expected_card_id: Option<&str>,
) -> Result<(), CardError> {
    if issued.status != CardStatus::Active {
        return Err(CardError::IssuerMismatch);
    }
    if !db::last4_ok(&issued.last4) {
        return Err(CardError::IssuerMismatch);
    }
    if OpaqueId::parse(&issued.card_id).is_err() {
        return Err(CardError::IssuerMismatch);
    }
    if let Some(expected) = expected_card_id {
        if expected != issued.card_id {
            return Err(CardError::IssuerMismatch);
        }
    }
    if issued.spending_limit_cents != request.spending_limit_cents {
        return Err(CardError::IssuerMismatch);
    }
    if issued.merchant_lock != request.merchant_lock {
        return Err(CardError::IssuerMismatch);
    }
    let _ = MerchantId::parse(request.merchant_lock.as_str()).map_err(|_| CardError::Merchant)?;
    Ok(())
}

fn record_from_issued(issued: &IssuedCard, kind: super::model::IssuerKind) -> CardRecord {
    CardRecord {
        card_id: issued.card_id.clone(),
        last4: issued.last4.clone(),
        spending_limit_cents: issued.spending_limit_cents,
        merchant_lock: issued.merchant_lock.as_str().to_string(),
        status: issued.status,
        issuer: kind,
    }
}

async fn persist_in_tx(
    tx: &tokio_postgres::Transaction<'_>,
    purchase_id: &PurchaseId,
    record: &CardRecord,
) -> Result<Stored, PersistFail> {
    let snap = db::load(tx, purchase_id)
        .await
        .map_err(|error| PersistFail {
            error,
            discard_unstored: false,
        })?;
    if let Some(existing) = snap.card.clone() {
        if !same_card(&existing, record) {
            return Err(PersistFail {
                error: CardError::Conflict,
                discard_unstored: false,
            });
        }
        let wrote_event = ensure_issued_event(tx, purchase_id, snap.attempt_no, &existing)
            .await
            .map_err(|error| PersistFail {
                error,
                discard_unstored: false,
            })?;
        ensure_state(tx, purchase_id, snap.state)
            .await
            .map_err(|error| PersistFail {
                error,
                discard_unstored: false,
            })?;
        return Ok(Stored {
            record: existing,
            wrote_event,
            fresh: false,
        });
    }

    let can_store = snap.state == PurchaseState::IssuingCard
        || snap.state == PurchaseState::CardIssued
        || snap.card_issued;
    if !can_store {
        let expired = snap.mandate.as_ref().is_some_and(|mandate| mandate.expired);
        return Err(PersistFail {
            error: if expired {
                CardError::MandateExpired
            } else {
                CardError::WrongState {
                    action: "issue",
                    state: snap.state,
                }
            },
            discard_unstored: true,
        });
    }
    if snap.state == PurchaseState::IssuingCard
        && !snap.card_issued
        && snap.mandate.as_ref().is_some_and(|mandate| mandate.expired)
    {
        return Err(PersistFail {
            error: CardError::MandateExpired,
            discard_unstored: true,
        });
    }

    let inserted = db::insert_card(tx, purchase_id, record)
        .await
        .map_err(|error| PersistFail {
            error,
            discard_unstored: false,
        })?;
    if !inserted {
        let again = db::load(tx, purchase_id)
            .await
            .map_err(|error| PersistFail {
                error,
                discard_unstored: false,
            })?;
        let Some(existing) = again.card else {
            return Err(PersistFail {
                error: CardError::Inconsistent,
                discard_unstored: false,
            });
        };
        if !same_card(&existing, record) {
            return Err(PersistFail {
                error: CardError::Conflict,
                discard_unstored: false,
            });
        }
    }
    let wrote_event = ensure_issued_event(tx, purchase_id, snap.attempt_no, record)
        .await
        .map_err(|error| PersistFail {
            error,
            discard_unstored: false,
        })?;
    ensure_state(tx, purchase_id, snap.state)
        .await
        .map_err(|error| PersistFail {
            error,
            discard_unstored: false,
        })?;
    Ok(Stored {
        record: record.clone(),
        wrote_event,
        fresh: inserted || wrote_event,
    })
}

fn same_card(existing: &CardRecord, record: &CardRecord) -> bool {
    existing.card_id == record.card_id
        && existing.last4 == record.last4
        && existing.spending_limit_cents == record.spending_limit_cents
        && existing.merchant_lock == record.merchant_lock
        && existing.status == record.status
        && existing.issuer == record.issuer
}

async fn ensure_issued_event(
    tx: &tokio_postgres::Transaction<'_>,
    purchase_id: &PurchaseId,
    attempt_no: u32,
    record: &CardRecord,
) -> Result<bool, CardError> {
    let payload = db::issued_payload(record)?;
    db::append_once(tx, purchase_id, attempt_no, EventType::CardIssued, payload).await
}

async fn ensure_state(
    tx: &tokio_postgres::Transaction<'_>,
    purchase_id: &PurchaseId,
    state: PurchaseState,
) -> Result<(), CardError> {
    if state == PurchaseState::IssuingCard {
        let n = db::cas_state(
            tx,
            purchase_id,
            PurchaseState::IssuingCard,
            PurchaseState::CardIssued,
        )
        .await?;
        if n == 0 {
            return Err(CardError::Inconsistent);
        }
        return Ok(());
    }
    if issued_or_later(state) {
        return Ok(());
    }
    Err(CardError::WrongState {
        action: "issue",
        state,
    })
}
