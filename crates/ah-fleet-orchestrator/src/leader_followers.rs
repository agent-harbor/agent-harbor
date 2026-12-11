// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Leader / followers contract for multi-OS fleets (M27).
//!
//! This module implements the leader/followers model described in
//! `blocksense/agent-harbor/main/specs/Multi-OS-Testing.md` on top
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
//! - Host lost mid-run (`specs/Multi-OS-Testing.md` § Failure Modes): a
//!   runner reports a dropped connection as
//!   [`LeaderFollowersError::HostLost`] with the [`DispatchPhase`] it
//!   happened in. Lost after dispatch, the command may have run, so the
//!   host gets [`HostRunOutcome::Unknown`] with no exit code, is listed
//!   by [`RunEverywhereOutcome::unknown`] apart from the failures, and is
//!   never resent (a resend could repeat a side effect). Lost before
//!   dispatch, it ran nothing and is [`HostRunOutcome::Failed`] with the
//!   transport error. Any other runner error does not say whether the
//!   command was dispatched, so it is also treated as unknown, the safer
//!   answer. In every case `is_success` is false.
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

    /// The transport to a host was lost. `phase` says whether the
    /// command had already been handed to the host, which decides
    /// whether [`run_everywhere`] reports the host `failed` (it ran
    /// nothing) or `unknown` (it may have run, partly or fully).
    #[error("connection to host '{host}' lost {phase}: {message}")]
    HostLost {
        /// VM name.
        host: String,
        /// Whether the loss happened before or after dispatch.
        phase: DispatchPhase,
        /// Transport error details.
        message: String,
    },
}

/// When a transport loss happened relative to handing the command to
/// the host (see [`LeaderFollowersError::HostLost`]).
///
/// A [`HostCommandRunner`] that can tell the two apart must report the
/// loss with the right phase: `specs/Multi-OS-Testing.md` § Failure
/// Modes ("Host lost mid-run") makes a post-dispatch loss `unknown`
/// because the command may have run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchPhase {
    /// The connection dropped before the command reached the host, so
    /// the host ran nothing.
    BeforeDispatch,
    /// The connection dropped after the command was handed over, so the
    /// command may have run, partly or fully.
    AfterDispatch,
}

impl std::fmt::Display for DispatchPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            DispatchPhase::BeforeDispatch => "before dispatch",
            DispatchPhase::AfterDispatch => "after dispatch",
        })
    }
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
            let payload = format!(
                "Set-Location {}; {}",
                powershell_quote(working_dir),
                command
            );
            format!(
                "powershell -NoProfile -Command {}",
                powershell_quote(&payload)
            )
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

/// Final outcome of one host in [`run_everywhere`], following
/// `specs/Multi-OS-Testing.md` § Failure Modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostRunOutcome {
    /// The command exited with code 0.
    Passed,
    /// The command exited non-zero, or the connection was lost before
    /// dispatch so the host ran nothing
    /// ([`DispatchPhase::BeforeDispatch`]).
    Failed,
    /// The connection was lost after dispatch, or the runner failed
    /// without saying whether the command was dispatched: the command may
    /// have run, partly or fully, and there is no exit code. Never resent
    /// automatically, because a resend could repeat a side effect.
    Unknown,
}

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
    /// Outcome of the host: passed, failed or unknown.
    pub outcome: HostRunOutcome,
    /// Exit code of the command, when it produced one. `None` whenever
    /// the runner returned an error: always for
    /// [`HostRunOutcome::Unknown`], and for a host lost before dispatch.
    pub exit_code: Option<i32>,
    /// Captured stdout.
    pub stdout: String,
    /// Captured stderr.
    pub stderr: String,
    /// Per-host adapter / transport error (transport-level failure
    /// before the command produced an exit code).
    pub error: Option<String>,
}

impl HostRunResult {
    /// True when the host passed (the command exited with code 0).
    pub fn is_success(&self) -> bool {
        self.outcome == HostRunOutcome::Passed
    }

    /// Build the result of a command that ran to completion with
    /// `exit_code`: passed on 0, failed otherwise.
    fn completed(
        vm: &VmConfig,
        adapted_command: String,
        exit_code: i32,
        stdout: String,
        stderr: String,
    ) -> Self {
        let outcome = if exit_code == 0 {
            HostRunOutcome::Passed
        } else {
            HostRunOutcome::Failed
        };
        Self {
            host: vm.name.clone(),
            os: vm.os,
            outcome,
            adapted_command,
            exit_code: Some(exit_code),
            stdout,
            stderr,
            error: None,
        }
    }

    /// Build the result of a runner error. Only a transport loss reported
    /// as [`DispatchPhase::BeforeDispatch`] proves the host ran nothing,
    /// so only it is `failed`. Every other error, a loss after dispatch
    /// or an untyped one, may have come after the command reached the
    /// host, and is `unknown`: reporting `failed` would claim the
    /// command did not take effect. Neither carries an exit code.
    fn from_error(vm: &VmConfig, adapted_command: String, err: &LeaderFollowersError) -> Self {
        let outcome = match err {
            LeaderFollowersError::HostLost {
                phase: DispatchPhase::BeforeDispatch,
                ..
            } => HostRunOutcome::Failed,
            _ => HostRunOutcome::Unknown,
        };
        Self {
            host: vm.name.clone(),
            os: vm.os,
            outcome,
            adapted_command,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            error: Some(err.to_string()),
        }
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
    /// True if every host passed. False when any host failed or is
    /// unknown, so run_everywhere returns non-zero in both cases.
    pub fn is_success(&self) -> bool {
        self.results.iter().all(|r| r.is_success())
    }

    /// Names of hosts that passed.
    pub fn passed(&self) -> Vec<&str> {
        self.hosts_with(HostRunOutcome::Passed)
    }

    /// Names of hosts that failed (non-zero exit, or a connection lost
    /// before the command was dispatched). Hosts with an unknown outcome
    /// are listed by [`Self::unknown`] instead.
    pub fn failures(&self) -> Vec<&str> {
        self.hosts_with(HostRunOutcome::Failed)
    }

    /// Names of hosts whose command may have run but produced no exit
    /// code (lost after dispatch, or an untyped runner error).
    pub fn unknown(&self) -> Vec<&str> {
        self.hosts_with(HostRunOutcome::Unknown)
    }

    fn hosts_with(&self, outcome: HostRunOutcome) -> Vec<&str> {
        self.results
            .iter()
            .filter(|r| r.outcome == outcome)
            .map(|r| r.host.as_str())
            .collect()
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
    ///
    /// A runner that loses its connection reports
    /// [`LeaderFollowersError::HostLost`], with
    /// [`DispatchPhase::AfterDispatch`] once the command may have
    /// reached the host. Only [`DispatchPhase::BeforeDispatch`] makes the
    /// host `failed`; any other error is taken to mean the command may
    /// have run, and the host is `unknown`.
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
/// [`RunEverywhereOutcome::is_success`] / [`failures`] /
/// [`RunEverywhereOutcome::unknown`] to react.
///
/// Each host is dispatched at most once. A host lost after dispatch is
/// reported [`HostRunOutcome::Unknown`] and is not retried here, since
/// the command may already have run.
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
            Ok((exit_code, stdout, stderr)) => {
                HostRunResult::completed(&vm, adapted, exit_code, stdout, stderr)
            }
            Err(err) => HostRunResult::from_error(&vm, adapted, &err),
        };
        if host_result.outcome == HostRunOutcome::Unknown {
            warn!(
                host = %host_result.host,
                error = ?host_result.error,
                "run_everywhere: host may have run the command; outcome unknown, not resent"
            );
        }
        debug!(
            host = %host_result.host,
            outcome = ?host_result.outcome,
            exit_code = ?host_result.exit_code,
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
    /// Per-host simulated transport loss: the phase it happens in and
    /// the error message. Takes precedence over `responses`.
    losses: tokio::sync::Mutex<std::collections::HashMap<String, (DispatchPhase, String)>>,
    /// Recorded (host_name, adapted_command) pairs for assertions: one
    /// entry per command dispatched to a host.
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
        self.responses.lock().await.insert(
            host_name.to_string(),
            (exit_code, stdout.into(), stderr.into()),
        );
    }

    /// Inject a delay before responding for `host_name` (used to test
    /// fence-timeout handling).
    pub async fn set_delay(&self, host_name: &str, delay: Duration) {
        self.delays.lock().await.insert(host_name.to_string(), delay);
    }

    /// Make `host_name` lose its connection in `phase` with `message`
    /// as the transport error. A loss before dispatch returns before
    /// the command is recorded (the host never received it); a loss
    /// after dispatch records the command, honours any delay, then
    /// fails with [`LeaderFollowersError::HostLost`].
    pub async fn set_host_lost(
        &self,
        host_name: &str,
        phase: DispatchPhase,
        message: impl Into<String>,
    ) {
        self.losses.lock().await.insert(host_name.to_string(), (phase, message.into()));
    }

    /// Get the recorded `(host_name, adapted_command)` pairs in
    /// dispatch order.
    pub async fn recorded(&self) -> Vec<(String, String)> {
        self.recorded.lock().await.clone()
    }
}

#[async_trait]
impl HostCommandRunner for MockHostRunner {
    async fn run(&self, vm: &VmConfig, adapted_command: &str) -> Result<(i32, String, String)> {
        let loss = self.losses.lock().await.get(&vm.name).cloned();
        let host_lost = |phase, message| LeaderFollowersError::HostLost {
            host: vm.name.clone(),
            phase,
            message,
        };

        if let Some((DispatchPhase::BeforeDispatch, message)) = loss {
            return Err(host_lost(DispatchPhase::BeforeDispatch, message));
        }

        self.recorded.lock().await.push((vm.name.clone(), adapted_command.to_string()));

        if let Some(delay) = self.delays.lock().await.get(&vm.name).copied() {
            tokio::time::sleep(delay).await;
        }

        if let Some((DispatchPhase::AfterDispatch, message)) = loss {
            return Err(host_lost(DispatchPhase::AfterDispatch, message));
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
        let adapted = adapt_command_for_host(OperatingSystem::Windows, "S:\\proj", "Get-ChildItem");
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
        let adapted = adapt_command_for_host(OperatingSystem::Linux, "/tmp", "echo it's working");
        // The escape sequence '\'' appears for the embedded apostrophe.
        assert!(adapted.contains("'\\''"), "got: {}", adapted);
    }

    #[test]
    fn adapt_command_escapes_embedded_single_quotes_powershell() {
        let adapted =
            adapt_command_for_host(OperatingSystem::Windows, "C:\\tmp", "Write-Host 'hi'");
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
    fn host_run_result_is_success_requires_passed_outcome() {
        let vm = fleet_3_os().vms.remove(0);
        let ok = HostRunResult::completed(&vm, String::new(), 0, String::new(), String::new());
        assert_eq!(ok.outcome, HostRunOutcome::Passed);
        assert_eq!(ok.exit_code, Some(0));
        assert!(ok.is_success());

        let nonzero = HostRunResult::completed(&vm, String::new(), 1, String::new(), String::new());
        assert_eq!(nonzero.outcome, HostRunOutcome::Failed);
        assert_eq!(nonzero.exit_code, Some(1));
        assert!(!nonzero.is_success());

        let errored = HostRunResult::from_error(
            &vm,
            String::new(),
            &LeaderFollowersError::AdapterFailed {
                host: vm.name.clone(),
                message: "boom".into(),
            },
        );
        // Untyped: the error does not say whether the command was
        // dispatched, so the outcome is unknown.
        assert_eq!(errored.outcome, HostRunOutcome::Unknown);
        assert_eq!(errored.exit_code, None);
        assert!(!errored.is_success());

        let lost_before = HostRunResult::from_error(
            &vm,
            String::new(),
            &LeaderFollowersError::HostLost {
                host: vm.name.clone(),
                phase: DispatchPhase::BeforeDispatch,
                message: "refused".into(),
            },
        );
        assert_eq!(lost_before.outcome, HostRunOutcome::Failed);
        assert_eq!(lost_before.exit_code, None);
        assert!(!lost_before.is_success());

        let lost = HostRunResult::from_error(
            &vm,
            String::new(),
            &LeaderFollowersError::HostLost {
                host: vm.name.clone(),
                phase: DispatchPhase::AfterDispatch,
                message: "reset".into(),
            },
        );
        assert_eq!(lost.outcome, HostRunOutcome::Unknown);
        assert_eq!(lost.exit_code, None);
        assert!(!lost.is_success());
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
        assert!(by_host.get("macos-vm").unwrap().contains("/Volumes/ah-overlays/proj"));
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

        let outcome = run_everywhere(&fleet, "proj", &TestSelector::all(), "false", runner)
            .await
            .unwrap();

        assert!(!outcome.is_success());
        let failures = outcome.failures();
        assert_eq!(failures, vec!["macos-vm"]);
        assert!(outcome.unknown().is_empty(), "got: {:?}", outcome.unknown());
        let macos = outcome.results.iter().find(|r| r.host == "macos-vm").unwrap();
        assert_eq!(macos.outcome, HostRunOutcome::Failed);
        assert_eq!(macos.exit_code, Some(2));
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

    /// Regression (issues/2026-11-30-run-everywhere-reports-a-host-lost-
    /// mid-command-as-an-ordinary-failure-with-no-unknown-outcome.org):
    /// specs/Multi-OS-Testing.md § Failure Modes, "Host lost mid-run". A
    /// host whose connection drops after its command was dispatched may
    /// have run it, so it is `unknown` with no exit code, listed apart
    /// from `failures()`, never resent, and the run is not a success.
    #[tokio::test]
    async fn run_everywhere_host_lost_after_dispatch_is_unknown() {
        let fleet = fleet_3_os();
        let runner = Arc::new(MockHostRunner::new());
        runner.set_response("linux-vm", 0, "ok", "").await;
        runner
            .set_host_lost(
                "macos-vm",
                DispatchPhase::AfterDispatch,
                "connection reset after the command was sent",
            )
            .await;
        // windows-vm fails ordinarily so both lists are populated.
        runner.set_response("windows-vm", 1, "", "boom").await;

        let outcome = run_everywhere(
            &fleet,
            "proj",
            &TestSelector::all(),
            "deploy",
            runner.clone(),
        )
        .await
        .unwrap();

        assert!(
            !outcome.is_success(),
            "an unknown host must make the run non-zero"
        );
        assert_eq!(outcome.unknown(), vec!["macos-vm"]);
        assert_eq!(outcome.failures(), vec!["windows-vm"]);
        assert_eq!(outcome.passed(), vec!["linux-vm"]);

        let macos = outcome.results.iter().find(|r| r.host == "macos-vm").unwrap();
        assert_eq!(macos.outcome, HostRunOutcome::Unknown);
        assert_eq!(macos.exit_code, None, "unknown carries no exit code");
        assert!(!macos.is_success());
        assert!(
            macos
                .error
                .as_deref()
                .is_some_and(|e| e.contains("connection reset after the command was sent")),
            "got: {:?}",
            macos.error
        );

        // Dispatched exactly once: the leader never resends on its own.
        let dispatches = runner
            .recorded()
            .await
            .into_iter()
            .filter(|(host, _)| host == "macos-vm")
            .count();
        assert_eq!(dispatches, 1);
    }

    /// Companion to the case above: a connection lost before dispatch ran
    /// nothing, so the host is `failed` with the transport error.
    #[tokio::test]
    async fn run_everywhere_host_lost_before_dispatch_is_failed() {
        let fleet = fleet_3_os();
        let runner = Arc::new(MockHostRunner::new());
        runner
            .set_host_lost(
                "windows-vm",
                DispatchPhase::BeforeDispatch,
                "ssh handshake refused",
            )
            .await;

        let outcome = run_everywhere(
            &fleet,
            "proj",
            &TestSelector::all(),
            "deploy",
            runner.clone(),
        )
        .await
        .unwrap();

        assert!(!outcome.is_success());
        assert_eq!(outcome.failures(), vec!["windows-vm"]);
        assert!(outcome.unknown().is_empty(), "got: {:?}", outcome.unknown());

        let windows = outcome.results.iter().find(|r| r.host == "windows-vm").unwrap();
        assert_eq!(windows.outcome, HostRunOutcome::Failed);
        assert_eq!(windows.exit_code, None);
        assert!(
            windows.error.as_deref().is_some_and(|e| e.contains("ssh handshake refused")),
            "got: {:?}",
            windows.error
        );

        // The command never reached the host.
        assert!(
            runner.recorded().await.iter().all(|(host, _)| host != "windows-vm"),
            "a pre-dispatch loss must not count as a dispatch"
        );
    }
}
