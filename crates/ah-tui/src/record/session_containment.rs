// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The runner's session cgroup: the containment and the OOM evidence of the
//! agent execution it starts (Agent Session Supervision §3, §4 step 6, §5;
//! milestone M4, deliverables 5 and 12).
//!
//! On Linux, a recorded session's runner (`ah agent record --session-id`):
//!
//! 1. **establishes** its subtree in the delegated systemd unit it runs in and
//!    moves itself into the subtree's leaf
//!    ([`ah_proc_contain::linux::delegation`]), then creates the session
//!    cgroup beside that leaf ([`SessionContainer::with_cgroup`]);
//! 2. **prepares** the launch: the session cgroup holds nothing, the OOM
//!    baseline of its `memory.events` is taken, and both are written to the
//!    runner manifest *before* the agent starts (write-ahead), under
//!    `containment`;
//! 3. starts the agent through its PTY layer with the session cgroup to join
//!    ([`ah_proc_contain::session_join`]: the PTY child joins, then executes
//!    the agent in place, and starts nothing when the join fails), then
//!    **adopts** that root and records its birth identity
//!    (`ExecutionContainmentRecord`);
//! 4. when the agent ends, **observes the end**: the OOM evidence collected
//!    against the baseline, classified by `classify_termination`
//!    ([`ExecutionEndRecord`]), recorded in the manifest and logged, and then
//!    retires whatever the session left in its cgroup and confirms the
//!    cgroup empty before removing it.
//!
//! Where no session cgroup can be had (another platform, a unit without
//! `Delegate=yes`, no systemd), the runner runs the agent as before and the
//! manifest says why under `containment.reason`; nothing claims a
//! containment that does not exist.
//!
//! A runner that dies leaves the manifest with the baseline and the root's
//! identity, which is what a supervisor that lost its memory needs to tell
//! the execution, fence it, and collect its OOM evidence
//! (`ExecutionContainmentRecord::observe_end`).
//!
//! Delivering the end record to the daemon, beyond the manifest and the log,
//! is the runner protocol's (M4 deliverable 6); deciding recovery from it is
//! M5's.

use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
use tracing::info;
use tracing::warn;

#[cfg(target_os = "linux")]
use ah_proc_contain::ContainedProcess as _;
#[cfg(target_os = "linux")]
use ah_proc_contain::linux::SessionContainer;
#[cfg(target_os = "linux")]
use ah_proc_contain::linux::delegation::{
    RunnerParent, SystemctlDelegation, establish_runner_parent,
};
#[cfg(target_os = "linux")]
use ah_session_supervision::session_oom::{
    ExecutionEndRecord, PreparedSessionLaunch, SupervisedExecution, prepare_session_launch,
};

/// The manifest key this module owns.
pub(crate) const MANIFEST_KEY: &str = "containment";

/// The session cgroup's name in the runner's subtree.
#[cfg(target_os = "linux")]
const SESSION_CGROUP: &str = "session";

/// How long the root gets to show up in the session cgroup after its spawn.
#[cfg(target_os = "linux")]
const JOIN_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long retiring the session's leftovers may take at the end.
#[cfg(target_os = "linux")]
const RETIRE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

#[cfg(target_os = "linux")]
struct Established {
    container: SessionContainer,
    parent: RunnerParent,
    prepared: Option<PreparedSessionLaunch>,
    execution: Option<SupervisedExecution>,
    /// Whether the adopted root was seen in the session cgroup. Until it is,
    /// the adopted PID is not known to be the agent's: the PTY layer may
    /// have reaped a root that ended at once, and its PID may name another
    /// process by the time it was adopted.
    joined: bool,
}

/// The runner's session containment; see the [module docs](self).
///
/// Dropping it observes the end of an execution that has ended, records it
/// and retires the session cgroup; it kills nothing of an execution that is
/// still running.
pub(crate) struct RunnerContainment {
    manifest: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    established: Option<Established>,
    /// The agent's exit as the PTY layer reported it: the code, and whether
    /// it was a signal (whose number that layer does not report). Read only
    /// by the Linux end observation.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    exit: Option<(Option<u32>, bool)>,
}

/// Set `key` of the runner manifest at `path` to `value`, keeping the rest.
/// A manifest that no longer exists is left absent (the runner removes its
/// default manifest when it exits; writing would leave it behind).
pub(crate) fn update_manifest(path: &Path, key: &str, value: serde_json::Value) {
    let text = match std::fs::read(path) {
        Ok(text) => text,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                warn!(path = %path.display(), %error, "cannot read the runner manifest to update it");
            }
            return;
        }
    };
    let mut manifest: serde_json::Value = match serde_json::from_slice(&text) {
        Ok(manifest) => manifest,
        Err(error) => {
            warn!(path = %path.display(), %error, "the runner manifest is not JSON; not updating it");
            return;
        }
    };
    let Some(object) = manifest.as_object_mut() else {
        warn!(path = %path.display(), "the runner manifest is not a JSON object; not updating it");
        return;
    };
    object.insert(key.to_owned(), value);
    let bytes = match serde_json::to_vec_pretty(&manifest) {
        Ok(bytes) => bytes,
        Err(error) => {
            warn!(%error, "cannot serialize the runner manifest");
            return;
        }
    };
    if let Err(error) = ah_agents::agent_record::write_owner_only(path, &bytes) {
        warn!(path = %path.display(), %error, "cannot write the runner manifest");
    }
}

/// Set the manifest's [`MANIFEST_KEY`], when there is a manifest.
fn write_containment(manifest: Option<&Path>, value: serde_json::Value) {
    if let Some(path) = manifest {
        update_manifest(path, MANIFEST_KEY, value);
    }
}

impl RunnerContainment {
    /// Establish the session cgroup of the runner of `session_id`, whose
    /// manifest is `manifest`. Moves this process into its leaf on success.
    /// A runner of no recorded session has no containment.
    pub(crate) fn establish(session_id: Option<&str>, manifest: Option<&Path>) -> Self {
        let mut containment = Self {
            manifest: manifest.map(Path::to_path_buf),
            #[cfg(target_os = "linux")]
            established: None,
            exit: None,
        };
        let Some(session_id) = session_id else {
            return containment;
        };
        #[cfg(target_os = "linux")]
        {
            match establish_linux(session_id) {
                Ok(established) => {
                    info!(
                        cgroup = ?established.container.cgroup_dir(),
                        unit = %established.parent.unit,
                        memory = established.parent.memory_unavailable.is_none(),
                        "the session cgroup is established"
                    );
                    containment.established = Some(established);
                }
                Err(reason) => {
                    info!(%reason, "no session cgroup; the agent runs without one");
                    containment.write(serde_json::json!({
                        "status": "unavailable",
                        "reason": reason,
                    }));
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = session_id;
            containment.write(serde_json::json!({
                "status": "unavailable",
                "reason": "session cgroups are Linux-only",
            }));
        }
        containment
    }

    fn write(&self, value: serde_json::Value) {
        write_containment(self.manifest.as_deref(), value);
    }

    /// Before the agent starts: confirm the session cgroup empty, take the
    /// OOM baseline and record both (write-ahead). Returns the
    /// `cgroup.procs` the agent's PTY child must join, or `None` when the
    /// agent runs without a session cgroup.
    pub(crate) fn prepare(&mut self) -> Option<PathBuf> {
        #[cfg(target_os = "linux")]
        {
            let established = self.established.as_mut()?;
            match prepare_session_launch(&established.container) {
                Ok(prepared) => {
                    let join = prepared.join_target().to_path_buf();
                    let value = serde_json::json!({
                        "status": "prepared",
                        "unit": established.parent.unit,
                        "memory_unavailable": established.parent.memory_unavailable,
                        "cgroup": established.container.cgroup_dir(),
                        "oom_baseline": prepared.oom().as_ref().ok(),
                        "oom_baseline_unavailable": prepared.oom().as_ref().err(),
                    });
                    established.prepared = Some(prepared);
                    self.write(value);
                    Some(join)
                }
                Err(error) => {
                    warn!(%error, "the session cgroup cannot take the execution; the agent runs without it");
                    self.established = None;
                    self.write(serde_json::json!({
                        "status": "unavailable",
                        "reason": format!("the session cgroup cannot take the execution: {error}"),
                    }));
                    None
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        None
    }

    /// After the spawn: take over the root `pid` the PTY layer started and
    /// record its identity.
    pub(crate) fn adopt(&mut self, pid: Option<u32>) {
        #[cfg(target_os = "linux")]
        {
            let manifest = self.manifest.clone();
            let Some(established) = self.established.as_mut() else {
                return;
            };
            let Some(prepared) = established.prepared.take() else {
                return;
            };
            let Some(pid) = pid else {
                warn!("the PTY layer reports no pid for the agent; its execution is not adopted");
                write_containment(
                    manifest.as_deref(),
                    serde_json::json!({
                        "status": "not_adopted",
                        "reason": "the PTY layer reported no pid",
                        "cgroup": established.container.cgroup_dir(),
                    }),
                );
                return;
            };
            match prepared.adopt(&established.container, pid) {
                Ok(execution) => {
                    let joined = execution.process.wait_joined(JOIN_WAIT).unwrap_or(false);
                    let record = execution.containment_record();
                    if let Err(reason) = &record {
                        warn!(%reason, "cannot record the execution's containment identity");
                    }
                    let value = serde_json::json!({
                        "status": "running",
                        "unit": established.parent.unit,
                        "memory_unavailable": established.parent.memory_unavailable,
                        "joined": joined,
                        "execution": record.as_ref().ok(),
                        "execution_unrecorded": record.as_ref().err(),
                    });
                    established.execution = Some(execution);
                    established.joined = joined;
                    write_containment(manifest.as_deref(), value);
                }
                Err(error) => {
                    warn!(%error, pid, "the agent's execution could not be adopted");
                    write_containment(
                        manifest.as_deref(),
                        serde_json::json!({
                            "status": "not_adopted",
                            "reason": error.to_string(),
                            "cgroup": established.container.cgroup_dir(),
                        }),
                    );
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = pid;
    }

    /// The agent's exit, as the PTY layer reported it. Cheap; the evidence
    /// is collected when this is dropped.
    pub(crate) fn record_exit(&mut self, code: Option<u32>, signaled: bool) {
        self.exit.get_or_insert((code, signaled));
    }

    #[cfg(target_os = "linux")]
    fn finish(&mut self) {
        let Some(established) = self.established.take() else {
            return;
        };
        let Some(execution) = established.execution else {
            // No agent was started in it (an error before the spawn): the
            // empty session cgroup goes.
            if let Err(error) = established.container.remove() {
                warn!(%error, "an unused session cgroup is left in place");
            }
            return;
        };
        if let Some((Some(code), false)) = self.exit {
            execution.process.record_root_termination(
                ah_proc_contain::linux::RootTermination::Exited(code as i32),
            );
        }
        let root_ended = self.exit.is_some() || execution.process.root_termination().is_some();
        if !root_ended {
            // The runner ends while its agent runs (an error path): nothing
            // is observed or killed here. The manifest keeps the identity.
            warn!("the runner ends while its agent's execution runs; leaving it");
            return;
        }
        let end: ExecutionEndRecord = execution.end_record();
        info!(
            class = ?end.evidence.class(),
            cause = ?end.evidence.recovery_cause(),
            source = ?end.evidence.oom_source(),
            "the agent's execution ended"
        );
        // Whatever the session left in its cgroup is the session's, and goes
        // with it (§9.1: session-owned descendants are retired). Only for a
        // root seen in the session cgroup: the kill also signals the adopted
        // root by its identity, which for a root never seen there may be
        // another process's (see `Established::joined`). Without it the
        // cgroup is left to the unit's stop.
        let (kill, confirmed) = if established.joined {
            let kill = execution.process.kill().map_err(|error| error.to_string());
            (kill, execution.process.wait_empty(RETIRE_WAIT))
        } else {
            warn!("the agent was never seen in the session cgroup; nothing is signalled");
            (
                Err("the agent was never seen in the session cgroup".to_string()),
                Ok(false),
            )
        };
        let removed = match &confirmed {
            Ok(true) => established.container.remove().map_err(|error| error.to_string()),
            Ok(false) => Err("the session cgroup was not confirmed empty".to_string()),
            Err(error) => Err(error.to_string()),
        };
        if let Err(reason) = &removed {
            warn!(%reason, "the session cgroup is left in place");
        }
        let record = execution.containment_record().ok();
        self.write(serde_json::json!({
            "status": "ended",
            "unit": established.parent.unit,
            "execution": record,
            "end": end,
            "pty_exit": self.exit.map(|(code, signaled)| serde_json::json!({
                "code": code,
                "signaled": signaled,
            })),
            "retired": confirmed.as_ref().is_ok_and(|confirmed| *confirmed),
            "retire_error": kill.err(),
            "removed": removed.is_ok(),
        }));
    }
}

impl Drop for RunnerContainment {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        self.finish();
    }
}

/// The runner's subtree and its session cgroup.
#[cfg(target_os = "linux")]
fn establish_linux(session_id: &str) -> Result<Established, String> {
    // Unique per runner: the runner of a hand-over's next generation runs
    // beside this one while it stops.
    let plain = session_id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        && session_id.len() <= 128;
    let name = if plain {
        format!("ah-runner-{session_id}-{}", std::process::id())
    } else {
        format!("ah-runner-{}", std::process::id())
    };
    let parent = establish_runner_parent(&name, &SystemctlDelegation)?;
    let container = SessionContainer::with_cgroup(&parent.dir, SESSION_CGROUP)
        .map_err(|error| format!("creating the session cgroup: {error}"))?;
    Ok(Established {
        container,
        parent,
        prepared: None,
        execution: None,
        joined: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Updating keeps every other key and never recreates a removed
    /// manifest.
    #[test]
    fn a_manifest_update_keeps_the_rest_and_never_recreates_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.json");
        std::fs::write(
            &path,
            br#"{"schema":"agent-harbor.runner-manifest.v1","pid":7}"#,
        )
        .expect("manifest");
        update_manifest(
            &path,
            MANIFEST_KEY,
            serde_json::json!({"status": "prepared"}),
        );
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
        assert_eq!(manifest["pid"], 7);
        assert_eq!(manifest[MANIFEST_KEY]["status"], "prepared");
        std::fs::remove_file(&path).expect("remove");
        update_manifest(&path, MANIFEST_KEY, serde_json::json!({"status": "ended"}));
        assert!(!path.exists(), "a removed manifest was written again");
    }
}
