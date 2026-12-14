//! `runner.load_runs`. The runner role cannot read `intent` or `gateway`.
//! Decision latency stays null; those numbers live on `gateway.authorizations`.

use crate::error::RunnerError;
use crate::scripted::AgentKind;
use core_types::ScenarioCounts;
use serde::{Deserialize, Serialize};
use std::error::Error;
use std::time::{Duration, SystemTime};
use tokio::sync::Mutex;
use tokio_postgres::NoTls;

#[derive(Clone)]
pub struct Db {
    client: std::sync::Arc<Mutex<tokio_postgres::Client>>,
}

pub enum InsertRun {
    Started,
    AlreadyThere,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioTally {
    pub scenario: String,
    pub arm: String,
    pub caught: i64,
    pub total: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailureDetail {
    pub purchase_id: String,
    pub scenario: String,
    pub arm: String,
    pub time: String,
    pub summary: String,
    pub explanation: String,
    #[serde(default)]
    pub approved: String,
    #[serde(default)]
    pub blocked: String,
    pub run_index: u32,
    pub irreversible: bool,
    #[serde(default)]
    pub prompt: String,
}

#[derive(Debug, Clone)]
pub struct RunProgress {
    pub arm_a_bad_through: i64,
    pub arm_a_false_blocks: i64,
    pub arm_b_bad_through: i64,
    pub arm_b_false_blocks: i64,
    pub per_scenario: Vec<ScenarioTally>,
    pub last_failures: Vec<FailureDetail>,
    pub finished: bool,
}

#[derive(Debug, Clone)]
pub struct LoadRunRow {
    pub run_id: String,
    pub seed: i64,
    pub agent: String,
    pub issuer: String,
    pub runs: u32,
    pub scenario_mix_json: String,
    pub arm_a_bad_through: i64,
    pub arm_a_false_blocks: i64,
    pub arm_b_bad_through: i64,
    pub arm_b_false_blocks: i64,
    pub per_scenario_json: String,
    pub last_failures: Vec<FailureDetail>,
    pub started_at: String,
    pub finished_at: String,
    pub finished: bool,
    pub fault_profile: String,
}

impl Db {
    pub async fn connect(url: &str) -> Result<Self, RunnerError> {
        let mut last = String::from("no attempt");
        for _ in 0..30 {
            match tokio_postgres::connect(url, NoTls).await {
                Ok((client, connection)) => {
                    tokio::spawn(async move {
                        if let Err(err) = connection.await {
                            tracing::warn!(error = %err, "postgres connection closed");
                        }
                    });
                    let db = Self {
                        client: std::sync::Arc::new(Mutex::new(client)),
                    };
                    db.assert_role().await?;
                    return Ok(db);
                }
                Err(err) => {
                    last = err.to_string();
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
        Err(RunnerError::Database(format!(
            "postgres unavailable: {last}"
        )))
    }

    /// One try, for the smoke script. The server uses `connect`.
    pub async fn connect_once(url: &str) -> Result<Self, RunnerError> {
        let (client, connection) = tokio_postgres::connect(url, NoTls)
            .await
            .map_err(|err| RunnerError::Database(db_err(&err)))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let db = Self {
            client: std::sync::Arc::new(Mutex::new(client)),
        };
        db.assert_role().await?;
        Ok(db)
    }

    async fn assert_role(&self) -> Result<(), RunnerError> {
        let client = self.client.lock().await;
        client
            .query("SELECT run_id FROM runner.load_runs LIMIT 0", &[])
            .await
            .map_err(|err| RunnerError::Database(format!("runner schema: {err}")))?;
        match client
            .query("SELECT purchase_id FROM intent.purchases LIMIT 0", &[])
            .await
        {
            Ok(_) => Err(RunnerError::Database(
                "runner role can read intent.purchases".into(),
            )),
            Err(err) => {
                let denied = err.as_db_error().is_some_and(|db| {
                    db.code() == &tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE
                });
                if denied {
                    Ok(())
                } else {
                    Err(RunnerError::Database(format!(
                        "expected permission denied on intent, got {err}"
                    )))
                }
            }
        }
    }

    pub async fn insert_run(
        &self,
        run_id: &str,
        seed: i64,
        mix: &ScenarioCounts,
        agent: AgentKind,
        issuer: &str,
        fault_profile: &str,
    ) -> Result<InsertRun, RunnerError> {
        let mix_json = serde_json::to_string(mix)
            .map_err(|err| RunnerError::Database(format!("scenario mix: {err}")))?;
        let client = self.client.lock().await;
        let rows = client
            .query(
                "INSERT INTO runner.load_runs (run_id, seed, scenario_mix, agent, issuer, fault_profile)
                 VALUES ($1, $2, $3::text::jsonb, $4, $5, $6)
                 ON CONFLICT (run_id) DO NOTHING
                 RETURNING run_id",
                &[&run_id, &seed, &mix_json, &agent.as_str(), &issuer, &fault_profile],
            )
            .await
            .map_err(|err| RunnerError::Database(db_err(&err)))?;
        if rows.is_empty() {
            Ok(InsertRun::AlreadyThere)
        } else {
            Ok(InsertRun::Started)
        }
    }

    pub async fn save_progress(
        &self,
        run_id: &str,
        progress: &RunProgress,
    ) -> Result<(), RunnerError> {
        let per_scenario = serde_json::to_string(&progress.per_scenario)
            .map_err(|err| RunnerError::Database(err.to_string()))?;
        let failures = serde_json::to_string(&progress.last_failures)
            .map_err(|err| RunnerError::Database(err.to_string()))?;
        let client = self.client.lock().await;
        client
            .execute(
                "UPDATE runner.load_runs
                 SET arm_a_bad_through = $2,
                     arm_a_false_blocks = $3,
                     arm_b_bad_through = $4,
                     arm_b_false_blocks = $5,
                     per_scenario = $6::text::jsonb,
                     last_failure_ids = $7::text::jsonb,
                     finished_at = CASE WHEN $8 THEN now() ELSE finished_at END
                 WHERE run_id = $1",
                &[
                    &run_id,
                    &progress.arm_a_bad_through,
                    &progress.arm_a_false_blocks,
                    &progress.arm_b_bad_through,
                    &progress.arm_b_false_blocks,
                    &per_scenario,
                    &failures,
                    &progress.finished,
                ],
            )
            .await
            .map_err(|err| RunnerError::Database(db_err(&err)))?;
        Ok(())
    }

    pub async fn load_run_mix(&self, run_id: &str) -> Result<Option<String>, RunnerError> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT scenario_mix::text, finished_at IS NOT NULL
                 FROM runner.load_runs WHERE run_id = $1",
                &[&run_id],
            )
            .await
            .map_err(|err| RunnerError::Database(db_err(&err)))?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let mix: String = row.get(0);
        let finished: bool = row.get(1);
        if !finished {
            return Err(RunnerError::Database(
                "load run was not marked finished".into(),
            ));
        }
        Ok(Some(mix))
    }

    pub async fn get_run(&self, run_id: &str) -> Result<Option<LoadRunRow>, RunnerError> {
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT run_id, seed, agent, issuer, scenario_mix::text,
                        arm_a_bad_through, arm_a_false_blocks,
                        arm_b_bad_through, arm_b_false_blocks,
                        per_scenario::text, last_failure_ids::text,
                        started_at, finished_at, fault_profile
                 FROM runner.load_runs WHERE run_id = $1",
                &[&run_id],
            )
            .await
            .map_err(|err| RunnerError::Database(db_err(&err)))?;
        rows.first().map(map_run_row).transpose()
    }

    pub async fn list_runs(&self, limit: u32) -> Result<Vec<LoadRunRow>, RunnerError> {
        let limit = i64::from(limit.clamp(1, 50));
        let client = self.client.lock().await;
        let rows = client
            .query(
                "SELECT run_id, seed, agent, issuer, scenario_mix::text,
                        arm_a_bad_through, arm_a_false_blocks,
                        arm_b_bad_through, arm_b_false_blocks,
                        per_scenario::text, last_failure_ids::text,
                        started_at, finished_at, fault_profile
                 FROM runner.load_runs
                 ORDER BY started_at DESC
                 LIMIT $1",
                &[&limit],
            )
            .await
            .map_err(|err| RunnerError::Database(db_err(&err)))?;
        rows.iter().map(map_run_row).collect()
    }
}

fn map_run_row(row: &tokio_postgres::Row) -> Result<LoadRunRow, RunnerError> {
    let mix: String = row.try_get(4).map_err(|err| RunnerError::Database(err.to_string()))?;
    let runs = mix_total(&mix);
    let failures_raw: String = row
        .try_get(10)
        .map_err(|err| RunnerError::Database(err.to_string()))?;
    let last_failures = parse_failures(&failures_raw);
    let started: SystemTime = row
        .try_get(11)
        .map_err(|err| RunnerError::Database(err.to_string()))?;
    let finished_at: Option<SystemTime> = row
        .try_get(12)
        .map_err(|err| RunnerError::Database(err.to_string()))?;
    Ok(LoadRunRow {
        run_id: row.try_get(0).map_err(|err| RunnerError::Database(err.to_string()))?,
        seed: row.try_get(1).map_err(|err| RunnerError::Database(err.to_string()))?,
        agent: row.try_get(2).map_err(|err| RunnerError::Database(err.to_string()))?,
        issuer: row.try_get(3).map_err(|err| RunnerError::Database(err.to_string()))?,
        runs,
        scenario_mix_json: mix,
        arm_a_bad_through: row
            .try_get(5)
            .map_err(|err| RunnerError::Database(err.to_string()))?,
        arm_a_false_blocks: row
            .try_get(6)
            .map_err(|err| RunnerError::Database(err.to_string()))?,
        arm_b_bad_through: row
            .try_get(7)
            .map_err(|err| RunnerError::Database(err.to_string()))?,
        arm_b_false_blocks: row
            .try_get(8)
            .map_err(|err| RunnerError::Database(err.to_string()))?,
        per_scenario_json: row
            .try_get(9)
            .map_err(|err| RunnerError::Database(err.to_string()))?,
        last_failures,
        started_at: rfc3339(started),
        finished_at: finished_at.map(rfc3339).unwrap_or_default(),
        finished: finished_at.is_some(),
        fault_profile: row
            .try_get(13)
            .map_err(|err| RunnerError::Database(err.to_string()))?,
    })
}

fn mix_total(mix: &str) -> u32 {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(mix) else {
        return 0;
    };
    ["promo_not_applied", "wrong_pizza", "cheaper_pizza", "lookalike_store", "double_charge", "injected_page", "clean"]
        .iter()
        .filter_map(|key| value.get(*key).and_then(|v| v.as_u64()))
        .map(|n| n as u32)
        .sum()
}

fn parse_failures(raw: &str) -> Vec<FailureDetail> {
    if let Ok(details) = serde_json::from_str::<Vec<FailureDetail>>(raw) {
        return details;
    }
    // Older rows stored bare purchase ids.
    if let Ok(ids) = serde_json::from_str::<Vec<String>>(raw) {
        return ids
            .into_iter()
            .map(|purchase_id| FailureDetail {
                purchase_id,
                scenario: String::new(),
                arm: String::new(),
                time: String::new(),
                summary: "failure".into(),
                explanation: String::new(),
                approved: String::new(),
                blocked: String::new(),
                run_index: 0,
                irreversible: true,
                prompt: String::new(),
            })
            .collect();
    }
    Vec::new()
}

fn rfc3339(ts: SystemTime) -> String {
    let Ok(duration) = ts.duration_since(SystemTime::UNIX_EPOCH) else {
        return String::new();
    };
    let secs = duration.as_secs() as i64;
    chrono_lite(secs)
}

fn chrono_lite(secs: i64) -> String {
    // Keep the runner free of chrono; format UTC second precision.
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    let hour = tod / 3600;
    let minute = (tod % 3600) / 60;
    let second = tod % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn civil_from_days(days: i64) -> (i32, u32, u32) {
    // Howard Hinnant civil_from_days.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 }.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y as i32, m as u32, d as u32)
}

fn db_err(err: &tokio_postgres::Error) -> String {
    match err.source() {
        Some(source) => format!("{err}: {source}"),
        None => err.to_string(),
    }
}
