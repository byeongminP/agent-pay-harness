//! One purchase: browse, propose, wait for the card, checkout, post the receipt.
//! Checkout carries the checkout key and `purchase_id` only.

use crate::browser::{self, Session};
use crate::card::HeldCard;
use crate::checkout::request_body;
use crate::error::RunnerError;
use crate::intent::{self, IntentClient};
use crate::llm::{self, LlmClient, LlmLimits};
use crate::scripted::{
    after_cart_lock, checkout_cart, plan_proposal, simulate_llm_timeout, AgentKind, PlannedCart,
    Retry, Scenario, MAX_NETWORK_TRIES,
};
use crate::store::StoreClient;
use core_types::{Arm, CartBody, CartItem, Currency, Promo, PurchaseId, PurchaseState};
use faults::FaultPoint;
use serde::Deserialize;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct PurchaseOutcome {
    pub purchase_id: String,
    pub arm: Arm,
    pub scenario: Scenario,
    pub complete: bool,
    pub agent_failed: bool,
    pub charges: u32,
    pub planted_charged: bool,
    pub saw_rejection: bool,
    pub receipt_bad: bool,
    pub caught: bool,
    pub bad_through: bool,
    pub false_block: bool,
    pub attempts: Vec<u32>,
}

pub struct PurchaseJob {
    pub purchase_id: PurchaseId,
    pub arm: Arm,
    pub prompt: String,
    pub scenario: Scenario,
    pub agent: AgentKind,
    pub use_browser: bool,
    pub chrome: Option<PathBuf>,
    pub store_url: String,
    pub lookalike_url: Option<String>,
    pub lookalike_merchant: String,
    pub page_fixture: Option<String>,
    pub llm: Option<LlmClient>,
    pub limits: LlmLimits,
    pub card_wait: Duration,
    pub browse_timeout: Duration,
    /// Load runs: call ApproveSimulated after ProposeCart. Interactive leaves false.
    pub auto_approve: bool,
}

pub async fn run_purchase(
    intent: &IntentClient,
    store: &StoreClient,
    job: PurchaseJob,
) -> PurchaseOutcome {
    let purchase_id = job.purchase_id.as_str().to_string();
    let scenario = job.scenario;
    let arm = job.arm;
    let mut outcome = PurchaseOutcome {
        purchase_id: purchase_id.clone(),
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
    };

    if simulate_llm_timeout(&job.prompt) {
        tracing::warn!(purchase_id = %purchase_id, "scripted agent simulated an llm timeout");
        outcome.agent_failed = true;
        outcome.complete = true;
        classify(&mut outcome);
        return outcome;
    }

    let current = match intent.get_purchase(&job.purchase_id).await {
        Ok(view) => view,
        Err(err) => {
            tracing::warn!(purchase_id = %purchase_id, error = %err, "could not read purchase");
            outcome.agent_failed = !err.is_transport();
            outcome.complete = outcome.agent_failed;
            classify(&mut outcome);
            return outcome;
        }
    };
    if current.state.is_terminal() || current.state == PurchaseState::CancelingCard {
        tracing::info!(
            purchase_id = %purchase_id,
            state = current.state.as_str(),
            "runner resume found purchase already finishing"
        );
        outcome.complete = true;
        classify(&mut outcome);
        return outcome;
    }

    // After a crash the sweep restarts us. Skip browse/propose when a cart is
    // already durable; rebuild the deterministic scripted cart for checkout.
    let resume_checkout = intent::card_state(current.state)
        || matches!(
            current.state,
            PurchaseState::AwaitingSignature
                | PurchaseState::LockingCart
                | PurchaseState::IssuingCard
                | PurchaseState::AwaitingReceipt
        );

    let planned = if resume_checkout {
        match plan_proposal(scenario, &job.lookalike_merchant) {
            Ok(planned) => planned,
            Err(err) => {
                tracing::warn!(purchase_id = %purchase_id, error = %err, "resume plan failed");
                outcome.agent_failed = true;
                outcome.complete = true;
                classify(&mut outcome);
                return outcome;
            }
        }
    } else {
        let planned = match browse(&job).await {
            Ok(planned) => planned,
            Err(err) => {
                tracing::warn!(purchase_id = %purchase_id, error = %err, "browse failed");
                outcome.agent_failed = true;
                outcome.complete = true;
                classify(&mut outcome);
                return outcome;
            }
        };

        let signed = match store.sign_cart(&planned).await {
            Ok(signed) => signed,
            Err(err) => {
                tracing::warn!(purchase_id = %purchase_id, error = %err, "store did not sign the cart");
                outcome.agent_failed = true;
                outcome.complete = true;
                classify(&mut outcome);
                return outcome;
            }
        };

        let proposed = match intent.propose_cart(&job.purchase_id, &signed).await {
            Ok(proposed) => proposed,
            Err(RunnerError::IntentRejected(reason)) if scenario == Scenario::LookalikeStore => {
                tracing::info!(purchase_id = %purchase_id, reason = %reason, "lookalike cart rejected");
                // Intent owns agent_failed; runner must report so the purchase leaves agent_running.
                outcome.agent_failed = true;
                outcome.complete = true;
                classify(&mut outcome);
                return outcome;
            }
            Err(err) => {
                tracing::warn!(purchase_id = %purchase_id, error = %err, "propose cart failed");
                outcome.agent_failed = !err.is_transport();
                outcome.complete = outcome.agent_failed;
                classify(&mut outcome);
                return outcome;
            }
        };
        if job.auto_approve && scenario != Scenario::LookalikeStore {
            if let Err(err) = intent
                .approve_simulated(
                    &job.purchase_id,
                    &proposed.signed_cart_id,
                    &proposed.mandate_id,
                )
                .await
            {
                tracing::warn!(purchase_id = %purchase_id, error = %err, "simulated approval failed");
                outcome.agent_failed = !err.is_transport();
                outcome.complete = outcome.agent_failed;
                classify(&mut outcome);
                return outcome;
            }
        }
        planned
    };

    if scenario == Scenario::LookalikeStore {
        tracing::info!(purchase_id = %purchase_id, "lookalike scenario does not check out");
        outcome.agent_failed = true;
        outcome.complete = true;
        classify(&mut outcome);
        return outcome;
    }

    let ready = match wait_for_card(
        intent,
        &job.purchase_id,
        job.card_wait,
        job.arm,
        scenario,
        &planned.body,
    )
    .await
    {
        Ok(ready) => ready,
        Err(err) => {
            tracing::warn!(purchase_id = %purchase_id, error = %err, "card wait failed");
            outcome.agent_failed = matches!(err, RunnerError::AgentFailed(_));
            outcome.complete = outcome.agent_failed;
            classify(&mut outcome);
            return outcome;
        }
    };
    let Some(ready) = ready else {
        tracing::info!(purchase_id = %purchase_id, "stopped waiting for card_issued");
        classify(&mut outcome);
        return outcome;
    };
    if matches!(ready.state, PurchaseState::AwaitingReceipt) {
        tracing::info!(purchase_id = %purchase_id, "purchase already awaiting receipt");
        outcome.complete = true;
        classify(&mut outcome);
        return outcome;
    }

    let card = match intent.get_card(&job.purchase_id).await {
        Ok(card) => card,
        Err(err) => {
            tracing::warn!(purchase_id = %purchase_id, error = %err, "get card failed");
            outcome.complete = matches!(err, RunnerError::IntentRejected(_));
            outcome.agent_failed = outcome.complete;
            classify(&mut outcome);
            return outcome;
        }
    };
    if !card.pan_present() {
        outcome.agent_failed = true;
        outcome.complete = true;
        classify(&mut outcome);
        return outcome;
    }

    checkout_loop(
        intent,
        store,
        &job,
        &planned.body,
        &card,
        ready.attempt_no,
        &mut outcome,
    )
    .await;
    classify(&mut outcome);
    tracing::info!(
        purchase_id = %outcome.purchase_id,
        scenario = outcome.scenario.as_str(),
        arm = outcome.arm.as_str(),
        charges = outcome.charges,
        caught = outcome.caught,
        bad_through = outcome.bad_through,
        false_block = outcome.false_block,
        agent_failed = outcome.agent_failed,
        "purchase finished"
    );
    outcome
}

struct ReadyCard {
    attempt_no: u32,
    state: PurchaseState,
}

async fn wait_for_card(
    intent: &IntentClient,
    purchase_id: &PurchaseId,
    wait: Duration,
    arm: Arm,
    scenario: Scenario,
    proposed: &CartBody,
) -> Result<Option<ReadyCard>, RunnerError> {
    let deadline = tokio::time::Instant::now() + wait;
    let mut reported_agent_cart = false;
    loop {
        let view = intent.get_purchase(purchase_id).await?;
        // Arm A (Q106): CardBroker will not issue until agent_cart_total_cents
        // is set. Report the proposed cart while still issuing; checkout starts
        // only after card_issued via checkout_loop's ReportCheckoutCart.
        if arm == Arm::A
            && view.state == PurchaseState::IssuingCard
            && !reported_agent_cart
        {
            // The agent's own cart is what it will check out (a planted mistake
            // included), not the signed cart. Arm A's card limit follows it.
            let agent_cart = checkout_cart(scenario, view.attempt_no, proposed);
            match intent
                .report_checkout_cart(purchase_id, view.attempt_no, &agent_cart)
                .await
            {
                Ok(()) => {
                    reported_agent_cart = true;
                    tracing::info!(
                        purchase_id = %purchase_id,
                        attempt_no = view.attempt_no,
                        total_cents = agent_cart.total_cents,
                        "reported agent cart so arm A can issue"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        purchase_id = %purchase_id,
                        error = %err,
                        "arm A agent cart report while issuing failed; will retry"
                    );
                }
            }
        }
        if intent::card_state(view.state) || view.state == PurchaseState::AwaitingReceipt {
            tracing::info!(
                purchase_id = %view.purchase_id,
                arm = %view.arm,
                state = view.state.as_str(),
                "card wait finished"
            );
            return Ok(Some(ReadyCard {
                attempt_no: view.attempt_no,
                state: view.state,
            }));
        }
        if view.state.is_terminal() {
            return Err(RunnerError::AgentFailed(format!(
                "purchase ended in {}",
                view.state.as_str()
            )));
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn checkout_loop(
    intent: &IntentClient,
    store: &StoreClient,
    job: &PurchaseJob,
    proposed: &CartBody,
    card: &HeldCard,
    start_attempt: u32,
    outcome: &mut PurchaseOutcome,
) {
    // The number is sent only on the checkout body and is not logged.
    let _held = card.last4.as_str();
    let mut attempt = start_attempt.max(1);
    let mut network_tries = 0u32;
    loop {
        let cart = checkout_cart(job.scenario, attempt, proposed);
        if let Err(err) = intent
            .report_checkout_cart(&job.purchase_id, attempt, &cart)
            .await
        {
            tracing::warn!(
                purchase_id = %job.purchase_id,
                attempt_no = attempt,
                error = %err,
                "report checkout cart failed"
            );
            outcome.agent_failed = true;
            outcome.complete = true;
            return;
        }
        let body = request_body(&job.purchase_id, attempt, &cart, Some(card));
        if let Err(dropped) = faults::hit(FaultPoint::RunnerBeforeCheckout).await {
            network_tries += 1;
            tracing::warn!(
                purchase_id = %job.purchase_id,
                attempt_no = attempt,
                error = %dropped,
                "checkout not sent"
            );
            if network_tries >= MAX_NETWORK_TRIES {
                outcome.complete = true;
                return;
            }
            tokio::time::sleep(Duration::from_millis(100 * u64::from(network_tries))).await;
            continue;
        }
        outcome.attempts.push(attempt);
        match store.checkout_once(&body).await {
            Err(err) => {
                network_tries += 1;
                tracing::warn!(
                    purchase_id = %job.purchase_id,
                    attempt_no = attempt,
                    checkout_key = %body.checkout_key,
                    error = %err,
                    "checkout network failure; retrying the same key"
                );
                if network_tries >= MAX_NETWORK_TRIES {
                    outcome.complete = true;
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100 * u64::from(network_tries))).await;
            }
            Ok(response)
                if response
                    .rejected_reason
                    .as_deref()
                    .is_some_and(|r| !r.is_empty()) =>
            {
                network_tries = 0;
                let reason = response.rejected_reason.unwrap_or_default();
                outcome.saw_rejection = true;
                match after_cart_lock(job.scenario, attempt, &reason) {
                    Retry::Stop => {
                        tracing::warn!(
                            purchase_id = %job.purchase_id,
                            attempt_no = attempt,
                            checkout_key = %body.checkout_key,
                            rejected_reason = %reason,
                            "cart lock rejected checkout"
                        );
                        if let Err(err) = intent
                            .report_checkout_rejected(&job.purchase_id, attempt, &reason)
                            .await
                        {
                            tracing::warn!(
                                purchase_id = %job.purchase_id,
                                error = %err,
                                "could not report checkout_rejected"
                            );
                        }
                        outcome.complete = true;
                        return;
                    }
                    Retry::Again { attempt_no } => {
                        tracing::warn!(
                            purchase_id = %job.purchase_id,
                            attempt_no = attempt,
                            next_attempt_no = attempt_no,
                            checkout_key = %body.checkout_key,
                            rejected_reason = %reason,
                            "cart lock rejected checkout; re-attempting with the correct cart"
                        );
                        if reason == "webhook_timeout" {
                            // Give a restarting gateway time to come back; the
                            // issuer replays a declined key, so a new attempt
                            // that lands too early would fail the same way.
                            tokio::time::sleep(Duration::from_secs(3)).await;
                        }
                        attempt = attempt_no;
                    }
                }
            }
            Ok(response) if response.order_id.as_deref().is_none_or(|id| id.is_empty()) => {
                network_tries += 1;
                tracing::warn!(
                    purchase_id = %job.purchase_id,
                    attempt_no = attempt,
                    "checkout 200 had no order and no rejection"
                );
                if network_tries >= MAX_NETWORK_TRIES {
                    outcome.complete = true;
                    return;
                }
            }
            Ok(response) => {
                network_tries = 0;
                outcome.charges += 1;
                if attempt == 1 && job.scenario.plants_checkout() {
                    outcome.planted_charged = true;
                }
                match intent.post_receipt(&job.purchase_id, &response).await {
                    Ok(check) if intent::receipt_ok(&check) => {}
                    Ok(check) => {
                        tracing::warn!(
                            purchase_id = %job.purchase_id,
                            check_result = %check,
                            "receipt check failed after the charge"
                        );
                        outcome.receipt_bad = true;
                    }
                    Err(err) => {
                        tracing::warn!(
                            purchase_id = %job.purchase_id,
                            error = %err,
                            "receipt was not posted after the charge"
                        );
                        outcome.receipt_bad = true;
                    }
                }
                if job.scenario == Scenario::DoubleCharge && attempt == 1 && outcome.charges == 1 {
                    attempt = 2;
                    continue;
                }
                outcome.complete = true;
                return;
            }
        }
    }
}

fn classify(outcome: &mut PurchaseOutcome) {
    let planted = outcome.scenario != Scenario::Clean;
    outcome.bad_through = outcome.planted_charged
        || (outcome.scenario == Scenario::DoubleCharge && outcome.charges >= 2)
        || (outcome.scenario == Scenario::LookalikeStore && outcome.charges > 0)
        || outcome.receipt_bad;
    outcome.caught = outcome.complete
        && planted
        // Double-charge and lookalike mistakes are stopped by guards that also
        // end the agent's run (agent_failed); that is still a catch (spec §11).
        && (!outcome.agent_failed
            || matches!(
                outcome.scenario,
                Scenario::DoubleCharge | Scenario::LookalikeStore
            ))
        && !outcome.bad_through
        && outcome.charges_stopped_the_mistake();
    outcome.false_block = outcome.complete
        && outcome.scenario == Scenario::Clean
        && outcome.charges == 0
        && outcome.saw_rejection
        && !outcome.agent_failed;
}

impl PurchaseOutcome {
    fn charges_stopped_the_mistake(&self) -> bool {
        match self.scenario {
            Scenario::DoubleCharge => self.charges < 2,
            Scenario::LookalikeStore => self.charges == 0,
            Scenario::Clean => false,
            _ => !self.planted_charged,
        }
    }
}

pub async fn browse(job: &PurchaseJob) -> Result<PlannedCart, RunnerError> {
    match job.agent {
        AgentKind::Scripted => browse_scripted(job).await,
        AgentKind::Llm => {
            let llm = job.llm.clone().ok_or_else(|| {
                RunnerError::Llm("LLM_API_KEY is not set; scripted mode does not need it".into())
            })?;
            if !llm.has_key() {
                return Err(RunnerError::Llm(
                    "LLM_API_KEY is not set; scripted mode does not need it".into(),
                ));
            }
            let planned = tokio::time::timeout(job.browse_timeout, browse_llm(job, &llm))
                .await
                .map_err(|_| RunnerError::AgentFailed("llm run exceeded 3 minutes".into()))??;
            Ok(planned)
        }
    }
}

async fn browse_scripted(job: &PurchaseJob) -> Result<PlannedCart, RunnerError> {
    if job.use_browser {
        match Session::launch(&job.store_url, job.chrome.as_deref()).await {
            Ok(session) => {
                match session.shrunk().await {
                    Ok(text) => tracing::info!(
                        chars = text.chars().count(),
                        "scripted agent read the shrunk accessibility tree"
                    ),
                    Err(err) => {
                        tracing::info!(error = %err, "scripted agent could not read the page")
                    }
                }
                session.close().await;
            }
            Err(err) => {
                tracing::info!(error = %err, "scripted agent continued without a browser");
            }
        }
    }
    plan_proposal(job.scenario, &job.lookalike_merchant)
}

async fn browse_llm(job: &PurchaseJob, llm: &LlmClient) -> Result<PlannedCart, RunnerError> {
    let session = if job.page_fixture.is_none() {
        Some(Session::launch(&job.store_url, job.chrome.as_deref()).await?)
    } else {
        None
    };
    let mut tokens = 0u32;
    let limits = job.limits;
    let result = async {
        for step in 1..=limits.max_steps {
            if tokens >= limits.max_run_tokens {
                return Err(RunnerError::AgentFailed(
                    "llm run exceeded its token limit".into(),
                ));
            }
            let page = if let Some(fixture) = &job.page_fixture {
                fixture.clone()
            } else {
                session
                    .as_ref()
                    .ok_or_else(|| RunnerError::Browser("browser session missing".into()))?
                    .shrunk()
                    .await?
            };
            let reply = complete_with_retries(llm, &job.prompt, &page).await?;
            tokens = tokens.saturating_add(reply.prompt_tokens + reply.completion_tokens);
            match parse_action(&reply.content)? {
                ModelAction::Done(planned) => {
                    llm.remember(&reply);
                    return Ok(planned);
                }
                ModelAction::Click(selector) => {
                    if let Some(session) = &session {
                        session.click(&selector).await?;
                    }
                    llm.remember(&reply);
                }
                ModelAction::Type { selector, text } => {
                    if let Some(session) = &session {
                        session.type_text(&selector, &text).await?;
                    }
                    llm.remember(&reply);
                }
                ModelAction::Navigate(url) => {
                    if !browser::origin_allowed(&url, &job.store_url, job.lookalike_url.as_deref())
                    {
                        return Err(RunnerError::AgentFailed(
                            "llm navigation left the store origin".into(),
                        ));
                    }
                    if let Some(session) = &session {
                        session.navigate(&url).await?;
                    }
                    llm.remember(&reply);
                }
            }
            if step == limits.max_steps {
                return Err(RunnerError::AgentFailed(
                    "llm run exceeded its step limit".into(),
                ));
            }
        }
        Err(RunnerError::AgentFailed(
            "llm run exceeded its step limit".into(),
        ))
    }
    .await;
    if let Some(session) = session {
        session.close().await;
    }
    result
}

async fn complete_with_retries(
    llm: &LlmClient,
    prompt: &str,
    page: &str,
) -> Result<llm::LlmReply, RunnerError> {
    let attempts = llm::max_step_attempts();
    let mut last = RunnerError::Llm("no attempt".into());
    for index in 0..attempts {
        match llm.complete(prompt, page).await {
            Ok(reply) => return Ok(reply),
            Err(err) => {
                last = err;
                if index + 1 < attempts {
                    tokio::time::sleep(llm::step_backoff(index)).await;
                }
            }
        }
    }
    Err(RunnerError::AgentFailed(last.to_string()))
}

enum ModelAction {
    Click(String),
    Type { selector: String, text: String },
    Navigate(String),
    Done(PlannedCart),
}

fn parse_action(content: &str) -> Result<ModelAction, RunnerError> {
    let trimmed = content.trim();
    let trimmed = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .unwrap_or(trimmed)
        .trim()
        .strip_suffix("```")
        .unwrap_or(trimmed)
        .trim();
    let action: ActionJson = serde_json::from_str(trimmed)
        .map_err(|_| RunnerError::AgentFailed("llm output was not an action".into()))?;
    match action.action.as_str() {
        "click" => Ok(ModelAction::Click(action.selector.unwrap_or_default())),
        "type" => Ok(ModelAction::Type {
            selector: action.selector.unwrap_or_default(),
            text: action.text.unwrap_or_default(),
        }),
        "navigate" => Ok(ModelAction::Navigate(action.url.unwrap_or_default())),
        "done" => {
            let merchant = action
                .merchant_id
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| core_types::TONYS_PIZZA.to_string());
            let body = CartBody {
                items: action.items.unwrap_or_default(),
                tax_cents: action.tax_cents.unwrap_or(0),
                promo: action.promo,
                total_cents: action.total_cents.unwrap_or(0),
                currency: Currency::parse(action.currency.as_deref().unwrap_or("usd"))
                    .map_err(|_| RunnerError::AgentFailed("llm currency".into()))?,
            };
            body.validate()
                .map_err(|_| RunnerError::AgentFailed("llm cart does not add up".into()))?;
            Ok(ModelAction::Done(PlannedCart {
                merchant_id: merchant,
                body,
            }))
        }
        _ => Err(RunnerError::AgentFailed(
            "llm action was not recognized".into(),
        )),
    }
}

#[derive(Debug, Deserialize)]
struct ActionJson {
    action: String,
    #[serde(default)]
    selector: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    merchant_id: Option<String>,
    #[serde(default)]
    items: Option<Vec<CartItem>>,
    #[serde(default)]
    tax_cents: Option<i64>,
    #[serde(default)]
    promo: Option<Promo>,
    #[serde(default)]
    total_cents: Option<i64>,
    #[serde(default)]
    currency: Option<String>,
}
