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

/// Refresh only the already-identified PIDs. `survivors_in` and `signal` consult
/// nothing but `start_time()` and `status()`, both of which are part of the
/// base process record, so a targeted refresh is exactly equivalent to a
/// full-host scan for their purposes — and is O(identities) instead of
/// O(processes on the host). Mirrors the same treatment already applied to
/// `mock_multiplexer::refresh_identity_processes`.
fn refresh_known_processes(system: &mut System, identities: &[TestDaemonProcessIdentity]) {
    let pids = identities
        .iter()
        .map(|identity| SysPid::from_u32(identity.pid))
        .collect::<Vec<_>>();
    if pids.is_empty() {
        return;
    }
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::new(),
    );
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
            // Current auto-daemons use `ah server start` and carry their
            // private PID/control endpoints in the environment. Older test
            // fixtures and payloads use the explicit `daemon serve
            // --daemon-child --pid-file ... --control-sock ...` argv shape.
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
    /// `system`. Taking the `System` by reference rather than building one
    /// internally lets the polling loop in [`Self::wait_for_exit`] reuse a
    /// single instance across iterations instead of rebuilding the process
    /// table on every tick.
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
        let mut system = System::new();
        refresh_known_processes(&mut system, identities);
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
        let mut system = System::new();
        loop {
            refresh_known_processes(&mut system, identities);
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
