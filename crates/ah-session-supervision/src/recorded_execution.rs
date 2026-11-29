// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The execution a runner recorded, as a supervisor that lost its memory
//! finds it (Agent Session Supervision §4 steps 3 and 6, §9.2; milestone M4,
//! deliverables 5 and 7).
//!
//! A runner writes its execution's containment identity to its manifest
//! before and after the agent starts ([`ExecutionContainmentRecord`]: the
//! session cgroup, the root's PID and start time, the boot). A daemon that
//! restarted, or any supervisor that did not see the execution start, has
//! only that record. From it:
//!
//! - [`ExecutionContainmentRecord::inspect`] reads where the execution stands
//!   without signalling anything: the containment part of §4 step 3 ("validate
//!   process start time, boot identity, … containment … before adoption").
//!   The other identities step 3 names (executable, session identity, epoch)
//!   are not in this record; they are checked against the obligation by the
//!   adoption itself.
//! - [`ExecutionContainmentRecord::fence`] stops that exact tree and confirms
//!   it gone (§4 step 6, STONITH of an execution this process did not spawn),
//!   through `ah_proc_contain`'s session controller.
//!
//! The rules both follow:
//!
//! - **Another boot.** Start times count from the boot, and no process or
//!   cgroup survives a reboot, so an execution recorded in another boot is
//!   gone; nothing is signalled, because whatever holds its PID or its
//!   cgroup path now belongs to this boot (§9.2: the boot identity tells a
//!   host restart from a daemon restart).
//! - **PID reuse.** The root is the process with the recorded PID *and*
//!   start time; a process with the PID and another start time is not it and
//!   is never signalled.
//! - **No control, no confirmation.** A root present outside the recorded
//!   session cgroup (it never joined, or it moved out), and an execution whose
//!   `/proc` entry or cgroup cannot be read, are refused: the boundary a
//!   confirmation reads would not cover the tree, and an unreachable
//!   execution is not assumed dead (§4 step 6, §12.1: replacement is blocked
//!   when control over the old execution cannot be established).
//!
//! - [`ExecutionContainmentRecord::remove_ended_cgroups`] removes the empty
//!   cgroups an ended execution left (§3.4 rule 4, operator decision
//!   2026-11-25: rehydration owns that cleanup) and records each removal.
//!
//! Nothing here decides to fence: claiming recovery and advancing the epoch
//! come first (§4 step 5), and that decision is milestone M5's.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_proc_contain::ContainError;
use ah_proc_contain::ContainedProcess as _;
use ah_proc_contain::linux::delegation::RUNNER_LEAF;
use ah_proc_contain::linux::{
    AbsenceProof, RecordedCgroupRemoval, RecordedRoot, SessionContainer, read_recorded_execution,
    recorded_cgroup_holds_processes, remove_recorded_cgroup_if_empty,
};
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::session_oom::{ExecutionContainmentRecord, boot_id};

/// Where a recorded execution stands now ([`ExecutionContainmentRecord::inspect`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RecordedExecutionState {
    /// It was recorded in another boot, and so is gone.
    OtherBoot {
        /// The boot it was recorded in.
        recorded_boot_id: String,
    },
    /// Its root runs under the recorded identity in the session cgroup; the
    /// session cgroup's members, root included.
    Running { members: Vec<u32> },
    /// Its root is gone, and the session cgroup still holds processes.
    RootEnded { members: Vec<u32> },
    /// Its root is gone and the session cgroup is empty or removed.
    Gone,
    /// Its root runs under the recorded identity outside the session cgroup.
    OutsideContainment,
    /// It cannot be told.
    Unverifiable { reason: String },
}

/// What a fence established ([`ExecutionContainmentRecord::fence`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FenceOutcome {
    /// The exact tree is confirmed gone. `signalled` is whether anything of
    /// it was still present when the fence began; `proved_by` is the boundary
    /// whose reading proved it gone (Agent Session Supervision §3.4 rule 3).
    /// A recorded execution is always told through its session cgroup (a
    /// runner records one only when it has a session cgroup), so that is the
    /// boundary here.
    ConfirmedGone {
        signalled: bool,
        proved_by: AbsenceProof,
    },
    /// It was recorded in another boot; nothing was signalled.
    OtherBoot,
}

/// Why a fence did not confirm the execution gone. Each leaves the
/// execution to be treated as still present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "refusal", content = "reason", rename_all = "snake_case")]
pub enum FenceRefusal {
    /// The root runs outside the session cgroup.
    OutsideContainment(String),
    /// The boot, the root or the session cgroup could not be read.
    Unverifiable(String),
    /// Killed, but not confirmed gone within the time given.
    NotConfirmedGone(String),
}

impl std::fmt::Display for FenceRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OutsideContainment(reason) => {
                write!(
                    f,
                    "the recorded root runs outside its session cgroup: {reason}"
                )
            }
            Self::Unverifiable(reason) => {
                write!(f, "the recorded execution cannot be told: {reason}")
            }
            Self::NotConfirmedGone(reason) => {
                write!(f, "the recorded execution was not confirmed gone: {reason}")
            }
        }
    }
}

impl std::error::Error for FenceRefusal {}

/// Which cgroup of a runner's layout a [`CgroupRemoval`] is about
/// (`ah_proc_contain::linux::delegation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerCgroup {
    /// The session cgroup the execution ran in.
    Session,
    /// The runner's leaf beside it (`runner`), which held the runner process.
    RunnerLeaf,
    /// The runner's own subtree (`ah-runner-<session>-<pid>`) in the
    /// daemon's unit.
    RunnerSubtree,
}

/// What became of one cgroup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", content = "reason", rename_all = "snake_case")]
pub enum RemovalOutcome {
    /// It held no process and was removed.
    Removed,
    /// There was none at its path.
    AlreadyAbsent,
    /// It was left in place, for this reason.
    Kept(String),
}

/// The record of one removal (or of why it was not made).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CgroupRemoval {
    pub cgroup: RunnerCgroup,
    pub path: PathBuf,
    #[serde(flatten)]
    pub outcome: RemovalOutcome,
}

/// What [`ExecutionContainmentRecord::remove_ended_cgroups`] found and did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndedCgroupCleanup {
    /// How the execution was classified; only [`RecordedExecutionState::Gone`]
    /// is ended, and only then is anything removed.
    pub state: RecordedExecutionState,
    /// One entry per cgroup considered, in the order considered.
    pub removals: Vec<CgroupRemoval>,
}

/// The prefix of a runner subtree's name (`ah-runner-<session>-<pid>`,
/// `crates/ah-tui/src/record/session_containment.rs`). Rehydration removes no
/// other parent: a parent with another name is not a runner's subtree, and a
/// unit's cgroup is its manager's to remove.
const RUNNER_SUBTREE_PREFIX: &str = "ah-runner-";

/// This boot's id, or why it cannot be read.
fn current_boot() -> Result<String, String> {
    boot_id().map_err(|error| format!("cannot read the boot id: {error}"))
}

impl ExecutionContainmentRecord {
    /// Read where the recorded execution stands, signalling nothing; see the
    /// [module docs](self).
    #[must_use]
    pub fn inspect(&self) -> RecordedExecutionState {
        let current = match current_boot() {
            Ok(current) => current,
            Err(reason) => return RecordedExecutionState::Unverifiable { reason },
        };
        if current != self.boot_id {
            return RecordedExecutionState::OtherBoot {
                recorded_boot_id: self.boot_id.clone(),
            };
        }
        let reading =
            match read_recorded_execution(&self.cgroup, self.root_pid, self.root_start_ticks) {
                Ok(reading) => reading,
                Err(error) => {
                    return RecordedExecutionState::Unverifiable {
                        reason: error.to_string(),
                    };
                }
            };
        let (Some(members), Some(populated)) = (reading.members, reading.populated) else {
            return RecordedExecutionState::Unverifiable {
                reason: format!("cannot read the session cgroup {}", self.cgroup.display()),
            };
        };
        match reading.root {
            RecordedRoot::InSessionCgroup => RecordedExecutionState::Running { members },
            RecordedRoot::OutsideSessionCgroup => RecordedExecutionState::OutsideContainment,
            RecordedRoot::Unreadable => RecordedExecutionState::Unverifiable {
                reason: format!("cannot read /proc/{}", self.root_pid),
            },
            RecordedRoot::Gone if members.is_empty() && !populated => RecordedExecutionState::Gone,
            RecordedRoot::Gone => RecordedExecutionState::RootEnded { members },
        }
    }

    /// Stop the recorded execution's exact tree and confirm it gone within
    /// `timeout`; see the [module docs](self). The session cgroup is left in
    /// place.
    ///
    /// # Errors
    ///
    /// A [`FenceRefusal`] when the execution cannot be confirmed gone.
    pub fn fence(&self, timeout: Duration) -> Result<FenceOutcome, FenceRefusal> {
        let signalled = match self.inspect() {
            RecordedExecutionState::OtherBoot { .. } => return Ok(FenceOutcome::OtherBoot),
            RecordedExecutionState::Gone => false,
            RecordedExecutionState::Running { .. } | RecordedExecutionState::RootEnded { .. } => {
                true
            }
            RecordedExecutionState::OutsideContainment => {
                return Err(FenceRefusal::OutsideContainment(format!(
                    "pid {} is not in {}",
                    self.root_pid,
                    self.cgroup.display()
                )));
            }
            RecordedExecutionState::Unverifiable { reason } => {
                return Err(FenceRefusal::Unverifiable(reason));
            }
        };
        if !signalled && matches!(self.cgroup.try_exists(), Ok(false)) {
            // Root gone and no cgroup: nothing of it can be present. A cgroup
            // that cannot be stat'ed goes on to the reattach, which refuses it.
            return Ok(FenceOutcome::ConfirmedGone {
                signalled,
                proved_by: AbsenceProof::SessionCgroup,
            });
        }
        let container = SessionContainer::reattach_cgroup(&self.cgroup)
            .map_err(|error| FenceRefusal::Unverifiable(error.to_string()))?;
        let execution = container
            .adopt_recorded_root(self.root_pid, self.root_start_ticks)
            .map_err(refusal)?;
        // A failed kill still ran the identity kills (the controller falls
        // through a failed `cgroup.kill`); the confirmation decides, and the
        // error is reported when it does not confirm.
        let killed = if signalled {
            execution.kill().err()
        } else {
            None
        };
        match execution.wait_empty(timeout) {
            Ok(true) => match execution.absence_proof() {
                Some(proved_by) => Ok(FenceOutcome::ConfirmedGone {
                    signalled,
                    proved_by,
                }),
                // The controller names a boundary for every confirmation; a
                // confirmation without one is not taken as proof.
                None => Err(FenceRefusal::Unverifiable(
                    "the confirmation names no boundary".to_string(),
                )),
            },
            Ok(false) => Err(FenceRefusal::NotConfirmedGone(format!(
                "{} still holds processes after {timeout:?}{}",
                self.cgroup.display(),
                killed.map(|error| format!(" (kill: {error})")).unwrap_or_default()
            ))),
            Err(error) => Err(FenceRefusal::Unverifiable(error.to_string())),
        }
    }
}

impl ExecutionContainmentRecord {
    /// Remove the empty cgroups this execution left, when it is ended (Agent
    /// Session Supervision §3.4 rule 4): the session cgroup, then the runner's
    /// leaf and its subtree. Each removal, and each cgroup left in place with
    /// the reason, is recorded in the result and logged.
    ///
    /// - Nothing is removed unless [`Self::inspect`] reads
    ///   [`RecordedExecutionState::Gone`]: another boot left no cgroup to
    ///   remove, and a running or unreadable execution is not ended.
    /// - The session cgroup is left while the runner's leaf holds a process
    ///   (the runner still runs and removes it itself) or cannot be read.
    /// - The leaf and the subtree are left when the subtree is not an
    ///   `ah-runner-*` directory (a runner started as its own unit: the unit's
    ///   stop removes it) and when the session cgroup was not removed.
    /// - A cgroup that holds a process or a child cgroup is never removed:
    ///   the controller checks, and the kernel refuses (`EBUSY`).
    #[must_use]
    pub fn remove_ended_cgroups(&self) -> EndedCgroupCleanup {
        let state = self.inspect();
        let mut cleanup = EndedCgroupCleanup {
            state,
            removals: Vec::new(),
        };
        if cleanup.state != RecordedExecutionState::Gone {
            return cleanup;
        }
        let session = self.cgroup.clone();
        let Some(subtree) = session.parent().map(Path::to_path_buf) else {
            cleanup.note(RunnerCgroup::Session, session, kept("it has no parent"));
            return cleanup;
        };
        let leaf = subtree.join(RUNNER_LEAF);
        match recorded_cgroup_holds_processes(&leaf) {
            Ok(Some(false) | None) => {}
            Ok(Some(true)) => {
                cleanup.note(
                    RunnerCgroup::Session,
                    session,
                    kept(format!(
                        "the runner still runs in {}; it removes its session cgroup itself",
                        leaf.display()
                    )),
                );
                return cleanup;
            }
            Err(error) => {
                cleanup.note(
                    RunnerCgroup::Session,
                    session,
                    kept(format!("the runner's leaf cannot be read: {error}")),
                );
                return cleanup;
            }
        }
        let session_outcome = removal(&session);
        let session_gone = matches!(
            session_outcome,
            RemovalOutcome::Removed | RemovalOutcome::AlreadyAbsent
        );
        cleanup.note(RunnerCgroup::Session, session, session_outcome);
        let is_runner_subtree =
            subtree.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
                name.starts_with(RUNNER_SUBTREE_PREFIX)
                    && ![".service", ".scope", ".slice"].iter().any(|unit| name.ends_with(unit))
            });
        let left = if !session_gone {
            Some("the session cgroup was not removed".to_string())
        } else if !is_runner_subtree {
            Some(format!(
                "{} is not a runner subtree ({RUNNER_SUBTREE_PREFIX}*, not a unit); its unit's \
                 stop removes it",
                subtree.display()
            ))
        } else {
            None
        };
        if let Some(reason) = left {
            cleanup.note(RunnerCgroup::RunnerLeaf, leaf, kept(reason.clone()));
            cleanup.note(RunnerCgroup::RunnerSubtree, subtree, kept(reason));
            return cleanup;
        }
        let leaf_outcome = removal(&leaf);
        let leaf_gone = matches!(
            leaf_outcome,
            RemovalOutcome::Removed | RemovalOutcome::AlreadyAbsent
        );
        cleanup.note(RunnerCgroup::RunnerLeaf, leaf, leaf_outcome);
        let subtree_outcome = if leaf_gone {
            removal(&subtree)
        } else {
            kept("the runner's leaf was not removed")
        };
        cleanup.note(RunnerCgroup::RunnerSubtree, subtree, subtree_outcome);
        cleanup
    }
}

impl EndedCgroupCleanup {
    /// Record, and log, what became of one cgroup.
    fn note(&mut self, cgroup: RunnerCgroup, path: PathBuf, outcome: RemovalOutcome) {
        info!(?cgroup, path = %path.display(), ?outcome, "ended execution's cgroup");
        self.removals.push(CgroupRemoval {
            cgroup,
            path,
            outcome,
        });
    }
}

fn kept(reason: impl Into<String>) -> RemovalOutcome {
    RemovalOutcome::Kept(reason.into())
}

/// Remove one recorded cgroup when it is empty, as a [`RemovalOutcome`].
fn removal(dir: &Path) -> RemovalOutcome {
    match remove_recorded_cgroup_if_empty(dir) {
        Ok(RecordedCgroupRemoval::Removed) => RemovalOutcome::Removed,
        Ok(RecordedCgroupRemoval::Absent) => RemovalOutcome::AlreadyAbsent,
        Err(error) => RemovalOutcome::Kept(error.to_string()),
    }
}

/// The refusal an error of [`SessionContainer::adopt_recorded_root`] means
/// for a fence: it refuses a root outside the session cgroup as not
/// supported.
fn refusal(error: ContainError) -> FenceRefusal {
    match error {
        ContainError::NotSupported(reason) => FenceRefusal::OutsideContainment(reason),
        ContainError::NotConfirmedGone(reason) => FenceRefusal::NotConfirmedGone(reason),
        other => FenceRefusal::Unverifiable(other.to_string()),
    }
}
