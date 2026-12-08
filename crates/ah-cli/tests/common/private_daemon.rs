// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon namespace of a test's own, for commands that run as daemon-backed
//! workflow tasks (`ah review changes|codebase`, `ah implement`).
//!
//! Such a command auto-starts the local daemon it needs, and the daemon
//! launches the run's agents with the environment it was started with. Left to
//! the test runner's environment, the command would adopt — or, on a version
//! mismatch, terminate and replace — whatever daemon the suite or the developer
//! is running, and judge one test by another's agents. So every endpoint and
//! state path the daemon resolves is pointed inside `home`, the REST port is
//! chosen by the operating system, and the endpoint aliases a runner may export
//! are removed. Nor may the host's managed configuration file reach it (see
//! [`PrivateDaemon::configure`]).
//!
//! Paths stay short: the control socket must fit `SUN_LEN`.
//!
//! # No real provider
//!
//! A daemon's account limits scheduler refreshes a stale account with no
//! flag, sending the account's credential to the provider's usage endpoint.
//! Every namespace therefore sets `AH_ACCOUNT_LIMITS_TEST_LOOPBACK_ONLY=1`, which
//! confines those calls to loopback in every build of `ah`
//! (`specs/Account-Limits-Dashboard.md` § Tests and fixtures). The
//! `test-support` gate alone is not enough: it is compiled in, and the `ah`
//! a test runs is the shared `target/debug/ah`, which a plain
//! `cargo build -p ah-cli` replaces with a build that calls the real origins.
//!
//! # Outliving the test
//!
//! The daemon a command auto-starts is detached (`setsid()`, no idle
//! timeout), so it is neither a child nor in the process group of the test
//! that caused it, and [`PrivateDaemon`]'s `Drop` is what stops it. A test
//! process ended by a signal runs no destructor: cargo-nextest ends a test
//! that overruns its `slow-timeout` with `SIGTERM` to the test's process
//! group and `SIGKILL` after the grace period, and Ctrl-C sends `SIGINT`. One
//! such daemon ran for a week after its test (the issue
//! `issues/2026-11-01-a-killed-ah-cli-test-leaves-its-private-daemon-running-indefinitely.org`,
//! closed by this watchdog). So on Unix every namespace also runs an owner watchdog
//! ([`owner_watchdog_script`]) in a process group of its own, which the
//! runner's group signal does not reach: once the test process is gone, it
//! stops the daemon the namespace's pid file names. It is the pattern of
//! `private_tmux.rs`'s owner watchdog, for a server the test cannot attach a
//! job to. `tests/private_daemon_owner_death.rs` kills a holder of a
//! namespace with `SIGKILL` and checks that its daemon goes too. On Windows
//! there is no watchdog, and `Drop` terminates the daemon and the processes it
//! started (`stop_windows_daemon`); a test process killed outright still
//! leaves its daemon running there.

#![allow(dead_code)] // each test binary uses the part it needs

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Endpoint aliases that would point a run at a daemon it did not start.
pub const INHERITED_DAEMON_ENDPOINTS: &[&str] = &[
    "AH_ACP_TEST_INPROC_DAEMON",
    "AH_DAEMON_CLIENT_NO_AUTOSPAWN",
    "AH_DAEMON_INPROC",
    "AH_DAEMON_PAYLOAD_ROOT",
    "AH_DAEMON_SOCKET",
    "AH_DAEMON_URL",
    "AH_FLEET_URL",
    "AH_NOTIFICATION_SOCKET",
    "AH_REMOTE_SERVER",
    "AH_REST_BASE_URL",
    "AH_REST_BEARER",
    "AH_REST_TOKEN",
    "AH_SDK_BASE_URL",
    "AH_SDK_TOKEN",
    "AH_TASK_MANAGER_SOCKET",
];

/// The daemon's pid file, under `home` (`AH_DAEMON_PID_FILE`).
const PID_FILE_NAME: &str = "server.pid";

/// A daemon namespace rooted at `home`, whose daemon (if a run started one) is
/// stopped when this is dropped, or by its owner watchdog once the test
/// process is gone (see the module documentation).
pub struct PrivateDaemon {
    home: PathBuf,
    /// The owner watchdog, the leader of a process group of its own; `None`
    /// off Unix, where only `Drop` stops the daemon.
    watchdog: Option<std::process::Child>,
}

impl PrivateDaemon {
    /// The namespace rooted at `home`, watched by an owner watchdog (Unix)
    /// until it is dropped.
    pub fn new(home: impl Into<PathBuf>) -> Self {
        let home = home.into();
        let watchdog = spawn_owner_watchdog(&home, &home.join(PID_FILE_NAME));
        Self { home, watchdog }
    }

    /// Where the namespace's daemon and commands keep their keys: the
    /// chat-history master key and the daemon key are injected here
    /// (`ah_local_db::TEST_INJECTED_KEYS_DIR_ENV`), so no process of the
    /// namespace reads or creates the host's OS keychain entries.
    pub fn injected_keys_dir(&self) -> PathBuf {
        self.home.join("test-keys")
    }

    /// The namespace's root (`AH_HOME`).
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Where the daemon records its pid.
    pub fn pid_file(&self) -> PathBuf {
        self.home.join(PID_FILE_NAME)
    }

    /// The daemon's log.
    pub fn log_file(&self) -> PathBuf {
        self.home.join("daemon.log")
    }

    /// Point `command` at this namespace's daemon, and at the `ah` binary the
    /// daemon launches its sessions with. Leaves `AH_DAEMON_DB_PATH`, `AH_BIN`,
    /// `XDG_STATE_HOME` and `AH_MANAGED_CONFIG` to the caller when it already
    /// chose them; otherwise pins the database and the state root inside
    /// `home`, the binary to this build's `ah`, and the managed configuration
    /// to a file that does not exist.
    pub fn configure(&self, command: &mut Command) {
        for key in INHERITED_DAEMON_ENDPOINTS {
            command.env_remove(key);
        }
        let sockets = self.home.join("s");
        let _ = std::fs::create_dir_all(&sockets);
        let chosen =
            |name: &str| command.get_envs().any(|(key, value)| key == name && value.is_some());
        let (pinned_database, pinned_bin, pinned_state, pinned_keys, pinned_managed) = (
            chosen("AH_DAEMON_DB_PATH"),
            chosen("AH_BIN"),
            chosen("XDG_STATE_HOME"),
            chosen(ah_local_db::TEST_INJECTED_KEYS_DIR_ENV),
            chosen(ah_test_private_daemon::MANAGED_CONFIG_ENV),
        );
        // Keys come from the namespace, never from the host's OS keychain
        // (`specs/Encrypted-Chat-History-Database.md` § "Keys in tests").
        if !pinned_keys {
            command.env(
                ah_local_db::TEST_INJECTED_KEYS_DIR_ENV,
                self.injected_keys_dir(),
            );
        }
        if !pinned_database {
            command.env("AH_DAEMON_DB_PATH", self.home.join("daemon.sqlite"));
        }
        // The daemon's enrollment reconciler keeps its registry under
        // `$XDG_STATE_HOME/agent-harbor/enrollment-daemon` (else
        // `~/.local/state/…`), which `AH_HOME` does not move.
        if !pinned_state {
            let state_home = self.home.join("xdg-state");
            let _ = std::fs::create_dir_all(&state_home);
            command.env("XDG_STATE_HOME", state_home);
        }
        // The host's managed file (`/etc/agent-harbor/users/<account>.toml`)
        // is not under `home`; one that declares a server to enroll in would
        // have this namespace's daemon dial that real server. Point the
        // variable at a file that does not exist, so no managed layer loads
        // (`ah_test_private_daemon::no_managed_config` says why it must not
        // exist), unless the case names a managed file of its own.
        if !pinned_managed {
            ah_test_private_daemon::apply_env(
                command,
                &[ah_test_private_daemon::no_managed_config(&self.home)],
            );
        }
        // A case about WHICH `ah` runs names its own.
        if !pinned_bin {
            command.env("AH_BIN", ah_binary());
        }
        command
            .env("AH_HOME", &self.home)
            .env("AH_DAEMON_PID_FILE", self.pid_file())
            .env("AH_DAEMON_CONTROL_SOCK", self.home.join("d.sock"))
            .env("AH_SOCKET_DIR", &sockets)
            .env("AH_LOG_FILE", self.log_file())
            .env("AH_RECORDINGS_DIR", self.home.join("recordings"))
            .env("AH_REST_HOST", "127.0.0.1")
            .env("AH_REST_PORT", "0")
            .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
            // No test daemon reaches a real provider, whichever `ah` binary
            // runs: the `test-support` gate is compiled in, and the shared
            // `target/debug/ah` may have been replaced by a build without it
            // (`ah_account_limits::api_collectors::LOOPBACK_ONLY_ENV`).
            .env(ah_account_limits::api_collectors::LOOPBACK_ONLY_ENV, "1");
    }

    /// Stop the daemon this namespace started, if it did and it is still
    /// running. The PID file outlives its daemon (an earlier `stop`, or a
    /// teardown that already killed it), so its PID is acted on only while it
    /// names this namespace's daemon: a test kills only the PIDs it started,
    /// never one reused since. On Unix with `SIGTERM`, its graceful shutdown,
    /// then `SIGKILL` after five seconds, each only while
    /// [`is_namespace_daemon`]; on Windows by terminating it and every process
    /// it started, after the same check made while its PID is pinned
    /// (`stop_windows_daemon`).
    pub fn stop(&self) {
        let Ok(raw) = std::fs::read_to_string(self.pid_file()) else {
            return;
        };
        let pid = serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|record| record.get("pid").and_then(serde_json::Value::as_u64))
            .or_else(|| raw.trim().parse::<u64>().ok());
        let Some(pid) = pid else {
            return;
        };
        #[cfg(unix)]
        {
            if !is_namespace_daemon(pid, &self.home) {
                return;
            }
            let signal = |args: &[String]| {
                Command::new("kill")
                    .args(args)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success())
            };
            signal(&[pid.to_string()]);
            // Checked again before every later signal: once the daemon has exited
            // (its environment then reads empty, so a zombie no longer matches
            // either) its PID may be reused, and the new process is left alone.
            for _ in 0..100 {
                if !is_namespace_daemon(pid, &self.home)
                    || !signal(&["-0".to_string(), pid.to_string()])
                {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if is_namespace_daemon(pid, &self.home) {
                signal(&["-9".to_string(), pid.to_string()]);
            }
        }
        #[cfg(windows)]
        if let Ok(pid) = u32::try_from(pid) {
            stop_windows_daemon(pid, &self.home);
        }
    }
}

impl PrivateDaemon {
    /// Stop every process still running in this namespace, and return their
    /// PIDs: each process whose environment holds exactly `AH_HOME=<home>`
    /// (what [`PrivateDaemon::configure`] sets, and what every process an
    /// `ah` of the namespace starts inherits), whatever its pid file or
    /// command line says. `SIGTERM` first, then `SIGKILL` to those still
    /// there after three seconds, each re-checked against the environment
    /// just before it is sent, so a PID reused meanwhile is left alone. This
    /// test process is never one of them.
    ///
    /// [`PrivateDaemon::stop`] reaches only the daemon its pid file names. A
    /// daemon a launch auto-started near the end of a test (on a loaded host
    /// one took twelve seconds to write its pid file) has none yet when the
    /// test tears down, and outlived every `workspace_tools_e2e` run: the
    /// namespace is scanned again until it has stayed empty for `quiet`, or
    /// `deadline` has passed.
    ///
    /// Linux and macOS (the environment is read as [`is_namespace_daemon`]
    /// reads it, the candidates listed from `/proc` on Linux and from one
    /// `ps -A -E` listing on macOS); elsewhere it reaps nothing.
    pub fn reap_namespace(
        &self,
        quiet: std::time::Duration,
        deadline: std::time::Duration,
    ) -> Vec<u64> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::time::{Duration, Instant};
            let own = u64::from(std::process::id());
            let members = || -> Vec<u64> {
                candidate_pids(&self.home)
                    .into_iter()
                    .filter(|pid| *pid != own && is_namespace_daemon(*pid, &self.home))
                    .collect()
            };
            let signal = |name: &str, pid: u64| {
                let _ = Command::new("kill")
                    .args([name, &pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            };
            let until = Instant::now() + deadline;
            let mut reaped = Vec::new();
            let mut empty_since: Option<Instant> = None;
            while Instant::now() < until {
                let pids = members();
                if pids.is_empty() {
                    if empty_since.get_or_insert_with(Instant::now).elapsed() >= quiet {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
                empty_since = None;
                for pid in &pids {
                    if is_namespace_daemon(*pid, &self.home) {
                        signal("-TERM", *pid);
                    }
                }
                let grace = Instant::now() + Duration::from_secs(3);
                while Instant::now() < grace
                    && pids.iter().any(|pid| is_namespace_daemon(*pid, &self.home))
                {
                    std::thread::sleep(Duration::from_millis(100));
                }
                for pid in &pids {
                    if is_namespace_daemon(*pid, &self.home) {
                        signal("-KILL", *pid);
                    }
                }
                reaped.extend(pids);
            }
            reaped
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (quiet, deadline);
            Vec::new()
        }
    }
}

/// The PIDs [`PrivateDaemon::reap_namespace`] checks with
/// [`is_namespace_daemon`]. Linux: every numeric entry of `/proc`.
#[cfg(target_os = "linux")]
fn candidate_pids(_home: &Path) -> Vec<u64> {
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u64>().ok())
        .collect()
}

/// The PIDs [`PrivateDaemon::reap_namespace`] checks with
/// [`is_namespace_daemon`]. macOS has no `/proc`, and a `ps -E` per process
/// would start hundreds of `ps` on every scan, so one listing,
/// `ps -A -E -ww -o pid=,command=` (`ps(1)`: `-E` appends the environment,
/// which macOS shows only for the caller's own processes), names the
/// processes whose environment holds `AH_HOME=<home>`; each is checked again
/// before it is signalled.
#[cfg(target_os = "macos")]
fn candidate_pids(home: &Path) -> Vec<u64> {
    use ah_process_output::ReliableOutput as _;
    let wanted = format!("AH_HOME={}", home.display());
    let Ok(output) = Command::new("ps")
        .args(["-A", "-E", "-ww", "-o", "pid=,command="])
        .reliable_output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim_start().split_once(char::is_whitespace)?;
            holds_environment_entry(&format!(" {rest}"), &wanted)
                .then(|| pid.parse::<u64>().ok())
                .flatten()
        })
        .collect()
}

/// Stop the Windows daemon `pid` of the namespace `home`, with every process
/// it started.
///
/// There is no graceful stop to ask for. The daemon's shutdown arm answers
/// console control events (`ShutdownSignals` in
/// `crates/ah-cli/src/daemon/runtime.rs`), but an auto-started daemon is
/// spawned `DETACHED_PROCESS` (`crates/ah-server/src/spawn.rs`): it has no
/// console, and `GenerateConsoleCtrlEvent` reaches only processes sharing
/// the caller's. The POSIX `kill` this used to run is not a Windows command,
/// so every such daemon outlived its test.
///
/// The pid is taken from the namespace's pid file, so before anything is
/// terminated it is opened ([`PinnedProcess`]: while the handle is open,
/// Windows gives the pid to no other process) and checked as the owner
/// watchdog and `is_namespace_daemon` check it on Unix: it is this
/// namespace's daemon only when its environment holds exactly
/// `AH_HOME=<home>`, which [`PrivateDaemon::configure`] sets and the
/// auto-daemonization spawner passes on. A pid the system has since given to
/// another process, or one whose environment cannot be read, is left alone.
/// The daemon is then terminated through that handle, and its descendants
/// after it ([`terminate_windows_tree`]).
#[cfg(windows)]
fn stop_windows_daemon(pid: u32, home: &Path) {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    let Some(daemon) = PinnedProcess::open(pid) else {
        return;
    };
    // Read while the pid is pinned, so the environment is the pinned
    // process's. An environment that cannot be read is empty here.
    let mut system = System::new();
    // Test support: reads a pinned process's environment, and the namespace's whole table, on every platform (RA-M6).
    #[allow(clippy::disallowed_methods)]
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[Pid::from_u32(pid)]),
        true,
        ProcessRefreshKind::new().with_environ(UpdateKind::Always),
    );
    let mut marker = std::ffi::OsString::from("AH_HOME=");
    marker.push(home);
    let owned = system
        .process(Pid::from_u32(pid))
        .is_some_and(|process| process.environ().contains(&marker));
    if !owned {
        return;
    }
    terminate_windows_tree(daemon, &running_processes_with_parents);
}

/// A process held open (`PROCESS_TERMINATE`, `SYNCHRONIZE`,
/// `PROCESS_QUERY_LIMITED_INFORMATION`): while the handle is open, Windows
/// gives its pid to no other process, so whatever is decided about the pid
/// holds for this process, and terminating it through the handle can reach no
/// other.
#[cfg(windows)]
pub struct PinnedProcess {
    pid: u32,
    handle: std::os::windows::io::OwnedHandle,
    /// Its creation time (`GetProcessTimes`), in 100 ns units since 1601.
    created: u64,
}

#[cfg(windows)]
impl PinnedProcess {
    /// Open `pid`. `None` when it is not running, cannot be opened, or is the
    /// System Idle process, the System process or this test process, which
    /// are never terminated.
    pub fn open(pid: u32) -> Option<Self> {
        use std::os::windows::io::FromRawHandle as _;
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            PROCESS_TERMINATE,
        };

        if pid <= 4 || pid == std::process::id() {
            return None;
        }
        // SAFETY: plain FFI call; a null handle is checked below.
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        if raw.is_null() {
            return None;
        }
        // SAFETY: `raw` is a process handle this call opened and nothing
        // else owns.
        let handle = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(raw) };
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: `raw` is open (owned by `handle`) and the out-pointers are
        // valid for the call.
        let ok = unsafe { GetProcessTimes(raw, &mut created, &mut exited, &mut kernel, &mut user) };
        if ok == 0 {
            return None;
        }
        Some(Self {
            pid,
            handle,
            created: (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Its creation time (`GetProcessTimes`), in 100 ns units since 1601.
    pub fn created(&self) -> u64 {
        self.created
    }

    /// Whether it has exited.
    pub fn has_exited(&self) -> bool {
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;

        // SAFETY: the handle is open for as long as `self` is.
        unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) == WAIT_OBJECT_0 }
    }

    /// Terminate it, and wait until it has exited or `deadline` has passed.
    fn terminate(&self, deadline: std::time::Instant) {
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::System::Threading::{TerminateProcess, WaitForSingleObject};

        let raw = self.handle.as_raw_handle();
        let wait = deadline.saturating_duration_since(std::time::Instant::now());
        let wait = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: `raw` is open for as long as `self` is. A process that has
        // already exited fails `TerminateProcess` harmlessly.
        unsafe {
            TerminateProcess(raw, 1);
            WaitForSingleObject(raw, wait);
        }
    }
}

/// Whether a process created at `child_created` can be a child of the process
/// created at `parent_created` (both `GetProcessTimes`, 100 ns units). A
/// process records its parent's pid when it is created, so one created before
/// (or at the same instant as) the current holder of that pid is a child of
/// the pid's former owner: only one created strictly later can be the
/// holder's.
#[cfg(windows)]
pub fn created_after_parent(child_created: u64, parent_created: u64) -> bool {
    child_created > parent_created
}

/// Every running process's pid and its parent's pid, as the system reports
/// them now.
#[cfg(windows)]
pub fn running_processes_with_parents() -> Vec<(u32, u32)> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

    let mut system = System::new();
    // Test support: reads a pinned process's environment, and the namespace's whole table, on every platform (RA-M6).
    #[allow(clippy::disallowed_methods)]
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::new());
    system
        .processes()
        .iter()
        .filter_map(|(pid, process)| Some((pid.as_u32(), process.parent()?.as_u32())))
        .collect()
}

/// Terminate `root` and then its descendants, as `processes` (pid, parent
/// pid) reports them, each through a handle held from before it is judged
/// until all are done. Each is waited for (up to ten seconds in all) before
/// its own children are looked for, so that none starts another unseen.
///
/// A process is taken as a child of a terminated tree member when, after it
/// has been opened ([`PinnedProcess::open`]: its pid can no longer pass to
/// another process), `processes` still names that member as its parent, and
/// it was created strictly after that member ([`created_after_parent`]).
/// Every tree member stays open until the end, so its pid is not reused
/// either. Creation times are compared at the full resolution
/// `GetProcessTimes` reports.
#[cfg(windows)]
pub fn terminate_windows_tree(root: PinnedProcess, processes: &dyn Fn() -> Vec<(u32, u32)>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    root.terminate(deadline);
    let mut tree = vec![root];
    let mut next = 0;
    while next < tree.len() {
        let (parent_pid, parent_created) = (tree[next].pid, tree[next].created);
        next += 1;
        let candidates: Vec<PinnedProcess> = processes()
            .into_iter()
            .filter(|&(pid, parent)| {
                parent == parent_pid && !tree.iter().any(|member| member.pid == pid)
            })
            .filter_map(|(pid, _)| PinnedProcess::open(pid))
            .collect();
        if candidates.is_empty() {
            continue;
        }
        // Read again now that the candidates are open: before, a pid could
        // have passed to another process.
        let now = processes();
        for child in candidates {
            let still_its_child =
                now.iter().any(|&(pid, parent)| pid == child.pid && parent == parent_pid);
            if still_its_child && created_after_parent(child.created, parent_created) {
                child.terminate(deadline);
                tree.push(child);
            }
        }
    }
}

impl Drop for PrivateDaemon {
    fn drop(&mut self) {
        self.stop();
        if let Some(mut watchdog) = self.watchdog.take() {
            // Its whole group: the watchdog's `sleep` as well as its shell.
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{}", watchdog.id())])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = watchdog.kill();
            let _ = watchdog.wait();
        }
    }
}

/// Whether `pid` is the daemon of the namespace rooted at `home`: its
/// environment holds `AH_HOME=<home>`, as [`owner_watchdog_script`] checks
/// (`/proc/<pid>/environ` on Linux, `ps -E` on macOS). A process whose
/// environment cannot be read is not taken for the daemon.
#[cfg(unix)]
fn is_namespace_daemon(pid: u64, home: &Path) -> bool {
    let wanted = format!("AH_HOME={}", home.display());
    if let Ok(environ) = std::fs::read(format!("/proc/{pid}/environ")) {
        return environ.split(|byte| *byte == 0).any(|entry| entry == wanted.as_bytes());
    }
    if cfg!(target_os = "linux") {
        return false;
    }
    use ah_process_output::ReliableOutput as _;
    Command::new("ps")
        .args(["-E", "-ww", "-o", "command=", "-p", &pid.to_string()])
        .reliable_output()
        .is_ok_and(|output| {
            output.status.success()
                && holds_environment_entry(&String::from_utf8_lossy(&output.stdout), &wanted)
        })
}

/// Whether `ps -E` output (the command line followed by the environment,
/// space-separated, with no quoting) holds the entry `wanted`, a whole
/// `NAME=value` that may itself contain spaces: an occurrence preceded by a
/// space and followed by whitespace or the end, so `AH_HOME=/a/b` does not
/// match `AH_HOME=/a/bc`.
#[cfg(unix)]
fn holds_environment_entry(ps_output: &str, wanted: &str) -> bool {
    let line = ps_output.trim_end();
    line.match_indices(wanted).any(|(at, _)| {
        let before_ok = line[..at].ends_with(' ');
        let after_ok = line[at + wanted.len()..].chars().next().is_none_or(char::is_whitespace);
        before_ok && after_ok
    })
}

/// The owner watchdog's `sh` program, run as
/// `sh -c <script> ah-daemon-watchdog <owner pid> <AH_HOME> <pid file>`.
///
/// It polls the owner (the test process) once a second with `kill -0`. Once
/// the owner is gone it reads the daemon's pid from the pid file (the pretty
/// JSON `ah_server::pidfile::DaemonPidFile`, whose top-level `"pid"` member
/// is on a line of its own, or a bare number) and signals that process only
/// if it is this namespace's daemon: its environment holds
/// `AH_HOME=<home>` (`/proc/<pid>/environ` on Linux, `ps -E` on macOS),
/// which [`PrivateDaemon::configure`] sets and the auto-daemonization
/// spawner passes on (`configure_detached_daemon_env` in
/// `crates/ah-server/src/spawn.rs`), and which a reused pid does not carry.
/// Then it stops it as [`PrivateDaemon::stop`] does: `SIGTERM`, up to five
/// seconds, `SIGKILL`.
pub fn owner_watchdog_script() -> &'static str {
    r#"owner=$1 home=$2 pidfile=$3
while kill -0 "$owner" 2>/dev/null; do sleep 1; done
[ -r "$pidfile" ] || exit 0
pid=$(sed -n 's/^[[:space:]]*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$pidfile" | head -n 1)
[ -n "$pid" ] || pid=$(tr -d '[:space:]' < "$pidfile")
case $pid in '' | *[!0-9]*) exit 0 ;; esac
if [ -r "/proc/$pid/environ" ]; then
  tr '\000' '\n' < "/proc/$pid/environ" | grep -qxF "AH_HOME=$home" || exit 0
else
  ps -E -ww -o command= -p "$pid" 2>/dev/null | grep -qF "AH_HOME=$home" || exit 0
fi
kill "$pid" 2>/dev/null || exit 0
n=0
while kill -0 "$pid" 2>/dev/null && [ "$n" -lt 50 ]; do sleep 0.1; n=$((n + 1)); done
kill -9 "$pid" 2>/dev/null
exit 0"#
}

/// Start the owner watchdog of the namespace `home` in a process group of
/// its own (see [`owner_watchdog_script`]).
#[cfg(unix)]
fn spawn_owner_watchdog(home: &Path, pid_file: &Path) -> Option<std::process::Child> {
    use std::os::unix::process::CommandExt as _;
    // A namespace whose daemon could outlive the test unwatched is refused:
    // a host without `sh` cannot run these tests' daemons either.
    let watchdog = Command::new("sh")
        .arg("-c")
        .arg(owner_watchdog_script())
        .arg("ah-daemon-watchdog")
        .arg(std::process::id().to_string())
        .arg(home)
        .arg(pid_file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Out of the test's process group, so that the runner's group signal
        // that ends the test does not end the watchdog with it.
        .process_group(0)
        .spawn()
        .expect("spawn the daemon namespace's owner watchdog (sh)");
    Some(watchdog)
}

/// No watchdog off Unix: only `Drop` stops the daemon there.
#[cfg(not(unix))]
fn spawn_owner_watchdog(_home: &Path, _pid_file: &Path) -> Option<std::process::Child> {
    None
}

/// The `ah` binary a namespace runs: the one Cargo built for this test when
/// the including crate is `ah-cli` (`CARGO_BIN_EXE_ah`), else the one the
/// nextest setup script `build-workspace-bin-ah` built and named in
/// `AH_TEST_WORKSPACE_BIN_ah` (another package's test, such as `ah-tui`'s
/// `account_limits_page_hub.rs`).
///
/// `CARGO_BIN_EXE_ah` is honoured only when the including crate is `ah-cli`
/// (`CARGO_PKG_NAME`): `scripts/rust-test-binary-env.sh`, which every test
/// recipe wraps the build in, exports it as `target/debug/ah` for every
/// package, so `option_env!` alone would hand another package's test that
/// path at compile time and bypass the setup script's variable.
///
/// There is no fallback to the workspace's `target/debug/ah`: another
/// package's test run does not rebuild it, so it may be stale or built with
/// other features, and `ah_test_paths::require_workspace_binary` fails
/// naming the fix instead.
pub fn ah_binary() -> PathBuf {
    if env!("CARGO_PKG_NAME") == "ah-cli" {
        if let Some(built) = option_env!("CARGO_BIN_EXE_ah") {
            return PathBuf::from(built);
        }
    }
    ah_test_paths::require_workspace_binary("ah")
}
