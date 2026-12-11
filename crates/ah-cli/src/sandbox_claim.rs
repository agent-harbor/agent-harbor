// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launcher's claim of the sandbox it started (`specs/Sandbox-Profiles.md`
//! SBP-AREQ7; milestone M9k of the status-row plan).
//!
//! The daemon does not learn a sandbox's profile from the processes inside
//! it, which could say anything: the launcher, an attested and unsandboxed
//! client of the user's daemon, tells it on a control connection of its own
//! the resolved profile's `agent-harbor-ui` and how to recognize the
//! sandbox's processes (Linux: its PID namespace; macOS: its first process;
//! Windows: its `ah-sandbox-<session>` job object). The claim lasts while the
//! connection is open: the launcher holds [`SandboxClaimHold`] for as long as
//! the sandbox runs, and dropping it, or the launcher exiting however it
//! exits, ends the claim.
//!
//! The claim is a convenience for the sandbox's processes, not something the
//! launch needs: when the daemon cannot be reached or refuses, the sandbox
//! runs unclaimed, its processes are refused as before, and the reason is
//! logged.

use std::path::Path;

use ah_core::dashboard_wire::{Claimed, ClaimedUi, DashboardOp, SandboxClaim, SandboxIdentity};
use ah_domain_types::sandbox::AgentHarborUi;

/// A claim the daemon holds while this value lives. Dropping it closes the
/// connection, which ends the claim.
pub struct SandboxClaimHold {
    id: String,
    keeper: tokio::task::JoinHandle<()>,
}

impl SandboxClaimHold {
    /// The id the daemon gave the claim.
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl Drop for SandboxClaimHold {
    fn drop(&mut self) {
        self.keeper.abort();
    }
}

/// The wire value of a resolved profile's `agent-harbor-ui`.
pub fn claimed_ui(ui: AgentHarborUi) -> ClaimedUi {
    match ui {
        AgentHarborUi::Allowed => ClaimedUi::Allowed,
        AgentHarborUi::Refused => ClaimedUi::Refused,
    }
}

/// Claims the sandbox `identity` names for `session_id` with the profile's
/// `ui`, on the daemon at `control_sock`.
///
/// # Errors
///
/// The daemon cannot be reached, or refuses (an unattested launcher, an
/// invalid claim), as a message; the caller logs it and runs unclaimed.
pub async fn claim_sandbox(
    control_sock: &Path,
    session_id: &str,
    ui: AgentHarborUi,
    identity: SandboxIdentity,
) -> Result<SandboxClaimHold, String> {
    let claim = SandboxClaim {
        session_id: session_id.to_string(),
        agent_harbor_ui: claimed_ui(ui),
        identity,
    };
    claim.validate()?;
    // The listener must be the user's own daemon: a sandboxed process that
    // bound the path first must not learn, or answer, the claim.
    let mut stream = ah_ipc::connect_trusted(control_sock)
        .await
        .map_err(|error| format!("cannot connect to the daemon: {error}"))?;
    let reply = ah_server::rpc::client::dashboard_on_stream(
        &mut stream,
        1,
        &DashboardOp::ClaimSandbox { claim },
    )
    .await?;
    if !reply.ok {
        return Err(format!(
            "the daemon refused the claim ({}): {}",
            String::from_utf8_lossy(&reply.code),
            String::from_utf8_lossy(&reply.message)
        ));
    }
    let claimed: Claimed = serde_json::from_slice(&reply.result_json)
        .map_err(|error| format!("the claim's reply does not decode: {error}"))?;
    // Keep the connection open, and read it so a daemon that closes it is
    // noticed (the claim then ends with it, as it would on a daemon restart).
    let keeper = tokio::spawn(async move {
        use tokio::io::AsyncReadExt as _;
        let mut buffer = [0u8; 256];
        loop {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        tracing::debug!("the daemon closed the sandbox claim's connection");
    });
    tracing::info!(claim = %claimed.id, session = %session_id, ?ui, "sandbox claimed");
    Ok(SandboxClaimHold {
        id: claimed.id,
        keeper,
    })
}

/// [`claim_sandbox`] on the daemon this launch reports to, logging and
/// returning `None` when it cannot claim.
pub async fn claim_or_log(
    session_id: &str,
    ui: AgentHarborUi,
    identity: SandboxIdentity,
) -> Option<SandboxClaimHold> {
    let control_sock = ah_server::paths::control_socket_path_from_env_or_default();
    match claim_sandbox(&control_sock, session_id, ui, identity).await {
        Ok(hold) => Some(hold),
        Err(reason) => {
            tracing::info!(
                %reason,
                session = %session_id,
                "sandbox not claimed; its processes are refused the viewer and dashboard surfaces"
            );
            None
        }
    }
}

/// The slot a launch keeps its claim in while the sandbox runs.
pub type ClaimSlot = std::sync::Arc<std::sync::Mutex<Option<SandboxClaimHold>>>;

/// Linux: the callback `sandbox-core` calls with the host PID of the
/// sandbox's first child (`exec_process_observed_started`), which claims the
/// sandbox once that child has created its PID namespace, and the slot the
/// claim is kept in. Without a session nothing is claimed. Drop the slot's
/// content ([`end_claim`]) when the sandbox has exited.
#[cfg(target_os = "linux")]
pub fn claim_on_started(
    session: Option<String>,
    ui: AgentHarborUi,
) -> (impl FnMut(u32) + Send, ClaimSlot) {
    let slot = ClaimSlot::default();
    let runtime = tokio::runtime::Handle::current();
    let kept = slot.clone();
    let on_started = move |pid: u32| {
        let Some(session) = session.clone() else {
            return;
        };
        let (slot, runtime) = (kept.clone(), runtime.clone());
        std::thread::spawn(move || {
            let Some(inode) = new_pid_namespace_of(pid, std::time::Duration::from_secs(10)) else {
                tracing::info!(pid, "the sandbox's PID namespace was not seen; not claimed");
                return;
            };
            runtime.spawn(async move {
                let hold =
                    claim_or_log(&session, ui, SandboxIdentity::LinuxPidNamespace { inode }).await;
                if let Ok(mut slot) = slot.lock() {
                    *slot = hold;
                }
            });
        });
    };
    (on_started, slot)
}

/// Ends the claim kept in `slot`.
pub fn end_claim(slot: &ClaimSlot) {
    if let Ok(mut slot) = slot.lock() {
        slot.take();
    }
}

/// Windows: claims the job object a session's run creates
/// (`ah_sandbox_windows::session_job_name`). The daemon opens it by name when
/// a process asks to register, so the claim may precede the job.
#[cfg(windows)]
pub async fn claim_session_job(
    session: Option<&str>,
    ui: AgentHarborUi,
) -> Option<SandboxClaimHold> {
    let session = session?;
    let name = ah_sandbox_windows::session_job_name(session)?;
    claim_or_log(session, ui, SandboxIdentity::WindowsJob { name }).await
}

/// Linux: the inode of the PID namespace the process `pid` creates for its
/// children (`/proc/<pid>/ns/pid_for_children`), once it differs from this
/// process's own, polled for up to `budget` while the sandbox's first child
/// sets its namespaces up. `None` when it never does.
#[cfg(target_os = "linux")]
pub fn new_pid_namespace_of(pid: u32, budget: std::time::Duration) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    let own = std::fs::metadata("/proc/self/ns/pid").ok()?.ino();
    let deadline = std::time::Instant::now() + budget;
    loop {
        let path = format!("/proc/{pid}/ns/pid_for_children");
        match std::fs::metadata(&path) {
            Ok(meta) if meta.ino() != own => return Some(meta.ino()),
            Ok(_) => {}
            // The process exited, or never existed.
            Err(_) => return None,
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// The namespace a child creates for its own children is found once it
    /// has unshared; a process that never unshares yields `None` within the
    /// budget.
    #[test]
    fn the_new_pid_namespace_of_a_child_is_found() {
        let mut plain = std::process::Command::new("sleep").arg("5").spawn().expect("sleep");
        assert_eq!(
            new_pid_namespace_of(plain.id(), std::time::Duration::from_millis(100)),
            None,
            "a process in this namespace creates no new one"
        );
        let _ = plain.kill();
        let _ = plain.wait();

        // `unshare -Urp` (user and PID namespace, no root needed) runs its
        // command with a new PID namespace for its children; `--kill-child`
        // ends that command with it, so the test leaves nothing behind.
        let Ok(mut nested) = std::process::Command::new("unshare")
            .args(["-Urpf", "--kill-child", "--mount-proc", "sleep", "5"])
            .spawn()
        else {
            return;
        };
        let found = new_pid_namespace_of(nested.id(), std::time::Duration::from_secs(5));
        let _ = nested.kill();
        let _ = nested.wait();
        if found.is_none() {
            // A host whose policy forbids unprivileged user namespaces.
            tracing::warn!("unshare could not create a PID namespace here");
            return;
        }
        let own = {
            use std::os::unix::fs::MetadataExt as _;
            std::fs::metadata("/proc/self/ns/pid").expect("own").ino()
        };
        assert_ne!(found, Some(own));
    }
}
