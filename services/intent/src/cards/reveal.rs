use core_types::{CardStatus, Issuer, PurchaseId, PurchaseState, SensitiveCard};
use std::fmt;

use super::broker::CardBroker;
use super::error::{map_issuer, CardError};
use super::model::{CardRecord, Snapshot};

/// PAN and CVC for one checkout. `Debug` redacts both.
///
/// The only way to read the digits is [`RevealedCard::into_proto`]. Do not log
/// that proto: its `Debug` prints the PAN and CVC.
pub struct RevealedCard {
    purchase_id: PurchaseId,
    card_id: String,
    pan: String,
    exp_month: u32,
    exp_year: u32,
    cvc: String,
    last4: String,
}

impl RevealedCard {
    pub fn card_id(&self) -> &str {
        &self.card_id
    }

    /// Builds the gRPC response. Do not log, trace, or store the result.
    pub fn into_proto(self) -> rpc::v1::GetCardResponse {
        rpc::v1::GetCardResponse {
            purchase_id: self.purchase_id.as_str().to_owned(),
            card_id: self.card_id,
            pan: self.pan,
            exp_month: self.exp_month,
            exp_year: self.exp_year,
            cvc: self.cvc,
            last4: self.last4,
        }
    }
}

impl fmt::Debug for RevealedCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RevealedCard")
            .field("purchase_id", &self.purchase_id.as_str())
            .field("card_id", &self.card_id)
            .field("pan", &"[redacted]")
            .field("cvc", &"[redacted]")
            .field("last4", &self.last4)
            .field("exp_month", &self.exp_month)
            .field("exp_year", &self.exp_year)
            .finish()
    }
}

impl<I: Issuer> CardBroker<I> {
    /// Return the PAN and CVC only after `card_issued`, while the card is active
    /// and the purchase is `card_issued`, `checking_out`, or `retrying`.
    ///
    /// The digits come from `Issuer::reveal_card` and are checked against the
    /// stored `card_id` and `last4`. They are not written to Postgres, events,
    /// errors, or traces. A second read after reveal drops them if cancel won
    /// the race.
    pub async fn get_card(&self, purchase_id: &PurchaseId) -> Result<RevealedCard, CardError> {
        match self.reveal_inner(purchase_id).await {
            Ok(card) => {
                tracing::info!(
                    purchase_id = %purchase_id,
                    card_id = card.card_id(),
                    "card revealed"
                );
                Ok(card)
            }
            Err(err) => {
                if matches!(
                    err,
                    CardError::NotIssued | CardError::NotRevealable | CardError::NotFound
                ) {
                    tracing::info!(purchase_id = %purchase_id, error = %err, "get_card refused");
                } else {
                    tracing::warn!(purchase_id = %purchase_id, error = %err, "get_card failed");
                }
                Err(err)
            }
        }
    }

    async fn reveal_inner(&self, purchase_id: &PurchaseId) -> Result<RevealedCard, CardError> {
        let snap = self.read_snapshot(purchase_id).await?;
        let (card_id, last4) = {
            let card = revealable(&snap)?;
            if card.issuer != self.kind() {
                return Err(CardError::Inconsistent);
            }
            (card.card_id.clone(), card.last4.clone())
        };
        let sensitive = match self.issuer().reveal_card(&card_id).await {
            Ok(sensitive) => sensitive,
            Err(err) => {
                // Sim (and any in-process issuer) forgets cards on restart.
                // Replaying create_card with `card:{purchase_id}` restores the
                // same card (QUESTIONS Q219) so checkout can continue.
                tracing::info!(
                    purchase_id = %purchase_id,
                    card_id = %card_id,
                    error = %map_issuer(err),
                    "reveal missed; rehydrating issuer from durable card row"
                );
                self.rehydrate_issuer(purchase_id, &card_id).await?;
                self.issuer()
                    .reveal_card(&card_id)
                    .await
                    .map_err(map_issuer)?
            }
        };
        if !secrets_usable(&sensitive, &card_id, &last4) {
            drop(sensitive);
            return Err(CardError::IssuerMismatch);
        }
        let again = self.read_snapshot(purchase_id).await?;
        let still = revealable(&again).map(|card| card.card_id.clone());
        if still.ok().as_deref() != Some(card_id.as_str()) {
            drop(sensitive);
            return Err(CardError::NotRevealable);
        }
        Ok(RevealedCard {
            purchase_id: purchase_id.clone(),
            card_id: sensitive.card_id,
            pan: sensitive.pan,
            exp_month: sensitive.exp_month,
            exp_year: sensitive.exp_year,
            cvc: sensitive.cvc,
            last4,
        })
    }
}

fn revealable(snap: &Snapshot) -> Result<&CardRecord, CardError> {
    let Some(card) = snap.card.as_ref() else {
        return Err(CardError::NotIssued);
    };
    if !snap.card_issued {
        return Err(CardError::NotIssued);
    }
    if card.status != CardStatus::Active {
        return Err(CardError::NotRevealable);
    }
    if !matches!(
        snap.state,
        PurchaseState::CardIssued | PurchaseState::CheckingOut | PurchaseState::Retrying
    ) {
        return Err(CardError::NotRevealable);
    }
    Ok(card)
}

fn secrets_usable(card: &SensitiveCard, card_id: &str, last4: &str) -> bool {
    card.card_id == card_id
        && pan_matches(&card.pan, last4)
        && cvc_ok(&card.cvc)
        && (1..=12).contains(&card.exp_month)
        && (2000..=2100).contains(&card.exp_year)
}

fn pan_matches(pan: &str, last4: &str) -> bool {
    let bytes = pan.as_bytes();
    (12..=19).contains(&bytes.len())
        && bytes.iter().all(|byte| byte.is_ascii_digit())
        && last4.len() == 4
        && pan.ends_with(last4)
}

fn cvc_ok(cvc: &str) -> bool {
    let len = cvc.len();
    (len == 3 || len == 4) && cvc.bytes().all(|byte| byte.is_ascii_digit())
}
