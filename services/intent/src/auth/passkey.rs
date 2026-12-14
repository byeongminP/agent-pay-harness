use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use core_types::UserId;
use ulid::Ulid;
use webauthn_rs::prelude::{
    Passkey, PasskeyAuthentication, PublicKeyCredential, RequestChallengeResponse, Url, Uuid,
    WebauthnError,
};

use super::error::AuthError;

pub(crate) const MANDATE_CHALLENGE_LEN: usize = 32;
pub(crate) const MAX_ASSERTION_FIELD_BYTES: usize = 64 * 1024;
const MAX_CREDENTIAL_ID_BYTES: usize = 4096;

/// WebAuthn user handle for a harness user.
///
/// The handle is the 16 ULID bytes inside `usr_…`, as a UUID. The display name
/// is not the handle: the schema has no username, and names are not unique.
pub(crate) fn webauthn_user_handle(user_id: &UserId) -> Result<Uuid, AuthError> {
    let rest = user_id
        .as_str()
        .strip_prefix(UserId::PREFIX)
        .ok_or(AuthError::Internal)?;
    let ulid = Ulid::from_string(rest).map_err(|_| AuthError::Internal)?;
    Ok(Uuid::from_bytes(ulid.to_bytes()))
}

pub(crate) fn parse_user_id(raw: &str) -> Result<UserId, AuthError> {
    UserId::parse(raw).map_err(|_| AuthError::InvalidArgument)
}

/// Display names are stored as given. Empty, surrounding whitespace, control
/// characters, and more than 64 bytes are rejected. 64 bytes is what CTAP
/// authenticators keep for the account name.
pub(crate) fn validate_display_name(name: &str) -> Result<(), AuthError> {
    if name.is_empty()
        || name.len() > 64
        || name != name.trim()
        || name.chars().any(|c| c.is_control())
    {
        return Err(AuthError::InvalidArgument);
    }
    Ok(())
}

/// Credential ids are stored as base64url without padding, which is the
/// WebAuthn `id` string. They are not harness-prefixed and they are not run
/// through `OpaqueId` (that cap is 256 characters; a credential id may be longer).
pub(crate) fn credential_id_text(raw: &[u8]) -> Result<String, AuthError> {
    if raw.is_empty() || raw.len() > MAX_CREDENTIAL_ID_BYTES {
        return Err(AuthError::VerificationFailed);
    }
    Ok(URL_SAFE_NO_PAD.encode(raw))
}

pub(crate) fn decode_credential_id(text: &str) -> Result<Vec<u8>, AuthError> {
    if text.is_empty() || text.len() > 8192 {
        return Err(AuthError::VerificationFailed);
    }
    let engine = if text.as_bytes().contains(&b'=') {
        &URL_SAFE
    } else {
        &URL_SAFE_NO_PAD
    };
    let raw = engine
        .decode(text)
        .map_err(|_| AuthError::VerificationFailed)?;
    if raw.is_empty() || raw.len() > MAX_CREDENTIAL_ID_BYTES {
        return Err(AuthError::VerificationFailed);
    }
    Ok(raw)
}

pub(crate) fn passkey_from_bytes(bytes: &[u8]) -> Result<Passkey, AuthError> {
    serde_json::from_slice(bytes).map_err(|err| {
        tracing::error!(error = %err, "passkey_credentials.public_key is not a passkey document");
        AuthError::Internal
    })
}

pub(crate) fn passkey_to_bytes(passkey: &Passkey) -> Result<Vec<u8>, AuthError> {
    serde_json::to_vec(passkey).map_err(|err| {
        tracing::error!(error = %err, "could not serialize passkey");
        AuthError::Internal
    })
}

/// The column `sign_count` wins over the counter inside the passkey JSON.
/// webauthn-rs 0.6 stores that counter at `cred.counter`.
pub(crate) fn passkey_with_counter(passkey: &Passkey, counter: u32) -> Result<Passkey, AuthError> {
    let mut value = serde_json::to_value(passkey).map_err(json_bug)?;
    let slot = value
        .get_mut("cred")
        .and_then(|cred| cred.get_mut("counter"))
        .ok_or_else(|| {
            tracing::error!("passkey document has no cred.counter");
            AuthError::Internal
        })?;
    *slot = serde_json::Value::from(counter);
    serde_json::from_value(value).map_err(json_bug)
}

/// Both zero: the authenticator does not implement a counter (synced passkeys
/// and the software authenticator do this). Otherwise the presented counter
/// must be strictly greater than the stored one. A tie or a regression is a
/// cloned credential and the assertion is rejected. The row is left in place
/// so the genuine authenticator, whose counter is ahead, can still sign.
pub fn sign_count_accepted(stored: u32, presented: u32) -> bool {
    (stored == 0 && presented == 0) || presented > stored
}

pub(crate) fn sign_count_u32(value: i64) -> Result<u32, AuthError> {
    u32::try_from(value).map_err(|_| {
        tracing::error!(value, "passkey sign_count does not fit in u32");
        AuthError::Internal
    })
}

/// Replace the random challenge inside a passkey authentication state with the
/// raw mandate hash. The state never leaves the process. webauthn-rs 0.6
/// serializes it as `{"ast":{"challenge":"<base64url>", ...}}` when
/// `danger-allow-state-serialisation` is enabled. That feature is what the
/// library documents for holding ceremony state on the server. We do not send
/// this document to the browser.
pub(crate) fn state_with_challenge(
    state: &PasskeyAuthentication,
    challenge: &[u8],
) -> Result<PasskeyAuthentication, AuthError> {
    let mut value = serde_json::to_value(state).map_err(json_bug)?;
    let slot = value
        .get_mut("ast")
        .and_then(|ast| ast.get_mut("challenge"))
        .ok_or_else(|| {
            tracing::error!("passkey authentication state has no ast.challenge");
            AuthError::Internal
        })?;
    *slot = serde_json::Value::String(URL_SAFE_NO_PAD.encode(challenge));
    serde_json::from_value(value).map_err(json_bug)
}

/// Browser options for `navigator.credentials.get`. The library's random
/// challenge is replaced with the mandate hash before the JSON is returned.
/// Field path in webauthn-rs 0.6: `publicKey.challenge`, base64url.
pub(crate) fn ceremony_with_challenge(
    ceremony: &RequestChallengeResponse,
    challenge: &[u8],
) -> Result<String, AuthError> {
    let mut value = serde_json::to_value(ceremony).map_err(json_bug)?;
    let slot = value
        .get_mut("publicKey")
        .and_then(|options| options.get_mut("challenge"))
        .ok_or_else(|| {
            tracing::error!("authentication ceremony has no publicKey.challenge");
            AuthError::Internal
        })?;
    *slot = serde_json::Value::String(URL_SAFE_NO_PAD.encode(challenge));
    serde_json::to_string(&value).map_err(json_bug)
}

pub(crate) fn check_assertion_fields(
    credential_id: &str,
    authenticator_data: &[u8],
    client_data_json: &[u8],
    signature: &[u8],
) -> Result<(), AuthError> {
    if credential_id.is_empty()
        || authenticator_data.is_empty()
        || client_data_json.is_empty()
        || signature.is_empty()
        || authenticator_data.len() > MAX_ASSERTION_FIELD_BYTES
        || client_data_json.len() > MAX_ASSERTION_FIELD_BYTES
        || signature.len() > MAX_ASSERTION_FIELD_BYTES
    {
        return Err(AuthError::InvalidArgument);
    }
    Ok(())
}

/// Q13 document for `intent.mandates.passkey_signature`. Each field is base64url
/// without padding. Chunk I2 stores this string as jsonb after a successful
/// [`super::Auth::verify_mandate_assertion`].
pub fn passkey_signature_json(
    credential_id: &str,
    authenticator_data: &[u8],
    client_data_json: &[u8],
    signature: &[u8],
) -> Result<String, AuthError> {
    check_assertion_fields(
        credential_id,
        authenticator_data,
        client_data_json,
        signature,
    )?;
    let raw = decode_credential_id(credential_id).map_err(|_| AuthError::InvalidArgument)?;
    let credential_id = credential_id_text(&raw).map_err(|_| AuthError::InvalidArgument)?;
    let value = serde_json::json!({
        "credential_id": credential_id,
        "authenticator_data": URL_SAFE_NO_PAD.encode(authenticator_data),
        "client_data_json": URL_SAFE_NO_PAD.encode(client_data_json),
        "signature": URL_SAFE_NO_PAD.encode(signature),
    });
    serde_json::to_string(&value).map_err(json_bug)
}

pub(crate) fn assertion_credential(
    credential_id: &str,
    authenticator_data: &[u8],
    client_data_json: &[u8],
    signature: &[u8],
) -> Result<PublicKeyCredential, AuthError> {
    let raw = decode_credential_id(credential_id)?;
    let id = credential_id_text(&raw)?;
    let body = serde_json::json!({
        "id": id,
        "rawId": id,
        "type": "public-key",
        "response": {
            "clientDataJSON": URL_SAFE_NO_PAD.encode(client_data_json),
            "authenticatorData": URL_SAFE_NO_PAD.encode(authenticator_data),
            "signature": URL_SAFE_NO_PAD.encode(signature),
        }
    });
    serde_json::from_value(body).map_err(|err| {
        tracing::warn!(error = %err, "mandate assertion is not a public key credential");
        AuthError::VerificationFailed
    })
}

pub(crate) fn webauthn_failed(err: WebauthnError) -> AuthError {
    if matches!(err, WebauthnError::CredentialPossibleCompromise) {
        tracing::warn!("passkey sign count rejected by webauthn-rs");
        AuthError::SignCountRejected
    } else {
        tracing::warn!(error = %err, "passkey ceremony rejected");
        AuthError::VerificationFailed
    }
}

pub(crate) fn require_challenge(challenge: &[u8]) -> Result<(), AuthError> {
    if challenge.len() != MANDATE_CHALLENGE_LEN {
        return Err(AuthError::InvalidArgument);
    }
    Ok(())
}

pub(crate) fn parse_origin(origin: &str) -> Result<Url, AuthError> {
    Url::parse(origin).map_err(|_| AuthError::InvalidConfig)
}

fn json_bug(err: impl std::fmt::Display) -> AuthError {
    tracing::error!(error = %err, "passkey json shape was not the webauthn-rs 0.6 document");
    AuthError::Internal
}
