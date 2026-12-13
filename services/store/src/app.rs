use crate::db::Db;
use crate::faultmode::StoreFault;
use crate::keys::KeyRing;
use std::sync::Arc;

#[derive(Clone)]
pub struct App {
    pub db: Arc<Db>,
    pub keys: Arc<KeyRing>,
    pub fault: StoreFault,
    /// When set, checkout charges this URL instead of treating an order insert as the charge.
    pub charge_url: Option<String>,
    pub http: reqwest::Client,
}

impl App {
    pub async fn connect(fault: StoreFault) -> Result<Self, String> {
        let keys = KeyRing::from_env()?;
        let url =
            std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is required".to_string())?;
        let db = Db::connect(&url).await?;
        db.assert_privileges().await?;
        db.seed().await.map_err(|err| err.to_string())?;
        tracing::info!(
            merchant = "tonys-pizza",
            public_key = %keys.tonys().public_key_b64(),
            "store signing key"
        );
        tracing::info!(
            merchant = "tonys-pizzeria",
            public_key = %keys.lookalike().public_key_b64(),
            "lookalike signing key; do not insert into intent.store_keys"
        );
        let charge_url = std::env::var("ISSUER_CHARGE_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .connect_timeout(std::time::Duration::from_secs(2))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|err| err.to_string())?;
        Ok(Self {
            db: Arc::new(db),
            keys: Arc::new(keys),
            fault,
            charge_url,
            http,
        })
    }
}
