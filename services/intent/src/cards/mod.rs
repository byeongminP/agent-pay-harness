//! Card broker (spec §13 chunk I3).
//!
//! Issues a card after `card_requested`, reveals it only once that issue is
//! durable, and cancels it when the purchase ends. PAN and CVC are never
//! written to `intent.cards`, `intent.events`, errors, or traces.
//!
//! # Wiring for the integration agent
//!
//! This directory is `mod cards;` inside `services/intent`. It does not own
//! `services/intent/Cargo.toml` or `main.rs`. Those files need:
//!
//! ```toml
//! [dependencies]
//! async-trait.workspace = true
//! core-types.workspace = true
//! faults.workspace = true
//! rpc.workspace = true
//! serde_json.workspace = true
//! thiserror.workspace = true
//! tokio.workspace = true
//! tokio-postgres.workspace = true
//! tonic.workspace = true
//! tracing.workspace = true
//! ```
//!
//! `tokio-postgres` is already in the workspace with feature `runtime` only.
//! Event payloads are bound as text and stored with `$n::text::jsonb`. A bare
//! `::jsonb` cast makes the driver send jsonb, which this feature set cannot
//! serialize. The connection uses the `intent_app` role. Spawn the connection
//! task before [`CardBroker::new`]. One client is shared through a mutex.
//!
//! ```ignore
//! mod cards;
//! use cards::{CardBroker, IssuerKind};
//! use core_types::PurchaseState;
//!
//! let (client, connection) = tokio_postgres::connect(&database_url, tokio_postgres::NoTls).await?;
//! tokio::spawn(async move {
//!     if let Err(err) = connection.await {
//!         tracing::error!(%err, "postgres connection closed");
//!     }
//! });
//!
//! // Simulator mode: clone SimIssuer first. Clones share one ledger (PR #3).
//! // Give the store its clone and call SimIssuer::charge on it. Do not erase
//! // the value to Arc<dyn Issuer> before the store has that clone. Intent and
//! // the store are different processes; W1 has to place both calls on one
//! // SimIssuer. This broker does not add a charge RPC.
//! let broker = CardBroker::new(sim.clone(), client, IssuerKind::Sim);
//! // In one process the store can also use broker.issuer().charge(...).
//!
//! // I2 commits lock_confirmed, card_requested, and state issuing_card, then:
//! broker.issue(&purchase_id).await?;
//!
//! // GetCard handler. Do not log the proto; Debug prints the PAN.
//! let response = broker.get_card(&purchase_id).await?.into_proto();
//!
//! // I2 picks the terminal state. checking_out must move to retrying or
//! // awaiting_receipt before cancel. No card row returns Ok(NoCard).
//! broker.cancel_on_end(&purchase_id, PurchaseState::Confirmed).await?;
//! ```
//!
//! `issuer:create_card` is hit inside `Issuer::create_card` (chunks C1 and C2).
//! This module hits `after:card_requested` immediately before that call, and
//! hits `after:card_issued` / `after:card_canceled` only after the matching
//! commit and only when this call inserted the event. Replays do not hit them.
//! I2 should not also hit `after:card_requested`.
//!
//! Arm A is not sent to the issuer until `purchases.agent_cart_total_cents` is
//! set. The limit is [`core_types::spending_limit_cents`]. Arm B uses the
//! mandate total. The idempotency key is `card:{purchase_id}`.

#![forbid(unsafe_code)]

mod broker;
mod cancel;
mod db;
mod error;
mod issue;
mod model;
mod reveal;

pub use broker::CardBroker;
pub use cancel::CancelOutcome;
pub use error::CardError;
pub use issue::IssueOutcome;
pub use model::{CardRecord, IssuerKind};
pub use reveal::RevealedCard;
