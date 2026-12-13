//! Smoke against a Postgres loaded with `migrations/`. Not a unit test.
//!
//! `INTENT_DATABASE_URL` defaults to the compose `intent_app` role.
//! `GATEWAY_DATABASE_URL` defaults to the compose `gateway_app` role.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use core_types::{EventType, IdempotencyError, OrderId, PurchaseId, RequestId, UserId};
use eventlog::{
    AcquireOutcome, AppendRequest, AuthorizationSnapshot, ClaimedPurchase, DecisionSource,
    EventLogError, FindingKind, InboxOutcome, PgEventLog, PgInbox, PurchaseDriver, RenewOutcome,
    SweepLoop, LEASE_RENEW_INTERVAL, LEASE_TTL, RECEIPT_FLAG_AFTER, SWEEP_INTERVAL,
};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("smoke failed: {err}");
        std::process::exit(1);
    }
    println!("eventlog smoke ok");
}

async fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    check(SWEEP_INTERVAL.as_secs() == 10, "sweep interval");
    check(LEASE_TTL.as_secs() == 45, "lease ttl");
    check(LEASE_RENEW_INTERVAL.as_secs() == 15, "lease renew");
    check(RECEIPT_FLAG_AFTER.as_secs() == 300, "receipt flag");

    let intent_url = std::env::var("INTENT_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://intent_app:dev_intent@127.0.0.1:5432/harness".to_string());
    let gateway_url = std::env::var("GATEWAY_DATABASE_URL").unwrap_or_else(|_| {
        "postgres://gateway_app:dev_gateway@127.0.0.1:5432/harness".to_string()
    });
    let fix = PgPoolOptions::new()
        .max_connections(4)
        .connect(&intent_url)
        .await?;
    let gateway_fix = PgPoolOptions::new()
        .max_connections(2)
        .connect(&gateway_url)
        .await?;
    let log = PgEventLog::connect(&intent_url).await?;
    let inbox = PgInbox::connect(&gateway_url).await?;
    let db_now: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(&fix).await?;
    let old = db_now - Duration::minutes(10);

    let user = UserId::generate();
    sqlx::query("INSERT INTO intent.users (user_id, display_name) VALUES ($1, 'smoke')")
        .bind(user.as_str())
        .execute(&fix)
        .await?;

    let purchase = insert_purchase(&fix, &user).await?;
    append_checks(&log, &purchase).await?;
    lease_checks(&log, &fix, &purchase).await?;

    let terminal = insert_purchase(&fix, &user).await?;
    sqlx::query("UPDATE intent.purchases SET state = 'confirmed' WHERE purchase_id = $1")
        .bind(terminal.as_str())
        .execute(&fix)
        .await?;
    match log.try_acquire(&terminal, "smoke-terminal").await? {
        AcquireOutcome::Terminal { state } => {
            check(state.as_str() == "confirmed", "terminal state")
        }
        other => bail(format!("expected terminal, got {other:?}")),
    }
    let missing = PurchaseId::generate();
    match log.try_acquire(&missing, "smoke-missing").await? {
        AcquireOutcome::NotFound => {}
        other => bail(format!("expected not found, got {other:?}")),
    }

    let sweep_target = insert_purchase(&fix, &user).await?;
    let r1 = insert_purchase(&fix, &user).await?;
    let r2 = insert_purchase(&fix, &user).await?;
    let r3 = insert_purchase(&fix, &user).await?;
    let r4 = insert_purchase(&fix, &user).await?;
    let r5 = insert_purchase(&fix, &user).await?;
    let r6 = insert_purchase(&fix, &user).await?;
    insert_receipt(&fix, &r3).await?;

    let snapshots = vec![
        snap(&r1, "iauth_r1", true, Some("webhook_timeout".into()), old),
        snap(&r2, "iauth_r2", true, Some("approved".into()), old),
        snap(&r3, "iauth_r3", true, Some("approved".into()), old),
        snap(&r4, "iauth_r4", false, Some("declined".into()), old),
        snap(&r5, "iauth_r5", true, Some("closed".into()), old),
        snap(&r6, "iauth_r6a", true, Some("webhook_error".into()), old),
        snap(&r6, "iauth_r6b", true, Some("approved".into()), old),
    ];
    let decisions = Arc::new(Scripted { items: snapshots });
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let driver = Arc::new(Recording {
        ids: Arc::clone(&seen),
    });
    let sweep = SweepLoop::new(log.clone(), "eventlog-smoke", driver, decisions)?;

    let first = sweep.reconcile_once().await?;
    check(first.flag_errors == 0, "flag errors");
    check(
        first.flags_written == 4,
        format!("flags written {}", first.flags_written),
    );
    check(
        first.findings.len() == 5,
        format!("findings {}", first.findings.len()),
    );
    assert_finding(&first, &r1, FindingKind::DecisionMismatch, false);
    assert_finding(&first, &r2, FindingKind::ChargedNoReceipt, false);
    assert_finding(&first, &r5, FindingKind::ChargedNoReceipt, false);
    assert_finding(&first, &r6, FindingKind::DecisionMismatch, true);
    assert_finding(&first, &r6, FindingKind::ChargedNoReceipt, true);
    check(
        !first
            .findings
            .iter()
            .any(|f| f.purchase_id == r3 || f.purchase_id == r4),
        "r3/r4 should be clean",
    );
    check_flag_event(&log, &r1, &["decision_mismatch"]).await?;
    check_flag_event(&log, &r6, &["charged_no_receipt", "decision_mismatch"]).await?;
    check(
        log.events_after(&r3, 0).await?.is_empty(),
        "r3 has no flag event",
    );

    let second = sweep.reconcile_once().await?;
    check(second.flags_written == 0, "flag replay wrote a row");
    check(second.findings.len() == 5, "findings changed on replay");

    let tick = sweep.run_once().await?;
    check(tick.reconcile_error.is_none(), "reconcile error on sweep");
    check(
        tick.reconcile.as_ref().map(|p| p.flags_written) == Some(0),
        "sweep rewrote a flag",
    );
    {
        let ids = seen.lock().expect("seen");
        check(
            ids.iter().any(|id| id == sweep_target.as_str()),
            "sweep missed target",
        );
    }
    let cooling: (Option<String>, bool) = sqlx::query_as(
        "SELECT lease_owner, lease_until > now()
         FROM intent.purchases WHERE purchase_id = $1",
    )
    .bind(sweep_target.as_str())
    .fetch_one(&fix)
    .await?;
    check(cooling.0.is_none(), "sweep left an owner");
    check(cooling.1, "sweep did not cool down");

    seen.lock().expect("seen").clear();
    let again = sweep.run_once().await?;
    check(again.resume_errors == 0, "second sweep errors");
    {
        let ids = seen.lock().expect("seen");
        check(
            !ids.iter().any(|id| id == sweep_target.as_str()),
            "sweep reclaimed a cooled purchase",
        );
    }

    let parallel = insert_purchase(&fix, &user).await?;
    parallel_seqs(&log, &parallel).await?;
    inbox_checks(&inbox, &gateway_fix, &purchase).await?;
    Ok(())
}

async fn append_checks(
    log: &PgEventLog,
    purchase: &PurchaseId,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let created = log
        .append(AppendRequest::new(
            purchase.clone(),
            EventType::PurchaseCreated,
        ))
        .await?;
    check(created.inserted, "purchase_created not inserted");
    check(created.event.seq == 1, "seq did not start at 1");
    check(
        created.event.idem_key == format!("{}:purchase_created", purchase.as_str()),
        "purchase_created key",
    );

    let replay = log
        .append(AppendRequest::new(
            purchase.clone(),
            EventType::PurchaseCreated,
        ))
        .await?;
    check(!replay.inserted, "replay inserted");
    check(replay.event.seq == 1, "replay allocated a seq");

    let started = log
        .append(AppendRequest::new(
            purchase.clone(),
            EventType::AgentStarted,
        ))
        .await?;
    check(
        started.inserted && started.event.seq == 2,
        "agent_started seq",
    );

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_action = Arc::clone(&calls);
    let first_action = log
        .append_before_action(
            AppendRequest::new(purchase.clone(), EventType::CardRequested),
            move |appended| {
                let calls_action = Arc::clone(&calls_action);
                async move {
                    check(appended.inserted, "card_requested was a replay");
                    calls_action.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await?;
    check(first_action.appended.event.seq == 3, "card_requested seq");
    check(calls.load(Ordering::SeqCst) == 1, "action did not run");

    let calls_replay = Arc::clone(&calls);
    let second_action = log
        .append_before_action(
            AppendRequest::new(purchase.clone(), EventType::CardRequested),
            move |appended| {
                let calls_replay = Arc::clone(&calls_replay);
                async move {
                    check(!appended.inserted, "replay looked new");
                    check(appended.event.seq == 3, "replay seq moved");
                    calls_replay.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await?;
    check(!second_action.appended.inserted, "second action inserted");
    check(
        calls.load(Ordering::SeqCst) == 2,
        "replay skipped the action",
    );

    let checkout = log
        .append(AppendRequest::new(purchase.clone(), EventType::CheckoutStarted).attempt(1))
        .await?;
    check(checkout.event.seq == 4, "checkout seq");
    check(
        checkout.event.idem_key == format!("{}:1:checkout_started", purchase.as_str()),
        "checkout key",
    );
    let bumped = log
        .append(AppendRequest::new(purchase.clone(), EventType::CheckoutStarted).attempt(2))
        .await?;
    check(bumped.event.seq == 5, "second attempt seq");

    let bad_attempt = log
        .append(AppendRequest::new(purchase.clone(), EventType::CheckoutStarted).attempt(0))
        .await
        .expect_err("attempt 0");
    check(
        matches!(
            bad_attempt,
            EventLogError::Idempotency(IdempotencyError::Attempt)
        ),
        "attempt 0 error",
    );
    let missing_external = log
        .append(AppendRequest::new(
            purchase.clone(),
            EventType::CartProposed,
        ))
        .await
        .expect_err("cart without external id");
    check(
        matches!(
            missing_external,
            EventLogError::Idempotency(IdempotencyError::External)
        ),
        "missing external id",
    );

    let events = log.events_after(purchase, 0).await?;
    check(events.len() == 5, "event count");
    let seqs: Vec<i64> = events.iter().map(|event| event.seq).collect();
    check(seqs == vec![1, 2, 3, 4, 5], format!("seqs {seqs:?}"));
    let tail = log.events_after(purchase, 3).await?;
    check(tail.len() == 2 && tail[0].seq == 4, "events_after");
    let last = log.last_event(purchase).await?.expect("last event");
    check(last.seq == 5, "last event");
    Ok(())
}

async fn lease_checks(
    log: &PgEventLog,
    fix: &PgPool,
    purchase: &PurchaseId,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let acquired = match log.try_acquire(purchase, "smoke-a").await? {
        AcquireOutcome::Acquired { lease_until, .. } => lease_until,
        other => bail(format!("acquire failed: {other:?}")),
    };
    let db_now: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(fix).await?;
    let secs = (acquired - db_now).num_seconds();
    check((35..=50).contains(&secs), format!("ttl window {secs}s"));

    match log.try_acquire(purchase, "smoke-b").await? {
        AcquireOutcome::Held { owner, .. } => check(owner == "smoke-a", format!("holder {owner}")),
        other => bail(format!("expected held, got {other:?}")),
    }
    match log.renew(purchase, "smoke-a").await? {
        RenewOutcome::Renewed { lease_until } => {
            let db_now: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(fix).await?;
            let secs = (lease_until - db_now).num_seconds();
            check((35..=50).contains(&secs), format!("renew window {secs}s"));
        }
        RenewOutcome::Lost => bail("renew lost a live lease"),
    }
    let keep = log.keep_lease(purchase.clone(), "smoke-a".to_string())?;
    check(!keep.is_lost(), "lease keep started lost");
    check(keep.release().await?, "keep release");
    check(!log.release(purchase, "smoke-a").await?, "second release");

    match log.try_acquire(purchase, "smoke-b").await? {
        AcquireOutcome::Acquired { .. } => {}
        other => bail(format!("b did not acquire: {other:?}")),
    }
    check(log.release(purchase, "smoke-b").await?, "b release");
    Ok(())
}

async fn parallel_seqs(
    log: &PgEventLog,
    purchase: &PurchaseId,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut tasks = Vec::new();
    for n in 0..8 {
        let log = log.clone();
        let purchase = purchase.clone();
        tasks.push(tokio::spawn(async move {
            log.append(
                AppendRequest::new(purchase, EventType::CartProposed)
                    .external_id(format!("ext-{n}")),
            )
            .await
        }));
    }
    for task in tasks {
        let appended = task.await??;
        check(appended.inserted, "parallel insert conflicted");
    }
    let events = log.events_after(purchase, 0).await?;
    let seqs: HashSet<i64> = events.iter().map(|event| event.seq).collect();
    check(seqs == (1..=8).collect(), format!("parallel seqs {seqs:?}"));
    Ok(())
}

async fn inbox_checks(
    inbox: &PgInbox,
    gateway: &PgPool,
    purchase: &PurchaseId,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let event_id = format!("evt_{}", &purchase.as_str()[4..]);
    let auth_id = format!("iauth_{}", &purchase.as_str()[4..]);
    let missed = inbox
        .record_final_status(
            &event_id,
            "issuing_authorization.updated",
            &auth_id,
            "webhook_timeout",
        )
        .await;
    check(
        matches!(missed, Err(EventLogError::AuthorizationNotFound)),
        "missing auth consumed the inbox",
    );
    check(
        !inbox.already_processed(&event_id).await?,
        "rolled back event stayed",
    );

    sqlx::query(
        "INSERT INTO gateway.authorizations (
            authorization_id, card_id, purchase_id, arm, amount_cents, merchant,
            approved, reason, decide_ms, deadline_hit
         ) VALUES ($1, $2, $3, 'B', 185, 'tonys-pizza', true, 'ok', 12, false)",
    )
    .bind(&auth_id)
    .bind(format!("ic_{}", &purchase.as_str()[4..]))
    .bind(purchase.as_str())
    .execute(gateway)
    .await?;

    match inbox
        .record_final_status(
            &event_id,
            "issuing_authorization.updated",
            &auth_id,
            "webhook_timeout",
        )
        .await?
    {
        InboxOutcome::Applied(()) => {}
        InboxOutcome::Duplicate => bail("first webhook was a duplicate"),
    }
    check(
        inbox.already_processed(&event_id).await?,
        "event not stored",
    );
    let stored = inbox
        .authorization_final(&auth_id)
        .await?
        .expect("auth row");
    check(
        stored.final_status.as_deref() == Some("webhook_timeout"),
        "final status",
    );

    let calls = Arc::new(AtomicUsize::new(0));
    let calls2 = Arc::clone(&calls);
    let again = inbox
        .process_new(&event_id, "issuing_authorization.updated", move |_tx| {
            let calls2 = Arc::clone(&calls2);
            Box::pin(async move {
                calls2.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        })
        .await?;
    check(
        matches!(again, InboxOutcome::Duplicate),
        "duplicate applied",
    );
    check(calls.load(Ordering::SeqCst) == 0, "duplicate ran apply");

    let next_id = format!("evt_next_{}", &purchase.as_str()[4..]);
    match inbox
        .record_final_status(
            &next_id,
            "issuing_authorization.updated",
            &auth_id,
            "reversed",
        )
        .await?
    {
        InboxOutcome::Applied(()) => {}
        InboxOutcome::Duplicate => bail("second event id was a duplicate"),
    }
    let stored = inbox.authorization_final(&auth_id).await?.expect("auth");
    check(
        stored.final_status.as_deref() == Some("reversed"),
        "status overwrite",
    );
    Ok(())
}

fn snap(
    purchase: &PurchaseId,
    authorization_id: &str,
    approved: bool,
    final_status: Option<String>,
    created_at: DateTime<Utc>,
) -> AuthorizationSnapshot {
    AuthorizationSnapshot {
        authorization_id: authorization_id.to_string(),
        purchase_id: purchase.clone(),
        card_id: format!("ic_{authorization_id}"),
        approved,
        final_status,
        created_at,
    }
}

fn assert_finding(
    pass: &eventlog::ReconcilePass,
    purchase: &PurchaseId,
    kind: FindingKind,
    allow_others: bool,
) {
    let mine: Vec<_> = pass
        .findings
        .iter()
        .filter(|finding| &finding.purchase_id == purchase)
        .collect();
    check(
        mine.iter().any(|finding| finding.kind == kind),
        format!("missing {kind:?} on {purchase}"),
    );
    if !allow_others {
        check(mine.len() == 1, format!("extra findings on {purchase}"));
    }
}

async fn check_flag_event(
    log: &PgEventLog,
    purchase: &PurchaseId,
    kinds: &[&str],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let events = log.events_after(purchase, 0).await?;
    check(events.len() == 1, "flag event count");
    check(
        events[0].event_type == EventType::BadBuyFlagged,
        "flag type",
    );
    check(
        events[0].idem_key == format!("{}:bad_buy_flagged", purchase.as_str()),
        "flag key",
    );
    let found = events[0]
        .payload
        .get("findings")
        .and_then(|value| value.as_array())
        .expect("findings");
    let got: HashSet<&str> = found
        .iter()
        .filter_map(|item| item.get("kind").and_then(|value| value.as_str()))
        .collect();
    check(
        got == kinds.iter().copied().collect(),
        format!("kinds {got:?}"),
    );
    Ok(())
}

async fn insert_purchase(
    pool: &PgPool,
    user: &UserId,
) -> Result<PurchaseId, Box<dyn std::error::Error + Send + Sync>> {
    let purchase = PurchaseId::generate();
    let request = RequestId::generate();
    sqlx::query(
        "INSERT INTO intent.purchases (purchase_id, user_id, request_id, arm, state)
         VALUES ($1, $2, $3, 'B', 'created')",
    )
    .bind(purchase.as_str())
    .bind(user.as_str())
    .bind(request.as_str())
    .execute(pool)
    .await?;
    Ok(purchase)
}

async fn insert_receipt(
    pool: &PgPool,
    purchase: &PurchaseId,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let order = OrderId::generate();
    sqlx::query(
        "INSERT INTO intent.receipts (
            order_id, purchase_id, receipt_json, store_signature, check_result
         ) VALUES ($1, $2, '{}'::jsonb, 'c21va2U=', 'match')",
    )
    .bind(order.as_str())
    .bind(purchase.as_str())
    .execute(pool)
    .await?;
    Ok(())
}

struct Recording {
    ids: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl PurchaseDriver for Recording {
    async fn resume(&self, claimed: &ClaimedPurchase) -> Result<(), EventLogError> {
        self.ids
            .lock()
            .expect("seen")
            .push(claimed.purchase_id.as_str().to_string());
        let _ = claimed.last_event.as_ref().map(|event| event.seq);
        Ok(())
    }
}

struct Scripted {
    items: Vec<AuthorizationSnapshot>,
}

#[async_trait]
impl DecisionSource for Scripted {
    async fn authorizations(&self) -> Result<Vec<AuthorizationSnapshot>, EventLogError> {
        Ok(self.items.clone())
    }
}

fn check(cond: bool, msg: impl std::fmt::Display) {
    if !cond {
        eprintln!("smoke failed: {msg}");
        std::process::exit(1);
    }
}

fn bail(msg: impl std::fmt::Display) -> ! {
    check(false, msg);
    unreachable!();
}
