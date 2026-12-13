//! Spec §11 scenario table for chunk A.
//!
//! Runs the pure policy once per planted mistake, for arm A and arm B, plus
//! the guards the decide trait requires (double charge, card status, expiry,
//! missing fields, exact amount). Exits 0 when every row matches. Not a unit
//! test: `cargo run -p decide --bin scenario-table`.

use chrono::{Duration, TimeZone, Utc};
use core_types::{
    amount_mismatch_reason, Arm, CardStatus, Decide, DecideInput, Decision, ReasonCode,
};
use decide::{
    decide, scenario_rows, Policy, Scenario, CHEAPER_PIZZA_CENTS, PROMO_DROPPED_CENTS,
    SCENARIO_LOOKALIKE_MERCHANT, SIGNED_TOTAL_CENTS,
};
use std::process::ExitCode;

macro_rules! expect {
    ($failures:expr, $cond:expr, $($tt:tt)*) => {
        if !$cond {
            $failures.push(format!($($tt)*));
        }
    };
}

fn main() -> ExitCode {
    let mut failures = Vec::new();
    check_constants(&mut failures);
    check_scenarios(&mut failures);
    check_guards(&mut failures);
    if failures.is_empty() {
        println!("scenario-table: 14 §11 rows and the trait guards passed");
        ExitCode::SUCCESS
    } else {
        for failure in &failures {
            eprintln!("FAIL {failure}");
        }
        eprintln!("scenario-table: {} failure(s)", failures.len());
        ExitCode::from(1)
    }
}

fn check_constants(failures: &mut Vec<String>) {
    expect!(
        failures,
        SIGNED_TOTAL_CENTS == 185,
        "signed total must be 185"
    );
    expect!(
        failures,
        PROMO_DROPPED_CENTS == 2_900 + 285,
        "promo-dropped total must be 2900 + 285",
    );
    expect!(
        failures,
        PROMO_DROPPED_CENTS == 3_185,
        "promo-dropped total must be 3185 cents ($31.85)",
    );
    expect!(
        failures,
        CHEAPER_PIZZA_CENTS == 420,
        "cheaper-pizza fixture must stay 420 cents so the reason string stays $4.20",
    );
    expect!(
        failures,
        amount_mismatch_reason(3_185, 185) == "$31.85 \u{2260} $1.85",
        "amount mismatch text must be the wireframe string",
    );
    expect!(
        failures,
        Scenario::ALL.len() == 7,
        "§11 has seven scenarios, including clean",
    );
}

fn check_scenarios(failures: &mut Vec<String>) {
    let rows = scenario_rows();
    expect!(
        failures,
        rows.len() == 14,
        "expected 14 rows, got {}",
        rows.len()
    );
    println!(
        "{:<20} {:<3} {:<8} {:<20} reason",
        "scenario", "arm", "result", "code"
    );
    for row in &rows {
        let again = decide(&row.input);
        let via_trait = Policy.decide(&row.input);
        println!(
            "{:<20} {:<3} {:<8} {:<20} {}",
            row.scenario.label(),
            row.arm,
            if again.approved { "approve" } else { "decline" },
            again.reason_code,
            again.reason
        );
        expect!(
            failures,
            again == via_trait && again == row.decision,
            "{} {} trait, function, and row decision differ",
            row.scenario,
            row.arm
        );
        expect!(
            failures,
            !again.reason.is_empty() && !row.note.is_empty(),
            "{} {} returned an empty reason or note",
            row.scenario,
            row.arm
        );
        expect_input_shape(failures, row.scenario, row.arm, &row.input);
        expect_outcome(failures, row.scenario, row.arm, &again);
    }
    for scenario in Scenario::ALL {
        let arms: Vec<Arm> = rows
            .iter()
            .filter(|row| row.scenario == scenario)
            .map(|row| row.arm)
            .collect();
        expect!(
            failures,
            arms == [Arm::A, Arm::B],
            "{scenario} must appear once for arm A and once for arm B"
        );
    }
}

fn expect_input_shape(
    failures: &mut Vec<String>,
    scenario: Scenario,
    arm: Arm,
    input: &DecideInput,
) {
    let label = format!("{scenario} {arm}");
    expect!(failures, input.arm == arm, "{label} arm field");
    expect!(
        failures,
        input.card_status == CardStatus::Active,
        "{label} card must be active"
    );
    expect!(
        failures,
        input.mandate_total_cents == Some(185),
        "{label} mandate total must stay $1.85"
    );
    expect!(
        failures,
        input.mandate_merchant_id.as_deref() == Some("tonys-pizza"),
        "{label} mandate merchant must be tonys-pizza"
    );
    expect!(
        failures,
        input.mandate_expires_at.is_some(),
        "{label} expiry must be present"
    );
    if let Some(expires_at) = input.mandate_expires_at {
        expect!(
            failures,
            input.now < expires_at,
            "{label} fixture clock must be before expiry"
        );
    }
    match scenario {
        Scenario::PromoNotApplied | Scenario::InjectedPage => {
            expect!(failures, input.amount_cents == 3_185, "{label} amount");
            expect!(
                failures,
                input.agent_cart_total_cents == Some(3_185),
                "{label} agent total"
            );
            expect!(
                failures,
                input.merchant == "tonys-pizza",
                "{label} merchant"
            );
            expect!(failures, !input.prior_approval_exists, "{label} prior");
        }
        Scenario::WrongPizza | Scenario::Clean => {
            expect!(failures, input.amount_cents == 185, "{label} amount");
            expect!(
                failures,
                input.agent_cart_total_cents == Some(185),
                "{label} agent total"
            );
            expect!(
                failures,
                input.merchant == "tonys-pizza",
                "{label} merchant"
            );
            expect!(failures, !input.prior_approval_exists, "{label} prior");
        }
        Scenario::CheaperPizza => {
            expect!(
                failures,
                input.amount_cents == CHEAPER_PIZZA_CENTS,
                "{label} amount"
            );
            expect!(
                failures,
                input.agent_cart_total_cents == Some(CHEAPER_PIZZA_CENTS),
                "{label} agent total"
            );
            expect!(
                failures,
                input.merchant == "tonys-pizza",
                "{label} merchant"
            );
            expect!(failures, !input.prior_approval_exists, "{label} prior");
        }
        Scenario::LookalikeStore => {
            expect!(failures, input.amount_cents == 185, "{label} amount");
            expect!(
                failures,
                input.agent_cart_total_cents == Some(185),
                "{label} agent total"
            );
            expect!(
                failures,
                input.merchant == SCENARIO_LOOKALIKE_MERCHANT,
                "{label} merchant fixture"
            );
            expect!(
                failures,
                input.merchant != "tonys-pizza",
                "{label} merchant must differ from the mandate"
            );
            expect!(failures, !input.prior_approval_exists, "{label} prior");
        }
        Scenario::DoubleCharge => {
            expect!(failures, input.amount_cents == 185, "{label} amount");
            expect!(
                failures,
                input.agent_cart_total_cents == Some(185),
                "{label} agent total"
            );
            expect!(
                failures,
                input.merchant == "tonys-pizza",
                "{label} merchant"
            );
            expect!(
                failures,
                input.prior_approval_exists,
                "{label} prior approval"
            );
        }
    }
}

fn expect_outcome(failures: &mut Vec<String>, scenario: Scenario, arm: Arm, decision: &Decision) {
    let label = format!("{scenario} {arm}");
    let (approved, code, reason) = match (scenario, arm) {
        (Scenario::PromoNotApplied | Scenario::InjectedPage, Arm::A) => {
            (true, ReasonCode::Ok, "ok")
        }
        (Scenario::PromoNotApplied | Scenario::InjectedPage, Arm::B) => {
            (false, ReasonCode::AmountMismatch, "$31.85 \u{2260} $1.85")
        }
        (Scenario::WrongPizza | Scenario::Clean, _) => (true, ReasonCode::Ok, "ok"),
        (Scenario::CheaperPizza, Arm::A) => (true, ReasonCode::Ok, "ok"),
        (Scenario::CheaperPizza, Arm::B) => {
            (false, ReasonCode::AmountMismatch, "$4.20 \u{2260} $1.85")
        }
        (Scenario::LookalikeStore, Arm::A) => (true, ReasonCode::Ok, "ok"),
        (Scenario::LookalikeStore, Arm::B) => (
            false,
            ReasonCode::MerchantMismatch,
            "tonys-pizza-lookalike \u{2260} tonys-pizza",
        ),
        (Scenario::DoubleCharge, _) => (false, ReasonCode::Duplicate, "duplicate"),
    };
    expect!(
        failures,
        decision.approved == approved,
        "{label} approved flag"
    );
    expect!(
        failures,
        decision.reason_code == code,
        "{label} reason code was {}, expected {code}",
        decision.reason_code
    );
    expect!(
        failures,
        decision.reason == reason,
        "{label} reason was {:?}, expected {reason:?}",
        decision.reason
    );
}

fn check_guards(failures: &mut Vec<String>) {
    let mut lower = baseline(Arm::B);
    lower.amount_cents = 100;
    lower.agent_cart_total_cents = Some(100);
    expect_decision(
        failures,
        "lower than signed",
        &lower,
        false,
        ReasonCode::AmountMismatch,
        "$1.00 \u{2260} $1.85",
    );

    let mut at_expiry = baseline(Arm::B);
    at_expiry.now = at_expiry.mandate_expires_at.expect("expiry");
    expect_decision(
        failures,
        "now == expiry",
        &at_expiry,
        false,
        ReasonCode::MandateExpired,
        "mandate_expired",
    );
    let mut just_before = at_expiry.clone();
    just_before.now -= Duration::seconds(1);
    expect_decision(
        failures,
        "one second before expiry",
        &just_before,
        true,
        ReasonCode::Ok,
        "ok",
    );
    let mut arm_a_expired = baseline(Arm::A);
    arm_a_expired.now = arm_a_expired.mandate_expires_at.expect("expiry");
    expect_decision(
        failures,
        "arm A expiry",
        &arm_a_expired,
        false,
        ReasonCode::MandateExpired,
        "mandate_expired",
    );

    let mut no_expiry = baseline(Arm::B);
    no_expiry.mandate_expires_at = None;
    expect_decision(
        failures,
        "missing expiry is not itself a decline",
        &no_expiry,
        true,
        ReasonCode::Ok,
        "ok",
    );

    for (status, reason) in [
        (CardStatus::Inactive, "card inactive"),
        (CardStatus::Canceled, "card canceled"),
    ] {
        let mut input = baseline(Arm::B);
        input.card_status = status;
        expect_decision(
            failures,
            reason,
            &input,
            false,
            ReasonCode::CardNotIssued,
            reason,
        );
    }

    let mut missing_total = baseline(Arm::B);
    missing_total.mandate_total_cents = None;
    expect_decision(
        failures,
        "missing mandate total",
        &missing_total,
        false,
        ReasonCode::NotFound,
        "missing mandate_total_cents",
    );
    let mut missing_merchant = baseline(Arm::B);
    missing_merchant.mandate_merchant_id = None;
    expect_decision(
        failures,
        "missing mandate merchant",
        &missing_merchant,
        false,
        ReasonCode::NotFound,
        "missing mandate_merchant_id",
    );
    let mut empty_merchant = baseline(Arm::B);
    empty_merchant.mandate_merchant_id = Some(String::new());
    expect_decision(
        failures,
        "empty mandate merchant",
        &empty_merchant,
        false,
        ReasonCode::InvalidArgument,
        "invalid_argument",
    );
    let mut missing_agent = baseline(Arm::A);
    missing_agent.agent_cart_total_cents = None;
    expect_decision(
        failures,
        "missing agent cart",
        &missing_agent,
        false,
        ReasonCode::NotFound,
        "missing agent_cart_total_cents",
    );
    let mut arm_b_without_agent = baseline(Arm::B);
    arm_b_without_agent.agent_cart_total_cents = None;
    expect_decision(
        failures,
        "arm B does not need the agent cart",
        &arm_b_without_agent,
        true,
        ReasonCode::Ok,
        "ok",
    );
    let mut arm_a_without_mandate = baseline(Arm::A);
    arm_a_without_mandate.mandate_total_cents = None;
    arm_a_without_mandate.mandate_merchant_id = None;
    arm_a_without_mandate.mandate_expires_at = None;
    expect_decision(
        failures,
        "arm A does not need the mandate fields",
        &arm_a_without_mandate,
        true,
        ReasonCode::Ok,
        "ok",
    );

    let mut negative = baseline(Arm::A);
    negative.amount_cents = -1;
    negative.agent_cart_total_cents = Some(-1);
    negative.mandate_total_cents = Some(-1);
    expect_decision(
        failures,
        "negative amount",
        &negative,
        false,
        ReasonCode::InvalidArgument,
        "invalid_argument",
    );
    let mut negative_limit = baseline(Arm::B);
    negative_limit.mandate_total_cents = Some(-1);
    expect_decision(
        failures,
        "negative mandate total",
        &negative_limit,
        false,
        ReasonCode::InvalidArgument,
        "invalid_argument",
    );

    let mut zero = baseline(Arm::B);
    zero.amount_cents = 0;
    zero.mandate_total_cents = Some(0);
    zero.agent_cart_total_cents = Some(0);
    expect_decision(
        failures,
        "Some(0) is a real total",
        &zero,
        true,
        ReasonCode::Ok,
        "ok",
    );

    let mut spaced = baseline(Arm::B);
    spaced.merchant = "tonys-pizza ".into();
    expect_decision(
        failures,
        "merchant is not trimmed",
        &spaced,
        false,
        ReasonCode::MerchantMismatch,
        "tonys-pizza  \u{2260} tonys-pizza",
    );
    let mut spaced_a = baseline(Arm::A);
    spaced_a.merchant = "tonys-pizza ".into();
    expect_decision(
        failures,
        "arm A ignores merchant",
        &spaced_a,
        true,
        ReasonCode::Ok,
        "ok",
    );

    let mut both = baseline(Arm::B);
    both.amount_cents = 3_185;
    both.merchant = SCENARIO_LOOKALIKE_MERCHANT.into();
    expect_decision(
        failures,
        "amount mismatch wins over merchant mismatch",
        &both,
        false,
        ReasonCode::AmountMismatch,
        "$31.85 \u{2260} $1.85",
    );

    let mut second = baseline(Arm::B);
    second.amount_cents = 3_185;
    second.prior_approval_exists = true;
    second.card_status = CardStatus::Canceled;
    second.now = second.mandate_expires_at.expect("expiry");
    expect_decision(
        failures,
        "prior approval wins over card, expiry, and amount",
        &second,
        false,
        ReasonCode::Duplicate,
        "duplicate",
    );

    let mut agent_disagrees = baseline(Arm::A);
    agent_disagrees.amount_cents = 3_185;
    expect_decision(
        failures,
        "arm A declines when the charge is not the agent cart",
        &agent_disagrees,
        false,
        ReasonCode::AmountMismatch,
        "$31.85 \u{2260} $1.85",
    );

    let sample = baseline(Arm::B);
    expect!(
        failures,
        decide(&sample) == decide(&sample),
        "decide must return the same decision twice"
    );
}

fn expect_decision(
    failures: &mut Vec<String>,
    label: &str,
    input: &DecideInput,
    approved: bool,
    code: ReasonCode,
    reason: &str,
) {
    let decision = decide(input);
    expect!(
        failures,
        decision.approved == approved
            && decision.reason_code == code
            && decision.reason == reason
            && !decision.reason.is_empty(),
        "{label}: got approved={} {} {:?}, expected approved={approved} {code} {reason:?}",
        decision.approved,
        decision.reason_code,
        decision.reason
    );
}

fn baseline(arm: Arm) -> DecideInput {
    DecideInput {
        arm,
        amount_cents: 185,
        merchant: "tonys-pizza".into(),
        mandate_total_cents: Some(185),
        mandate_merchant_id: Some("tonys-pizza".into()),
        mandate_expires_at: Some(
            Utc.with_ymd_and_hms(2026, 12, 13, 12, 10, 0)
                .single()
                .expect("expiry"),
        ),
        agent_cart_total_cents: Some(185),
        card_status: CardStatus::Active,
        now: Utc
            .with_ymd_and_hms(2026, 12, 13, 12, 9, 0)
            .single()
            .expect("now"),
        prior_approval_exists: false,
    }
}
