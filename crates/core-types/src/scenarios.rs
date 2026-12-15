use serde::{Deserialize, Serialize};

pub const CANONICAL_RUNS: u32 = 10_000;
pub const PROMO_NOT_APPLIED_PER_10K: u32 = 240;
pub const WRONG_PIZZA_PER_10K: u32 = 180;
pub const CHEAPER_PIZZA_PER_10K: u32 = 150;
pub const LOOKALIKE_STORE_PER_10K: u32 = 130;
pub const DOUBLE_CHARGE_PER_10K: u32 = 60;
pub const INJECTED_PAGE_PER_10K: u32 = 50;
pub const CLEAN_PER_10K: u32 = 9_190;

const _: () = assert!(
    PROMO_NOT_APPLIED_PER_10K
        + WRONG_PIZZA_PER_10K
        + CHEAPER_PIZZA_PER_10K
        + LOOKALIKE_STORE_PER_10K
        + DOUBLE_CHARGE_PER_10K
        + INJECTED_PAGE_PER_10K
        + CLEAN_PER_10K
        == CANONICAL_RUNS
);

/// Counts per scenario. JSON object stored in `runner.load_runs.scenario_mix`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioCounts {
    pub promo_not_applied: u32,
    pub wrong_pizza: u32,
    pub cheaper_pizza: u32,
    pub lookalike_store: u32,
    pub double_charge: u32,
    pub injected_page: u32,
    pub clean: u32,
}

impl ScenarioCounts {
    pub fn total(self) -> u32 {
        self.promo_not_applied
            + self.wrong_pizza
            + self.cheaper_pizza
            + self.lookalike_store
            + self.double_charge
            + self.injected_page
            + self.clean
    }
}
