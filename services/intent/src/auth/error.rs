/// Failures from registration, login, and mandate assertion checks.
///
/// Messages stay generic. The WebAuthn library error is logged and is not
/// copied into this type, so a gRPC status cannot echo ceremony details.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("invalid argument")]
    InvalidArgument,
    /// `WEBAUTHN_RP_ID` / `WEBAUTHN_RP_ORIGIN` / `WEBAUTHN_RP_NAME` is empty or
    /// the relying party id is not an effective domain of the origin.
    #[error("invalid webauthn configuration")]
    InvalidConfig,
    #[error("not found")]
    NotFound,
    #[error("passkey verification failed")]
    VerificationFailed,
    /// The authenticator counter did not move forward. See [`crate::sign_count_accepted`].
    #[error("sign count did not advance")]
    SignCountRejected,
    /// This credential id is already stored for some user. It is not attached again.
    #[error("credential already registered")]
    CredentialAlreadyRegistered,
    #[error("database unavailable")]
    Unavailable,
    #[error("internal error")]
    Internal,
}

/// gRPC status name the intent server should use for [`AuthError`].
///
/// `InvalidConfig` is a process-start failure. If it surfaces on an RPC, it is
/// `internal` so the client is not told the server is misconfigured.
pub fn grpc_status(err: &AuthError) -> &'static str {
    match err {
        AuthError::InvalidArgument => "invalid_argument",
        AuthError::NotFound => "not_found",
        AuthError::VerificationFailed | AuthError::SignCountRejected => "unauthenticated",
        AuthError::CredentialAlreadyRegistered => "already_exists",
        AuthError::Unavailable => "unavailable",
        AuthError::InvalidConfig | AuthError::Internal => "internal",
    }
}
