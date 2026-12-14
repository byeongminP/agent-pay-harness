use crate::error::RunnerError;
use crate::llm::LlmLimits;
use crate::scripted::AgentKind;
use core_types::{LLM_RUN_TIMEOUT, MANDATE_TTL};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

/// Process configuration. The LLM key is optional; scripted and simulator
/// modes never read it.
#[derive(Debug, Clone)]
pub struct Config {
    pub grpc_addr: SocketAddr,
    pub http_addr: SocketAddr,
    pub database_url: String,
    pub intent_grpc_url: String,
    pub intent_http_url: String,
    pub store_http_url: String,
    pub lookalike_http_url: Option<String>,
    pub lookalike_merchant_id: String,
    pub user_id: String,
    pub agent: AgentKind,
    pub use_browser: bool,
    pub chrome_path: Option<PathBuf>,
    pub llm_api_key: Option<String>,
    pub llm_base_url: String,
    pub llm_model: String,
    pub llm_limits: LlmLimits,
    pub card_wait: Duration,
    pub browse_timeout: Duration,
}

impl Config {
    pub fn from_env() -> Result<Self, RunnerError> {
        let agent = AgentKind::parse(&env_or("RUNNER_AGENT", "scripted"))
            .ok_or_else(|| RunnerError::Invalid("RUNNER_AGENT must be scripted or llm".into()))?;
        let browser_flag = env_or("RUNNER_BROWSER", "");
        let use_browser = matches!(browser_flag.trim(), "1" | "chromiumoxide" | "true" | "on");
        Ok(Self {
            grpc_addr: parse_addr("GRPC_ADDR", 50053)?,
            http_addr: parse_addr("HTTP_ADDR", 8083)?,
            database_url: std::env::var("DATABASE_URL")
                .map_err(|_| RunnerError::Invalid("DATABASE_URL is required".into()))?,
            intent_grpc_url: env_or("INTENT_GRPC_URL", "http://127.0.0.1:50051"),
            intent_http_url: intent_http_url_from_env(),
            store_http_url: env_or("STORE_HTTP_URL", "http://127.0.0.1:8084"),
            lookalike_http_url: non_empty("LOOKALIKE_HTTP_URL"),
            lookalike_merchant_id: env_or("LOOKALIKE_MERCHANT_ID", "tonys-pizzeria"),
            user_id: env_or("RUNNER_USER_ID", core_types::tonys().user_id.as_str()),
            agent,
            use_browser,
            chrome_path: non_empty("CHROME_PATH").map(PathBuf::from),
            llm_api_key: non_empty("LLM_API_KEY"),
            llm_base_url: env_or("LLM_BASE_URL", "https://api.openai.com/v1"),
            llm_model: env_or("LLM_MODEL", "gpt-4o-mini"),
            llm_limits: LlmLimits {
                max_steps: parse_u32("LLM_MAX_STEPS", 8)?,
                max_input_tokens: parse_u32("LLM_MAX_INPUT_TOKENS", 1_500)?,
                max_output_tokens: parse_u32("LLM_MAX_OUTPUT_TOKENS", 256)?,
                max_run_tokens: parse_u32("LLM_MAX_RUN_TOKENS", 12_000)?,
            },
            card_wait: MANDATE_TTL,
            browse_timeout: LLM_RUN_TIMEOUT,
        })
    }

    /// Endpoints for one smoke process. No API key and no browser.
    pub fn for_smoke(intent_grpc_url: String, store_http_url: String) -> Self {
        Self {
            grpc_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            http_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            database_url: String::new(),
            intent_grpc_url,
            intent_http_url: "http://127.0.0.1:8081".into(),
            store_http_url,
            lookalike_http_url: None,
            lookalike_merchant_id: "tonys-pizzeria".into(),
            user_id: core_types::tonys().user_id.as_str().into(),
            agent: AgentKind::Scripted,
            use_browser: false,
            chrome_path: None,
            llm_api_key: None,
            llm_base_url: "http://127.0.0.1:9".into(),
            llm_model: "gpt-4o-mini".into(),
            llm_limits: LlmLimits::default(),
            card_wait: Duration::from_secs(5),
            browse_timeout: Duration::from_secs(5),
        }
    }
}

pub fn env_or(name: &str, default: &str) -> String {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => value,
        _ => default.to_string(),
    }
}

/// Prefer `INTENT_HTTP_URL`. Otherwise rewrite `INTENT_GRPC_URL`'s port 50051 →
/// 8081 so compose (`http://intent:50051`) reaches intent HTTP without a
/// frozen compose env change.
fn intent_http_url_from_env() -> String {
    if let Some(explicit) = non_empty("INTENT_HTTP_URL") {
        return explicit;
    }
    let grpc = env_or("INTENT_GRPC_URL", "http://127.0.0.1:50051");
    let rewritten = grpc.replacen(":50051", ":8081", 1);
    if rewritten != grpc {
        rewritten
    } else {
        "http://127.0.0.1:8081".into()
    }
}

pub fn non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn parse_addr(name: &str, port: u16) -> Result<SocketAddr, RunnerError> {
    match std::env::var(name) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .parse()
            .map_err(|_| RunnerError::Invalid(format!("{name} is not a socket address"))),
        _ => Ok(SocketAddr::from(([0, 0, 0, 0], port))),
    }
}

fn parse_u32(name: &str, default: u32) -> Result<u32, RunnerError> {
    match std::env::var(name) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .parse()
            .map_err(|_| RunnerError::Invalid(format!("{name} is not a positive integer"))),
        _ => Ok(default),
    }
}
