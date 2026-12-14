//! `runner.load_runs`. The runner role cannot read `intent` or `gateway`.
//! Decision latency stays null; those numbers live on `gateway.authorizations`.

use crate::error::RunnerError;
use crate::scripted::AgentKind;
use core_types::ScenarioCounts;
use serde::Serialize;
use std::error::Error;
use std::time::Duration;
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

#[derive(Debug, Clone, Serialize)]
pub struct ScenarioTally {
    pub scenario: String,
    pub arm: String,
    pub caught: i64,
    pub total: i64,
}

#[derive(Debug, Clone)]
pub struct RunProgress {
    pub arm_a_bad_through: i64,
    pub arm_a_false_blocks: i64,
    pub arm_b_bad_through: i64,
    pub arm_b_false_blocks: i64,
    pub per_scenario: Vec<ScenarioTally>,
    pub last_failure_ids: Vec<String>,
    pub finished: bool,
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
        let failures = serde_json::to_string(&progress.last_failure_ids)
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
}

fn db_err(err: &tokio_postgres::Error) -> String {
    match err.source() {
        Some(source) => format!("{err}: {source}"),
        None => err.to_string(),
    }
}
