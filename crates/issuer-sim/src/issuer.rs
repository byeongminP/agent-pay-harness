use crate::config::{SimConfigError, SimFaults, SimIssuerConfig};
use crate::crypto::{
    authorization_id, charge_fingerprint, event_id, material, unknown_card_id, EXP_MONTH, EXP_YEAR,
};
use crate::payload::{
    event, Snapshot, AUTH_CLOSED, AUTH_PENDING, EVENT_CREATED, EVENT_REQUEST, EVENT_UPDATED,
    REASON_CARD_CANCELED, REASON_SPENDING_CONTROLS, REASON_VERIFICATION_FAILED,
    REASON_WEBHOOK_APPROVED, REASON_WEBHOOK_DECLINED, REASON_WEBHOOK_TIMEOUT,
};
use async_trait::async_trait;
use core_types::{
    CardStatus, CreateCardRequest, Currency, IssuedCard, Issuer, IssuerError, MerchantId,
    SensitiveCard,
};
use faults::FaultPoint;
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use tokio::sync::Mutex;

const WEBHOOK_ATTEMPTS: usize = 3;
const REALTIME_ATTEMPTS: usize = 3;
const REALTIME_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(1500);

/// A charge the store submits after it has the card number.
/// `Debug` redacts `pan` and `cvc`.
#[derive(Clone)]
pub struct ChargeRequest {
    pub pan: String,
    pub cvc: String,
    pub exp_month: u32,
    pub exp_year: u32,
    pub amount_cents: i64,
    pub currency: Currency,
    pub merchant_id: MerchantId,
    /// Caller should pass the checkout key `{purchase_id}:{attempt_no}`.
    pub idempotency_key: String,
}

impl fmt::Debug for ChargeRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChargeRequest")
            .field("pan", &"[redacted]")
            .field("cvc", &"[redacted]")
            .field("exp_month", &self.exp_month)
            .field("exp_year", &self.exp_year)
            .field("amount_cents", &self.amount_cents)
            .field("currency", &self.currency.as_str())
            .field("merchant_id", &self.merchant_id.as_str())
            .field("idempotency_key", &self.idempotency_key)
            .finish()
    }
}

/// Issuer-side result of a charge. Safe to log: it has no PAN or CVC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChargeOutcome {
    pub authorization_id: String,
    pub card_id: String,
    pub purchase_id: String,
    pub amount_cents: i64,
    pub merchant_id: String,
    /// Issuer decision. False when the gateway approved and `approval_lost` is set.
    pub approved: bool,
    /// Stripe `request_history.reason` on the closed authorization.
    pub reason: String,
    /// Stripe authorization `status` after the decision. Always `closed`.
    pub status: String,
    pub gateway_called: bool,
    /// `Some` only when the realtime response had a boolean `approved`.
    pub gateway_approved: Option<bool>,
    pub approval_lost: bool,
    pub realtime_event_id: Option<String>,
    /// Async event ids in the order they are sent. A duplicate repeats an id.
    pub webhook_event_ids: Vec<String>,
}

#[derive(Clone)]
pub struct SimIssuer {
    inner: Arc<Inner>,
}

struct Inner {
    config: SimIssuerConfig,
    http: reqwest::Client,
    state: Mutex<State>,
}

struct State {
    by_pan: HashMap<String, Arc<Mutex<Card>>>,
    by_id: HashMap<String, Arc<Mutex<Card>>>,
    create_keys: HashMap<String, Arc<Mutex<Card>>>,
    orphans: HashMap<String, StoredCharge>,
}

struct Card {
    purchase_id: String,
    idempotency_key: String,
    cardholder_name: String,
    card_id: String,
    pan: String,
    cvc: String,
    exp_month: u32,
    exp_year: u32,
    last4: String,
    spending_limit_cents: i64,
    merchant_lock: String,
    currency: String,
    status: CardStatus,
    spent_cents: i64,
    charges: HashMap<String, StoredCharge>,
}

struct StoredCharge {
    fingerprint: [u8; 32],
    outcome: ChargeOutcome,
    events: Vec<PendingWebhook>,
    next_event: usize,
}

struct PendingWebhook {
    event_id: String,
    timestamp: u64,
    body: Vec<u8>,
}

enum UnknownCard {
    Declined(Box<ChargeOutcome>),
    Appeared,
}

struct Decision {
    approved: bool,
    reason: &'static str,
    gateway_called: bool,
    gateway_approved: Option<bool>,
    approval_lost: bool,
    realtime_event_id: Option<String>,
}

impl SimIssuer {
    pub fn new(config: SimIssuerConfig) -> Result<Self, SimConfigError> {
        check_url(&config.realtime_url)?;
        check_url(&config.webhook_url)?;
        if config.realtime_timeout.is_zero() {
            return Err(SimConfigError::BadTimeout);
        }
        let http = reqwest::Client::builder()
            .timeout(config.realtime_timeout)
            .connect_timeout(config.realtime_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("agent-pay-harness-issuer-sim")
            .build()
            .map_err(|err| SimConfigError::Http(err.to_string()))?;
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                http,
                state: Mutex::new(State {
                    by_pan: HashMap::new(),
                    by_id: HashMap::new(),
                    create_keys: HashMap::new(),
                    orphans: HashMap::new(),
                }),
            }),
        })
    }

    pub fn seed(&self) -> u64 {
        self.inner.config.seed
    }

    pub fn faults(&self) -> SimFaults {
        self.inner.config.faults
    }

    pub fn now_unix(&self) -> u64 {
        self.inner.config.now_unix
    }

    /// Charge a card. Same `idempotency_key` and same parameters return the same
    /// outcome and do not ask the gateway again. A network failure delivering
    /// async webhooks returns [`IssuerError::Unavailable`]; the retry resends
    /// the remaining events.
    ///
    /// The gateway response is only the boolean `approved`. Anything else,
    /// including a non-2xx or a timeout, is a lost reply and the charge is
    /// declined (`webhook_timeout`), matching the required Stripe timeout fallback.
    pub async fn charge(&self, request: ChargeRequest) -> Result<ChargeOutcome, IssuerError> {
        self.ensure_available()?;
        validate_charge(&request)?;
        let fingerprint = charge_fingerprint(
            self.seed(),
            &request.pan,
            &request.cvc,
            request.exp_month,
            request.exp_year,
            request.amount_cents,
            request.merchant_id.as_str(),
        );

        for _ in 0..2 {
            let card = {
                let mut state = self.inner.state.lock().await;
                if let Some(outcome) =
                    take_orphan(&mut state, &request.idempotency_key, fingerprint)?
                {
                    return Ok(outcome);
                }
                state.by_pan.get(&request.pan).cloned()
            };

            let Some(card) = card else {
                match self.decline_unknown(&request, fingerprint).await? {
                    UnknownCard::Declined(outcome) => return Ok(*outcome),
                    // Inserted between the two lookups. Retry the lookup once.
                    UnknownCard::Appeared => continue,
                }
            };

            return self.charge_known(card, &request, fingerprint).await;
        }
        Err(IssuerError::Unavailable)
    }

    async fn charge_known(
        &self,
        card: Arc<Mutex<Card>>,
        request: &ChargeRequest,
        fingerprint: [u8; 32],
    ) -> Result<ChargeOutcome, IssuerError> {
        let mut card = card.lock().await;
        if card.cvc != request.cvc
            || card.exp_month != request.exp_month
            || card.exp_year != request.exp_year
        {
            return self
                .commit(
                    &mut card,
                    request,
                    fingerprint,
                    Decision {
                        approved: false,
                        reason: REASON_VERIFICATION_FAILED,
                        gateway_called: false,
                        gateway_approved: None,
                        approval_lost: false,
                        realtime_event_id: None,
                    },
                )
                .await;
        }
        if let Some(existing) = card.charges.get(&request.idempotency_key) {
            if existing.fingerprint != fingerprint {
                return Err(IssuerError::Rejected(
                    "idempotency key reused with different parameters".into(),
                ));
            }
        }
        if card.charges.contains_key(&request.idempotency_key) {
            let stored = card
                .charges
                .get_mut(&request.idempotency_key)
                .expect("checked");
            self.deliver(stored).await?;
            return Ok(stored.outcome.clone());
        }

        let decision = if card.status != CardStatus::Active {
            local(REASON_CARD_CANCELED)
        } else if request.merchant_id.as_str() != card.merchant_lock
            || over_limit(
                card.spent_cents,
                request.amount_cents,
                card.spending_limit_cents,
            )
        {
            local(REASON_SPENDING_CONTROLS)
        } else {
            self.ask_gateway(&card, request).await
        };
        if decision.approved {
            card.spent_cents = card
                .spent_cents
                .checked_add(request.amount_cents)
                .ok_or_else(|| IssuerError::Rejected("amount overflow".into()))?;
        }
        self.commit(&mut card, request, fingerprint, decision).await
    }

    fn ensure_available(&self) -> Result<(), IssuerError> {
        if self.inner.config.faults.unavailable {
            tracing::warn!("sim issuer unavailable fault");
            Err(IssuerError::Unavailable)
        } else {
            Ok(())
        }
    }

    async fn decline_unknown(
        &self,
        request: &ChargeRequest,
        fingerprint: [u8; 32],
    ) -> Result<UnknownCard, IssuerError> {
        let mut state = self.inner.state.lock().await;
        if let Some(outcome) = take_orphan(&mut state, &request.idempotency_key, fingerprint)? {
            return Ok(UnknownCard::Declined(Box::new(outcome)));
        }
        if state.by_pan.contains_key(&request.pan) {
            return Ok(UnknownCard::Appeared);
        }
        let card_id = unknown_card_id(self.seed(), &request.idempotency_key);
        let outcome = ChargeOutcome {
            authorization_id: authorization_id(self.seed(), &card_id, &request.idempotency_key),
            card_id,
            purchase_id: String::new(),
            amount_cents: request.amount_cents,
            merchant_id: request.merchant_id.as_str().to_string(),
            approved: false,
            reason: REASON_VERIFICATION_FAILED.to_string(),
            status: AUTH_CLOSED.to_string(),
            gateway_called: false,
            gateway_approved: None,
            approval_lost: false,
            realtime_event_id: None,
            webhook_event_ids: Vec::new(),
        };
        tracing::info!(
            authorization_id = %outcome.authorization_id,
            reason = REASON_VERIFICATION_FAILED,
            "sim issuer charge declined before the gateway",
        );
        state.orphans.insert(
            request.idempotency_key.clone(),
            StoredCharge {
                fingerprint,
                outcome: outcome.clone(),
                events: Vec::new(),
                next_event: 0,
            },
        );
        Ok(UnknownCard::Declined(Box::new(outcome)))
    }

    async fn ask_gateway(&self, card: &Card, request: &ChargeRequest) -> Decision {
        let auth_id = authorization_id(self.seed(), &card.card_id, &request.idempotency_key);
        let event_id = event_id(self.seed(), "request", &auth_id);
        let mut snapshot = pending_snapshot(card, request, &auth_id);
        snapshot.auth_created = self.now_unix();
        let built = event(&snapshot, &event_id, EVENT_REQUEST, snapshot.auth_created);
        // A transport failure (gateway restarting) is retried with the same event
        // id; the gateway replays its saved decision for a repeated authorization.
        // A non-2xx or unreadable reply is not retried and stays a timeout decline.
        let mut reply: Result<reqwest::Response, reqwest::Error>;
        let mut attempt = 0;
        loop {
            reply = self
                .post(
                    &self.inner.config.realtime_url,
                    built.timestamp,
                    &built.body,
                )
                .await;
            attempt += 1;
            if reply.is_ok() || attempt >= REALTIME_ATTEMPTS {
                break;
            }
            tokio::time::sleep(REALTIME_RETRY_DELAY).await;
        }
        let gateway_approved = match reply {
            Ok(response) => read_approved(response).await,
            Err(err) => {
                tracing::warn!(
                    authorization_id = %auth_id,
                    error = %err,
                    "sim issuer realtime request failed",
                );
                None
            }
        };
        match gateway_approved {
            Some(true) if self.inner.config.faults.lost_approval => Decision {
                approved: false,
                reason: REASON_WEBHOOK_TIMEOUT,
                gateway_called: true,
                gateway_approved: Some(true),
                approval_lost: true,
                realtime_event_id: Some(event_id),
            },
            Some(true) => Decision {
                approved: true,
                reason: REASON_WEBHOOK_APPROVED,
                gateway_called: true,
                gateway_approved: Some(true),
                approval_lost: false,
                realtime_event_id: Some(event_id),
            },
            Some(false) => Decision {
                approved: false,
                reason: REASON_WEBHOOK_DECLINED,
                gateway_called: true,
                gateway_approved: Some(false),
                approval_lost: false,
                realtime_event_id: Some(event_id),
            },
            None => Decision {
                approved: false,
                reason: REASON_WEBHOOK_TIMEOUT,
                gateway_called: true,
                gateway_approved: None,
                approval_lost: false,
                realtime_event_id: Some(event_id),
            },
        }
    }

    async fn commit(
        &self,
        card: &mut Card,
        request: &ChargeRequest,
        fingerprint: [u8; 32],
        decision: Decision,
    ) -> Result<ChargeOutcome, IssuerError> {
        if let Some(existing) = card.charges.get(&request.idempotency_key) {
            if existing.fingerprint != fingerprint {
                return Err(IssuerError::Rejected(
                    "idempotency key reused with different parameters".into(),
                ));
            }
        }
        if !card.charges.contains_key(&request.idempotency_key) {
            let auth_id = authorization_id(self.seed(), &card.card_id, &request.idempotency_key);
            let mut events = async_events(
                self,
                card,
                request,
                &auth_id,
                decision.approved,
                decision.reason,
            );
            if decision.gateway_called && decision.gateway_approved.is_none() {
                // The gateway never answered, so it has no authorization row, and
                // its inbox answers 503 to `created`/`updated` webhooks for an
                // unknown authorization. Delivering them would loop every retry
                // of this charge forever, so send none.
                events.clear();
            }
            let outcome = ChargeOutcome {
                authorization_id: auth_id,
                card_id: card.card_id.clone(),
                purchase_id: card.purchase_id.clone(),
                amount_cents: request.amount_cents,
                merchant_id: request.merchant_id.as_str().to_string(),
                approved: decision.approved,
                reason: decision.reason.to_string(),
                status: AUTH_CLOSED.to_string(),
                gateway_called: decision.gateway_called,
                gateway_approved: decision.gateway_approved,
                approval_lost: decision.approval_lost,
                realtime_event_id: decision.realtime_event_id,
                webhook_event_ids: events.iter().map(|event| event.event_id.clone()).collect(),
            };
            tracing::info!(
                card_id = %outcome.card_id,
                authorization_id = %outcome.authorization_id,
                approved = outcome.approved,
                reason = outcome.reason,
                approval_lost = outcome.approval_lost,
                gateway_called = outcome.gateway_called,
                "sim issuer charge",
            );
            card.charges.insert(
                request.idempotency_key.clone(),
                StoredCharge {
                    fingerprint,
                    outcome,
                    events,
                    next_event: 0,
                },
            );
        }
        let stored = card
            .charges
            .get_mut(&request.idempotency_key)
            .expect("charge stored");
        self.deliver(stored).await?;
        Ok(stored.outcome.clone())
    }

    async fn deliver(&self, stored: &mut StoredCharge) -> Result<(), IssuerError> {
        while stored.next_event < stored.events.len() {
            let pending = &stored.events[stored.next_event];
            let mut delivered = false;
            for _ in 0..WEBHOOK_ATTEMPTS {
                match self
                    .post(
                        &self.inner.config.webhook_url,
                        pending.timestamp,
                        &pending.body,
                    )
                    .await
                {
                    Ok(response) => {
                        let status = response.status();
                        let _ = response.bytes().await;
                        if status.is_success() {
                            delivered = true;
                            break;
                        }
                        tracing::warn!(
                            event_id = %pending.event_id,
                            status = %status,
                            "sim issuer webhook rejected",
                        );
                    }
                    Err(err) => {
                        tracing::warn!(
                            event_id = %pending.event_id,
                            error = %err,
                            "sim issuer webhook failed",
                        );
                    }
                }
            }
            if !delivered {
                return Err(IssuerError::Unavailable);
            }
            stored.next_event += 1;
        }
        Ok(())
    }

    async fn post(
        &self,
        url: &str,
        timestamp: u64,
        body: &[u8],
    ) -> Result<reqwest::Response, reqwest::Error> {
        let mut builder = self
            .inner
            .http
            .post(url)
            .header("content-type", "application/json");
        if let Some(secret) = &self.inner.config.webhook_secret {
            let header = crate::stripe_signature_header(secret, timestamp, body);
            builder = builder.header("stripe-signature", header);
        }
        builder.body(body.to_vec()).send().await
    }
}

#[async_trait]
impl Issuer for SimIssuer {
    async fn create_card(&self, request: CreateCardRequest) -> Result<IssuedCard, IssuerError> {
        request.validate()?;
        if let Err(dropped) = faults::hit(FaultPoint::IssuerCreateCard).await {
            tracing::warn!(point = %dropped.point, "issuer create dropped");
            return Err(IssuerError::Unavailable);
        }
        self.ensure_available()?;
        let mut state = self.inner.state.lock().await;
        if let Some(existing) = state.create_keys.get(&request.idempotency_key).cloned() {
            drop(state);
            let card = existing.lock().await;
            if !same_create(&card, &request) {
                return Err(IssuerError::Rejected(
                    "idempotency key reused with different parameters".into(),
                ));
            }
            return Ok(issued(&card));
        }
        let derived = material(
            self.seed(),
            request.purchase_id.as_str(),
            request.spending_limit_cents,
            request.merchant_lock.as_str(),
        );
        if state.by_id.contains_key(&derived.card_id) || state.by_pan.contains_key(&derived.pan) {
            return Err(IssuerError::Rejected("derived card id collided".into()));
        }
        let card = Card {
            purchase_id: request.purchase_id.as_str().to_string(),
            idempotency_key: request.idempotency_key.clone(),
            cardholder_name: request.cardholder_name.clone(),
            card_id: derived.card_id.clone(),
            pan: derived.pan.clone(),
            cvc: derived.cvc,
            exp_month: EXP_MONTH,
            exp_year: EXP_YEAR,
            last4: derived.last4.clone(),
            spending_limit_cents: request.spending_limit_cents,
            merchant_lock: request.merchant_lock.as_str().to_string(),
            currency: request.currency.as_str().to_string(),
            status: CardStatus::Active,
            spent_cents: 0,
            charges: HashMap::new(),
        };
        let issued_card = issued(&card);
        let arc = Arc::new(Mutex::new(card));
        state.by_pan.insert(derived.pan, Arc::clone(&arc));
        state.by_id.insert(derived.card_id, Arc::clone(&arc));
        state.create_keys.insert(request.idempotency_key, arc);
        tracing::info!(
            card_id = %issued_card.card_id,
            purchase_id = %request.purchase_id,
            last4 = %issued_card.last4,
            spending_limit_cents = issued_card.spending_limit_cents,
            "sim issuer card created",
        );
        Ok(issued_card)
    }

    async fn cancel_card(&self, card_id: &str) -> Result<(), IssuerError> {
        self.ensure_available()?;
        let arc = {
            let state = self.inner.state.lock().await;
            state
                .by_id
                .get(card_id)
                .cloned()
                .ok_or_else(|| IssuerError::Rejected("unknown card".into()))?
        };
        let mut card = arc.lock().await;
        card.status = CardStatus::Canceled;
        tracing::info!(card_id = %card.card_id, "sim issuer card canceled");
        Ok(())
    }

    async fn reveal_card(&self, card_id: &str) -> Result<SensitiveCard, IssuerError> {
        self.ensure_available()?;
        let arc = {
            let state = self.inner.state.lock().await;
            state
                .by_id
                .get(card_id)
                .cloned()
                .ok_or_else(|| IssuerError::Rejected("unknown card".into()))?
        };
        let card = arc.lock().await;
        if card.status != CardStatus::Active {
            return Err(IssuerError::Rejected("card is not active".into()));
        }
        Ok(SensitiveCard {
            card_id: card.card_id.clone(),
            pan: card.pan.clone(),
            exp_month: card.exp_month,
            exp_year: card.exp_year,
            cvc: card.cvc.clone(),
        })
    }
}

fn check_url(url: &str) -> Result<(), SimConfigError> {
    let parsed = reqwest::Url::parse(url).map_err(|_| SimConfigError::BadUrl(url.to_string()))?;
    match parsed.scheme() {
        "http" | "https" => Ok(()),
        _ => Err(SimConfigError::BadUrl(url.to_string())),
    }
}

fn validate_charge(request: &ChargeRequest) -> Result<(), IssuerError> {
    if request.amount_cents <= 0 {
        return Err(IssuerError::Rejected("invalid charge".into()));
    }
    if request.idempotency_key.is_empty()
        || request.idempotency_key.len() > 256
        || request
            .idempotency_key
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(IssuerError::Rejected("invalid idempotency key".into()));
    }
    Ok(())
}

fn local(reason: &'static str) -> Decision {
    Decision {
        approved: false,
        reason,
        gateway_called: false,
        gateway_approved: None,
        approval_lost: false,
        realtime_event_id: None,
    }
}

fn over_limit(spent: i64, amount: i64, limit: i64) -> bool {
    match spent.checked_add(amount) {
        Some(total) => total > limit,
        None => true,
    }
}

fn same_create(card: &Card, request: &CreateCardRequest) -> bool {
    card.purchase_id == request.purchase_id.as_str()
        && card.idempotency_key == request.idempotency_key
        && card.spending_limit_cents == request.spending_limit_cents
        && card.merchant_lock == request.merchant_lock.as_str()
        && card.currency == request.currency.as_str()
        && card.cardholder_name == request.cardholder_name
}

fn issued(card: &Card) -> IssuedCard {
    IssuedCard {
        card_id: card.card_id.clone(),
        last4: card.last4.clone(),
        status: card.status,
        spending_limit_cents: card.spending_limit_cents,
        merchant_lock: MerchantId::parse(&card.merchant_lock).expect("stored merchant is a slug"),
    }
}

fn take_orphan(
    state: &mut State,
    key: &str,
    fingerprint: [u8; 32],
) -> Result<Option<ChargeOutcome>, IssuerError> {
    let Some(stored) = state.orphans.get(key) else {
        return Ok(None);
    };
    if stored.fingerprint != fingerprint {
        return Err(IssuerError::Rejected(
            "idempotency key reused with different parameters".into(),
        ));
    }
    Ok(Some(stored.outcome.clone()))
}

fn pending_snapshot(card: &Card, request: &ChargeRequest, auth_id: &str) -> Snapshot {
    Snapshot {
        auth_id: auth_id.to_string(),
        amount_cents: request.amount_cents,
        merchant_id: request.merchant_id.as_str().to_string(),
        purchase_id: card.purchase_id.clone(),
        idempotency_key: request.idempotency_key.clone(),
        approved: false,
        status: AUTH_PENDING,
        reason: None,
        pending: true,
        auth_created: 0,
        card_id: card.card_id.clone(),
        last4: card.last4.clone(),
        exp_month: card.exp_month,
        exp_year: card.exp_year,
        card_status: card.status.as_str(),
        spending_limit_cents: card.spending_limit_cents,
        merchant_lock: card.merchant_lock.clone(),
        currency: request.currency.as_str().to_string(),
    }
}

fn async_events(
    issuer: &SimIssuer,
    card: &Card,
    request: &ChargeRequest,
    auth_id: &str,
    approved: bool,
    reason: &'static str,
) -> Vec<PendingWebhook> {
    let created_at = issuer.now_unix();
    let updated_at = created_at.saturating_add(1);
    let mut early = pending_snapshot(card, request, auth_id);
    early.auth_created = created_at;
    let mut late = early.clone();
    late.approved = approved;
    late.status = AUTH_CLOSED;
    late.reason = Some(reason);
    late.pending = false;
    let created_id = event_id(issuer.seed(), "created", auth_id);
    let updated_id = event_id(issuer.seed(), "updated", auth_id);
    let created = event(&early, &created_id, EVENT_CREATED, created_at);
    let updated = event(&late, &updated_id, EVENT_UPDATED, updated_at);
    let faults = issuer.faults();
    let mut built = Vec::new();
    if faults.out_of_order {
        built.push(updated.clone());
        if faults.duplicate {
            built.push(updated);
        }
        built.push(created);
    } else {
        built.push(created);
        built.push(updated.clone());
        if faults.duplicate {
            built.push(updated);
        }
    }
    built
        .into_iter()
        .map(|event| PendingWebhook {
            event_id: event.event_id,
            timestamp: event.timestamp,
            body: event.body,
        })
        .collect()
}

async fn read_approved(response: reqwest::Response) -> Option<bool> {
    if !response.status().is_success() {
        tracing::warn!(
            status = %response.status(),
            "sim issuer realtime response was not successful",
        );
        let _ = response.bytes().await;
        return None;
    }
    let bytes = match response.bytes().await {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!(error = %err, "sim issuer realtime body unreadable");
            return None;
        }
    };
    let value: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return None,
    };
    value.get("approved").and_then(Value::as_bool)
}
