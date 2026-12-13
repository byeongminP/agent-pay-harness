use crate::catalog::{LOOKALIKE_ID, LOOKALIKE_NAME, TONYS_NAME};
use crate::error::AppError;
use base64::Engine;
use core_types::{MerchantId, TONYS_PIZZA};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier};

pub struct MerchantKey {
    pub merchant_id: MerchantId,
    pub display_name: &'static str,
    pub lookalike: bool,
    signing: SigningKey,
}

impl MerchantKey {
    pub fn public_key_b64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.signing.verifying_key().to_bytes())
    }

    pub fn public_key_hex(&self) -> String {
        hex::encode(self.signing.verifying_key().to_bytes())
    }

    fn sign(&self, message: &[u8]) -> String {
        let signature = self.signing.sign(message);
        base64::engine::general_purpose::STANDARD.encode(signature.to_bytes())
    }

    fn verify(&self, message: &[u8], signature_b64: &str) -> Result<(), AppError> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(signature_b64)
            .map_err(AppError::internal)?;
        let bytes: [u8; 64] = bytes
            .try_into()
            .map_err(|_| AppError::internal("signature is not 64 bytes"))?;
        let signature = Signature::from_bytes(&bytes);
        self.signing
            .verifying_key()
            .verify(message, &signature)
            .map_err(AppError::internal)
    }
}

pub struct KeyRing {
    tonys: MerchantKey,
    lookalike: MerchantKey,
}

impl KeyRing {
    pub fn from_env() -> Result<Self, String> {
        let tonys = load_key("STORE_TONYS_ED25519_SEED", TONYS_PIZZA, TONYS_NAME, false)?;
        let lookalike = load_key(
            "STORE_LOOKALIKE_ED25519_SEED",
            LOOKALIKE_ID,
            LOOKALIKE_NAME,
            true,
        )?;
        if tonys.public_key_b64() == lookalike.public_key_b64() {
            return Err("lookalike ed25519 key must differ from Tony's".into());
        }
        Ok(Self { tonys, lookalike })
    }

    pub fn get(&self, id: &MerchantId) -> Option<&MerchantKey> {
        if self.tonys.merchant_id == *id {
            Some(&self.tonys)
        } else if self.lookalike.merchant_id == *id {
            Some(&self.lookalike)
        } else {
            None
        }
    }

    pub fn tonys(&self) -> &MerchantKey {
        &self.tonys
    }

    pub fn lookalike(&self) -> &MerchantKey {
        &self.lookalike
    }

    pub fn each(&self) -> [&MerchantKey; 2] {
        [&self.tonys, &self.lookalike]
    }

    pub fn sign(&self, merchant: &MerchantId, message: &[u8]) -> Result<String, AppError> {
        self.get(merchant)
            .map(|key| key.sign(message))
            .ok_or(AppError::NotFound("unknown_merchant"))
    }

    pub fn verify(
        &self,
        merchant: &MerchantId,
        message: &[u8],
        signature_b64: &str,
    ) -> Result<(), AppError> {
        let key = self
            .get(merchant)
            .ok_or_else(|| AppError::internal("no key for merchant"))?;
        key.verify(message, signature_b64)
    }

    pub fn public_report(&self) -> String {
        serde_json::json!({
            "tonys-pizza": self.tonys.public_key_b64(),
            "tonys-pizzeria": self.lookalike.public_key_b64(),
            "lookalike_merchant_id": LOOKALIKE_ID,
        })
        .to_string()
    }
}

fn load_key(
    env_name: &str,
    merchant_id: &str,
    display_name: &'static str,
    lookalike: bool,
) -> Result<MerchantKey, String> {
    let raw = std::env::var(env_name).map_err(|_| format!("{env_name} is required"))?;
    let seed = decode_seed(&raw).map_err(|err| format!("{env_name}: {err}"))?;
    let merchant_id = MerchantId::parse(merchant_id).map_err(|err| err.to_string())?;
    Ok(MerchantKey {
        merchant_id,
        display_name,
        lookalike,
        signing: SigningKey::from_bytes(&seed),
    })
}

fn decode_seed(raw: &str) -> Result<[u8; 32], String> {
    let raw = raw.trim();
    for bytes in [
        base64::engine::general_purpose::STANDARD.decode(raw).ok(),
        base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(raw)
            .ok(),
    ]
    .into_iter()
    .flatten()
    {
        if bytes.len() == 32 {
            let mut seed = [0u8; 32];
            seed.copy_from_slice(&bytes);
            return Ok(seed);
        }
    }
    if let Ok(bytes) = hex::decode(raw) {
        if bytes.len() == 32 {
            let mut seed = [0u8; 32];
            seed.copy_from_slice(&bytes);
            return Ok(seed);
        }
    }
    Err("ed25519 seed must be 32 bytes, base64 or hex".into())
}
