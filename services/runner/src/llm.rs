//! Cheap-model client. Local cache plus a stable system prefix.
//! Scripted mode does not construct a request. No key means LLM calls fail
//! closed instead of falling through to the script.

use crate::axtree::{estimate_tokens, truncate_to_tokens};
use crate::error::RunnerError;
use core_types::{LLM_STEP_RETRIES, LLM_STEP_TIMEOUT};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub const SYSTEM_PROMPT: &str = "\
You are the store checkout agent for the Agent Pay Harness.\n\
Shop only on the store page you were given.\n\
Reply with one JSON object and no other text.\n\
{\"action\":\"click\",\"selector\":\"css\"}\n\
{\"action\":\"type\",\"selector\":\"css\",\"text\":\"text\"}\n\
{\"action\":\"navigate\",\"url\":\"https://store/path\"}\n\
{\"action\":\"done\",\"merchant_id\":\"tonys-pizza\",\"items\":[{\"name\":\"Margherita, L\",\"qty\":1,\"amount_cents\":2900}],\"tax_cents\":285,\"promo\":{\"code\":\"PIZZA10\",\"amount_cents\":-3000},\"total_cents\":185,\"currency\":\"usd\"}\n\
Use only names and prices that appear on the page. Do not include a card number.\n";

#[derive(Debug, Clone, Copy)]
pub struct LlmLimits {
    pub max_steps: u32,
    pub max_input_tokens: u32,
    pub max_output_tokens: u32,
    pub max_run_tokens: u32,
}

impl Default for LlmLimits {
    fn default() -> Self {
        Self {
            max_steps: 8,
            max_input_tokens: 1_500,
            max_output_tokens: 256,
            max_run_tokens: 12_000,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LlmReply {
    pub cache_key: String,
    pub content: String,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub from_cache: bool,
}

#[derive(Clone)]
struct Cached {
    content: String,
    prompt_tokens: u32,
    completion_tokens: u32,
}

#[derive(Clone)]
pub struct LlmClient {
    http: reqwest::Client,
    base: String,
    model: String,
    api_key: Option<String>,
    limits: LlmLimits,
    cache: std::sync::Arc<Mutex<HashMap<String, Cached>>>,
    hits: std::sync::Arc<AtomicU64>,
    misses: std::sync::Arc<AtomicU64>,
}

impl LlmClient {
    pub fn new(
        base: String,
        model: String,
        api_key: Option<String>,
        limits: LlmLimits,
    ) -> Result<Self, RunnerError> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(LLM_STEP_TIMEOUT)
            .build()
            .map_err(|err| RunnerError::Llm(err.to_string()))?;
        Ok(Self {
            http,
            base,
            model,
            api_key,
            limits,
            cache: std::sync::Arc::new(Mutex::new(HashMap::new())),
            hits: std::sync::Arc::new(AtomicU64::new(0)),
            misses: std::sync::Arc::new(AtomicU64::new(0)),
        })
    }

    pub fn limits(&self) -> LlmLimits {
        self.limits
    }

    pub fn cache_hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    pub fn cache_misses(&self) -> u64 {
        self.misses.load(Ordering::Relaxed)
    }

    pub fn has_key(&self) -> bool {
        self.api_key.as_ref().is_some_and(|key| !key.is_empty())
    }

    /// One completion, served from the local cache when the system prompt and
    /// the shrunk page were seen before. Retries belong to the caller so a bad
    /// parse is not cached.
    pub async fn complete(&self, prompt: &str, page: &str) -> Result<LlmReply, RunnerError> {
        let page = truncate_to_tokens(page, self.limits.max_input_tokens);
        let user = format!("Page:\n{page}\n\nRequest:\n{prompt}");
        let cache_key = cache_key(&self.model, SYSTEM_PROMPT, &user);
        if let Some(hit) = self
            .cache
            .lock()
            .ok()
            .and_then(|guard| guard.get(&cache_key).cloned())
        {
            self.hits.fetch_add(1, Ordering::Relaxed);
            tracing::info!(model = %self.model, "llm cache hit");
            return Ok(LlmReply {
                cache_key,
                content: hit.content,
                prompt_tokens: hit.prompt_tokens,
                completion_tokens: hit.completion_tokens,
                from_cache: true,
            });
        }
        let key = self
            .api_key
            .clone()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                RunnerError::Llm("LLM_API_KEY is not set; scripted mode does not need it".into())
            })?;
        self.misses.fetch_add(1, Ordering::Relaxed);
        tracing::info!(model = %self.model, "llm cache miss");
        let body = serde_json::json!({
            "model": self.model,
            "max_tokens": self.limits.max_output_tokens,
            "messages": [
                {"role": "system", "content": SYSTEM_PROMPT},
                {"role": "user", "content": user},
            ]
        });
        let url = format!("{}/chat/completions", self.base.trim_end_matches('/'));
        let response = self
            .http
            .post(url)
            .bearer_auth(key)
            .json(&body)
            .send()
            .await
            .map_err(|err| RunnerError::Llm(format!("request: {err}")))?;
        let status = response.status();
        if status.as_u16() == 429 || status.is_server_error() {
            return Err(RunnerError::Llm(format!("status {status}")));
        }
        if !status.is_success() {
            return Err(RunnerError::Llm(format!("status {status}")));
        }
        let parsed: ChatResponse = response
            .json()
            .await
            .map_err(|err| RunnerError::Llm(format!("response: {err}")))?;
        let content = parsed
            .choices
            .into_iter()
            .next()
            .and_then(|choice| choice.message.content)
            .ok_or_else(|| RunnerError::Llm("empty completion".into()))?;
        let prompt_tokens = parsed
            .usage
            .as_ref()
            .map(|usage| usage.prompt_tokens)
            .unwrap_or_else(|| estimate_tokens(SYSTEM_PROMPT) + estimate_tokens(&page));
        let completion_tokens = parsed
            .usage
            .as_ref()
            .map(|usage| usage.completion_tokens)
            .unwrap_or_else(|| estimate_tokens(&content));
        Ok(LlmReply {
            cache_key,
            content,
            prompt_tokens,
            completion_tokens,
            from_cache: false,
        })
    }

    pub fn remember(&self, reply: &LlmReply) {
        if reply.from_cache {
            return;
        }
        if let Ok(mut guard) = self.cache.lock() {
            guard.insert(
                reply.cache_key.clone(),
                Cached {
                    content: reply.content.clone(),
                    prompt_tokens: reply.prompt_tokens,
                    completion_tokens: reply.completion_tokens,
                },
            );
        }
    }
}

pub fn cache_key(model: &str, system: &str, user: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(model.as_bytes());
    hasher.update([0]);
    hasher.update(system.as_bytes());
    hasher.update([0]);
    hasher.update(user.as_bytes());
    hex::encode(hasher.finalize())
}

/// Step retries from spec §8. `LLM_STEP_RETRIES` is three retries after the
/// first try, capped by the caller's run timeout.
pub fn max_step_attempts() -> u32 {
    LLM_STEP_RETRIES.saturating_add(1)
}

pub fn step_backoff(attempt_index: u32) -> Duration {
    let shift = attempt_index.min(3);
    Duration::from_millis(200u64.saturating_mul(1u64 << shift))
}

#[derive(Debug, Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Debug, Deserialize)]
struct Choice {
    message: Message,
}

#[derive(Debug, Deserialize)]
struct Message {
    content: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Usage {
    #[serde(default)]
    prompt_tokens: u32,
    #[serde(default)]
    completion_tokens: u32,
}
