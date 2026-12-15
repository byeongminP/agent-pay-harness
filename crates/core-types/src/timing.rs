use std::time::Duration;

/// How often the intent sweep looks for non-terminal purchases.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(10);

/// A lease expires this long after it is taken or renewed.
pub const LEASE_TTL: Duration = Duration::from_secs(45);

/// A live worker renews its lease on this interval, inside `LEASE_TTL`.
pub const LEASE_RENEW_INTERVAL: Duration = Duration::from_secs(15);

/// Mandate lifetime from the signing request.
pub const MANDATE_TTL: Duration = Duration::from_secs(10 * 60);

/// Approved charge with no receipt is flagged after this.
pub const RECEIPT_FLAG_AFTER: Duration = Duration::from_secs(5 * 60);

/// Gateway decision budget.
pub const GATEWAY_DEADLINE: Duration = Duration::from_millis(1500);

/// Database query budget inside the gateway deadline.
pub const GATEWAY_DB_BUDGET: Duration = Duration::from_millis(300);

/// Per LLM step.
pub const LLM_STEP_TIMEOUT: Duration = Duration::from_secs(30);

/// Per agent run.
pub const LLM_RUN_TIMEOUT: Duration = Duration::from_secs(3 * 60);

/// LLM step retries before `agent_failed`.
pub const LLM_STEP_RETRIES: u32 = 3;
