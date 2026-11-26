// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Ownership-safe process cleanup for tests that exercise auto-daemonization.
//!
//! The helpers in this module are feature-gated because they inspect the host
//! process table. They are intentionally stricter than a PID-file-only kill:
//! the daemon must match the expected executable and private endpoints, while a
//! namespace client must carry both exact private endpoints. This includes
//! clients with a different executable and clients that can auto-start a
//! replacement daemon while cleanup is in flight.

use crate::pidfile::{DaemonPidFile, read_pid_file_opt};
use anyhow::{Context, Result};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use sysinfo::{
    Pid as SysPid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, Signal as ProcessSignal,
    System, UpdateKind,
};
use tracing::warn;

// The production daemon can spend up to five seconds flushing its uploader on
// SIGTERM. Give that specified shutdown pass one second of scheduling headroom
// before deterministic force termination.
const TEST_DAEMON_GRACE_PERIOD: Duration = Duration::from_secs(6);
const TEST_DAEMON_POLL_INTERVAL: Duration = Duration::from_millis(25);
const TEST_DAEMON_QUIESCENCE_PERIOD: Duration = Duration::from_millis(250);
const TEST_DAEMON_MAX_GENERATIONS: usize = 8;
const SCOPED_DAEMON_ENV: [&str; 4] = [
    "AH_DAEMON_PID_FILE",
    "AH_DAEMON_CONTROL_SOCK",
    "AH_DAEMON_DB_PATH",
    "AH_SOCKET_DIR",
];

/// The per-process attributes [`TestDaemonEnvironment::snapshot_owned_process_tree`]
/// actually reads: the executable path, the argv, and the environment block.
///
/// `System::new_all()` would instead refresh EVERYTHING for EVERY process on
/// the host — including per-process CPU accounting, IO counters
/// (`GetProcessIoCounters`), and the owning user, whose Windows implementation
/// opens a token and resolves the SID to an account name (a domain round-trip
/// on domain-joined machines). None of that is consulted here, and this
/// snapshot runs several times per test *cell*, in a poll loop, for every cell
/// of the agent version matrices. Narrowing the refresh keeps the discovery
/// semantics identical while removing work that was never used.
fn owned_tree_refresh_kind() -> ProcessRefreshKind {
    ProcessRefreshKind::new()
        .with_exe(UpdateKind::Always)
        .with_cmd(UpdateKind::Always)
        .with_environ(UpdateKind::Always)
}

/// Refresh only the already-identified PIDs into a **freshly built** `System`.
///
/// `survivors_in` and `signal` consult nothing but `start_time()` and
/// `status()`, both of which are part of the base process record, so a targeted
/// refresh is exactly equivalent to a full-host scan for their purposes — and is
/// O(identities) instead of O(processes on the host). Mirrors the same treatment
/// already applied to `mock_multiplexer::refresh_identity_processes`.
///
/// The `System` is deliberately constructed here, per call, rather than being
/// reused across poll iterations. sysinfo 0.32's macOS `update_process`
/// (`src/unix/apple/macos/process.rs`) takes an early-return path for a PID it
/// has already recorded and, on that path, **never re-reads `pbi_status`** —
/// `process_status` is assigned only by `create_new_process`. A process that is
/// first observed while running and later becomes a zombie therefore keeps
/// reporting `Run`/`Sleep` for the lifetime of that `System`. It is not evicted
/// either: the refresh's liveness probe is `kill(pid, 0)`
/// (`check_if_pid_is_alive`), which succeeds for a zombie because the PID slot
/// still exists until the parent reaps it.
///
/// That combination is what made `terminate_snapshot` report
/// "process tree did not terminate" for a descendant that SIGKILL had in fact
/// already killed: the kill lands asynchronously, the poll's first refresh
/// catches the process microseconds later while it is still running, and the
/// now-stale non-zombie status pins it as a survivor until the deadline. Only
/// `create_new_process` reads the live status, and it runs only for a PID the
/// `System` has not seen — hence a new `System` every tick.
fn refresh_known_processes(identities: &[TestDaemonProcessIdentity]) -> System {
    let mut system = System::new();
    let pids = identities
        .iter()
        .map(|identity| SysPid::from_u32(identity.pid))
        .collect::<Vec<_>>();
    if pids.is_empty() {
        return system;
    }
    // Test support: reads process status (zombies) for a set of pids and the whole tree, which the identity helper does not report (RA-M6).
    #[allow(clippy::disallowed_methods)]
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::new(),
    );
    system
}

#[derive(Clone, Copy, Debug)]
struct TestDaemonProcessIdentity {
    pid: u32,
    start_time: u64,
    depth: usize,
}

/// Exact identity boundary for an optional daemon owned by one test.
#[derive(Debug)]
pub struct TestDaemonEnvironment {
    pid_file: PathBuf,
    control_socket: PathBuf,
    executable: PathBuf,
}

impl TestDaemonEnvironment {
    /// Define the executable and private endpoints that identify one test daemon.
    pub fn new(pid_file: PathBuf, control_socket: PathBuf, executable: PathBuf) -> Self {
        Self {
            pid_file,
            control_socket,
            executable,
        }
    }

    fn read_owned_pid_file(&self) -> Result<Option<DaemonPidFile>> {
        let Some(pid_file) = read_pid_file_opt(&self.pid_file)? else {
            return Ok(None);
        };
        if pid_file.pid <= 1 || pid_file.pid == std::process::id() {
            anyhow::bail!(
                "refusing unsafe test daemon PID {} from {}",
                pid_file.pid,
                self.pid_file.display()
            );
        }
        if pid_file.control_sock != self.control_socket {
            anyhow::bail!(
                "test daemon PID file {} advertised unexpected control socket {} (expected {})",
                self.pid_file.display(),
                pid_file.control_sock.display(),
                self.control_socket.display()
            );
        }
        Ok(Some(pid_file))
    }

    fn environment_assignment(name: &str, value: &Path) -> OsString {
        let mut assignment = OsString::from(name);
        assignment.push("=");
        assignment.push(value);
        assignment
    }

    fn snapshot_owned_process_tree(&self) -> Result<Vec<TestDaemonProcessIdentity>> {
        let mut system = System::new();
        // Test support: reads process status (zombies) for a set of pids and the whole tree, which the identity helper does not report (RA-M6).
        #[allow(clippy::disallowed_methods)]
        system.refresh_processes_specifics(ProcessesToUpdate::All, true, owned_tree_refresh_kind());
        let expected_executable =
            self.executable.canonicalize().unwrap_or_else(|_| self.executable.clone());
        // `canonicalize` is a syscall per candidate, and the host process table
        // is dominated by repeats of the same handful of executables (many
        // `rustc.exe`, many test binaries). Memoize per distinct exe path so a
        // full scan performs one canonicalization per distinct binary rather
        // than one per process. The comparison below is unchanged.
        let mut canonical_exe_cache: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
        let mut canonical_exe = |path: &Path| -> Option<PathBuf> {
            canonical_exe_cache
                .entry(path.to_path_buf())
                .or_insert_with(|| path.canonicalize().ok())
                .clone()
        };
        let expected_pid_environment =
            Self::environment_assignment("AH_DAEMON_PID_FILE", &self.pid_file);
        let expected_control_environment =
            Self::environment_assignment("AH_DAEMON_CONTROL_SOCK", &self.control_socket);
        let candidates = system
            .processes()
            .iter()
            .filter_map(|(pid, process)| {
                // Linux exposes userland threads in this map. Only a thread
                // group leader can own the daemon PID file.
                if process.thread_kind().is_some() {
                    return None;
                }
                let has_expected_executable = process
                    .exe()
                    .and_then(&mut canonical_exe)
                    .is_some_and(|actual| actual == expected_executable);
                let command = process.cmd();
                let has_daemon_command =
                    command.windows(2).any(|parts| parts[0] == "daemon" && parts[1] == "serve")
                        && command.iter().any(|part| part == "--daemon-child");
                let has_pid_file = command
                    .windows(2)
                    .any(|parts| parts[0] == "--pid-file" && Path::new(&parts[1]) == self.pid_file);
                let has_control_socket = command.windows(2).any(|parts| {
                    parts[0] == "--control-sock" && Path::new(&parts[1]) == self.control_socket
                });
                let is_daemon = has_expected_executable
                    && has_daemon_command
                    && has_pid_file
                    && has_control_socket;
                let is_namespace_client = pid.as_u32() != std::process::id()
                    && process.environ().iter().any(|value| value == &expected_pid_environment)
                    && process.environ().iter().any(|value| value == &expected_control_environment);
                (is_daemon || is_namespace_client).then_some((
                    *pid,
                    process,
                    is_daemon,
                    has_expected_executable,
                ))
            })
            .collect::<Vec<_>>();
        let command_roots = candidates
            .iter()
            .filter(|(_, process, is_daemon, _)| {
                *is_daemon && process.status() != ProcessStatus::Zombie
            })
            .map(|(pid, _, _, _)| *pid)
            .collect::<Vec<_>>();
        let pid_file = self.read_owned_pid_file()?;
        let live_pid_file_root =
            pid_file.as_ref().map(|pid_file| SysPid::from_u32(pid_file.pid)).filter(|pid| {
                system
                    .process(*pid)
                    .is_some_and(|process| process.status() != ProcessStatus::Zombie)
            });
        if let Some(pid_file_root) = live_pid_file_root {
            // Current auto-daemons (`ah daemon serve --daemon-child`, or
            // `ah server start` for the startup service) carry their private
            // PID/control endpoints in the environment. Older test fixtures
            // and payloads name them on the command line: `daemon serve
            // --daemon-child --pid-file ... --control-sock ...`.
            // Both are ownership-safe here: every candidate has already
            // matched the exact executable, and the modern shape additionally
            // matched both endpoint assignments above.
            let is_owned_candidate =
                candidates.iter().any(|(pid, process, _, has_expected_executable)| {
                    *pid == pid_file_root
                        && *has_expected_executable
                        && process.status() != ProcessStatus::Zombie
                });
            if !command_roots.contains(&pid_file_root) && !is_owned_candidate {
                anyhow::bail!(
                    "live PID-file process {} does not match the owned test daemon executable and private endpoints",
                    pid_file_root.as_u32()
                );
            }
        }
        let candidate_pids = candidates
            .iter()
            .filter(|(_, process, _, _)| process.status() != ProcessStatus::Zombie)
            .map(|(pid, _, _, _)| *pid)
            .collect::<HashSet<_>>();
        if candidate_pids.is_empty() {
            return Ok(Vec::new());
        }

        // Keep only top-level candidates. Descendant discovery below then gives
        // every process a meaningful depth and preserves children-first signals.
        let owned_roots = candidate_pids
            .iter()
            .copied()
            .filter(|pid| {
                let mut parent = system.process(*pid).and_then(|process| process.parent());
                while let Some(parent_pid) = parent {
                    if candidate_pids.contains(&parent_pid) {
                        return false;
                    }
                    parent = system.process(parent_pid).and_then(|process| process.parent());
                }
                true
            })
            .collect::<Vec<_>>();

        for root_pid in &owned_roots {
            if root_pid.as_u32() <= 1 || root_pid.as_u32() == std::process::id() {
                anyhow::bail!(
                    "refusing unsafe owned test daemon PID {}",
                    root_pid.as_u32()
                );
            }
            system.process(*root_pid).with_context(|| {
                format!(
                    "owned test daemon PID {} disappeared during process inspection",
                    root_pid.as_u32()
                )
            })?;
        }

        let mut depths =
            owned_roots.into_iter().map(|pid| (pid, 0usize)).collect::<HashMap<_, _>>();
        loop {
            let mut added = false;
            for (pid, process) in system.processes() {
                if process.thread_kind().is_some() || depths.contains_key(pid) {
                    continue;
                }
                let Some(parent_depth) = process.parent().and_then(|parent| depths.get(&parent))
                else {
                    continue;
                };
                depths.insert(*pid, parent_depth + 1);
                added = true;
            }
            if !added {
                break;
            }
        }

        let mut identities = depths
            .into_iter()
            .filter_map(|(pid, depth)| {
                system.process(pid).map(|process| TestDaemonProcessIdentity {
                    pid: pid.as_u32(),
                    start_time: process.start_time(),
                    depth,
                })
            })
            .collect::<Vec<_>>();
        identities.sort_by_key(|identity| std::cmp::Reverse(identity.depth));
        Ok(identities)
    }

    /// Filter `identities` down to those still alive in an already-refreshed
    /// `system`. The `System` must be one [`refresh_known_processes`] just
    /// produced: a zombie is only distinguishable from a running process on a
    /// `System` that has never seen the PID before (see that function's note).
    fn survivors_in(
        system: &System,
        identities: &[TestDaemonProcessIdentity],
    ) -> Vec<TestDaemonProcessIdentity> {
        identities
            .iter()
            .copied()
            .filter(|identity| {
                system.process(SysPid::from_u32(identity.pid)).is_some_and(|process| {
                    process.start_time() == identity.start_time
                        && process.status() != ProcessStatus::Zombie
                })
            })
            .collect()
    }

    fn signal(identities: &[TestDaemonProcessIdentity], signal: ProcessSignal) {
        let system = refresh_known_processes(identities);
        for identity in identities {
            let Some(process) = system.process(SysPid::from_u32(identity.pid)) else {
                continue;
            };
            if process.start_time() != identity.start_time
                || process.status() == ProcessStatus::Zombie
            {
                continue;
            }
            let _ = process.kill_with(signal);
        }
    }

    fn wait_for_exit(
        identities: &[TestDaemonProcessIdentity],
        timeout: Duration,
    ) -> Vec<TestDaemonProcessIdentity> {
        let deadline = Instant::now() + timeout;
        loop {
            let system = refresh_known_processes(identities);
            let survivors = Self::survivors_in(&system, identities);
            if survivors.is_empty() || Instant::now() >= deadline {
                return survivors;
            }
            std::thread::sleep(TEST_DAEMON_POLL_INTERVAL);
        }
    }

    fn terminate_snapshot(identities: &[TestDaemonProcessIdentity]) -> Result<()> {
        Self::signal(identities, ProcessSignal::Term);
        let survivors = Self::wait_for_exit(identities, TEST_DAEMON_GRACE_PERIOD);
        if survivors.is_empty() {
            return Ok(());
        }

        Self::signal(&survivors, ProcessSignal::Kill);
        let survivors = Self::wait_for_exit(&survivors, TEST_DAEMON_GRACE_PERIOD);
        if !survivors.is_empty() {
            anyhow::bail!(
                "owned test daemon process tree did not terminate: {:?}",
                survivors.iter().map(|identity| identity.pid).collect::<Vec<_>>()
            );
        }
        Ok(())
    }

    /// Terminate and verify the optional daemon namespace belonging to this identity.
    ///
    /// An empty result is valid: direct/in-process test paths need not start a
    /// daemon. If a daemon or client did start, every captured descendant must
    /// be gone and the namespace must remain empty for a quiescence period before
    /// this method reports success.
    pub fn terminate(&self) -> Result<Vec<u32>> {
        let mut captured_pids = BTreeSet::new();
        let mut empty_since = None;
        let mut generations = 0usize;

        loop {
            let identities = self.snapshot_owned_process_tree()?;
            if identities.is_empty() {
                let first_empty = empty_since.get_or_insert_with(Instant::now);
                if first_empty.elapsed() >= TEST_DAEMON_QUIESCENCE_PERIOD {
                    return Ok(captured_pids.into_iter().collect());
                }
                std::thread::sleep(TEST_DAEMON_POLL_INTERVAL);
                continue;
            }

            empty_since = None;
            generations += 1;
            if generations > TEST_DAEMON_MAX_GENERATIONS {
                anyhow::bail!(
                    "owned test daemon namespace kept respawning after {} cleanup generations",
                    TEST_DAEMON_MAX_GENERATIONS
                );
            }
            captured_pids.extend(identities.iter().map(|identity| identity.pid));
            Self::terminate_snapshot(&identities)?;
        }
    }
}

/// Process-local environment scope for a daemon that a test may auto-start.
///
/// Nextest runs each test in its own process, so overriding these variables
/// isolates the daemon from every other test while preserving production's
/// normal auto-daemonization behavior inside the test.
pub struct ScopedTestDaemonEnvironment {
    process: TestDaemonEnvironment,
    original_env: Vec<(&'static str, Option<OsString>)>,
    cleaned: bool,
}

impl ScopedTestDaemonEnvironment {
    /// Install private daemon endpoints in this test process's environment.
    pub fn install(root: &Path, executable: PathBuf) -> Result<Self> {
        let daemon_dir = root.join("test-daemon");
        let socket_dir = daemon_dir.join("sockets");
        std::fs::create_dir_all(&socket_dir)
            .context("create isolated test daemon socket directory")?;

        let pid_file = daemon_dir.join("server.pid");
        let control_socket = daemon_dir.join("control.sock");
        let db_path = daemon_dir.join("daemon.sqlite");
        let original_env = SCOPED_DAEMON_ENV
            .into_iter()
            .map(|key| (key, std::env::var_os(key)))
            .collect::<Vec<_>>();

        std::env::set_var("AH_DAEMON_PID_FILE", &pid_file);
        std::env::set_var("AH_DAEMON_CONTROL_SOCK", &control_socket);
        std::env::set_var("AH_DAEMON_DB_PATH", &db_path);
        std::env::set_var("AH_SOCKET_DIR", &socket_dir);

        Ok(Self {
            process: TestDaemonEnvironment::new(pid_file, control_socket, executable),
            original_env,
            cleaned: false,
        })
    }

    fn restore_environment(&mut self) {
        for (key, value) in self.original_env.drain(..) {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }

    /// Terminate the owned daemon namespace and restore the prior environment.
    pub fn cleanup(&mut self) -> Result<Vec<u32>> {
        let result = self.process.terminate();
        self.restore_environment();
        self.cleaned = result.is_ok();
        result
    }
}

impl Drop for ScopedTestDaemonEnvironment {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        if let Err(error) = self.process.terminate() {
            warn!(%error, "failed to terminate scoped test daemon during drop");
        }
        self.restore_environment();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A process that SIGKILL has already killed, but whose parent has not yet
    /// reaped it, is a zombie — and a zombie counts as terminated. `wait_for_exit`
    /// must report it as gone rather than as a survivor.
    ///
    /// # Regression
    ///
    /// `wait_for_exit` used to build one `System` and refresh it on every poll
    /// tick. sysinfo 0.32's macOS refresh path for an *already known* PID never
    /// re-reads `pbi_status` and never evicts a zombie (its liveness probe is
    /// `kill(pid, 0)`, which succeeds for one), so a process first seen while
    /// running kept reporting a live status forever. Because SIGKILL lands
    /// asynchronously, the poll's first tick reliably caught the target still
    /// running, and the stale status then pinned it as a survivor for the whole
    /// grace period. That surfaced in the `ah-tui` snapshot-indicator harness as
    /// `owned test daemon process tree did not terminate: [<pid>]` for a
    /// descendant that had in fact been killed.
    ///
    /// The kill is deliberately delayed past the first tick: killing beforehand
    /// would let the very first observation see the zombie, which is the one
    /// ordering the old code handled correctly.
    #[test]
    fn wait_for_exit_reports_killed_but_unreaped_child_as_terminated() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn a long-lived child to kill");
        let pid = child.id();

        // Capture the child's identity while it is unambiguously alive.
        let start_time = ah_proc_contain::identity::start_time(pid)
            .expect("spawned child is visible in the process table");
        let identities = vec![TestDaemonProcessIdentity {
            pid,
            start_time,
            depth: 0,
        }];

        // Kill only after `wait_for_exit` has already observed the child alive.
        let kill_identities = identities.clone();
        let killer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            TestDaemonEnvironment::signal(&kill_identities, ProcessSignal::Kill);
        });

        let survivors = TestDaemonEnvironment::wait_for_exit(&identities, Duration::from_secs(5));
        killer.join().expect("signalling thread finished");

        // Reap only now: until this point the killed child was an unreaped
        // zombie, which is exactly the state under test.
        let status = child.wait().expect("reap the killed child");

        assert!(
            survivors.is_empty(),
            "SIGKILLed but unreaped child {pid} (exit {status:?}) was reported as a \
             surviving process; wait_for_exit is reading a stale process status"
        );
    }
}

/// A [`ah_core::task_manager::TaskManager`] that does nothing, for tests of
/// control-socket requests the connection loop or the upstream broker
/// answers without a task manager (credential minting, server connections,
/// elevated remote-session subscriptions).
pub struct NullTaskManager;

#[async_trait::async_trait]
impl ah_core::task_manager::TaskManager for NullTaskManager {
    fn set_mcp_config_path(&self, _mcp_config_path: Option<String>) {}
    fn description(&self) -> &str {
        "none (test)"
    }
    async fn launch_task(
        &self,
        _params: ah_core::task_manager::TaskLaunchParams,
    ) -> ah_core::task_manager::TaskLaunchResult {
        ah_core::task_manager::TaskLaunchResult::Failure {
            error: "none".to_string(),
        }
    }
    async fn save_draft_task(
        &self,
        _draft_id: &str,
        _description: &str,
        _repository: &str,
        _branch: &str,
        _models: &[ah_domain_types::AgentChoice],
    ) -> ah_core::task_manager::SaveDraftResult {
        ah_core::task_manager::SaveDraftResult::Failure {
            error: "none".to_string(),
        }
    }
    async fn stop_task(&self, _task_id: &str) -> ah_core::task_manager::TaskStopResult {
        ah_core::task_manager::TaskStopResult::Failure {
            error: "none".to_string(),
        }
    }
    async fn clear_task(&self, _task_id: &str) -> ah_core::task_manager::TaskStopResult {
        ah_core::task_manager::TaskStopResult::Failure {
            error: "none".to_string(),
        }
    }
    async fn get_initial_tasks(
        &self,
    ) -> (
        Vec<ah_domain_types::TaskInfo>,
        Vec<ah_domain_types::TaskExecution>,
    ) {
        (Vec::new(), Vec::new())
    }
    fn task_events_receiver(
        &self,
        _task_id: &str,
    ) -> tokio::sync::broadcast::Receiver<ah_core::task_manager::SessionEvent> {
        tokio::sync::broadcast::channel(1).1
    }
    fn launch_commands(
        &self,
        _params: &ah_core::task_manager::TaskLaunchParams,
    ) -> Vec<ah_core::task_manager::TaskLaunchCommand> {
        Vec::new()
    }
}
