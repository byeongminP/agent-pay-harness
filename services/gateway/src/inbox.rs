//! Async Stripe webhooks through `eventlog::PgInbox`.
//!
//! The inbox insert and the `final_status` update commit together. A duplicate
//! event id is ignored. If the authorization row is not stored yet, the insert
//! rolls back so the issuer can retry.

use crate::respond::HttpReply;
use crate::stripe::{self, WebhookEvent};
use chrono::Utc;
use eventlog::{EventLogError, PgInbox};
use std::time::Duration;

pub async fn handle(
    inbox: &PgInbox,
    secret: Option<&str>,
    tolerance: Duration,
    body: &[u8],
    signature: Option<&str>,
) -> HttpReply {
    if let Some(secret) = secret {
        if let Err(err) = stripe::verify(secret, signature, body, Utc::now().timestamp(), tolerance)
        {
            tracing::warn!(error = ?err, "rejected webhook signature");
            return HttpReply::BadRequest;
        }
    }
    let event = match stripe::parse_webhook(body) {
        Ok(event) => event,
        Err(()) => return HttpReply::BadRequest,
    };
    if stripe::updates_authorization(&event.event_type)
        && (event.authorization_id.is_none() || event.status.is_none())
    {
        return HttpReply::BadRequest;
    }
    match accept(inbox, &event).await {
        Ok(()) => {
            tracing::info!(
                event_id = %event.event_id,
                event_type = %event.event_type,
                "webhook inbox"
            );
            HttpReply::EmptyOk
        }
        Err(EventLogError::AuthorizationNotFound) => {
            tracing::info!(
                event_id = %event.event_id,
                authorization_id = event.authorization_id.as_deref().unwrap_or(""),
                "webhook waiting for authorization row"
            );
            HttpReply::Unavailable
        }
        Err(err) => {
            tracing::warn!(event_id = %event.event_id, error = %err, "webhook inbox failed");
            HttpReply::Unavailable
        }
    }
}

async fn accept(inbox: &PgInbox, event: &WebhookEvent) -> Result<(), EventLogError> {
    if stripe::updates_authorization(&event.event_type) {
        let authorization_id = event.authorization_id.as_deref().unwrap_or("");
        let status = event.status.as_deref().unwrap_or("");
        inbox
            .record_final_status(&event.event_id, &event.event_type, authorization_id, status)
            .await?;
        return Ok(());
    }
    inbox
        .process_new(&event.event_id, &event.event_type, |_tx| {
            Box::pin(async { Ok(()) })
        })
        .await?;
    Ok(())
}
