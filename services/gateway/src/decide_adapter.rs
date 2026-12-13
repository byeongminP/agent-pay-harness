//! Stand-in for `crates/decide` (chunk A).
//!
//! The policy is the one written on [`core_types::Decide`]. Wave 2 should
//! replace [`LocalDecide`] with that crate and keep this call site.

use core_types::{amount_mismatch_reason, Arm, Decide, DecideInput, Decision, ReasonCode};

#[derive(Debug, Default, Clone, Copy)]
pub struct LocalDecide;

impl Decide for LocalDecide {
    fn decide(&self, input: &DecideInput) -> Decision {
        if input.card_status != core_types::CardStatus::Active {
            return text(ReasonCode::InvalidArgument, "card_not_active");
        }
        if input.prior_approval_exists {
            return code(ReasonCode::Duplicate);
        }
        if let Some(expires_at) = input.mandate_expires_at {
            if input.now >= expires_at {
                return code(ReasonCode::MandateExpired);
            }
        }
        match input.arm {
            Arm::B => decide_arm_b(input),
            Arm::A => decide_arm_a(input),
        }
    }
}

pub fn decide(input: &DecideInput) -> Decision {
    LocalDecide.decide(input)
}

fn decide_arm_b(input: &DecideInput) -> Decision {
    let (Some(total), Some(merchant)) = (
        input.mandate_total_cents,
        input.mandate_merchant_id.as_deref(),
    ) else {
        return text(ReasonCode::NotFound, "mandate_missing");
    };
    if merchant.is_empty() {
        return text(ReasonCode::NotFound, "mandate_missing");
    }
    if input.merchant != merchant {
        return code(ReasonCode::MerchantMismatch);
    }
    if input.amount_cents != total {
        return Decision {
            approved: false,
            reason_code: ReasonCode::AmountMismatch,
            reason: amount_mismatch_reason(input.amount_cents, total),
        };
    }
    approve()
}

fn decide_arm_a(input: &DecideInput) -> Decision {
    let Some(expected) = input.agent_cart_total_cents else {
        return text(ReasonCode::NotFound, "agent_cart_missing");
    };
    if input.amount_cents != expected {
        return Decision {
            approved: false,
            reason_code: ReasonCode::AmountMismatch,
            reason: amount_mismatch_reason(input.amount_cents, expected),
        };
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

fn code(reason: ReasonCode) -> Decision {
    Decision {
        approved: false,
        reason_code: reason,
        reason: reason.as_str().to_string(),
    }
}

fn text(reason_code: ReasonCode, reason: &str) -> Decision {
    Decision {
        approved: false,
        reason_code,
        reason: reason.to_string(),
    }
}
