use crate::arm::Arm;
use crate::idempotency::card_idempotency_key;
use crate::ids::{MerchantId, PurchaseId};
use crate::money::Currency;
use crate::state::CardStatus;
use async_trait::async_trait;
use std::fmt;

#[derive(Debug, thiserror::Error)]
pub enum IssuerError {
    #[error("issuer unavailable")]
    Unavailable,
    #[error("issuer rejected: {0}")]
    Rejected(String),
    #[error("issuer timeout")]
    Timeout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateCardRequest {
    pub purchase_id: PurchaseId,
    pub idempotency_key: String,
    pub spending_limit_cents: i64,
    pub currency: Currency,
    pub merchant_lock: MerchantId,
    pub cardholder_name: String,
}

impl CreateCardRequest {
    pub fn validate(&self) -> Result<(), IssuerError> {
        let expected = card_idempotency_key(&self.purchase_id);
        if self.idempotency_key != expected {
            return Err(IssuerError::Rejected(
                "idempotency key must be card:{purchase_id}".into(),
            ));
        }
        if self.spending_limit_cents < 0 || self.cardholder_name.is_empty() {
            return Err(IssuerError::Rejected("invalid card request".into()));
        }
        Ok(())
    }
}

/// Arm B limits the card to the signed total. Arm A limits it to the agent's
/// own cart total, which is what that arm is willing to approve.
pub fn spending_limit_cents(
    arm: Arm,
    mandate_total_cents: i64,
    agent_cart_total_cents: i64,
) -> i64 {
    match arm {
        Arm::A => agent_cart_total_cents,
        Arm::B => mandate_total_cents,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedCard {
    pub card_id: String,
    pub last4: String,
    pub status: CardStatus,
    pub spending_limit_cents: i64,
    pub merchant_lock: MerchantId,
}

/// PAN and CVC. `Debug` redacts both. This type is not `Serialize`.
pub struct SensitiveCard {
    pub card_id: String,
    pub pan: String,
    pub exp_month: u32,
    pub exp_year: u32,
    pub cvc: String,
}

impl fmt::Debug for SensitiveCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SensitiveCard")
            .field("card_id", &self.card_id)
            .field("pan", &"[redacted]")
            .field("cvc", &"[redacted]")
            .field("exp_month", &self.exp_month)
            .field("exp_year", &self.exp_year)
            .finish()
    }
}

/// Stripe Issuing and the simulated issuer. No Stripe client lives in this crate.
/// Webhook parsing stays with the gateway and the Stripe issuer crate.
#[async_trait]
pub trait Issuer: Send + Sync {
    async fn create_card(&self, request: CreateCardRequest) -> Result<IssuedCard, IssuerError>;
    async fn cancel_card(&self, card_id: &str) -> Result<(), IssuerError>;
    async fn reveal_card(&self, card_id: &str) -> Result<SensitiveCard, IssuerError>;
}

/// Placeholders only. Empty values mean Stripe is not configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripeConfig {
    pub api_key: Option<String>,
    pub webhook_secret: Option<String>,
}

impl StripeConfig {
    pub fn from_env() -> Self {
        Self {
            api_key: non_empty("STRIPE_API_KEY"),
            webhook_secret: non_empty("STRIPE_WEBHOOK_SECRET"),
        }
    }

    pub fn stripe_configured(&self) -> bool {
        self.api_key.is_some()
    }
}

fn non_empty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.trim().is_empty())
}
