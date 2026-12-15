use super::db;
use super::error::PurchaseError;
use super::machine;
use super::model::{
    payload, proposed_from, CheckoutCart, CreatePurchase, CreateResult, PostReceipt, ProposeCart,
    ProposeResult, PurchaseConfig, PurchaseEventRecord, PurchaseRecord, PurchaseRow,
    PurchaseSummaryRow, ResumeResult, SignMandate, SignResult,
};
use super::ports::{accept_lock_outcome, LockCartError, RunnerRequest, SharedLocker, SharedRunner};
use super::verify;
use chrono::{DateTime, SecondsFormat, Utc};
use core_types::{
    EventType, MandateId, PurchaseId, PurchaseState, ReasonCode, UserId, LEASE_TTL, MANDATE_TTL,
};
use deadpool_postgres::GenericClient;
use serde_json::{json, Value};
use std::time::{Duration, SystemTime};
use tokio::sync::mpsc;

#[derive(Clone)]
pub struct PurchaseService {
    pool: deadpool_postgres::Pool,
    locker: SharedLocker,
    runner: SharedRunner,
    config: PurchaseConfig,
}

impl PurchaseService {
    pub fn new(
        pool: deadpool_postgres::Pool,
        locker: SharedLocker,
        runner: SharedRunner,
        config: PurchaseConfig,
    ) -> Self {
        Self {
            pool,
            locker,
            runner,
            config,
        }
    }

    pub fn postgres_pool(database_url: &str) -> Result<deadpool_postgres::Pool, PurchaseError> {
        let config = database_url
            .parse::<tokio_postgres::Config>()
            .map_err(|err| PurchaseError::Db(format!("database url: {err}")))?;
        let manager = deadpool_postgres::Manager::new(config, tokio_postgres::NoTls);
        deadpool_postgres::Pool::builder(manager)
            .max_size(16)
            .build()
            .map_err(|err| PurchaseError::Db(err.to_string()))
    }

    pub async fn create_purchase(
        &self,
        input: CreatePurchase,
    ) -> Result<CreateResult, PurchaseError> {
        let purchase_id = PurchaseId::generate();
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let inserted = db::insert_purchase(&tx, &purchase_id, &input).await?;
        let (row, replay) = if inserted {
            let body = payload(
                PurchaseState::Created,
                json!({
                    "request_id": input.request_id.as_str(),
                    "user_id": input.user_id.as_str(),
                    "arm": input.arm.as_str(),
                    "simulated": input.simulated,
                    "prompt": input.prompt,
                }),
            );
            db::append_event(
                &tx,
                &purchase_id,
                EventType::PurchaseCreated,
                1,
                None,
                &body,
            )
            .await?;
            let row = db::require_row(db::fetch_purchase(&tx, purchase_id.as_str(), true).await?)?;
            (row, false)
        } else {
            let row = db::require_row(db::lock_by_request(&tx, input.request_id.as_str()).await?)?;
            self.same_create(&tx, &row, &input).await?;
            (row, true)
        };
        let state = row.state;
        let id = row.purchase_id.clone();
        let record = row.record();
        tx.commit().await?;
        if !replay {
            hit(faults::FaultPoint::AfterPurchaseCreated).await?;
        }
        if input.defer_runner {
            return Ok(CreateResult {
                purchase: record,
                idempotent_replay: replay,
            });
        }
        if matches!(state, PurchaseState::Created | PurchaseState::AgentRunning) {
            let purchase = self.ensure_runner(&id).await?;
            return Ok(CreateResult {
                purchase,
                idempotent_replay: replay,
            });
        }
        Ok(CreateResult {
            purchase: record,
            idempotent_replay: replay,
        })
    }

    /// Insert a load/sim user if missing. No passkey; ApproveSimulated does not need one.
    pub async fn ensure_sim_user(
        &self,
        user_id: &UserId,
        display_name: &str,
    ) -> Result<bool, PurchaseError> {
        let name = display_name.trim();
        if name.is_empty() || name.len() > 64 {
            return Err(PurchaseError::Reason(ReasonCode::InvalidArgument));
        }
        let client = self.pool.get().await?;
        let inserted = client
            .query_opt(
                "INSERT INTO intent.users (user_id, display_name)
                 VALUES ($1, $2)
                 ON CONFLICT (user_id) DO NOTHING
                 RETURNING user_id",
                &[&user_id.as_str(), &name],
            )
            .await?;
        Ok(inserted.is_some())
    }

    pub async fn list_purchases(
        &self,
        user_id: &UserId,
        limit: u32,
    ) -> Result<Vec<PurchaseSummaryRow>, PurchaseError> {
        let limit = i64::from(limit.clamp(1, 100));
        let client = self.pool.get().await?;
        db::list_purchases_for_user(&client, user_id.as_str(), limit).await
    }

    /// Complete `awaiting_signature` for a simulated purchase without WebAuthn.
    pub async fn approve_simulated(
        &self,
        purchase_id: &PurchaseId,
        signed_cart_id: &core_types::SignedCartId,
        mandate_id: &MandateId,
    ) -> Result<SignResult, PurchaseError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let applied = self
            .approve_simulated_in(&tx, purchase_id, signed_cart_id, mandate_id)
            .await?;
        tx.commit().await?;
        // Release the connection before drive_lock/get_purchase check out their own.
        // Holding it here deadlocks the pool once pool-size approvals run at once.
        drop(client);
        match applied {
            SignApply::Done(result) => Ok(result),
            SignApply::Drive {
                replay,
                just_signed,
            } => {
                if just_signed {
                    if let Err(err) = hit(faults::FaultPoint::AfterMandateSigned).await {
                        let purchase = self.get_purchase(purchase_id).await?;
                        return Ok(SignResult {
                            purchase,
                            idempotent_replay: replay,
                            error: Some(reason_of(&err)),
                        });
                    }
                }
                match self.drive_lock(purchase_id).await {
                    Ok(purchase) => {
                        let error = if purchase.state == PurchaseState::Expired {
                            Some(ReasonCode::MandateExpired)
                        } else {
                            None
                        };
                        Ok(SignResult {
                            purchase,
                            idempotent_replay: replay,
                            error,
                        })
                    }
                    Err(err @ PurchaseError::Reason(_)) => {
                        let purchase = self.get_purchase(purchase_id).await?;
                        Ok(SignResult {
                            purchase,
                            idempotent_replay: replay,
                            error: Some(reason_of(&err)),
                        })
                    }
                    Err(err) => Err(err),
                }
            }
        }
    }

    pub async fn propose_cart(&self, input: ProposeCart) -> Result<ProposeResult, PurchaseError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let result = self.propose_in(&tx, &input).await?;
        tx.commit().await?;
        if !result.idempotent_replay {
            hit(faults::FaultPoint::AfterCartProposed).await?;
        }
        Ok(result)
    }

    pub async fn sign_mandate(&self, input: SignMandate) -> Result<SignResult, PurchaseError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let applied = self.sign_in(&tx, &input).await?;
        tx.commit().await?;
        drop(client); // same reason as approve_simulated: drive_lock needs its own connection
        match applied {
            SignApply::Done(result) => Ok(result),
            SignApply::Drive {
                replay,
                just_signed,
            } => {
                if just_signed {
                    if let Err(err) = hit(faults::FaultPoint::AfterMandateSigned).await {
                        let purchase = self.get_purchase(&input.purchase_id).await?;
                        return Ok(SignResult {
                            purchase,
                            idempotent_replay: replay,
                            error: Some(reason_of(&err)),
                        });
                    }
                }
                match self.drive_lock(&input.purchase_id).await {
                    Ok(purchase) => {
                        let error = if purchase.state == PurchaseState::Expired {
                            Some(ReasonCode::MandateExpired)
                        } else {
                            None
                        };
                        Ok(SignResult {
                            purchase,
                            idempotent_replay: replay,
                            error,
                        })
                    }
                    Err(err @ PurchaseError::Reason(_)) => {
                        let purchase = self.get_purchase(&input.purchase_id).await?;
                        Ok(SignResult {
                            purchase,
                            idempotent_replay: replay,
                            error: Some(reason_of(&err)),
                        })
                    }
                    Err(err) => Err(err),
                }
            }
        }
    }

    pub async fn report_checkout_cart(
        &self,
        input: CheckoutCart,
    ) -> Result<PurchaseRecord, PurchaseError> {
        input.body.validate().map_err(PurchaseError::Reason)?;
        if input.attempt_no < 1 {
            return Err(PurchaseError::Reason(ReasonCode::InvalidArgument));
        }
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let row = self.checkout_in(&tx, &input).await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Record a checkout refusal and move `checking_out` to `retrying`.
    /// Does not increment `attempt_no`; the next checkout start does.
    pub async fn reject_checkout(
        &self,
        purchase_id: &PurchaseId,
        attempt_no: i32,
        reason: &str,
    ) -> Result<PurchaseRecord, PurchaseError> {
        let reason = clean_reason(reason)?;
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let mut row = db::require_row(db::fetch_purchase(&tx, purchase_id.as_str(), true).await?)?;
        if row.attempt_no != attempt_no {
            return Err(PurchaseError::Reason(ReasonCode::InvalidArgument));
        }
        if row.state == PurchaseState::Retrying {
            tx.commit().await?;
            return Ok(row.record());
        }
        self.mark_rejected(&tx, &mut row, &reason).await?;
        let record = row.record();
        tx.commit().await?;
        Ok(record)
    }

    pub async fn post_receipt(
        &self,
        input: PostReceipt,
    ) -> Result<super::model::ReceiptResult, PurchaseError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let result = self.receipt_in(&tx, &input).await?;
        tx.commit().await?;
        if !result.idempotent_replay {
            hit(faults::FaultPoint::AfterReceiptPosted).await?;
        }
        Ok(result)
    }

    pub async fn mandate_challenge(
        &self,
        purchase_id: &PurchaseId,
    ) -> Result<[u8; 32], PurchaseError> {
        let client = self.pool.get().await?;
        let raw = db::latest_cart_proposed(&client, purchase_id)
            .await?
            .ok_or(PurchaseError::Reason(ReasonCode::NotFound))?;
        let hex = raw
            .get("mandate_hash")
            .and_then(|value| value.as_str())
            .ok_or(PurchaseError::Reason(ReasonCode::Internal))?;
        decode_hex32(hex).ok_or(PurchaseError::Reason(ReasonCode::Internal))
    }

    pub async fn bad_buy_flagged(&self, purchase_id: &PurchaseId) -> Result<bool, PurchaseError> {
        let client = self.pool.get().await?;
        let row = client
            .query_opt(
                "SELECT 1 FROM intent.events WHERE purchase_id = $1 AND type = 'bad_buy_flagged' LIMIT 1",
                &[&purchase_id.as_str()],
            )
            .await?;
        Ok(row.is_some())
    }

    pub async fn get_purchase(
        &self,
        purchase_id: &PurchaseId,
    ) -> Result<PurchaseRecord, PurchaseError> {
        let client = self.pool.get().await?;
        let row = db::require_row(db::fetch_purchase(&client, purchase_id.as_str(), false).await?)?;
        Ok(row.record())
    }

    pub async fn list_sweep_candidates(
        &self,
        limit: i64,
    ) -> Result<Vec<PurchaseId>, PurchaseError> {
        let limit = limit.clamp(1, 500);
        let client = self.pool.get().await?;
        db::list_candidates(&client, &self.config.lease_owner, limit).await
    }

    /// Drive one non-terminal purchase forward from its last durable event.
    /// The durability sweep calls this. `LeaseHeld` means another owner is in a side effect.
    pub async fn resume(&self, purchase_id: &PurchaseId) -> Result<ResumeResult, PurchaseError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let mut row = db::require_row(db::fetch_purchase(&tx, purchase_id.as_str(), true).await?)?;
        if db::lease_blocks(&tx, purchase_id, &self.config.lease_owner).await? {
            return Err(PurchaseError::Reason(ReasonCode::LeaseHeld));
        }
        if row.state.is_terminal() {
            db::clear_lease(&tx, purchase_id, &self.config.lease_owner).await?;
            tx.commit().await?;
            return Ok(ResumeResult {
                purchase: row.record(),
                progressed: false,
            });
        }
        match row.state {
            PurchaseState::Created | PurchaseState::AgentRunning => {
                tx.commit().await?;
                let purchase = self.ensure_runner(purchase_id).await?;
                Ok(ResumeResult {
                    progressed: purchase.state == PurchaseState::AgentRunning,
                    purchase,
                })
            }
            PurchaseState::AwaitingSignature => {
                let expired = db::proposal_expired(&tx, purchase_id)
                    .await?
                    .unwrap_or(false);
                if expired {
                    let progressed = self.expire_now(&tx, &mut row).await?;
                    tx.commit().await?;
                    Ok(ResumeResult {
                        purchase: row.record(),
                        progressed,
                    })
                } else {
                    db::clear_lease(&tx, purchase_id, &self.config.lease_owner).await?;
                    tx.commit().await?;
                    Ok(ResumeResult {
                        purchase: row.record(),
                        progressed: false,
                    })
                }
            }
            PurchaseState::LockingCart => {
                tx.commit().await?;
                let purchase = self.drive_lock(purchase_id).await?;
                Ok(ResumeResult {
                    progressed: purchase.state != PurchaseState::LockingCart,
                    purchase,
                })
            }
            PurchaseState::IssuingCard => {
                let expired = db::mandate_expired(&tx, purchase_id)
                    .await?
                    .unwrap_or(false);
                let card = db::card_exists(&tx, purchase_id).await?;
                if expired && !card {
                    let progressed = self.expire_now(&tx, &mut row).await?;
                    tx.commit().await?;
                    Ok(ResumeResult {
                        purchase: row.record(),
                        progressed,
                    })
                } else {
                    // Card issue is driven by `drive::run` after resume returns.
                    db::clear_lease(&tx, purchase_id, &self.config.lease_owner).await?;
                    tx.commit().await?;
                    Ok(ResumeResult {
                        purchase: row.record(),
                        progressed: false,
                    })
                }
            }
            PurchaseState::CardIssued
            | PurchaseState::CheckingOut
            | PurchaseState::Retrying => {
                tx.commit().await?;
                let purchase = self.ensure_checkout_runner(purchase_id).await?;
                Ok(ResumeResult {
                    progressed: true,
                    purchase,
                })
            }
            PurchaseState::AwaitingReceipt | PurchaseState::CancelingCard => {
                // Receipt post and card cancel are owned by the runner / drive loop.
                db::clear_lease(&tx, purchase_id, &self.config.lease_owner).await?;
                tx.commit().await?;
                Ok(ResumeResult {
                    purchase: row.record(),
                    progressed: false,
                })
            }
            _ => {
                db::clear_lease(&tx, purchase_id, &self.config.lease_owner).await?;
                tx.commit().await?;
                Ok(ResumeResult {
                    purchase: row.record(),
                    progressed: false,
                })
            }
        }
    }

    /// Runner gives up. `created` has no frozen edge to `agent_failed`.
    pub async fn mark_agent_failed(
        &self,
        purchase_id: &PurchaseId,
        reason: &str,
    ) -> Result<PurchaseRecord, PurchaseError> {
        let reason = clean_reason(reason)?;
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let mut row = db::require_row(db::fetch_purchase(&tx, purchase_id.as_str(), true).await?)?;
        if row.state == PurchaseState::AgentFailed {
            tx.commit().await?;
            return Ok(row.record());
        }
        let from = row.state;
        machine::change(from, PurchaseState::AgentFailed)?;
        row.state = PurchaseState::AgentFailed;
        self.write_state(&tx, &row, from, false).await?;
        db::append_event(
            &tx,
            purchase_id,
            EventType::AgentFailed,
            row.attempt_no,
            None,
            &payload(PurchaseState::AgentFailed, json!({ "reason": reason })),
        )
        .await?;
        let record = row.record();
        tx.commit().await?;
        Ok(record)
    }

    /// After `bad_buy_flagged`, move onto `canceling_card` along legal edges so
    /// the card broker can cancel and land on `bad_buy`.
    pub async fn begin_cancel_for_flag(
        &self,
        purchase_id: &PurchaseId,
    ) -> Result<PurchaseRecord, PurchaseError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let mut row = db::require_row(db::fetch_purchase(&tx, purchase_id.as_str(), true).await?)?;
        if row.state == PurchaseState::CancelingCard || row.state.is_terminal() {
            tx.commit().await?;
            return Ok(row.record());
        }
        if row.state == PurchaseState::CheckingOut {
            self.step(
                &tx,
                &mut row,
                PurchaseState::AwaitingReceipt,
                EventType::CheckoutCompleted,
                None,
                json!({ "order_id": null, "reason": "charged_no_receipt" }),
                false,
            )
            .await?;
        }
        if matches!(
            row.state,
            PurchaseState::AwaitingReceipt
                | PurchaseState::Retrying
                | PurchaseState::CardIssued
        ) {
            let from = row.state;
            machine::change(from, PurchaseState::CancelingCard)?;
            row.state = PurchaseState::CancelingCard;
            self.write_state(&tx, &row, from, false).await?;
        }
        let record = row.record();
        tx.commit().await?;
        Ok(record)
    }

    pub async fn watch(
        &self,
        purchase_id: PurchaseId,
        after_seq: i64,
    ) -> Result<mpsc::Receiver<Result<PurchaseEventRecord, PurchaseError>>, PurchaseError> {
        let after = after_seq.max(0);
        let client = self.pool.get().await?;
        let rows = db::watch_rows(&client, purchase_id.as_str(), after).await?;
        if rows.is_empty() {
            return Err(PurchaseError::Reason(ReasonCode::NotFound));
        }
        let (tx, rx) = mpsc::channel(32);
        let service = self.clone();
        tokio::spawn(async move {
            let _ = service.stream_events(tx, purchase_id, after).await;
        });
        Ok(rx)
    }

    async fn stream_events(
        &self,
        tx: mpsc::Sender<Result<PurchaseEventRecord, PurchaseError>>,
        purchase_id: PurchaseId,
        mut cursor: i64,
    ) -> Result<(), PurchaseError> {
        loop {
            let client = self.pool.get().await?;
            let rows = db::watch_rows(&client, purchase_id.as_str(), cursor).await?;
            if rows.is_empty() {
                let _ = tx
                    .send(Err(PurchaseError::Reason(ReasonCode::NotFound)))
                    .await;
                return Ok(());
            }
            let state = rows[0].state;
            let mut sent = false;
            for row in rows {
                let Some(seq) = row.seq else {
                    continue;
                };
                let payload_json = row.payload_json.unwrap_or_else(|| "{}".into());
                let event_state = state_from_payload(&payload_json, state);
                let at = row
                    .at
                    .map(format_time)
                    .unwrap_or_else(|| format_time(SystemTime::now()));
                let event = PurchaseEventRecord {
                    purchase_id: purchase_id.as_str().to_string(),
                    seq,
                    event_type: row.event_type.unwrap_or_default(),
                    idem_key: row.idem_key.unwrap_or_default(),
                    payload_json,
                    at,
                    state: event_state,
                };
                if tx.send(Ok(event)).await.is_err() {
                    return Ok(());
                }
                cursor = seq;
                sent = true;
            }
            if state.is_terminal() {
                let _ = sent;
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn ensure_runner(
        &self,
        purchase_id: &PurchaseId,
    ) -> Result<PurchaseRecord, PurchaseError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let mut row = db::require_row(db::fetch_purchase(&tx, purchase_id.as_str(), true).await?)?;
        if !matches!(
            row.state,
            PurchaseState::Created | PurchaseState::AgentRunning
        ) {
            tx.commit().await?;
            return Ok(row.record());
        }
        let created = db::event_payload(
            &tx,
            purchase_id,
            EventType::PurchaseCreated,
            row.attempt_no.max(1),
            None,
        )
        .await?;
        let prompt = created.as_ref().map(prompt_from).unwrap_or_default();
        let request = RunnerRequest {
            purchase_id: purchase_id.as_str().to_string(),
            arm: row.arm,
            prompt: prompt.clone(),
            simulated: row.simulated,
        };
        if row.state == PurchaseState::Created {
            let from = row.state;
            machine::change(from, PurchaseState::AgentRunning)?;
            row.state = PurchaseState::AgentRunning;
            self.write_state(&tx, &row, from, true).await?;
            db::append_event(
                &tx,
                purchase_id,
                EventType::AgentStarted,
                row.attempt_no,
                None,
                &payload(PurchaseState::AgentRunning, json!({ "prompt": prompt })),
            )
            .await?;
        } else {
            self.write_state(&tx, &row, row.state, true).await?;
        }
        let record = row.record();
        tx.commit().await?;
        if let Err(err) = self.runner.start_purchase(request).await {
            tracing::warn!(purchase_id = %purchase_id, error = %err, "runner start failed");
        }
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        db::clear_lease(&tx, purchase_id, &self.config.lease_owner).await?;
        tx.commit().await?;
        Ok(record)
    }

    /// Re-attach the runner after a crash once the card is ready for checkout.
    async fn ensure_checkout_runner(
        &self,
        purchase_id: &PurchaseId,
    ) -> Result<PurchaseRecord, PurchaseError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let row = db::require_row(db::fetch_purchase(&tx, purchase_id.as_str(), true).await?)?;
        if !matches!(
            row.state,
            PurchaseState::CardIssued | PurchaseState::CheckingOut | PurchaseState::Retrying
        ) {
            tx.commit().await?;
            return Ok(row.record());
        }
        let created = db::event_payload(
            &tx,
            purchase_id,
            EventType::PurchaseCreated,
            row.attempt_no.max(1),
            None,
        )
        .await?;
        let prompt = created.as_ref().map(prompt_from).unwrap_or_default();
        let request = RunnerRequest {
            purchase_id: purchase_id.as_str().to_string(),
            arm: row.arm,
            prompt,
            simulated: row.simulated,
        };
        self.write_state(&tx, &row, row.state, true).await?;
        let record = row.record();
        tx.commit().await?;
        if let Err(err) = self.runner.start_purchase(request).await {
            tracing::warn!(
                purchase_id = %purchase_id,
                error = %err,
                "checkout runner start failed"
            );
        }
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        db::clear_lease(&tx, purchase_id, &self.config.lease_owner).await?;
        tx.commit().await?;
        Ok(record)
    }

    async fn same_create(
        &self,
        tx: &impl GenericClient,
        row: &PurchaseRow,
        input: &CreatePurchase,
    ) -> Result<(), PurchaseError> {
        if row.user_id != input.user_id || row.arm != input.arm || row.simulated != input.simulated
        {
            return Err(PurchaseError::Reason(ReasonCode::Duplicate));
        }
        let created = db::event_payload(
            tx,
            &row.purchase_id,
            EventType::PurchaseCreated,
            row.attempt_no.max(1),
            None,
        )
        .await?
        .ok_or(PurchaseError::Reason(ReasonCode::Internal))?;
        if prompt_from(&created) != input.prompt {
            return Err(PurchaseError::Reason(ReasonCode::Duplicate));
        }
        Ok(())
    }

    async fn propose_in(
        &self,
        tx: &impl GenericClient,
        input: &ProposeCart,
    ) -> Result<ProposeResult, PurchaseError> {
        let mut row =
            db::require_row(db::fetch_purchase(tx, input.purchase_id.as_str(), true).await?)?;
        if db::load_mandate(tx, &row.purchase_id).await?.is_some() {
            return Err(PurchaseError::Reason(ReasonCode::AlreadySigned));
        }
        if !machine::accepts_cart(row.state) {
            return Err(PurchaseError::Illegal {
                from: row.state,
                to: PurchaseState::AwaitingSignature,
            });
        }
        let cart_id = input.cart.signed_cart_id.as_str();
        if let Some(owner) = db::signed_cart_owner(tx, cart_id).await? {
            if owner != row.purchase_id {
                return Err(PurchaseError::Reason(ReasonCode::Duplicate));
            }
            let existing = db::event_payload(
                tx,
                &row.purchase_id,
                EventType::CartProposed,
                row.attempt_no,
                Some(cart_id),
            )
            .await?
            .ok_or(PurchaseError::Reason(ReasonCode::Internal))?;
            let proposed = proposed_from(&existing)?;
            return Ok(ProposeResult {
                purchase: row.record(),
                mandate_id: proposed.mandate_id,
                canonical_json: proposed.canonical_json,
                mandate_hash_hex: proposed.mandate_hash,
                webauthn_challenge_b64url: proposed.webauthn_challenge_b64url,
                idempotent_replay: true,
            });
        }
        let key = db::store_public_key(tx, input.cart.merchant_id.as_str())
            .await?
            .ok_or(PurchaseError::Reason(ReasonCode::StoreSignatureInvalid))?;
        verify::verify_store_signature(
            &key,
            &input.cart.signing_bytes(),
            &input.cart.store_signature,
        )
        .map_err(PurchaseError::Reason)?;
        let stored = verify::stored_cart_json(&input.cart);
        db::insert_signed_cart(
            tx,
            &row.purchase_id,
            cart_id,
            input.cart.merchant_id.as_str(),
            &stored,
            &input.cart.store_signature,
            input.cart.body.total_cents,
        )
        .await?;
        if row.state == PurchaseState::Created {
            let created = db::event_payload(
                tx,
                &row.purchase_id,
                EventType::PurchaseCreated,
                row.attempt_no.max(1),
                None,
            )
            .await?;
            let prompt = created.as_ref().map(prompt_from).unwrap_or_default();
            self.step(
                tx,
                &mut row,
                PurchaseState::AgentRunning,
                EventType::AgentStarted,
                None,
                json!({ "prompt": prompt }),
                false,
            )
            .await?;
        }
        let expires = db::signing_deadline(tx, MANDATE_TTL.as_secs() as i64).await?;
        let mandate = core_types::CartMandate::try_new(
            MandateId::generate(),
            row.purchase_id.clone(),
            &input.cart,
            expires,
        )
        .map_err(PurchaseError::Reason)?;
        let (canonical, hash, challenge) = super::model::mandate_wire(&mandate);
        if row.state == PurchaseState::AgentRunning {
            let from = row.state;
            machine::change(from, PurchaseState::AwaitingSignature)?;
            row.state = PurchaseState::AwaitingSignature;
            self.write_state(tx, &row, from, false).await?;
        }
        db::append_event(
            tx,
            &row.purchase_id,
            EventType::CartProposed,
            row.attempt_no,
            Some(cart_id),
            &payload(
                PurchaseState::AwaitingSignature,
                json!({
                    "signed_cart_id": cart_id,
                    "mandate_id": mandate.mandate_id.as_str(),
                    "expires_at": mandate.expires_at_string(),
                    "mandate_hash": hash,
                    "canonical_json": canonical,
                    "webauthn_challenge_b64url": challenge,
                }),
            ),
        )
        .await?;
        Ok(ProposeResult {
            purchase: row.record(),
            mandate_id: mandate.mandate_id.as_str().to_string(),
            canonical_json: canonical,
            mandate_hash_hex: hash,
            webauthn_challenge_b64url: challenge,
            idempotent_replay: false,
        })
    }

    async fn approve_simulated_in(
        &self,
        tx: &impl GenericClient,
        purchase_id: &PurchaseId,
        signed_cart_id: &core_types::SignedCartId,
        mandate_id: &MandateId,
    ) -> Result<SignApply, PurchaseError> {
        let mut row = db::require_row(db::fetch_purchase(tx, purchase_id.as_str(), true).await?)?;
        if !row.simulated {
            return Err(PurchaseError::Reason(ReasonCode::InvalidArgument));
        }
        if let Some(mandate) = db::load_mandate(tx, &row.purchase_id).await? {
            let same = mandate.signed_cart_id.as_str() == signed_cart_id.as_str()
                && mandate.mandate_id.as_str() == mandate_id.as_str();
            if !same {
                let code = if row.state == PurchaseState::AwaitingSignature {
                    ReasonCode::NewerCart
                } else {
                    ReasonCode::AlreadySigned
                };
                return Ok(SignApply::Done(SignResult {
                    purchase: row.record(),
                    idempotent_replay: false,
                    error: Some(code),
                }));
            }
            if row.state == PurchaseState::LockingCart {
                return Ok(SignApply::Drive {
                    replay: true,
                    just_signed: false,
                });
            }
            let error = if row.state == PurchaseState::Expired {
                Some(ReasonCode::MandateExpired)
            } else {
                None
            };
            return Ok(SignApply::Done(SignResult {
                purchase: row.record(),
                idempotent_replay: true,
                error,
            }));
        }
        if row.state != PurchaseState::AwaitingSignature {
            return Err(PurchaseError::Illegal {
                from: row.state,
                to: PurchaseState::LockingCart,
            });
        }
        let raw = db::latest_cart_proposed(tx, &row.purchase_id)
            .await?
            .ok_or(PurchaseError::Reason(ReasonCode::InvalidArgument))?;
        let proposed = proposed_from(&raw)?;
        if proposed.signed_cart_id != signed_cart_id.as_str()
            || proposed.mandate_id != mandate_id.as_str()
        {
            return Ok(SignApply::Done(SignResult {
                purchase: row.record(),
                idempotent_replay: false,
                error: Some(ReasonCode::NewerCart),
            }));
        }
        if db::proposal_expired(tx, &row.purchase_id)
            .await?
            .unwrap_or(true)
        {
            self.expire_now(tx, &mut row).await?;
            return Ok(SignApply::Done(SignResult {
                purchase: row.record(),
                idempotent_replay: false,
                error: Some(ReasonCode::MandateExpired),
            }));
        }
        let cart_json = db::load_cart_json(tx, &proposed.signed_cart_id)
            .await?
            .ok_or(PurchaseError::Reason(ReasonCode::Internal))?;
        let cart = verify::cart_from_value(&cart_json)?;
        let expires = DateTime::parse_from_rfc3339(&proposed.expires_at)
            .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?
            .with_timezone(&Utc);
        let mandate_id = MandateId::parse(&proposed.mandate_id)
            .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?;
        let mandate =
            core_types::CartMandate::try_new(mandate_id, row.purchase_id.clone(), &cart, expires)
                .map_err(PurchaseError::Reason)?;
        let (canonical, hash, _) = super::model::mandate_wire(&mandate);
        if canonical != proposed.canonical_json || hash != proposed.mandate_hash {
            return Err(PurchaseError::Reason(ReasonCode::Internal));
        }
        let from = row.state;
        machine::change(from, PurchaseState::LockingCart)?;
        row.state = PurchaseState::LockingCart;
        self.write_state(tx, &row, from, true).await?;
        let signature = json!({ "simulated": true });
        let expires_at: SystemTime = mandate.expires_at.into();
        db::insert_mandate(
            tx,
            mandate.mandate_id.as_str(),
            &row.purchase_id,
            mandate.signed_cart_id.as_str(),
            &canonical,
            &hash,
            &signature,
            mandate.body.total_cents,
            mandate.merchant_id.as_str(),
            expires_at,
        )
        .await?;
        db::append_event(
            tx,
            &row.purchase_id,
            EventType::MandateSigned,
            row.attempt_no,
            None,
            &payload(
                PurchaseState::LockingCart,
                json!({
                    "mandate_id": mandate.mandate_id.as_str(),
                    "signed_cart_id": mandate.signed_cart_id.as_str(),
                    "mandate_hash": hash,
                    "simulated": true,
                }),
            ),
        )
        .await?;
        Ok(SignApply::Drive {
            replay: false,
            just_signed: true,
        })
    }

    async fn sign_in(
        &self,
        tx: &impl GenericClient,
        input: &SignMandate,
    ) -> Result<SignApply, PurchaseError> {
        let mut row =
            db::require_row(db::fetch_purchase(tx, input.purchase_id.as_str(), true).await?)?;
        if let Some(mandate) = db::load_mandate(tx, &row.purchase_id).await? {
            let same = mandate.signed_cart_id.as_str() == input.signed_cart_id.as_str()
                && mandate.mandate_id.as_str() == input.mandate_id.as_str();
            if !same {
                let code = if row.state == PurchaseState::AwaitingSignature {
                    ReasonCode::NewerCart
                } else {
                    ReasonCode::AlreadySigned
                };
                return Ok(SignApply::Done(SignResult {
                    purchase: row.record(),
                    idempotent_replay: false,
                    error: Some(code),
                }));
            }
            if row.state == PurchaseState::LockingCart {
                return Ok(SignApply::Drive {
                    replay: true,
                    just_signed: false,
                });
            }
            let error = if row.state == PurchaseState::Expired {
                Some(ReasonCode::MandateExpired)
            } else {
                None
            };
            return Ok(SignApply::Done(SignResult {
                purchase: row.record(),
                idempotent_replay: true,
                error,
            }));
        }
        if row.state != PurchaseState::AwaitingSignature {
            return Err(PurchaseError::Illegal {
                from: row.state,
                to: PurchaseState::LockingCart,
            });
        }
        let raw = db::latest_cart_proposed(tx, &row.purchase_id)
            .await?
            .ok_or(PurchaseError::Reason(ReasonCode::InvalidArgument))?;
        let proposed = proposed_from(&raw)?;
        if proposed.signed_cart_id != input.signed_cart_id.as_str()
            || proposed.mandate_id != input.mandate_id.as_str()
        {
            return Ok(SignApply::Done(SignResult {
                purchase: row.record(),
                idempotent_replay: false,
                error: Some(ReasonCode::NewerCart),
            }));
        }
        if db::proposal_expired(tx, &row.purchase_id)
            .await?
            .unwrap_or(true)
        {
            self.expire_now(tx, &mut row).await?;
            return Ok(SignApply::Done(SignResult {
                purchase: row.record(),
                idempotent_replay: false,
                error: Some(ReasonCode::MandateExpired),
            }));
        }
        let cart_json = db::load_cart_json(tx, &proposed.signed_cart_id)
            .await?
            .ok_or(PurchaseError::Reason(ReasonCode::Internal))?;
        let cart = verify::cart_from_value(&cart_json)?;
        let expires = DateTime::parse_from_rfc3339(&proposed.expires_at)
            .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?
            .with_timezone(&Utc);
        let mandate_id = MandateId::parse(&proposed.mandate_id)
            .map_err(|_| PurchaseError::Reason(ReasonCode::Internal))?;
        let mandate =
            core_types::CartMandate::try_new(mandate_id, row.purchase_id.clone(), &cart, expires)
                .map_err(PurchaseError::Reason)?;
        let (canonical, hash, _) = super::model::mandate_wire(&mandate);
        if canonical != proposed.canonical_json || hash != proposed.mandate_hash {
            return Err(PurchaseError::Reason(ReasonCode::Internal));
        }
        let Some(credential) = db::lock_credential(tx, &input.assertion.credential_id).await?
        else {
            return Ok(sign_rejected(&row, ReasonCode::NotFound));
        };
        if credential.user_id != row.user_id {
            return Ok(sign_rejected(&row, ReasonCode::InvalidArgument));
        }
        let challenge = mandate.mandate_hash();
        let passkey_document = credential.public_key.first() == Some(&b'{');
        let new_count = if passkey_document {
            if !input.passkey_verified {
                return Ok(sign_rejected(&row, ReasonCode::InvalidArgument));
            }
            None
        } else {
            match verify::verify_assertion(
                &self.config.rp_id,
                &self.config.origin,
                &challenge,
                &input.assertion,
                &credential.public_key,
                credential.sign_count,
            ) {
                Ok(count) => count,
                Err(code) => return Ok(sign_rejected(&row, code)),
            }
        };
        if let Some(count) = new_count {
            let updated = db::update_sign_count(
                tx,
                &input.assertion.credential_id,
                count,
                credential.sign_count,
            )
            .await?;
            if !updated {
                return Ok(sign_rejected(&row, ReasonCode::Duplicate));
            }
        }
        let from = row.state;
        machine::change(from, PurchaseState::LockingCart)?;
        row.state = PurchaseState::LockingCart;
        self.write_state(tx, &row, from, true).await?;
        let signature = json!({
            "credential_id": input.assertion.credential_id,
            "authenticator_data": verify::b64url(&input.assertion.authenticator_data),
            "client_data_json": verify::b64url(&input.assertion.client_data_json),
            "signature": verify::b64url(&input.assertion.signature),
        });
        let expires_at: SystemTime = mandate.expires_at.into();
        db::insert_mandate(
            tx,
            mandate.mandate_id.as_str(),
            &row.purchase_id,
            mandate.signed_cart_id.as_str(),
            &canonical,
            &hash,
            &signature,
            mandate.body.total_cents,
            mandate.merchant_id.as_str(),
            expires_at,
        )
        .await?;
        db::append_event(
            tx,
            &row.purchase_id,
            EventType::MandateSigned,
            row.attempt_no,
            None,
            &payload(
                PurchaseState::LockingCart,
                json!({
                    "mandate_id": mandate.mandate_id.as_str(),
                    "signed_cart_id": mandate.signed_cart_id.as_str(),
                    "mandate_hash": hash,
                }),
            ),
        )
        .await?;
        Ok(SignApply::Drive {
            replay: false,
            just_signed: true,
        })
    }

    async fn drive_lock(&self, purchase_id: &PurchaseId) -> Result<PurchaseRecord, PurchaseError> {
        let phase = {
            let mut client = self.pool.get().await?;
            let tx = client.transaction().await?;
            let row = db::require_row(db::fetch_purchase(&tx, purchase_id.as_str(), true).await?)?;
            let phase = self.inspect_lock(&tx, row).await?;
            tx.commit().await?;
            phase
        };
        match phase {
            LockPhase::Finished(record) => Ok(record),
            LockPhase::NeedStore { cart_id, arm } => {
                self.call_lock(purchase_id, &cart_id, arm).await?;
                self.persist_lock_confirmed(purchase_id, &cart_id, arm)
                    .await?;
                hit(faults::FaultPoint::AfterLockConfirmed).await?;
                self.persist_card_requested(purchase_id).await
            }
            LockPhase::NeedCard => self.persist_card_requested(purchase_id).await,
        }
    }

    async fn inspect_lock(
        &self,
        tx: &impl GenericClient,
        mut row: PurchaseRow,
    ) -> Result<LockPhase, PurchaseError> {
        if row.state != PurchaseState::LockingCart {
            return Ok(LockPhase::Finished(row.record()));
        }
        let mandate = db::load_mandate(tx, &row.purchase_id)
            .await?
            .ok_or(PurchaseError::Reason(ReasonCode::Internal))?;
        let card_requested = db::event_payload(
            tx,
            &row.purchase_id,
            EventType::CardRequested,
            row.attempt_no,
            None,
        )
        .await?
        .is_some();
        if card_requested {
            let from = row.state;
            row.state = PurchaseState::IssuingCard;
            self.write_state(tx, &row, from, false).await?;
            return Ok(LockPhase::Finished(row.record()));
        }
        let expired = db::mandate_expired(tx, &row.purchase_id)
            .await?
            .unwrap_or(true);
        if expired {
            if db::card_exists(tx, &row.purchase_id).await? {
                return Ok(LockPhase::Finished(row.record()));
            }
            self.expire_now(tx, &mut row).await?;
            return Ok(LockPhase::Finished(row.record()));
        }
        let locked = db::event_payload(
            tx,
            &row.purchase_id,
            EventType::LockConfirmed,
            row.attempt_no,
            None,
        )
        .await?
        .is_some();
        if locked {
            Ok(LockPhase::NeedCard)
        } else {
            Ok(LockPhase::NeedStore {
                cart_id: mandate.signed_cart_id.as_str().to_string(),
                arm: row.arm,
            })
        }
    }

    async fn persist_lock_confirmed(
        &self,
        purchase_id: &PurchaseId,
        cart_id: &str,
        arm: core_types::Arm,
    ) -> Result<(), PurchaseError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let row = db::require_row(db::fetch_purchase(&tx, purchase_id.as_str(), true).await?)?;
        if row.state != PurchaseState::LockingCart {
            tx.commit().await?;
            return Ok(());
        }
        let exists = db::event_payload(
            &tx,
            purchase_id,
            EventType::LockConfirmed,
            row.attempt_no,
            None,
        )
        .await?
        .is_some();
        if !exists {
            self.write_state(&tx, &row, row.state, true).await?;
            db::append_event(
                &tx,
                purchase_id,
                EventType::LockConfirmed,
                row.attempt_no,
                None,
                &payload(
                    PurchaseState::LockingCart,
                    json!({
                        "signed_cart_id": cart_id,
                        "arm": arm.as_str(),
                    }),
                ),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn persist_card_requested(
        &self,
        purchase_id: &PurchaseId,
    ) -> Result<PurchaseRecord, PurchaseError> {
        let mut client = self.pool.get().await?;
        let tx = client.transaction().await?;
        let mut row = db::require_row(db::fetch_purchase(&tx, purchase_id.as_str(), true).await?)?;
        if row.state != PurchaseState::LockingCart {
            tx.commit().await?;
            return Ok(row.record());
        }
        let expired = db::mandate_expired(&tx, purchase_id).await?.unwrap_or(true);
        let card = db::card_exists(&tx, purchase_id).await?;
        if expired && !card {
            self.expire_now(&tx, &mut row).await?;
            tx.commit().await?;
            return Ok(row.record());
        }
        let from = row.state;
        machine::change(from, PurchaseState::IssuingCard)?;
        row.state = PurchaseState::IssuingCard;
        self.write_state(&tx, &row, from, false).await?;
        db::append_event(
            &tx,
            purchase_id,
            EventType::CardRequested,
            row.attempt_no,
            None,
            &payload(
                PurchaseState::IssuingCard,
                json!({ "idempotency_key": core_types::card_idempotency_key(purchase_id) }),
            ),
        )
        .await?;
        let record = row.record();
        tx.commit().await?;
        // Q108: I3 hits `after:card_requested` immediately before create_card.
        Ok(record)
    }

    async fn call_lock(
        &self,
        purchase_id: &PurchaseId,
        cart_id: &str,
        arm: core_types::Arm,
    ) -> Result<(), PurchaseError> {
        let attempts = self.config.attempts();
        for n in 0..attempts {
            match self
                .locker
                .lock_cart(purchase_id.as_str(), cart_id, arm)
                .await
            {
                Ok(outcome) => {
                    if outcome.idempotent_replay {
                        tracing::info!(
                            purchase_id = %purchase_id,
                            "lock cart idempotent replay"
                        );
                    }
                    accept_lock_outcome(purchase_id.as_str(), cart_id, arm, &outcome)?;
                    return Ok(());
                }
                Err(LockCartError::Conflict(message)) => {
                    tracing::warn!(purchase_id = %purchase_id, error = %message, "lock cart conflict");
                    return Err(PurchaseError::Reason(ReasonCode::LockConflict));
                }
                Err(LockCartError::Retryable(message)) => {
                    tracing::warn!(purchase_id = %purchase_id, error = %message, attempt = n + 1, "lock cart failed");
                    if n + 1 == attempts {
                        return Err(PurchaseError::Reason(ReasonCode::Unavailable));
                    }
                    let delay = self.config.lock_backoff.saturating_mul(1u32 << n.min(8));
                    tokio::time::sleep(delay).await;
                }
            }
        }
        Err(PurchaseError::Reason(ReasonCode::Unavailable))
    }

    async fn checkout_in(
        &self,
        tx: &impl GenericClient,
        input: &CheckoutCart,
    ) -> Result<PurchaseRecord, PurchaseError> {
        let mut row =
            db::require_row(db::fetch_purchase(tx, input.purchase_id.as_str(), true).await?)?;
        // Arm A (Q106): persist agent_cart_total_cents while still issuing so
        // CardBroker can create the card. Do not start checkout until card_issued.
        if input.attempt_no == row.attempt_no && row.state == PurchaseState::IssuingCard {
            return self.persist_agent_cart(tx, &mut row, input.body.total_cents).await;
        }
        if input.attempt_no == row.attempt_no && row.state == PurchaseState::CheckingOut {
            return self.persist_agent_cart(tx, &mut row, input.body.total_cents).await;
        }
        if input.attempt_no == row.attempt_no + 1
            && matches!(
                row.state,
                PurchaseState::CheckingOut | PurchaseState::Retrying
            )
        {
            if row.state == PurchaseState::CheckingOut {
                self.mark_rejected(tx, &mut row, "unspecified").await?;
            }
            self.bump_attempt(tx, &mut row).await?;
        }
        if input.attempt_no != row.attempt_no {
            return Err(PurchaseError::Reason(ReasonCode::InvalidArgument));
        }
        if !matches!(
            row.state,
            PurchaseState::CardIssued | PurchaseState::Retrying
        ) {
            return Err(PurchaseError::Illegal {
                from: row.state,
                to: PurchaseState::CheckingOut,
            });
        }
        row.agent_cart_total_cents = Some(input.body.total_cents);
        self.step(
            tx,
            &mut row,
            PurchaseState::CheckingOut,
            EventType::CheckoutStarted,
            None,
            checkout_body(&input.body),
            false,
        )
        .await?;
        Ok(row.record())
    }

    /// Set `agent_cart_total_cents` without changing state. Used for arm A issue
    /// (IssuingCard) and for idempotent CheckingOut reports.
    async fn persist_agent_cart(
        &self,
        tx: &impl GenericClient,
        row: &mut PurchaseRow,
        total_cents: i64,
    ) -> Result<PurchaseRecord, PurchaseError> {
        if let Some(existing) = row.agent_cart_total_cents {
            if existing != total_cents {
                return Err(PurchaseError::Reason(ReasonCode::InvalidArgument));
            }
        } else {
            row.agent_cart_total_cents = Some(total_cents);
            self.write_state(tx, row, row.state, false).await?;
        }
        Ok(row.record())
    }

    async fn mark_rejected(
        &self,
        tx: &impl GenericClient,
        row: &mut PurchaseRow,
        reason: &str,
    ) -> Result<(), PurchaseError> {
        let attempt = row.attempt_no;
        self.step(
            tx,
            row,
            PurchaseState::Retrying,
            EventType::CheckoutRejected,
            None,
            json!({ "attempt_no": attempt, "reason": reason }),
            false,
        )
        .await?;
        Ok(())
    }

    async fn bump_attempt(
        &self,
        tx: &impl GenericClient,
        row: &mut PurchaseRow,
    ) -> Result<(), PurchaseError> {
        let from_attempt = row.attempt_no;
        let next = from_attempt
            .checked_add(1)
            .ok_or(PurchaseError::Reason(ReasonCode::InvalidArgument))?;
        row.attempt_no = next;
        self.write_state(tx, row, row.state, false).await?;
        db::append_event(
            tx,
            &row.purchase_id,
            EventType::AttemptBumped,
            next,
            None,
            &payload(
                row.state,
                json!({ "from_attempt": from_attempt, "attempt_no": next }),
            ),
        )
        .await?;
        Ok(())
    }

    async fn receipt_in(
        &self,
        tx: &impl GenericClient,
        input: &PostReceipt,
    ) -> Result<super::model::ReceiptResult, PurchaseError> {
        use super::model::{CheckResult, ReceiptResult};
        if input.receipt.purchase_id != input.purchase_id {
            return Err(PurchaseError::Reason(ReasonCode::InvalidArgument));
        }
        let mut row =
            db::require_row(db::fetch_purchase(tx, input.purchase_id.as_str(), true).await?)?;
        let order_id = input.receipt.order_id.as_str();
        if let Some(existing) = db::load_receipt(tx, order_id).await? {
            if existing.purchase_id != row.purchase_id {
                return Err(PurchaseError::Reason(ReasonCode::Duplicate));
            }
            let check_result = CheckResult::parse(&existing.check_result)
                .ok_or(PurchaseError::Reason(ReasonCode::Internal))?;
            return Ok(ReceiptResult {
                purchase: row.record(),
                check_result,
                check_reason: existing.check_reason,
                idempotent_replay: true,
            });
        }
        if !machine::accepts_receipt(row.state) {
            return Err(PurchaseError::Illegal {
                from: row.state,
                to: PurchaseState::AwaitingReceipt,
            });
        }
        let mandate_row = db::load_mandate(tx, &row.purchase_id)
            .await?
            .ok_or(PurchaseError::Reason(ReasonCode::Internal))?;
        let mandate = self.mandate_for_check(tx, &row, &mandate_row).await?;
        let key = db::store_public_key(tx, input.receipt.merchant_id.as_str()).await?;
        let finding = verify::assess_receipt(&mandate, &input.receipt, key.as_deref());
        let stored = verify::stored_receipt_json(&input.receipt);
        db::insert_receipt(
            tx,
            order_id,
            &row.purchase_id,
            &stored,
            &input.receipt.store_signature,
            finding.result.as_str(),
            &finding.reason,
        )
        .await?;
        let order = Some(order_id);
        if row.state == PurchaseState::CancelingCard || row.state.is_terminal() {
            self.record_receipt_events(tx, &row, order_id, &finding)
                .await?;
            return Ok(ReceiptResult {
                purchase: row.record(),
                check_result: finding.result,
                check_reason: finding.reason,
                idempotent_replay: false,
            });
        }
        if matches!(
            row.state,
            PurchaseState::CardIssued | PurchaseState::Retrying
        ) {
            self.step(
                tx,
                &mut row,
                PurchaseState::CheckingOut,
                EventType::CheckoutStarted,
                None,
                json!({ "total_cents": input.receipt.body.total_cents, "order_id": order_id }),
                false,
            )
            .await?;
        }
        if row.state == PurchaseState::CheckingOut {
            self.step(
                tx,
                &mut row,
                PurchaseState::AwaitingReceipt,
                EventType::CheckoutCompleted,
                None,
                json!({ "order_id": order_id }),
                false,
            )
            .await?;
        }
        db::append_event(
            tx,
            &row.purchase_id,
            EventType::ReceiptPosted,
            row.attempt_no,
            order,
            &payload(
                row.state,
                json!({ "order_id": order_id, "check_result": finding.result.as_str() }),
            ),
        )
        .await?;
        let from = row.state;
        machine::change(from, PurchaseState::CancelingCard)?;
        row.state = PurchaseState::CancelingCard;
        self.write_state(tx, &row, from, false).await?;
        db::append_event(
            tx,
            &row.purchase_id,
            EventType::ReceiptChecked,
            row.attempt_no,
            order,
            &payload(
                PurchaseState::CancelingCard,
                json!({
                    "order_id": order_id,
                    "check_result": finding.result.as_str(),
                    "check_reason": finding.reason,
                }),
            ),
        )
        .await?;
        if finding.result == CheckResult::Mismatch {
            db::append_event(
                tx,
                &row.purchase_id,
                EventType::BadBuyFlagged,
                row.attempt_no,
                None,
                &payload(
                    PurchaseState::CancelingCard,
                    json!({ "order_id": order_id, "reason": finding.reason }),
                ),
            )
            .await?;
        }
        Ok(ReceiptResult {
            purchase: row.record(),
            check_result: finding.result,
            check_reason: finding.reason,
            idempotent_replay: false,
        })
    }

    async fn record_receipt_events(
        &self,
        tx: &impl GenericClient,
        row: &PurchaseRow,
        order_id: &str,
        finding: &verify::ReceiptFinding,
    ) -> Result<(), PurchaseError> {
        let order = Some(order_id);
        db::append_event(
            tx,
            &row.purchase_id,
            EventType::ReceiptPosted,
            row.attempt_no,
            order,
            &payload(
                row.state,
                json!({ "order_id": order_id, "check_result": finding.result.as_str() }),
            ),
        )
        .await?;
        db::append_event(
            tx,
            &row.purchase_id,
            EventType::ReceiptChecked,
            row.attempt_no,
            order,
            &payload(
                row.state,
                json!({
                    "order_id": order_id,
                    "check_result": finding.result.as_str(),
                    "check_reason": finding.reason,
                }),
            ),
        )
        .await?;
        if finding.result == super::model::CheckResult::Mismatch {
            db::append_event(
                tx,
                &row.purchase_id,
                EventType::BadBuyFlagged,
                row.attempt_no,
                None,
                &payload(
                    row.state,
                    json!({ "order_id": order_id, "reason": finding.reason }),
                ),
            )
            .await?;
        }
        Ok(())
    }

    async fn mandate_for_check(
        &self,
        tx: &impl GenericClient,
        row: &PurchaseRow,
        mandate: &db::MandateRow,
    ) -> Result<core_types::CartMandate, PurchaseError> {
        let value = db::load_cart_json(tx, mandate.signed_cart_id.as_str())
            .await?
            .ok_or(PurchaseError::Reason(ReasonCode::Internal))?;
        let cart = verify::cart_from_value(&value)?;
        let expires = DateTime::from_timestamp(mandate.expires_at.timestamp(), 0)
            .ok_or(PurchaseError::Reason(ReasonCode::Internal))?;
        core_types::CartMandate::try_new(
            mandate.mandate_id.clone(),
            row.purchase_id.clone(),
            &cart,
            expires,
        )
        .map_err(PurchaseError::Reason)
    }

    #[allow(clippy::too_many_arguments)]
    async fn step(
        &self,
        tx: &impl GenericClient,
        row: &mut PurchaseRow,
        to: PurchaseState,
        event: EventType,
        external: Option<&str>,
        extra: Value,
        hold_lease: bool,
    ) -> Result<(), PurchaseError> {
        let from = row.state;
        if from != to {
            machine::change(from, to)?;
            row.state = to;
            self.write_state(tx, row, from, hold_lease).await?;
        }
        db::append_event(
            tx,
            &row.purchase_id,
            event,
            row.attempt_no,
            external,
            &payload(to, extra),
        )
        .await?;
        Ok(())
    }

    async fn expire_now(
        &self,
        tx: &impl GenericClient,
        row: &mut PurchaseRow,
    ) -> Result<bool, PurchaseError> {
        if db::card_exists(tx, &row.purchase_id).await? {
            return Ok(false);
        }
        let from = row.state;
        machine::change(from, PurchaseState::Expired)?;
        row.state = PurchaseState::Expired;
        self.write_state(tx, row, from, false).await?;
        db::append_event(
            tx,
            &row.purchase_id,
            EventType::Expired,
            row.attempt_no,
            None,
            &payload(
                PurchaseState::Expired,
                json!({ "reason": ReasonCode::MandateExpired.as_str() }),
            ),
        )
        .await?;
        Ok(true)
    }

    async fn write_state(
        &self,
        tx: &impl GenericClient,
        row: &PurchaseRow,
        from: PurchaseState,
        hold_lease: bool,
    ) -> Result<(), PurchaseError> {
        let updated = db::cas_update(
            tx,
            row,
            from,
            &self.config.lease_owner,
            self.lease_secs(),
            hold_lease,
        )
        .await?;
        if updated {
            Ok(())
        } else {
            tracing::warn!(
                purchase_id = %row.purchase_id,
                from = %from,
                to = %row.state,
                "purchase compare-and-set missed"
            );
            Err(PurchaseError::Reason(ReasonCode::LeaseHeld))
        }
    }

    fn lease_secs(&self) -> i64 {
        i64::try_from(LEASE_TTL.as_secs()).unwrap_or(45)
    }
}

enum SignApply {
    Done(SignResult),
    Drive { replay: bool, just_signed: bool },
}

enum LockPhase {
    Finished(PurchaseRecord),
    NeedStore {
        cart_id: String,
        arm: core_types::Arm,
    },
    NeedCard,
}

fn sign_rejected(row: &PurchaseRow, code: ReasonCode) -> SignApply {
    SignApply::Done(SignResult {
        purchase: row.record(),
        idempotent_replay: false,
        error: Some(code),
    })
}

fn reason_of(err: &PurchaseError) -> ReasonCode {
    match err {
        PurchaseError::Reason(code) => *code,
        PurchaseError::Illegal { .. } => ReasonCode::InvalidArgument,
        PurchaseError::Db(_) => ReasonCode::Internal,
    }
}

fn prompt_from(value: &Value) -> String {
    value
        .get("prompt")
        .and_then(|item| item.as_str())
        .unwrap_or("")
        .to_string()
}

fn clean_reason(reason: &str) -> Result<String, PurchaseError> {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return Ok("unspecified".into());
    }
    if trimmed.len() > 200 {
        return Err(PurchaseError::Reason(ReasonCode::InvalidArgument));
    }
    Ok(trimmed.to_string())
}

fn checkout_body(body: &core_types::CartBody) -> Value {
    json!({
        "total_cents": body.total_cents,
        "tax_cents": body.tax_cents,
        "currency": body.currency.as_str(),
        "promo": body.promo,
        "items": body.items,
    })
}

fn state_from_payload(payload_json: &str, fallback: PurchaseState) -> PurchaseState {
    serde_json::from_str::<Value>(payload_json)
        .ok()
        .and_then(|value| {
            value
                .get("state")
                .and_then(|item| item.as_str())
                .and_then(PurchaseState::parse)
        })
        .unwrap_or(fallback)
}

fn format_time(time: SystemTime) -> String {
    DateTime::<Utc>::from(time).to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

async fn hit(point: faults::FaultPoint) -> Result<(), PurchaseError> {
    faults::hit(point)
        .await
        .map_err(|_| PurchaseError::Reason(ReasonCode::Unavailable))
}

fn decode_hex32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(out)
}
