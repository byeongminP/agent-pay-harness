use chrono::{DateTime, Utc};
use core_types::{EventType, IdempotencyError, OpaqueId, PurchaseId, ScopeKind};
use sqlx::PgPool;

use crate::db::connect;
use crate::error::EventLogError;

/// One row of `intent.events`. `seq` starts at 1 and has no gaps for a purchase.
#[derive(Debug, Clone, PartialEq)]
pub struct EventRecord {
    pub purchase_id: PurchaseId,
    pub seq: i64,
    pub idem_key: String,
    pub event_type: EventType,
    pub payload: serde_json::Value,
    pub at: DateTime<Utc>,
}

/// Result of an append. `inserted` is false when `idem_key` was already stored.
#[derive(Debug, Clone, PartialEq)]
pub struct AppendResult {
    pub event: EventRecord,
    pub inserted: bool,
}

/// What the side effect returned after the event row was committed.
#[derive(Debug)]
pub struct ActionOutcome<T> {
    pub appended: AppendResult,
    pub value: T,
}

/// Inputs for `EventType::idem_key`. The key is never taken from the caller.
#[derive(Debug, Clone)]
pub struct AppendRequest {
    pub purchase_id: PurchaseId,
    pub event_type: EventType,
    pub attempt_no: u32,
    pub external_id: Option<String>,
    pub payload: serde_json::Value,
}

impl AppendRequest {
    pub fn new(purchase_id: PurchaseId, event_type: EventType) -> Self {
        Self {
            purchase_id,
            event_type,
            attempt_no: 1,
            external_id: None,
            payload: serde_json::json!({}),
        }
    }

    pub fn attempt(mut self, attempt_no: u32) -> Self {
        self.attempt_no = attempt_no;
        self
    }

    pub fn external_id(mut self, external_id: impl Into<String>) -> Self {
        self.external_id = Some(external_id.into());
        self
    }

    pub fn payload(mut self, payload: serde_json::Value) -> Self {
        self.payload = payload;
        self
    }
}

/// Append-only log for `intent.events`, using the `intent_app` role.
#[derive(Clone)]
pub struct PgEventLog {
    pool: PgPool,
}

impl PgEventLog {
    pub async fn connect(database_url: &str) -> Result<Self, EventLogError> {
        Ok(Self {
            pool: connect(database_url).await?,
        })
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Insert the event if `idem_key` is new. The purchase row is locked so `seq` is gapless.
    ///
    /// A repeat of the same key returns the stored row and does not allocate a seq.
    pub async fn append(&self, request: AppendRequest) -> Result<AppendResult, EventLogError> {
        let idem_key = request.event_type.idem_key(
            &request.purchase_id,
            request.attempt_no,
            request.external_id.as_deref(),
        )?;
        if request.event_type.scope_kind() == ScopeKind::PerExternalId {
            let external = request
                .external_id
                .as_deref()
                .ok_or(IdempotencyError::External)?;
            OpaqueId::parse(external)?;
        }

        let mut tx = self.pool.begin().await?;
        let locked: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM intent.purchases WHERE purchase_id = $1 FOR UPDATE")
                .bind(request.purchase_id.as_str())
                .fetch_optional(&mut *tx)
                .await?;
        if locked.is_none() {
            tx.rollback().await?;
            return Err(EventLogError::NotFound);
        }

        if let Some(event) = load_event(&mut tx, request.purchase_id.as_str(), &idem_key).await? {
            tx.commit().await?;
            return Ok(AppendResult {
                event,
                inserted: false,
            });
        }

        let max_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0) FROM intent.events WHERE purchase_id = $1",
        )
        .bind(request.purchase_id.as_str())
        .fetch_one(&mut *tx)
        .await?;
        let seq = max_seq.checked_add(1).ok_or(EventLogError::SeqOverflow)?;

        let returned: Option<(i64, DateTime<Utc>)> = sqlx::query_as(
            "INSERT INTO intent.events (purchase_id, seq, idem_key, type, payload)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (purchase_id, idem_key) DO NOTHING
             RETURNING seq, at",
        )
        .bind(request.purchase_id.as_str())
        .bind(seq)
        .bind(&idem_key)
        .bind(request.event_type.as_str())
        .bind(sqlx::types::Json(&request.payload))
        .fetch_optional(&mut *tx)
        .await?;

        let (event, inserted) = if let Some((_seq, at)) = returned {
            (
                EventRecord {
                    purchase_id: request.purchase_id,
                    seq,
                    idem_key,
                    event_type: request.event_type,
                    payload: request.payload,
                    at,
                },
                true,
            )
        } else {
            let event = load_event(&mut tx, request.purchase_id.as_str(), &idem_key)
                .await?
                .ok_or(EventLogError::NotFound)?;
            (event, false)
        };
        tx.commit().await?;
        Ok(AppendResult { event, inserted })
    }

    /// Commit the event, then run `action`.
    ///
    /// The action runs for a fresh insert and for a replay. A crash between the
    /// commit and the side effect leaves the event in place, and the next call
    /// builds the same `idem_key` and runs the action again. The action must be
    /// safe to repeat (the issuer and store keys are deterministic).
    pub async fn append_before_action<T, F, Fut>(
        &self,
        request: AppendRequest,
        action: F,
    ) -> Result<ActionOutcome<T>, EventLogError>
    where
        F: FnOnce(AppendResult) -> Fut,
        Fut: std::future::Future<Output = Result<T, EventLogError>>,
    {
        let appended = self.append(request).await?;
        let idem_key = appended.event.idem_key.clone();
        let inserted = appended.inserted;
        match action(appended.clone()).await {
            Ok(value) => Ok(ActionOutcome { appended, value }),
            Err(err) => {
                tracing::error!(
                    %idem_key,
                    inserted,
                    %err,
                    "side effect failed after the event was written"
                );
                Err(err)
            }
        }
    }

    pub async fn events_after(
        &self,
        purchase_id: &PurchaseId,
        after_seq: i64,
    ) -> Result<Vec<EventRecord>, EventLogError> {
        let after_seq = after_seq.max(0);
        let rows = sqlx::query(
            "SELECT purchase_id, seq, idem_key, type, payload, at
             FROM intent.events
             WHERE purchase_id = $1 AND seq > $2
             ORDER BY seq ASC",
        )
        .bind(purchase_id.as_str())
        .bind(after_seq)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(event_from_row).collect()
    }

    pub async fn last_event(
        &self,
        purchase_id: &PurchaseId,
    ) -> Result<Option<EventRecord>, EventLogError> {
        let row = sqlx::query(
            "SELECT purchase_id, seq, idem_key, type, payload, at
             FROM intent.events
             WHERE purchase_id = $1
             ORDER BY seq DESC
             LIMIT 1",
        )
        .bind(purchase_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(event_from_row).transpose()
    }
}

async fn load_event(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    purchase_id: &str,
    idem_key: &str,
) -> Result<Option<EventRecord>, EventLogError> {
    let row = sqlx::query(
        "SELECT purchase_id, seq, idem_key, type, payload, at
         FROM intent.events
         WHERE purchase_id = $1 AND idem_key = $2",
    )
    .bind(purchase_id)
    .bind(idem_key)
    .fetch_optional(&mut **tx)
    .await?;
    row.as_ref().map(event_from_row).transpose()
}

fn event_from_row(row: &sqlx::postgres::PgRow) -> Result<EventRecord, EventLogError> {
    use sqlx::Row;
    let purchase_raw: String = row.try_get("purchase_id")?;
    let type_raw: String = row.try_get("type")?;
    let payload: sqlx::types::Json<serde_json::Value> = row.try_get("payload")?;
    Ok(EventRecord {
        purchase_id: PurchaseId::parse(&purchase_raw)?,
        seq: row.try_get("seq")?,
        idem_key: row.try_get("idem_key")?,
        event_type: EventType::parse(&type_raw)
            .ok_or_else(|| EventLogError::UnknownEventType(type_raw))?,
        payload: payload.0,
        at: row.try_get("at")?,
    })
}
