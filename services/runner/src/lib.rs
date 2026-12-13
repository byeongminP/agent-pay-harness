#![forbid(unsafe_code)]

//! Sandboxed purchase runner (spec §6, §8, §11, §13 chunk F).
//!
//! The process browses with chromiumoxide, proposes a store-signed cart, and
//! checks out with the checkout key and `purchase_id` only. It never sends an
//! arm or a `signed_cart_id` to the store. Scripted and simulator modes do not
//! call the LLM.

mod axtree;
mod browser;
mod card;
mod checkout;
mod config;
mod db;
mod error;
mod intent;
mod llm;
mod purchase;
mod scripted;
mod server;
mod simulator;
mod smoke;
mod store;

pub use config::Config;
pub use error::RunnerError;
pub use scripted::{Scenario, MAX_CHECKOUT_ATTEMPTS};
pub use server::{probe as server_probe, serve};
pub use smoke::smoke;
