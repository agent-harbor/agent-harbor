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

use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::time::{Duration, Instant};

use ah_ipc::{ReadinessChannel, ReadinessWaiter, ReadyProbe};
use ah_server::pidfile::is_zombie;
use anyhow::{Context, Result, bail};
use tracing::{info, warn};

use super::handover::{
    AbortOutcome, HandoverPhase, SuccessorHandover, abort_unless_committed, describe_record,
    duration_secs_from_env, successor_record,
};
use super::{DaemonPidFile, is_pid_alive, read_pid_file_opt};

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

/// Publishes the activation pointer for the successor's installed version.
/// Called once, when the coordinator first sees the successor commit.
pub(crate) type PublishOnCommit<'a> = &'a dyn Fn() -> Result<()>;

pub(crate) struct ActivationSuccessor<'a> {
    pub runtime_root: &'a Path,
    pub daemon_bin: &'a Path,
    pub activation_store: &'a Path,
    pub runtime_channel: &'a str,
    pub runtime_gc_root: Option<&'a Path>,
    pub pid_file_path: &'a Path,
    pub existing: &'a DaemonPidFile,
    pub control_sock_override: Option<&'a Path>,
    /// Publish the activation pointer at commit (see
    /// [`wait_for_activation_successor_ready`]). `None` leaves the pointer
    /// alone, as the rollback to a previous generation does: it restored the
    /// pointer itself before spawning.
    pub publish_on_commit: Option<PublishOnCommit<'a>>,
}

/// The `PATH` the predecessor daemon `existing` runs with, read from
/// `/proc/<pid>/environ` (the same user's process, so readable). `None` when it
/// cannot be read, or off Linux, where clients tolerate host-tool drift from
/// the current daemon instead (`ah_server::current_build`).
///
/// A non-dumpable predecessor (APR-AREQ6) refuses the read even to its own
/// user; the `PATH` it published in its PID file
/// ([`DaemonPidFile::path_env`]) stands in for it. Without it the successor
/// would run with the activation hook's `PATH`, and so would every session it
/// launches.
fn predecessor_path_env(existing: &DaemonPidFile) -> Option<std::ffi::OsString> {
    #[cfg(target_os = "linux")]
    {
        predecessor_path_env_given(
            std::fs::read(format!("/proc/{}/environ", existing.pid)),
            existing,
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = existing;
        None
    }
}

/// [`predecessor_path_env`] over the predecessor's environment block as
/// read (`environ`). Separate so that tests can refuse the read.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn predecessor_path_env_given(
    environ: std::io::Result<Vec<u8>>,
    existing: &DaemonPidFile,
) -> Option<std::ffi::OsString> {
    match environ {
        Ok(environ) => environ.split(|byte| *byte == 0).find_map(|entry| {
            let path = entry.strip_prefix(b"PATH=")?;
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                Some(std::ffi::OsStr::from_bytes(path).to_os_string())
            }
            #[cfg(not(unix))]
            {
                Some(String::from_utf8_lossy(path).into_owned().into())
            }
        }),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            existing.path_env.clone().map(Into::into)
        }
        Err(_) => None,
    }
}

pub(crate) fn spawn_activation_successor(
    successor: ActivationSuccessor<'_>,
) -> Result<DaemonPidFile> {
    let control_sock = successor
        .control_sock_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| successor.existing.control_sock.clone());
    // The successor logs where an auto-spawned daemon logs, so an operator
    // who is told to follow its progress has one known file to open.
    let log_file = successor_log_path();
    let mut cmd = StdCommand::new(successor.daemon_bin);
    cmd.arg("--log-file")
        .arg(&log_file)
        .arg("server")
        .arg("start")
        .arg("--no-access-point-loop")
        .arg("--daemon-child")
        .arg("--upgrade-from")
        .arg(successor.pid_file_path)
        .arg("--pid-file")
        .arg(successor.pid_file_path)
        .arg("--control-sock")
        .arg(control_sock)
        .env("AH_ACTIVATION_STORE", successor.activation_store)
        .env("AH_RUNTIME_ROOT", successor.runtime_root)
        .env("AH_RUNTIME_ROOT_CHANNEL", successor.runtime_channel)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // The pin is the activation's: without one the successor has none, rather
    // than the GC root of whatever build ran the activation (its launcher
    // exports its own, `nix/lib/agent-harbor-wrapper.nix`).
    match successor.runtime_gc_root {
        Some(runtime_gc_root) => cmd.env("AH_RUNTIME_GC_ROOT", runtime_gc_root),
        None => cmd.env_remove("AH_RUNTIME_GC_ROOT"),
    };
    // The installed-version id names the payload in the activation store's
    // live references (`AH_RUNTIME_VERSION`, `AH_RUNNER_VERSION`). It is not
    // the daemon's payload identity: the successor computes that for its own
    // executable (`own_payload_version`), the value every strict client of
    // its build compares with, so it must not inherit one either — the
    // coordinator may run where a parent daemon's stamp is in the
    // environment.
    cmd.env_remove("AH_DAEMON_PAYLOAD_VERSION");
    // A daemon starts outside any session the activation runs in: without
    // its command-trace shim, session markers or agent file. For the rollback
    // below, which starts the older build, this is what keeps it from
    // inheriting both builds' shims (specs/Live-Upgrades.md § Running an
    // older build).
    ah_core::session_shim_environment::remove_session_shim_environment(&mut cmd);
    // `AH_BIN` names the executable the successor identifies itself by and
    // launches sessions with (`identity_executable`). Inherited, it would be
    // the coordinator's, which may be another generation (an activation run
    // from an old shell, or the rollback below, whose coordinator is the new
    // build), and the Nix wrapper keeps an inherited value.
    cmd.env("AH_BIN", successor.daemon_bin);
    // The payload identity fingerprints the host tools the daemon's `PATH`
    // resolves. An activation hook runs with another `PATH` than the shells
    // the sessions' clients run in (Home Manager's activation, a systemd
    // unit), so a successor given the hook's would be replaced by the next
    // strict launch. It takes the predecessor's instead: a hand-over never
    // changes the fingerprint by itself (specs/Live-Upgrades.md OD-18).
    // Without the directories whose `ah` is another build's: the
    // predecessor's launcher prepended its own, and inherited they would
    // pin the old build into every session the successor launches.
    if let Some(path) = predecessor_path_env(successor.existing) {
        let path = match ah_server::current_build::CurrentBuild::from_root(successor.runtime_root) {
            Some(successor_build) => successor_build.scrub_path(&path),
            None => path,
        };
        cmd.env("PATH", path);
    }
    if let Some(store_name) = successor.runtime_root.file_name().and_then(|name| name.to_str()) {
        cmd.env("AH_RUNTIME_VERSION", store_name).env("AH_RUNNER_VERSION", store_name);
    }

    if let Some(task_manager_sock) = successor.existing.task_manager_sock.as_ref() {
        cmd.arg("--task-manager-sock").arg(task_manager_sock);
    } else {
        cmd.arg("--no-recording");
    }
    if let Some(acp_sock) = successor.existing.acp_sock.as_ref() {
        cmd.arg("--acp-uds").arg(acp_sock);
    } else {
        cmd.arg("--no-acp");
    }
    if let Some(rest) = successor.existing.rest.as_ref() {
        cmd.arg("--rest-port").arg(rest.port.to_string());
    } else {
        cmd.arg("--no-rest");
    }

    // Establish an event-driven readiness channel so we wake the instant the
    // successor has drained the predecessor, rebound the sockets, and written its
    // PID file — rather than only discovering takeover on the next poll tick.
    // Best-effort: if the channel can't be created (or the successor is an older
    // build that predates readiness signalling), we fall back to PID-file
    // takeover polling, so a downgrade/rollback successor is never penalised.
    let readiness = match ReadinessChannel::new() {
        Ok(ch) => {
            cmd.env(ah_server::client::READY_TOKEN_ENV, ch.token());
            Some(ch)
        }
        Err(err) => {
            warn!(
                ?err,
                "could not create successor readiness channel; using PID-file polling"
            );
            None
        }
    };

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "spawning successor daemon from {} for old pid {}",
            successor.daemon_bin.display(),
            successor.existing.pid
        )
    })?;
    let new_pid = child.id();
    info!(
        old_pid = successor.existing.pid,
        new_pid,
        runtime_root = %successor.runtime_root.display(),
        "spawned successor daemon"
    );
    // The child inherited the (Unix) write FD at fork; drop our writer copy so the
    // read end can observe EOF if the successor dies without signalling.
    let waiter = readiness.map(|ch| ch.into_waiter());
    wait_for_activation_successor_ready(
        &mut child,
        waiter,
        SuccessorWait {
            pid_file_path: successor.pid_file_path,
            old_pid: successor.existing.pid,
            budgets: ActivationBudgets::from_env(),
            installed_version_dir: successor.runtime_root,
            log_file: &log_file,
            publish_on_commit: successor.publish_on_commit,
        },
    )
}

/// The log file a hot-upgrade successor writes: the one auto-spawned daemons
/// write (`rest_cli::local_daemon_ensure_options` passes the same
/// `--log-file`).
fn successor_log_path() -> PathBuf {
    let path = ah_logging::daemon_log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    path
}

/// What the coordinator has done with the activation pointer.
///
/// Once the successor commits, the predecessor is shutting down and no
/// released build resumes serving, so the activation belongs to the successor
/// whether or not it has finished starting (`specs/Daemon-Hot-Upgrades.md`
/// § _Current implementation: signal-based hand-over_, step 2). The pointer is
/// therefore published at commit: a coordinator that gives up waiting, or is
/// interrupted, can no longer leave the running daemon and the pointer naming
/// different versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PointerAtCommit {
    /// Not committed yet, or nothing to publish: the pointer still names the
    /// previous version.
    Unchanged,
    /// Published when the successor committed: the pointer names the
    /// successor's installed version.
    Published,
    /// Publishing at commit failed; the pointer still names the previous
    /// version.
    Failed(String),
}

impl PointerAtCommit {
    fn publish(hook: Option<PublishOnCommit<'_>>, successor_pid: u32) -> Self {
        let Some(publish) = hook else {
            return Self::Unchanged;
        };
        match publish() {
            Ok(()) => {
                info!(
                    successor_pid,
                    "published the activation pointer for the committed successor"
                );
                Self::Published
            }
            Err(err) => {
                warn!(
                    successor_pid,
                    error = %format!("{err:#}"),
                    "could not publish the activation pointer at commit; retrying after the takeover"
                );
                Self::Failed(format!("{err:#}"))
            }
        }
    }

    fn describe(&self, installed_version_dir: &Path) -> String {
        match self {
            Self::Unchanged => "the activation pointer was not changed".to_string(),
            Self::Published => format!(
                "the activation pointer already names {} (published when the successor committed)",
                installed_version_dir.display()
            ),
            Self::Failed(err) => format!(
                "publishing the activation pointer for {} at commit failed ({err}), so it still names the previous version; rerun the activation once a daemon serves",
                installed_version_dir.display()
            ),
        }
    }
}

/// Everything [`wait_for_activation_successor_ready`] needs besides the child
/// and its readiness channel.
pub(crate) struct SuccessorWait<'a> {
    pub pid_file_path: &'a Path,
    pub old_pid: u32,
    pub budgets: ActivationBudgets,
    /// The successor's installed version, named in reports.
    pub installed_version_dir: &'a Path,
    /// Where the successor logs, named in reports.
    pub log_file: &'a Path,
    /// Publishes the activation pointer once the successor has committed.
    pub publish_on_commit: Option<PublishOnCommit<'a>>,
}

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

/// How often the coordinator logs that it is still waiting.
const PROGRESS_REPORT_INTERVAL: Duration = Duration::from_secs(10);

/// Wait for the successor `child` to take over the PID file.
///
/// Before the successor commits, the coordinator may abort it at the prepare
/// deadline (the predecessor was never signalled). Once it is seen to commit,
/// the activation pointer is published (`wait.publish_on_commit`) and the
/// successor is never killed; reaching the takeover backstop is reported with
/// the state the operator is actually in.
pub(crate) fn wait_for_activation_successor_ready(
    child: &mut std::process::Child,
    mut readiness: Option<ReadinessWaiter>,
    wait: SuccessorWait<'_>,
) -> Result<DaemonPidFile> {
    const POLL_INTERVAL: Duration = Duration::from_millis(50);
    let SuccessorWait {
        pid_file_path,
        old_pid,
        budgets,
        installed_version_dir,
        log_file,
        publish_on_commit,
    } = wait;
    let successor_pid = child.id();
    let started = Instant::now();
    let prepare_deadline = started + budgets.prepare;
    let takeover_deadline = started + budgets.takeover.max(budgets.prepare);
    let mut next_report = started + PROGRESS_REPORT_INTERVAL;
    // Set once we know the predecessor has been asked to drain (the record is
    // `committed` or later); from then on the successor is never killed and
    // the activation pointer is the successor's.
    let mut committed = false;
    // Set when the abort at the prepare deadline found the record in doubt
    // (`signalling`): the drain signal may have been delivered, so the
    // successor is not killed, but nothing says it was, so the pointer is not
    // published either. Superseded by `committed` once the record moves on or
    // the predecessor lets go (see `in_doubt_resolved_by_release`); the
    // successor exiting ends the wait either way.
    let mut in_doubt = false;
    let mut pointer = PointerAtCommit::Unchanged;
    loop {
        // (1) Crash detection. Authoritative for every successor on every OS,
        //     including a successor too old to signal readiness and the Windows
        //     case where the Event cannot observe death. This is also why a
        //     readiness `Died` probe below is treated as advisory: the daemon
        //     closes the channel right after signalling, so post-ready EOF is
        //     normal — only `try_wait` decides that the process actually exited.
        if let Some(status) = child.try_wait().with_context(|| {
            format!("waiting for successor daemon pid {successor_pid} to take over")
        })? {
            let record = successor_record(pid_file_path, successor_pid, old_pid);
            let after_commit = record.as_ref().is_some_and(|r| r.phase.is_committed())
                || committed
                || predecessor_released(pid_file_path, old_pid);
            if after_commit {
                // The predecessor is gone or going either way, so the
                // activation is the successor's even though it failed.
                if pointer == PointerAtCommit::Unchanged {
                    pointer = PointerAtCommit::publish(publish_on_commit, successor_pid);
                }
                bail!(
                    "successor daemon pid {successor_pid} exited with status {status} after predecessor daemon pid {old_pid} was told to drain, before taking over {} ({}); {}; {}; its log is {}",
                    pid_file_path.display(),
                    describe_record(record.as_ref()),
                    describe_daemon_state(pid_file_path, old_pid),
                    pointer.describe(installed_version_dir),
                    log_file.display()
                );
            }
            // Before commit. A record left `signalling` means the successor
            // died while sending the drain signal. The predecessor still holds
            // its PID file (had it let go, this would count as after commit
            // above), so whether the signal arrived shows only in what it does
            // next.
            let signal = if record.as_ref().is_some_and(|r| r.phase == HandoverPhase::Signalling) {
                "it exited while asking the predecessor to drain, before recording whether the signal was delivered"
            } else {
                "the predecessor was never signalled"
            };
            bail!(
                "successor daemon pid {successor_pid} exited with status {status} before taking over {} ({}); {signal}: {}; {}; its log is {}",
                pid_file_path.display(),
                describe_record(record.as_ref()),
                describe_daemon_state(pid_file_path, old_pid),
                pointer.describe(installed_version_dir),
                log_file.display()
            );
        }

        // (2) Takeover detection via the PID file. Covers an older successor that
        //     predates readiness signalling (it never sends the byte, but it does
        //     write the PID file), so a downgrade/rollback hand-off still works.
        if let Some(current) = read_pid_file_opt(pid_file_path)
            .with_context(|| format!("reading daemon PID file {}", pid_file_path.display()))?
        {
            if current.pid == successor_pid {
                if is_pid_alive(current.pid) {
                    return Ok(current);
                }
                bail!(
                    "successor daemon pid {successor_pid} wrote {} but is no longer alive",
                    pid_file_path.display()
                );
            }
            if current.pid != old_pid && is_pid_alive(current.pid) {
                bail!(
                    "daemon PID file {} was taken over by unexpected pid {}; expected successor pid {successor_pid}",
                    pid_file_path.display(),
                    current.pid
                );
            }
        }

        let now = Instant::now();
        if !committed {
            let record = successor_record(pid_file_path, successor_pid, old_pid);
            if record.as_ref().is_some_and(|r| r.phase.is_committed()) {
                committed = true;
                info!(
                    successor_pid,
                    old_pid,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "successor daemon committed the hand-over; waiting for it to take over"
                );
            } else if in_doubt_resolved_by_release(record.as_ref(), || {
                predecessor_released(pid_file_path, old_pid)
            }) {
                committed = true;
                info!(
                    successor_pid,
                    old_pid,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "successor daemon did not record its commit, but the predecessor let go while it was signalling; treating the hand-over as committed"
                );
            } else if now >= prepare_deadline {
                match abort_or_continue(child, pid_file_path, old_pid, budgets.prepare)? {
                    PastPrepare::Committed => committed = true,
                    PastPrepare::InDoubt => {
                        if !in_doubt {
                            warn!(
                                successor_pid,
                                old_pid,
                                "the successor's hand-over record is in doubt (signalling); not killing it and not publishing the activation pointer until it resolves"
                            );
                        }
                        in_doubt = true;
                    }
                }
            }
            if committed {
                // The point of no return has passed: the activation is the
                // successor's from now on, whether or not this coordinator is
                // still waiting when it finishes starting.
                pointer = PointerAtCommit::publish(publish_on_commit, successor_pid);
            }
        }
        if committed && now >= takeover_deadline {
            // Never kill a committed successor: the predecessor is already
            // shutting down, so killing it would leave no daemon at all. It
            // keeps running and finishes the takeover on its own.
            bail!(
                "{}",
                describe_committed_successor_still_starting(&CommittedSuccessor {
                    pid_file_path,
                    successor_pid,
                    old_pid,
                    waited: budgets.takeover,
                    record: successor_record(pid_file_path, successor_pid, old_pid).as_ref(),
                    pointer: &pointer,
                    installed_version_dir,
                    log_file,
                })
            );
        }
        if !committed && in_doubt && now >= takeover_deadline {
            // Neither killed (its signal may have been delivered) nor
            // committed (nothing says it was): report what is known.
            bail!(
                "successor daemon pid {successor_pid} has not recorded whether its drain signal reached predecessor daemon pid {old_pid} after {:?} ({}); it was left running: {}; {}; its log is {}",
                budgets.takeover,
                describe_record(successor_record(pid_file_path, successor_pid, old_pid).as_ref()),
                describe_daemon_state(pid_file_path, old_pid),
                pointer.describe(installed_version_dir),
                log_file.display()
            );
        }
        if now >= next_report {
            next_report = now + PROGRESS_REPORT_INTERVAL;
            info!(
                successor_pid,
                old_pid,
                elapsed_ms = started.elapsed().as_millis() as u64,
                committed,
                state = %describe_record(successor_record(pid_file_path, successor_pid, old_pid).as_ref()),
                "still waiting for the successor daemon to take over"
            );
        }

        // (3) Pace the loop on the readiness channel when we have one, so a new
        //     successor wakes us the instant it signals instead of sleeping the
        //     whole interval. All probe outcomes just loop back to the
        //     authoritative checks above; only a channel I/O fault disables the
        //     channel and reverts to a plain sleep.
        match readiness.as_ref() {
            Some(w) => match w.probe(POLL_INTERVAL) {
                ReadyProbe::Ready | ReadyProbe::Died | ReadyProbe::Pending => {}
                ReadyProbe::Io(err) => {
                    warn!(%err, "successor readiness probe failed; reverting to PID-file polling");
                    readiness = None;
                    std::thread::sleep(POLL_INTERVAL);
                }
            },
            None => std::thread::sleep(POLL_INTERVAL),
        }
    }
}

/// Whether an in-doubt record (`signalling`) has been resolved as committed by
/// observation: the predecessor has let go of its PID file (or exited).
///
/// A successor whose drain signal was delivered takes over even if it cannot
/// record `committed` (`SuccessorHandover::commit`), so its record can stay
/// `signalling` for the rest of the hand-over. A predecessor that was not
/// signalled keeps its PID file and keeps serving, so its letting go is the
/// proof that it was asked to drain (or is gone anyway, in which case the
/// successor is the only daemon left to serve). Treating it as committed keeps
/// the activation pointer published with the daemon that takes over, instead
/// of leaving it on the predecessor's version while that daemon is gone.
fn in_doubt_resolved_by_release(
    record: Option<&super::handover::HandoverRecord>,
    predecessor_released: impl FnOnce() -> bool,
) -> bool {
    record.is_some_and(|r| r.phase == HandoverPhase::Signalling) && predecessor_released()
}

/// Why the coordinator keeps waiting past the prepare deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PastPrepare {
    /// The successor committed (or, for a successor that predates the record,
    /// the predecessor let go): wait for the takeover, never kill it.
    Committed,
    /// The record reads `signalling` (see [`HandoverPhase::Signalling`]): do
    /// not kill the successor, and do not treat the hand-over as committed.
    InDoubt,
}

/// The prepare deadline has passed and the successor has not been seen to
/// commit. Abort atomically unless it commits first. Returns why to keep
/// waiting when it turns out to be committed or in doubt, and an error
/// describing the clean rollback otherwise.
fn abort_or_continue(
    child: &mut std::process::Child,
    pid_file_path: &Path,
    old_pid: u32,
    prepare: Duration,
) -> Result<PastPrepare> {
    let successor_pid = child.id();
    // A successor that predates the hand-over record never writes one. The
    // only evidence of its commit is the predecessor letting go; if it has,
    // the successor must be left to finish.
    let speaks_protocol = successor_record(pid_file_path, successor_pid, old_pid).is_some();
    if !speaks_protocol && predecessor_released(pid_file_path, old_pid) {
        info!(
            successor_pid,
            old_pid, "legacy successor: predecessor already released; waiting for takeover"
        );
        return Ok(PastPrepare::Committed);
    }
    let outcome = abort_unless_committed(pid_file_path, successor_pid, old_pid, || {
        let _ = child.kill();
        let _ = child.wait();
    })
    .with_context(|| {
        format!(
            "could not abort successor daemon pid {successor_pid} at the prepare deadline; it was left running and may still take over {}",
            pid_file_path.display()
        )
    })?;
    match outcome {
        AbortOutcome::AlreadyCommitted(record) => {
            info!(
                successor_pid,
                old_pid,
                phase = record.phase.as_str(),
                "successor daemon committed just before the prepare deadline; waiting for takeover"
            );
            Ok(PastPrepare::Committed)
        }
        AbortOutcome::InDoubt(_) => Ok(PastPrepare::InDoubt),
        AbortOutcome::Aborted { last } => {
            bail!(
                "successor daemon pid {successor_pid} did not take over {}: it did not finish preparing within {prepare:?} ({}); the hand-over was rolled back before the predecessor was signalled: {}",
                pid_file_path.display(),
                describe_record(last.as_ref()),
                describe_daemon_state(pid_file_path, old_pid)
            );
        }
    }
}

/// Whether the predecessor has let go of the PID file: it has exited, or the
/// PID file no longer names it.
fn predecessor_released(pid_file_path: &Path, old_pid: u32) -> bool {
    if !process_running(old_pid) {
        return true;
    }
    read_pid_file_opt(pid_file_path)
        .ok()
        .flatten()
        .is_none_or(|current| current.pid != old_pid)
}

/// One sentence on who, if anyone, is serving now — for error reports after a
/// failed hand-over.
///
/// It never says that no daemon is running while one holds the instance lock:
/// a daemon that is starting (or shutting down) holds the lock without a PID
/// file, and clients wait for it rather than start a second one
/// (`ah_server::client`, `Auto-Daemonization.md` § _PID file_).
pub(crate) fn describe_daemon_state(pid_file_path: &Path, old_pid: u32) -> String {
    let current = read_pid_file_opt(pid_file_path).ok().flatten();
    if let Some(current) = current.filter(|current| process_running(current.pid)) {
        return if current.pid == old_pid {
            format!(
                "predecessor daemon pid {old_pid} still owns the PID file {}",
                pid_file_path.display()
            )
        } else {
            format!(
                "the PID file {} names running daemon pid {}",
                pid_file_path.display(),
                current.pid
            )
        };
    }
    let predecessor = if process_running(old_pid) {
        format!("predecessor daemon pid {old_pid} is still running (shutting down); ")
    } else {
        String::new()
    };
    if ah_server::pidfile::daemon_instance_running(pid_file_path) {
        return format!(
            "{predecessor}no daemon is serving yet, but a daemon process holds the instance lock {} without a PID file (it is starting or shutting down), so `ah` commands wait for it (each up to {:?}, then fail) and never start a second daemon beside it",
            ah_server::pidfile::instance_lock_path(pid_file_path).display(),
            ah_server::client::daemon_discovery_timeout()
        );
    }
    if predecessor.is_empty() {
        "no daemon is running; the next `ah` command starts a fresh daemon".to_string()
    } else {
        format!(
            "{predecessor}it has released its PID file and instance lock and exits within its drain deadline; the next `ah` command starts a fresh daemon"
        )
    }
}

/// A committed successor the coordinator stopped waiting for.
pub(crate) struct CommittedSuccessor<'a> {
    pub pid_file_path: &'a Path,
    pub successor_pid: u32,
    pub old_pid: u32,
    pub waited: Duration,
    pub record: Option<&'a super::handover::HandoverRecord>,
    pub pointer: &'a PointerAtCommit,
    pub installed_version_dir: &'a Path,
    pub log_file: &'a Path,
}

/// The report for a committed successor that has not taken over within the
/// coordinator's backstop. The successor is left running (it is the only
/// daemon that can serve now), so the report says so, names the step it is
/// in, who holds the instance lock, where the activation pointer stands, and
/// what the operator can do.
pub(crate) fn describe_committed_successor_still_starting(s: &CommittedSuccessor<'_>) -> String {
    let CommittedSuccessor {
        pid_file_path,
        successor_pid,
        old_pid,
        waited,
        record,
        pointer,
        installed_version_dir,
        log_file,
    } = *s;
    if !process_running(successor_pid) {
        // It exited between the liveness check and this report.
        return format!(
            "successor daemon pid {successor_pid} committed the hand-over but exited without taking over {} ({}); {}; {}; its log is {}",
            pid_file_path.display(),
            describe_record(record),
            describe_daemon_state(pid_file_path, old_pid),
            pointer.describe(installed_version_dir),
            log_file.display()
        );
    }
    let predecessor = if process_running(old_pid) {
        format!("predecessor daemon pid {old_pid} is still shutting down")
    } else {
        format!("predecessor daemon pid {old_pid} has exited")
    };
    let lock = if ah_server::pidfile::daemon_instance_running(pid_file_path) {
        format!(
            "no daemon is serving yet; the instance lock {} is held, so `ah` commands wait for the successor (each up to {:?}, then fail) and never start a second daemon beside it",
            ah_server::pidfile::instance_lock_path(pid_file_path).display(),
            ah_server::client::daemon_discovery_timeout()
        )
    } else {
        "no daemon is serving yet and the successor has not taken the instance lock (it is still waiting for the predecessor)".to_string()
    };
    format!(
        "successor daemon pid {successor_pid} committed the hand-over and is still running, but has not published {} after {waited:?} ({}). It was left running to finish the takeover: {predecessor}; {lock}; {}. Follow its progress in {} or with `ah health`; if it never finishes, stop pid {successor_pid} and the next `ah` command starts a fresh daemon",
        pid_file_path.display(),
        describe_record(record),
        pointer.describe(installed_version_dir),
        log_file.display()
    )
}

/// Running and not merely awaiting reaping.
fn process_running(pid: u32) -> bool {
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

pub(crate) fn validate_upgrade_before_drain() -> Result<()> {
    let store_path = std::env::var_os("AH_ACTIVATION_STORE").map(std::path::PathBuf::from);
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

    let store = ah_activation_store::ActivationStore::open(&store_path)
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

    /// Issue `2026-11-17-a-client-cannot-tell-that-a-non-dumpable-daemon-runs-its-own-package`:
    /// a non-dumpable predecessor's environment is refused, and the `PATH`
    /// its PID file publishes is the one the successor inherits. A readable
    /// environment still decides, and any other failure, or a PID file that
    /// predates the field, gives none.
    #[test]
    fn a_refused_predecessor_environment_is_read_from_the_published_path() {
        let refused = || Err(io::Error::from(io::ErrorKind::PermissionDenied));
        let publishing = |path_env: Option<&str>| DaemonPidFile {
            pid: 4242,
            path_env: path_env.map(str::to_string),
            ..Default::default()
        };
        assert_eq!(
            predecessor_path_env_given(refused(), &publishing(Some("/home/u/.nix-profile/bin"))),
            Some(OsString::from("/home/u/.nix-profile/bin"))
        );
        assert_eq!(
            predecessor_path_env_given(refused(), &publishing(None)),
            None
        );
        assert_eq!(
            predecessor_path_env_given(
                Err(io::Error::from(io::ErrorKind::NotFound)),
                &publishing(Some("/published"))
            ),
            None
        );
        assert_eq!(
            predecessor_path_env_given(
                Ok(b"HOME=/home/u\0PATH=/from/environ\0".to_vec()),
                &publishing(Some("/published"))
            ),
            Some(OsString::from("/from/environ"))
        );
    }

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

    /// Only an in-doubt record is resolved by the predecessor letting go: a
    /// record before `signalling` (or none) never is — a legacy successor is
    /// handled by `abort_or_continue` — and a predecessor still holding its PID
    /// file leaves the record in doubt.
    #[test]
    #[serial_test::parallel(env)]
    fn in_doubt_is_resolved_only_by_the_predecessor_letting_go() {
        let record = |phase| super::super::handover::HandoverRecord {
            successor_pid: 2,
            predecessor_pid: 1,
            phase,
            updated_at_ms: 0,
            detail: None,
        };
        let signalling = record(HandoverPhase::Signalling);
        assert!(in_doubt_resolved_by_release(Some(&signalling), || true));
        assert!(!in_doubt_resolved_by_release(Some(&signalling), || false));
        for phase in [
            HandoverPhase::Preparing,
            HandoverPhase::Aborted,
            HandoverPhase::FailedBeforeCommit,
        ] {
            let r = record(phase);
            assert!(
                !in_doubt_resolved_by_release(Some(&r), || true),
                "{phase:?} must not be resolved as committed"
            );
        }
        assert!(!in_doubt_resolved_by_release(None, || true));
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
