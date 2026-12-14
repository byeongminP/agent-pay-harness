#![forbid(unsafe_code)]

use core_types::{Arm, PurchaseState};

// Generated tonic clients use tonic::Status in their public signatures.
#[allow(clippy::result_large_err)]
pub mod v1 {
    tonic::include_proto!("harness.v1");
}

pub fn arm_to_i32(arm: Arm) -> i32 {
    match arm {
        Arm::A => v1::Arm::A as i32,
        Arm::B => v1::Arm::B as i32,
    }
}

pub fn arm_from_i32(raw: i32) -> Option<Arm> {
    match v1::Arm::try_from(raw).ok()? {
        v1::Arm::A => Some(Arm::A),
        v1::Arm::B => Some(Arm::B),
        v1::Arm::Unspecified => None,
    }
}

pub fn state_to_i32(state: PurchaseState) -> i32 {
    let proto = match state {
        PurchaseState::Created => v1::PurchaseState::Created,
        PurchaseState::AgentRunning => v1::PurchaseState::AgentRunning,
        PurchaseState::AwaitingSignature => v1::PurchaseState::AwaitingSignature,
        PurchaseState::LockingCart => v1::PurchaseState::LockingCart,
        PurchaseState::IssuingCard => v1::PurchaseState::IssuingCard,
        PurchaseState::CardIssued => v1::PurchaseState::CardIssued,
        PurchaseState::CheckingOut => v1::PurchaseState::CheckingOut,
        PurchaseState::Retrying => v1::PurchaseState::Retrying,
        PurchaseState::AwaitingReceipt => v1::PurchaseState::AwaitingReceipt,
        PurchaseState::CancelingCard => v1::PurchaseState::CancelingCard,
        PurchaseState::Confirmed => v1::PurchaseState::Confirmed,
        PurchaseState::BadBuy => v1::PurchaseState::BadBuy,
        PurchaseState::Expired => v1::PurchaseState::Expired,
        PurchaseState::AgentFailed => v1::PurchaseState::AgentFailed,
    };
    proto as i32
}

pub fn state_from_i32(raw: i32) -> Option<PurchaseState> {
    Some(match v1::PurchaseState::try_from(raw).ok()? {
        v1::PurchaseState::Created => PurchaseState::Created,
        v1::PurchaseState::AgentRunning => PurchaseState::AgentRunning,
        v1::PurchaseState::AwaitingSignature => PurchaseState::AwaitingSignature,
        v1::PurchaseState::LockingCart => PurchaseState::LockingCart,
        v1::PurchaseState::IssuingCard => PurchaseState::IssuingCard,
        v1::PurchaseState::CardIssued => PurchaseState::CardIssued,
        v1::PurchaseState::CheckingOut => PurchaseState::CheckingOut,
        v1::PurchaseState::Retrying => PurchaseState::Retrying,
        v1::PurchaseState::AwaitingReceipt => PurchaseState::AwaitingReceipt,
        v1::PurchaseState::CancelingCard => PurchaseState::CancelingCard,
        v1::PurchaseState::Confirmed => PurchaseState::Confirmed,
        v1::PurchaseState::BadBuy => PurchaseState::BadBuy,
        v1::PurchaseState::Expired => PurchaseState::Expired,
        v1::PurchaseState::AgentFailed => PurchaseState::AgentFailed,
        v1::PurchaseState::Unspecified => return None,
    })
}
