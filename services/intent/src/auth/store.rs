use async_trait::async_trait;
use tokio_postgres::error::SqlState;

use super::error::AuthError;

/// One row of `intent.passkey_credentials`.
///
/// `public_key` is the UTF-8 JSON of a webauthn-rs `Passkey`, not a bare COSE
/// key. The frozen table has no other column for the attestation and flags the
/// library needs in order to verify a later assertion. `sign_count` is the
/// counter the clone check reads, and it is written in the same statement as
/// `public_key`.
#[derive(Debug, Clone)]
pub struct CredentialRecord {
    pub credential_id: String,
    pub public_key: Vec<u8>,
    pub sign_count: i64,
}

/// Persistence for `intent.users` and `intent.passkey_credentials`.
///
/// Chunk D's event log is not used here. Registration and login are not
/// purchase events, and C0 did not publish a durability trait.
#[async_trait]
pub trait AuthStore: Send + Sync {
    async fn insert_user(&self, user_id: &str, display_name: &str) -> Result<(), AuthError>;

    async fn insert_credential(
        &self,
        user_id: &str,
        credential_id: &str,
        public_key: &[u8],
        sign_count: i64,
    ) -> Result<(), AuthError>;

    async fn credentials_for_user(&self, user_id: &str)
        -> Result<Vec<CredentialRecord>, AuthError>;

    /// Set `public_key` and `sign_count` only when the counter rule accepts
    /// `presented` against the stored counter. Returns whether that row changed.
    ///
    /// The predicate matches [`super::sign_count_accepted`]: both sides zero, or
    /// `presented` strictly greater. Postgres rechecks `WHERE` under
    /// `READ COMMITTED`, so two overlapping assertions cannot both commit.
    async fn commit_sign_count(
        &self,
        user_id: &str,
        credential_id: &str,
        public_key: &[u8],
        presented: i64,
    ) -> Result<bool, AuthError>;
}

/// `deadpool_postgres` pool for the `intent_app` role.
///
/// Compose Postgres has no TLS, so the integration binary connects with `NoTls`.
/// A pooled client is checked out per query so a dropped connection does not
/// permanently break passkey registration and mandate signing.
#[derive(Clone)]
pub struct PostgresAuthStore {
    pool: deadpool_postgres::Pool,
}

impl PostgresAuthStore {
    pub fn new(pool: deadpool_postgres::Pool) -> Self {
        Self { pool }
    }

    async fn client(&self) -> Result<deadpool_postgres::Object, AuthError> {
        self.pool.get().await.map_err(|err| {
            tracing::warn!(error = %err, "auth database unavailable");
            AuthError::Unavailable
        })
    }
}

#[async_trait]
impl AuthStore for PostgresAuthStore {
    async fn insert_user(&self, user_id: &str, display_name: &str) -> Result<(), AuthError> {
        let client = self.client().await?;
        client
            .execute(
                "INSERT INTO intent.users (user_id, display_name) VALUES ($1, $2)",
                &[&user_id, &display_name],
            )
            .await
            .map_err(map_db)?;
        Ok(())
    }

    async fn insert_credential(
        &self,
        user_id: &str,
        credential_id: &str,
        public_key: &[u8],
        sign_count: i64,
    ) -> Result<(), AuthError> {
        let client = self.client().await?;
        client
            .execute(
                "INSERT INTO intent.passkey_credentials
                    (credential_id, user_id, public_key, sign_count)
                 VALUES ($1, $2, $3, $4)",
                &[&credential_id, &user_id, &public_key, &sign_count],
            )
            .await
            .map_err(|err| {
                if err.code() == Some(&SqlState::UNIQUE_VIOLATION) {
                    tracing::warn!("passkey credential id is already registered");
                    AuthError::CredentialAlreadyRegistered
                } else {
                    map_db(err)
                }
            })?;
        Ok(())
    }

    async fn credentials_for_user(
        &self,
        user_id: &str,
    ) -> Result<Vec<CredentialRecord>, AuthError> {
        tracing::debug!(user_id, "credentials_for_user");
        let client = self.client().await?;
        let user_id_owned = user_id.to_string();
        let rows = client
            .query(
                "SELECT credential_id, public_key, sign_count
                 FROM intent.passkey_credentials
                 WHERE user_id = $1
                 ORDER BY credential_id",
                &[&user_id_owned],
            )
            .await
            .map_err(|err| {
                tracing::warn!(error = %err, user_id = %user_id_owned, "credentials_for_user failed");
                map_db(err)
            })?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let public_key: Vec<u8> = row.try_get(1).map_err(|err| {
                tracing::warn!(error = %err, "public_key column");
                AuthError::Internal
            })?;
            out.push(CredentialRecord {
                credential_id: row.get(0),
                public_key,
                sign_count: row.get(2),
            });
        }
        Ok(out)
    }

    async fn commit_sign_count(
        &self,
        user_id: &str,
        credential_id: &str,
        public_key: &[u8],
        presented: i64,
    ) -> Result<bool, AuthError> {
        let client = self.client().await?;
        tracing::debug!(
            user_id,
            credential_id,
            public_key_len = public_key.len(),
            presented,
            "commit_sign_count"
        );
        // `$4 = 0` makes Postgres describe $4 as int4; Rust passes i64 (bigint
        // column). Cast so the binder accepts i64. Bind bytea via decode(hex)
        // because UPDATE bytea params can Describe as UNKNOWN.
        let pk_hex = hex::encode(public_key);
        let credential_id = credential_id.to_string();
        let user_id = user_id.to_string();
        let updated = client
            .execute(
                "UPDATE intent.passkey_credentials
                 SET public_key = decode($3, 'hex'), sign_count = $4::bigint
                 WHERE credential_id = $1
                   AND user_id = $2
                   AND ((sign_count = 0 AND $4::bigint = 0) OR ($4::bigint > sign_count))",
                &[&credential_id, &user_id, &pk_hex, &presented],
            )
            .await
            .map_err(|err| {
                tracing::warn!(error = %err, "commit_sign_count failed");
                map_db(err)
            })?;
        match updated {
            1 => Ok(true),
            0 => Ok(false),
            _ => {
                tracing::error!(updated, "sign count update touched more than one row");
                Err(AuthError::Internal)
            }
        }
    }
}

fn map_db(err: tokio_postgres::Error) -> AuthError {
    if err.code().is_none() {
        tracing::warn!(error = %err, "auth database unavailable");
        AuthError::Unavailable
    } else if err.code() == Some(&SqlState::FOREIGN_KEY_VIOLATION) {
        AuthError::NotFound
    } else {
        tracing::warn!(sqlstate = ?err.code(), "auth query failed");
        AuthError::Internal
    }
}
