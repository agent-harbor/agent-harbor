// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local-process simulation harness for Multi-OS Testing.
//!
//! The harness wraps the thin M1 driver binaries (`ah-fleetctl`,
//! `ah-followerd`, `ah-access-pointd`) and provides helpers for tests to:
//! - generate fleet configs on disk,
//! - enroll followers,
//! - capture inventory snapshots,
//! - fan out mock exec requests,
//! - record an event timeline and compute aggregate exit codes.
//!
//! It intentionally stays synchronous and process-based to mirror how the CLI
//! tools will be exercised by higher-level harnesses in later milestones.

use ah_access_pointd::FleetInventory;
use ah_domain_types::{
    HostExecutionResult, OperatingSystem, RunEverywhereOutcome, RunEverywhereRequest, Tag,
    TargetSelector,
};
use ah_followerd::EnrollmentRecord;
use anyhow::{Context, Result};
use assert_cmd::Command as AssertCommand;
use serde::{Deserialize, Serialize};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tempfile::{TempDir, tempdir};

/// Simple descriptor for a follower in the local harness.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FollowerSpec {
    pub name: String,
    pub os: OperatingSystem,
    #[serde(default)]
    pub tags: Vec<Tag>,
}

impl FollowerSpec {
    pub fn linux(name: impl Into<String>, extra_tags: Vec<Tag>) -> Self {
        Self {
            name: name.into(),
            os: OperatingSystem::Linux,
            tags: extra_tags,
        }
    }
}

/// Event emitted by the harness to aid assertions in tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessEvent {
    pub at: Instant,
    pub kind: HarnessEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessEventKind {
    AccessPointReady { hosts: usize },
    FollowerEnrolled { name: String },
    ExecDispatched { command: Vec<String> },
    ExecResult { host: String, exit_code: i32 },
}

/// Result of an exec run plus aggregate metadata.
#[derive(Debug, Clone)]
pub struct ExecResult {
    pub request: RunEverywhereRequest,
    pub outcome: RunEverywhereOutcome,
    pub aggregate_exit: i32,
    pub events: Vec<HarnessEvent>,
}

/// A reusable harness that owns a temporary repo/config and orchestrates the
/// thin driver binaries as child processes.
#[derive(Debug, Clone)]
pub struct LocalHarness {
    fleet: String,
    repo: Arc<TempDir>,
    config_path: PathBuf,
    followers: Vec<FollowerSpec>,
    events: Arc<Mutex<Vec<HarnessEvent>>>,
}

impl LocalHarness {
    /// Create a new harness with the provided fleet and followers. A temporary
    /// repo is created with a `.agents/config.toml` matching the follower set.
    pub fn new(fleet: impl Into<String>, followers: Vec<FollowerSpec>) -> Result<Self> {
        let repo = tempdir().context("failed to create harness repo tempdir")?;
        let fleet = fleet.into();
        let config_path = write_config(repo.path(), &fleet, &followers)?;
        Ok(Self {
            fleet,
            repo: Arc::new(repo),
            config_path,
            followers,
            events: Arc::new(Mutex::new(Vec::new())),
        })
    }

    /// Path to the temporary repo root used for config discovery.
    pub fn repo_path(&self) -> &Path {
        self.repo.path()
    }

    /// Fleet name configured for this harness.
    pub fn fleet(&self) -> &str {
        &self.fleet
    }

    /// Snapshot the current timeline of harness events.
    pub fn timeline(&self) -> Vec<HarnessEvent> {
        self.events.lock().expect("timeline lock poisoned").clone()
    }

    /// Run the access-point driver to produce an inventory snapshot.
    pub fn inventory(&self, log_path: &Path) -> Result<FleetInventory> {
        let mut cmd = AssertCommand::new(binary_path("ah-access-pointd")?);
        cmd.arg("--config")
            .arg(&self.config_path)
            .arg("--repo")
            .arg(self.repo_path())
            .arg("--fleet")
            .arg(&self.fleet)
            .arg("--log-file")
            .arg(log_path)
            .arg("--log-format")
            .arg("json");

        let output = run_and_log(log_path, cmd)?;
        let stdout = String::from_utf8(output.stdout)?;
        let inventory: FleetInventory =
            serde_json::from_str(stdout.trim()).context("failed to parse inventory json")?;

        self.record(HarnessEventKind::AccessPointReady {
            hosts: inventory.hosts.len(),
        });

        Ok(inventory)
    }

    /// Enroll all configured followers via the follower driver.
    pub fn enroll_followers(&self, log_path: &Path) -> Result<Vec<EnrollmentRecord>> {
        let mut records = Vec::with_capacity(self.followers.len());
        for follower in &self.followers {
            let mut cmd = AssertCommand::new(binary_path("ah-followerd")?);
            cmd.arg("--config")
                .arg(&self.config_path)
                .arg("--repo")
                .arg(self.repo_path())
                .arg("--fleet")
                .arg(&self.fleet)
                .arg("--name")
                .arg(&follower.name)
                .arg("--os")
                .arg(match follower.os {
                    OperatingSystem::Linux => "linux",
                    OperatingSystem::Macos => "macos",
                    OperatingSystem::Windows => "windows",
                })
                .arg("--log-file")
                .arg(log_path)
                .arg("--log-format")
                .arg("json");

            for tag in &follower.tags {
                cmd.arg("--tag").arg(format!("{}={}", tag.key, tag.value));
            }

            let output = run_and_log(log_path, cmd)
                .with_context(|| format!("enrolling follower {}", follower.name))?;
            let stdout = String::from_utf8(output.stdout)?;
            let record: EnrollmentRecord =
                serde_json::from_str(stdout.trim()).context("failed to parse enrollment json")?;
            self.record(HarnessEventKind::FollowerEnrolled {
                name: record.host.name.clone(),
            });
            records.push(record);
        }

        Ok(records)
    }

    /// Execute a run-everywhere invocation via `ah-fleetctl`, optionally
    /// marking specific hosts as failed for simulation purposes.
    pub fn run_exec(&self, spec: ExecSpec, log_path: &Path) -> Result<ExecResult> {
        let mut cmd = AssertCommand::new(binary_path("ah-fleetctl")?);
        cmd.arg("--config")
            .arg(&self.config_path)
            .arg("--repo")
            .arg(self.repo_path())
            .arg("--fleet")
            .arg(&self.fleet);

        // Choose execution mode: real or mock
        if spec.real_exec {
            cmd.arg("--real-exec");
        } else {
            cmd.arg("--mock-exec=true");
        }

        cmd.arg("--log-file").arg(log_path).arg("--log-format").arg("json").arg("exec");

        for host in &spec.hosts {
            cmd.arg("--host").arg(host);
        }
        for tag in &spec.tags {
            cmd.arg("--tag").arg(format!("{}={}", tag.key, tag.value));
        }
        if spec.all {
            cmd.arg("--all");
        }
        for transport in &spec.transports {
            cmd.arg("--transport").arg(match transport {
                ah_domain_types::TransportMethod::Direct => "direct",
                ah_domain_types::TransportMethod::Connect => "connect",
                ah_domain_types::TransportMethod::Relay => "relay",
            });
        }

        cmd.arg("--");
        for part in &spec.command {
            cmd.arg(part);
        }

        self.record(HarnessEventKind::ExecDispatched {
            command: spec.command.clone(),
        });

        let output = run_and_log(log_path, cmd)?;
        let stdout = String::from_utf8(output.stdout)?;
        let mut lines = stdout.lines();
        let request: RunEverywhereRequest =
            serde_json::from_str(lines.next().context("missing run-everywhere request line")?)?;
        let mut outcome: RunEverywhereOutcome =
            serde_json::from_str(lines.next().context("missing run-everywhere outcome line")?)?;

        apply_failures(&mut outcome.results, &spec.fail_hosts);
        for result in &outcome.results {
            self.record(HarnessEventKind::ExecResult {
                host: result.host.name.clone(),
                exit_code: result.exit_code,
            });
        }

        let aggregate_exit = if outcome.results.iter().any(|r| r.exit_code != 0) {
            1
        } else {
            0
        };

        Ok(ExecResult {
            request,
            outcome,
            aggregate_exit,
            events: self.timeline(),
        })
    }

    fn record(&self, kind: HarnessEventKind) {
        let mut guard = self.events.lock().expect("timeline lock poisoned");
        guard.push(HarnessEvent {
            at: Instant::now(),
            kind,
        });
    }
}

/// Execution parameters for an `ah-fleetctl exec` call.
#[derive(Debug, Clone)]
pub struct ExecSpec {
    pub hosts: Vec<String>,
    pub tags: Vec<Tag>,
    pub all: bool,
    pub transports: Vec<ah_domain_types::TransportMethod>,
    pub command: Vec<String>,
    pub fail_hosts: Vec<String>,
    /// If true, use real command execution instead of mock.
    pub real_exec: bool,
}

impl ExecSpec {
    pub fn new(command: Vec<String>) -> Self {
        Self {
            hosts: Vec::new(),
            tags: Vec::new(),
            all: false,
            transports: Vec::new(),
            command,
            fail_hosts: Vec::new(),
            real_exec: false,
        }
    }

    /// Create an ExecSpec with real execution enabled.
    pub fn with_real_exec(command: Vec<String>) -> Self {
        Self {
            hosts: Vec::new(),
            tags: Vec::new(),
            all: false,
            transports: Vec::new(),
            command,
            fail_hosts: Vec::new(),
            real_exec: true,
        }
    }

    pub fn with_targets(mut self, selector: TargetSelector) -> Self {
        self.hosts = selector.hosts;
        self.tags = selector.tags;
        self.all = selector.all;
        self
    }

    /// Enable real execution for this spec.
    pub fn enable_real_exec(mut self) -> Self {
        self.real_exec = true;
        self
    }
}

/// Write a harness config file under `.agents/config.toml`.
fn write_config(repo: &Path, fleet: &str, followers: &[FollowerSpec]) -> Result<PathBuf> {
    let agents_dir = repo.join(".agents");
    fs::create_dir_all(&agents_dir)?;
    let mut config = String::from("[fleetctl]\n");
    config.push_str(&format!("default-fleet = \"{fleet}\"\n"));
    config.push_str("mock-exec = true\nnon-interactive = true\n\n");

    config.push_str("[[fleet-followers]]\n");
    config.push_str(&format!("fleet = \"{fleet}\"\n"));
    for follower in followers {
        config.push_str("[[fleet-followers.followers]]\n");
        config.push_str(&format!("name = \"{}\"\n", follower.name));
        config.push_str(&format!(
            "os = \"{}\"\n",
            match follower.os {
                OperatingSystem::Linux => "linux",
                OperatingSystem::Macos => "macos",
                OperatingSystem::Windows => "windows",
            }
        ));
        if !follower.tags.is_empty() {
            for tag in &follower.tags {
                config.push_str("[[fleet-followers.followers.tags]]\n");
                config.push_str(&format!("key = \"{}\"\n", tag.key));
                config.push_str(&format!("value = \"{}\"\n", tag.value));
            }
        }
        config.push('\n');
    }

    let path = agents_dir.join("config.toml");
    fs::write(&path, config)?;
    Ok(path)
}

fn binary_path(bin: &str) -> Result<PathBuf> {
    let key = format!("CARGO_BIN_EXE_{}", bin.replace('-', "_"));
    if let Ok(value) = env::var(&key) {
        return Ok(PathBuf::from(value));
    }

    let candidate = target_dir()?
        .join("debug")
        .join(format!("{bin}{}", std::env::consts::EXE_SUFFIX));
    if candidate.exists() {
        return Ok(candidate);
    }

    anyhow::bail!(
        "binary {bin} not found; ensure build-rust-test-binaries builds it (expected {})",
        candidate.display()
    );
}

fn run_and_log(log_path: &Path, mut cmd: AssertCommand) -> Result<std::process::Output> {
    let output = cmd.output().context("failed to execute driver binary")?;
    append_output(log_path, &output)?;
    if !output.status.success() {
        let size = fs::metadata(log_path).map(|m| m.len()).unwrap_or(0);
        anyhow::bail!(
            "command {:?} failed with status {} (log: {}, size={} bytes)",
            cmd,
            output.status,
            log_path.display(),
            size
        );
    }
    Ok(output)
}

fn target_dir() -> Result<PathBuf> {
    if let Ok(dir) = env::var("CARGO_TARGET_DIR") {
        return Ok(PathBuf::from(dir));
    }
    Ok(workspace_root()?.join("target"))
}

fn workspace_root() -> Result<PathBuf> {
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").context("missing CARGO_MANIFEST_DIR")?);
    for ancestor in manifest_dir.ancestors() {
        let lock = ancestor.join("Cargo.lock");
        if lock.exists() {
            return Ok(ancestor.to_path_buf());
        }
    }
    anyhow::bail!("workspace root with Cargo.lock not found starting from {manifest_dir:?}");
}

fn append_output(log: &Path, output: &std::process::Output) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .with_context(|| format!("open log file {}", log.display()))?;
    file.write_all(b"\n--- stdout ---\n")?;
    file.write_all(&output.stdout)?;
    file.write_all(b"\n--- stderr ---\n")?;
    file.write_all(&output.stderr)?;
    Ok(())
}

fn apply_failures(results: &mut [HostExecutionResult], fail_hosts: &[String]) {
    if fail_hosts.is_empty() {
        return;
    }
    for result in results {
        if fail_hosts.iter().any(|h| h == &result.host.name) {
            result.exit_code = 1;
            result
                .stderr
                .get_or_insert_with(|| "simulated failure (local harness)".to_string());
        }
    }
}
