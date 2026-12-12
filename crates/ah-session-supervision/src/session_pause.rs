// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pausing and resuming a daemon-launched session (Agent Session Supervision
//! §4, "Pausing and resuming a daemon-launched session", operator decisions
//! 2026-12-08; milestone M4, deliverable 7).
//!
//! A session's work is every process in its containment, so a pause stops
//! the agent and every build and helper it started, and a resume lets all of
//! them go on. The session's containment controller does both
//! (`ah_proc_contain::linux::SessionContainedProcess`, the `ContainedProcess`
//! pause contract), with the first mechanism it can use for the execution
//! the runner's manifest records:
//!
//! - **The session cgroup** (preferred). A manifest that records the
//!   execution in a session cgroup ([`ExecutionContainmentRecord`]) is paused
//!   by freezing that cgroup through the cgroup v2 `cgroup.freeze` interface
//!   (<https://docs.kernel.org/admin-guide/cgroup-v2.html#core-interface-files>),
//!   answered once `cgroup.events` reports `frozen 1`
//!   ([`PauseMechanism::CgroupFreeze`]). The cgroup is the one the manifest
//!   records for this session and epoch, checked as a fence checks it
//!   (`SessionContainer::reattach_cgroup`: under the cgroup v2 mount,
//!   normalized, a plain session name, never this process's own cgroup or an
//!   ancestor) and holding the recorded root under its birth identity.
//! - **The process tree.** Where the session cgroup cannot be used (the
//!   runner recorded none, [`ProcessTreeRecord`]: no delegated unit, no user
//!   manager; the recorded cgroup cannot be read, written or frozen; the root
//!   runs outside it), the controller stops the exact tree with signals:
//!   `SIGSTOP` to the root's process group and to every descendant of the
//!   root, each checked against its birth identity, in passes repeated until
//!   one finds no member running, answered once every thread of every member
//!   reads `T` ([`PauseMechanism::SignalStop`]).
//!
//! The rules:
//!
//! - **Answered only once verified.** [`PausableExecution::pause`] returns
//!   only once the controller observed every process stopped, and
//!   [`PausableExecution::resume`] once it observed them running again.
//! - **Refused only when nothing works.** When no mechanism stops the whole
//!   tree within [`SESSION_PAUSE_TIMEOUT`] (a signal is refused, not every
//!   process is seen stopped in time), the controller undoes what it did and
//!   the pause is refused ([`SessionPauseRefusal::NotDone`]); a session with
//!   no running execution to pause is refused too
//!   ([`SessionPauseRefusal::NoExecution`]). The caller then leaves the
//!   session's state unchanged; it never answers that a session is paused
//!   while its processes keep running.
//! - **The mechanism is named.** The pause returns the mechanism it used,
//!   which the caller records with the paused state and names in its
//!   answer; the resume takes it and undoes exactly that mechanism, also in
//!   a daemon that restarted since the pause.
//! - **Only the session's containment.** Nothing outside it is touched: not
//!   the runner's own process or leaf, not the daemon, not a process holding
//!   a member's recycled PID, not a shared service prepared outside the
//!   session's containment (§9.1).

use std::path::Path;
use std::time::Duration;

use ah_proc_contain::linux::{SessionContainedProcess, SessionContainer, read_tree_root};
use ah_proc_contain::{ContainError, ContainedProcess as _, PauseMechanism};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::recorded_execution::RecordedExecutionState;
use crate::runner_adoption::read_runner_manifest;
use crate::runner_stop::recorded_execution_of;
use crate::session_oom::{ExecutionContainmentRecord, boot_id};

/// How long a pause has to observe every process of the session stopped,
/// and a resume to observe them running again. A freeze completes once every
/// task has reached its freezer trap and a signal stop once every member has
/// acted on `SIGSTOP`, which on a loaded host can take a moment; a tree that
/// does not settle within it is reported, not waited on forever.
pub const SESSION_PAUSE_TIMEOUT: Duration = Duration::from_secs(10);

/// The key of a runner manifest's `containment` under which a runner that
/// has no session cgroup records the process tree of its agent
/// ([`ProcessTreeRecord`]).
pub const PROCESS_TREE_KEY: &str = "process_tree";

/// The agent's process tree as a runner without a session cgroup records it
/// in its manifest, for the process-tree pause: the root (the agent the PTY
/// layer started, which leads a process group and a session of its own), its
/// birth identity, its process group and the boot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessTreeRecord {
    /// The root's PID.
    pub root_pid: u32,
    /// The root's start time (`proc(5)` field 22, clock ticks since boot).
    pub root_start_ticks: u64,
    /// The process group the pause signals: the root's own.
    pub process_group: u32,
    /// The host boot the root was started in.
    pub boot_id: String,
}

impl ProcessTreeRecord {
    /// The record of the root `pid`, read now. Call it right after the
    /// spawn, while the root has not been reaped.
    ///
    /// # Errors
    ///
    /// Why it cannot be read.
    pub fn of_root(pid: u32) -> Result<Self, String> {
        let root = read_tree_root(pid).map_err(|error| error.to_string())?;
        Ok(Self {
            root_pid: root.pid,
            root_start_ticks: root.start_ticks,
            process_group: root.process_group,
            boot_id: boot_id().map_err(|error| format!("cannot read the boot id: {error}"))?,
        })
    }
}

/// Why a session was not paused or resumed. Either way the session's state
/// must be left as it was.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionPauseRefusal {
    /// The session has no running execution that can be paused or resumed
    /// (the manifest records none, or it ended, or it belongs to another
    /// boot). Nothing was signalled or written.
    #[error("{0}")]
    NoExecution(String),
    /// No mechanism paused (resumed) the whole tree; what a pause did was
    /// undone.
    #[error("{0}")]
    NotDone(String),
}

/// The execution a runner manifest records, through which its session is
/// paused and resumed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PausableExecution {
    /// The runner records its agent in a session cgroup.
    SessionCgroup(ExecutionContainmentRecord),
    /// The runner has no session cgroup and records its agent's process
    /// tree.
    ProcessTree(ProcessTreeRecord),
}

/// The execution the runner manifest at `manifest_path` records for
/// `session_id` under `execution_epoch`.
///
/// # Errors
///
/// [`SessionPauseRefusal::NoExecution`] when the manifest cannot be read (it
/// must be the runner's own owner-only file), names another session or
/// epoch, or records neither an execution in a session cgroup nor a process
/// tree; the reason the runner wrote for having no session cgroup is part of
/// the message.
pub fn pausable_execution(
    manifest_path: &Path,
    session_id: &str,
    execution_epoch: u64,
) -> Result<PausableExecution, SessionPauseRefusal> {
    let refuse = |why: String| Err(SessionPauseRefusal::NoExecution(why));
    let manifest = match read_runner_manifest(manifest_path) {
        Ok(manifest) => manifest,
        Err(refusal) => return refuse(refusal.to_string()),
    };
    if manifest.session_id.as_deref() != Some(session_id) {
        return refuse(format!(
            "the runner manifest {} names session {:?}, not {session_id}",
            manifest_path.display(),
            manifest.session_id
        ));
    }
    if manifest.execution_epoch != Some(execution_epoch) {
        return refuse(format!(
            "the runner manifest {} names epoch {:?}, not the current epoch {execution_epoch}",
            manifest_path.display(),
            manifest.execution_epoch
        ));
    }
    let containment = manifest.containment.as_ref();
    match recorded_execution_of(containment) {
        Ok(Some(record)) => return Ok(PausableExecution::SessionCgroup(record)),
        Ok(None) => {}
        Err(refusal) => return refuse(refusal.to_string()),
    }
    if let Some(tree) = containment
        .and_then(|value| value.get(PROCESS_TREE_KEY))
        .filter(|tree| !tree.is_null())
    {
        return serde_json::from_value::<ProcessTreeRecord>(tree.clone())
            .map(PausableExecution::ProcessTree)
            .or_else(|error| refuse(format!("the manifest's process tree is malformed: {error}")));
    }
    let field = |key: &str| {
        containment
            .and_then(|value| value.get(key))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    let status = field("status").unwrap_or_else(|| "none".to_string());
    refuse(match field("reason") {
        Some(reason) => {
            format!("its runner records no execution of its agent (containment {status}: {reason})")
        }
        None => format!("its runner records no execution of its agent (containment {status})"),
    })
}

/// The label of the process-group container a process-tree pause uses.
const TREE_LABEL: &str = "session-pause";

impl PausableExecution {
    /// Pause the whole tree of this execution and return the mechanism that
    /// did it, once every process is observed stopped; see the
    /// [module docs](self).
    ///
    /// # Errors
    ///
    /// A [`SessionPauseRefusal`]; nothing is left paused then.
    pub fn pause(&self, timeout: Duration) -> Result<PauseMechanism, SessionPauseRefusal> {
        let tree = self.tree(false)?;
        tree.pause(timeout)
            .map_err(|error| not_done("paused", "stopped", error, timeout))
    }

    /// Undo a pause that used `mechanism`, once every process is observed
    /// running again; see the [module docs](self).
    ///
    /// # Errors
    ///
    /// A [`SessionPauseRefusal`].
    pub fn resume(
        &self,
        mechanism: PauseMechanism,
        timeout: Duration,
    ) -> Result<(), SessionPauseRefusal> {
        let tree = match (mechanism, self) {
            (PauseMechanism::CgroupFreeze, Self::SessionCgroup(record)) => {
                record.in_session_cgroup(true)?
            }
            (PauseMechanism::CgroupFreeze, Self::ProcessTree(_)) => {
                return Err(SessionPauseRefusal::NotDone(
                    "it was paused by freezing a session cgroup, and its runner records none \
                     to thaw"
                        .to_string(),
                ));
            }
            (PauseMechanism::SignalStop, _) => self.tree(true)?,
            (PauseMechanism::JobSuspend, _) => {
                return Err(SessionPauseRefusal::NotDone(
                    "it was paused by suspending a Job Object, which exists only on Windows"
                        .to_string(),
                ));
            }
        };
        tree.resume(mechanism, timeout)
            .map_err(|error| not_done("resumed", "running again", error, timeout))
    }

    /// The controller's handle on this execution's tree: its session cgroup
    /// when it can be used, and otherwise its process tree. `for_resume`
    /// also takes an execution whose root has ended while members remain in
    /// its session cgroup.
    fn tree(&self, for_resume: bool) -> Result<SessionContainedProcess, SessionPauseRefusal> {
        let (root_pid, root_start_ticks) = match self {
            Self::SessionCgroup(record) => match record.in_session_cgroup(for_resume) {
                Ok(tree) => return Ok(tree),
                Err(SessionPauseRefusal::NoExecution(reason)) => {
                    return Err(SessionPauseRefusal::NoExecution(reason));
                }
                Err(SessionPauseRefusal::NotDone(reason)) => {
                    warn!(%reason, "the session cgroup cannot be used; using the process tree");
                    (record.root_pid, record.root_start_ticks)
                }
            },
            Self::ProcessTree(tree) => {
                require_this_boot(&tree.boot_id)?;
                if tree.process_group != tree.root_pid {
                    return Err(SessionPauseRefusal::NotDone(format!(
                        "its agent (pid {}) was recorded in process group {}, not one it leads",
                        tree.root_pid, tree.process_group
                    )));
                }
                (tree.root_pid, tree.root_start_ticks)
            }
        };
        let container = SessionContainer::process_group_only(TREE_LABEL).map_err(|error| {
            SessionPauseRefusal::NotDone(format!("its process tree cannot be read: {error}"))
        })?;
        container
            .adopt_recorded_tree(root_pid, root_start_ticks)
            .map_err(|error| match error {
                ContainError::ContainerNotFound(_) => SessionPauseRefusal::NoExecution(format!(
                    "its agent (pid {root_pid}) is no longer running"
                )),
                other => SessionPauseRefusal::NotDone(format!(
                    "its process tree cannot be taken over: {other}"
                )),
            })
    }
}

impl ExecutionContainmentRecord {
    /// This execution in its recorded session cgroup, checked before
    /// anything is written to it: the recorded root running there under its
    /// birth identity in this boot (or, with `root_may_have_ended`, ended
    /// with members left there).
    ///
    /// # Errors
    ///
    /// [`SessionPauseRefusal::NoExecution`] when the execution has ended or
    /// belongs to another boot; [`SessionPauseRefusal::NotDone`] when the
    /// session cgroup cannot be used for it (the caller may use the process
    /// tree instead).
    fn in_session_cgroup(
        &self,
        root_may_have_ended: bool,
    ) -> Result<SessionContainedProcess, SessionPauseRefusal> {
        match self.inspect() {
            RecordedExecutionState::Running { .. } => {}
            RecordedExecutionState::RootEnded { .. } if root_may_have_ended => {}
            state @ (RecordedExecutionState::OtherBoot { .. }
            | RecordedExecutionState::Gone
            | RecordedExecutionState::RootEnded { .. }) => {
                return Err(SessionPauseRefusal::NoExecution(not_running(self, &state)));
            }
            state @ (RecordedExecutionState::OutsideContainment
            | RecordedExecutionState::Unverifiable { .. }) => {
                return Err(SessionPauseRefusal::NotDone(not_running(self, &state)));
            }
        }
        let cannot = |error: ContainError| {
            SessionPauseRefusal::NotDone(format!(
                "the recorded session cgroup {} cannot be used: {error}",
                self.cgroup.display()
            ))
        };
        SessionContainer::reattach_cgroup(&self.cgroup)
            .map_err(cannot)?
            .adopt_recorded_root(self.root_pid, self.root_start_ticks)
            .map_err(cannot)
    }
}

/// Refuse an execution recorded in another boot: none of its processes
/// exists, and what holds its PIDs now is not it.
fn require_this_boot(recorded: &str) -> Result<(), SessionPauseRefusal> {
    let current = boot_id().map_err(|error| {
        SessionPauseRefusal::NotDone(format!("cannot read the boot id: {error}"))
    })?;
    if current == recorded {
        Ok(())
    } else {
        Err(SessionPauseRefusal::NoExecution(format!(
            "its execution was recorded in another boot ({recorded})"
        )))
    }
}

/// The refusal a failed pause (`verb` "paused", seen `state` "stopped") or
/// resume means.
fn not_done(
    verb: &str,
    state: &str,
    error: ContainError,
    timeout: Duration,
) -> SessionPauseRefusal {
    SessionPauseRefusal::NotDone(match error {
        ContainError::Timeout => format!(
            "not every process of its tree was observed {state} within {timeout:?}, so it was \
             not {verb}"
        ),
        ContainError::FreezeNotSupported => {
            format!("no mechanism can stop its processes here, so it was not {verb}")
        }
        other => format!("its processes were not {verb}: {other}"),
    })
}

/// Why an execution in `state` cannot be paused or resumed through its
/// session cgroup.
fn not_running(record: &ExecutionContainmentRecord, state: &RecordedExecutionState) -> String {
    match state {
        RecordedExecutionState::OtherBoot { recorded_boot_id } => {
            format!("its execution was recorded in another boot ({recorded_boot_id})")
        }
        RecordedExecutionState::Gone => format!(
            "its execution has ended (pid {} is gone and {} holds nothing)",
            record.root_pid,
            record.cgroup.display()
        ),
        RecordedExecutionState::RootEnded { .. } => {
            format!("its agent (pid {}) has ended", record.root_pid)
        }
        RecordedExecutionState::OutsideContainment => format!(
            "its agent (pid {}) runs outside its session cgroup {}",
            record.root_pid,
            record.cgroup.display()
        ),
        RecordedExecutionState::Unverifiable { reason } => {
            format!("its execution cannot be told: {reason}")
        }
        RecordedExecutionState::Running { .. } => "its execution is running".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn manifest(dir: &Path, containment: &serde_json::Value) -> std::path::PathBuf {
        let path = dir.join("s1.json");
        let value = serde_json::json!({
            "schema": crate::runner_adoption::RUNNER_MANIFEST_SCHEMA,
            "pid": 7,
            "session_id": "s1",
            "execution_epoch": 3,
            "containment": containment,
        });
        std::fs::write(&path, serde_json::to_vec(&value).expect("json")).expect("manifest");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("mode");
        path
    }

    fn own_start() -> u64 {
        match ah_proc_contain::walk::probe(i32::try_from(std::process::id()).expect("pid")) {
            ah_proc_contain::walk::Probe::Live(stat) => stat.start,
            _ => panic!("own stat"),
        }
    }

    /// A runner that records no session cgroup and no process tree has no
    /// execution to pause, and the refusal carries the reason it wrote; one
    /// that records its process tree is paused through it; a manifest of
    /// another session or epoch is not this execution's.
    #[test]
    fn the_manifest_names_the_execution_a_pause_stops() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = manifest(
            dir.path(),
            &serde_json::json!({"status": "unavailable", "reason": "the unit is not delegated"}),
        );
        match pausable_execution(&path, "s1", 3) {
            Err(SessionPauseRefusal::NoExecution(reason)) => {
                assert!(reason.contains("records no execution"), "{reason}");
                assert!(reason.contains("the unit is not delegated"), "{reason}");
            }
            other => panic!("not refused: {other:?}"),
        }
        let tree = ProcessTreeRecord {
            root_pid: 41,
            root_start_ticks: 42,
            process_group: 41,
            boot_id: "b".to_string(),
        };
        let path = manifest(
            dir.path(),
            &serde_json::json!({
                "status": "unavailable",
                "reason": "the unit is not delegated",
                PROCESS_TREE_KEY: tree,
            }),
        );
        assert_eq!(
            pausable_execution(&path, "s1", 3),
            Ok(PausableExecution::ProcessTree(tree))
        );
        assert!(matches!(
            pausable_execution(&path, "s2", 3),
            Err(SessionPauseRefusal::NoExecution(_))
        ));
        assert!(matches!(
            pausable_execution(&path, "s1", 4),
            Err(SessionPauseRefusal::NoExecution(_))
        ));
        assert!(matches!(
            pausable_execution(&dir.path().join("absent.json"), "s1", 3),
            Err(SessionPauseRefusal::NoExecution(_))
        ));
    }

    /// A recorded cgroup path that is not a session cgroup under the cgroup
    /// mount is never written to; the process-tree fallback then refuses a
    /// root that is this process (a pause never stops its own caller), so
    /// nothing is frozen or stopped.
    #[test]
    fn a_recorded_cgroup_outside_the_cgroup_mount_is_never_frozen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let record = ExecutionContainmentRecord {
            cgroup: dir.path().join("session"),
            root_pid: std::process::id(),
            root_start_ticks: own_start(),
            boot_id: boot_id().expect("boot id"),
            oom_baseline: None,
            oom_baseline_unavailable: None,
        };
        let execution = PausableExecution::SessionCgroup(record);
        assert!(matches!(
            execution.pause(Duration::from_millis(100)),
            Err(SessionPauseRefusal::NotDone(_))
        ));
        assert!(matches!(
            execution.resume(PauseMechanism::CgroupFreeze, Duration::from_millis(100)),
            Err(SessionPauseRefusal::NotDone(_))
        ));
        assert!(!dir.path().join("session").join("cgroup.freeze").exists());
    }

    /// A recorded process tree whose root PID is now held by another process
    /// (its start time differs) is not paused, and that process is never
    /// stopped; a tree recorded in another boot is not paused either.
    #[test]
    fn a_recorded_tree_whose_root_pid_was_reused_is_never_stopped() {
        let mut outsider =
            std::process::Command::new("sleep").arg("600").spawn().expect("outsider");
        let pid = outsider.id();
        let start = match ah_proc_contain::walk::probe(i32::try_from(pid).expect("pid")) {
            ah_proc_contain::walk::Probe::Live(stat) => stat.start,
            _ => panic!("outsider stat"),
        };
        let reused = PausableExecution::ProcessTree(ProcessTreeRecord {
            root_pid: pid,
            root_start_ticks: start + 1,
            process_group: pid,
            boot_id: boot_id().expect("boot id"),
        });
        let refused = reused.pause(Duration::from_secs(1));
        let state = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let state = state.rsplit_once(')').map(|(_, rest)| rest.trim().to_string());
        let _ = outsider.kill();
        let _ = outsider.wait();
        assert!(
            matches!(refused, Err(SessionPauseRefusal::NoExecution(_))),
            "{refused:?}"
        );
        assert!(
            state.as_deref().is_some_and(|rest| !rest.starts_with('T')),
            "the process holding the recorded root's pid was stopped: {state:?}"
        );
        let other_boot = PausableExecution::ProcessTree(ProcessTreeRecord {
            root_pid: std::process::id(),
            root_start_ticks: own_start(),
            process_group: std::process::id(),
            boot_id: "00000000-0000-0000-0000-000000000000".to_string(),
        });
        assert!(matches!(
            other_boot.pause(Duration::from_secs(1)),
            Err(SessionPauseRefusal::NoExecution(_))
        ));
    }
}
