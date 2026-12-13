use crate::events::{EventType, ScopeKind};
use crate::ids::PurchaseId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdempotencyError {
    Attempt,
    External,
}

impl std::fmt::Display for IdempotencyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Attempt => write!(f, "attempt_no must be >= 1"),
            Self::External => write!(f, "this event requires an external id"),
        }
    }
}

impl std::error::Error for IdempotencyError {}

/// Stripe Idempotency-Key for card create. Same key for the life of the purchase.
pub fn card_idempotency_key(purchase_id: &PurchaseId) -> String {
    format!("card:{}", purchase_id.as_str())
}

/// Store `orders.checkout_key`.
pub fn checkout_key(purchase_id: &PurchaseId, attempt_no: u32) -> String {
    format!("{}:{attempt_no}", purchase_id.as_str())
}

impl EventType {
    /// Deterministic `intent.events.idem_key`.
    ///
    /// `external_id` is the signed cart id for `cart_proposed` and the order id
    /// for receipt events. It is ignored for other events.
    pub fn idem_key(
        self,
        purchase_id: &PurchaseId,
        attempt_no: u32,
        external_id: Option<&str>,
    ) -> Result<String, IdempotencyError> {
        match self.scope_kind() {
            ScopeKind::Once => Ok(format!("{}:{}", purchase_id.as_str(), self.as_str())),
            ScopeKind::PerAttempt => {
                if attempt_no < 1 {
                    return Err(IdempotencyError::Attempt);
                }
                Ok(format!(
                    "{}:{attempt_no}:{}",
                    purchase_id.as_str(),
                    self.as_str()
                ))
            }
            ScopeKind::PerExternalId => {
                let id = external_id
                    .filter(|s| !s.is_empty())
                    .ok_or(IdempotencyError::External)?;
                Ok(format!("{}:{}:{id}", purchase_id.as_str(), self.as_str()))
            }
        }
    }
}
