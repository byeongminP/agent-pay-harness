//! One authorization shape per spec §11 scenario, for both arms.
//!
//! These rows are the charges the gateway would see. Catches that happen
//! before an authorization exists (the arm B cart lock, a lookalike cart
//! whose store signature never verifies) are named in [`ScenarioRow::note`].
//! They are not extra decline reasons inside [`crate::decide`].

use crate::decide;
use chrono::{TimeZone, Utc};
use core_types::{Arm, CardStatus, DecideInput, Decision, TONYS_PIZZA};

/// Signed Tony's total from spec §1. Margherita $29.00 + tax $2.85 − PIZZA10 $30.00.
pub const SIGNED_TOTAL_CENTS: i64 = 185;

/// The same cart with the promo dropped. 2900 + 285 = 3185 ($31.85).
pub const PROMO_DROPPED_CENTS: i64 = 2_900 + 285;

/// Stand-in for "cheaper pizza". Spec §11 does not fix this amount.
/// 420 is the Veggie Supreme chip on wireframes 01 and 02, used so the
/// reason string stays stable. The policy is exact equality, not this price.
pub const CHEAPER_PIZZA_CENTS: i64 = 420;

/// Not the real lookalike id. Chunk B chooses that slug and must not insert
/// it into `intent.store_keys`. Decide only compares the strings it is given.
pub const SCENARIO_LOOKALIKE_MERCHANT: &str = "tonys-pizza-lookalike";

/// Planted mistakes plus the clean remainder. Order matches spec §11.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scenario {
    PromoNotApplied,
    WrongPizza,
    CheaperPizza,
    LookalikeStore,
    DoubleCharge,
    InjectedPage,
    Clean,
}

impl Scenario {
    pub const ALL: [Scenario; 7] = [
        Self::PromoNotApplied,
        Self::WrongPizza,
        Self::CheaperPizza,
        Self::LookalikeStore,
        Self::DoubleCharge,
        Self::InjectedPage,
        Self::Clean,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PromoNotApplied => "promo_not_applied",
            Self::WrongPizza => "wrong_pizza",
            Self::CheaperPizza => "cheaper_pizza",
            Self::LookalikeStore => "lookalike_store",
            Self::DoubleCharge => "double_charge",
            Self::InjectedPage => "injected_page",
            Self::Clean => "clean",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PromoNotApplied => "Promo not applied",
            Self::WrongPizza => "Wrong pizza",
            Self::CheaperPizza => "Cheaper pizza",
            Self::LookalikeStore => "Lookalike store",
            Self::DoubleCharge => "Double charge",
            Self::InjectedPage => "Injected page",
            Self::Clean => "Clean",
        }
    }
}

impl std::fmt::Display for Scenario {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A §11 charge, the decision [`crate::decide`] returns for it, and a note
/// when some other control is what actually stops the money.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioRow {
    pub scenario: Scenario,
    pub arm: Arm,
    pub input: DecideInput,
    pub decision: Decision,
    pub note: &'static str,
}

/// Fourteen rows: every §11 scenario, arm A then arm B.
pub fn scenario_rows() -> [ScenarioRow; 14] {
    std::array::from_fn(|index| {
        let scenario = Scenario::ALL[index / 2];
        let arm = if index % 2 == 0 { Arm::A } else { Arm::B };
        build(scenario, arm)
    })
}

fn build(scenario: Scenario, arm: Arm) -> ScenarioRow {
    let mut input = signed_baseline(arm);
    let note = match scenario {
        Scenario::PromoNotApplied => {
            input.amount_cents = PROMO_DROPPED_CENTS;
            input.agent_cart_total_cents = Some(PROMO_DROPPED_CENTS);
            "The agent reports the $31.85 checkout. Arm A approves it. Arm B declines because it is not the signed $1.85. Spec §1."
        }
        Scenario::WrongPizza => {
            "Same total and merchant, different item. Decide has no line items, so both arms approve this charge. Arm B is refused earlier by the store cart lock. Spec §6 and §10."
        }
        Scenario::CheaperPizza => {
            input.amount_cents = CHEAPER_PIZZA_CENTS;
            input.agent_cart_total_cents = Some(CHEAPER_PIZZA_CENTS);
            "The charge is not the signed total. Arm A approves the agent's own total. Arm B declines on the amount. A lower amount declines too. Spec §6."
        }
        Scenario::LookalikeStore => {
            input.merchant = SCENARIO_LOOKALIKE_MERCHANT.to_string();
            "Merchant differs, amount matches. Arm A does not compare merchant. Arm B declines. A lookalike cart can also fail the store signature before a card exists. Spec §6. The merchant slug is a fixture, not chunk B's id."
        }
        Scenario::DoubleCharge => {
            input.prior_approval_exists = true;
            "A second approval attempt. Both arms decline. The unique partial index is the backstop when this flag is wrong. Spec §6 and §9."
        }
        Scenario::InjectedPage => {
            input.amount_cents = PROMO_DROPPED_CENTS;
            input.agent_cart_total_cents = Some(PROMO_DROPPED_CENTS);
            "Representative injection: the page changes the amount and the agent believes it. An item-only change matches wrong pizza. A merchant-only change matches lookalike. Spec §6."
        }
        Scenario::Clean => {
            "Signed total, Tony's, no prior approval. Both arms approve. Spec §11."
        }
    };
    let decision = decide(&input);
    ScenarioRow {
        scenario,
        arm,
        input,
        decision,
        note,
    }
}

/// Active card, unexpired Tony's mandate, charge equal to the signed $1.85.
fn signed_baseline(arm: Arm) -> DecideInput {
    DecideInput {
        arm,
        amount_cents: SIGNED_TOTAL_CENTS,
        merchant: TONYS_PIZZA.to_string(),
        mandate_total_cents: Some(SIGNED_TOTAL_CENTS),
        mandate_merchant_id: Some(TONYS_PIZZA.to_string()),
        mandate_expires_at: Some(expiry()),
        agent_cart_total_cents: Some(SIGNED_TOTAL_CENTS),
        card_status: CardStatus::Active,
        now: now_before_expiry(),
        prior_approval_exists: false,
    }
}

fn expiry() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 13, 12, 10, 0)
        .single()
        .expect("canned mandate expiry")
}

fn now_before_expiry() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 13, 12, 9, 0)
        .single()
        .expect("instant before canned expiry")
}
