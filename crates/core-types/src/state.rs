/// Purchase states. Snake-case names are the `intent.purchases.state` values.
///
/// Terminal states are `confirmed`, `bad_buy`, `expired`, and `agent_failed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PurchaseState {
    Created,
    AgentRunning,
    AwaitingSignature,
    LockingCart,
    IssuingCard,
    CardIssued,
    CheckingOut,
    Retrying,
    AwaitingReceipt,
    CancelingCard,
    Confirmed,
    BadBuy,
    Expired,
    AgentFailed,
}

impl PurchaseState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::AgentRunning => "agent_running",
            Self::AwaitingSignature => "awaiting_signature",
            Self::LockingCart => "locking_cart",
            Self::IssuingCard => "issuing_card",
            Self::CardIssued => "card_issued",
            Self::CheckingOut => "checking_out",
            Self::Retrying => "retrying",
            Self::AwaitingReceipt => "awaiting_receipt",
            Self::CancelingCard => "canceling_card",
            Self::Confirmed => "confirmed",
            Self::BadBuy => "bad_buy",
            Self::Expired => "expired",
            Self::AgentFailed => "agent_failed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "created" => Self::Created,
            "agent_running" => Self::AgentRunning,
            "awaiting_signature" => Self::AwaitingSignature,
            "locking_cart" => Self::LockingCart,
            "issuing_card" => Self::IssuingCard,
            "card_issued" => Self::CardIssued,
            "checking_out" => Self::CheckingOut,
            "retrying" => Self::Retrying,
            "awaiting_receipt" => Self::AwaitingReceipt,
            "canceling_card" => Self::CancelingCard,
            "confirmed" => Self::Confirmed,
            "bad_buy" => Self::BadBuy,
            "expired" => Self::Expired,
            "agent_failed" => Self::AgentFailed,
            _ => return None,
        })
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Confirmed | Self::BadBuy | Self::Expired | Self::AgentFailed
        )
    }

    pub fn all() -> &'static [PurchaseState] {
        &[
            Self::Created,
            Self::AgentRunning,
            Self::AwaitingSignature,
            Self::LockingCart,
            Self::IssuingCard,
            Self::CardIssued,
            Self::CheckingOut,
            Self::Retrying,
            Self::AwaitingReceipt,
            Self::CancelingCard,
            Self::Confirmed,
            Self::BadBuy,
            Self::Expired,
            Self::AgentFailed,
        ]
    }

    /// Legal edges of the purchase state machine. A replay of the current state is not a transition.
    pub fn can_transition(self, to: Self) -> bool {
        use PurchaseState::*;
        matches!(
            (self, to),
            (Created, AgentRunning)
                | (AgentRunning, AwaitingSignature)
                | (AgentRunning, AgentFailed)
                | (AwaitingSignature, LockingCart)
                | (AwaitingSignature, AgentRunning)
                | (AwaitingSignature, Expired)
                | (AwaitingSignature, AgentFailed)
                | (LockingCart, IssuingCard)
                | (LockingCart, Expired)
                | (LockingCart, AgentFailed)
                | (IssuingCard, CardIssued)
                | (IssuingCard, Expired)
                | (IssuingCard, AgentFailed)
                | (CardIssued, CheckingOut)
                | (CardIssued, CancelingCard)
                | (CheckingOut, AwaitingReceipt)
                | (CheckingOut, Retrying)
                | (CheckingOut, AgentFailed)
                | (Retrying, CheckingOut)
                | (Retrying, CancelingCard)
                | (Retrying, AgentFailed)
                | (AwaitingReceipt, CancelingCard)
                | (CancelingCard, Confirmed)
                | (CancelingCard, BadBuy)
                | (CancelingCard, Expired)
                | (CancelingCard, AgentFailed)
        )
    }
}

impl std::fmt::Display for PurchaseState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Stripe Issuing card statuses. `canceled` is the terminal one this PoC writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CardStatus {
    Active,
    Inactive,
    Canceled,
}

impl CardStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Inactive => "inactive",
            Self::Canceled => "canceled",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "active" => Some(Self::Active),
            "inactive" => Some(Self::Inactive),
            "canceled" => Some(Self::Canceled),
            _ => None,
        }
    }
}
