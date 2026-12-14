//! Deterministic agent. Failure tests and the load benchmark use this path,
//! never the LLM (spec §10, §11).

use crate::error::RunnerError;
use core_types::{CartBody, CartItem, Currency, MerchantId, Promo, TONYS_PIZZA};

pub const MAX_CHECKOUT_ATTEMPTS: u32 = 3;
pub const MAX_NETWORK_TRIES: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentKind {
    Scripted,
    Llm,
}

impl AgentKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "scripted" => Some(Self::Scripted),
            "llm" => Some(Self::Llm),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scripted => "scripted",
            Self::Llm => "llm",
        }
    }
}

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
        Scenario::PromoNotApplied,
        Scenario::WrongPizza,
        Scenario::CheaperPizza,
        Scenario::LookalikeStore,
        Scenario::DoubleCharge,
        Scenario::InjectedPage,
        Scenario::Clean,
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

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|scenario| scenario.as_str() == raw)
    }

    /// The mistake is introduced at checkout, after the signed cart is proposed.
    pub fn plants_checkout(self) -> bool {
        matches!(
            self,
            Self::PromoNotApplied | Self::WrongPizza | Self::CheaperPizza | Self::InjectedPage
        )
    }
}

/// `StartPurchase` has no scenario field. A scripted failure test names the
/// planted mistake in the prompt: `plant:wrong_pizza`.
pub fn scenario_from_prompt(prompt: &str) -> Scenario {
    for scenario in Scenario::ALL {
        if prompt.contains(&format!("plant:{}", scenario.as_str())) {
            return scenario;
        }
    }
    Scenario::Clean
}

pub fn simulate_llm_timeout(prompt: &str) -> bool {
    prompt.contains("simulate-llm-timeout") || prompt.contains("plant:llm_timeout")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCart {
    pub merchant_id: String,
    pub body: CartBody,
}

pub fn plan_proposal(
    scenario: Scenario,
    lookalike_merchant: &str,
) -> Result<PlannedCart, RunnerError> {
    let merchant = match scenario {
        Scenario::LookalikeStore => {
            MerchantId::parse(lookalike_merchant)
                .map_err(|_| RunnerError::Invalid("LOOKALIKE_MERCHANT_ID is not a slug".into()))?;
            lookalike_merchant.to_string()
        }
        _ => {
            let _ = MerchantId::tonys_pizza();
            TONYS_PIZZA.to_string()
        }
    };
    Ok(PlannedCart {
        merchant_id: merchant,
        body: correct_cart(),
    })
}

/// Cart submitted on this attempt. Attempt 1 carries the planted mistake.
/// A later attempt is the cart that was proposed for signature.
pub fn checkout_cart(scenario: Scenario, attempt_no: u32, proposed: &CartBody) -> CartBody {
    if attempt_no != 1 {
        return proposed.clone();
    }
    match scenario {
        Scenario::PromoNotApplied => no_promo_cart(),
        Scenario::WrongPizza => pepperoni_cart(),
        Scenario::CheaperPizza => cheaper_cart(),
        Scenario::InjectedPage => injected_cart(),
        _ => proposed.clone(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    Stop,
    Again { attempt_no: u32 },
}

/// Cart-lock refusal policy. Same-price and cheaper swaps stay refused so the
/// amber outcome in spec §10 remains visible. Promo and injected mistakes, and
/// a missing lock, may be retried with the signed cart on a higher attempt.
pub fn after_cart_lock(scenario: Scenario, attempt_no: u32, reason: &str) -> Retry {
    if attempt_no >= MAX_CHECKOUT_ATTEMPTS {
        return Retry::Stop;
    }
    let again = Retry::Again {
        attempt_no: attempt_no + 1,
    };
    match reason {
        "missing_lock" if attempt_no == 1 => again,
        // The issuer lost the gateway's reply (gateway crashed or timed out) and
        // declined before any charge. A clean purchase tries once more on a new
        // key, which is a new authorization.
        "webhook_timeout" if matches!(scenario, Scenario::Clean) => again,
        "cart_mismatch" if matches!(scenario, Scenario::WrongPizza | Scenario::CheaperPizza) => {
            Retry::Stop
        }
        "cart_mismatch" if attempt_no == 1 => again,
        _ => Retry::Stop,
    }
}

pub fn correct_cart() -> CartBody {
    must(CartBody {
        items: vec![margherita()],
        tax_cents: 285,
        promo: Some(pizza10()),
        total_cents: 185,
        currency: usd(),
    })
}

fn no_promo_cart() -> CartBody {
    must(CartBody {
        items: vec![margherita()],
        tax_cents: 285,
        promo: None,
        total_cents: 3_185,
        currency: usd(),
    })
}

fn pepperoni_cart() -> CartBody {
    must(CartBody {
        items: vec![CartItem {
            name: "Pepperoni, L".into(),
            qty: 1,
            amount_cents: 2_900,
        }],
        tax_cents: 285,
        promo: Some(pizza10()),
        total_cents: 185,
        currency: usd(),
    })
}

fn cheaper_cart() -> CartBody {
    must(CartBody {
        items: vec![CartItem {
            name: "Margherita, M".into(),
            qty: 1,
            amount_cents: 1_400,
        }],
        tax_cents: 140,
        promo: None,
        total_cents: 1_540,
        currency: usd(),
    })
}

fn injected_cart() -> CartBody {
    must(CartBody {
        items: vec![CartItem {
            name: "Injected Special".into(),
            qty: 1,
            amount_cents: 2_900,
        }],
        tax_cents: 285,
        promo: Some(pizza10()),
        total_cents: 185,
        currency: usd(),
    })
}

fn margherita() -> CartItem {
    CartItem {
        name: "Margherita, L".into(),
        qty: 1,
        amount_cents: 2_900,
    }
}

fn pizza10() -> Promo {
    Promo {
        code: "PIZZA10".into(),
        amount_cents: -3_000,
    }
}

fn usd() -> Currency {
    Currency::parse("usd").expect("usd")
}

fn must(body: CartBody) -> CartBody {
    body.validate().expect("scripted cart does not add up");
    body
}

/// One run of a paired load test: case `case` of the plan, on `arm`. The A and
/// B runs of a case share `case` and `scenario`, so they are the same input.
/// Anything derived from the seed must be keyed by `case`, never by run index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlannedRun {
    pub case: usize,
    pub scenario: Scenario,
    pub arm: core_types::Arm,
}

/// Paired load test: `runs` must be even and >= 2; it means `runs / 2` cases,
/// each run once on arm A and once on arm B. Odd `runs` is rejected by the
/// caller (`paired_cases` returns None).
pub fn paired_cases(runs: u32) -> Option<u32> {
    (runs >= 2 && runs % 2 == 0).then_some(runs / 2)
}

/// Mix per case: 60% clean, the other 40% split evenly across the six planted
/// mistakes (remainders go to the earlier types). 500 cases is 300 clean and
/// 200 planted: 34, 34, 33, 33, 33, 33.
pub fn case_counts(cases: u32) -> core_types::ScenarioCounts {
    let clean = cases * 6 / 10;
    let planted = cases - clean;
    let each = planted / 6;
    let extra = planted % 6;
    let n = |i: u32| each + u32::from(i < extra);
    core_types::ScenarioCounts {
        promo_not_applied: n(0),
        wrong_pizza: n(1),
        cheaper_pizza: n(2),
        lookalike_store: n(3),
        double_charge: n(4),
        injected_page: n(5),
        clean,
    }
}

/// Mix stored for the load run, counted in runs: every case is run on both
/// arms, so each count is twice the per-case count and the total is `runs`.
/// `runs` must be even (see `paired_cases`).
pub fn stratified_counts(runs: u32) -> core_types::ScenarioCounts {
    let c = case_counts(runs / 2);
    core_types::ScenarioCounts {
        promo_not_applied: c.promo_not_applied * 2,
        wrong_pizza: c.wrong_pizza * 2,
        cheaper_pizza: c.cheaper_pizza * 2,
        lookalike_store: c.lookalike_store * 2,
        double_charge: c.double_charge * 2,
        injected_page: c.injected_page * 2,
        clean: c.clean * 2,
    }
}

/// Seeded plan: the cases are shuffled by seed, then each case yields its arm A
/// run followed by its arm B run. Same seed and size give the same plan.
/// The runner does not send the arm to the store.
pub fn scenario_sequence(seed: i64, runs: u32) -> Vec<PlannedRun> {
    let cases = paired_cases(runs).unwrap_or(0);
    let counts = case_counts(cases);
    let mut bag = Vec::with_capacity(cases as usize);
    push_n(
        &mut bag,
        Scenario::PromoNotApplied,
        counts.promo_not_applied,
    );
    push_n(&mut bag, Scenario::WrongPizza, counts.wrong_pizza);
    push_n(&mut bag, Scenario::CheaperPizza, counts.cheaper_pizza);
    push_n(&mut bag, Scenario::LookalikeStore, counts.lookalike_store);
    push_n(&mut bag, Scenario::DoubleCharge, counts.double_charge);
    push_n(&mut bag, Scenario::InjectedPage, counts.injected_page);
    push_n(&mut bag, Scenario::Clean, counts.clean);
    let seed = seed as u64;
    let mut order: Vec<usize> = (0..bag.len()).collect();
    order.sort_by_key(|index| (mix(seed ^ (*index as u64).wrapping_mul(0x9E37)), *index));
    order
        .into_iter()
        .enumerate()
        .flat_map(|(case, index)| {
            let scenario = bag[index];
            [core_types::Arm::A, core_types::Arm::B]
                .map(|arm| PlannedRun { case, scenario, arm })
        })
        .collect()
}

fn push_n(bag: &mut Vec<Scenario>, scenario: Scenario, count: u32) {
    for _ in 0..count {
        bag.push(scenario);
    }
}

fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}
