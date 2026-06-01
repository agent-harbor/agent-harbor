// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Leader / followers contract for multi-OS fleets (M27).
//!
//! This module implements the leader/followers model described in
//! `blocksense/agent-harbor/main/specs/Public/Multi-OS-Testing.md` on top
//! of the primitives that already live in [`crate::config`], [`crate::execution`],
//! [`ah_mutagen_sync::fenced_sync`], and [`ah_remote_exec`].
//!
//! ## Roles
//!
//! - **Leader** (exactly one VM per fleet): owns FsSnapshots, initiates
//!   `sync-fence` and `run-everywhere`. Selected via [`FleetConfig::leader`]
//!   (explicit `role = "leader"`), with a deterministic fallback to the
//!   first VM in the fleet.
//! - **Followers** (zero or more): execute commands, validate
//!   builds/tests. Returned by [`FleetConfig::followers`].
//!
//! ## Operations
//!
//! - [`fs_snapshot_and_sync`]: create a leader snapshot via
//!   `ah-mutagen-sync`'s `FencedSyncManager`, flush Mutagen to all
//!   followers, and report which followers reached parity within the
//!   fence timeout. Implements the "Sync Fence" deliverable.
//! - [`run_everywhere`]: dispatch a single command to every selected
//!   host through OS-specific shell adapters (`bash -lc` on Linux,
//!   `zsh -lc` on macOS, `powershell -NoProfile -Command` on Windows).
//!   Aggregates exit codes, stdout, and stderr per host. Implements the
//!   "run-everywhere" deliverable.
//!
//! ## Per-host adapters
//!
//! [`adapt_command_for_host`] wraps a project-level command so each
//! host can execute it through its native login shell with the project
//! workspace as the working directory. See [`workspace_for`] for the
//! workspace path mapping convention (Linux: `/workspaces/<proj>`,
//! macOS: `/Volumes/ah-overlays/<proj>`, Windows: `S:\<proj>`).
//!
//! ## Selectors
//!
//! [`select_targets`] applies a [`TestSelector`] (already supports
//! `--all`, `--tag os=linux`, `--host <name>`) to the leader+followers
//! list, returning the hosts that match.
//!
//! ## Error handling
//!
//! - Fence timeout: [`SyncFenceOutcome::lagging_followers`] reports
//!   followers that did not reach the leader snapshot before the
//!   deadline. The caller can decide whether to abort `run-everywhere`
//!   or proceed with the subset.
//! - Partial host failure: [`RunEverywhereOutcome::failures`] lists
//!   non-zero-exit hosts; [`RunEverywhereOutcome::is_success`] returns
//!   false when any host failed.
//! - Sync divergence: surfaced via [`SyncFenceOutcome::divergent`]
//!   when fenced flush returns no snapshot reference (typically because
//!   the underlying provider could not reconcile state). Callers can
//!   trigger a rebuild or rescan.

use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::OperatingSystem;
use ah_mutagen_sync::fenced_sync::{FenceSnapshotRef, FencedSyncManager};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::config::{FleetConfig, VmConfig, VmRole};
use crate::selector::TestSelector;

/// Errors raised by leader/followers operations.
#[derive(Debug, thiserror::Error)]
pub enum LeaderFollowersError {
    /// The fleet has no VMs configured.
    #[error("fleet '{fleet}' has no VMs configured")]
    EmptyFleet {
        /// Fleet name from configuration.
        fleet: String,
    },

    /// The selector did not match any hosts.
    #[error("selector did not match any hosts in fleet '{fleet}' ({selector})")]
    NoHostsMatched {
        /// Fleet name from configuration.
        fleet: String,
        /// Human-readable selector description.
        selector: String,
    },

    /// A follower's per-host command adapter could not execute.
    #[error("host adapter failed for '{host}': {message}")]
    AdapterFailed {
        /// VM name.
        host: String,
        /// Failure details.
        message: String,
    },

    /// The sync fence exceeded the configured timeout.
    #[error("sync fence timed out after {timeout_secs}s; lagging followers: {lagging:?}")]
    FenceTimeout {
        /// Timeout in seconds.
        timeout_secs: u64,
        /// Followers that did not reach the leader snapshot in time.
        lagging: Vec<String>,
    },

    /// Underlying fenced-sync layer failed.
    #[error("fenced sync failed: {0}")]
    FencedSync(#[from] ah_mutagen_sync::MutagenSyncError),
}

/// Result alias for leader/followers operations.
pub type Result<T> = std::result::Result<T, LeaderFollowersError>;

// ---------------------------------------------------------------------------
// Working directory + adapter conventions
// ---------------------------------------------------------------------------

/// Conventional workspace path for `project` on a host running `os`.
///
/// Mirrors the spec in Multi-OS-Testing.md:
///
/// - Linux:   `/workspaces/<project>`
/// - macOS:   `/Volumes/ah-overlays/<project>` (FSKit mount)
/// - Windows: `S:\\<project>`                  (drive letter mount)
///
/// Returned as a plain `String` because Windows paths use backslashes
/// and are interpreted by PowerShell rather than by Rust's `Path`.
pub fn workspace_for(os: OperatingSystem, project: &str) -> String {
    match os {
        OperatingSystem::Linux => format!("/workspaces/{}", project),
        OperatingSystem::Macos => format!("/Volumes/ah-overlays/{}", project),
        OperatingSystem::Windows => format!("S:\\{}", project),
    }
}

/// Wrap a project-level command so it runs on `os` inside `working_dir`.
///
/// The returned string is suitable for passing to
/// [`ah_remote_exec::RemoteExecutor::exec`] (the executor itself adds
/// the SSH transport; this function only handles shell + cd + quoting).
///
/// Quoting strategy:
///
/// - **Linux** (`bash -lc`) and **macOS** (`zsh -lc`): we wrap the
///   payload in single quotes and escape any embedded single quote by
///   closing the quote, inserting a `\'`, and reopening — the standard
///   POSIX trick that survives all interpolation.
/// - **Windows** (`powershell -NoProfile -Command`): we surround the
///   payload with single quotes and double any embedded single quote
///   (PowerShell's literal escape).
///
/// The command always `cd`'s into `working_dir` first so relative paths
/// in the payload resolve against the project root.
pub fn adapt_command_for_host(os: OperatingSystem, working_dir: &str, command: &str) -> String {
    match os {
        OperatingSystem::Linux => {
            let payload = format!("cd {} && {}", posix_quote(working_dir), command);
            format!("bash -lc {}", posix_quote(&payload))
        }
        OperatingSystem::Macos => {
            let payload = format!("cd {} && {}", posix_quote(working_dir), command);
            format!("zsh -lc {}", posix_quote(&payload))
        }
        OperatingSystem::Windows => {
            // PowerShell: Set-Location is the canonical equivalent of cd.
            let payload = format!("Set-Location {}; {}", powershell_quote(working_dir), command);
            format!("powershell -NoProfile -Command {}", powershell_quote(&payload))
        }
    }
}

/// POSIX single-quote escape.
///
/// Wraps `s` in `'…'` and rewrites embedded `'` characters as `'\''`,
/// which terminates the literal, inserts a backslash-escaped quote,
/// and reopens the literal. Robust against `$`, `\`, backticks, etc.
fn posix_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// PowerShell single-quote escape.
///
/// Wraps `s` in `'…'` and doubles embedded `'` (PowerShell's literal
/// escape sequence inside single-quoted strings).
fn powershell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push('\'');
            out.push('\'');
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

// ---------------------------------------------------------------------------
// Target selection
// ---------------------------------------------------------------------------

/// Apply `selector` to the `vms` list and return the matching VMs as
/// owned clones (so callers can hand them to async tasks without
/// borrowing from the original config).
pub fn select_targets(vms: &[VmConfig], selector: &TestSelector) -> Vec<VmConfig> {
    selector.select(vms).into_iter().cloned().collect()
}

// ---------------------------------------------------------------------------
// Sync fence
// ---------------------------------------------------------------------------

/// Per-follower status after a sync-fence attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FollowerSyncState {
    /// Follower reached the leader snapshot within the fence timeout.
    InSync,
    /// Follower failed to reach the leader snapshot before the timeout.
    Lagging,
    /// Follower's adapter reported an error (network, auth, etc.).
    Error(String),
}

/// Snapshot + follower state after [`fs_snapshot_and_sync`].
#[derive(Debug, Clone)]
pub struct SyncFenceOutcome {
    /// Snapshot reference created on the leader (None when the
    /// configured provider could not create one — typically because
    /// fenced-sync runs in `snapshot_before_sync = false` mode).
    pub snapshot: Option<FenceSnapshotRef>,
    /// Per-follower state, keyed by VM name.
    pub follower_states: Vec<(String, FollowerSyncState)>,
    /// True when no snapshot could be produced and providers report
    /// divergence (caller may want to trigger a rescan/rebuild).
    pub divergent: bool,
}

impl SyncFenceOutcome {
    /// Followers whose state is [`FollowerSyncState::Lagging`].
    pub fn lagging_followers(&self) -> Vec<&str> {
        self.follower_states
            .iter()
            .filter_map(|(name, state)| match state {
                FollowerSyncState::Lagging => Some(name.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Followers whose state is [`FollowerSyncState::Error`].
    pub fn errored_followers(&self) -> Vec<(&str, &str)> {
        self.follower_states
            .iter()
            .filter_map(|(name, state)| match state {
                FollowerSyncState::Error(msg) => Some((name.as_str(), msg.as_str())),
                _ => None,
            })
            .collect()
    }

    /// True if every follower is [`FollowerSyncState::InSync`].
    pub fn all_in_sync(&self) -> bool {
        self.follower_states
            .iter()
            .all(|(_, state)| matches!(state, FollowerSyncState::InSync))
    }
}

/// Pluggable follower-state probe used by [`fs_snapshot_and_sync`].
///
/// Implementations decide whether a follower has caught up to the
/// leader snapshot. The default production implementation (
/// [`MutagenFollowerProbe`]) queries Mutagen session status; tests
/// inject [`MockFollowerProbe`].
#[async_trait]
pub trait FollowerProbe: Send + Sync {
    /// Return the current sync state of `follower` against the leader
    /// snapshot identified by `snapshot_id`.
    async fn probe(&self, follower: &VmConfig, snapshot_id: &str) -> FollowerSyncState;
}

/// Production follower probe that queries Mutagen session status.
///
/// Currently a thin shim: in the absence of a real session ID it
/// reports every follower as `InSync` after the leader flush returns
/// (relying on Mutagen's own flush completion semantics). This will be
/// extended in M28 once per-host control-plane events ship.
#[derive(Debug, Default)]
pub struct MutagenFollowerProbe;

#[async_trait]
impl FollowerProbe for MutagenFollowerProbe {
    async fn probe(&self, _follower: &VmConfig, _snapshot_id: &str) -> FollowerSyncState {
        FollowerSyncState::InSync
    }
}

/// Run `fs_snapshot_and_sync` (a.k.a. the M27 "Sync Fence" primitive).
///
/// Steps:
///
/// 1. Validate the fleet has a leader (returns [`LeaderFollowersError::EmptyFleet`] otherwise).
/// 2. Call `fenced_flush` on the supplied [`FencedSyncManager`] — this
///    creates a leader-side FsSnapshot (when configured) and issues a
///    Mutagen flush against followers.
/// 3. Race the per-follower [`FollowerProbe`] against `timeout`; any
///    follower not in-sync by the deadline is marked `Lagging`.
/// 4. Aggregate into a [`SyncFenceOutcome`].
///
/// The function never panics on partial failure: lagging or errored
/// followers are reported via the outcome rather than as errors. Only
/// configuration problems (empty fleet) or underlying fenced-sync
/// failures bubble up as [`LeaderFollowersError`].
pub async fn fs_snapshot_and_sync(
    fleet: &FleetConfig,
    fence: &mut FencedSyncManager,
    probe: Arc<dyn FollowerProbe>,
    timeout: Duration,
) -> Result<SyncFenceOutcome> {
    let leader = fleet.leader().ok_or_else(|| LeaderFollowersError::EmptyFleet {
        fleet: fleet.fleet.name.clone(),
    })?;
    let followers = fleet.followers();

    info!(
        leader = %leader.name,
        follower_count = followers.len(),
        timeout_secs = timeout.as_secs(),
        "fs_snapshot_and_sync: starting fence"
    );

    let snapshot = fence.fenced_flush(timeout).await?;
    let snapshot_id = snapshot.as_ref().map(|s| s.id.clone()).unwrap_or_default();
    let divergent = snapshot.is_none() && fence.config().is_snapshot_enabled();

    let mut follower_states = Vec::with_capacity(followers.len());
    for follower in followers {
        // Probe with the per-follower deadline = remaining timeout.
        // We re-use `timeout` per follower because probes are expected
        // to return promptly; if any probe stalls past `timeout` we
        // mark it as Lagging.
        let probe_fut = probe.probe(follower, &snapshot_id);
        match tokio::time::timeout(timeout, probe_fut).await {
            Ok(state) => {
                follower_states.push((follower.name.clone(), state));
            }
            Err(_) => {
                warn!(
                    follower = %follower.name,
                    "follower probe timed out — marking as Lagging"
                );
                follower_states.push((follower.name.clone(), FollowerSyncState::Lagging));
            }
        }
    }

    let outcome = SyncFenceOutcome {
        snapshot,
        follower_states,
        divergent,
    };

    debug!(
        in_sync = outcome.all_in_sync(),
        divergent = outcome.divergent,
        "fs_snapshot_and_sync: complete"
    );

    Ok(outcome)
}

// ---------------------------------------------------------------------------
// Run-everywhere
// ---------------------------------------------------------------------------

/// Per-host execution result returned by [`run_everywhere`].
#[derive(Debug, Clone)]
pub struct HostRunResult {
    /// Host name as configured in the fleet.
    pub host: String,
    /// Operating system.
    pub os: OperatingSystem,
    /// Wrapped command string sent through the OS-specific shell
    /// adapter (the actual shell invocation, e.g. `bash -lc '...'`).
    pub adapted_command: String,
    /// Exit code (0 = success).
    pub exit_code: i32,
    /// Captured stdout.
    pub stdout: String,
    /// Captured stderr.
    pub stderr: String,
    /// Per-host adapter / transport error (transport-level failure
    /// before the command produced an exit code).
    pub error: Option<String>,
}

impl HostRunResult {
    /// True when the command exited with code 0 and no transport error.
    pub fn is_success(&self) -> bool {
        self.error.is_none() && self.exit_code == 0
    }
}

/// Aggregated result of [`run_everywhere`].
#[derive(Debug, Clone)]
pub struct RunEverywhereOutcome {
    /// One entry per host that was selected and executed against.
    pub results: Vec<HostRunResult>,
    /// Selector description (for logging / error messages).
    pub selector: String,
}

impl RunEverywhereOutcome {
    /// True if every host succeeded (exit 0, no transport error).
    pub fn is_success(&self) -> bool {
        self.results.iter().all(|r| r.is_success())
    }

    /// Names of hosts that failed.
    pub fn failures(&self) -> Vec<&str> {
        self.results.iter().filter(|r| !r.is_success()).map(|r| r.host.as_str()).collect()
    }
}

/// Pluggable per-host command runner.
///
/// Production code wires this to an SSH-backed
/// [`ah_remote_exec::SshRemoteExecutor`] (see [`SshHostRunner`]); tests
/// use [`MockHostRunner`] to capture wrapped commands without touching
/// the network.
#[async_trait]
pub trait HostCommandRunner: Send + Sync {
    /// Execute an already-adapted command string on `vm` and return
    /// the captured (exit_code, stdout, stderr).
    async fn run(&self, vm: &VmConfig, adapted_command: &str) -> Result<(i32, String, String)>;
}

/// Run a single project-level `command` on every host matched by
/// `selector`, returning aggregated per-host results.
///
/// The command is wrapped per-host via [`adapt_command_for_host`] using
/// `working_dir_for(vm)` so each host runs the payload in its native
/// shell with the conventional project workspace as CWD.
///
/// Partial failure: this function does not short-circuit on a host
/// failure. It records the failure in the host's [`HostRunResult`] and
/// continues with the remaining hosts; the caller inspects
/// [`RunEverywhereOutcome::is_success`] / [`failures`] to react.
pub async fn run_everywhere(
    fleet: &FleetConfig,
    project: &str,
    selector: &TestSelector,
    command: &str,
    runner: Arc<dyn HostCommandRunner>,
) -> Result<RunEverywhereOutcome> {
    let targets = select_targets(&fleet.vms, selector);
    if targets.is_empty() {
        return Err(LeaderFollowersError::NoHostsMatched {
            fleet: fleet.fleet.name.clone(),
            selector: selector.description(),
        });
    }

    info!(
        target_count = targets.len(),
        selector = %selector.description(),
        project = %project,
        "run_everywhere: dispatching"
    );

    // Execute concurrently across all selected hosts. We use FuturesUnordered
    // so per-host completion order is independent of the input order.
    let runner_ref = runner;
    let mut results = Vec::with_capacity(targets.len());

    let futures = targets.into_iter().map(|vm| {
        let runner = Arc::clone(&runner_ref);
        let working_dir = workspace_for(vm.os, project);
        let adapted = adapt_command_for_host(vm.os, &working_dir, command);
        async move {
            let outcome = runner.run(&vm, &adapted).await;
            (vm, adapted, outcome)
        }
    });

    use futures::stream::StreamExt;
    let mut stream = futures::stream::FuturesUnordered::from_iter(futures);
    while let Some((vm, adapted, outcome)) = stream.next().await {
        let host_result = match outcome {
            Ok((exit_code, stdout, stderr)) => HostRunResult {
                host: vm.name.clone(),
                os: vm.os,
                adapted_command: adapted,
                exit_code,
                stdout,
                stderr,
                error: None,
            },
            Err(err) => HostRunResult {
                host: vm.name.clone(),
                os: vm.os,
                adapted_command: adapted,
                exit_code: -1,
                stdout: String::new(),
                stderr: String::new(),
                error: Some(err.to_string()),
            },
        };
        debug!(
            host = %host_result.host,
            exit_code = host_result.exit_code,
            success = host_result.is_success(),
            "run_everywhere: host completed"
        );
        results.push(host_result);
    }

    // Preserve a deterministic order in the outcome (by host name) so
    // downstream consumers can compare results across runs.
    results.sort_by(|a, b| a.host.cmp(&b.host));

    Ok(RunEverywhereOutcome {
        results,
        selector: selector.description(),
    })
}

// ---------------------------------------------------------------------------
// Helpers: derive role pairs for reporting / future event streams
// ---------------------------------------------------------------------------

/// Pair every VM in `fleet` with its derived role (the leader resolved
/// via [`FleetConfig::leader`] is reported as `Leader`, all other VMs
/// as `Follower`). Useful for fence/timeline events that need to
/// distinguish the primary executor from secondaries.
pub fn roles_for_fleet(fleet: &FleetConfig) -> Vec<(VmConfig, VmRole)> {
    let leader_name = fleet.leader().map(|l| l.name.clone());
    fleet
        .vms
        .iter()
        .map(|vm| {
            let role = match &leader_name {
                Some(name) if vm.name == *name => VmRole::Leader,
                _ => VmRole::Follower,
            };
            (vm.clone(), role)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Test scaffolding (used by the integration tests in tests/leader_followers_*.rs)
// ---------------------------------------------------------------------------

/// In-memory [`HostCommandRunner`] used by tests to capture per-host
/// adapted commands and feed back canned exit codes / outputs.
#[derive(Debug, Default)]
pub struct MockHostRunner {
    /// Per-host canned responses keyed by VM name. When a name is not
    /// in the map, the runner returns `(0, "", "")`.
    responses: tokio::sync::Mutex<std::collections::HashMap<String, (i32, String, String)>>,
    /// Per-host optional sleep injected before responding (used to
    /// simulate slow followers / fence timeouts).
    delays: tokio::sync::Mutex<std::collections::HashMap<String, Duration>>,
    /// Recorded (host_name, adapted_command) pairs for assertions.
    recorded: tokio::sync::Mutex<Vec<(String, String)>>,
}

impl MockHostRunner {
    /// Create a new mock runner with no pre-registered responses.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a canned `(exit_code, stdout, stderr)` response for `host_name`.
    pub async fn set_response(
        &self,
        host_name: &str,
        exit_code: i32,
        stdout: impl Into<String>,
        stderr: impl Into<String>,
    ) {
        self.responses
            .lock()
            .await
            .insert(host_name.to_string(), (exit_code, stdout.into(), stderr.into()));
    }

    /// Inject a delay before responding for `host_name` (used to test
    /// fence-timeout handling).
    pub async fn set_delay(&self, host_name: &str, delay: Duration) {
        self.delays.lock().await.insert(host_name.to_string(), delay);
    }

    /// Get the recorded `(host_name, adapted_command)` pairs in
    /// invocation order.
    pub async fn recorded(&self) -> Vec<(String, String)> {
        self.recorded.lock().await.clone()
    }
}

#[async_trait]
impl HostCommandRunner for MockHostRunner {
    async fn run(&self, vm: &VmConfig, adapted_command: &str) -> Result<(i32, String, String)> {
        self.recorded.lock().await.push((vm.name.clone(), adapted_command.to_string()));

        if let Some(delay) = self.delays.lock().await.get(&vm.name).copied() {
            tokio::time::sleep(delay).await;
        }

        if let Some(resp) = self.responses.lock().await.get(&vm.name) {
            return Ok(resp.clone());
        }

        Ok((0, String::new(), String::new()))
    }
}

/// In-memory [`FollowerProbe`] for tests.
#[derive(Debug, Default)]
pub struct MockFollowerProbe {
    states: tokio::sync::Mutex<std::collections::HashMap<String, FollowerSyncState>>,
    /// Per-follower delays to simulate slow probes.
    delays: tokio::sync::Mutex<std::collections::HashMap<String, Duration>>,
}

impl MockFollowerProbe {
    /// Create a probe that defaults to `InSync` for every follower.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `state` for the named follower.
    pub async fn set_state(&self, follower_name: &str, state: FollowerSyncState) {
        self.states.lock().await.insert(follower_name.to_string(), state);
    }

    /// Inject a delay for the named follower (overrides any state).
    pub async fn set_delay(&self, follower_name: &str, delay: Duration) {
        self.delays.lock().await.insert(follower_name.to_string(), delay);
    }
}

#[async_trait]
impl FollowerProbe for MockFollowerProbe {
    async fn probe(&self, follower: &VmConfig, _snapshot_id: &str) -> FollowerSyncState {
        if let Some(delay) = self.delays.lock().await.get(&follower.name).copied() {
            tokio::time::sleep(delay).await;
        }
        self.states
            .lock()
            .await
            .get(&follower.name)
            .cloned()
            .unwrap_or(FollowerSyncState::InSync)
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::OperatingSystem;

    fn fleet_3_os() -> FleetConfig {
        let toml_str = r#"
[fleet]
name = "m27-test"

[[vms]]
name = "linux-vm"
hostname = "10.0.0.1"
username = "u"
os = "linux"
tags = ["os=linux"]
workspace = "/workspaces/proj"
role = "leader"

[[vms]]
name = "macos-vm"
hostname = "10.0.0.2"
username = "u"
os = "macos"
tags = ["os=macos"]
workspace = "/Volumes/ah-overlays/proj"

[[vms]]
name = "windows-vm"
hostname = "10.0.0.3"
username = "u"
os = "windows"
tags = ["os=windows"]
workspace = "S:\\proj"
"#;
        toml::from_str(toml_str).unwrap()
    }

    #[test]
    fn workspace_for_maps_per_os() {
        assert_eq!(workspace_for(OperatingSystem::Linux, "p"), "/workspaces/p");
        assert_eq!(
            workspace_for(OperatingSystem::Macos, "p"),
            "/Volumes/ah-overlays/p"
        );
        assert_eq!(workspace_for(OperatingSystem::Windows, "p"), "S:\\p");
    }

    #[test]
    fn adapt_command_linux_wraps_with_bash_lc_and_cd() {
        let adapted =
            adapt_command_for_host(OperatingSystem::Linux, "/workspaces/proj", "cargo test");
        // Must start with `bash -lc` and contain a cd into the workspace.
        // (The path is double-escaped because it sits inside the outer
        // single-quoted payload — that's the correct POSIX behaviour.)
        assert!(adapted.starts_with("bash -lc "), "got: {}", adapted);
        assert!(adapted.contains("/workspaces/proj"), "got: {}", adapted);
        assert!(adapted.contains("cd "), "got: {}", adapted);
        assert!(adapted.contains("cargo test"), "got: {}", adapted);
    }

    #[test]
    fn adapt_command_macos_uses_zsh_lc() {
        let adapted = adapt_command_for_host(
            OperatingSystem::Macos,
            "/Volumes/ah-overlays/proj",
            "ls -la",
        );
        assert!(adapted.starts_with("zsh -lc "), "got: {}", adapted);
        assert!(
            adapted.contains("/Volumes/ah-overlays/proj"),
            "got: {}",
            adapted
        );
        assert!(adapted.contains("cd "), "got: {}", adapted);
        assert!(adapted.contains("ls -la"), "got: {}", adapted);
    }

    #[test]
    fn adapt_command_windows_uses_powershell_set_location() {
        let adapted =
            adapt_command_for_host(OperatingSystem::Windows, "S:\\proj", "Get-ChildItem");
        assert!(
            adapted.starts_with("powershell -NoProfile -Command "),
            "got: {}",
            adapted
        );
        // The Windows workspace path appears inside the outer single-quoted
        // payload (PowerShell doubles embedded quotes for literal escape).
        assert!(adapted.contains("Set-Location "), "got: {}", adapted);
        assert!(adapted.contains("S:\\proj"), "got: {}", adapted);
        assert!(adapted.contains("Get-ChildItem"), "got: {}", adapted);
    }

    #[test]
    fn adapt_command_escapes_embedded_single_quotes_posix() {
        // The payload contains a single quote — must be POSIX-escaped.
        let adapted = adapt_command_for_host(
            OperatingSystem::Linux,
            "/tmp",
            "echo it's working",
        );
        // The escape sequence '\'' appears for the embedded apostrophe.
        assert!(adapted.contains("'\\''"), "got: {}", adapted);
    }

    #[test]
    fn adapt_command_escapes_embedded_single_quotes_powershell() {
        let adapted = adapt_command_for_host(
            OperatingSystem::Windows,
            "C:\\tmp",
            "Write-Host 'hi'",
        );
        // PowerShell doubles embedded single quotes.
        assert!(adapted.contains("''"), "got: {}", adapted);
    }

    #[test]
    fn select_targets_by_tag_returns_one_host() {
        let fleet = fleet_3_os();
        let selector = TestSelector::tag("os", "linux");
        let selected = select_targets(&fleet.vms, &selector);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].name, "linux-vm");
    }

    #[test]
    fn select_targets_all_returns_every_vm() {
        let fleet = fleet_3_os();
        let selected = select_targets(&fleet.vms, &TestSelector::all());
        assert_eq!(selected.len(), 3);
    }

    #[test]
    fn select_targets_by_host_name() {
        let fleet = fleet_3_os();
        let selected = select_targets(&fleet.vms, &TestSelector::host("macos-vm"));
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].name, "macos-vm");
    }

    #[test]
    fn roles_for_fleet_marks_explicit_leader() {
        let fleet = fleet_3_os();
        let roles = roles_for_fleet(&fleet);
        assert_eq!(roles.len(), 3);
        let leader = roles.iter().find(|(_, r)| *r == VmRole::Leader).unwrap();
        assert_eq!(leader.0.name, "linux-vm");
        let follower_count = roles.iter().filter(|(_, r)| *r == VmRole::Follower).count();
        assert_eq!(follower_count, 2);
    }

    #[test]
    fn sync_fence_outcome_helpers() {
        let outcome = SyncFenceOutcome {
            snapshot: None,
            follower_states: vec![
                ("a".to_string(), FollowerSyncState::InSync),
                ("b".to_string(), FollowerSyncState::Lagging),
                (
                    "c".to_string(),
                    FollowerSyncState::Error("boom".to_string()),
                ),
            ],
            divergent: false,
        };
        assert!(!outcome.all_in_sync());
        assert_eq!(outcome.lagging_followers(), vec!["b"]);
        assert_eq!(outcome.errored_followers(), vec![("c", "boom")]);
    }

    #[test]
    fn host_run_result_is_success_requires_exit_zero_and_no_error() {
        let ok = HostRunResult {
            host: "a".into(),
            os: OperatingSystem::Linux,
            adapted_command: String::new(),
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            error: None,
        };
        assert!(ok.is_success());

        let mut nonzero = ok.clone();
        nonzero.exit_code = 1;
        assert!(!nonzero.is_success());

        let mut errored = ok.clone();
        errored.error = Some("boom".into());
        assert!(!errored.is_success());
    }

    #[tokio::test]
    async fn run_everywhere_dispatches_per_os_adapters() {
        let fleet = fleet_3_os();
        let runner = Arc::new(MockHostRunner::new());
        runner.set_response("linux-vm", 0, "linux-ok", "").await;
        runner.set_response("macos-vm", 0, "macos-ok", "").await;
        runner.set_response("windows-vm", 0, "win-ok", "").await;

        let outcome = run_everywhere(
            &fleet,
            "proj",
            &TestSelector::all(),
            "echo hello",
            runner.clone(),
        )
        .await
        .expect("run_everywhere should succeed");

        assert!(outcome.is_success());
        assert_eq!(outcome.results.len(), 3);

        // Verify each host got the OS-appropriate wrapper.
        let recorded = runner.recorded().await;
        assert_eq!(recorded.len(), 3);
        let by_host: std::collections::HashMap<_, _> = recorded.into_iter().collect();

        assert!(
            by_host.get("linux-vm").unwrap().starts_with("bash -lc "),
            "linux: {:?}",
            by_host.get("linux-vm")
        );
        assert!(
            by_host.get("macos-vm").unwrap().starts_with("zsh -lc "),
            "macos: {:?}",
            by_host.get("macos-vm")
        );
        assert!(
            by_host
                .get("windows-vm")
                .unwrap()
                .starts_with("powershell -NoProfile -Command "),
            "windows: {:?}",
            by_host.get("windows-vm")
        );

        // Each adapted command must cd / Set-Location into the
        // OS-specific workspace path.
        assert!(by_host.get("linux-vm").unwrap().contains("/workspaces/proj"));
        assert!(
            by_host
                .get("macos-vm")
                .unwrap()
                .contains("/Volumes/ah-overlays/proj")
        );
        assert!(by_host.get("windows-vm").unwrap().contains("S:\\proj"));
    }

    #[tokio::test]
    async fn run_everywhere_aggregates_partial_failure() {
        let fleet = fleet_3_os();
        let runner = Arc::new(MockHostRunner::new());
        runner.set_response("linux-vm", 0, "ok", "").await;
        // macos-vm fails with exit code 2.
        runner.set_response("macos-vm", 2, "", "boom").await;
        runner.set_response("windows-vm", 0, "ok", "").await;

        let outcome = run_everywhere(
            &fleet,
            "proj",
            &TestSelector::all(),
            "false",
            runner,
        )
        .await
        .unwrap();

        assert!(!outcome.is_success());
        let failures = outcome.failures();
        assert_eq!(failures, vec!["macos-vm"]);
    }

    #[tokio::test]
    async fn run_everywhere_selector_narrows_targets() {
        let fleet = fleet_3_os();
        let runner = Arc::new(MockHostRunner::new());
        let outcome = run_everywhere(
            &fleet,
            "proj",
            &TestSelector::tag("os", "windows"),
            "Get-Date",
            runner.clone(),
        )
        .await
        .unwrap();

        assert_eq!(outcome.results.len(), 1);
        assert_eq!(outcome.results[0].host, "windows-vm");

        let recorded = runner.recorded().await;
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "windows-vm");
    }

    #[tokio::test]
    async fn run_everywhere_empty_selector_errors() {
        let fleet = fleet_3_os();
        let runner = Arc::new(MockHostRunner::new());
        let err = run_everywhere(
            &fleet,
            "proj",
            &TestSelector::host("nonexistent"),
            "true",
            runner,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, LeaderFollowersError::NoHostsMatched { .. }));
    }
}
