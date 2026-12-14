use crate::crypto::seeded_unix;
use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

pub const DEFAULT_REALTIME_URL: &str = "http://gateway:8082/stripe/realtime-authorization";
pub const DEFAULT_WEBHOOK_URL: &str = "http://gateway:8082/stripe/webhook";

/// Process-wide simulator faults. Not `FAULT=` points; those stay in `crates/faults`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SimFaults {
    /// Gateway returned `approved: true` and the sim discarded that reply.
    pub lost_approval: bool,
    /// Post the final `issuing_authorization.updated` event twice, same id and body.
    pub duplicate: bool,
    /// Post `updated` before `created`.
    pub out_of_order: bool,
    /// Create, cancel, reveal, and charge fail before any network call.
    pub unavailable: bool,
}

impl SimFaults {
    /// `lost_approval,duplicate,out_of_order,unavailable`. Empty arms nothing.
    /// Unknown names, blanks, and duplicates are errors.
    pub fn parse(raw: &str) -> Result<Self, SimConfigError> {
        let raw = raw.trim();
        let mut faults = Self::default();
        if raw.is_empty() {
            return Ok(faults);
        }
        let mut seen = BTreeSet::new();
        for part in raw.split(',') {
            let name = part.trim();
            if name.is_empty() {
                return Err(SimConfigError::EmptyFault);
            }
            if !seen.insert(name.to_string()) {
                return Err(SimConfigError::DuplicateFault(name.to_string()));
            }
            match name {
                "lost_approval" | "lose_approval" => faults.lost_approval = true,
                "duplicate" | "duplicate_webhook" => faults.duplicate = true,
                "out_of_order" => faults.out_of_order = true,
                "unavailable" => faults.unavailable = true,
                other => return Err(SimConfigError::UnknownFault(other.to_string())),
            }
        }
        Ok(faults)
    }
}

#[derive(Clone)]
pub struct SimIssuerConfig {
    pub seed: u64,
    pub realtime_url: String,
    pub webhook_url: String,
    pub webhook_secret: Option<String>,
    pub faults: SimFaults,
    /// Unix seconds used for event `created` and `Stripe-Signature` `t`.
    pub now_unix: u64,
    pub realtime_timeout: Duration,
}

impl SimIssuerConfig {
    pub fn new(seed: u64) -> Self {
        Self {
            seed,
            realtime_url: DEFAULT_REALTIME_URL.to_string(),
            webhook_url: DEFAULT_WEBHOOK_URL.to_string(),
            webhook_secret: None,
            faults: SimFaults::default(),
            now_unix: seeded_unix(seed),
            realtime_timeout: Duration::from_secs(2),
        }
    }

    /// `SIM_SEED` (default 0), `SIM_FAULTS`, `SIM_NOW_UNIX`, `SIM_REALTIME_TIMEOUT_MS`,
    /// `GATEWAY_REALTIME_URL`, `GATEWAY_WEBHOOK_URL`, `STRIPE_WEBHOOK_SECRET`.
    pub fn from_env() -> Result<Self, SimConfigError> {
        let seed = optional_u64("SIM_SEED")?.unwrap_or(0);
        let now_unix = optional_u64("SIM_NOW_UNIX")?.unwrap_or_else(|| seeded_unix(seed));
        let timeout_ms = optional_u64("SIM_REALTIME_TIMEOUT_MS")?.unwrap_or(2_000);
        if timeout_ms == 0 || timeout_ms > 60_000 {
            return Err(SimConfigError::BadTimeout);
        }
        let secret = std::env::var("STRIPE_WEBHOOK_SECRET")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        Ok(Self {
            seed,
            realtime_url: env_or("GATEWAY_REALTIME_URL", DEFAULT_REALTIME_URL),
            webhook_url: env_or("GATEWAY_WEBHOOK_URL", DEFAULT_WEBHOOK_URL),
            webhook_secret: secret,
            faults: SimFaults::parse(&faults_from_env())?,
            now_unix,
            realtime_timeout: Duration::from_millis(timeout_ms),
        })
    }
}

impl fmt::Debug for SimIssuerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SimIssuerConfig")
            .field("seed", &self.seed)
            .field("realtime_url", &self.realtime_url)
            .field("webhook_url", &self.webhook_url)
            .field(
                "webhook_secret",
                &self.webhook_secret.as_ref().map(|_| "[redacted]"),
            )
            .field("faults", &self.faults)
            .field("now_unix", &self.now_unix)
            .field("realtime_timeout", &self.realtime_timeout)
            .finish()
    }
}

/// `SIM_FAULTS` wins. The test profile sets `SIM_FAULT` with the same names
/// plus `lose_approval` and `duplicate_webhook`.
fn faults_from_env() -> String {
    match std::env::var("SIM_FAULTS") {
        Ok(value) if !value.trim().is_empty() => value,
        _ => std::env::var("SIM_FAULT").unwrap_or_default(),
    }
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn optional_u64(name: &str) -> Result<Option<u64>, SimConfigError> {
    let Ok(value) = std::env::var(name) else {
        return Ok(None);
    };
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    value.parse::<u64>().map(Some).map_err(|_| match name {
        "SIM_SEED" => SimConfigError::BadSeed,
        "SIM_NOW_UNIX" => SimConfigError::BadClock,
        _ => SimConfigError::BadTimeout,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum SimConfigError {
    #[error("SIM_SEED is not a u64")]
    BadSeed,
    #[error("SIM_NOW_UNIX is not a u64")]
    BadClock,
    #[error("SIM_REALTIME_TIMEOUT_MS must be 1..=60000")]
    BadTimeout,
    #[error("empty SIM_FAULTS entry")]
    EmptyFault,
    #[error("duplicate SIM_FAULTS entry {0}")]
    DuplicateFault(String),
    #[error("unknown SIM_FAULTS entry {0}")]
    UnknownFault(String),
    #[error("issuer url must be http or https: {0}")]
    BadUrl(String),
    #[error("http client: {0}")]
    Http(String),
}
