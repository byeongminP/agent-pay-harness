use thiserror::Error;

#[derive(Debug, Error)]
pub enum RunnerError {
    #[error("agent failed: {0}")]
    AgentFailed(String),
    #[error("invalid argument: {0}")]
    Invalid(String),
    #[error("intent unavailable: {0}")]
    IntentUnavailable(String),
    #[error("intent rejected: {0}")]
    IntentRejected(String),
    #[error("store: {0}")]
    Store(String),
    #[error("browser: {0}")]
    Browser(String),
    #[error("database: {0}")]
    Database(String),
    #[error("llm: {0}")]
    Llm(String),
}

impl RunnerError {
    pub fn is_transport(&self) -> bool {
        matches!(
            self,
            Self::IntentUnavailable(_) | Self::Store(_) | Self::Database(_)
        )
    }
}
