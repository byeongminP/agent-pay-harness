use crate::db::Db;
use crate::faultmode::StoreFault;
use crate::keys::KeyRing;
use std::sync::Arc;

#[derive(Clone)]
pub struct App {
    pub db: Arc<Db>,
    pub keys: Arc<KeyRing>,
    pub fault: StoreFault,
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
        Ok(Self {
            db: Arc::new(db),
            keys: Arc::new(keys),
            fault,
        })
    }
}
