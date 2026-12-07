// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a supervisor that lost its memory may adopt the runner a runner
//! manifest names (Agent Session Supervision §4 step 3 and §9.2; milestone
//! M4, deliverable 4).
//!
//! A runner writes its manifest before its agent starts (write-ahead,
//! `crates/ah-tui/src/record.rs`, `write_runner_manifest`): the runner's PID,
//! start time and host boot, the session, the execution epoch and execution
//! id the daemon's launch handed it (`--execution-epoch`, `--execution-id`),
//! its executable, its sockets and runtime, its substrate (native or remote
//! identities, none for a local process) and, once the agent runs, its
//! containment (`crates/ah-tui/src/record/session_containment.rs`). The file
//! is owner-only and holds no secret: the agent's arguments are redacted as
//! a launch capsule's are (`ah_local_db::redact_launch_arguments`) and no
//! environment value is written.
//!
//! A daemon that restarts finds the obligation in its ledger and the runner
//! reconnecting on its control socket. Before it treats that runner as the
//! obligation's execution it checks, with [`validate_runner_adoption`]:
//!
//! - **The manifest is the runner's own.** A regular file (no link
//!   followed), this user's, readable by no one else, within
//!   [`MAX_RUNNER_MANIFEST_BYTES`], of [`RUNNER_MANIFEST_SCHEMA`].
//! - **Same session, same epoch, same execution.** The manifest names the
//!   obligation's session, its *current* execution epoch (a runner of an
//!   earlier epoch is stale, §4 step 5: only the current epoch may publish)
//!   and its execution id.
//! - **Same process.** The manifest's PID and start time are the identity
//!   the obligation published (`process_id`, `process_birth_identity`), the
//!   process holding that PID now has that start time (a reused PID is
//!   refused), and, when the caller knows it, the process the kernel attests
//!   on the reconnecting connection is that PID.
//! - **Same boot.** The manifest's boot and the obligation's are this boot:
//!   start times count from the boot, so another boot's identity names
//!   nothing here.
//! - **Same executable.** The process runs the executable the manifest names.
//! - **Containment holds.** When the manifest records the agent's execution
//!   in a session cgroup, [`ExecutionContainmentRecord::inspect`] must not
//!   find it outside its cgroup, in another boot, or unreadable.
//!
//! Nothing here signals a process or writes the ledger. Adopting changes no
//! epoch and no identity (§5: "Same current-epoch execution reconnects
//! during salvage — validate and adopt it", with no recovery input); fencing
//! an execution that fails is a recovery decision, milestone M5's.

use std::path::Path;

use serde::Deserialize;

/// The schema a runner manifest declares.
pub const RUNNER_MANIFEST_SCHEMA: &str = "agent-harbor.runner-manifest.v1";

/// The largest runner manifest read. A manifest holds identities, paths and
/// a redacted command line; anything larger is not one.
pub const MAX_RUNNER_MANIFEST_BYTES: u64 = 1024 * 1024;

/// The prefix of a Linux process birth identity as the obligation records it
/// (`production_launch::local_process_identity`).
pub const LINUX_STARTTIME_PREFIX: &str = "linux-starttime:";

/// The part of a runner manifest adoption reads. Unknown fields are kept out
/// of this type on purpose: the manifest carries more (sockets, runtime,
/// hand-over state), which adoption does not decide on.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RunnerManifest {
    pub schema: String,
    /// The runner's PID.
    pub pid: u32,
    /// The runner's start time (`proc(5)` field 22), where the platform has
    /// one.
    #[serde(default)]
    pub process_start_ticks: Option<u64>,
    /// The host boot the runner started in.
    #[serde(default)]
    pub host_boot_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    /// The execution epoch the daemon's launch handed the runner.
    #[serde(default)]
    pub execution_epoch: Option<u64>,
    /// The execution id of the launch's allocation.
    #[serde(default)]
    pub execution_id: Option<String>,
    /// The runner's executable, as the runner resolved it at start.
    #[serde(default)]
    pub executable: Option<String>,
    /// What the runner records of its agent's containment.
    #[serde(default)]
    pub containment: Option<serde_json::Value>,
}

/// What the obligation recorded of the execution a runner must be: the
/// columns of `session_obligations` adoption compares the manifest with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRunnerExecution {
    pub session_id: String,
    /// The obligation's current execution epoch.
    pub execution_epoch: u64,
    /// The published execution identity's id.
    pub execution_id: String,
    /// The published process id.
    pub process_id: i64,
    /// The published birth identity (`linux-starttime:<ticks>` on Linux).
    pub process_birth_identity: String,
    /// The host boot the identity was published in.
    pub host_boot_id: String,
}

impl RecordedRunnerExecution {
    /// What `obligation` recorded, when it is an open obligation with a
    /// published process identity; otherwise why there is nothing to adopt.
    ///
    /// # Errors
    ///
    /// [`AdoptionRefusal::ObligationTerminal`] or
    /// [`AdoptionRefusal::NoRecordedIdentity`].
    pub fn from_obligation(
        obligation: &ah_local_db::SessionObligation,
    ) -> Result<Self, AdoptionRefusal> {
        if obligation.desired_progress() == ah_domain_types::DesiredProgress::Terminal {
            return Err(AdoptionRefusal::ObligationTerminal);
        }
        let identity = obligation
            .execution_identity
            .as_ref()
            .ok_or(AdoptionRefusal::NoRecordedIdentity)?;
        let (Some(process_id), Some(birth)) =
            (identity.process_id, identity.process_birth_identity.clone())
        else {
            return Err(AdoptionRefusal::NoRecordedIdentity);
        };
        Ok(Self {
            session_id: obligation.session_id.clone(),
            execution_epoch: obligation.execution_epoch,
            execution_id: identity.execution_id.clone(),
            process_id,
            process_birth_identity: birth,
            host_boot_id: identity.host_boot_id.clone(),
        })
    }
}

/// Why a runner is not adopted. Each leaves the obligation as it is: the
/// runner is not treated as its execution, and what happens to it is a
/// recovery decision (M5).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AdoptionRefusal {
    #[error("the runner manifest cannot be read: {0}")]
    ManifestUnreadable(String),
    #[error("the runner manifest is not the runner's own: {0}")]
    ManifestNotOwnerOnly(String),
    #[error("the runner manifest is malformed: {0}")]
    ManifestMalformed(String),
    #[error("the obligation is terminal")]
    ObligationTerminal,
    #[error("the obligation has no published process identity")]
    NoRecordedIdentity,
    #[error("the manifest names session {manifest:?}, not {recorded}")]
    OtherSession {
        manifest: Option<String>,
        recorded: String,
    },
    #[error("the manifest records no execution epoch")]
    NoEpoch,
    #[error("the runner serves epoch {manifest}, the obligation's current epoch is {current}")]
    StaleEpoch { manifest: u64, current: u64 },
    #[error("the manifest names execution {manifest:?}, the obligation {recorded}")]
    OtherExecution {
        manifest: Option<String>,
        recorded: String,
    },
    #[error(
        "the manifest names runner {pid} started at {start:?}, the obligation published {recorded}"
    )]
    NotTheRecordedRunner {
        pid: u32,
        start: Option<u64>,
        recorded: String,
    },
    #[error("the reconnecting process is {peer}, the manifest names {pid}")]
    OtherPeer { peer: u32, pid: u32 },
    #[error(
        "the manifest's boot {manifest:?} or the obligation's {recorded} is not this boot {current}"
    )]
    OtherBoot {
        manifest: Option<String>,
        recorded: String,
        current: String,
    },
    #[error(
        "process {pid} now has start time {found}, not the recorded {recorded}: the PID was reused"
    )]
    PidReused { pid: u32, recorded: u64, found: u64 },
    #[error("runner {0} is gone")]
    RunnerGone(u32),
    #[error("runner {pid} runs {found}, not the recorded {recorded:?}")]
    OtherExecutable {
        pid: u32,
        recorded: Option<String>,
        found: String,
    },
    #[error("the recorded containment refuses adoption: {0}")]
    Containment(String),
    #[error("the runner cannot be told: {0}")]
    Unverifiable(String),
}

/// A runner that passed every check of [`validate_runner_adoption`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptableRunner {
    pub pid: u32,
    pub start_ticks: u64,
    pub execution_epoch: u64,
    pub execution_id: String,
    /// Where the agent's recorded execution stands, when the manifest records
    /// one in a session cgroup; `None` when it records none (no session
    /// cgroup, or the agent not started yet).
    #[cfg(target_os = "linux")]
    pub containment: Option<crate::recorded_execution::RecordedExecutionState>,
}

/// Read the runner manifest at `path`, refusing anything but a regular file
/// this user owns, readable by no one else, within
/// [`MAX_RUNNER_MANIFEST_BYTES`], of [`RUNNER_MANIFEST_SCHEMA`].
///
/// # Errors
///
/// [`AdoptionRefusal::ManifestUnreadable`],
/// [`AdoptionRefusal::ManifestNotOwnerOnly`] or
/// [`AdoptionRefusal::ManifestMalformed`].
pub fn read_runner_manifest(path: &Path) -> Result<RunnerManifest, AdoptionRefusal> {
    use std::io::Read as _;

    let unreadable = |error: std::io::Error| {
        AdoptionRefusal::ManifestUnreadable(format!("{}: {error}", path.display()))
    };
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // Not a link (a link could name another user's file), and never a
        // FIFO that would block the reader.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(unreadable)?;
    let metadata = file.metadata().map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(AdoptionRefusal::ManifestNotOwnerOnly(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        if metadata.uid() != uid {
            return Err(AdoptionRefusal::ManifestNotOwnerOnly(format!(
                "{} is owned by uid {}, not {uid}",
                path.display(),
                metadata.uid()
            )));
        }
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(AdoptionRefusal::ManifestNotOwnerOnly(format!(
                "{} has mode {mode:o}; other users may read or write it",
                path.display()
            )));
        }
    }
    if metadata.len() > MAX_RUNNER_MANIFEST_BYTES {
        return Err(AdoptionRefusal::ManifestMalformed(format!(
            "{} is larger than {MAX_RUNNER_MANIFEST_BYTES} bytes",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    file.take(MAX_RUNNER_MANIFEST_BYTES)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    let manifest: RunnerManifest = serde_json::from_slice(&bytes)
        .map_err(|error| AdoptionRefusal::ManifestMalformed(error.to_string()))?;
    if manifest.schema != RUNNER_MANIFEST_SCHEMA {
        return Err(AdoptionRefusal::ManifestMalformed(format!(
            "unknown schema {:?}",
            manifest.schema
        )));
    }
    Ok(manifest)
}

/// Parse a Linux birth identity (`linux-starttime:<ticks>`).
fn recorded_start_ticks(birth: &str) -> Option<u64> {
    birth.strip_prefix(LINUX_STARTTIME_PREFIX)?.parse().ok()
}

/// Decide whether the runner `manifest` names may be adopted as the
/// execution `recorded` describes; see the [module docs](self). `peer` is
/// the PID the kernel attests on the runner's reconnecting connection, when
/// the caller has one.
///
/// Reads `/proc` and the boot id; signals nothing.
///
/// # Errors
///
/// The first [`AdoptionRefusal`] found, in the order of the module docs.
#[cfg(target_os = "linux")]
pub fn validate_runner_adoption(
    manifest: &RunnerManifest,
    recorded: &RecordedRunnerExecution,
    peer: Option<u32>,
) -> Result<AdoptableRunner, AdoptionRefusal> {
    use crate::recorded_execution::RecordedExecutionState;
    use crate::session_oom::ExecutionContainmentRecord;

    if manifest.session_id.as_deref() != Some(recorded.session_id.as_str()) {
        return Err(AdoptionRefusal::OtherSession {
            manifest: manifest.session_id.clone(),
            recorded: recorded.session_id.clone(),
        });
    }
    let epoch = manifest.execution_epoch.ok_or(AdoptionRefusal::NoEpoch)?;
    if epoch != recorded.execution_epoch {
        return Err(AdoptionRefusal::StaleEpoch {
            manifest: epoch,
            current: recorded.execution_epoch,
        });
    }
    if manifest.execution_id.as_deref() != Some(recorded.execution_id.as_str()) {
        return Err(AdoptionRefusal::OtherExecution {
            manifest: manifest.execution_id.clone(),
            recorded: recorded.execution_id.clone(),
        });
    }
    let recorded_start = recorded_start_ticks(&recorded.process_birth_identity);
    if i64::from(manifest.pid) != recorded.process_id
        || recorded_start.is_none()
        || manifest.process_start_ticks != recorded_start
    {
        return Err(AdoptionRefusal::NotTheRecordedRunner {
            pid: manifest.pid,
            start: manifest.process_start_ticks,
            recorded: format!(
                "{} {}",
                recorded.process_id, recorded.process_birth_identity
            ),
        });
    }
    let recorded_start = recorded_start.unwrap_or_default();
    if let Some(peer) = peer.filter(|peer| *peer != manifest.pid) {
        return Err(AdoptionRefusal::OtherPeer {
            peer,
            pid: manifest.pid,
        });
    }
    let current = ah_background_proc::current_boot_id()
        .ok_or_else(|| AdoptionRefusal::Unverifiable("the boot id is unreadable".into()))?;
    if manifest.host_boot_id.as_deref() != Some(current.as_str())
        || recorded.host_boot_id != current
    {
        return Err(AdoptionRefusal::OtherBoot {
            manifest: manifest.host_boot_id.clone(),
            recorded: recorded.host_boot_id.clone(),
            current,
        });
    }
    let signed = i32::try_from(manifest.pid).map_err(|_| {
        AdoptionRefusal::Unverifiable(format!("pid {} is not a pid_t", manifest.pid))
    })?;
    match ah_proc_contain::walk::probe(signed) {
        ah_proc_contain::walk::Probe::Live(stat) if stat.zombie => {
            return Err(AdoptionRefusal::RunnerGone(manifest.pid));
        }
        ah_proc_contain::walk::Probe::Live(stat) if stat.start != recorded_start => {
            return Err(AdoptionRefusal::PidReused {
                pid: manifest.pid,
                recorded: recorded_start,
                found: stat.start,
            });
        }
        ah_proc_contain::walk::Probe::Live(_) => {}
        ah_proc_contain::walk::Probe::Gone => {
            return Err(AdoptionRefusal::RunnerGone(manifest.pid));
        }
        ah_proc_contain::walk::Probe::Hidden | ah_proc_contain::walk::Probe::Unknown => {
            return Err(AdoptionRefusal::Unverifiable(format!(
                "cannot read /proc/{}",
                manifest.pid
            )));
        }
    }
    // The executable of the process with that identity. A binary replaced on
    // disk after the runner started reads `<path> (deleted)`: the process is
    // the same one, still running the file it started with.
    let exe = std::fs::read_link(format!("/proc/{}/exe", manifest.pid)).map_err(|error| {
        AdoptionRefusal::Unverifiable(format!("cannot read /proc/{}/exe: {error}", manifest.pid))
    })?;
    let exe = exe.to_string_lossy();
    let exe = exe.strip_suffix(" (deleted)").unwrap_or(&exe);
    if manifest.executable.as_deref() != Some(exe) {
        return Err(AdoptionRefusal::OtherExecutable {
            pid: manifest.pid,
            recorded: manifest.executable.clone(),
            found: exe.to_string(),
        });
    }
    // The agent's execution, when the manifest records one in a session
    // cgroup (`running` or `ended` with its `execution`).
    let record = manifest
        .containment
        .as_ref()
        .and_then(|containment| containment.get("execution"))
        .filter(|execution| !execution.is_null())
        .map(|execution| {
            serde_json::from_value::<ExecutionContainmentRecord>(execution.clone()).map_err(
                |error| AdoptionRefusal::ManifestMalformed(format!("containment: {error}")),
            )
        })
        .transpose()?;
    let containment = record.map(|record| record.inspect());
    match &containment {
        Some(RecordedExecutionState::OutsideContainment) => {
            return Err(AdoptionRefusal::Containment(
                "the agent's root runs outside its session cgroup".into(),
            ));
        }
        Some(RecordedExecutionState::OtherBoot { recorded_boot_id }) => {
            return Err(AdoptionRefusal::Containment(format!(
                "the agent's execution was recorded in boot {recorded_boot_id}"
            )));
        }
        Some(RecordedExecutionState::Unverifiable { reason }) => {
            return Err(AdoptionRefusal::Containment(reason.clone()));
        }
        Some(
            RecordedExecutionState::Running { .. }
            | RecordedExecutionState::RootEnded { .. }
            | RecordedExecutionState::Gone,
        )
        | None => {}
    }
    Ok(AdoptableRunner {
        pid: manifest.pid,
        start_ticks: recorded_start,
        execution_epoch: epoch,
        execution_id: recorded.execution_id.clone(),
        containment,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_birth_identity_names_its_start_time() {
        assert_eq!(recorded_start_ticks("linux-starttime:4242"), Some(4242));
        assert_eq!(recorded_start_ticks("windows-creation:1"), None);
        assert_eq!(recorded_start_ticks("linux-starttime:x"), None);
    }

    /// A manifest another user could read or write is not the runner's own,
    /// and a link to one is not followed.
    #[cfg(unix)]
    #[test]
    fn a_manifest_others_can_read_or_a_link_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("m.json");
        let body = format!(r#"{{"schema":"{RUNNER_MANIFEST_SCHEMA}","pid":1}}"#);
        std::fs::write(&path, &body).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        assert_eq!(read_runner_manifest(&path).expect("own").pid, 1);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        assert!(matches!(
            read_runner_manifest(&path),
            Err(AdoptionRefusal::ManifestNotOwnerOnly(_))
        ));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&path, &link).expect("link");
        assert!(matches!(
            read_runner_manifest(&link),
            Err(AdoptionRefusal::ManifestUnreadable(_))
        ));
        let other = dir.path().join("other.json");
        std::fs::write(&other, r#"{"schema":"something-else","pid":1}"#).expect("write");
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        assert!(matches!(
            read_runner_manifest(&other),
            Err(AdoptionRefusal::ManifestMalformed(_))
        ));
    }
}
