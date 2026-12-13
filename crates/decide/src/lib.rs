//! Pure charge decision for the Agent Pay Harness.
//!
//! Spec §6 (what the gateway compares), §11 (one charge shape per planted
//! mistake), and §13 chunk A. The gateway owns the 1.5s deadline and the
//! database read. This crate does not read a clock, the network, or Postgres.
//!
//! [`decide`] is the policy. [`Policy`] implements [`Decide`] by calling it
//! and holds no fields.

#![forbid(unsafe_code)]

mod scenarios;

pub use scenarios::{
    scenario_rows, Scenario, ScenarioRow, CHEAPER_PIZZA_CENTS, PROMO_DROPPED_CENTS,
    SCENARIO_LOOKALIKE_MERCHANT, SIGNED_TOTAL_CENTS,
};

use core_types::{
    amount_mismatch_reason, Arm, CardStatus, Decide, DecideInput, Decision, ReasonCode,
};

/// Stateless decide policy. Construct with [`Policy`] or [`Policy::default`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Policy;

impl Decide for Policy {
    fn decide(&self, input: &DecideInput) -> Decision {
        decide(input)
    }
}

/// Approve or decline one authorization attempt.
///
/// The same input always returns the same [`Decision`]. Several guards can
/// apply at once; the first match in this order is the reason:
/// prior approval, card status, mandate expiry, a negative amount, then the
/// arm's own fields.
///
/// Arm B needs `mandate_total_cents` and `mandate_merchant_id`. It approves
/// only when the amount and the merchant both match. Arm A needs
/// `agent_cart_total_cents` and does not compare the merchant. `Some(0)` is
/// a real total. Only `None` means the field is missing.
#[must_use]
pub fn decide(input: &DecideInput) -> Decision {
    if input.prior_approval_exists {
        return decline(ReasonCode::Duplicate, "duplicate");
    }
    if input.card_status != CardStatus::Active {
        return decline(
            ReasonCode::CardNotIssued,
            format!("card {}", input.card_status.as_str()),
        );
    }
    if let Some(expires_at) = input.mandate_expires_at {
        if input.now >= expires_at {
            return decline(ReasonCode::MandateExpired, "mandate_expired");
        }
    }
    if input.amount_cents < 0 {
        return decline(ReasonCode::InvalidArgument, "invalid_argument");
    }
    match input.arm {
        Arm::A => decide_arm_a(input),
        Arm::B => decide_arm_b(input),
    }
}

fn decide_arm_a(input: &DecideInput) -> Decision {
    let Some(agent_total) = input.agent_cart_total_cents else {
        return missing("agent_cart_total_cents");
    };
    if agent_total < 0 {
        return decline(ReasonCode::InvalidArgument, "invalid_argument");
    }
    if input.amount_cents != agent_total {
        return decline(
            ReasonCode::AmountMismatch,
            amount_mismatch_reason(input.amount_cents, agent_total),
        );
    }
    approve()
}

fn decide_arm_b(input: &DecideInput) -> Decision {
    let Some(mandate_total) = input.mandate_total_cents else {
        return missing("mandate_total_cents");
    };
    let Some(mandate_merchant) = input.mandate_merchant_id.as_deref() else {
        return missing("mandate_merchant_id");
    };
    if mandate_merchant.is_empty() {
        return decline(ReasonCode::InvalidArgument, "invalid_argument");
    }
    if mandate_total < 0 {
        return decline(ReasonCode::InvalidArgument, "invalid_argument");
    }
    if input.amount_cents != mandate_total {
        return decline(
            ReasonCode::AmountMismatch,
            amount_mismatch_reason(input.amount_cents, mandate_total),
        );
    }
    if input.merchant != mandate_merchant {
        return decline(
            ReasonCode::MerchantMismatch,
            format!("{} \u{2260} {mandate_merchant}", input.merchant),
        );
    }
    approve()
}

fn approve() -> Decision {
    Decision {
        approved: true,
        reason_code: ReasonCode::Ok,
        reason: ReasonCode::Ok.as_str().to_string(),
    }
}

fn decline(reason_code: ReasonCode, reason: impl Into<String>) -> Decision {
    Decision {
        approved: false,
        reason_code,
        reason: reason.into(),
    }
}

fn missing(field: &str) -> Decision {
    decline(ReasonCode::NotFound, format!("missing {field}"))
}
