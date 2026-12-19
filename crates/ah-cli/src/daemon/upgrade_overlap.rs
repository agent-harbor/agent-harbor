// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The activation coordinator's overlapping hand-over: it forks the successor
//! daemon (`--upgrade-from`) and waits for it to take over from the running
//! one (`specs/Daemon-Hot-Upgrades.md` § Current implementation).
//!
//! Compiled off macOS only. On macOS the daemon is launchd's job (DMI-AREQ1
//! decision D6), launchd runs one instance per label, and an activation hands
//! over in place instead: the daemon execs the new build under its own pid
//! (operator decision 2026-11-20, `super::exec_in_place`,
//! `ah_server::exec_handover`). The source guard
//! `every_daemon_start_path_is_a_listed_site`
//! (`crates/ah-server/tests/daemon_launchd_start.rs`) holds that this file
//! stays out of the macOS build.

use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::time::{Duration, Instant};

use ah_ipc::{ReadinessChannel, ReadinessWaiter, ReadyProbe};
use anyhow::{Context, Result, bail};
use tracing::{info, warn};

use super::handover::{
    AbortOutcome, HandoverPhase, abort_unless_committed, describe_record, successor_record,
};
use super::upgrade::{ActivationBudgets, process_running};
use super::{DaemonPidFile, is_pid_alive, read_pid_file_opt};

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
        .env("AH_RUNTIME_ROOT_CHANNEL", successor.runtime_channel);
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

    // The predecessor's `task_manager_sock`, the field every build writes and
    // reads: for an `AH_HOME` daemon the transition path
    // `$AH_HOME/task-manager.sock`. A successor that knows
    // `$AH_HOME/run/` serves that path and binds `run/` too; an older one
    // serves the path alone (`specs/Auto-Daemonization.md` AD-AREQ10).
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

    let (mut process, waiter) = start_successor(&mut cmd, successor.pid_file_path, &log_file)
        .with_context(|| {
            format!(
                "spawning successor daemon from {} for old pid {}",
                successor.daemon_bin.display(),
                successor.existing.pid
            )
        })?;
    info!(
        old_pid = successor.existing.pid,
        new_pid = process.id(),
        unit = process.unit().unwrap_or("none (a detached child, in this process's cgroup)"),
        runtime_root = %successor.runtime_root.display(),
        "spawned successor daemon"
    );
    wait_for_activation_successor_ready(
        &mut process,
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

/// The successor process the coordinator waits for.
pub(crate) enum SuccessorProcess {
    /// The main process of a transient user unit of its own, placed as a fresh
    /// daemon is (`specs/Process-Memory-Bounds.md` § Placement): it does not
    /// stay in the coordinator's cgroup, which may be the predecessor's unit,
    /// stopped with everything in it once the predecessor exits.
    Unit(ah_server::daemon_placement::StartedUnit),
    /// A detached child of the coordinator, in the coordinator's cgroup: the
    /// placement is `detached`, or `auto` found no user manager to start a
    /// unit.
    Child(std::process::Child),
}

impl SuccessorProcess {
    fn id(&self) -> u32 {
        match self {
            Self::Unit(unit) => unit.pid,
            Self::Child(child) => child.id(),
        }
    }

    fn unit(&self) -> Option<&str> {
        match self {
            Self::Unit(unit) => Some(&unit.unit),
            Self::Child(_) => None,
        }
    }

    /// How the successor ended, once it has: its exit status, or for a unit's
    /// main process, which is not this process's child, how the user manager
    /// reports the unit ended. The unit's process is watched through a pidfd
    /// (`StartedUnit::alive`), the death watch a fresh unit-placed daemon's
    /// spawner uses in place of the readiness pipe, which does not cross
    /// `systemd-run`.
    fn try_wait(&mut self) -> std::io::Result<Option<String>> {
        match self {
            Self::Child(child) => Ok(child.try_wait()?.map(|status| status.to_string())),
            Self::Unit(unit) => Ok((!unit.alive()).then(|| {
                let state = unit.end_state();
                format!(
                    "unit {}.service: {}",
                    unit.unit,
                    if state.is_empty() {
                        "collected, its end not known"
                    } else {
                        state.as_str()
                    }
                )
            })),
        }
    }

    /// Stop the successor and wait for it to be gone: the unit is stopped
    /// (`systemctl --user stop` returns once it has), the child killed and
    /// reaped.
    fn kill(&mut self) {
        match self {
            Self::Unit(unit) => ah_server::spawn::stop_user_unit(&unit.unit),
            Self::Child(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

/// The environment `cmd` gives its child: this process's, with the values
/// `cmd` sets or removes applied.
fn command_environment(cmd: &StdCommand) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    let mut environment: std::collections::BTreeMap<_, _> = std::env::vars_os().collect();
    for (key, value) in cmd.get_envs() {
        match value {
            Some(value) => environment.insert(key.to_os_string(), value.to_os_string()),
            None => environment.remove(key),
        };
    }
    environment.into_iter().collect()
}

/// Start the successor `cmd` describes, placed as a fresh daemon is
/// (`specs/Process-Memory-Bounds.md` § Placement, "The successor"): in a
/// transient user unit of its own with the daemon's memory limit, as
/// `AH_DAEMON_PLACEMENT` in its environment chooses, or else as a detached
/// child of the coordinator with a readiness channel.
///
/// The successor's standard output and error go to its log file either way,
/// as a unit's would to the unit's output: a successor that dies before its
/// logger is up says why there (the field case of 2026-12-19 died silently,
/// both sent to `/dev/null`).
fn start_successor(
    cmd: &mut StdCommand,
    pid_file: &Path,
    log_file: &Path,
) -> Result<(SuccessorProcess, Option<ReadinessWaiter>)> {
    let args: Vec<std::ffi::OsString> = std::iter::once(cmd.get_program())
        .chain(cmd.get_args())
        .map(std::ffi::OsStr::to_os_string)
        .collect();
    // No readiness pipe crosses `systemd-run`: a token the coordinator
    // inherited names a descriptor that means nothing to the unit.
    let environment: Vec<_> = command_environment(cmd)
        .into_iter()
        .filter(|(key, _)| key != ah_server::client::READY_TOKEN_ENV)
        .collect();
    if let Some(unit) =
        ah_server::daemon_placement::start(&ah_server::daemon_placement::DaemonSpawn {
            pid_file,
            args: &args,
            env: &environment,
            exact_env: true,
        })?
    {
        return Ok((SuccessorProcess::Unit(unit), None));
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
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_file)
        .with_context(|| format!("opening the successor's log {}", log_file.display()))?;
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .spawn()?;
    // The child inherited the (Unix) write FD at fork; drop our writer copy so the
    // read end can observe EOF if the successor dies without signalling.
    let waiter = readiness.map(|ch| ch.into_waiter());
    Ok((SuccessorProcess::Child(child), waiter))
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
    child: &mut SuccessorProcess,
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
    child: &mut SuccessorProcess,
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
    let outcome = abort_unless_committed(pid_file_path, successor_pid, old_pid, || child.kill())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::io;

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
}
