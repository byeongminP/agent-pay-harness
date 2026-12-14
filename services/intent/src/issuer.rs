//! The issuer that created the card also charges it. Sim clones share one ledger.

use async_trait::async_trait;
use core_types::{
    CreateCardRequest, IssuedCard, Issuer, IssuerError, SensitiveCard,
};
use issuer_sim::{ChargeRequest, SimIssuer, SimIssuerConfig};
use issuer_stripe::{IssuerConfig, StripeIssuer, TestAuthorization};

use crate::cards::IssuerKind;

#[derive(Clone)]
pub enum LiveIssuer {
    Sim(SimIssuer),
    Stripe(StripeIssuer),
}

impl LiveIssuer {
    pub fn from_env() -> Result<Self, String> {
        let kind = std::env::var("ISSUER").unwrap_or_else(|_| "sim".into());
        match kind.trim() {
            "" | "sim" => {
                let config = SimIssuerConfig::from_env().map_err(|err| err.to_string())?;
                let issuer = SimIssuer::new(config).map_err(|err| err.to_string())?;
                Ok(Self::Sim(issuer))
            }
            "stripe" => {
                let api_key = std::env::var("STRIPE_API_KEY")
                    .map_err(|_| "STRIPE_API_KEY is required when ISSUER=stripe".to_string())?;
                let config = IssuerConfig {
                    api_key,
                    webhook_secret: non_empty("STRIPE_WEBHOOK_SECRET"),
                    api_base: std::env::var("STRIPE_API_BASE")
                        .unwrap_or_else(|_| issuer_stripe::DEFAULT_API_BASE.to_string()),
                    cardholder_id: non_empty("STRIPE_CARDHOLDER_ID"),
                };
                let issuer = StripeIssuer::new(config).map_err(|err| err.to_string())?;
                Ok(Self::Stripe(issuer))
            }
            other => Err(format!("ISSUER must be sim or stripe, got {other}")),
        }
    }

    pub fn kind(&self) -> IssuerKind {
        match self {
            Self::Sim(_) => IssuerKind::Sim,
            Self::Stripe(_) => IssuerKind::Stripe,
        }
    }

    pub async fn authorize(
        &self,
        card_id: &str,
        request: ChargeRequest,
    ) -> Result<ChargeReply, IssuerError> {
        match self {
            Self::Sim(sim) => {
                let outcome = sim.charge(request).await?;
                Ok(ChargeReply {
                    approved: outcome.approved,
                    authorization_id: outcome.authorization_id,
                    reason: outcome.reason,
                    card_id: outcome.card_id,
                })
            }
            Self::Stripe(stripe) => {
                let auth: TestAuthorization = stripe
                    .create_test_authorization(
                        card_id,
                        request.amount_cents,
                        request.currency.as_str(),
                        request.merchant_id.as_str(),
                        &request.idempotency_key,
                    )
                    .await?;
                Ok(ChargeReply {
                    approved: auth.approved,
                    authorization_id: auth.authorization_id,
                    reason: if auth.approved {
                        "ok".to_string()
                    } else {
                        "declined".to_string()
                    },
                    card_id: auth.card_id,
                })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChargeReply {
    pub approved: bool,
    pub authorization_id: String,
    pub reason: String,
    pub card_id: String,
}

#[async_trait]
impl Issuer for LiveIssuer {
    async fn create_card(&self, request: CreateCardRequest) -> Result<IssuedCard, IssuerError> {
        match self {
            Self::Sim(issuer) => issuer.create_card(request).await,
            Self::Stripe(issuer) => issuer.create_card(request).await,
        }
    }

    async fn cancel_card(&self, card_id: &str) -> Result<(), IssuerError> {
        match self {
            Self::Sim(issuer) => issuer.cancel_card(card_id).await,
            Self::Stripe(issuer) => issuer.cancel_card(card_id).await,
        }
    }

    async fn reveal_card(&self, card_id: &str) -> Result<SensitiveCard, IssuerError> {
        match self {
            Self::Sim(issuer) => issuer.reveal_card(card_id).await,
            Self::Stripe(issuer) => issuer.reveal_card(card_id).await,
        }
    }
}

fn non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}
