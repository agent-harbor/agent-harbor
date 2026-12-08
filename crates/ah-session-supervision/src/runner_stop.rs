// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stopping a runner a supervisor knows only from its manifest, and
//! confirming the agent tree it recorded gone (Agent Session Supervision §4
//! step 6, §3.4, §5 "Implementation"; milestone M4).
//!
//! Two owners stop such a runner, and both use this module so there is one
//! kill path:
//!
//! - the executor's owner of a runner a restarted daemon adopted
//!   (`crates/ah-rest-server/src/executor/adopted_runner.rs`), when a stop or
//!   a cancel retires it;
//! - the physical stop of a fenced recovery replacement before terminal state
//!   is published ([`crate::replacement_stop`], SS-14).
//!
//! A stop has two steps, in this order:
//!
//! 1. **Retire the runner** ([`retire_recorded_runner`]), so it starts
//!    nothing more and publishes nothing more. A runner that is its own unit
//!    (`ah-runner-<session>-<generation>`, `specs/Live-Upgrades.md` § Who
//!    starts the runner) is stopped by its user manager, which retires every
//!    process of the unit, the agent's session cgroup included
//!    (`Delegate=yes`). Any other runner is signalled through a pidfd opened
//!    on the process whose start time is the recorded one: `SIGTERM`, then
//!    `SIGKILL` after a grace. A process holding the PID with another start
//!    time is not the runner and is never signalled; a runner recorded in
//!    another boot is gone and nothing is signalled.
//! 2. **Fence the agent's execution** the manifest records
//!    ([`fence_runner_execution`]) through the containment controller
//!    (`ExecutionContainmentRecord::fence`): its session cgroup's members and
//!    its root by identity are killed, and the tree is confirmed gone by the
//!    boundary that proved it (§3.4 rules 1 to 3). A manifest that records no
//!    execution is confirmed only when the session cgroup it prepared, if it
//!    names one, holds no process: an agent spawned into it just before the
//!    runner was retired, and not recorded yet, would be there.
//!
//! Every outcome that is not a confirmation is a [`StopRefusal`]: the tree is
//! then treated as still present (§4 step 6: "An unreachable execution is not
//! assumed dead").

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_local_db::{
    ReplacementAbsenceBoundary, ReplacementExecutionAbsence, ReplacementRunnerRetirement,
};
use ah_proc_contain::linux::{AbsenceProof, PidFd, recorded_cgroup_holds_processes};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::recorded_execution::{FenceOutcome, FenceRefusal};
use crate::runner_adoption::RunnerManifest;
use crate::session_oom::{ExecutionContainmentRecord, boot_id};

/// The runner a manifest names: its PID, its start time and, when the
/// manifest names one, its boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRunner {
    pub pid: u32,
    /// `proc(5)` field 22 of the runner, in clock ticks since boot.
    pub start_ticks: u64,
    /// The boot the runner was recorded in; `None` when the caller already
    /// knows it is this boot (an adoption validated it).
    pub boot_id: Option<String>,
}

impl RecordedRunner {
    /// The runner `manifest` names.
    ///
    /// # Errors
    ///
    /// [`StopRefusal::Unverifiable`] when the manifest has no start time or
    /// no boot: without them no process can be told to be the runner.
    pub fn from_manifest(manifest: &RunnerManifest) -> Result<Self, StopRefusal> {
        let start_ticks = manifest.process_start_ticks.ok_or_else(|| {
            StopRefusal::Unverifiable(format!(
                "the manifest names runner {} without its start time",
                manifest.pid
            ))
        })?;
        let boot_id = manifest.host_boot_id.clone().ok_or_else(|| {
            StopRefusal::Unverifiable(format!(
                "the manifest names runner {} without its boot",
                manifest.pid
            ))
        })?;
        Ok(Self {
            pid: manifest.pid,
            start_ticks,
            boot_id: Some(boot_id),
        })
    }
}

/// How long each step of a stop may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunnerStopTimings {
    /// How long a runner that is not its own unit has to end after `SIGTERM`
    /// before it is killed.
    pub term_grace: Duration,
    /// How long a retired runner, and then its agent's tree, have to be
    /// confirmed gone.
    pub confirm_timeout: Duration,
    /// How often whether a process or a unit still runs is read.
    pub poll: Duration,
}

impl Default for RunnerStopTimings {
    fn default() -> Self {
        Self {
            term_grace: Duration::from_secs(10),
            confirm_timeout: Duration::from_secs(10),
            poll: Duration::from_millis(100),
        }
    }
}

/// Why a stop did not confirm the runner or its agent's tree gone. Each
/// leaves the tree to be treated as still present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "refusal", content = "reason", rename_all = "snake_case")]
pub enum StopRefusal {
    /// The runner or the execution cannot be told: its identity, its `/proc`
    /// entry, its cgroup or the boot could not be read, or the record is not
    /// the one asked for.
    #[error("the replacement cannot be told: {0}")]
    Unverifiable(String),
    /// The recorded root runs outside its session cgroup.
    #[error("the recorded root runs outside its session cgroup: {0}")]
    OutsideContainment(String),
    /// Signalled or stopped, but not confirmed gone within the time given.
    #[error("the replacement was not confirmed gone: {0}")]
    NotConfirmedGone(String),
}

impl From<FenceRefusal> for StopRefusal {
    fn from(refusal: FenceRefusal) -> Self {
        match refusal {
            FenceRefusal::OutsideContainment(reason) => Self::OutsideContainment(reason),
            FenceRefusal::Unverifiable(reason) => Self::Unverifiable(reason),
            FenceRefusal::NotConfirmedGone(reason) => Self::NotConfirmedGone(reason),
        }
    }
}

/// The start time of `pid` (`/proc/<pid>/stat` field 22), `None` once it is
/// gone or a zombie.
fn live_start_ticks(pid: u32) -> Option<u64> {
    let signed = i32::try_from(pid).ok()?;
    match ah_proc_contain::walk::probe(signed) {
        ah_proc_contain::walk::Probe::Live(stat) if !stat.zombie => Some(stat.start),
        _ => None,
    }
}

/// Whether the process with `pid` and start time `start` still runs (a
/// zombie does not: it can neither start nor publish anything).
#[must_use]
pub fn runner_runs(pid: u32, start: u64) -> bool {
    live_start_ticks(pid) == Some(start)
}

/// Whether the user manager reports `unit` (without its `.service` suffix)
/// active or activating.
#[must_use]
pub fn unit_is_active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["--user", "is-active", "--quiet"])
        .arg(format!("{unit}.service"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Wait until `gone` holds, reading every `poll`, for at most `timeout`.
fn wait_until(timeout: Duration, poll: Duration, mut gone: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if gone() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(poll);
    }
}

/// Retire `runner` (step 1 of the [module docs](self)): stop `unit` when the
/// caller found the runner to be that unit's main process, or else signal it
/// through a pidfd, and confirm it gone.
///
/// # Errors
///
/// [`StopRefusal::Unverifiable`] when this boot cannot be read, or when the
/// runner still runs and no pidfd can be opened on it;
/// [`StopRefusal::NotConfirmedGone`] when it still runs after `SIGKILL` and
/// the confirmation timeout.
pub fn retire_recorded_runner(
    runner: &RecordedRunner,
    unit: Option<&str>,
    timings: RunnerStopTimings,
) -> Result<ReplacementRunnerRetirement, StopRefusal> {
    if let Some(recorded) = runner.boot_id.as_deref() {
        let current = boot_id().map_err(|error| {
            StopRefusal::Unverifiable(format!("cannot read the boot id: {error}"))
        })?;
        if current != recorded {
            return Ok(ReplacementRunnerRetirement::OtherBoot);
        }
    }
    let runs = || runner_runs(runner.pid, runner.start_ticks);
    if !runs() {
        return Ok(ReplacementRunnerRetirement::AlreadyGone);
    }
    if let Some(unit) = unit {
        info!(runner_pid = runner.pid, unit, "stopping the runner's unit");
        // `systemctl stop` waits for the stop job: every process of the unit
        // is signalled, and what is left is killed after `TimeoutStopSec`.
        let stopped = Command::new("systemctl")
            .args(["--user", "stop"])
            .arg(format!("{unit}.service"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match stopped {
            Ok(status) if status.success() => {
                if wait_until(timings.confirm_timeout, timings.poll, || {
                    !unit_is_active(unit) && !runs()
                }) {
                    return Ok(ReplacementRunnerRetirement::UnitStopped {
                        unit: unit.to_string(),
                    });
                }
                warn!(
                    runner_pid = runner.pid,
                    unit, "the runner's unit stopped but the runner still runs; signalling it"
                );
            }
            // The stop job did not complete: the runner is signalled below as
            // a runner outside a unit is, and the fence that follows confirms
            // its agent's tree gone.
            Ok(status) => {
                warn!(runner_pid = runner.pid, unit, %status, "the runner's unit did not stop; signalling the runner");
            }
            Err(error) => {
                warn!(runner_pid = runner.pid, unit, %error, "could not stop the runner's unit; signalling the runner");
            }
        }
    }
    // The pidfd names the process that held the PID when it was opened; it is
    // the runner only if that process has the recorded start time afterwards.
    let pidfd = match PidFd::open(runner.pid) {
        Ok(pidfd) if runs() => pidfd,
        Ok(_) => return Ok(ReplacementRunnerRetirement::AlreadyGone),
        Err(error) => {
            if !runs() {
                return Ok(ReplacementRunnerRetirement::AlreadyGone);
            }
            return Err(StopRefusal::Unverifiable(format!(
                "cannot open a pidfd on runner {}: {error}",
                runner.pid
            )));
        }
    };
    info!(runner_pid = runner.pid, "signalling the runner");
    let _ = pidfd.send_signal(libc::SIGTERM);
    if !wait_until(timings.term_grace, timings.poll, || !runs()) {
        warn!(
            runner_pid = runner.pid,
            "the runner outlived its grace; killing it"
        );
        let _ = pidfd.send_signal(libc::SIGKILL);
        if !wait_until(timings.confirm_timeout, timings.poll, || !runs()) {
            return Err(StopRefusal::NotConfirmedGone(format!(
                "runner {} still runs {:?} after SIGKILL",
                runner.pid, timings.confirm_timeout
            )));
        }
    }
    Ok(ReplacementRunnerRetirement::Signalled)
}

/// The agent's execution a manifest's `containment` records, when it records
/// one.
///
/// # Errors
///
/// [`StopRefusal::Unverifiable`] when it is malformed.
pub fn recorded_execution_of(
    containment: Option<&serde_json::Value>,
) -> Result<Option<ExecutionContainmentRecord>, StopRefusal> {
    containment
        .and_then(|containment| containment.get("execution"))
        .filter(|execution| !execution.is_null())
        .map(|execution| {
            serde_json::from_value::<ExecutionContainmentRecord>(execution.clone()).map_err(
                |error| {
                    StopRefusal::Unverifiable(format!(
                        "the manifest's execution is malformed: {error}"
                    ))
                },
            )
        })
        .transpose()
}

/// Fence the agent's execution the manifest's `containment` records, and
/// confirm it gone (step 2 of the [module docs](self)).
///
/// # Errors
///
/// A [`StopRefusal`] when the execution, or the prepared session cgroup of a
/// manifest that records none, is not confirmed empty.
pub fn fence_runner_execution(
    containment: Option<&serde_json::Value>,
    timeout: Duration,
) -> Result<ReplacementExecutionAbsence, StopRefusal> {
    if let Some(record) = recorded_execution_of(containment)? {
        return match record.fence(timeout)? {
            FenceOutcome::OtherBoot => Ok(ReplacementExecutionAbsence::OtherBoot),
            FenceOutcome::ConfirmedGone {
                signalled,
                proved_by,
            } => Ok(ReplacementExecutionAbsence::ConfirmedGone {
                cgroup: record.cgroup.display().to_string(),
                root_pid: record.root_pid,
                root_start_ticks: record.root_start_ticks,
                signalled,
                proved_by: match proved_by {
                    AbsenceProof::SessionCgroup => ReplacementAbsenceBoundary::SessionCgroup,
                    AbsenceProof::ProcessGroup => ReplacementAbsenceBoundary::ProcessGroup,
                },
            }),
        };
    }
    // No execution recorded: the agent never started, or it was spawned into
    // the prepared session cgroup and the runner was retired before it
    // recorded the root. The cgroup tells which.
    let Some(prepared) = containment
        .and_then(|containment| containment.get("cgroup"))
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
    else {
        return Ok(ReplacementExecutionAbsence::NotStarted);
    };
    match recorded_cgroup_holds_processes(&prepared) {
        Ok(Some(false) | None) => Ok(ReplacementExecutionAbsence::NotStarted),
        Ok(Some(true)) => Err(StopRefusal::NotConfirmedGone(format!(
            "the manifest records no execution, and its session cgroup {} holds processes",
            prepared.display()
        ))),
        Err(error) => Err(StopRefusal::Unverifiable(format!(
            "the session cgroup {} cannot be read: {error}",
            prepared.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A manifest without an execution or a prepared cgroup records an agent
    /// that never started; a malformed execution is refused, not ignored.
    #[test]
    fn a_manifest_without_an_execution_is_not_started_and_a_malformed_one_is_refused() {
        assert_eq!(
            fence_runner_execution(None, Duration::from_millis(10)),
            Ok(ReplacementExecutionAbsence::NotStarted)
        );
        let unavailable = serde_json::json!({"status": "unavailable", "reason": "no cgroup"});
        assert_eq!(
            fence_runner_execution(Some(&unavailable), Duration::from_millis(10)),
            Ok(ReplacementExecutionAbsence::NotStarted)
        );
        let malformed = serde_json::json!({"status": "running", "execution": {"root_pid": "x"}});
        assert!(matches!(
            fence_runner_execution(Some(&malformed), Duration::from_millis(10)),
            Err(StopRefusal::Unverifiable(_))
        ));
    }

    /// A runner recorded in another boot is gone; nothing is signalled.
    #[test]
    fn a_runner_of_another_boot_is_gone_without_a_signal() {
        let runner = RecordedRunner {
            pid: std::process::id(),
            start_ticks: live_start_ticks(std::process::id()).expect("own start time"),
            boot_id: Some("00000000-0000-0000-0000-000000000000".into()),
        };
        assert_eq!(
            retire_recorded_runner(&runner, None, RunnerStopTimings::default()),
            Ok(ReplacementRunnerRetirement::OtherBoot)
        );
    }

    /// A process holding the runner's PID with another start time is not the
    /// runner: the stop finds the runner gone and signals nothing (this test
    /// process holds the PID and survives).
    #[test]
    fn a_reused_runner_pid_is_never_signalled() {
        let own = std::process::id();
        let runner = RecordedRunner {
            pid: own,
            start_ticks: live_start_ticks(own).expect("own start time") + 1,
            boot_id: None,
        };
        assert_eq!(
            retire_recorded_runner(&runner, None, RunnerStopTimings::default()),
            Ok(ReplacementRunnerRetirement::AlreadyGone)
        );
    }
}
