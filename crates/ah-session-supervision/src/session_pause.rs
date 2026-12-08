// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pausing and resuming a daemon-launched session by freezing its session
//! cgroup (Agent Session Supervision §4, "Pausing and resuming a
//! daemon-launched session", operator decision 2026-12-08; milestone M4,
//! deliverable 7).
//!
//! A session's work is every process in its containment, so a pause freezes
//! the session cgroup of §3.4 (the cgroup v2 `cgroup.freeze` interface,
//! <https://docs.kernel.org/admin-guide/cgroup-v2.html#core-interface-files>)
//! and with it the agent and every build and helper it started. The rules:
//!
//! - **Answered once the kernel confirms.** [`ExecutionContainmentRecord::freeze_session`]
//!   returns only once `cgroup.events` reports `frozen 1`, and
//!   [`ExecutionContainmentRecord::thaw_session`] once it reports `frozen 0`.
//!   A freeze the kernel does not confirm within the bound is undone and
//!   refused ([`SessionFreezeRefusal::NotConfirmed`]).
//! - **Only the session cgroup.** The cgroup frozen is the one the runner's
//!   manifest records for the execution of this session and epoch, checked
//!   as a fence checks it (`SessionContainer::reattach_cgroup`: under the
//!   cgroup v2 mount, normalized, a plain session name, never this process's
//!   own cgroup or an ancestor) and holding the recorded root under its
//!   birth identity. Nothing outside it is touched: not the runner's own
//!   leaf, not the daemon, not a shared service prepared outside the
//!   session's containment (§9.1).
//! - **Refused fallback.** A runner that records no session cgroup holding
//!   its agent (started without the containment of §3.4: no delegated unit,
//!   no user manager, or another platform) cannot be paused:
//!   [`SessionFreezeRefusal::NoSessionCgroup`] says why, and nothing is
//!   frozen. The caller then leaves the session's state unchanged; it never
//!   answers that a session is paused while its processes keep running.

use std::path::Path;
use std::time::Duration;

use ah_proc_contain::ContainError;
use ah_proc_contain::linux::SessionContainer;

use crate::recorded_execution::RecordedExecutionState;
use crate::runner_adoption::read_runner_manifest;
use crate::runner_stop::recorded_execution_of;
use crate::session_oom::ExecutionContainmentRecord;

/// How long the kernel has to report a session cgroup frozen or thawed. A
/// freeze completes once every task has reached its freezer trap, which on
/// a loaded host can take a moment; a cgroup that does not settle within it
/// is reported, not waited on forever.
pub const SESSION_FREEZE_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a session cgroup was not frozen or thawed. Either way the session's
/// state must be left as it was.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionFreezeRefusal {
    /// The session has no session cgroup holding its execution that can be
    /// frozen: the refused fallback of §4. Nothing was written.
    #[error("{0}")]
    NoSessionCgroup(String),
    /// The session cgroup was asked to freeze or thaw and the kernel did not
    /// confirm it (a freeze not confirmed is undone).
    #[error("{0}")]
    NotConfirmed(String),
}

/// The execution the runner manifest at `manifest_path` records for
/// `session_id` under `execution_epoch`, through whose session cgroup the
/// session is paused and resumed.
///
/// # Errors
///
/// [`SessionFreezeRefusal::NoSessionCgroup`] when the manifest cannot be
/// read (it must be the runner's own owner-only file), names another session
/// or epoch, or records no execution in a session cgroup; the reason the
/// runner wrote for having none is part of the message.
pub fn pausable_execution(
    manifest_path: &Path,
    session_id: &str,
    execution_epoch: u64,
) -> Result<ExecutionContainmentRecord, SessionFreezeRefusal> {
    let refuse = |why: String| Err(SessionFreezeRefusal::NoSessionCgroup(why));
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
        Ok(Some(record)) => Ok(record),
        Ok(None) => {
            let field = |key: &str| {
                containment
                    .and_then(|value| value.get(key))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            };
            let status = field("status").unwrap_or_else(|| "none".to_string());
            refuse(match field("reason") {
                Some(reason) => format!(
                    "its runner records no session cgroup holding its agent (containment \
                     {status}: {reason})"
                ),
                None => format!(
                    "its runner records no session cgroup holding its agent (containment \
                     {status})"
                ),
            })
        }
        Err(refusal) => refuse(refusal.to_string()),
    }
}

impl ExecutionContainmentRecord {
    /// Freeze the session cgroup of this execution and return once the
    /// kernel reports it frozen; see the [module docs](self). The recorded
    /// root must be running, under its birth identity and in this boot,
    /// inside the recorded session cgroup.
    ///
    /// # Errors
    ///
    /// A [`SessionFreezeRefusal`]; nothing is left frozen then.
    pub fn freeze_session(&self, timeout: Duration) -> Result<(), SessionFreezeRefusal> {
        match self.inspect() {
            RecordedExecutionState::Running { .. } => {}
            other => {
                return Err(SessionFreezeRefusal::NoSessionCgroup(not_running(
                    self, &other,
                )));
            }
        }
        let container = self.reattached()?;
        container
            .freeze_session(timeout)
            .map_err(|error| self.not_done("frozen", error))
    }

    /// Thaw the session cgroup of this execution and return once the kernel
    /// reports it thawed. The execution must still be in its session cgroup:
    /// its root running there, or ended with members left there.
    ///
    /// # Errors
    ///
    /// A [`SessionFreezeRefusal`].
    pub fn thaw_session(&self, timeout: Duration) -> Result<(), SessionFreezeRefusal> {
        match self.inspect() {
            RecordedExecutionState::Running { .. } | RecordedExecutionState::RootEnded { .. } => {}
            other => {
                return Err(SessionFreezeRefusal::NoSessionCgroup(not_running(
                    self, &other,
                )));
            }
        }
        let container = self.reattached()?;
        container.thaw_session(timeout).map_err(|error| self.not_done("thawed", error))
    }

    /// The recorded session cgroup, checked before anything is written to it.
    fn reattached(&self) -> Result<SessionContainer, SessionFreezeRefusal> {
        SessionContainer::reattach_cgroup(&self.cgroup).map_err(|error| {
            SessionFreezeRefusal::NoSessionCgroup(format!(
                "the recorded session cgroup {} cannot be used: {error}",
                self.cgroup.display()
            ))
        })
    }

    /// The refusal a failed freeze or thaw means.
    fn not_done(&self, what: &str, error: ContainError) -> SessionFreezeRefusal {
        match error {
            ContainError::FreezeNotSupported => SessionFreezeRefusal::NoSessionCgroup(format!(
                "the session cgroup {} has no cgroup.freeze",
                self.cgroup.display()
            )),
            ContainError::Timeout => SessionFreezeRefusal::NotConfirmed(format!(
                "the kernel did not report the session cgroup {} {what} in time",
                self.cgroup.display()
            )),
            other => SessionFreezeRefusal::NotConfirmed(format!(
                "the session cgroup {} was not {what}: {other}",
                self.cgroup.display()
            )),
        }
    }
}

/// Why an execution in `state` cannot be frozen or thawed.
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

    /// A runner that records no session cgroup cannot be paused, and the
    /// refusal carries the reason it wrote; a manifest of another session or
    /// epoch is not this execution's.
    #[test]
    fn a_session_without_a_session_cgroup_is_refused_with_the_runners_reason() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = manifest(
            dir.path(),
            &serde_json::json!({"status": "unavailable", "reason": "the unit is not delegated"}),
        );
        match pausable_execution(&path, "s1", 3) {
            Err(SessionFreezeRefusal::NoSessionCgroup(reason)) => {
                assert!(reason.contains("no session cgroup"), "{reason}");
                assert!(reason.contains("the unit is not delegated"), "{reason}");
            }
            other => panic!("not refused: {other:?}"),
        }
        assert!(matches!(
            pausable_execution(&path, "s2", 3),
            Err(SessionFreezeRefusal::NoSessionCgroup(_))
        ));
        assert!(matches!(
            pausable_execution(&path, "s1", 4),
            Err(SessionFreezeRefusal::NoSessionCgroup(_))
        ));
        assert!(matches!(
            pausable_execution(&dir.path().join("absent.json"), "s1", 3),
            Err(SessionFreezeRefusal::NoSessionCgroup(_))
        ));
    }

    /// A recorded cgroup path that is not a session cgroup under the cgroup
    /// mount is never written to, even when the recorded root is this live
    /// process: the freeze is refused before `cgroup.freeze` is touched.
    #[test]
    fn a_recorded_cgroup_outside_the_cgroup_mount_is_never_frozen() {
        let own = std::process::id();
        let start = match ah_proc_contain::walk::probe(i32::try_from(own).expect("pid")) {
            ah_proc_contain::walk::Probe::Live(stat) => stat.start,
            _ => panic!("own stat"),
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let record = ExecutionContainmentRecord {
            cgroup: dir.path().join("session"),
            root_pid: own,
            root_start_ticks: start,
            boot_id: crate::session_oom::boot_id().expect("boot id"),
            oom_baseline: None,
            oom_baseline_unavailable: None,
        };
        assert!(matches!(
            record.freeze_session(Duration::from_millis(100)),
            Err(SessionFreezeRefusal::NoSessionCgroup(_))
        ));
        assert!(matches!(
            record.thaw_session(Duration::from_millis(100)),
            Err(SessionFreezeRefusal::NoSessionCgroup(_))
        ));
        assert!(!dir.path().join("session").join("cgroup.freeze").exists());
    }
}
