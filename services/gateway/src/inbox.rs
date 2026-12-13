//! Async Stripe webhooks. `LocalInbox` is the stand-in for chunk D's eventlog
//! inbox helpers: one transaction inserts `processed_webhooks` and, for an
//! issuing authorization event, sets `final_status` from the object.

use crate::db::{self, PgPool, WebhookAccept};
use crate::respond::HttpReply;
use crate::stripe::{self, WebhookEvent};
use chrono::Utc;
use faults::FaultPoint;

pub struct LocalInbox;

impl LocalInbox {
    pub async fn accept(db: &PgPool, event: &WebhookEvent) -> Result<WebhookAccept, db::DbError> {
        let mut conn = db.get().await?;
        let updates = stripe::updates_authorization(&event.event_type);
        db::accept_webhook(
            &mut conn,
            &event.event_id,
            &event.event_type,
            event.authorization_id.as_deref(),
            event.status.as_deref(),
            updates,
        )
        .await
    }
}

pub async fn handle(
    db: &PgPool,
    secret: Option<&str>,
    body: &[u8],
    signature: Option<&str>,
) -> HttpReply {
    if let Some(secret) = secret {
        if let Err(err) = stripe::verify(secret, signature, body, Utc::now().timestamp()) {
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
    if let Err(dropped) = faults::hit(FaultPoint::GatewayWebhookInbox).await {
        tracing::warn!(event_id = %event.event_id, error = %dropped, "webhook inbox dropped");
        return HttpReply::Unavailable;
    }
    match LocalInbox::accept(db, &event).await {
        Ok(WebhookAccept::Processed | WebhookAccept::Duplicate) => {
            tracing::info!(event_id = %event.event_id, event_type = %event.event_type, "webhook inbox");
            HttpReply::EmptyOk
        }
        Ok(WebhookAccept::AuthorizationNotRecorded) => {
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
