//! Shared arm B purchase helpers for e2e scenarios.

use anyhow::{anyhow, Result};
use base64::Engine;
use core_types::{Arm, PurchaseState, RequestId};
use rpc::v1::intent_service_client::IntentServiceClient;
use rpc::v1::{
    BeginRegistrationRequest, CreatePurchaseRequest, FinishRegistrationRequest,
    GetPurchaseRequest, PasskeyAssertion, SignMandateRequest, WatchPurchaseRequest,
};
use serde_json::Value;
use std::time::Duration;
use tokio_stream::StreamExt;

use crate::passkey::{challenge_b64url, SoftwarePasskey};

pub struct SignedPurchase {
    pub purchase_id: String,
    pub user_id: String,
    pub passkey: SoftwarePasskey,
}

pub async fn intent_client() -> Result<IntentServiceClient<tonic::transport::Channel>> {
    Ok(IntentServiceClient::connect("http://127.0.0.1:50051").await?)
}

pub async fn register_user(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    display_name: &str,
) -> Result<(String, SoftwarePasskey)> {
    let begin = intent
        .begin_registration(BeginRegistrationRequest {
            display_name: display_name.into(),
        })
        .await?
        .into_inner();
    let mut passkey = SoftwarePasskey::from_env()?;
    let credential_json = passkey.register_ceremony(&begin.ceremony_json)?;
    intent
        .finish_registration(FinishRegistrationRequest {
            user_id: begin.user_id.clone(),
            credential_json,
        })
        .await?;
    Ok((begin.user_id, passkey))
}

pub async fn create_purchase(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    user_id: &str,
    arm: Arm,
    prompt: &str,
) -> Result<String> {
    let created = intent
        .create_purchase(CreatePurchaseRequest {
            request_id: RequestId::generate().as_str().into(),
            arm: rpc::arm_to_i32(arm),
            user_id: user_id.into(),
            prompt: prompt.into(),
            simulated: true,
            defer_runner: false,
        })
        .await?
        .into_inner();
    Ok(created
        .purchase
        .ok_or_else(|| anyhow!("create returned no purchase"))?
        .purchase_id)
}

pub async fn sign_when_proposed(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    passkey: &mut SoftwarePasskey,
    purchase_id: &str,
) -> Result<()> {
    let mut watch = intent
        .watch_purchase(WatchPurchaseRequest {
            purchase_id: purchase_id.into(),
            after_seq: 0,
        })
        .await?
        .into_inner();
    let proposed = wait_for_event(&mut watch, "cart_proposed", Duration::from_secs(60)).await?;
    let mandate_id = proposed
        .get("mandate_id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("mandate_id"))?
        .to_string();
    let signed_cart_id = proposed
        .get("signed_cart_id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("signed_cart_id"))?
        .to_string();
    let challenge_b64 = proposed
        .get("webauthn_challenge_b64url")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("challenge"))?;
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(challenge_b64.as_bytes())?;
    assert_eq!(challenge_b64url(&challenge), challenge_b64);
    let assertion = passkey.sign_challenge(&challenge)?;
    let signed = intent
        .sign_mandate(SignMandateRequest {
            purchase_id: purchase_id.into(),
            signed_cart_id,
            mandate_id,
            assertion: Some(PasskeyAssertion {
                credential_id: assertion.credential_id,
                authenticator_data: assertion.authenticator_data,
                client_data_json: assertion.client_data_json,
                signature: assertion.signature,
            }),
        })
        .await?
        .into_inner();
    if !signed.error_code.is_empty() {
        return Err(anyhow!("sign_mandate error {}", signed.error_code));
    }
    Ok(())
}

pub async fn create_sign_arm_b(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    prompt: &str,
) -> Result<SignedPurchase> {
    let (user_id, mut passkey) = register_user(intent, "Failure Demo").await?;
    let purchase_id = create_purchase(intent, &user_id, Arm::B, prompt).await?;
    sign_when_proposed(intent, &mut passkey, &purchase_id).await?;
    Ok(SignedPurchase {
        purchase_id,
        user_id,
        passkey,
    })
}

pub async fn wait_for_event(
    watch: &mut tonic::Streaming<rpc::v1::PurchaseEvent>,
    event_type: &str,
    timeout: Duration,
) -> Result<Value> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(anyhow!("timed out waiting for {event_type}"));
        }
        let next = tokio::time::timeout(remaining, watch.next())
            .await
            .map_err(|_| anyhow!("timed out waiting for {event_type}"))?
            .ok_or_else(|| anyhow!("watch ended before {event_type}"))??;
        if next.event_type == event_type {
            return Ok(serde_json::from_str(&next.payload_json)?);
        }
    }
}

pub async fn wait_for_terminal(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    purchase_id: &str,
    timeout: Duration,
) -> Result<rpc::v1::Purchase> {
    wait_for_states(
        intent,
        purchase_id,
        &[
            PurchaseState::Confirmed,
            PurchaseState::BadBuy,
            PurchaseState::Expired,
            PurchaseState::AgentFailed,
        ],
        timeout,
    )
    .await
}

pub async fn wait_for_states(
    intent: &mut IntentServiceClient<tonic::transport::Channel>,
    purchase_id: &str,
    wanted: &[PurchaseState],
    timeout: Duration,
) -> Result<rpc::v1::Purchase> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let purchase = intent
            .get_purchase(GetPurchaseRequest {
                purchase_id: purchase_id.into(),
            })
            .await?
            .into_inner();
        let state = rpc::state_from_i32(purchase.state).unwrap_or(PurchaseState::Created);
        if wanted.contains(&state) {
            return Ok(purchase);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(anyhow!(
                "timed out in {} waiting for {:?}",
                state.as_str(),
                wanted.iter().map(|s| s.as_str()).collect::<Vec<_>>()
            ));
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
}

pub async fn cleanup_for_invariants(client: &tokio_postgres::Client) -> Result<()> {
    // Plant a red flag for approved charges that still lack a receipt so
    // invariant 4 holds across failure leftovers.
    client
        .batch_execute(
            "INSERT INTO intent.events (purchase_id, seq, idem_key, type, payload)
             SELECT a.purchase_id,
                    COALESCE((
                        SELECT max(e.seq) FROM intent.events e WHERE e.purchase_id = a.purchase_id
                    ), 0) + row_number() OVER (PARTITION BY a.purchase_id ORDER BY a.authorization_id),
                    a.purchase_id || ':bad_buy_flagged',
                    'bad_buy_flagged',
                    jsonb_build_object('reason', 'test_cleanup')
             FROM gateway.authorizations a
             WHERE a.approved
               AND NOT EXISTS (
                   SELECT 1 FROM intent.receipts r WHERE r.purchase_id = a.purchase_id
               )
               AND NOT EXISTS (
                   SELECT 1 FROM intent.events e
                   WHERE e.purchase_id = a.purchase_id AND e.type = 'bad_buy_flagged'
               )
             ON CONFLICT (purchase_id, idem_key) DO NOTHING",
        )
        .await?;
    client
        .batch_execute(
            "UPDATE intent.purchases
             SET state = 'bad_buy', updated_at = now()
             WHERE state NOT IN ('confirmed', 'bad_buy', 'expired', 'agent_failed')
               AND EXISTS (
                 SELECT 1 FROM gateway.authorizations a
                 WHERE a.purchase_id = intent.purchases.purchase_id AND a.approved
               )",
        )
        .await?;
    client
        .batch_execute(
            "UPDATE intent.purchases
             SET state = 'agent_failed', updated_at = now()
             WHERE state NOT IN ('confirmed', 'bad_buy', 'expired', 'agent_failed')",
        )
        .await?;
    client
        .batch_execute(
            "UPDATE intent.cards
             SET status = 'canceled'
             WHERE status = 'active'
               AND purchase_id IN (
                 SELECT purchase_id FROM intent.purchases
                 WHERE state IN ('confirmed', 'bad_buy', 'expired', 'agent_failed')
               )",
        )
        .await?;
    Ok(())
}

pub async fn event_types(
    client: &tokio_postgres::Client,
    purchase_id: &str,
) -> Result<Vec<String>> {
    let rows = client
        .query(
            "SELECT type FROM intent.events WHERE purchase_id = $1 ORDER BY seq",
            &[&purchase_id],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get::<_, String>(0)).collect())
}

pub async fn purchase_state(
    client: &tokio_postgres::Client,
    purchase_id: &str,
) -> Result<String> {
    let row = client
        .query_one(
            "SELECT state FROM intent.purchases WHERE purchase_id = $1",
            &[&purchase_id],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn auth_count(
    client: &tokio_postgres::Client,
    purchase_id: &str,
) -> Result<(i64, i64)> {
    let row = client
        .query_one(
            "SELECT
                count(*)::bigint,
                count(*) FILTER (WHERE approved)::bigint
             FROM gateway.authorizations
             WHERE purchase_id = $1",
            &[&purchase_id],
        )
        .await?;
    Ok((row.get(0), row.get(1)))
}

pub async fn card_status(
    client: &tokio_postgres::Client,
    purchase_id: &str,
) -> Result<Option<String>> {
    let row = client
        .query_opt(
            "SELECT status FROM intent.cards WHERE purchase_id = $1",
            &[&purchase_id],
        )
        .await?;
    Ok(row.map(|row| row.get(0)))
}

pub async fn backdate_checkout_started(
    client: &tokio_postgres::Client,
    purchase_id: &str,
    minutes: i64,
) -> Result<()> {
    // Events are append-only for intent_app; the e2e role is postgres and can
    // briefly disable the trigger to age a charge for the reconciler.
    client
        .batch_execute("ALTER TABLE intent.events DISABLE TRIGGER events_append_only")
        .await?;
    let result = client
        .execute(
            "UPDATE intent.events
             SET at = now() - ($2::text || ' minutes')::interval
             WHERE purchase_id = $1 AND type = 'checkout_started'",
            &[&purchase_id, &minutes.to_string()],
        )
        .await;
    let _ = client
        .batch_execute("ALTER TABLE intent.events ENABLE TRIGGER events_append_only")
        .await;
    result?;
    Ok(())
}

/// Reconnect after compose recreates intent (fault apply / crash).
pub async fn reconnect_intent() -> Result<IntentServiceClient<tonic::transport::Channel>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match IntentServiceClient::connect("http://127.0.0.1:50051").await {
            Ok(client) => return Ok(client),
            Err(_) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(err) => return Err(err.into()),
        }
    }
}
