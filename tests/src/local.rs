//! Host-local Rust services against Docker Postgres.
//!
//! Cloud VMs often drop compose bridge traffic (QUESTIONS Q118). Set
//! `HARNESS_E2E_LOCAL=1` so the e2e harness runs binaries from `target/debug`
//! (and `services/store/target/debug`) on localhost instead of containers.

use crate::crash_matrix::service_for;
use crate::faults::FaultSpec;
use anyhow::{anyhow, Context, Result};
use faults::FaultPlan;
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

const SERVICES: &[&str] = &["store", "gateway", "runner", "intent"];

pub struct LocalStack {
    root: PathBuf,
    log_dir: PathBuf,
    children: HashMap<&'static str, Child>,
    web: Option<Child>,
    /// Log length per service at the last `apply`, so `saw_crash` ignores
    /// crash lines left by earlier runs (logs are appended across runs).
    log_marks: HashMap<String, u64>,
    pub spec: FaultSpec,
}

impl LocalStack {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        let log_dir = root.join("target/e2e-local-logs");
        fs::create_dir_all(&log_dir)?;
        Ok(Self {
            root,
            log_dir,
            children: HashMap::new(),
            web: None,
            log_marks: HashMap::new(),
            spec: FaultSpec::none(),
        })
    }

    pub fn spec(&self) -> &FaultSpec {
        &self.spec
    }

    pub fn up_postgres(root: &Path) -> Result<()> {
        let status = Command::new("docker")
            .current_dir(root)
            .args([
                "compose",
                "-f",
                "docker-compose.yml",
                "-f",
                "deploy/compose.test.yml",
                "-p",
                "harness-test",
                "up",
                "-d",
                "--no-build",
                "--wait",
                "--wait-timeout",
                "120",
                "postgres",
            ])
            .status()
            .context("docker compose up postgres")?;
        if !status.success() {
            return Err(anyhow!("postgres up failed: {status}"));
        }
        Ok(())
    }

    pub fn start_all(&mut self) -> Result<()> {
        self.stop_all();
        // Dependency order: store + gateway, then runner, then intent.
        for name in ["store", "gateway", "runner", "intent"] {
            self.spawn(name)?;
        }
        self.wait_healthy(Duration::from_secs(60))?;
        Ok(())
    }

    pub fn apply(&mut self, spec: FaultSpec) -> Result<()> {
        spec.validate()?;
        for name in SERVICES {
            let len = fs::metadata(self.log_dir.join(format!("{name}.log")))
                .map(|m| m.len())
                .unwrap_or(0);
            self.log_marks.insert((*name).to_string(), len);
        }
        let restart = services_for_docker(&self.spec, &spec);
        self.spec = spec;
        if restart.is_empty() {
            return self.start_all();
        }
        for name in &restart {
            if let Some(mut child) = self.children.remove(name) {
                let _ = child.kill();
                let _ = child.wait();
            }
            let pattern = match *name {
                "intent" => "target/debug/intent",
                "gateway" => "target/debug/harness-gateway",
                "runner" => "target/debug/harness-runner",
                "store" => "services/store/target/debug/store",
                _ => continue,
            };
            let _ = Command::new("pkill").args(["-f", pattern]).status();
        }
        thread::sleep(Duration::from_millis(300));
        // Restart in dependency order among the selected set.
        for name in ["store", "gateway", "runner", "intent"] {
            if restart.iter().any(|s| *s == name) {
                self.spawn(name)?;
            }
        }
        self.wait_healthy(Duration::from_secs(60))?;
        Ok(())
    }

    /// Respawn a service if its child exited (compose-style crash recovery).
    pub fn ensure_running(&mut self, service: &'static str) -> Result<()> {
        let dead = match self.children.get_mut(service) {
            Some(child) => matches!(child.try_wait(), Ok(Some(_))),
            None => true,
        };
        if dead {
            let _ = self.children.remove(service);
            self.spawn(service)?;
            self.wait_healthy(Duration::from_secs(30))?;
        }
        Ok(())
    }

    /// Run the real Next.js server (`next start`) on 127.0.0.1:3000 against the
    /// local intent gRPC port. Installs/builds `web/` on first use. Errors when
    /// Node is unavailable so the caller can fall back to a health stub.
    pub fn start_web(&mut self, root: &Path) -> Result<()> {
        self.stop_web();
        let web = root.join("web");
        let npm = |args: &[&str]| -> Result<()> {
            let st = Command::new("npm")
                .current_dir(&web)
                .args(args)
                .stdout(Stdio::null())
                .status()
                .context("run npm (is Node installed?)")?;
            if st.success() {
                Ok(())
            } else {
                Err(anyhow!("npm {args:?} failed"))
            }
        };
        if !web.join("node_modules").is_dir() {
            npm(&["ci"])?;
        }
        if !web.join(".next/BUILD_ID").is_file() {
            npm(&["run", "build"])?;
        }
        let log_path = self.log_dir.join("web.log");
        let log = OpenOptions::new().create(true).append(true).open(&log_path)?;
        let err = log.try_clone()?;
        let child = Command::new("node")
            .current_dir(&web)
            .args(["node_modules/next/dist/bin/next", "start", "-H", "127.0.0.1", "-p", "3000"])
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(err))
            .env("INTENT_GRPC_ADDR", "127.0.0.1:50051")
            .env("RUNNER_GRPC_ADDR", "127.0.0.1:50053")
            .spawn()
            .context("spawn next start")?;
        self.web = Some(child);
        let start = std::time::Instant::now();
        while !http_ok_path(3000, "/api/health") {
            if start.elapsed() > Duration::from_secs(30) {
                self.stop_web();
                return Err(anyhow!("next start not healthy on :3000"));
            }
            thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    fn stop_web(&mut self) {
        if let Some(mut child) = self.web.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Next renames its process title, so match both names.
        for pattern in ["next/dist/bin/next start", "^next-server"] {
            let _ = Command::new("pkill").args(["-f", pattern]).status();
        }
        thread::sleep(Duration::from_millis(200));
    }

    pub fn stop_all(&mut self) {
        for name in SERVICES {
            if let Some(mut child) = self.children.remove(name) {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        // Clear orphans from a previous crashed run (match our debug binaries).
        for pattern in [
            "target/debug/intent",
            "target/debug/harness-gateway",
            "target/debug/harness-runner",
            "services/store/target/debug/store",
        ] {
            let _ = Command::new("pkill").args(["-f", pattern]).status();
        }
        thread::sleep(Duration::from_millis(300));
    }

    pub fn saw_crash(&self, service: &str, point: &str) -> Result<bool> {
        let path = self.log_dir.join(format!("{service}.log"));
        let bytes = fs::read(&path).unwrap_or_default();
        let mark = self.log_marks.get(service).copied().unwrap_or(0) as usize;
        let text = String::from_utf8_lossy(bytes.get(mark..).unwrap_or(&[])).into_owned();
        Ok(text.contains(&format!("FAULT crash at {point}")))
    }

    pub fn parse_faults(&self, service: &str) -> Result<String> {
        let bin = self.binary(service)?;
        let output = Command::new(&bin)
            .env("FAULT", &self.spec.fault)
            .arg("--parse-faults")
            .output()
            .with_context(|| format!("{service} --parse-faults"))?;
        if !output.status.success() {
            return Err(anyhow!(
                "{service} --parse-faults: {}",
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    pub fn service_env(&self, service: &str) -> Result<Vec<String>> {
        let mut env = vec![format!("FAULT={}", self.spec.fault)];
        if service == "store" {
            env.push(format!(
                "STORE_FAULT={}",
                self.spec
                    .store
                    .map(|s| s.as_str())
                    .unwrap_or("")
            ));
        }
        if service == "intent" {
            env.push(format!(
                "SIM_FAULT={}",
                self.spec.sim.map(|s| s.as_str()).unwrap_or("")
            ));
        }
        Ok(env)
    }

    fn spawn(&mut self, name: &'static str) -> Result<()> {
        let bin = self.binary(name)?;
        let log_path = self.log_dir.join(format!("{name}.log"));
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .with_context(|| format!("open {}", log_path.display()))?;
        let err = log.try_clone()?;
        let mut cmd = Command::new(&bin);
        cmd.current_dir(&self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(err))
            .env("FAULT", &self.spec.fault)
            .env(
                "STORE_FAULT",
                self.spec
                    .store
                    .map(|s| s.as_str())
                    .unwrap_or(""),
            )
            .env(
                "SIM_FAULT",
                self.spec.sim.map(|s| s.as_str()).unwrap_or(""),
            )
            // Marker for pkill.
            .env("E2E_LOCAL_SERVICE", format!("e2e-local:{name}"));
        apply_env(&mut cmd, name);
        let child = cmd.spawn().with_context(|| format!("spawn {name}"))?;
        self.children.insert(name, child);
        Ok(())
    }

    fn binary(&self, name: &str) -> Result<PathBuf> {
        let path = match name {
            "intent" => self.root.join("target/debug/intent"),
            "gateway" => self.root.join("target/debug/harness-gateway"),
            "runner" => self.root.join("target/debug/harness-runner"),
            "store" => self.root.join("services/store/target/debug/store"),
            _ => return Err(anyhow!("unknown service {name}")),
        };
        if !path.is_file() {
            return Err(anyhow!(
                "missing {}; build with cargo first",
                path.display()
            ));
        }
        Ok(path)
    }

    fn wait_healthy(&self, timeout: Duration) -> Result<()> {
        let start = std::time::Instant::now();
        let ports = [8084u16, 8082, 8083, 8081];
        loop {
            let ok = ports.iter().all(|port| http_ok(*port));
            if ok {
                thread::sleep(Duration::from_millis(300));
                return Ok(());
            }
            if start.elapsed() > timeout {
                return Err(anyhow!("local services not healthy after {timeout:?}"));
            }
            thread::sleep(Duration::from_millis(200));
        }
    }
}

fn http_ok(port: u16) -> bool {
    http_ok_path(port, "/health")
}

fn http_ok_path(port: u16, path: &str) -> bool {
    let Ok(mut stream) = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(200),
    ) else {
        return false;
    };
    use std::io::{Read, Write};
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    let _ = stream.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    text.contains("200") && text.contains("ok")
}

impl Drop for LocalStack {
    fn drop(&mut self) {
        self.stop_web();
        self.stop_all();
    }
}

fn apply_env(cmd: &mut Command, name: &str) {
    // Skip OTEL to avoid depending on the collector.
    cmd.env("OTEL_SDK_DISABLED", "true");
    match name {
        "store" => {
            cmd.env(
                "DATABASE_URL",
                "postgres://store_app:dev_store@127.0.0.1:5432/harness",
            )
            .env("GRPC_ADDR", "127.0.0.1:50054")
            .env("HTTP_ADDR", "127.0.0.1:8084")
            .env(
                "STORE_TONYS_ED25519_SEED",
                "c26a35f83d176bb0aab966a301a630eb71a89e2fd5ef9c45328a4efe0eeb9804",
            )
            .env(
                "STORE_LOOKALIKE_ED25519_SEED",
                "5bbb049365bc3787905d3f1291f6f670cde62811173f4f470f1442a50f34e34a",
            )
            .env("ISSUER_CHARGE_URL", "http://127.0.0.1:8081/internal/charge");
        }
        "gateway" => {
            cmd.env(
                "DATABASE_URL",
                "postgres://gateway_app:dev_gateway@127.0.0.1:5432/harness",
            )
            // Host tests use 50152; bind gateway there directly.
            .env("GRPC_ADDR", "127.0.0.1:50152")
            .env("HTTP_ADDR", "127.0.0.1:8082")
            .env("STRIPE_WEBHOOK_SECRET", "whsec_sim")
            .env("STRIPE_SIGNATURE_TOLERANCE_SECS", "0");
        }
        "runner" => {
            cmd.env(
                "DATABASE_URL",
                "postgres://runner_app:dev_runner@127.0.0.1:5432/harness",
            )
            .env("GRPC_ADDR", "127.0.0.1:50053")
            .env("HTTP_ADDR", "127.0.0.1:8083")
            .env("INTENT_GRPC_URL", "http://127.0.0.1:50051")
            .env("STORE_HTTP_URL", "http://127.0.0.1:8084")
            .env("LOOKALIKE_HTTP_URL", "http://127.0.0.1:8084/lookalike")
            .env("LOOKALIKE_MERCHANT_ID", "tonys-pizzeria")
            .env("RUNNER_AGENT", "scripted")
            .env("RUNNER_BROWSER", "");
        }
        "intent" => {
            cmd.env(
                "DATABASE_URL",
                "postgres://intent_app:dev_intent@127.0.0.1:5432/harness",
            )
            .env("GRPC_ADDR", "127.0.0.1:50051")
            .env("HTTP_ADDR", "127.0.0.1:8081")
            .env("ISSUER", "sim")
            .env("SIM_SEED", "0")
            .env("STRIPE_WEBHOOK_SECRET", "whsec_sim")
            .env(
                "GATEWAY_REALTIME_URL",
                "http://127.0.0.1:8082/stripe/realtime-authorization",
            )
            .env("GATEWAY_WEBHOOK_URL", "http://127.0.0.1:8082/stripe/webhook")
            .env("GATEWAY_GRPC_URL", "http://127.0.0.1:50152")
            .env("STORE_HTTP_URL", "http://127.0.0.1:8084")
            .env("STORE_GRPC_URL", "http://127.0.0.1:50054")
            .env("RUNNER_GRPC_URL", "http://127.0.0.1:50053")
            .env("WEBAUTHN_RP_ID", "localhost")
            .env("WEBAUTHN_RP_ORIGIN", "http://localhost:3000")
            .env("WEBAUTHN_ORIGIN", "http://localhost:3000")
            .env("WEBAUTHN_RP_NAME", "Agent Pay Harness");
        }
        _ => {}
    }
}

/// Shared local stack for the process. Tests hold `compose_lock` already.
pub fn global(root: &Path) -> Result<MutexGuard<'static, LocalStack>> {
    static STACK: std::sync::OnceLock<Mutex<LocalStack>> = std::sync::OnceLock::new();
    let mutex = STACK.get_or_init(|| {
        Mutex::new(LocalStack::new(root).expect("local stack"))
    });
    Ok(mutex.lock().unwrap_or_else(|p| p.into_inner()))
}

pub fn enabled() -> bool {
    std::env::var_os("HARNESS_E2E_LOCAL").is_some()
        || std::env::var("HARNESS_E2E_MODE").ok().as_deref() == Some("local")
}

pub(crate) fn services_for_docker(old: &FaultSpec, new: &FaultSpec) -> Vec<&'static str> {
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
