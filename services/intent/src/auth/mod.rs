//! Users and passkeys for the intent service (spec §5, §6, §13 chunk I1).
//!
//! Register and login use `webauthn-rs` passkey ceremonies. Ceremony state is
//! held in memory, keyed by user id, because the frozen schema has no table for
//! it. A restart drops in-flight ceremonies; finish then fails closed.
//!
//! Mandate signing is the same credential. [`Auth::begin_mandate_assertion`]
//! builds the browser options whose challenge is the raw 32-byte mandate hash.
//! [`Auth::verify_mandate_assertion`] checks that assertion and advances
//! `sign_count`. Chunk I2 should call those two and should not verify WebAuthn
//! itself.
//!
//! The parent crate (`services/intent`) is owned by the integration agent.
//! This directory is `mod auth`. The dependency lines that crate needs are in
//! `docs/QUESTIONS.md` (Q18).

mod error;
mod passkey;
mod store;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use core_types::UserId;
use webauthn_rs::prelude::{
    AuthenticationResult, Passkey, PasskeyAuthentication, PasskeyRegistration, PublicKeyCredential,
    RegisterPublicKeyCredential, Uuid, Webauthn, WebauthnBuilder,
};

pub use error::{grpc_status, AuthError};
pub use passkey::{passkey_signature_json, sign_count_accepted};
pub use store::{AuthStore, CredentialRecord, PostgresAuthStore};

use passkey::{
    assertion_credential, ceremony_with_challenge, check_assertion_fields, credential_id_text,
    decode_credential_id, parse_origin, parse_user_id, passkey_from_bytes, passkey_to_bytes,
    passkey_with_counter, require_challenge, sign_count_u32, state_with_challenge,
    validate_display_name, webauthn_failed, webauthn_user_handle,
};

pub const ENV_RP_ID: &str = "WEBAUTHN_RP_ID";
pub const ENV_RP_ORIGIN: &str = "WEBAUTHN_RP_ORIGIN";
pub const ENV_RP_NAME: &str = "WEBAUTHN_RP_NAME";

const DEFAULT_RP_ID: &str = "localhost";
const DEFAULT_RP_ORIGIN: &str = "http://localhost:3000";
const DEFAULT_RP_NAME: &str = "Agent Pay Harness";

/// Same window as webauthn-rs `DEFAULT_AUTHENTICATOR_TIMEOUT`.
const CEREMONY_TTL: Duration = Duration::from_secs(300);
const MAX_PENDING_CEREMONIES: usize = 10_000;
const MAX_CREDENTIAL_JSON_BYTES: usize = 256 * 1024;
const MAX_CREDENTIALS_PER_USER: usize = 32;

/// Relying party settings. The id is fixed for the life of every credential.
#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub rp_id: String,
    pub rp_origin: String,
    pub rp_name: String,
}

impl AuthConfig {
    /// Unset variables use the local Next.js origin. A variable that is set
    /// and empty is a configuration error.
    pub fn from_env() -> Result<Self, AuthError> {
        Ok(Self {
            rp_id: env_or(ENV_RP_ID, DEFAULT_RP_ID)?,
            rp_origin: env_or(ENV_RP_ORIGIN, DEFAULT_RP_ORIGIN)?,
            rp_name: env_or(ENV_RP_NAME, DEFAULT_RP_NAME)?,
        })
    }
}

fn env_or(key: &str, default: &str) -> Result<String, AuthError> {
    match std::env::var(key) {
        Ok(value) if !value.is_empty() => Ok(value),
        Ok(_) => Err(AuthError::InvalidConfig),
        Err(std::env::VarError::NotPresent) => Ok(default.to_string()),
        Err(std::env::VarError::NotUnicode(_)) => Err(AuthError::InvalidConfig),
    }
}

/// Fields of a mandate assertion. These match `PasskeyAssertion` and Q13.
pub struct Assertion<'a> {
    pub credential_id: &'a str,
    pub authenticator_data: &'a [u8],
    pub client_data_json: &'a [u8],
    pub signature: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrationChallenge {
    pub user_id: UserId,
    pub ceremony_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredCredential {
    pub user_id: UserId,
    pub credential_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticationChallenge {
    pub user_id: UserId,
    pub ceremony_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAssertion {
    pub user_id: UserId,
    pub credential_id: String,
    pub sign_count: u32,
}

enum Pending {
    Registration {
        started: Instant,
        state: PasskeyRegistration,
    },
    Authentication {
        started: Instant,
        state: PasskeyAuthentication,
    },
}

struct LoadedPasskey {
    credential_id: String,
    sign_count: u32,
    passkey: Passkey,
}

/// Passkey registration, login, and mandate-assertion checks.
#[derive(Clone)]
pub struct Auth<S> {
    webauthn: Arc<Webauthn>,
    store: S,
    ceremonies: Arc<Mutex<HashMap<String, Pending>>>,
}

impl<S> Auth<S>
where
    S: AuthStore,
{
    pub fn new(config: AuthConfig, store: S) -> Result<Self, AuthError> {
        let origin = parse_origin(&config.rp_origin)?;
        let webauthn = WebauthnBuilder::new(&config.rp_id, &origin)
            .map_err(|err| {
                tracing::error!(error = %err, "webauthn relying party rejected");
                AuthError::InvalidConfig
            })?
            .rp_name(&config.rp_name)
            .allow_subdomains(false)
            .allow_any_port(false)
            .build()
            .map_err(|err| {
                tracing::error!(error = %err, "webauthn builder rejected the configuration");
                AuthError::InvalidConfig
            })?;
        Ok(Self {
            webauthn: Arc::new(webauthn),
            store,
            ceremonies: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Create a user and start a passkey registration. The user row is inserted
    /// now so `user_id` is durable. Finish is what inserts `passkey_credentials`.
    /// A begin that never finishes leaves a user with no credential; that user
    /// cannot log in.
    pub async fn begin_registration(
        &self,
        display_name: &str,
    ) -> Result<RegistrationChallenge, AuthError> {
        validate_display_name(display_name)?;
        let user_id = UserId::generate();
        let handle = webauthn_user_handle(&user_id)?;
        let (ceremony, state) = self
            .webauthn
            .start_passkey_registration(handle, display_name, display_name, None)
            .map_err(|err| {
                tracing::error!(error = %err, "could not start passkey registration");
                AuthError::Internal
            })?;
        let ceremony_json = serde_json::to_string(&ceremony).map_err(|err| {
            tracing::error!(error = %err, "could not serialize registration ceremony");
            AuthError::Internal
        })?;
        self.store
            .insert_user(user_id.as_str(), display_name)
            .await?;
        if let Err(err) = self.insert_pending(
            reg_key(user_id.as_str()),
            Pending::Registration {
                started: Instant::now(),
                state,
            },
        ) {
            tracing::warn!(user_id = %user_id, "user row inserted but the registration ceremony was not stored");
            return Err(err);
        }
        tracing::info!(user_id = %user_id, "passkey registration started");
        Ok(RegistrationChallenge {
            user_id,
            ceremony_json,
        })
    }

    /// Verify the browser's `PublicKeyCredential` JSON and store the passkey.
    /// The ceremony is single-use: a second finish with the same body fails.
    pub async fn finish_registration(
        &self,
        user_id: &str,
        credential_json: &str,
    ) -> Result<RegisteredCredential, AuthError> {
        let user_id = parse_user_id(user_id)?;
        let parsed = parse_registration_json(credential_json)?;
        let state = self.take_registration(user_id.as_str())?;
        let passkey = self
            .webauthn
            .finish_passkey_registration(&parsed, &state)
            .map_err(webauthn_failed)?;
        let credential_id = credential_id_text(passkey.cred_id())?;
        let sign_count = registration_counter(&passkey)?;
        let public_key = passkey_to_bytes(&passkey_with_counter(&passkey, sign_count)?)?;
        self.store
            .insert_credential(
                user_id.as_str(),
                &credential_id,
                &public_key,
                i64::from(sign_count),
            )
            .await?;
        tracing::info!(user_id = %user_id, credential_id = %credential_id, "passkey registered");
        Ok(RegisteredCredential {
            user_id,
            credential_id,
        })
    }

    /// Start a login for an existing user that already has a passkey.
    pub async fn begin_authentication(
        &self,
        user_id: &str,
    ) -> Result<AuthenticationChallenge, AuthError> {
        let user_id = parse_user_id(user_id)?;
        let loaded = self.load_passkeys(user_id.as_str()).await?;
        if loaded.is_empty() {
            return Err(AuthError::NotFound);
        }
        let passkeys = loaded
            .iter()
            .map(|row| row.passkey.clone())
            .collect::<Vec<_>>();
        let (ceremony, state) = self
            .webauthn
            .start_passkey_authentication(&passkeys)
            .map_err(|err| {
                tracing::error!(error = %err, "could not start passkey authentication");
                AuthError::Internal
            })?;
        let ceremony_json = serde_json::to_string(&ceremony).map_err(|err| {
            tracing::error!(error = %err, "could not serialize authentication ceremony");
            AuthError::Internal
        })?;
        self.insert_pending(
            auth_key(user_id.as_str()),
            Pending::Authentication {
                started: Instant::now(),
                state,
            },
        )?;
        tracing::info!(user_id = %user_id, "passkey authentication started");
        Ok(AuthenticationChallenge {
            user_id,
            ceremony_json,
        })
    }

    /// Verify a login assertion and advance `sign_count` for the credential used.
    pub async fn finish_authentication(
        &self,
        user_id: &str,
        credential_json: &str,
    ) -> Result<UserId, AuthError> {
        let user_id = parse_user_id(user_id)?;
        let handle = webauthn_user_handle(&user_id)?;
        let parsed = parse_authentication_json(credential_json)?;
        let state = self.take_authentication(user_id.as_str())?;
        reject_foreign_user_handle(&parsed, &handle, user_id.as_str())?;
        let result = self
            .webauthn
            .finish_passkey_authentication(&parsed, &state)
            .map_err(webauthn_failed)?;
        require_user_verified(&result)?;
        self.commit_counter(&user_id, result).await?;
        tracing::info!(user_id = %user_id, "passkey login accepted");
        Ok(user_id)
    }

    /// Browser options for signing a mandate. `challenge` is the raw SHA-256
    /// of the mandate JCS (32 bytes), not the hex or base64 form.
    ///
    /// No ceremony is stored. The challenge is the mandate hash, which the
    /// caller already has, and [`Self::verify_mandate_assertion`] rebuilds the
    /// check state from that same hash.
    pub async fn begin_mandate_assertion(
        &self,
        user_id: &str,
        challenge: &[u8],
    ) -> Result<String, AuthError> {
        require_challenge(challenge)?;
        let user_id = parse_user_id(user_id)?;
        let loaded = self.load_passkeys(user_id.as_str()).await?;
        if loaded.is_empty() {
            return Err(AuthError::NotFound);
        }
        let passkeys = loaded
            .iter()
            .map(|row| row.passkey.clone())
            .collect::<Vec<_>>();
        let (ceremony, _state) = self
            .webauthn
            .start_passkey_authentication(&passkeys)
            .map_err(|err| {
                tracing::error!(error = %err, "could not start mandate assertion");
                AuthError::Internal
            })?;
        ceremony_with_challenge(&ceremony, challenge)
    }

    /// Verify an assertion over `challenge` and advance `sign_count`.
    ///
    /// `challenge` must be the same 32 raw bytes that were put in the ceremony.
    /// User verification is required. A counter that does not advance is rejected
    /// and the stored counter is not moved backward.
    pub async fn verify_mandate_assertion(
        &self,
        user_id: &str,
        assertion: Assertion<'_>,
        challenge: &[u8],
    ) -> Result<VerifiedAssertion, AuthError> {
        require_challenge(challenge)?;
        let user_id = parse_user_id(user_id)?;
        let handle = webauthn_user_handle(&user_id)?;
        check_assertion_fields(
            assertion.credential_id,
            assertion.authenticator_data,
            assertion.client_data_json,
            assertion.signature,
        )?;
        let wanted = decode_credential_id(assertion.credential_id)?;
        let loaded = self.load_passkeys(user_id.as_str()).await?;
        let row = loaded
            .into_iter()
            .find(|row| row.passkey.cred_id() == wanted.as_slice())
            .ok_or(AuthError::VerificationFailed)?;
        let (ceremony, state) = self
            .webauthn
            .start_passkey_authentication(std::slice::from_ref(&row.passkey))
            .map_err(|err| {
                tracing::error!(error = %err, "could not open mandate verification state");
                AuthError::Internal
            })?;
        // The random ceremony is discarded. Only the rewritten state is used,
        // and only inside this call.
        drop(ceremony);
        let state = state_with_challenge(&state, challenge)?;
        let parsed = assertion_credential(
            assertion.credential_id,
            assertion.authenticator_data,
            assertion.client_data_json,
            assertion.signature,
        )?;
        reject_foreign_user_handle(&parsed, &handle, user_id.as_str())?;
        let result = self
            .webauthn
            .finish_passkey_authentication(&parsed, &state)
            .map_err(webauthn_failed)?;
        require_user_verified(&result)?;
        if result.cred_id() != wanted.as_slice() {
            return Err(AuthError::VerificationFailed);
        }
        let sign_count = self.commit_counter(&user_id, result).await?;
        tracing::info!(user_id = %user_id, credential_id = %row.credential_id, "mandate assertion accepted");
        Ok(VerifiedAssertion {
            user_id,
            credential_id: row.credential_id,
            sign_count,
        })
    }

    async fn load_passkeys(&self, user_id: &str) -> Result<Vec<LoadedPasskey>, AuthError> {
        let records = self.store.credentials_for_user(user_id).await?;
        if records.len() > MAX_CREDENTIALS_PER_USER {
            tracing::error!(
                user_id,
                count = records.len(),
                "too many passkeys for one user"
            );
            return Err(AuthError::Internal);
        }
        let mut loaded = Vec::with_capacity(records.len());
        for record in records {
            loaded.push(decode_record(record)?);
        }
        Ok(loaded)
    }

    async fn commit_counter(
        &self,
        user_id: &UserId,
        result: AuthenticationResult,
    ) -> Result<u32, AuthError> {
        let credential_id = credential_id_text(result.cred_id())?;
        let records = self.store.credentials_for_user(user_id.as_str()).await?;
        let row = records
            .into_iter()
            .find(|row| row.credential_id == credential_id)
            .ok_or(AuthError::VerificationFailed)?;
        let stored = sign_count_u32(row.sign_count)?;
        let presented = result.counter();
        if !sign_count_accepted(stored, presented) {
            tracing::warn!(
                user_id = %user_id,
                credential_id = %credential_id,
                stored,
                presented,
                "passkey sign count did not advance"
            );
            return Err(AuthError::SignCountRejected);
        }
        let loaded = decode_record(row)?;
        // Column value is already on `loaded.passkey`. Move it to the presented
        // counter, then let webauthn-rs apply backup-flag updates. The counter
        // only moves forward; a tie was rejected above.
        let mut passkey = passkey_with_counter(&loaded.passkey, presented)?;
        if passkey.update_credential(&result).is_none() {
            return Err(AuthError::VerificationFailed);
        }
        let bytes = passkey_to_bytes(&passkey)?;
        let committed = self
            .store
            .commit_sign_count(
                user_id.as_str(),
                &credential_id,
                &bytes,
                i64::from(presented),
            )
            .await?;
        if !committed {
            tracing::warn!(
                user_id = %user_id,
                credential_id = %credential_id,
                "passkey sign count lost a race or no longer advances"
            );
            return Err(AuthError::SignCountRejected);
        }
        Ok(presented)
    }

    fn insert_pending(&self, key: String, pending: Pending) -> Result<(), AuthError> {
        let mut guard = self.ceremonies.lock().map_err(|_| AuthError::Internal)?;
        let now = Instant::now();
        guard.retain(|_, pending| pending_age(pending, now) <= CEREMONY_TTL);
        if !guard.contains_key(&key) && guard.len() >= MAX_PENDING_CEREMONIES {
            tracing::warn!("passkey ceremony table is full");
            return Err(AuthError::Unavailable);
        }
        guard.insert(key, pending);
        Ok(())
    }

    fn take_registration(&self, user_id: &str) -> Result<PasskeyRegistration, AuthError> {
        let pending = self.take_pending(&reg_key(user_id))?;
        match pending {
            Pending::Registration { state, .. } => Ok(state),
            Pending::Authentication { .. } => Err(AuthError::VerificationFailed),
        }
    }

    fn take_authentication(&self, user_id: &str) -> Result<PasskeyAuthentication, AuthError> {
        let pending = self.take_pending(&auth_key(user_id))?;
        match pending {
            Pending::Authentication { state, .. } => Ok(state),
            Pending::Registration { .. } => Err(AuthError::VerificationFailed),
        }
    }

    fn take_pending(&self, key: &str) -> Result<Pending, AuthError> {
        let mut guard = self.ceremonies.lock().map_err(|_| AuthError::Internal)?;
        let pending = guard.remove(key).ok_or(AuthError::VerificationFailed)?;
        if pending_age(&pending, Instant::now()) > CEREMONY_TTL {
            return Err(AuthError::VerificationFailed);
        }
        Ok(pending)
    }
}

fn pending_age(pending: &Pending, now: Instant) -> Duration {
    let started = match pending {
        Pending::Registration { started, .. } | Pending::Authentication { started, .. } => *started,
    };
    now.saturating_duration_since(started)
}

fn reg_key(user_id: &str) -> String {
    format!("reg:{user_id}")
}

fn auth_key(user_id: &str) -> String {
    format!("auth:{user_id}")
}

fn parse_registration_json(
    credential_json: &str,
) -> Result<RegisterPublicKeyCredential, AuthError> {
    if credential_json.is_empty() || credential_json.len() > MAX_CREDENTIAL_JSON_BYTES {
        return Err(AuthError::InvalidArgument);
    }
    serde_json::from_str(credential_json).map_err(|_| AuthError::InvalidArgument)
}

fn parse_authentication_json(credential_json: &str) -> Result<PublicKeyCredential, AuthError> {
    if credential_json.is_empty() || credential_json.len() > MAX_CREDENTIAL_JSON_BYTES {
        return Err(AuthError::InvalidArgument);
    }
    serde_json::from_str(credential_json).map_err(|_| AuthError::InvalidArgument)
}

fn reject_foreign_user_handle(
    parsed: &PublicKeyCredential,
    handle: &Uuid,
    user_id: &str,
) -> Result<(), AuthError> {
    if let Some(got) = parsed.get_user_unique_id() {
        if got != handle.as_bytes() {
            tracing::warn!(user_id, "passkey user handle does not match the user id");
            return Err(AuthError::VerificationFailed);
        }
    }
    Ok(())
}

fn require_user_verified(result: &AuthenticationResult) -> Result<(), AuthError> {
    if result.user_verified() {
        Ok(())
    } else {
        tracing::warn!("passkey assertion did not set user verification");
        Err(AuthError::VerificationFailed)
    }
}

fn decode_record(record: CredentialRecord) -> Result<LoadedPasskey, AuthError> {
    if record.sign_count < 0 {
        return Err(AuthError::Internal);
    }
    let sign_count = sign_count_u32(record.sign_count)?;
    let passkey = passkey_from_bytes(&record.public_key)?;
    let encoded = credential_id_text(passkey.cred_id()).map_err(|_| AuthError::Internal)?;
    if encoded != record.credential_id {
        tracing::error!("passkey_credentials.credential_id does not match the stored passkey");
        return Err(AuthError::Internal);
    }
    let passkey = passkey_with_counter(&passkey, sign_count)?;
    Ok(LoadedPasskey {
        credential_id: record.credential_id,
        sign_count,
        passkey,
    })
}

fn registration_counter(passkey: &Passkey) -> Result<u32, AuthError> {
    let value = serde_json::to_value(passkey).map_err(|_| AuthError::Internal)?;
    let n = value
        .get("cred")
        .and_then(|cred| cred.get("counter"))
        .and_then(|counter| counter.as_u64())
        .ok_or(AuthError::Internal)?;
    u32::try_from(n).map_err(|_| AuthError::Internal)
}
