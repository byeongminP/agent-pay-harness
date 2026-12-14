use core_types::{CardStatus, MerchantId, PurchaseState};

/// Which issuer implementation created the card. Stored in `intent.cards.issuer`.
///
/// The process is constructed with one kind and does not switch mid-purchase.
/// `purchases.simulated` is not consulted: a simulated load run may still use Stripe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssuerKind {
    Stripe,
    Sim,
}

impl IssuerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stripe => "stripe",
            Self::Sim => "sim",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "stripe" => Some(Self::Stripe),
            "sim" => Some(Self::Sim),
            _ => None,
        }
    }
}

impl std::fmt::Display for IssuerKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Stored card. No PAN, CVC, or expiry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardRecord {
    pub card_id: String,
    pub last4: String,
    pub spending_limit_cents: i64,
    pub merchant_lock: String,
    pub status: CardStatus,
    pub issuer: IssuerKind,
}

#[derive(Clone)]
pub(crate) struct MandateSnap {
    pub total_cents: i64,
    pub merchant_id: MerchantId,
    pub expired: bool,
    pub currency_usd: bool,
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub state: PurchaseState,
    pub arm: core_types::Arm,
    pub attempt_no: u32,
    pub agent_cart_total_cents: Option<i64>,
    pub display_name: String,
    pub mandate: Option<MandateSnap>,
    pub card: Option<CardRecord>,
    pub lock_confirmed: bool,
    pub card_requested: bool,
    pub card_issued: bool,
    pub card_canceled: bool,
    /// `card_id` from the `card_issued` payload, when that event exists.
    pub issued_card_id: Option<String>,
}
