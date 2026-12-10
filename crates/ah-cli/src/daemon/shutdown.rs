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
//! launched through its REST executor are bound to its lifetime while their
//! runner is its child (`ah agent record` with `--task-manager-socket` stops
//! its tree when its parent exits) and end with any daemon exit, graceful or
//! forced, exactly as before this watchdog existed. On Linux with a user
//! manager the daemon starts each runner as a transient unit of its own
//! (`specs/Live-Upgrades.md` § Who starts the runner), whose parent is the
//! user manager, so those survive it.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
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

/// The status the watchdog ends a process with that goes on after its daemon
/// (see [`this_process_exits_after_the_daemon`]) when the shutdown is stuck:
/// `EX_SOFTWARE`, so a test that hits it fails instead of passing.
const EMBEDDED_SHUTDOWN_STUCK_EXIT_CODE: i32 = 70;

/// Whether this process ends when the daemon it runs returns
/// ([`this_process_exits_after_the_daemon`]).
static PROCESS_EXITS_AFTER_THE_DAEMON: AtomicBool = AtomicBool::new(false);

/// Declare that this process exits once the daemon it runs returns, as the
/// `ah` binary does. The watchdog then also covers the runtime teardown that
/// follows the shutdown sequence. A process that runs a daemon and goes on
/// (a test, an embedding) does not declare it, and its watchdog is disarmed
/// once the sequence has finished. Before, it fired 15 s after the shutdown
/// began and ended the embedding process with status 0, which made an
/// in-process daemon test that ran past that point pass without finishing.
pub(crate) fn this_process_exits_after_the_daemon() {
    PROCESS_EXITS_AFTER_THE_DAEMON.store(true, Ordering::SeqCst);
}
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
/// bound at the same paths) and only while each is still the file this daemon
/// bound ([`OwnedSocket`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct OwnedEndpoints {
    pub owner_pid: u32,
    pub pid_file: PathBuf,
    pub extra_pid_files: Vec<PathBuf>,
    pub sockets: Vec<OwnedSocket>,
}

/// A socket path and the file this daemon bound there, by device and inode.
///
/// A path alone does not say whose socket it is: another daemon may have
/// rebound it, the primary's shared task-manager socket that an isolated
/// daemon also records, for one. The watchdog unlinks only a socket whose
/// file is still the one recorded, as `SocketCleanup` does on the ordinary
/// path, and never one it could not identify.
#[derive(Debug, Clone)]
pub(crate) struct OwnedSocket {
    pub path: PathBuf,
    identity: Option<(u64, u64)>,
}

impl OwnedSocket {
    /// The socket at `path` as it is now (called once this daemon has bound
    /// it).
    pub(crate) fn bound(path: PathBuf) -> Self {
        let identity = file_identity(&path);
        Self { path, identity }
    }

    /// Whether `path` still holds the file this daemon bound.
    fn still_ours(&self) -> bool {
        self.identity.is_some() && file_identity(&self.path) == self.identity
    }
}

fn file_identity(path: &std::path::Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(path)
            .ok()
            .map(|metadata| (metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        // A Windows named pipe has no file to compare; it is not unlinked.
        let _ = path;
        None
    }
}

struct PhaseState {
    name: &'static str,
    entered: Instant,
}

/// See the module documentation.
pub(crate) struct ShutdownWatchdog {
    started: Instant,
    phase: Arc<Mutex<PhaseState>>,
    /// Set when the watchdog must not fire any more: the sequence finished in
    /// a process that goes on after the daemon.
    disarmed: Arc<AtomicBool>,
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
        let disarmed = Arc::new(AtomicBool::new(false));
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
            let disarmed = Arc::clone(&disarmed);
            let spawned = std::thread::Builder::new()
                .name("ah-shutdown-watchdog".into())
                .spawn(move || {
                    std::thread::sleep(deadline);
                    if disarmed.load(Ordering::SeqCst) {
                        return;
                    }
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
                    // In a process that goes on after its daemon (a test),
                    // ending it with 0 would read as success: a stuck
                    // shutdown there is a failure (EX_SOFTWARE).
                    exit_now(if PROCESS_EXITS_AFTER_THE_DAEMON.load(Ordering::SeqCst) {
                        exit_code
                    } else {
                        EMBEDDED_SHUTDOWN_STUCK_EXIT_CODE
                    });
                });
            if let Err(err) = spawned {
                warn!(%err, "could not start the shutdown watchdog; shutdown is unbounded");
            }
        }
        Self {
            started,
            phase,
            disarmed,
        }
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

    /// Log the end of the in-function shutdown sequence. In a process that
    /// exits after the daemon, runtime teardown follows and stays under the
    /// watchdog; any other process goes on, so the watchdog is disarmed
    /// ([`this_process_exits_after_the_daemon`]).
    pub(crate) fn finished(&self) {
        self.phase("runtime-teardown");
        if !PROCESS_EXITS_AFTER_THE_DAEMON.load(Ordering::SeqCst) {
            self.disarmed.store(true, Ordering::SeqCst);
        }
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

impl Drop for ShutdownWatchdog {
    /// A watchdog dropped before [`Self::finished`] (the daemon's future was
    /// dropped mid-sequence, as an embedding process that aborts its daemon
    /// does) must not end a process that goes on after the daemon. In the
    /// `ah` binary it stays armed: the process is about to exit, and a stuck
    /// teardown is what the watchdog is for.
    fn drop(&mut self) {
        if !PROCESS_EXITS_AFTER_THE_DAEMON.load(Ordering::SeqCst) {
            self.disarmed.store(true, Ordering::SeqCst);
        }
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
pub(crate) fn exit_now(code: i32) -> ! {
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
// Off unix the hook below is compiled out, which leaves the early return last.
#[cfg_attr(not(unix), allow(clippy::needless_return))]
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
    // A daemon that execs in place keeps its endpoints for the next image
    // (`super::exec_in_place`): a stuck sequence before the exec exits, and
    // the next start finds them as a crash leaves them.
    if super::exec_in_place::endpoints_retained() {
        return;
    }
    let still_named = read_pid_file_opt(&endpoints.pid_file)
        .ok()
        .flatten()
        .is_some_and(|pf| pf.pid == endpoints.owner_pid);
    if still_named {
        for socket in endpoints.sockets.iter().filter(|socket| socket.still_ours()) {
            remove_if_present(&socket.path);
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
            ..Default::default()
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
            sockets: vec![OwnedSocket::bound(sock.clone())],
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
            sockets: vec![OwnedSocket::bound(sock.clone())],
        });
        assert!(pid_path.exists());
        assert!(sock.exists(), "a successor's socket must never be unlinked");
    }

    /// A socket path another daemon has rebound is not this daemon's, even
    /// while its own PID file still names it: an isolated daemon records the
    /// primary's shared task-manager socket path, and its stuck shutdown must
    /// not unlink the primary's socket.
    #[test]
    #[serial_test::parallel(env)]
    fn a_socket_another_daemon_rebound_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let pid_path = dir.path().join("server.pid");
        let shared = dir.path().join("task-manager.sock");
        write_pid_file_atomic(&pid_path, &pid_file_for(&pid_path, 111)).unwrap();
        std::fs::write(&shared, b"ours").unwrap();
        let ours = OwnedSocket::bound(shared.clone());
        // The primary rebinds the path: a new file in its place.
        std::fs::remove_file(&shared).unwrap();
        std::fs::write(&shared, b"the primary's").unwrap();
        release_owned_endpoints(&OwnedEndpoints {
            owner_pid: 111,
            pid_file: pid_path.clone(),
            extra_pid_files: vec![],
            sockets: vec![ours],
        });
        assert!(!pid_path.exists(), "own PID file must be released");
        assert_eq!(
            std::fs::read(&shared).unwrap(),
            b"the primary's",
            "the rebound socket must not be unlinked"
        );
    }

    /// Status the helper process exits with when the watchdog let it live.
    const SURVIVED: i32 = 3;

    /// Set by the parent test only: a run that includes ignored tests must
    /// not have the helper end its process.
    const WATCHDOG_HELPER_ENV: &str = "AH_TEST_SHUTDOWN_WATCHDOG_HELPER";

    /// In a process that goes on after its daemon (this test binary), a
    /// shutdown whose sequence finished leaves the process running: the
    /// watchdog is disarmed. It used to fire anyway, deadline after the
    /// shutdown began, and end the process with status 0, so an in-process
    /// daemon test running past that point passed without finishing.
    /// Run the helper in `mode` (`finish`: the sequence finishes; `drop`: the
    /// watchdog is dropped mid-sequence) and return its exit status.
    fn run_watchdog_helper(mode: &str) -> std::process::ExitStatus {
        std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .env(WATCHDOG_HELPER_ENV, mode)
            .args([
                "--exact",
                "daemon::shutdown::tests::helper_finish_a_shutdown_and_live_on",
                "--ignored",
                "--nocapture",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("run the helper")
    }

    /// A watchdog dropped before the sequence finished (an embedding process
    /// aborts its daemon mid-shutdown) does not end the process either.
    #[test]
    fn a_dropped_watchdog_does_not_end_a_process_that_goes_on() {
        let status = run_watchdog_helper("drop");
        assert_eq!(
            status.code(),
            Some(SURVIVED),
            "the watchdog of an aborted shutdown ended a process that goes on: {status:?}"
        );
    }

    #[test]
    fn a_finished_shutdown_does_not_end_a_process_that_goes_on() {
        let status = run_watchdog_helper("finish");
        assert_eq!(
            status.code(),
            Some(SURVIVED),
            "the watchdog ended a process whose shutdown had finished: {status:?}"
        );
    }

    /// Helper process for
    /// [`a_finished_shutdown_does_not_end_a_process_that_goes_on`]: arm a 1 s
    /// watchdog, finish the sequence, outlive the deadline, exit [`SURVIVED`].
    #[test]
    #[ignore = "helper process of a_finished_shutdown_does_not_end_a_process_that_goes_on"]
    fn helper_finish_a_shutdown_and_live_on() {
        let Some(mode) = std::env::var(WATCHDOG_HELPER_ENV).ok() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let watchdog = ShutdownWatchdog::arm_with_deadline(
            "test",
            OwnedEndpoints {
                owner_pid: std::process::id(),
                pid_file: dir.path().join("server.pid"),
                extra_pid_files: Vec::new(),
                sockets: Vec::new(),
            },
            Duration::from_secs(1),
            0,
        );
        if mode == "drop" {
            drop(watchdog);
        } else {
            watchdog.finished();
        }
        std::thread::sleep(Duration::from_secs(3));
        std::process::exit(SURVIVED);
    }
}
