//! Copy Tony's public key into `intent.store_keys`. The lookalike key stays out.

use base64::Engine;
use deadpool_postgres::GenericClient;

pub async fn sync_tonys_key(pool: &deadpool_postgres::Pool, store_http: &str) -> Result<(), String> {
    let url = format!(
        "{}/v1/merchants",
        store_http.trim_end_matches('/')
    );
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .map_err(|err| err.to_string())?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(90);
    loop {
        match fetch_tonys(&http, &url).await {
            Ok(key) => {
                let client = pool.get().await.map_err(|err| err.to_string())?;
                client
                    .execute(
                        "INSERT INTO intent.store_keys (merchant_id, ed25519_public_key)
                         VALUES ('tonys-pizza', $1)
                         ON CONFLICT (merchant_id) DO UPDATE
                         SET ed25519_public_key = EXCLUDED.ed25519_public_key",
                        &[&key.as_slice()],
                    )
                    .await
                    .map_err(|err| err.to_string())?;
                tracing::info!("stored Tony's ed25519 public key");
                return Ok(());
            }
            Err(err) if tokio::time::Instant::now() < deadline => {
                tracing::warn!(error = %err, "waiting for the store signing key");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
            Err(err) => return Err(err),
        }
    }
}

async fn fetch_tonys(http: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let rows: Vec<serde_json::Value> = http
        .get(url)
        .send()
        .await
        .map_err(|err| err.to_string())?
        .error_for_status()
        .map_err(|err| err.to_string())?
        .json()
        .await
        .map_err(|err| err.to_string())?;
    let row = rows
        .into_iter()
        .find(|row| row.get("merchant_id").and_then(|value| value.as_str()) == Some("tonys-pizza"))
        .ok_or_else(|| "store merchants response has no tonys-pizza".to_string())?;
    let encoded = row
        .get("public_key_b64")
        .and_then(|value| value.as_str())
        .ok_or_else(|| "tonys-pizza public key is missing".to_string())?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|err| err.to_string())?;
    if bytes.len() != 32 {
        return Err("tonys-pizza public key is not 32 bytes".into());
    }
    Ok(bytes)
}
