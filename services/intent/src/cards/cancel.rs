use core_types::{CardStatus, EventType, Issuer, IssuerError, PurchaseId, PurchaseState};
use faults::{hit, FaultPoint};

use super::broker::CardBroker;
use super::db;
use super::error::{map_issuer, CardError};

/// Result of [`CardBroker::cancel_on_end`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelOutcome {
    /// The issuer card is canceled and the purchase is in `terminal`.
    Canceled { terminal: PurchaseState },
    /// The card was already canceled and the purchase was already in `terminal`.
    AlreadyCanceled { terminal: PurchaseState },
    /// No card row. The purchase state was not changed.
    NoCard,
}

enum Begun {
    NoCard,
    Done {
        terminal: PurchaseState,
        changed: bool,
    },
    NeedIssuer {
        card_id: String,
        /// Set when the purchase is already terminal. The state is left alone.
        already_terminal: Option<PurchaseState>,
    },
}

impl<I: Issuer> CardBroker<I> {
    /// Cancel the card because the purchase is ending, then move to `terminal`.
    ///
    /// Legal only along `PurchaseState::can_transition` into `canceling_card`
    /// and from there to `terminal`. `checking_out` and `issuing_card` have no
    /// edge into `canceling_card`; this returns [`CardError::WrongState`] and
    /// leaves the card active. No card row is a successful no-op so the purchase state machine can end
    /// an unissued purchase without `card_canceled`.
    ///
    /// The issuer call happens after `canceling_card` is committed. The status
    /// update, `card_canceled` event, and terminal state commit together, and
    /// only then does this hit `after:card_canceled`. A replay does not hit it.
    pub async fn cancel_on_end(
        &self,
        purchase_id: &PurchaseId,
        terminal: PurchaseState,
    ) -> Result<CancelOutcome, CardError> {
        if !terminal.is_terminal() {
            return Err(CardError::BadTerminal);
        }
        match self.cancel_inner(purchase_id, terminal).await {
            Ok(outcome) => Ok(outcome),
            Err(err) => {
                tracing::warn!(
                    purchase_id = %purchase_id,
                    terminal = %terminal,
                    error = %err,
                    retryable = err.is_retryable(),
                    "card cancel did not complete"
                );
                Err(err)
            }
        }
    }

    async fn cancel_inner(
        &self,
        purchase_id: &PurchaseId,
        terminal: PurchaseState,
    ) -> Result<CancelOutcome, CardError> {
        match self.begin_cancel(purchase_id, terminal).await? {
            Begun::NoCard => Ok(CancelOutcome::NoCard),
            Begun::Done { terminal, changed } => {
                if changed {
                    Ok(CancelOutcome::Canceled { terminal })
                } else {
                    Ok(CancelOutcome::AlreadyCanceled { terminal })
                }
            }
            Begun::NeedIssuer {
                card_id,
                already_terminal,
            } => {
                self.cancel_at_issuer(&card_id).await?;
                let finished = self
                    .finish_cancel(purchase_id, terminal, &card_id, already_terminal)
                    .await?;
                if finished.wrote_event {
                    hit(FaultPoint::AfterCardCanceled)
                        .await
                        .map_err(|_| CardError::Dropped)?;
                }
                tracing::info!(
                    purchase_id = %purchase_id,
                    card_id = %card_id,
                    terminal = %finished.terminal,
                    "card canceled"
                );
                Ok(CancelOutcome::Canceled {
                    terminal: finished.terminal,
                })
            }
        }
    }

    async fn cancel_at_issuer(&self, card_id: &str) -> Result<(), CardError> {
        match self.issuer().cancel_card(card_id).await {
            Ok(()) => Ok(()),
            Err(IssuerError::Rejected(_)) => {
                // The rejection text is dropped. A still-active card reveals;
                // anything else (unknown after a sim restart, or already
                // canceled) is treated as done so the row can be marked.
                match self.issuer().reveal_card(card_id).await {
                    Ok(sensitive) => {
                        drop(sensitive);
                        Err(CardError::Rejected)
                    }
                    Err(IssuerError::Rejected(_)) => Ok(()),
                    Err(err) => Err(map_issuer(err)),
                }
            }
            Err(err) => Err(map_issuer(err)),
        }
    }

    async fn begin_cancel(
        &self,
        purchase_id: &PurchaseId,
        terminal: PurchaseState,
    ) -> Result<Begun, CardError> {
        let mut client = self.db().lock().await;
        let tx = client.transaction().await.map_err(CardError::from_db)?;
        let result = begin_in_tx(&tx, purchase_id, terminal).await;
        match result {
            Ok(begun) => {
                tx.commit().await.map_err(CardError::from_db)?;
                Ok(begun)
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    async fn finish_cancel(
        &self,
        purchase_id: &PurchaseId,
        terminal: PurchaseState,
        card_id: &str,
        already_terminal: Option<PurchaseState>,
    ) -> Result<Finished, CardError> {
        let mut client = self.db().lock().await;
        let tx = client.transaction().await.map_err(CardError::from_db)?;
        let result = finish_in_tx(&tx, purchase_id, terminal, card_id, already_terminal).await;
        match result {
            Ok(finished) => {
                tx.commit().await.map_err(CardError::from_db)?;
                Ok(finished)
            }
            Err(err) => {
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }
}

struct Finished {
    terminal: PurchaseState,
    wrote_event: bool,
}

async fn begin_in_tx(
    tx: &tokio_postgres::Transaction<'_>,
    purchase_id: &PurchaseId,
    terminal: PurchaseState,
) -> Result<Begun, CardError> {
    let snap = db::load(tx, purchase_id).await?;
    let Some(card) = snap.card.as_ref() else {
        return Ok(Begun::NoCard);
    };
    let settled = card.status == CardStatus::Canceled && snap.card_canceled;
    if settled && snap.state == terminal {
        return Ok(Begun::Done {
            terminal,
            changed: false,
        });
    }
    if settled && snap.state.is_terminal() {
        return Err(CardError::WrongState {
            action: "cancel",
            state: snap.state,
        });
    }
    if settled {
        let changed = advance(tx, purchase_id, snap.state, terminal).await?;
        return Ok(Begun::Done { terminal, changed });
    }
    if snap.state.is_terminal() {
        return Ok(Begun::NeedIssuer {
            card_id: card.card_id.clone(),
            already_terminal: Some(snap.state),
        });
    }
    if snap.state == PurchaseState::CancelingCard {
        return Ok(Begun::NeedIssuer {
            card_id: card.card_id.clone(),
            already_terminal: None,
        });
    }
    if snap.state.can_transition(PurchaseState::CancelingCard)
        && PurchaseState::CancelingCard.can_transition(terminal)
    {
        let n = db::cas_state(tx, purchase_id, snap.state, PurchaseState::CancelingCard).await?;
        if n == 0 {
            return Err(CardError::Inconsistent);
        }
        return Ok(Begun::NeedIssuer {
            card_id: card.card_id.clone(),
            already_terminal: None,
        });
    }
    Err(CardError::WrongState {
        action: "cancel",
        state: snap.state,
    })
}

async fn advance(
    tx: &tokio_postgres::Transaction<'_>,
    purchase_id: &PurchaseId,
    state: PurchaseState,
    terminal: PurchaseState,
) -> Result<bool, CardError> {
    if state == terminal {
        return Ok(false);
    }
    if state == PurchaseState::CancelingCard {
        let n = db::cas_state(tx, purchase_id, PurchaseState::CancelingCard, terminal).await?;
        return if n == 1 {
            Ok(true)
        } else {
            Err(CardError::Inconsistent)
        };
    }
    if state.can_transition(PurchaseState::CancelingCard)
        && PurchaseState::CancelingCard.can_transition(terminal)
    {
        let n = db::cas_state(tx, purchase_id, state, PurchaseState::CancelingCard).await?;
        if n != 1 {
            return Err(CardError::Inconsistent);
        }
        let n = db::cas_state(tx, purchase_id, PurchaseState::CancelingCard, terminal).await?;
        return if n == 1 {
            Ok(true)
        } else {
            Err(CardError::Inconsistent)
        };
    }
    Err(CardError::WrongState {
        action: "cancel",
        state,
    })
}

async fn finish_in_tx(
    tx: &tokio_postgres::Transaction<'_>,
    purchase_id: &PurchaseId,
    terminal: PurchaseState,
    card_id: &str,
    already_terminal: Option<PurchaseState>,
) -> Result<Finished, CardError> {
    let snap = db::load(tx, purchase_id).await?;
    let Some(card) = snap.card.as_ref() else {
        return Err(CardError::Inconsistent);
    };
    if card.card_id != card_id {
        return Err(CardError::Inconsistent);
    }
    if card.status != CardStatus::Canceled {
        db::mark_canceled(tx, purchase_id, card_id).await?;
    }
    let payload = db::canceled_payload(card_id)?;
    let wrote_event = db::append_once(
        tx,
        purchase_id,
        snap.attempt_no,
        EventType::CardCanceled,
        payload,
    )
    .await?;
    let actual = if let Some(existing) = already_terminal {
        if snap.state != existing && snap.state != terminal {
            return Err(CardError::Inconsistent);
        }
        snap.state
    } else if snap.state == terminal {
        terminal
    } else if snap.state == PurchaseState::CancelingCard {
        let n = db::cas_state(tx, purchase_id, PurchaseState::CancelingCard, terminal).await?;
        if n != 1 {
            return Err(CardError::Inconsistent);
        }
        terminal
    } else {
        return Err(CardError::WrongState {
            action: "cancel",
            state: snap.state,
        });
    };
    Ok(Finished {
        terminal: actual,
        wrote_event,
    })
}
