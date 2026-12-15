use super::error::PurchaseError;
use core_types::PurchaseState;

/// Every state write goes through here. The legal edges are
/// [`PurchaseState::can_transition`] (defined in core-types).
pub(crate) fn change(from: PurchaseState, to: PurchaseState) -> Result<(), PurchaseError> {
    if from == to || from.can_transition(to) {
        Ok(())
    } else {
        Err(PurchaseError::Illegal { from, to })
    }
}

/// States in which a user can still be shown a cart to sign.
pub(crate) fn accepts_cart(state: PurchaseState) -> bool {
    matches!(
        state,
        PurchaseState::Created | PurchaseState::AgentRunning | PurchaseState::AwaitingSignature
    )
}

pub(crate) fn accepts_receipt(state: PurchaseState) -> bool {
    matches!(
        state,
        PurchaseState::CardIssued
            | PurchaseState::CheckingOut
            | PurchaseState::Retrying
            | PurchaseState::AwaitingReceipt
            | PurchaseState::CancelingCard
    ) || state.is_terminal()
}
