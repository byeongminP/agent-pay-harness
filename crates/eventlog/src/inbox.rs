use std::future::Future;
use std::pin::Pin;

use core_types::OpaqueId;
use faults::{hit, FaultPoint};
use sqlx::{PgPool, Postgres, Transaction};

use crate::db::connect;
use crate::error::EventLogError;

/// `gateway.processed_webhooks`, used by the gateway role.
///
/// A duplicate `event_id` is ignored. The first delivery applies the object's
/// current status inside the same transaction as the inbox insert. Arrival
/// order is not a state transition: callers write the status on the object,
/// they do not fold a sequence of deltas.
#[derive(Clone)]
pub struct PgInbox {
    pool: PgPool,
}

#[derive(Debug)]
pub enum InboxOutcome<T> {
    Applied(T),
    Duplicate,
}

/// Open inbox transaction. Commit happens in `process_new` after `apply` returns.
pub struct InboxTx {
    tx: Transaction<'static, Postgres>,
}

/// Row in `gateway.authorizations` as the inbox reads it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationFinal {
    pub final_status: Option<String>,
}

impl PgInbox {
    pub async fn connect(database_url: &str) -> Result<Self, EventLogError> {
        Ok(Self {
            pool: connect(database_url).await?,
        })
    }

    /// Insert `event_id` and run `apply` in one transaction.
    ///
    /// `apply` is not called for a duplicate. On error or a fault drop, the
    /// insert rolls back so the webhook can be retried. `gateway:webhook_inbox`
    /// fires after `apply` returns and before commit.
    pub async fn process_new<T, F>(
        &self,
        event_id: &str,
        event_type: &str,
        apply: F,
    ) -> Result<InboxOutcome<T>, EventLogError>
    where
        F: for<'a> FnOnce(
            &'a mut InboxTx,
        )
            -> Pin<Box<dyn Future<Output = Result<T, EventLogError>> + Send + 'a>>,
    {
        validate_event_id(event_id)?;
        validate_event_type(event_type)?;
        let Some(tx) = self.insert_new(event_id, event_type).await? else {
            return Ok(InboxOutcome::Duplicate);
        };
        let mut session = InboxTx { tx };
        match apply(&mut session).await {
            Ok(value) => {
                commit_inbox(session.tx).await?;
                Ok(InboxOutcome::Applied(value))
            }
            Err(err) => {
                if let Err(rollback_err) = session.tx.rollback().await {
                    tracing::error!(%rollback_err, "inbox rollback failed");
                }
                Err(err)
            }
        }
    }

    /// Dedup the webhook and set `authorizations.final_status` to the object's
    /// current status. The column is overwritten for this new event id.
    pub async fn record_final_status(
        &self,
        event_id: &str,
        event_type: &str,
        authorization_id: &str,
        final_status: &str,
    ) -> Result<InboxOutcome<()>, EventLogError> {
        validate_status(final_status)?;
        OpaqueId::parse(authorization_id)?;
        let authorization_id = authorization_id.to_string();
        let final_status = final_status.to_string();
        self.process_new(event_id, event_type, move |tx| {
            Box::pin(async move {
                tx.set_final_status(&authorization_id, &final_status)
                    .await?;
                Ok(())
            })
        })
        .await
    }

    pub async fn already_processed(&self, event_id: &str) -> Result<bool, EventLogError> {
        validate_event_id(event_id)?;
        let found: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM gateway.processed_webhooks WHERE event_id = $1")
                .bind(event_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(found.is_some())
    }

    pub async fn authorization_final(
        &self,
        authorization_id: &str,
    ) -> Result<Option<AuthorizationFinal>, EventLogError> {
        OpaqueId::parse(authorization_id)?;
        let status: Option<Option<String>> = sqlx::query_scalar(
            "SELECT final_status FROM gateway.authorizations WHERE authorization_id = $1",
        )
        .bind(authorization_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(status.map(|final_status| AuthorizationFinal { final_status }))
    }

    async fn insert_new(
        &self,
        event_id: &str,
        event_type: &str,
    ) -> Result<Option<Transaction<'static, Postgres>>, EventLogError> {
        let mut tx = self.pool.begin().await?;
        let inserted: Option<String> = sqlx::query_scalar(
            "INSERT INTO gateway.processed_webhooks (event_id, type)
             VALUES ($1, $2)
             ON CONFLICT (event_id) DO NOTHING
             RETURNING event_id",
        )
        .bind(event_id)
        .bind(event_type)
        .fetch_optional(&mut *tx)
        .await?;
        if inserted.is_none() {
            tx.rollback().await?;
            return Ok(None);
        }
        Ok(Some(tx))
    }
}

impl InboxTx {
    /// Set the issuer's current status. Does not append a history of arrivals.
    pub async fn set_final_status(
        &mut self,
        authorization_id: &str,
        final_status: &str,
    ) -> Result<(), EventLogError> {
        OpaqueId::parse(authorization_id)?;
        validate_status(final_status)?;
        let updated = sqlx::query(
            "UPDATE gateway.authorizations
             SET final_status = $2
             WHERE authorization_id = $1",
        )
        .bind(authorization_id)
        .bind(final_status)
        .execute(&mut *self.tx)
        .await?
        .rows_affected();
        if updated != 1 {
            return Err(EventLogError::AuthorizationNotFound);
        }
        Ok(())
    }
}

async fn commit_inbox(tx: Transaction<'static, Postgres>) -> Result<(), EventLogError> {
    if let Err(dropped) = hit(FaultPoint::GatewayWebhookInbox).await {
        let _ = tx.rollback().await;
        return Err(EventLogError::Fault(dropped));
    }
    tx.commit().await?;
    Ok(())
}

fn validate_event_id(event_id: &str) -> Result<(), EventLogError> {
    OpaqueId::parse(event_id)
        .map(|_| ())
        .map_err(|_| EventLogError::BadEventId)
}

fn validate_event_type(event_type: &str) -> Result<(), EventLogError> {
    if event_type.is_empty()
        || event_type.len() > 128
        || event_type
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(EventLogError::BadEventTypeName);
    }
    Ok(())
}

fn validate_status(final_status: &str) -> Result<(), EventLogError> {
    if final_status.is_empty()
        || final_status.len() > 64
        || final_status
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(EventLogError::BadStatus);
    }
    Ok(())
}
