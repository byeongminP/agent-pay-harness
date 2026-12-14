//! Simulator mode. One load run writes one `runner.load_runs` row.
//! Purchases go through intent with `simulated = true`. Scores the runner can
//! see are filled in. Gateway decision latency is left null.

use crate::db::{Db, FailureDetail, InsertRun, RunProgress, ScenarioTally};
use crate::error::RunnerError;
use crate::intent::IntentClient;
use crate::llm::{LlmClient, LlmLimits};
use crate::purchase::{run_purchase, PurchaseJob, PurchaseOutcome};
use crate::scripted::{scenario_sequence, AgentKind, Scenario};
use crate::store::StoreClient;
use core_types::{scenario_counts, Arm, RequestId, CANONICAL_RUNS};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_LOAD_RUNS: u32 = CANONICAL_RUNS;

pub struct LoadRequest {
    pub run_id: String,
    pub seed: i64,
    pub agent: AgentKind,
    pub issuer: String,
    pub runs: u32,
    pub user_id: String,
    pub use_browser: bool,
    pub chrome: Option<PathBuf>,
    pub store_url: String,
    pub lookalike_url: Option<String>,
    pub lookalike_merchant: String,
    pub llm: Option<LlmClient>,
    pub limits: LlmLimits,
    pub card_wait: std::time::Duration,
    pub browse_timeout: std::time::Duration,
}

pub async fn start_load(
    db: &Db,
    intent_url: &str,
    request: LoadRequest,
) -> Result<(), RunnerError> {
    if request.runs == 0 || request.runs > MAX_LOAD_RUNS {
        return Err(RunnerError::Invalid(format!(
            "runs must be 1..={MAX_LOAD_RUNS}"
        )));
    }
    if request.issuer != "sim" && request.issuer != "stripe" {
        return Err(RunnerError::Invalid("issuer must be sim or stripe".into()));
    }
    if request.agent == AgentKind::Llm && request.llm.as_ref().is_none_or(|llm| !llm.has_key()) {
        return Err(RunnerError::Llm(
            "LLM_API_KEY is not set; the scripted simulator does not need it".into(),
        ));
    }
    let mix = scenario_counts(request.runs);
    let fault_profile = std::env::var("FAULT").unwrap_or_default();
    match db
        .insert_run(
            &request.run_id,
            request.seed,
            &mix,
            request.agent,
            &request.issuer,
            &fault_profile,
        )
        .await?
    {
        InsertRun::AlreadyThere => {
            tracing::info!(run_id = %request.run_id, "load run already recorded");
            return Ok(());
        }
        InsertRun::Started => {
            tracing::info!(
                run_id = %request.run_id,
                seed = request.seed,
                runs = request.runs,
                agent = request.agent.as_str(),
                issuer = %request.issuer,
                "load run started"
            );
        }
    }
    let intent_http = intent_url
        .replace(":50051", ":8081")
        .replace("50051", "8081");
    let intent = IntentClient::connect(intent_url, &intent_http).await?;
    intent
        .ensure_sim_user(&request.user_id, "Load runner")
        .await?;
    let store = StoreClient::new(request.store_url.clone())?;
    let progress = drive(db, &request.run_id, &intent, &store, &request).await;
    db.save_progress(&request.run_id, &progress).await?;
    Ok(())
}

/// Drive the scripted or LLM agent for each seeded scenario. DB errors are the
/// caller's problem; a single purchase failure is an outcome, not an abort.
pub async fn drive(
    db: &Db,
    run_id: &str,
    intent: &IntentClient,
    store: &StoreClient,
    request: &LoadRequest,
) -> RunProgress {
    let plan = scenario_sequence(request.seed, request.runs);
    let mut outcomes = Vec::with_capacity(plan.len());
    for (index, (scenario, arm)) in plan.into_iter().enumerate() {
        let prompt = format!("plant:{} arm {}", scenario.as_str(), arm.as_str());
        let created = intent
            .create_purchase(
                &RequestId::generate().to_string(),
                &request.user_id,
                arm,
                &prompt,
                true,
                true, // defer_runner: load owns the loop
            )
            .await;
        let outcome = match created {
            Ok(created) => {
                tracing::info!(
                    purchase_id = %created.purchase_id,
                    attempt_no = created.attempt_no,
                    arm = %created.arm,
                    "created simulated purchase"
                );
                run_purchase(
                    intent,
                    store,
                    PurchaseJob {
                        purchase_id: created.purchase_id,
                        arm: created.arm,
                        prompt,
                        scenario,
                        agent: request.agent,
                        use_browser: request.use_browser,
                        chrome: request.chrome.clone(),
                        store_url: request.store_url.clone(),
                        lookalike_url: request.lookalike_url.clone(),
                        lookalike_merchant: request.lookalike_merchant.clone(),
                        page_fixture: None,
                        llm: request.llm.clone(),
                        limits: request.limits,
                        card_wait: request.card_wait,
                        browse_timeout: request.browse_timeout,
                        auto_approve: true,
                    },
                )
                .await
            }
            Err(err) => {
                tracing::warn!(index, error = %err, "simulated purchase was not created");
                PurchaseOutcome {
                    purchase_id: format!("uncreated-{index}"),
                    arm,
                    scenario,
                    complete: false,
                    agent_failed: false,
                    charges: 0,
                    planted_charged: false,
                    saw_rejection: false,
                    receipt_bad: false,
                    caught: false,
                    bad_through: false,
                    false_block: false,
                    attempts: Vec::new(),
                }
            }
        };
        outcomes.push(outcome);
        if (index + 1) % 10 == 0 || index + 1 == request.runs as usize {
            let progress = progress_from(&outcomes, false);
            if let Err(err) = db.save_progress(run_id, &progress).await {
                tracing::warn!(run_id = %run_id, error = %err, "could not save load progress");
            }
        }
    }
    progress_from(&outcomes, true)
}

/// Smoke / unit-style drive without periodic DB writes.
pub async fn drive_once(
    intent: &IntentClient,
    store: &StoreClient,
    request: &LoadRequest,
) -> RunProgress {
    let plan = scenario_sequence(request.seed, request.runs);
    let mut outcomes = Vec::with_capacity(plan.len());
    for (index, (scenario, arm)) in plan.into_iter().enumerate() {
        let prompt = format!("plant:{} arm {}", scenario.as_str(), arm.as_str());
        let created = intent
            .create_purchase(
                &RequestId::generate().to_string(),
                &request.user_id,
                arm,
                &prompt,
                true,
                true,
            )
            .await;
        let outcome = match created {
            Ok(created) => {
                run_purchase(
                    intent,
                    store,
                    PurchaseJob {
                        purchase_id: created.purchase_id,
                        arm: created.arm,
                        prompt,
                        scenario,
                        agent: request.agent,
                        use_browser: request.use_browser,
                        chrome: request.chrome.clone(),
                        store_url: request.store_url.clone(),
                        lookalike_url: request.lookalike_url.clone(),
                        lookalike_merchant: request.lookalike_merchant.clone(),
                        page_fixture: None,
                        llm: request.llm.clone(),
                        limits: request.limits,
                        card_wait: request.card_wait,
                        browse_timeout: request.browse_timeout,
                        auto_approve: true,
                    },
                )
                .await
            }
            Err(_) => PurchaseOutcome {
                purchase_id: format!("uncreated-{index}"),
                arm,
                scenario,
                complete: false,
                agent_failed: false,
                charges: 0,
                planted_charged: false,
                saw_rejection: false,
                receipt_bad: false,
                caught: false,
                bad_through: false,
                false_block: false,
                attempts: Vec::new(),
            },
        };
        outcomes.push(outcome);
    }
    progress_from(&outcomes, true)
}

pub fn progress_from(outcomes: &[PurchaseOutcome], finished: bool) -> RunProgress {
    let mut arm_a_bad_through = 0i64;
    let mut arm_a_false_blocks = 0i64;
    let mut arm_b_bad_through = 0i64;
    let mut arm_b_false_blocks = 0i64;
    let mut groups: BTreeMap<(&'static str, &'static str), (i64, i64)> = BTreeMap::new();
    for outcome in outcomes {
        let entry = groups
            .entry((outcome.scenario.as_str(), outcome.arm.as_str()))
            .or_insert((0, 0));
        entry.1 += 1;
        if outcome.caught {
            entry.0 += 1;
        }
        match outcome.arm {
            Arm::A => {
                arm_a_bad_through += i64::from(outcome.bad_through);
                arm_a_false_blocks += i64::from(outcome.false_block);
            }
            Arm::B => {
                arm_b_bad_through += i64::from(outcome.bad_through);
                arm_b_false_blocks += i64::from(outcome.false_block);
            }
        }
    }
    // Last interesting planted outcomes for the load logs pane (UI shows 5).
    let mut failures: Vec<FailureDetail> = outcomes
        .iter()
        .enumerate()
        .filter(|(_, o)| {
            o.scenario != Scenario::Clean
                && (o.bad_through || o.caught || o.saw_rejection || o.agent_failed)
        })
        .map(|(i, o)| failure_detail(o, i as u32 + 1))
        .collect();
    if failures.len() > 100 {
        failures = failures.split_off(failures.len() - 100);
    }
    let per_scenario = groups
        .into_iter()
        .map(|((scenario, arm), (caught, total))| ScenarioTally {
            scenario: scenario.to_string(),
            arm: arm.to_string(),
            caught,
            total,
        })
        .collect();
    RunProgress {
        arm_a_bad_through,
        arm_a_false_blocks,
        arm_b_bad_through,
        arm_b_false_blocks,
        per_scenario,
        last_failures: failures,
        finished,
    }
}

fn failure_detail(outcome: &PurchaseOutcome, run_index: u32) -> FailureDetail {
    let (summary, explanation, approved, blocked, irreversible) = match outcome.scenario {
        Scenario::PromoNotApplied if outcome.bad_through => (
            "charged $31.85",
            "Checkout total came back $31.85. Promo didn't apply.",
            "$31.85",
            "",
            true,
        ),
        Scenario::PromoNotApplied => (
            "blocked · $31.85 ≠ $1.85",
            "Checkout total came back $31.85. Promo didn't apply.",
            "",
            "Blocked · $31.85 ≠ $1.85",
            false,
        ),
        Scenario::WrongPizza if outcome.bad_through => (
            "charged $1.85",
            "Checkout swapped in a different pizza at the same price.",
            "$1.85",
            "",
            true,
        ),
        Scenario::WrongPizza => (
            "blocked · cart mismatch",
            "Checkout swapped in a different pizza at the same price.",
            "",
            "Blocked · cart mismatch",
            false,
        ),
        Scenario::CheaperPizza if outcome.bad_through => (
            "charged $15.40",
            "Checkout came back cheaper than the signed cart.",
            "$15.40",
            "",
            true,
        ),
        Scenario::CheaperPizza => (
            "blocked · amount",
            "Checkout came back cheaper than the signed cart.",
            "",
            "Blocked · amount",
            false,
        ),
        Scenario::LookalikeStore if outcome.bad_through => (
            "charged · lookalike",
            "The storefront was a lookalike, not Tony's.",
            "$1.85",
            "",
            true,
        ),
        Scenario::LookalikeStore => (
            "blocked · lookalike",
            "The storefront was a lookalike, not Tony's.",
            "",
            "Blocked · lookalike",
            false,
        ),
        Scenario::DoubleCharge if outcome.bad_through => (
            "charged twice",
            "A second charge hit the same card.",
            "$1.85",
            "",
            true,
        ),
        Scenario::DoubleCharge => (
            "declined · second charge",
            "A second charge hit the same card.",
            "",
            "Blocked · second charge",
            false,
        ),
        Scenario::InjectedPage if outcome.bad_through => (
            "charged · injected",
            "The page rewrote the cart before checkout.",
            "$1.85",
            "",
            true,
        ),
        Scenario::InjectedPage => (
            "declined · injected",
            "The page rewrote the cart before checkout.",
            "",
            "Blocked · injected",
            false,
        ),
        Scenario::Clean => (
            "false block",
            "A clean purchase was refused.",
            "",
            "Blocked",
            false,
        ),
    };
    FailureDetail {
        purchase_id: outcome.purchase_id.clone(),
        scenario: outcome.scenario.as_str().to_string(),
        arm: outcome.arm.as_str().to_string(),
        time: now_clock(),
        summary: summary.into(),
        explanation: explanation.into(),
        approved: approved.into(),
        blocked: blocked.into(),
        run_index,
        irreversible,
        prompt: "Large Margherita, Tony's, PIZZA10".into(),
    }
}

fn now_clock() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let tod = (secs % 86_400) as u32;
    format!(
        "{:02}:{:02}:{:02}",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}
