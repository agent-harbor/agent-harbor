// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bounded, reported daemon shutdown.
//!
//! `specs/Auto-Daemonization.md` § _Graceful shutdown_ bounds the drain: stop
//! accepting, drain in-flight work for up to 5 s, close recordings, unlink the
//! PID file and the sockets, exit. The shutdown sequence in
//! `daemon::runtime` awaits several subsystems one after another (fleet
//! goodbyes, credential sync, the account-limits workers, the recording
//! uploader, the REST server), and after `run_unified_server` returns the
//! process still has to tear its Tokio runtime down, which waits without bound
//! for every running `spawn_blocking` task. None of those steps had an overall
//! bound, so on a busy host a SIGTERM'd daemon could stay alive for minutes:
//! listeners already closed, PID file sometimes already removed, and a second
//! SIGTERM ignored because the signal handler had been consumed. A hot-upgrade
//! successor waiting for it timed out (issue
//! `2026-10-28-hot-upgrade-handover-times-out-under-load`).
//!
//! [`ShutdownWatchdog`] puts a hard deadline on the whole sequence, including
//! runtime teardown. It runs on its own OS thread (so a wedged runtime cannot
//! starve it), logs every phase with its duration, and when the deadline
//! passes it logs the phase that stalled, releases the PID files and sockets
//! this daemon still owns, and exits the process. Session runners started
//! outside the daemon (terminal launches) are separate processes in their own
//! process groups and reconnect to the next daemon. Sessions the daemon itself
//! launched through its REST executor are bound to its lifetime by design
//! (`ah agent record` with `--task-manager-socket` stops its tree when its
//! parent exits) and end with any daemon exit, graceful or forced, exactly as
//! before this watchdog existed.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tracing::{error, info, warn};

use super::read_pid_file_opt;

/// Default bound on the whole shutdown sequence: the spec's 5 s RPC drain plus
/// the recording uploader's 5 s flush plus slack for the remaining steps and
/// runtime teardown. Override with [`SHUTDOWN_DEADLINE_ENV`].
pub(crate) const DEFAULT_SHUTDOWN_DEADLINE: Duration = Duration::from_secs(15);

/// Seconds the shutdown sequence may take before the watchdog forces the exit.
/// `0` disables the watchdog (diagnostics and tests that model a daemon build
/// without one).
pub(crate) const SHUTDOWN_DEADLINE_ENV: &str = "AH_DAEMON_SHUTDOWN_DEADLINE_SECS";

/// Test hook: stall the shutdown sequence for this many milliseconds, modelling
/// a subsystem that does not finish draining under load.
const TEST_STALL_MS_ENV: &str = "AH_DAEMON_TEST_SHUTDOWN_STALL_MS";
/// Test hook: where to stall — `before-pid-release` (default; the PID file
/// still names this daemon) or `after-pid-release` (PID file and instance lock
/// released, process not yet exited, as when runtime teardown hangs).
const TEST_STALL_PHASE_ENV: &str = "AH_DAEMON_TEST_SHUTDOWN_STALL_PHASE";
/// Test hook: register an `atexit` handler that never returns when shutdown
/// starts, modelling an exit handler that wedges (a library cleanup waiting on
/// a lock another thread holds). The daemon must still exit.
const TEST_HANG_IN_EXIT_HANDLER_ENV: &str = "AH_DAEMON_TEST_HANG_IN_EXIT_HANDLER";

/// Where [`ShutdownWatchdog::test_stall_if_requested`] is being called from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StallPoint {
    BeforePidRelease,
    AfterPidRelease,
}

impl StallPoint {
    fn env_name(self) -> &'static str {
        match self {
            Self::BeforePidRelease => "before-pid-release",
            Self::AfterPidRelease => "after-pid-release",
        }
    }
}

/// The endpoints the watchdog releases when it forces the exit. PID files are
/// removed only while they still name this process; sockets only while the
/// main PID file still names it (once it does not, a successor may already be
/// bound at the same paths).
#[derive(Debug, Clone, Default)]
pub(crate) struct OwnedEndpoints {
    pub owner_pid: u32,
    pub pid_file: PathBuf,
    pub extra_pid_files: Vec<PathBuf>,
    pub sockets: Vec<PathBuf>,
}

struct PhaseState {
    name: &'static str,
    entered: Instant,
}

/// See the module documentation.
pub(crate) struct ShutdownWatchdog {
    started: Instant,
    phase: Arc<Mutex<PhaseState>>,
}

impl ShutdownWatchdog {
    /// Start the watchdog for a shutdown that begins now, with the deadline
    /// from [`SHUTDOWN_DEADLINE_ENV`] (default [`DEFAULT_SHUTDOWN_DEADLINE`]).
    /// `exit_code` is the status the watchdog exits with if it fires: 0 for a
    /// shutdown the daemon was asked for, non-zero for one caused by a failure.
    pub(crate) fn arm(reason: &str, endpoints: OwnedEndpoints, exit_code: i32) -> Self {
        let deadline = super::handover::duration_secs_from_env(
            SHUTDOWN_DEADLINE_ENV,
            DEFAULT_SHUTDOWN_DEADLINE,
        );
        Self::arm_with_deadline(reason, endpoints, deadline, exit_code)
    }

    fn arm_with_deadline(
        reason: &str,
        endpoints: OwnedEndpoints,
        deadline: Duration,
        exit_code: i32,
    ) -> Self {
        let started = Instant::now();
        let phase = Arc::new(Mutex::new(PhaseState {
            name: "stop-accepting",
            entered: started,
        }));
        info!(
            reason,
            deadline_ms = deadline.as_millis() as u64,
            "daemon shutdown started"
        );
        test_hang_in_exit_handler_if_requested();
        if deadline.is_zero() {
            warn!("daemon shutdown watchdog disabled by {SHUTDOWN_DEADLINE_ENV}=0");
        } else {
            let phase = Arc::clone(&phase);
            let spawned = std::thread::Builder::new()
                .name("ah-shutdown-watchdog".into())
                .spawn(move || {
                    std::thread::sleep(deadline);
                    let (name, in_phase) = phase
                        .lock()
                        .map(|p| (p.name, p.entered.elapsed()))
                        .unwrap_or(("unknown", Duration::ZERO));
                    error!(
                        stalled_phase = name,
                        phase_elapsed_ms = in_phase.as_millis() as u64,
                        shutdown_elapsed_ms = started.elapsed().as_millis() as u64,
                        deadline_ms = deadline.as_millis() as u64,
                        "daemon shutdown exceeded its drain deadline; releasing the PID file and sockets and exiting without finishing it"
                    );
                    // Also straight to stderr: the daemon log is written by a
                    // non-blocking appender whose buffer `exit` does not flush.
                    {
                        use std::io::Write as _;
                        let _ = writeln!(
                            std::io::stderr().lock(),
                            "ah daemon: shutdown exceeded its drain deadline of {deadline:?} in phase {name} (phase {in_phase:?}, shutdown {:?}); exiting without finishing it",
                            started.elapsed()
                        );
                    }
                    release_owned_endpoints(&endpoints);
                    // Give the log appender a moment to drain its buffer.
                    std::thread::sleep(Duration::from_millis(250));
                    // Exit 0 for a shutdown the daemon was asked for: it was
                    // asked to stop and has stopped, and a non-zero status
                    // would make a restarting supervisor (launchd KeepAlive,
                    // systemd Restart=on-failure) start a second daemon racing
                    // a hot-upgrade successor. A shutdown caused by a failure
                    // keeps its failing status.
                    exit_now(exit_code);
                });
            if let Err(err) = spawned {
                warn!(%err, "could not start the shutdown watchdog; shutdown is unbounded");
            }
        }
        Self { started, phase }
    }

    /// Enter `name`, logging how long the previous phase took.
    pub(crate) fn phase(&self, name: &'static str) {
        if let Ok(mut state) = self.phase.lock() {
            info!(
                phase = state.name,
                elapsed_ms = state.entered.elapsed().as_millis() as u64,
                next = name,
                "daemon shutdown phase finished"
            );
            state.name = name;
            state.entered = Instant::now();
        }
    }

    /// Log the end of the in-function shutdown sequence. Runtime teardown
    /// follows and stays under the watchdog.
    pub(crate) fn finished(&self) {
        self.phase("runtime-teardown");
        info!(
            elapsed_ms = self.started.elapsed().as_millis() as u64,
            "daemon shutdown sequence complete; tearing the runtime down"
        );
    }

    /// Test hook, inert unless [`TEST_STALL_MS_ENV`] is set: block this
    /// thread at `point`, modelling a drain step that does not finish. A
    /// blocking sleep on purpose — it also models a wedged runtime.
    pub(crate) fn test_stall_if_requested(&self, point: StallPoint) {
        let Some(ms) =
            std::env::var(TEST_STALL_MS_ENV).ok().and_then(|raw| raw.parse::<u64>().ok())
        else {
            return;
        };
        let wanted = std::env::var(TEST_STALL_PHASE_ENV)
            .unwrap_or_else(|_| StallPoint::BeforePidRelease.env_name().to_string());
        if wanted != point.env_name() {
            return;
        }
        self.phase(match point {
            StallPoint::BeforePidRelease => "test-stall-before-pid-release",
            StallPoint::AfterPidRelease => "test-stall-after-pid-release",
        });
        warn!(
            ms,
            point = point.env_name(),
            "test hook: stalling daemon shutdown"
        );
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// End the process at once, running no exit handlers.
///
/// The watchdog fires because the shutdown is stuck, and the stuck step may be
/// the process's own `exit`: glibc's `exit` runs every `atexit` handler under
/// a process-wide lock, so when one handler wedges (a library cleanup waiting
/// on a lock a stuck thread holds), a second `exit` from this thread blocks on
/// that lock and the daemon never exits, with its PID file and instance lock
/// already released. `_exit` takes no lock and runs no handler
/// (<https://man7.org/linux/man-pages/man2/_exit.2.html>); the endpoints were
/// released and the log given its moment to drain above. What it skips beyond
/// `std::process::exit` is C `atexit`/ELF fini handlers and C `FILE*` buffers
/// (and coverage dumps of an instrumented build). On Windows the process ends
/// with `std::process::exit` (`ExitProcess`), which can still wedge in DLL
/// detach; that is not covered here.
fn exit_now(code: i32) -> ! {
    #[cfg(unix)]
    {
        // SAFETY: `_exit` takes an integer and never returns.
        unsafe { libc::_exit(code) }
    }
    #[cfg(not(unix))]
    {
        std::process::exit(code)
    }
}

/// See [`TEST_HANG_IN_EXIT_HANDLER_ENV`]. Inert unless it is set to `1`.
fn test_hang_in_exit_handler_if_requested() {
    if std::env::var(TEST_HANG_IN_EXIT_HANDLER_ENV).as_deref() != Ok("1") {
        return;
    }
    #[cfg(unix)]
    {
        extern "C" fn hang_forever() {
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
        warn!("test hook: registering an exit handler that never returns");
        // SAFETY: `hang_forever` is a plain `extern "C" fn()` with no
        // captured state, as `atexit` requires.
        unsafe {
            libc::atexit(hang_forever);
        }
    }
}

fn release_owned_endpoints(endpoints: &OwnedEndpoints) {
    let still_named = read_pid_file_opt(&endpoints.pid_file)
        .ok()
        .flatten()
        .is_some_and(|pf| pf.pid == endpoints.owner_pid);
    if still_named {
        for socket in &endpoints.sockets {
            remove_if_present(socket);
        }
    }
    for path in std::iter::once(&endpoints.pid_file).chain(endpoints.extra_pid_files.iter()) {
        let owned = read_pid_file_opt(path)
            .ok()
            .flatten()
            .is_some_and(|pf| pf.pid == endpoints.owner_pid);
        if owned {
            remove_if_present(path);
        }
    }
}

fn remove_if_present(path: &std::path::Path) {
    // A Windows named pipe has no filesystem entry to unlink.
    if cfg!(windows) && path.to_string_lossy().starts_with(r"\\.\pipe\") {
        return;
    }
    if let Err(err) = std::fs::remove_file(path) {
        if err.kind() != std::io::ErrorKind::NotFound {
            warn!(path = %path.display(), %err, "watchdog could not remove a daemon endpoint");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_server::pidfile::{DaemonPidFile, write_pid_file_atomic};

    fn pid_file_for(path: &std::path::Path, pid: u32) -> DaemonPidFile {
        DaemonPidFile {
            pid,
            version: "test".into(),
            started_at: "now".into(),
            control_sock: path.with_extension("sock"),
            rest: None,
            fleet: None,
            acp_sock: None,
            task_manager_sock: None,
            build: None,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn release_removes_only_endpoints_this_daemon_still_owns() {
        let dir = tempfile::tempdir().unwrap();
        let pid_path = dir.path().join("server.pid");
        let legacy = dir.path().join("daemon.pid");
        let sock = dir.path().join("control.sock");
        write_pid_file_atomic(&pid_path, &pid_file_for(&pid_path, 111)).unwrap();
        write_pid_file_atomic(&legacy, &pid_file_for(&legacy, 222)).unwrap();
        std::fs::write(&sock, b"").unwrap();
        release_owned_endpoints(&OwnedEndpoints {
            owner_pid: 111,
            pid_file: pid_path.clone(),
            extra_pid_files: vec![legacy.clone()],
            sockets: vec![sock.clone()],
        });
        assert!(!pid_path.exists(), "own PID file must be released");
        assert!(!sock.exists(), "own socket must be released");
        assert!(
            legacy.exists(),
            "a PID file naming another daemon must be kept"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn sockets_are_kept_once_a_successor_owns_the_pid_file() {
        let dir = tempfile::tempdir().unwrap();
        let pid_path = dir.path().join("server.pid");
        let sock = dir.path().join("control.sock");
        write_pid_file_atomic(&pid_path, &pid_file_for(&pid_path, 999)).unwrap();
        std::fs::write(&sock, b"").unwrap();
        release_owned_endpoints(&OwnedEndpoints {
            owner_pid: 111,
            pid_file: pid_path.clone(),
            extra_pid_files: vec![],
            sockets: vec![sock.clone()],
        });
        assert!(pid_path.exists());
        assert!(sock.exists(), "a successor's socket must never be unlinked");
    }
}
