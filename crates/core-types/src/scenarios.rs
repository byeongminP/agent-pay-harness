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

const WEIGHTS: [u32; 7] = [
    PROMO_NOT_APPLIED_PER_10K,
    WRONG_PIZZA_PER_10K,
    CHEAPER_PIZZA_PER_10K,
    LOOKALIKE_STORE_PER_10K,
    DOUBLE_CHARGE_PER_10K,
    INJECTED_PAGE_PER_10K,
    CLEAN_PER_10K,
];

/// Scale the canonical 10,000-run mix to `runs` with the largest-remainder method.
pub fn scenario_counts(runs: u32) -> ScenarioCounts {
    let runs_u = runs as u64;
    let base = CANONICAL_RUNS as u64;
    let mut floors = [0u32; 7];
    let mut remainders = [(0u64, 0usize); 7];
    let mut assigned = 0u64;
    for (i, weight) in WEIGHTS.iter().enumerate() {
        let prod = runs_u * u64::from(*weight);
        let floor = (prod / base) as u32;
        floors[i] = floor;
        remainders[i] = (prod % base, i);
        assigned += u64::from(floor);
    }
    let mut left = runs_u - assigned;
    remainders.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut cursor = 0;
    while left > 0 {
        let index = remainders[cursor].1;
        floors[index] += 1;
        left -= 1;
        cursor = (cursor + 1) % remainders.len();
    }
    let counts = ScenarioCounts {
        promo_not_applied: floors[0],
        wrong_pizza: floors[1],
        cheaper_pizza: floors[2],
        lookalike_store: floors[3],
        double_charge: floors[4],
        injected_page: floors[5],
        clean: floors[6],
    };
    assert_eq!(u64::from(counts.total()), runs_u);
    counts
}
