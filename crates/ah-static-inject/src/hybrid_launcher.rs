// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-H4 — the production hybrid launch: inject → scan+patch → arm backstop →
//! DETACH, plus a thin external notifier for the (rare) missed exec.
//!
//! This is the runtime driver behind the hidden `ah agent static-hybrid`
//! subcommand. It is the parallel of the shipped [`crate::ExecSupervisor`]
//! (`ah agent static-supervise`) but instead of a persistent `PTRACE_SYSCALL`
//! supervise loop it:
//!
//! 1. **spawns + injects** the freestanding hybrid shim `.so` (H1 installer +
//!    H2 exec-route policy + H3 seccomp backstop) into the suspended agent at
//!    its entry stop ([`spawn_and_inject`]);
//! 2. **scans** the agent's `.text` for raw `0f 05` syscall sites and
//!    **body-patches** the reachable execve/execveat sites (SBI-H1/H2) so the
//!    agent's OWN tool-exec is rewritten IN-PROCESS to
//!    `ah agent record --passthrough … -- <realprog> <args>` — the byte-identical
//!    route the supervisor and the LD_PRELOAD shim produce (the in-tracee H2
//!    policy reads the SAME `AH_CMDTRACE_*` env);
//! 3. **arms** the seccomp PC-range backstop ([`arm_backstop`]) with
//!    `SECCOMP_FILTER_FLAG_NEW_LISTENER`, exporting the USER_NOTIF listener fd
//!    (via `SCM_RIGHTS`) to a notifier socket this process owns — so a *missed*
//!    exec (a site the scan didn't hit) is still observed at the kernel
//!    boundary;
//! 4. **DETACHES** — the agent then runs patched + armed with NO tracer; the
//!    common path (the unique execve stub the scan reliably hits) never traps.
//!
//! The notifier thread services the (rare) missed exec: it does the allowlist
//! check and, when a routable command must be rewritten, performs the rewrite
//! via a brief `PTRACE_SEIZE` of the trapped thread (see [`notifier`] +
//! [`missed_exec`]). This is the H3-required external observer for the exec
//! tail (a rewritten `execve` resets an in-process `SIGSYS` handler).
//!
//! x86_64-linux only.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::ffi::CString;
use std::path::{Path, PathBuf};

use crate::Result;
use crate::error::StaticInjectError;
use crate::{hybrid, notifier, scan_syscall_sites, spawn_and_inject};

/// Absolute path of the injectable hybrid shim `.so` built by this crate's
/// `build.rs` (the freestanding H1/H2/H3 cdylib), overridable at runtime with
/// `AH_HYBRID_SHIM_SO` (the same override the tests / packaging can set).
///
/// Returns `None` when neither the build-time artifact nor the override exists
/// as a readable file — the caller must then fail loudly (fall back to the
/// supervisor / ACP), never run the agent un-intercepted.
#[must_use]
pub fn hybrid_shim_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("AH_HYBRID_SHIM_SO") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let built = env!("AH_HYBRID_SHIM_SO");
    if !built.is_empty() {
        let p = PathBuf::from(built);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Outcome of a completed hybrid launch (for logging / tests).
#[derive(Debug, Clone)]
pub struct HybridLaunchOutcome {
    /// The agent's exit code.
    pub exit_code: i32,
    /// Total `0f 05` sites the scan classified.
    pub sites_scanned: usize,
    /// execve/execveat sites requested for patching.
    pub exec_sites: usize,
    /// Sites the in-tracee installer reported patched.
    pub patched: u32,
    /// Whether the seccomp backstop armed (`rc == 0`).
    pub backstop_armed: bool,
    /// The child-side USER_NOTIF listener fd (diagnostic), or `-1`.
    pub listener_fd: i64,
    /// Missed execs the notifier observed after detach.
    pub missed_execs_observed: u64,
    /// Missed execs the notifier re-routed via `PTRACE_SEIZE`.
    pub missed_execs_routed: u64,
}

/// x86_64 `execve` / `execveat` syscall numbers (the exec sites we patch and
/// the backstop routes to USER_NOTIF).
const NR_EXECVE: i64 = 59;
const NR_EXECVEAT: i64 = 322;

/// Run the full SBI-H4 hybrid launch for `target argv` under `envp`, blocking
/// until the agent exits. `notify_sock` is an AF_UNIX path this process binds
/// for the USER_NOTIF handoff (kept short — under `sun_path`).
///
/// The launcher process is the agent's parent (via the fork in
/// [`spawn_and_inject`]); after DETACH we `waitpid` it and return its code.
///
/// Errors: [`StaticInjectError::is_permission_denied`] is surfaced verbatim so
/// the caller can fall back to ACP; the shim-missing / arm-failed cases return
/// a distinct error the caller treats as "hybrid unavailable → fall back".
pub fn run_hybrid_launch(
    target: &Path,
    argv: &[CString],
    envp: &[CString],
    shim: &Path,
    notify_sock: &Path,
) -> Result<HybridLaunchOutcome> {
    // 1. Spawn suspended + inject the hybrid shim at the entry stop. stderr is
    //    left inherited (fd 2 of THIS process, already the recorder PTY) so the
    //    agent's TUI output is untouched (parallel to the supervisor).
    let (session, loaded) = spawn_and_inject(target, argv, envp, shim, None)?;
    let pid = session.pid();

    // 2. Scan the agent's executable mapping for raw syscall sites and select
    //    the exec sites (execve/execveat) to body-patch (SBI-H1/H2 primary).
    let (text_start, text_end) = tracee_text_range(pid, target).ok_or_else(|| {
        StaticInjectError::ElfParse(format!("could not find .text mapping for pid {pid}"))
    })?;
    let image = hybrid::read_tracee_range(&session, text_start, text_end)?;
    let sites = scan_syscall_sites(&image, text_start);
    let sites_scanned = sites.len();
    let exec_sites: Vec<(u64, i64)> = sites
        .iter()
        .filter_map(|s| match s.nr {
            Some(nr) if i64::from(nr) == NR_EXECVE || i64::from(nr) == NR_EXECVEAT => {
                Some((s.addr, i64::from(nr)))
            }
            _ => None,
        })
        .collect();

    tracing::info!(
        pid,
        sites_scanned,
        exec_sites = exec_sites.len(),
        text = format_args!("[0x{text_start:x},0x{text_end:x})"),
        "static-hybrid: scanned agent .text for exec syscall sites"
    );

    // 3. Resolve the installer + arm entry points in the injected shim.
    let shim_bytes = std::fs::read(shim).map_err(|e| {
        StaticInjectError::ElfParse(format!("read hybrid shim {}: {e}", shim.display()))
    })?;
    let install_vaddr = hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h1_install").ok_or_else(
        || StaticInjectError::ElfParse("hybrid shim missing ah_h1_install".into()),
    )?;
    let arm_vaddr = hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h3_arm_req").ok_or_else(|| {
        StaticInjectError::ElfParse("hybrid shim missing ah_h3_arm_req".into())
    })?;
    let install_child = loaded.base + install_vaddr;
    let arm_child = loaded.base + arm_vaddr;

    // 4. Body-patch the exec sites in-tracee (primary interception). If the
    //    scan found none we still arm the backstop — the USER_NOTIF path then
    //    carries every exec (the version-drift-robust fallback).
    let patched = if exec_sites.is_empty() {
        tracing::warn!(
            pid,
            "static-hybrid: scan found NO execve/execveat site to patch — relying on the \
             USER_NOTIF backstop for exec routing (in-tracee patch is the primary path)"
        );
        0
    } else {
        let outcome = hybrid::install_patches(&session, install_child, &exec_sites)?;
        tracing::info!(
            pid,
            requested = exec_sites.len(),
            patched = outcome.patched,
            last_diagnostic = outcome.last_diagnostic,
            "static-hybrid: in-tracee body-patch of exec sites installed"
        );
        outcome.patched
    };

    // 5. Bind the notifier socket + start the notifier thread BEFORE arming, so
    //    the `SCM_RIGHTS` handoff the shim performs during `arm_backstop` has a
    //    peer to connect to. The notifier receives the listener fd, then blocks
    //    servicing missed execs after detach.
    let listener = notifier::bind(notify_sock).map_err(|e| {
        StaticInjectError::ElfParse(format!(
            "static-hybrid: bind notifier socket {}: {e}",
            notify_sock.display()
        ))
    })?;
    let notifier_handle = notifier::spawn_missed_exec_notifier(listener, pid);

    // 6. Arm the seccomp PC-range backstop with USER_NOTIF (execve → notifier),
    //    exporting the listener fd to the notifier socket. want_notif=true so a
    //    missed exec reaches the external observer (a rewritten execve resets an
    //    in-process SIGSYS handler — the SBI-M4a failure).
    let arm = hybrid::arm_backstop(
        &session,
        arm_child,
        true,
        notify_sock.to_str(),
    )?;
    let backstop_armed = arm.rc == 0;
    if !backstop_armed {
        tracing::error!(
            pid,
            rc = arm.rc,
            last_stage = arm.last_stage,
            last_errno = arm.last_errno,
            "static-hybrid: seccomp backstop failed to arm"
        );
        // Do NOT proceed un-backstopped for a MISSED site while still relying on
        // it: if we patched every exec site the patch alone routes correctly, so
        // we only hard-fail when we had NO patched site (pure-backstop mode).
        if patched == 0 {
            return Err(StaticInjectError::UnexpectedStop {
                context: "arming the seccomp backstop".into(),
                detail: format!(
                    "rc={} stage={} errno={} and no exec site was patched — cannot route",
                    arm.rc, arm.last_stage, arm.last_errno
                ),
            });
        }
    }

    tracing::info!(
        pid,
        backstop_armed,
        listener_fd = arm.listener_fd,
        send_rc = arm.send_rc,
        shim_text = format_args!("[0x{:x},0x{:x})", arm.text_start, arm.text_end),
        "static-hybrid: backstop armed; detaching (agent runs patched, no tracer)"
    );

    // 7. DETACH — the agent resumes at its real entry, runs patched + armed with
    //    NO persistent tracer. This is the whole point: no per-syscall stops.
    session.detach()?;

    // 8. Wait for the agent to exit. The notifier thread services any missed
    //    exec in the meantime and exits when the listener fd goes dead.
    let exit_code = TraceeSessionExit::wait(pid);

    let stats = notifier_handle.join();
    Ok(HybridLaunchOutcome {
        exit_code,
        sites_scanned,
        exec_sites: exec_sites.len(),
        patched,
        backstop_armed,
        listener_fd: arm.listener_fd,
        missed_execs_observed: stats.observed,
        missed_execs_routed: stats.routed,
    })
}

/// Thin wrapper around [`crate::TraceeSession::wait_child_exit`] that maps an
/// abnormal exit to a conventional signal-derived code rather than an error —
/// the launcher must always return SOME exit status for the recorder.
struct TraceeSessionExit;
impl TraceeSessionExit {
    fn wait(pid: i32) -> i32 {
        match crate::TraceeSession::wait_child_exit(pid) {
            Ok(code) => code,
            Err(e) => {
                tracing::warn!(pid, error = %e, "static-hybrid: agent exited abnormally");
                // 128 + SIGKILL-ish; the exact value is not load-bearing here.
                137
            }
        }
    }
}

/// Locate the target's executable (`r-x`) mapping in `/proc/<pid>/maps` by the
/// binary's basename. Returns `[start, end)`.
fn tracee_text_range(pid: i32, target: &Path) -> Option<(u64, u64)> {
    let maps = std::fs::read_to_string(format!("/proc/{pid}/maps")).ok()?;
    let base = target.file_name()?.to_str()?;
    for line in maps.lines() {
        if !line.contains(base) {
            continue;
        }
        let mut parts = line.split_whitespace();
        let range = parts.next()?;
        let perms = parts.next()?;
        if !perms.starts_with("r-x") {
            continue;
        }
        let (s, e) = range.split_once('-')?;
        let start = u64::from_str_radix(s, 16).ok()?;
        let end = u64::from_str_radix(e, 16).ok()?;
        return Some((start, end));
    }
    None
}
