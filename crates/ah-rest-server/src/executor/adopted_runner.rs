// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executor's projection of a runner a restarted daemon adopted (Agent
//! Session Supervision §4 step 3, §9.2; milestone M4, "Rehydrate
//! RunningAgent/TaskExecutor projections from an adopted runner").
//!
//! The executor that launched a session owns its runner through the
//! [`AgentProcessHandle`] it registered in `running_tasks`: a stop or a cancel
//! retires the runner through it and joins it before the workspace is
//! released, pause and resume require the runner's control link because the
//! session has a running task, the session counts as the daemon's
//! ([`crate::dependencies::AgentProcessOwnership::DaemonManaged`]), and the
//! completion sweep settles the session from the handle's outcome. A daemon
//! that restarts loses that handle while the runner, its own unit, lives on.
//! Its recording aggregator adopts the runner when it reconnects
//! (`RecordingAggregator::admit_runner`), and its control link is attached to
//! this executor as any recorder's is ([`TaskExecutor::attach_recorder_control`]),
//! so input, PTY output and the runtime signals reach it again. What was
//! missing is the owner: [`TaskExecutor::adopt_runner`] registers one, built
//! from the adopted identity, so every path above treats the adopted runner
//! as it treated the one this daemon launched.
//!
//! The owner ([`own_adopted_runner`]) follows the runner by its PID and start
//! time, never by its PID alone. When it is asked to retire the runner:
//!
//! - **A runner that is its own unit** (`ah-runner-<session>-<generation>`,
//!   the placement where a user manager answers: `specs/Live-Upgrades.md`
//!   § Who starts the runner) is retired as the launch's owner retires it: the
//!   user manager stops the unit, which retires every process in it,
//!   including the agent's session cgroup the runner created inside it
//!   (`Delegate=yes`), and the stop returns once the unit is inactive.
//! - **Any other runner** (the daemon's own child where no user manager
//!   answers, which outlives a daemon killed outside a unit) is signalled
//!   through a pidfd opened on the process whose start time is the adopted
//!   one, `SIGTERM` and then `SIGKILL` after a grace.
//!
//! Either way the agent's execution the manifest records last (its session
//! cgroup, root PID and start time) is then fenced and confirmed gone
//! (`ExecutionContainmentRecord::fence`), so the owner returns only once the
//! exact tree is gone or the fence says why it cannot be confirmed. On a
//! natural end the outcome is the agent's termination as the runner's last
//! report to the ledger records it (`latest_runner_report`): the runner sends
//! its end record before its control link closes, and an adopted runner's
//! exit status is not this process's to wait for.

use super::*;

/// How often the owner of an adopted runner reads whether it still runs.
#[cfg(target_os = "linux")]
const ADOPTED_RUNNER_POLL: Duration = Duration::from_millis(500);

/// How long a runner that is not its own unit has to end after `SIGTERM`
/// before it is killed, as the daemon's own child is (`DetachedOwnerStop`).
#[cfg(target_os = "linux")]
const ADOPTED_RUNNER_TERM_GRACE: Duration = Duration::from_secs(10);

/// How long the agent's recorded execution has to be confirmed gone once its
/// runner is.
#[cfg(target_os = "linux")]
const ADOPTED_EXECUTION_FENCE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a natural end waits for the runner's unit to become inactive
/// after its main process ended, so the outcome is not resolved over the
/// unit's remaining processes.
#[cfg(target_os = "linux")]
const ADOPTED_UNIT_SETTLE: Duration = Duration::from_secs(30);

impl TaskExecutor {
    /// Own the runner of `session_id` that this daemon's recording aggregator
    /// adopted (see the [module docs](self)). Returns whether an owner was
    /// registered: `false` when the session already has one (this daemon
    /// launched it, or adopted it before), and on platforms where no
    /// identity can be adopted.
    ///
    /// # Errors
    ///
    /// When the session's record cannot be read.
    pub async fn adopt_runner(
        &self,
        session_id: &str,
        runner: crate::dependencies::AdoptedRunner,
    ) -> Result<bool> {
        #[cfg(target_os = "linux")]
        {
            let obligations = match self.session_store.get_session(session_id).await? {
                Some(session) => tenant_context_for_launch(&session.session).ok().map(|tenant| {
                    ah_local_db::SessionObligationStore::for_database(self.db.as_ref(), &tenant)
                }),
                None => None,
            };
            let unit = runner_unit_of(session_id, runner.pid, runner.start_ticks).await;
            let mut tasks = self.running_tasks.write().await;
            if tasks.contains_key(session_id) {
                debug!(
                    %session_id,
                    "the session already has an agent process owner; the adopted runner is not \
                     registered again"
                );
                return Ok(false);
            }
            info!(
                event = "adopted_runner_owned",
                %session_id,
                runner_pid = runner.pid,
                execution_epoch = runner.execution_epoch,
                unit = unit.as_deref().unwrap_or(""),
                "the executor owns the adopted runner"
            );
            let owned_session = session_id.to_string();
            let owner = AgentProcessHandle::adopt(move |cancel| {
                own_adopted_runner(owned_session, runner, unit, obligations, cancel)
            });
            tasks.insert(session_id.to_string(), owner);
            Ok(true)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (session_id, runner);
            Ok(false)
        }
    }
}

/// The start time of `pid` (`/proc/<pid>/stat` field 22), `None` once it is
/// gone or a zombie.
#[cfg(target_os = "linux")]
fn live_start_ticks(pid: u32) -> Option<u64> {
    let signed = i32::try_from(pid).ok()?;
    match ah_proc_contain::walk::probe(signed) {
        ah_proc_contain::walk::Probe::Live(stat) if !stat.zombie => Some(stat.start),
        _ => None,
    }
}

/// Whether the adopted runner (`pid` with start time `start`) still runs.
#[cfg(target_os = "linux")]
fn runner_runs(pid: u32, start: u64) -> bool {
    live_start_ticks(pid) == Some(start)
}

/// The unit `pid` is the main process of, when it runs as the transient unit
/// the daemon starts for `session_id`'s runners (`ah-runner-<session>-<n>`,
/// [`ah_core::task_manager_wire::runner_unit_name`]): its cgroup is in that
/// unit and the user manager names it the unit's main process. `None` for a
/// runner in any other cgroup, and when the process holding `pid` is not the
/// one started at `start` before and after both reads (a reused PID never
/// names a unit to stop).
#[cfg(target_os = "linux")]
async fn runner_unit_of(session_id: &str, pid: u32, start: u64) -> Option<String> {
    if !runner_runs(pid, start) {
        return None;
    }
    let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let path = cgroup.lines().find_map(|line| line.strip_prefix("0::"))?;
    let unit = runner_unit_in_cgroup(session_id, path)?;
    let output = tokio::process::Command::new("systemctl")
        .args(["--user", "show", "--property=MainPID", "--value"])
        .arg(format!("{unit}.service"))
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    let main_pid: u32 = String::from_utf8_lossy(&output.stdout).trim().parse().ok()?;
    (main_pid == pid && runner_runs(pid, start)).then_some(unit)
}

/// The runner unit of `session_id` the cgroup path `path` is in: the unit of
/// the nearest `.service` component (a runner moves itself into a leaf of its
/// delegated unit, `ah_proc_contain::linux::delegation::RUNNER_LEAF`), when
/// that unit is `ah-runner-<session_id>-<generation>`.
#[cfg(target_os = "linux")]
fn runner_unit_in_cgroup(session_id: &str, path: &str) -> Option<String> {
    let service = path.split('/').rev().find(|component| component.ends_with(".service"))?;
    let unit = service.strip_suffix(".service")?;
    let generation: u64 = unit.strip_prefix(&format!("ah-runner-{session_id}-"))?.parse().ok()?;
    (unit == ah_core::task_manager_wire::runner_unit_name(session_id, generation))
        .then(|| unit.to_string())
}

/// Follow and, on cancellation, retire an adopted runner; see the
/// [module docs](self).
#[cfg(target_os = "linux")]
async fn own_adopted_runner(
    session_id: String,
    runner: crate::dependencies::AdoptedRunner,
    unit: Option<String>,
    obligations: Option<ah_local_db::SessionObligationStore>,
    cancel: tokio_util::sync::CancellationToken,
) -> ah_core::agent_executor::AgentProcessOutcome {
    use ah_core::agent_executor::AgentProcessOutcome;

    let stopped = loop {
        if !runner_runs(runner.pid, runner.start_ticks) {
            break false;
        }
        tokio::select! {
            () = cancel.cancelled() => break true,
            () = sleep(ADOPTED_RUNNER_POLL) => {}
        }
    };
    let mut runner_left = false;
    if stopped {
        runner_left = !retire_adopted_runner(&session_id, &runner, unit.as_deref()).await;
    } else if let Some(unit) = unit.as_deref() {
        let deadline = tokio::time::Instant::now() + ADOPTED_UNIT_SETTLE;
        while unit_is_active(unit).await && tokio::time::Instant::now() < deadline {
            sleep(ADOPTED_RUNNER_POLL).await;
        }
    }
    let fenced = fence_recorded_execution(&session_id, &runner).await;
    if stopped {
        return match fenced {
            Ok(()) if runner_left => AgentProcessOutcome::failure(
                None,
                "the adopted runner could not be signalled and still runs",
            ),
            Ok(()) => {
                AgentProcessOutcome::failure(None, "agent process cancelled after retirement")
            }
            Err(why) => AgentProcessOutcome::failure(
                None,
                format!("the adopted runner was stopped, but {why}"),
            ),
        };
    }
    match fenced {
        Ok(()) => ended_outcome(&session_id, &runner, obligations.as_ref()).await,
        Err(why) => {
            AgentProcessOutcome::failure(None, format!("the adopted runner ended, but {why}"))
        }
    }
}

/// Retire the adopted runner: stop its unit, or signal it through a pidfd;
/// see the [module docs](self). Returns `true` once the runner is gone, and
/// `false` only when it still runs and cannot be signalled (its pidfd cannot
/// be opened).
#[cfg(target_os = "linux")]
async fn retire_adopted_runner(
    session_id: &str,
    runner: &crate::dependencies::AdoptedRunner,
    unit: Option<&str>,
) -> bool {
    if let Some(unit) = unit {
        info!(%session_id, unit, "stopping the adopted runner's unit");
        // `systemctl stop` waits for the stop job: every process of the unit
        // is signalled, and what is left is killed after `TimeoutStopSec`.
        let stopped = tokio::process::Command::new("systemctl")
            .args(["--user", "stop"])
            .arg(format!("{unit}.service"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await;
        match stopped {
            Ok(status) if status.success() => {
                while unit_is_active(unit).await || runner_runs(runner.pid, runner.start_ticks) {
                    sleep(ADOPTED_RUNNER_POLL).await;
                }
                return true;
            }
            // The stop job did not complete: the runner is not left to the
            // unit, it is signalled below as a runner outside one is, and
            // the fence that follows confirms its agent's tree gone.
            Ok(status) => {
                warn!(%session_id, unit, %status, "the adopted runner's unit did not stop; signalling the runner");
            }
            Err(error) => {
                warn!(%session_id, unit, %error, "could not stop the adopted runner's unit; signalling the runner");
            }
        }
    }
    // The pidfd names the process that held the PID when it was opened; it is
    // the runner only if that process has the adopted start time afterwards.
    let pidfd = match ah_proc_contain::linux::PidFd::open(runner.pid) {
        Ok(pidfd) if runner_runs(runner.pid, runner.start_ticks) => pidfd,
        Ok(_) => return true,
        Err(error) => {
            if !runner_runs(runner.pid, runner.start_ticks) {
                return true;
            }
            warn!(%session_id, runner_pid = runner.pid, %error, "cannot open a pidfd on the adopted runner; it is not signalled");
            return false;
        }
    };
    info!(%session_id, runner_pid = runner.pid, "signalling the adopted runner");
    let _ = pidfd.send_signal(libc::SIGTERM);
    let deadline = tokio::time::Instant::now() + ADOPTED_RUNNER_TERM_GRACE;
    while runner_runs(runner.pid, runner.start_ticks) {
        if tokio::time::Instant::now() >= deadline {
            warn!(%session_id, runner_pid = runner.pid, "the adopted runner outlived its grace; killing it");
            let _ = pidfd.send_signal(libc::SIGKILL);
            break;
        }
        sleep(ADOPTED_RUNNER_POLL).await;
    }
    while runner_runs(runner.pid, runner.start_ticks) {
        sleep(ADOPTED_RUNNER_POLL).await;
    }
    true
}

/// Fence the agent's execution the runner's manifest records last, and
/// confirm it gone. `Ok` when the manifest records none (the agent never
/// started) or the fence confirms it; otherwise why it is not confirmed.
#[cfg(target_os = "linux")]
async fn fence_recorded_execution(
    session_id: &str,
    runner: &crate::dependencies::AdoptedRunner,
) -> std::result::Result<(), String> {
    let manifest_path = runner.manifest_path.clone();
    let session = session_id.to_string();
    tokio::task::spawn_blocking(move || {
        use ah_session_supervision::recorded_execution::FenceOutcome;
        let manifest =
            ah_session_supervision::runner_adoption::read_runner_manifest(&manifest_path)
                .map_err(|error| format!("its manifest cannot be read: {error}"))?;
        let Some(execution) = manifest
            .containment
            .as_ref()
            .and_then(|containment| containment.get("execution"))
            .filter(|execution| !execution.is_null())
        else {
            return Ok(());
        };
        let record = serde_json::from_value::<
            ah_session_supervision::session_oom::ExecutionContainmentRecord,
        >(execution.clone())
        .map_err(|error| format!("its manifest's execution is malformed: {error}"))?;
        match record.fence(ADOPTED_EXECUTION_FENCE_TIMEOUT) {
            Ok(outcome @ (FenceOutcome::ConfirmedGone { .. } | FenceOutcome::OtherBoot)) => {
                debug!(session_id = %session, ?outcome, "the adopted runner's execution is gone");
                Ok(())
            }
            Err(refusal) => Err(format!(
                "its agent's execution is not confirmed gone: {refusal}"
            )),
        }
    })
    .await
    .unwrap_or_else(|error| Err(format!("the fence did not run: {error}")))
}

/// The outcome of an adopted runner that ended by itself: its agent's
/// termination as the runner's end report records it, or a failure naming
/// why it is unknown.
#[cfg(target_os = "linux")]
async fn ended_outcome(
    session_id: &str,
    runner: &crate::dependencies::AdoptedRunner,
    obligations: Option<&ah_local_db::SessionObligationStore>,
) -> ah_core::agent_executor::AgentProcessOutcome {
    use ah_core::agent_executor::AgentProcessOutcome;
    use ah_domain_types::session_supervision::{ProcessTermination, RunnerReportKind};

    let unknown = |why: &str| {
        AgentProcessOutcome::failure(
            None,
            format!("the adopted runner ended; its agent's exit status is unknown ({why})"),
        )
    };
    let Some(obligations) = obligations else {
        return unknown("the session's ledger cannot be read");
    };
    let report = match obligations.latest_runner_report(session_id).await {
        Ok(Some((report, _))) => report,
        Ok(None) => return unknown("the runner stored no report"),
        Err(error) => return unknown(&error.to_string()),
    };
    if report.kind != RunnerReportKind::Ended
        || report.execution_epoch != Some(runner.execution_epoch)
    {
        return unknown("the runner stored no end report of its epoch");
    }
    let termination = report
        .end
        .and_then(|end| {
            serde_json::from_value::<ah_session_supervision::session_oom::ExecutionEndRecord>(end)
                .ok()
        })
        .and_then(|end| end.observation.termination);
    match termination {
        Some(ProcessTermination::Exited { code: 0 }) => AgentProcessOutcome::success(Some(0)),
        Some(ProcessTermination::Exited { code }) => AgentProcessOutcome::failure(
            Some(code),
            format!("the adopted runner's agent exited with status {code}"),
        ),
        Some(ProcessTermination::Signaled { signal, .. }) => AgentProcessOutcome::failure(
            None,
            format!("the adopted runner's agent was ended by {signal:?}"),
        ),
        None => unknown("its end report records no termination"),
    }
}

/// Whether the user manager reports `unit` active (or activating).
#[cfg(target_os = "linux")]
async fn unit_is_active(unit: &str) -> bool {
    tokio::process::Command::new("systemctl")
        .args(["--user", "is-active", "--quiet"])
        .arg(format!("{unit}.service"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .is_ok_and(|status| status.success())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::runner_unit_in_cgroup;

    /// Only the unit the daemon starts for this session's runners is taken
    /// for the runner's own unit; the daemon's unit, another session's
    /// runner, a slice or a scope are not.
    #[test]
    fn only_the_sessions_runner_unit_is_its_unit() {
        let base = "/user.slice/user-1000.slice/user@1000.service/app.slice";
        assert_eq!(
            runner_unit_in_cgroup("s1", &format!("{base}/ah-runner-s1-1.service")),
            Some("ah-runner-s1-1".to_string())
        );
        // The leaf the runner moves itself into in its delegated unit.
        assert_eq!(
            runner_unit_in_cgroup("s1", &format!("{base}/ah-runner-s1-3.service/runner")),
            Some("ah-runner-s1-3".to_string())
        );
        for other in [
            format!("{base}/ah-daemon.service"),
            format!("{base}/ah-runner-s2-1.service"),
            format!("{base}/ah-runner-s1-x.service"),
            format!("{base}/ah-runner-s1-1.scope"),
            format!("{base}/ah-daemon.service/daemon"),
            format!("{base}/ah-runner-s1-.service"),
            format!("{base}/ah-runner-s1-01.service"),
        ] {
            assert_eq!(runner_unit_in_cgroup("s1", &other), None, "{other}");
        }
    }
}
