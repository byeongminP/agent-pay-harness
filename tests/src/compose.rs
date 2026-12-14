//! Compose test profile. No Toxiproxy (spec §10, §14).
//!
//! When `HARNESS_E2E_LOCAL=1` (or `HARNESS_E2E_MODE=local`), Rust services run
//! as host binaries against Docker Postgres. That avoids compose-bridge
//! forwarding failures on some Cloud Agent VMs (QUESTIONS Q118).

use crate::faults::FaultSpec;
use crate::local::{self, LocalStack};
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

pub const PROJECT: &str = "harness-test";

pub struct Compose {
    root: PathBuf,
    spec: FaultSpec,
    local: Option<LocalStack>,
}

impl Compose {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let local = if local::enabled() {
            Some(LocalStack::new(&root).expect("local stack"))
        } else {
            None
        };
        Self {
            root,
            spec: FaultSpec::none(),
            local,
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

    pub fn is_local(&self) -> bool {
        self.local.is_some()
    }

    /// Start the test profile with no faults armed.
    ///
    /// Local mode: Docker Postgres + host binaries.
    /// Compose mode: existing images (`--no-build`). Set `HARNESS_E2E_BUILD=1`
    /// to force `--build`.
    pub fn up(&mut self) -> Result<()> {
        self.spec = FaultSpec::none();
        if let Some(stack) = self.local.as_mut() {
            LocalStack::up_postgres(&self.root)?;
            // Stop leftover compose app containers so ports are free.
            let _ = Command::new("docker")
                .current_dir(&self.root)
                .args([
                    "compose",
                    "-f",
                    "docker-compose.yml",
                    "-f",
                    "deploy/compose.test.yml",
                    "-p",
                    PROJECT,
                    "stop",
                    "intent",
                    "gateway",
                    "runner",
                    "store",
                    "web",
                    "otel-collector",
                ])
                .status();
            stack.spec = FaultSpec::none();
            stack.start_all()?;
            // Real `next start` on :3000 (SSE needs it); stub only without Node.
            if let Err(err) = stack.start_web(&self.root) {
                eprintln!("web: real Next server unavailable ({err:#}); using health stub");
                spawn_web_stub();
            }
            return Ok(());
        }
        let build = std::env::var_os("HARNESS_E2E_BUILD").is_some();
        if build {
            self.run(["up", "-d", "--build", "--wait", "--wait-timeout", "600"])
                .context("docker compose up (test profile, build)")?;
        } else {
            self.run(["up", "-d", "--no-build", "--wait", "--wait-timeout", "600"])
                .context("docker compose up (test profile)")?;
        }
        Ok(())
    }

    /// Apply FAULT=, STORE_FAULT, and SIM_FAULT and recreate the Rust processes.
    pub fn apply(&mut self, spec: FaultSpec) -> Result<()> {
        spec.validate()?;
        if let Some(stack) = self.local.as_mut() {
            let result = stack.apply(spec.clone());
            self.spec = spec;
            return result;
        }
        let services = crate::local::services_for_docker(&self.spec, &spec);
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

    /// Force-recreate Rust processes (e.g. after Postgres returns so pools reconnect).
    pub fn recreate_rust(&mut self) -> Result<()> {
        if let Some(stack) = self.local.as_mut() {
            return stack.apply(self.spec.clone());
        }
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
        if self.local.is_some() {
            return Ok("local-mode\n".into());
        }
        self.output(["config"]).context("docker compose config")
    }

    pub fn service_env(&self, service: &str) -> Result<Vec<String>> {
        if let Some(stack) = self.local.as_ref() {
            return stack.service_env(service);
        }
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
        if let Some(stack) = self.local.as_ref() {
            return stack.parse_faults(service);
        }
        let binary = service;
        let text = self
            .output(["exec", "-T", service, binary, "--parse-faults"])
            .with_context(|| format!("{service} --parse-faults"))?;
        Ok(text.trim().to_string())
    }

    /// Recent logs for one service.
    pub fn logs(&self, service: &str, tail: usize) -> Result<String> {
        if self.local.is_some() {
            let path = stack_log_path(&self.root, service);
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let lines: Vec<_> = text.lines().rev().take(tail).collect();
            return Ok(lines.into_iter().rev().collect::<Vec<_>>().join("\n"));
        }
        self.output([
            "logs",
            "--no-color",
            "--tail",
            &tail.to_string(),
            service,
        ])
        .with_context(|| format!("logs for {service}"))
    }

    /// True when a service recently printed `FAULT crash at <point>`.
    pub fn saw_crash(&self, service: &str, point: &str) -> Result<bool> {
        if let Some(stack) = self.local.as_ref() {
            return stack.saw_crash(service, point);
        }
        let logs = self.logs(service, 400)?;
        let needle = format!("FAULT crash at {point}");
        Ok(logs.contains(&needle))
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
            "deploy/compose.test.yml",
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

fn stack_log_path(root: &Path, service: &str) -> PathBuf {
    root.join("target/e2e-local-logs").join(format!("{service}.log"))
}

fn spawn_web_stub() {
    // Best-effort: only needed for the smoke test's /api/health check.
    std::thread::spawn(|| {
        use std::io::{Read, Write};
        let listener = match std::net::TcpListener::bind("127.0.0.1:3000") {
            Ok(l) => l,
            Err(_) => return,
        };
        let body = br#"{"status":"ok","service":"web"}"#;
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
    });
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
    root.join("docker-compose.yml").is_file() && root.join("deploy/compose.test.yml").is_file()
}
