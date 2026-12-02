// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a process runs inside a supervised session's tree: the kernel fact
//! on which a sandboxed caller of the daemon's supervised launch is allowed to
//! launch a sub-session under its parent's authority (Agent Session
//! Supervision §3.2, operator decision 2026-11-26 (b)).
//!
//! The parent is the session the caller names; its authority is its live
//! runner, recorded by its obligation as a process identity (PID, kernel start
//! time and host boot id, §3.1 rule 5). The caller is inside that tree when the
//! runner is one of its ancestors. Naming a session (`AH_SESSION_ID`) is not
//! authority (§7.2): the ancestry is read from `/proc`, not from anything the
//! caller says.
//!
//! A process that double-forked out of the runner's tree is reparented away
//! from it and is not inside it; it is refused, which is the safe side.

/// Whether process `pid` descends from the live process `identity` names. The
/// identity must be of this boot, and its PID must still have the recorded
/// start time (a reused PID is not the runner).
///
/// # Errors
///
/// Why the question cannot be answered: an identity without a PID or start
/// time, another boot's identity, or a `/proc` entry that cannot be read.
#[cfg(target_os = "linux")]
pub fn process_descends_from(
    pid: u32,
    identity: &ah_local_db::ExecutionIdentity,
) -> Result<bool, String> {
    let root = identity
        .process_id
        .and_then(|pid| i32::try_from(pid).ok())
        .ok_or_else(|| "the parent's identity has no process id".to_string())?;
    let recorded_start = identity
        .process_birth_identity
        .as_deref()
        .and_then(|birth| birth.strip_prefix("linux-starttime:"))
        .and_then(|start| start.parse::<u64>().ok())
        .ok_or_else(|| "the parent's identity has no Linux start time".to_string())?;
    let boot = ah_background_proc::current_boot_id()
        .ok_or_else(|| "the host boot id is unreadable".to_string())?;
    if boot != identity.host_boot_id {
        return Ok(false);
    }
    match ah_proc_contain::walk::read_stat(root) {
        Some(stat) if stat.start == recorded_start && !stat.zombie => {}
        // Gone, reaped, reused or exiting: not a live runner.
        _ => return Ok(false),
    }
    let mut current = i32::try_from(pid).map_err(|_| format!("pid {pid} does not fit a pid_t"))?;
    // A chain of parents is far shorter than this; the bound only stops a
    // loop should `/proc` ever report one.
    for _ in 0..4096 {
        if current == root {
            return Ok(true);
        }
        let Some(stat) = ah_proc_contain::walk::read_stat(current) else {
            return Err(format!("process {current} cannot be read"));
        };
        if stat.ppid <= 1 || stat.ppid == current {
            return Ok(false);
        }
        current = stat.ppid;
    }
    Ok(false)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn identity_of(pid: u32) -> ah_local_db::ExecutionIdentity {
        crate::production_launch::local_process_identity(
            &ah_local_db::AllocatedStart {
                execution_id: "execution:test".into(),
                executor_id: "executor:test".into(),
                vm_id: None,
                container_id: None,
            },
            pid,
            "manifest:test",
        )
        .expect("the identity of a running process")
    }

    /// A child of this process descends from it; this process does not
    /// descend from its child; an identity whose start time is not the PID's
    /// is no runner at all.
    #[test]
    fn test_session_supervision_launch_authority_follows_the_process_tree() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("spawn sleep");
        let me = identity_of(std::process::id());
        let them = identity_of(child.id());
        assert_eq!(process_descends_from(child.id(), &me), Ok(true));
        assert_eq!(process_descends_from(std::process::id(), &me), Ok(true));
        assert_eq!(process_descends_from(std::process::id(), &them), Ok(false));
        let mut reused = me.clone();
        reused.process_birth_identity = Some("linux-starttime:1".to_string());
        assert_eq!(process_descends_from(child.id(), &reused), Ok(false));
        let mut other_boot = me.clone();
        other_boot.host_boot_id = "another-boot".to_string();
        assert_eq!(process_descends_from(child.id(), &other_boot), Ok(false));
        let mut no_pid = me;
        no_pid.process_id = None;
        assert!(process_descends_from(child.id(), &no_pid).is_err());
        let _ = child.kill();
        let _ = child.wait();
    }
}
