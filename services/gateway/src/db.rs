//! Postgres access for the gateway.
//!
//! The only `intent` object queried here is `intent.card_mandates`. Every
//! statement runs under a 300ms server-side `statement_timeout`. The client
//! waits slightly longer so it observes that cancellation instead of racing it.

use chrono::{DateTime, Utc};
use core_types::{Arm, ReasonCode, GATEWAY_DB_BUDGET};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, NoTls, Row};

/// Slack so the client receives the server's statement-timeout error.
const CLIENT_QUERY_WAIT: Duration = Duration::from_millis(500);

fn session_setup() -> String {
    format!(
        "SET application_name = 'harness-gateway'; \
         SET statement_timeout = '{}ms'; \
         SET idle_in_transaction_session_timeout = '2s'",
        GATEWAY_DB_BUDGET.as_millis()
    )
}

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database query timed out")]
    Timeout,
    #[error("unique violation on {constraint}")]
    Unique { constraint: String },
    #[error("database unavailable")]
    Unavailable(String),
}

#[derive(Clone)]
pub struct PgPool {
    inner: Arc<Inner>,
}

struct Inner {
    url: String,
    idle: std::sync::Mutex<Vec<Client>>,
    permits: Arc<Semaphore>,
}

pub struct Pooled {
    client: Option<Client>,
    broken: bool,
    inner: Arc<Inner>,
    _permit: OwnedSemaphorePermit,
}

impl Drop for Pooled {
    fn drop(&mut self) {
        if self.broken {
            return;
        }
        if let Some(client) = self.client.take() {
            let mut idle = self
                .inner
                .idle
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            idle.push(client);
        }
    }
}

impl PgPool {
    pub fn new(url: String) -> Self {
        Self {
            inner: Arc::new(Inner {
                url,
                idle: std::sync::Mutex::new(Vec::new()),
                permits: Arc::new(Semaphore::new(8)),
            }),
        }
    }

    pub async fn wait_ready(&self) -> Result<(), DbError> {
        let mut last = DbError::Unavailable("no attempt".into());
        for attempt in 1..=30 {
            match self.get().await {
                Ok(mut conn) => {
                    assert_access(&mut conn).await?;
                    tracing::info!("gateway schema checks passed");
                    return Ok(());
                }
                Err(err) => {
                    last = err;
                    if attempt == 30 {
                        break;
                    }
                    tracing::warn!(attempt, "waiting for postgres");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
        Err(last)
    }

    pub async fn get(&self) -> Result<Pooled, DbError> {
        let permit = tokio::time::timeout(
            CLIENT_QUERY_WAIT,
            Arc::clone(&self.inner.permits).acquire_owned(),
        )
        .await
        .map_err(|_| DbError::Timeout)?
        .map_err(|_| DbError::Unavailable("pool closed".into()))?;
        let client = if let Some(existing) = self.take_idle() {
            if ping(&existing).await.is_ok() {
                existing
            } else {
                connect(&self.inner.url).await?
            }
        } else {
            connect(&self.inner.url).await?
        };
        Ok(Pooled {
            client: Some(client),
            broken: false,
            inner: Arc::clone(&self.inner),
            _permit: permit,
        })
    }

    fn take_idle(&self) -> Option<Client> {
        self.inner
            .idle
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .pop()
    }
}

impl Pooled {
    pub fn break_conn(&mut self) {
        self.broken = true;
    }

    pub async fn query(
        &mut self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, DbError> {
        let result = {
            let Some(client) = self.client.as_mut() else {
                self.broken = true;
                return Err(DbError::Unavailable("connection closed".into()));
            };
            tokio::time::timeout(CLIENT_QUERY_WAIT, client.query(sql, params)).await
        };
        self.finish(result)
    }

    pub async fn execute(
        &mut self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, DbError> {
        let result = {
            let Some(client) = self.client.as_mut() else {
                self.broken = true;
                return Err(DbError::Unavailable("connection closed".into()));
            };
            tokio::time::timeout(CLIENT_QUERY_WAIT, client.execute(sql, params)).await
        };
        self.finish(result)
    }

    pub async fn batch(&mut self, sql: &str) -> Result<(), DbError> {
        let result = {
            let Some(client) = self.client.as_mut() else {
                self.broken = true;
                return Err(DbError::Unavailable("connection closed".into()));
            };
            tokio::time::timeout(CLIENT_QUERY_WAIT, client.batch_execute(sql)).await
        };
        self.finish(result)
    }

    fn finish<T>(
        &mut self,
        result: Result<Result<T, tokio_postgres::Error>, tokio::time::error::Elapsed>,
    ) -> Result<T, DbError> {
        match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(err)) => {
                if err.is_closed() {
                    self.broken = true;
                }
                Err(classify(err))
            }
            Err(_elapsed) => {
                // The server may still be executing. Drop the connection.
                self.broken = true;
                Err(DbError::Timeout)
            }
        }
    }
}

pub struct Tx<'a> {
    pooled: &'a mut Pooled,
    open: bool,
}

impl<'a> Tx<'a> {
    pub async fn begin(pooled: &'a mut Pooled) -> Result<Self, DbError> {
        pooled.batch("BEGIN").await?;
        let timeout_ms = GATEWAY_DB_BUDGET.as_millis();
        if let Err(err) = pooled
            .batch(&format!("SET LOCAL statement_timeout = '{timeout_ms}ms'"))
            .await
        {
            if pooled.batch("ROLLBACK").await.is_err() {
                pooled.break_conn();
            }
            return Err(err);
        }
        Ok(Self { pooled, open: true })
    }

    pub async fn query(
        &mut self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, DbError> {
        self.pooled.query(sql, params).await
    }

    pub async fn execute(
        &mut self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, DbError> {
        self.pooled.execute(sql, params).await
    }

    pub async fn commit(mut self) -> Result<(), DbError> {
        let result = self.pooled.batch("COMMIT").await;
        self.open = false;
        if result.is_err() {
            self.pooled.break_conn();
        }
        result
    }

    pub async fn rollback(mut self) -> Result<(), DbError> {
        let result = self.pooled.batch("ROLLBACK").await;
        if result.is_ok() {
            self.open = false;
        } else {
            self.pooled.break_conn();
        }
        result
    }
}

impl Drop for Tx<'_> {
    fn drop(&mut self) {
        if self.open {
            // An open transaction is not safe to reuse. Closing the session
            // rolls it back.
            self.pooled.break_conn();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthRow {
    pub authorization_id: String,
    pub card_id: String,
    pub purchase_id: String,
    pub arm: Arm,
    pub amount_cents: i64,
    pub merchant: String,
    pub approved: bool,
    pub reason: String,
    pub decide_ms: i32,
    pub deadline_hit: bool,
    pub final_status: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewAuth {
    pub authorization_id: String,
    pub card_id: String,
    pub purchase_id: String,
    pub arm: Arm,
    pub amount_cents: i64,
    pub merchant: String,
    pub approved: bool,
    pub reason: String,
    pub decide_ms: i32,
    pub deadline_hit: bool,
}

impl NewAuth {
    fn stored(&self) -> AuthRow {
        AuthRow {
            authorization_id: self.authorization_id.clone(),
            card_id: self.card_id.clone(),
            purchase_id: self.purchase_id.clone(),
            arm: self.arm,
            amount_cents: self.amount_cents,
            merchant: self.merchant.clone(),
            approved: self.approved,
            reason: self.reason.clone(),
            decide_ms: self.decide_ms,
            deadline_hit: self.deadline_hit,
            final_status: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MandateRow {
    pub purchase_id: String,
    pub arm: Arm,
    pub mandate_total_cents: Option<i64>,
    pub merchant_id: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub agent_cart_total_cents: Option<i64>,
    pub card_status: String,
    pub prior_approval: bool,
}

const AUTH_COLUMNS: &str = "\
authorization_id, card_id, purchase_id, arm, amount_cents, merchant, \
approved, reason, decide_ms, deadline_hit, final_status";

pub async fn load_authorization(
    conn: &mut Pooled,
    authorization_id: &str,
) -> Result<Option<AuthRow>, DbError> {
    let rows = conn
        .query(
            &format!(
                "SELECT {AUTH_COLUMNS} FROM gateway.authorizations WHERE authorization_id = $1"
            ),
            &[&authorization_id],
        )
        .await?;
    match rows.as_slice() {
        [] => Ok(None),
        [row] => Ok(Some(read_auth(row)?)),
        _ => Err(DbError::Unavailable(
            "authorization id returned more than one row".into(),
        )),
    }
}

pub async fn list_authorizations(
    conn: &mut Pooled,
    purchase_id: &str,
) -> Result<Vec<AuthRow>, DbError> {
    let rows = conn
        .query(
            &format!(
                "SELECT {AUTH_COLUMNS} FROM gateway.authorizations \
                 WHERE purchase_id = $1 ORDER BY created_at ASC, authorization_id ASC"
            ),
            &[&purchase_id],
        )
        .await?;
    rows.iter().map(read_auth).collect()
}

/// The only cross-schema read. `intent.card_mandates` is the gateway grant.
pub async fn load_mandate(conn: &mut Pooled, card_id: &str) -> Result<Option<MandateRow>, DbError> {
    let rows = conn
        .query(
            "SELECT cm.purchase_id, cm.arm, cm.mandate_total_cents, cm.merchant_id, \
                    cm.expires_at, cm.agent_cart_total_cents, cm.card_status, \
                    EXISTS ( \
                        SELECT 1 FROM gateway.authorizations AS prior \
                        WHERE prior.card_id = cm.card_id AND prior.approved \
                    ) AS prior_approval \
             FROM intent.card_mandates AS cm \
             WHERE cm.card_id = $1",
            &[&card_id],
        )
        .await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let arm_text: String = col(row, "arm")?;
    let arm = Arm::parse(&arm_text).ok_or_else(|| {
        DbError::Unavailable(format!("card_mandates arm {arm_text} is not A or B"))
    })?;
    let expires_at = col::<Option<SystemTime>>(row, "expires_at")?.map(DateTime::<Utc>::from);
    Ok(Some(MandateRow {
        purchase_id: col(row, "purchase_id")?,
        arm,
        mandate_total_cents: col(row, "mandate_total_cents")?,
        merchant_id: col(row, "merchant_id")?,
        expires_at,
        agent_cart_total_cents: col(row, "agent_cart_total_cents")?,
        card_status: col(row, "card_status")?,
        prior_approval: col(row, "prior_approval")?,
    }))
}

pub async fn insert_decision(conn: &mut Pooled, row: &NewAuth) -> Result<AuthRow, DbError> {
    match insert_row(conn, row).await {
        Ok(()) => Ok(row.stored()),
        Err(DbError::Unique { constraint }) if constraint == "authorizations_pkey" => {
            load_required(conn, &row.authorization_id).await
        }
        Err(DbError::Unique { .. }) if row.approved => {
            let mut declined = row.clone();
            declined.approved = false;
            declined.reason = ReasonCode::Duplicate.as_str().to_string();
            match insert_row(conn, &declined).await {
                Ok(()) => Ok(declined.stored()),
                Err(DbError::Unique { constraint }) if constraint == "authorizations_pkey" => {
                    load_required(conn, &row.authorization_id).await
                }
                Err(err) => Err(err),
            }
        }
        Err(err) => Err(err),
    }
}

async fn insert_row(conn: &mut Pooled, row: &NewAuth) -> Result<(), DbError> {
    let arm = row.arm.as_str();
    conn.execute(
        "INSERT INTO gateway.authorizations ( \
            authorization_id, card_id, purchase_id, arm, amount_cents, merchant, \
            approved, reason, decide_ms, deadline_hit \
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        &[
            &row.authorization_id,
            &row.card_id,
            &row.purchase_id,
            &arm,
            &row.amount_cents,
            &row.merchant,
            &row.approved,
            &row.reason,
            &row.decide_ms,
            &row.deadline_hit,
        ],
    )
    .await?;
    Ok(())
}

async fn load_required(conn: &mut Pooled, authorization_id: &str) -> Result<AuthRow, DbError> {
    load_authorization(conn, authorization_id)
        .await?
        .ok_or_else(|| DbError::Unavailable("authorization missing after unique conflict".into()))
}

pub async fn accept_webhook(
    conn: &mut Pooled,
    event_id: &str,
    event_type: &str,
    authorization_id: Option<&str>,
    status: Option<&str>,
    updates_status: bool,
) -> Result<WebhookAccept, DbError> {
    let tx = Tx::begin(conn).await?;
    accept_in_tx(
        tx,
        event_id,
        event_type,
        authorization_id,
        status,
        updates_status,
    )
    .await
}

async fn accept_in_tx(
    mut tx: Tx<'_>,
    event_id: &str,
    event_type: &str,
    authorization_id: Option<&str>,
    status: Option<&str>,
    updates_status: bool,
) -> Result<WebhookAccept, DbError> {
    let inserted = tx
        .query(
            "INSERT INTO gateway.processed_webhooks (event_id, type) \
             VALUES ($1, $2) ON CONFLICT DO NOTHING RETURNING event_id",
            &[&event_id, &event_type],
        )
        .await?;
    if inserted.is_empty() {
        tx.commit().await?;
        return Ok(WebhookAccept::Duplicate);
    }
    if !updates_status {
        tx.commit().await?;
        return Ok(WebhookAccept::Processed);
    }
    let (Some(authorization_id), Some(status)) = (authorization_id, status) else {
        tx.rollback().await?;
        return Err(DbError::Unavailable(
            "authorization status update is missing ids".into(),
        ));
    };
    let current = tx
        .query(
            "SELECT final_status FROM gateway.authorizations \
             WHERE authorization_id = $1 FOR UPDATE",
            &[&authorization_id],
        )
        .await?;
    let Some(row) = current.first() else {
        // Do not remember the event. The realtime decision may not be stored yet.
        tx.rollback().await?;
        return Ok(WebhookAccept::AuthorizationNotRecorded);
    };
    let current_status: Option<String> = col(row, "final_status")?;
    if should_apply(current_status.as_deref(), status) {
        tx.execute(
            "UPDATE gateway.authorizations SET final_status = $2 WHERE authorization_id = $1",
            &[&authorization_id, &status],
        )
        .await?;
    }
    tx.commit().await?;
    Ok(WebhookAccept::Processed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebhookAccept {
    Processed,
    Duplicate,
    AuthorizationNotRecorded,
}

/// `pending` never replaces a later status. `reversed` may replace `closed`.
/// Webhook fallback reasons also replace `closed` so lost approvals reach the
/// reconciler (Q37). Nothing replaces `reversed`.
fn should_apply(current: Option<&str>, incoming: &str) -> bool {
    match current {
        None => true,
        Some(current) if current == incoming => false,
        Some("pending") => true,
        Some("closed") => {
            incoming == "reversed"
                || incoming == "webhook_timeout"
                || incoming == "webhook_error"
        }
        Some(_) => false,
    }
}

async fn assert_access(conn: &mut Pooled) -> Result<(), DbError> {
    conn.query(
        "SELECT authorization_id FROM gateway.authorizations LIMIT 0",
        &[],
    )
    .await
    .map_err(|err| DbError::Unavailable(format!("own schema probe failed: {err}")))?;
    conn.query("SELECT card_id FROM intent.card_mandates LIMIT 0", &[])
        .await
        .map_err(|err| DbError::Unavailable(format!("card_mandates grant missing: {err}")))?;
    for denied in [
        "SELECT purchase_id FROM intent.purchases LIMIT 0",
        "SELECT card_id FROM intent.cards LIMIT 0",
        "SELECT mandate_id FROM intent.mandates LIMIT 0",
    ] {
        match conn.query(denied, &[]).await {
            Ok(_) => {
                return Err(DbError::Unavailable(format!(
                    "cross-schema read succeeded: {denied}"
                )));
            }
            Err(DbError::Unavailable(message)) => {
                let denied_ok = message.contains("42501")
                    || message.contains("permission denied")
                    || message.contains("insufficient_privilege");
                if !denied_ok {
                    return Err(DbError::Unavailable(format!(
                        "expected permission denied, got {message}"
                    )));
                }
            }
            Err(DbError::Timeout) => return Err(DbError::Timeout),
            Err(DbError::Unique { constraint }) => {
                return Err(DbError::Unavailable(format!(
                    "unexpected unique violation {constraint}"
                )));
            }
        }
    }
    Ok(())
}

fn read_auth(row: &Row) -> Result<AuthRow, DbError> {
    let arm_text: String = col(row, "arm")?;
    let arm = Arm::parse(&arm_text)
        .ok_or_else(|| DbError::Unavailable(format!("stored arm {arm_text} is not A or B")))?;
    Ok(AuthRow {
        authorization_id: col(row, "authorization_id")?,
        card_id: col(row, "card_id")?,
        purchase_id: col(row, "purchase_id")?,
        arm,
        amount_cents: col(row, "amount_cents")?,
        merchant: col(row, "merchant")?,
        approved: col(row, "approved")?,
        reason: col(row, "reason")?,
        decide_ms: col(row, "decide_ms")?,
        deadline_hit: col(row, "deadline_hit")?,
        final_status: col(row, "final_status")?,
    })
}

fn col<T>(row: &Row, name: &str) -> Result<T, DbError>
where
    T: for<'a> tokio_postgres::types::FromSql<'a>,
{
    row.try_get(name)
        .map_err(|err| DbError::Unavailable(format!("column {name}: {err}")))
}

fn classify(err: tokio_postgres::Error) -> DbError {
    if let Some(db) = err.as_db_error() {
        if db.code() == &tokio_postgres::error::SqlState::UNIQUE_VIOLATION {
            return DbError::Unique {
                constraint: db.constraint().unwrap_or("").to_string(),
            };
        }
        if db.code() == &tokio_postgres::error::SqlState::QUERY_CANCELED {
            return DbError::Timeout;
        }
        if db.code() == &tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE {
            return DbError::Unavailable(format!("42501 {}", db.message()));
        }
        return DbError::Unavailable(db.message().to_string());
    }
    DbError::Unavailable(err.to_string())
}

async fn connect(url: &str) -> Result<Client, DbError> {
    let (client, connection) =
        match tokio::time::timeout(CLIENT_QUERY_WAIT, tokio_postgres::connect(url, NoTls)).await {
            Ok(Ok(pair)) => pair,
            Ok(Err(err)) => return Err(DbError::Unavailable(err.to_string())),
            Err(_elapsed) => return Err(DbError::Timeout),
        };
    tokio::spawn(async move {
        if let Err(err) = connection.await {
            tracing::debug!(error = %err, "postgres connection closed");
        }
    });
    let setup = session_setup();
    match tokio::time::timeout(CLIENT_QUERY_WAIT, client.batch_execute(&setup)).await {
        Ok(Ok(())) => Ok(client),
        Ok(Err(err)) => Err(classify(err)),
        Err(_elapsed) => Err(DbError::Timeout),
    }
}

async fn ping(client: &Client) -> Result<(), DbError> {
    match tokio::time::timeout(CLIENT_QUERY_WAIT, client.batch_execute("SELECT 1")).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(classify(err)),
        Err(_elapsed) => Err(DbError::Timeout),
    }
}
