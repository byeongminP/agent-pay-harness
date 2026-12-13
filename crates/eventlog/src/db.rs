use std::time::Duration;

use chrono::{DateTime, Utc};
use core_types::{Arm, PurchaseState, UserId};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;

use crate::error::EventLogError;

pub(crate) const POOL_SIZE: u32 = 8;

pub(crate) async fn connect(database_url: &str) -> Result<PgPool, EventLogError> {
    let pool = PgPoolOptions::new()
        .max_connections(POOL_SIZE)
        .acquire_timeout(Duration::from_secs(5))
        .connect(database_url)
        .await?;
    Ok(pool)
}

pub(crate) fn terminal_names() -> Vec<String> {
    PurchaseState::all()
        .iter()
        .copied()
        .filter(|state| state.is_terminal())
        .map(|state| state.as_str().to_string())
        .collect()
}

pub(crate) fn check_owner(owner: &str) -> Result<(), EventLogError> {
    if owner.is_empty() || owner.len() > 256 || owner.chars().any(|c| c.is_control()) {
        return Err(EventLogError::BadOwner);
    }
    Ok(())
}

pub(crate) fn ttl_secs(ttl: Duration) -> i64 {
    i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX)
}

pub(crate) fn parse_state(raw: &str) -> Result<PurchaseState, EventLogError> {
    PurchaseState::parse(raw).ok_or_else(|| EventLogError::UnknownState(raw.to_string()))
}

pub(crate) fn parse_arm(raw: &str) -> Result<Arm, EventLogError> {
    Arm::parse(raw).ok_or_else(|| EventLogError::UnknownArm(raw.to_string()))
}

pub(crate) fn parse_user(raw: &str) -> Result<UserId, EventLogError> {
    Ok(UserId::parse(raw)?)
}

pub(crate) fn parse_attempt(raw: i32) -> Result<u32, EventLogError> {
    u32::try_from(raw).map_err(|_| EventLogError::BadAttempt(raw))
}

pub(crate) fn age_reached(
    now: DateTime<Utc>,
    created_at: DateTime<Utc>,
    threshold: Duration,
) -> bool {
    let Ok(threshold) = chrono::Duration::from_std(threshold) else {
        return false;
    };
    now.signed_duration_since(created_at) >= threshold
}
