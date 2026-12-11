// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hot-upgrade rendezvous helpers shared by `daemon::activate` (which
//! spawns the successor as part of `activate-installed-version`) and
//! `daemon::serve` (which handles the predecessor-drain side when
//! invoked with `--upgrade-from`).
//!
//! The protocol is documented in `Daemon-Hot-Upgrades.md` § _Current
//! implementation_ and `Auto-Daemonization.md`; in short, the successor
//! inherits the advertised socket paths from the predecessor PID file,
//! prepares without touching anything the predecessor can observe, commits
//! (asks the predecessor to drain via SIGTERM and records the commit in the
//! hand-over record once the signal was delivered), waits a bounded time for
//! the predecessor to let go — forcing it out past the deadline — then
//! migrates, rebinds the sockets and republishes the PID file with its own
//! pid. See `daemon::handover` for the commit record that keeps the
//! coordinator from killing a committed successor.

use std::path::Path;
use std::time::Duration;

use ah_server::pidfile::is_zombie;
use anyhow::{Context, Result, bail};
use tracing::{info, warn};

use super::handover::{HandoverPhase, SuccessorHandover, duration_secs_from_env};
use super::{is_pid_alive, read_pid_file_opt};

/// Default budget for the hot-upgrade successor daemon to reach commit — to
/// initialise and ask the predecessor to drain. Exceeding it rolls the
/// hand-over back cleanly (the predecessor was never signalled), so it bounds
/// only the part of the hand-over that is safe to abandon. It is the daemon
/// discovery timeout ([`ah_server::client::daemon_discovery_timeout`], so
/// `AH_DAEMON_DISCOVERY_TIMEOUT` raises it too); override it alone with
/// [`ACTIVATION_PREPARE_TIMEOUT_ENV`].
pub(crate) fn activation_successor_ready_timeout() -> Duration {
    ah_server::client::daemon_discovery_timeout()
}

/// Seconds the coordinator gives the successor to reach commit.
pub(crate) const ACTIVATION_PREPARE_TIMEOUT_ENV: &str = "AH_DAEMON_ACTIVATION_PREPARE_TIMEOUT_SECS";

/// Default backstop on the coordinator's whole wait once the successor has
/// committed: the successor's bounded drain plus a cold start under load, with
/// a wide margin. Reaching it is reported; the committed successor is never
/// killed. Override with [`ACTIVATION_TAKEOVER_TIMEOUT_ENV`].
pub(crate) const DEFAULT_ACTIVATION_TAKEOVER_TIMEOUT: Duration = Duration::from_secs(600);

/// Seconds the coordinator waits in total for a committed successor.
pub(crate) const ACTIVATION_TAKEOVER_TIMEOUT_ENV: &str =
    "AH_DAEMON_ACTIVATION_TAKEOVER_TIMEOUT_SECS";

/// Default bound on how long a committed successor waits for its predecessor
/// to drain before force-terminating it. Longer than the predecessor's own
/// shutdown deadline (`daemon::shutdown::DEFAULT_SHUTDOWN_DEADLINE`, 15 s), so
/// a predecessor with the watchdog always exits on its own first; the force
/// is for predecessor builds whose shutdown is unbounded. Override with
/// [`UPGRADE_DRAIN_TIMEOUT_ENV`].
pub(crate) const DEFAULT_UPGRADE_DRAIN_TIMEOUT: Duration = Duration::from_secs(45);

/// Seconds a committed successor waits for the predecessor to drain.
pub(crate) const UPGRADE_DRAIN_TIMEOUT_ENV: &str = "AH_DAEMON_UPGRADE_DRAIN_TIMEOUT_SECS";

/// Budgets the coordinator applies while waiting for a successor.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ActivationBudgets {
    /// How long the successor may take to reach commit (initialise and ask the
    /// predecessor to drain). Exceeding it aborts cleanly: the successor is
    /// killed and the predecessor, never signalled, keeps serving.
    pub prepare: Duration,
    /// Upper bound on the whole wait once the successor has committed. The
    /// successor's own drain is bounded and forces the predecessor out, so this
    /// is a backstop; reaching it is reported, never acted on by killing the
    /// committed successor.
    pub takeover: Duration,
}

impl ActivationBudgets {
    /// The budgets from the environment, with production defaults.
    pub(crate) fn from_env() -> Self {
        Self {
            prepare: duration_secs_from_env(
                ACTIVATION_PREPARE_TIMEOUT_ENV,
                activation_successor_ready_timeout(),
            ),
            takeover: duration_secs_from_env(
                ACTIVATION_TAKEOVER_TIMEOUT_ENV,
                DEFAULT_ACTIVATION_TAKEOVER_TIMEOUT,
            ),
        }
    }
}

/// Running and not merely awaiting reaping.
pub(crate) fn process_running(pid: u32) -> bool {
    is_pid_alive(pid) && !is_zombie(pid)
}

/// Whether the process a runner live reference names is gone
/// (`specs/Live-Upgrades.md` § Defects, "Stale runner references"): its pid is
/// dead or a zombie, or the pid now belongs to another process, one whose start
/// time differs from the one the reference records
/// ([`ah_server::session_adoption::RUNNER_PROCESS_START_TICKS`]).
///
/// When the start time cannot be compared (the reference records none, as a
/// recorder before this rule wrote it, or the current one cannot be read, as
/// off Linux), a live pid counts as the runner. Wall-clock times cannot stand
/// in: a process's start time is derived from the boot time, which moves with
/// every clock step (NTP, a VM resume), so comparing it with the reference's
/// creation time could remove a live runner's reference and release the GC
/// root its runtime still needs. Such a pid never blocked a hand-over; only a
/// dead one did. A reference without a pid is never gone: nothing tells.
pub(crate) fn runner_reference_process_gone(
    reference: &ah_activation_store::LiveReference,
) -> bool {
    let Some(pid) = reference.pid else {
        return false;
    };
    if !process_running(pid) {
        return true;
    }
    let recorded = reference
        .metadata
        .get(ah_server::session_adoption::RUNNER_PROCESS_START_TICKS)
        .and_then(|ticks| ticks.parse::<u64>().ok());
    let current = ah_server::session_adoption::RecorderProcess::of(pid).start_ticks;
    matches!((recorded, current), (Some(recorded), Some(current)) if recorded != current)
}

/// Signal event-driven readiness to whoever spawned us, if they asked for it by
/// setting [`ah_server::client::READY_TOKEN_ENV`]. This is the daemon-side half
/// of the [`ah_ipc::readiness`] handshake and is used identically by a cold-start
/// launcher and by the upgrade hand-off coordinator: the successor daemon signals
/// the moment it has drained the predecessor, rebound the sockets, and written
/// its PID file, so the coordinator can proceed to publish without polling.
///
/// Best-effort by design: any failure is logged and swallowed. A daemon that
/// cannot signal readiness must still serve, and an older launcher that never set
/// the token must still be able to discover us via the PID file.
pub(crate) fn signal_readiness_if_requested() {
    let Some(token) = ah_proc_contain::server_secrets::var_os(ah_server::client::READY_TOKEN_ENV)
    else {
        return;
    };
    let token = token.to_string_lossy();
    match ah_ipc::ReadinessNotifier::from_token(&token).and_then(|n| n.notify_ready()) {
        Ok(()) => info!("signalled readiness to launcher/upgrade coordinator"),
        Err(err) => {
            warn!(%err, "failed to signal readiness; launcher will fall back to PID-file polling")
        }
    }
}

/// Phases 2 and 3 of the hand-over (`specs/Daemon-Hot-Upgrades.md` § "Current
/// implementation: signal-based hand-over") for a successor whose preparation
/// is done: ask the predecessor to drain ([`SuccessorHandover::commit`], the
/// point of no return), record `draining`, and wait, bounded by
/// `AH_DAEMON_UPGRADE_DRAIN_TIMEOUT_SECS`, until the predecessor has exited or
/// released its PID file and instance lock (force-terminating one that
/// overruns, as [`wait_for_predecessor_release`] does).
///
/// Shared by the hot-upgrade successor (`--upgrade-from`) and the
/// launchd-started successor that takes over from a daemon started outside
/// launchd (DMI-AREQ1 decision D6, `daemon::launchd_start`), so both hand
/// over the same way. A wait that fails after the commit is recorded as
/// `failed-after-commit`; the caller then must not serve.
///
/// # Errors
/// The commit was refused or the signal failed (the predecessor keeps
/// serving), or the predecessor did not release in time.
pub async fn commit_and_drain(
    handover: &SuccessorHandover,
    predecessor_pid: u32,
    pid_file: &Path,
) -> Result<()> {
    handover.commit(|| send_drain_signal(predecessor_pid))?;
    handover.record(HandoverPhase::Draining, None);
    let drained = wait_for_predecessor_release(
        predecessor_pid,
        pid_file,
        duration_secs_from_env(UPGRADE_DRAIN_TIMEOUT_ENV, DEFAULT_UPGRADE_DRAIN_TIMEOUT),
        handover,
    )
    .await;
    if let Err(err) = &drained {
        handover.record(HandoverPhase::FailedAfterCommit, Some(format!("{err:#}")));
    }
    drained
}

/// Ask the predecessor to drain: SIGTERM on Unix, `CTRL_BREAK_EVENT` on
/// Windows. This is the hand-over's point of no return; call it only through
/// [`SuccessorHandover::commit`].
pub(crate) fn send_drain_signal(pid: u32) -> Result<()> {
    info!(old_pid = pid, "requesting daemon hot-upgrade drain");
    if should_fail_drain_signal() {
        // Test hook: the signal is not sent and fails as `kill()` does with
        // `EPERM`, the predecessor still alive. The delay holds the commit
        // window open long enough for the coordinator, which polls the record
        // every 50 ms, to observe whatever is recorded while it is open.
        warn!(
            old_pid = pid,
            delay_ms = DRAIN_SIGNAL_FAULT_DELAY.as_millis() as u64,
            "test hook: failing the hot-upgrade drain signal"
        );
        std::thread::sleep(DRAIN_SIGNAL_FAULT_DELAY);
        return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            .with_context(|| format!("signalling old daemon pid {pid}"));
    }

    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if is_pid_alive(pid) {
                return Err(err).with_context(|| format!("signalling old daemon pid {pid}"));
            }
        }
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
        let success = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) };
        if success == 0 {
            let err = std::io::Error::last_os_error();
            if is_pid_alive(pid) {
                warn!(
                    old_pid = pid,
                    %err,
                    "GenerateConsoleCtrlEvent failed; waiting for old process to drain or exit"
                );
            }
        }
    }
    Ok(())
}

/// The predecessor daemon process, identified by pid *and* start time, so a
/// recycled pid is never mistaken for it and never signalled.
#[derive(Debug, Clone, Copy)]
struct Predecessor {
    pid: u32,
    /// The start time the OS reported when the drain wait began; `None` when it
    /// could not be read, in which case liveness falls back to the pid alone.
    start_time: Option<u64>,
}

impl Predecessor {
    fn identify(pid: u32) -> Self {
        Self {
            pid,
            start_time: crate::detach::process_start_time(pid),
        }
    }

    /// Running (not merely awaiting reaping) and still the same process.
    fn running(&self) -> bool {
        if !process_running(self.pid) {
            return false;
        }
        match self.start_time {
            Some(expected) => crate::detach::process_start_time(self.pid) == Some(expected),
            None => true,
        }
    }

    /// Force the predecessor, which overran its drain deadline, to exit. Only
    /// this one process is terminated (a positive pid, never a process group).
    /// Runners started outside the daemon reconnect to the successor; sessions
    /// the predecessor launched itself end with it, as on a graceful exit. A
    /// pid that no longer names the predecessor is left alone.
    fn force_terminate(&self) -> Result<()> {
        if !self.running() {
            return Ok(());
        }
        force_terminate_pid(self.pid)
    }
}

fn force_terminate_pid(pid: u32) -> Result<()> {
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if process_running(pid) {
                return Err(err).with_context(|| format!("force-terminating old daemon pid {pid}"));
            }
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_TERMINATE, TerminateProcess,
        };
        // SAFETY: the handle is checked for null and closed on every path.
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if handle.is_null() {
                if process_running(pid) {
                    return Err(std::io::Error::last_os_error())
                        .with_context(|| format!("opening old daemon pid {pid} to terminate it"));
                }
                return Ok(());
            }
            let ok = TerminateProcess(handle, 1);
            let err = std::io::Error::last_os_error();
            CloseHandle(handle);
            if ok == 0 && process_running(pid) {
                return Err(err).with_context(|| format!("terminating old daemon pid {pid}"));
            }
        }
        Ok(())
    }
}

/// How long the successor waits after a forced termination for the process
/// to disappear before reporting failure.
const FORCED_EXIT_GRACE: Duration = Duration::from_secs(10);

/// Wait, after commit, until the predecessor has released what the successor
/// needs: it has exited, or it has removed its PID file and released the
/// instance lock (its listeners close before either). Bounded by
/// `drain_timeout`; past it the predecessor is force-terminated, which is what
/// makes the hand-over complete even against a predecessor build whose own
/// shutdown is unbounded (84e80e76d and the releases before it).
///
/// A predecessor that released everything but has not exited (its runtime
/// teardown is stuck) does not delay the takeover; it is watched in the
/// background and force-terminated at the same deadline.
pub(crate) async fn wait_for_predecessor_release(
    pid: u32,
    pid_file: &Path,
    drain_timeout: Duration,
    handover: &SuccessorHandover,
) -> Result<()> {
    let predecessor = Predecessor::identify(pid);
    let started = tokio::time::Instant::now();
    let deadline = started + drain_timeout;
    let mut next_report = started + Duration::from_secs(5);
    let mut forced = false;
    loop {
        let running = predecessor.running();
        let pid_file_names_it = read_pid_file_opt(pid_file)
            .ok()
            .flatten()
            .is_some_and(|current| current.pid == pid);
        let lock_held = ah_server::pidfile::daemon_instance_running(pid_file);
        if !running {
            info!(
                old_pid = pid,
                elapsed_ms = started.elapsed().as_millis() as u64,
                forced,
                "predecessor daemon exited"
            );
            return Ok(());
        }
        if !pid_file_names_it && !lock_held {
            info!(
                old_pid = pid,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "predecessor daemon released its PID file and instance lock but has not exited; taking over and watching it"
            );
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::spawn(async move {
                let until = tokio::time::Instant::now() + remaining;
                while tokio::time::Instant::now() < until {
                    if !predecessor.running() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                if predecessor.running() {
                    warn!(
                        old_pid = pid,
                        "predecessor daemon lingered past its drain deadline after releasing the PID file; force-terminating it"
                    );
                    if let Err(err) = predecessor.force_terminate() {
                        warn!(old_pid = pid, error = %err, "could not force-terminate the lingering predecessor");
                    }
                }
            });
            return Ok(());
        }
        let now = tokio::time::Instant::now();
        if now >= deadline && !forced {
            let stage = if pid_file_names_it {
                "it still names itself in the PID file"
            } else {
                "it removed its PID file but still holds the instance lock"
            };
            warn!(
                old_pid = pid,
                drain_timeout_ms = drain_timeout.as_millis() as u64,
                stage,
                "predecessor daemon did not finish draining within its deadline; force-terminating it so the hand-over completes"
            );
            handover.record(
                HandoverPhase::Draining,
                Some(format!(
                    "predecessor pid {pid} overran the {drain_timeout:?} drain deadline ({stage}); force-terminating it"
                )),
            );
            predecessor.force_terminate()?;
            forced = true;
        }
        if forced && now >= deadline + FORCED_EXIT_GRACE {
            bail!(
                "predecessor daemon pid {pid} is still running {FORCED_EXIT_GRACE:?} after it was force-terminated for overrunning the {drain_timeout:?} drain deadline"
            );
        }
        if now >= next_report {
            next_report = now + Duration::from_secs(5);
            let detail = format!(
                "waiting for predecessor pid {pid} to drain: {}s of {}s; PID file names it: {pid_file_names_it}; instance lock held: {lock_held}",
                started.elapsed().as_secs(),
                drain_timeout.as_secs()
            );
            info!(old_pid = pid, "{detail}");
            handover.record(HandoverPhase::Draining, Some(detail));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Test hook: delay the successor's preparation (before commit) by this many
/// milliseconds, modelling a slow cold start under load.
pub(crate) async fn test_prepare_delay_if_requested() -> Result<()> {
    let Ok(raw) = std::env::var("AH_DAEMON_TEST_UPGRADE_PREPARE_DELAY_MS") else {
        return Ok(());
    };
    let delay_ms = raw.parse::<u64>().context("parsing AH_DAEMON_TEST_UPGRADE_PREPARE_DELAY_MS")?;
    if delay_ms > 0 {
        info!(delay_ms, "test hook: delaying hot-upgrade preparation");
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }
    Ok(())
}

pub(crate) fn should_fail_upgrade_before_drain() -> bool {
    matches!(
        std::env::var("AH_DAEMON_UPGRADE_FAULT").ok().as_deref(),
        Some("before-drain")
    )
}

/// How long the `drain-signal` fault holds the commit window open before
/// failing (see [`send_drain_signal`]).
const DRAIN_SIGNAL_FAULT_DELAY: Duration = Duration::from_secs(1);

/// Test hook (`AH_DAEMON_UPGRADE_FAULT=drain-signal`): the successor's drain
/// signal fails while the predecessor is alive, as `kill()` does with `EPERM`.
fn should_fail_drain_signal() -> bool {
    matches!(
        std::env::var("AH_DAEMON_UPGRADE_FAULT").ok().as_deref(),
        Some("drain-signal")
    )
}

/// Test hook (`AH_DAEMON_UPGRADE_FAULT=exit-after-commit`): the successor,
/// having committed and taken the instance lock its predecessor released,
/// waits `AH_DAEMON_TEST_EXIT_AFTER_COMMIT_MS` (default 0) and then fails its
/// start, as the successors of the failed hand-overs in issue
/// `2026-12-06-a-hand-overs-successor-exits-1-after-commit-and-leaves-no-trace-of-why`
/// did. The record ends `failed-after-commit` and no daemon serves, which is
/// what the startup service and the activation's recovery are tested against.
pub(crate) async fn exit_after_commit_if_asked() -> Result<()> {
    if std::env::var("AH_DAEMON_UPGRADE_FAULT").ok().as_deref() != Some("exit-after-commit") {
        return Ok(());
    }
    let delay_ms = std::env::var("AH_DAEMON_TEST_EXIT_AFTER_COMMIT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    warn!(
        delay_ms,
        "test hook: the successor fails its start after commit"
    );
    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    anyhow::bail!("test hook: the successor fails its start after commit")
}

/// The successor's pre-drain validation of the runner live references of the
/// activation store it was given (`AH_ACTIVATION_STORE`); see
/// [`validate_runner_references`].
pub(crate) fn validate_upgrade_before_drain() -> Result<()> {
    validate_runner_references(
        std::env::var_os("AH_ACTIVATION_STORE").map(std::path::PathBuf::from).as_deref(),
    )
}

/// Validate the runner live references of the activation store at
/// `store_path` before a hand-over, and remove those whose process is gone
/// (`specs/Live-Upgrades.md` § Defects, "Stale runner references"): a live
/// runner's reference must declare a supported runner protocol version, or the
/// hand-over is refused; a reference whose process is gone is neither
/// validated nor counted, and is removed only once the rest pass, so a
/// hand-over refused here leaves the store as it found it. Nothing is
/// signalled. Run by the overlapping hand-over's successor before it asks the
/// predecessor to drain, and by the macOS in-place activation before it
/// publishes the pointer and asks the daemon to exec
/// (`specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)").
pub(crate) fn validate_runner_references(store_path: Option<&std::path::Path>) -> Result<()> {
    let Some(store_path) = store_path else {
        if matches!(
            std::env::var("AH_DAEMON_UPGRADE_FAULT").ok().as_deref(),
            Some("before-adoption") | Some("before-commit")
        ) {
            bail!(
                "daemon hot-upgrade adoption validation fault requested without AH_ACTIVATION_STORE"
            );
        }
        return Ok(());
    };

    let store = ah_activation_store::ActivationStore::open(store_path)
        .with_context(|| format!("opening activation store {}", store_path.display()))?;
    let mut live_runner_count = 0usize;
    let mut gone = Vec::new();

    for reference in store
        .live_references()
        .with_context(|| format!("reading live references from {}", store_path.display()))?
    {
        if !matches!(
            &reference.kind,
            ah_activation_store::LiveReferenceKind::Runner
        ) {
            continue;
        }
        // A runner killed outright never removes its reference; its leftover
        // used to block every later hand-over on the host
        // (`specs/Live-Upgrades.md` § Defects, "Stale runner references"). It
        // is neither validated nor counted, and is removed once the rest pass.
        if runner_reference_process_gone(&reference) {
            gone.push(reference);
            continue;
        }
        live_runner_count += 1;

        let runner_protocol_version = reference
            .metadata
            .get("runner_protocol_version")
            .map(|raw| {
                raw.parse::<u16>().with_context(|| {
                    format!(
                        "parsing runner_protocol_version for live reference {}",
                        reference.reference_id
                    )
                })
            })
            .transpose()?
            .unwrap_or(ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED);
        if !ah_core::task_manager_wire::runner_protocol_version_supported(runner_protocol_version) {
            bail!(
                "live runner reference {} declares unsupported protocol version {}; supported range is {}..={}",
                reference.reference_id,
                runner_protocol_version,
                ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED,
                ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT
            );
        }
    }

    if matches!(
        std::env::var("AH_DAEMON_UPGRADE_FAULT").ok().as_deref(),
        Some("before-adoption") | Some("before-commit")
    ) {
        if live_runner_count == 0 {
            bail!(
                "daemon hot-upgrade adoption validation fault requested but no live runner references were present in {}",
                store_path.display()
            );
        }
        bail!(
            "daemon hot-upgrade fault injection: failing during pre-drain runner adoption validation after validating {live_runner_count} live runner(s)"
        );
    }

    // Only now, so a hand-over that fails validation leaves the store as it
    // found it. Nothing is signalled: the processes are gone.
    for reference in gone {
        match store.remove_live_reference(&reference.reference_id) {
            Ok(()) => tracing::warn!(
                reference_id = %reference.reference_id,
                pid = ?reference.pid,
                "removed a runner live reference whose process is gone"
            ),
            Err(error) => tracing::warn!(
                reference_id = %reference.reference_id,
                pid = ?reference.pid,
                %error,
                "could not remove a runner live reference whose process is gone; it does not block the hand-over"
            ),
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::ffi::OsString;
    use std::fs;
    use std::io::{self, Write};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone)]
    struct SharedTraceBuffer(Arc<Mutex<Vec<u8>>>);

    struct SharedTraceWriter(Arc<Mutex<Vec<u8>>>);

    impl SharedTraceBuffer {
        fn new() -> Self {
            Self(Arc::new(Mutex::new(Vec::new())))
        }

        fn contents(&self) -> String {
            let bytes = self.0.lock().expect("trace buffer lock").clone();
            String::from_utf8(bytes).expect("trace output must be utf-8")
        }
    }

    impl<'a> MakeWriter<'a> for SharedTraceBuffer {
        type Writer = SharedTraceWriter;

        fn make_writer(&'a self) -> Self::Writer {
            SharedTraceWriter(self.0.clone())
        }
    }

    impl Write for SharedTraceWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("trace buffer lock").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct EnvGuard {
        key: &'static str,
        old: Option<OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let old = env::var_os(key);
            env::set_var(key, value);
            Self { key, old }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            if let Some(old) = self.old.as_ref() {
                env::set_var(self.key, old);
            } else {
                env::remove_var(self.key);
            }
        }
    }

    fn write_test_log(test_name: &str, contents: &str) -> PathBuf {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/daemon-upgrade-readiness");
        fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{test_name}-{now}.log"));
        fs::write(&path, contents).expect("write test log");
        path
    }

    #[test]
    #[serial_test::serial(env)]
    fn readiness_signal_failure_log_does_not_expose_ready_token() {
        let _env = crate::test_env::EnvSnapshot::take();
        let sentinel = "AH_READY_SENTINEL_TOKEN_NEVER_LOGGED_8e7e9efb";
        let _env = EnvGuard::set(ah_server::client::READY_TOKEN_ENV, sentinel);
        let traces = SharedTraceBuffer::new();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::WARN)
            .with_writer(traces.clone())
            .finish();

        tracing::subscriber::with_default(subscriber, signal_readiness_if_requested);

        let output = traces.contents();
        let log_path = write_test_log(
            "readiness_signal_failure_log_does_not_expose_ready_token",
            &output,
        );
        let log_size = fs::metadata(&log_path).expect("test log metadata").len();

        assert!(
            output.contains("failed to signal readiness"),
            "expected readiness warning to be logged; log={} size={}",
            log_path.display(),
            log_size
        );
        assert!(
            !output.contains(sentinel),
            "readiness warning leaked the raw token; log={} size={}",
            log_path.display(),
            log_size
        );
        assert!(
            !output.contains("token="),
            "readiness warning should not include a token field; log={} size={}",
            log_path.display(),
            log_size
        );
    }

    /// `runner_reference_process_gone` (`specs/Live-Upgrades.md` § Defects,
    /// "Stale runner references") over real processes. A running process is
    /// the runner unless the reference records another start time: a
    /// reference that records none, however old, is not gone, since wall-clock
    /// times move with clock steps. An exited process is gone either way.
    #[test]
    #[serial_test::parallel(env)]
    fn a_runner_reference_is_gone_only_when_its_process_is() {
        let mut process = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        let pid = process.id();
        let reference = |created_at: u64, ticks: Option<String>| {
            let mut reference = ah_activation_store::LiveReference::immutable_package_root(
                format!("runner-test-{pid}"),
                ah_activation_store::LiveReferenceKind::Runner,
                Some(pid),
                "package",
                "/nix/store/agent-harbor",
            );
            reference.created_at_unix_seconds = created_at;
            if let Some(ticks) = ticks {
                reference.metadata.insert(
                    ah_server::session_adoption::RUNNER_PROCESS_START_TICKS.to_string(),
                    ticks,
                );
            }
            reference
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let own_ticks = ah_server::session_adoption::RecorderProcess::of(pid).start_ticks;
        let verdicts = (
            runner_reference_process_gone(&reference(now, None)),
            runner_reference_process_gone(&reference(0, None)),
            own_ticks.map(|ticks| {
                runner_reference_process_gone(&reference(now, Some(ticks.to_string())))
            }),
            own_ticks.map(|ticks| {
                runner_reference_process_gone(&reference(now, Some((ticks + 1).to_string())))
            }),
        );
        let _ = process.kill();
        let _ = process.wait();
        let after_exit = (
            runner_reference_process_gone(&reference(now, None)),
            runner_reference_process_gone(&reference(now, own_ticks.map(|t| t.to_string()))),
        );

        assert!(
            !verdicts.0,
            "a running process without a recorded start time is the runner"
        );
        assert!(!verdicts.1, "however long ago its reference was written");
        if cfg!(target_os = "linux") {
            assert_eq!(verdicts.2, Some(false), "the recorded start time matches");
            assert_eq!(
                verdicts.3,
                Some(true),
                "another start time is another process"
            );
        }
        assert_eq!(
            after_exit,
            (true, true),
            "a reference to an exited process is gone"
        );
        let mut without_pid = reference(now, None);
        without_pid.pid = None;
        assert!(!runner_reference_process_gone(&without_pid));
    }
}
