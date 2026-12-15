//! Software passkey client. Spec §2 and §10: assertions come from
//! `webauthn-authenticator-rs` (`SoftPasskey`), not from a browser.

use anyhow::{anyhow, Context, Result};
use base64::Engine;
use serde_json::Value;
use webauthn_authenticator_rs::prelude::{
    CreationChallengeResponse, RegisterPublicKeyCredential, RequestChallengeResponse, Url,
    WebauthnAuthenticator,
};
use webauthn_authenticator_rs::softpasskey::SoftPasskey;
use webauthn_rs_proto::{
    AllowCredentials, AttestationConveyancePreference, AuthenticatorSelectionCriteria,
    PubKeyCredParams, PublicKeyCredential, PublicKeyCredentialCreationOptions,
    PublicKeyCredentialRequestOptions, RelyingParty, ResidentKeyRequirement, User,
    UserVerificationPolicy,
};

const DEFAULT_ORIGIN: &str = "http://localhost:3000";
const DEFAULT_RP_ID: &str = "localhost";
const ENROLL_CHALLENGE: [u8; 32] = [0x11; 32];

/// WebAuthn assertion in the shape `SignMandate` carries (spec §4, QUESTIONS Q13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasskeyAssertion {
    /// Base64url credential id, without padding.
    pub credential_id: String,
    pub authenticator_data: Vec<u8>,
    pub client_data_json: Vec<u8>,
    pub signature: Vec<u8>,
}

impl PasskeyAssertion {
    fn from_credential(cred: &PublicKeyCredential) -> Self {
        Self {
            credential_id: cred.id.clone(),
            authenticator_data: cred.response.authenticator_data.as_ref().to_vec(),
            client_data_json: cred.response.client_data_json.as_ref().to_vec(),
            signature: cred.response.signature.as_ref().to_vec(),
        }
    }
}

/// In-process software authenticator for registration, login, and mandate signing.
pub struct SoftwarePasskey {
    authenticator: WebauthnAuthenticator<SoftPasskey>,
    origin: Url,
    rp_id: String,
    credential_id: Option<Vec<u8>>,
}

impl SoftwarePasskey {
    /// `http://localhost:3000` and relying party id `localhost`.
    /// Override with `WEBAUTHN_ORIGIN` and `WEBAUTHN_RP_ID`.
    pub fn from_env() -> Result<Self> {
        let origin =
            std::env::var("WEBAUTHN_ORIGIN").unwrap_or_else(|_| DEFAULT_ORIGIN.to_string());
        let rp_id = std::env::var("WEBAUTHN_RP_ID").unwrap_or_else(|_| DEFAULT_RP_ID.to_string());
        Self::new(&origin, &rp_id)
    }

    pub fn new(origin: &str, rp_id: &str) -> Result<Self> {
        let origin = Url::parse(origin).with_context(|| format!("origin {origin}"))?;
        if rp_id.is_empty() {
            return Err(anyhow!("relying party id is empty"));
        }
        Ok(Self {
            // falsify_uv: ceremonies that require user verification still complete unattended.
            authenticator: WebauthnAuthenticator::new(SoftPasskey::new(true)),
            origin,
            rp_id: rp_id.to_string(),
            credential_id: None,
        })
    }

    pub fn origin(&self) -> &str {
        self.origin.as_str()
    }

    pub fn rp_id(&self) -> &str {
        &self.rp_id
    }

    /// Register from a webauthn-rs `CreationChallengeResponse` JSON body.
    /// Returns the credential JSON for `FinishRegistration`.
    pub fn register_ceremony(&mut self, ceremony_json: &str) -> Result<String> {
        let options: CreationChallengeResponse = serde_json::from_str(ceremony_json)
            .context("ceremony JSON is not a webauthn-rs CreationChallengeResponse")?;
        let cred = self
            .authenticator
            .do_registration(self.origin.clone(), options)
            .map_err(|err| anyhow!("registration failed: {err}"))?;
        self.remember(&cred);
        serde_json::to_string(&cred).context("serialize registration")
    }

    /// Sign `challenge` (the raw mandate-hash bytes) with the enrolled credential.
    pub fn sign_challenge(&mut self, challenge: &[u8]) -> Result<PasskeyAssertion> {
        if challenge.is_empty() {
            return Err(anyhow!("WebAuthn challenge is empty"));
        }
        let Some(credential_id) = self.credential_id.clone() else {
            return Err(anyhow!("no passkey credential enrolled"));
        };
        let options = RequestChallengeResponse {
            public_key: PublicKeyCredentialRequestOptions {
                challenge: challenge.to_vec().into(),
                timeout: Some(60_000),
                rp_id: self.rp_id.clone(),
                allow_credentials: vec![AllowCredentials {
                    type_: "public-key".into(),
                    id: credential_id.into(),
                    transports: None,
                }],
                // Must be Required: SoftPasskey only sets the UV flag when the
                // ceremony asks for it, and intent's verifier requires UV.
                user_verification: UserVerificationPolicy::Required,
                hints: None,
                extensions: None,
            },
            mediation: None,
        };
        let cred = self
            .authenticator
            .do_authentication(self.origin.clone(), options)
            .map_err(|err| anyhow!("mandate signature failed: {err}"))?;
        let assertion = PasskeyAssertion::from_credential(&cred);
        if assertion.authenticator_data.len() < 37 || assertion.signature.is_empty() {
            return Err(anyhow!("authenticator returned an empty assertion"));
        }
        Ok(assertion)
    }

    fn remember(&mut self, cred: &RegisterPublicKeyCredential) {
        self.credential_id = Some(cred.raw_id.as_ref().to_vec());
    }
}

pub fn challenge_b64url(raw: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
}
