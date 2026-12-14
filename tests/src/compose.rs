//! Compose test profile. No Toxiproxy (spec §10, §14).

use crate::crash_matrix::service_for;
use crate::faults::FaultSpec;
use anyhow::{anyhow, Context, Result};
use faults::FaultPlan;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

pub const PROJECT: &str = "harness-test";

pub struct Compose {
    root: PathBuf,
    spec: FaultSpec,
}

impl Compose {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            spec: FaultSpec::none(),
        }
    }

    pub fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("tests/ lives under the repo root")
            .to_path_buf()
    }

    pub fn spec(&self) -> &FaultSpec {
        &self.spec
    }

    /// Build and start the test profile with no faults armed.
    pub fn up(&mut self) -> Result<()> {
        self.spec = FaultSpec::none();
        self.run(["up", "-d", "--build", "--wait", "--wait-timeout", "600"])
            .context("docker compose up (test profile)")?;
        Ok(())
    }

    /// Apply FAULT=, STORE_FAULT, and SIM_FAULT and recreate only the processes
    /// that need the new env. Avoid recreating intent when clearing a runner
    /// crash so the in-memory sim issuer keeps issued cards (spec §8).
    pub fn apply(&mut self, spec: FaultSpec) -> Result<()> {
        spec.validate()?;
        let services = services_to_recreate(&self.spec, &spec);
        self.spec = spec;
        if services.is_empty() {
            return Ok(());
        }
        let mut args = vec![
            "up",
            "-d",
            "--no-build",
            "--no-deps",
            "--force-recreate",
            "--wait",
            "--wait-timeout",
            "120",
        ];
        args.extend(services.iter().copied());
        self.run_slice(&args)
            .context("recreate services with fault env")?;
        Ok(())
    }

    /// Force-recreate the Rust processes with the current fault env (e.g. after
    /// Postgres returns so connection pools reconnect).
    pub fn recreate_rust(&mut self) -> Result<()> {
        self.run([
            "up",
            "-d",
            "--no-build",
            "--no-deps",
            "--force-recreate",
            "--wait",
            "--wait-timeout",
            "120",
            "intent",
            "gateway",
            "runner",
            "store",
        ])
        .context("recreate rust services")?;
        Ok(())
    }

    pub fn stop_postgres(&self) -> Result<()> {
        self.run(["stop", "postgres"]).context("stop postgres")?;
        Ok(())
    }

    pub fn start_postgres(&self) -> Result<()> {
        self.run(["start", "postgres"]).context("start postgres")?;
        Ok(())
    }

    pub fn config(&self) -> Result<String> {
        self.output(["config"]).context("docker compose config")
    }

    pub fn service_env(&self, service: &str) -> Result<Vec<String>> {
        let id = self
            .output(["ps", "-q", service])
            .with_context(|| format!("container id for {service}"))?;
        let id = id.trim();
        if id.is_empty() {
            return Err(anyhow!("service {service} has no container"));
        }
        let text = run_docker(&[
            "inspect",
            "--format",
            "{{range .Config.Env}}{{println .}}{{end}}",
            id,
        ])
        .with_context(|| format!("inspect env for {service}"))?;
        Ok(text.lines().map(str::to_string).collect())
    }

    pub fn parse_faults(&self, service: &str) -> Result<String> {
        let binary = service;
        let text = self
            .output(["exec", "-T", service, binary, "--parse-faults"])
            .with_context(|| format!("{service} --parse-faults"))?;
        Ok(text.trim().to_string())
    }

    fn run<const N: usize>(&self, args: [&str; N]) -> Result<()> {
        self.run_slice(&args)
    }

    fn run_slice(&self, args: &[&str]) -> Result<()> {
        let output = self
            .command(args)
            .output()
            .context("spawn docker compose")?;
        check_status(&output, "docker compose")?;
        Ok(())
    }

    fn output<const N: usize>(&self, args: [&str; N]) -> Result<String> {
        let output = self
            .command(&args)
            .output()
            .context("spawn docker compose")?;
        check_status(&output, "docker compose")?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("docker");
        cmd.current_dir(&self.root);
        cmd.args([
            "compose",
            "-f",
            "docker-compose.yml",
            "-f",
            "infra/compose.test.yml",
            "-p",
            PROJECT,
        ]);
        cmd.args(args);
        cmd.env("FAULT", &self.spec.fault);
        cmd.env(
            "STORE_FAULT",
            self.spec
                .store
                .map(crate::faults::StoreFault::as_str)
                .unwrap_or(""),
        );
        cmd.env(
            "SIM_FAULT",
            self.spec
                .sim
                .map(crate::faults::SimFault::as_str)
                .unwrap_or(""),
        );
        cmd
    }
}

fn services_to_recreate(old: &FaultSpec, new: &FaultSpec) -> Vec<&'static str> {
    let mut services = BTreeSet::new();
    for spec in [old, new] {
        if !spec.fault.is_empty() {
            if let Ok(plan) = FaultPlan::parse(&spec.fault) {
                for point in faults::FaultPoint::all() {
                    if plan.action(*point).is_some() {
                        services.insert(service_for(*point));
                    }
                }
            } else {
                services.extend(["intent", "gateway", "runner", "store"]);
            }
        }
        if spec.store.is_some() {
            services.insert("store");
        }
        if spec.sim.is_some() {
            services.insert("intent");
        }
    }
    services.into_iter().collect()
}

fn run_docker(args: &[&str]) -> Result<String> {
    let output = Command::new("docker")
        .args(args)
        .output()
        .context("spawn docker")?;
    check_status(&output, "docker")?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn check_status(output: &Output, what: &str) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    Err(anyhow!("{what} exited {}: {stderr}{stdout}", output.status))
}

pub fn env_value(env: &[String], key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    env.iter()
        .find_map(|line| line.strip_prefix(&prefix).map(str::to_string))
}

/// Poll until `probe` returns true, or fail after `timeout`.
pub async fn wait_until<F, Fut>(timeout: Duration, mut probe: F) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = std::time::Instant::now();
    loop {
        if probe().await {
            return Ok(());
        }
        if start.elapsed() > timeout {
            return Err(anyhow!("timed out after {timeout:?}"));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

pub fn root_has_compose(root: &Path) -> bool {
    root.join("docker-compose.yml").is_file() && root.join("infra/compose.test.yml").is_file()
}
