#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventType {
    PurchaseCreated,
    AgentStarted,
    CartProposed,
    MandateSigned,
    LockConfirmed,
    CardRequested,
    CardIssued,
    CheckoutStarted,
    CheckoutRejected,
    CheckoutCompleted,
    ReceiptPosted,
    ReceiptChecked,
    CardCanceled,
    AttemptBumped,
    Expired,
    AgentFailed,
    BadBuyFlagged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScopeKind {
    Once,
    PerAttempt,
    PerExternalId,
}

impl EventType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PurchaseCreated => "purchase_created",
            Self::AgentStarted => "agent_started",
            Self::CartProposed => "cart_proposed",
            Self::MandateSigned => "mandate_signed",
            Self::LockConfirmed => "lock_confirmed",
            Self::CardRequested => "card_requested",
            Self::CardIssued => "card_issued",
            Self::CheckoutStarted => "checkout_started",
            Self::CheckoutRejected => "checkout_rejected",
            Self::CheckoutCompleted => "checkout_completed",
            Self::ReceiptPosted => "receipt_posted",
            Self::ReceiptChecked => "receipt_checked",
            Self::CardCanceled => "card_canceled",
            Self::AttemptBumped => "attempt_bumped",
            Self::Expired => "expired",
            Self::AgentFailed => "agent_failed",
            Self::BadBuyFlagged => "bad_buy_flagged",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "purchase_created" => Self::PurchaseCreated,
            "agent_started" => Self::AgentStarted,
            "cart_proposed" => Self::CartProposed,
            "mandate_signed" => Self::MandateSigned,
            "lock_confirmed" => Self::LockConfirmed,
            "card_requested" => Self::CardRequested,
            "card_issued" => Self::CardIssued,
            "checkout_started" => Self::CheckoutStarted,
            "checkout_rejected" => Self::CheckoutRejected,
            "checkout_completed" => Self::CheckoutCompleted,
            "receipt_posted" => Self::ReceiptPosted,
            "receipt_checked" => Self::ReceiptChecked,
            "card_canceled" => Self::CardCanceled,
            "attempt_bumped" => Self::AttemptBumped,
            "expired" => Self::Expired,
            "agent_failed" => Self::AgentFailed,
            "bad_buy_flagged" => Self::BadBuyFlagged,
            _ => return None,
        })
    }

    pub fn scope_kind(self) -> ScopeKind {
        match self {
            Self::PurchaseCreated
            | Self::AgentStarted
            | Self::MandateSigned
            | Self::LockConfirmed
            | Self::CardRequested
            | Self::CardIssued
            | Self::CardCanceled
            | Self::Expired
            | Self::AgentFailed
            | Self::BadBuyFlagged => ScopeKind::Once,
            Self::CheckoutStarted
            | Self::CheckoutRejected
            | Self::CheckoutCompleted
            | Self::AttemptBumped => ScopeKind::PerAttempt,
            Self::CartProposed | Self::ReceiptPosted | Self::ReceiptChecked => {
                ScopeKind::PerExternalId
            }
        }
    }
}

impl std::fmt::Display for EventType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
