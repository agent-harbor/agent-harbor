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
//! 1. **spawns + FOLLOWS the exec chain** (SBI-H4b) through the agent's wrapper
//!    launchers / bubblewrap ([`spawn_and_follow_to_terminal_exec`]) to the
//!    FIRST LD_PRELOAD-immune (no `PT_INTERP`) binary — the terminal static
//!    agent (e.g. grok's `libexec/grok/grok`) — then **injects** the
//!    freestanding hybrid shim `.so` (H1 installer + H2 exec-route policy + H3
//!    seccomp backstop) at THAT exec stop. Injecting at the first exec would
//!    land on the bash/bwrap wrapper (dynamic) and the `.text` scan would fail;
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
use crate::{hybrid, notifier, scan_syscall_sites, spawn_and_follow_to_terminal_exec};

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
/// [`spawn_and_follow_to_terminal_exec`]); after DETACH we `waitpid` the direct
/// child (the wrapper / bwrap monitor) and return its propagated exit code.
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
    // 1. Spawn suspended and FOLLOW the exec chain (bwrap / bash wrappers) to
    //    the FIRST LD_PRELOAD-immune (no PT_INTERP) binary — the terminal static
    //    grok — then inject the hybrid shim at THAT exec stop (SBI-H4b). The
    //    first exec is grok's `#!bash` wrapper (dynamic); injecting there would
    //    land on the wrapper and the `.text` scan would fail. The tracer sees
    //    GLOBAL pids across bwrap's PID namespace and reads the terminal binary
    //    via `/proc/<globalpid>/{exe,maps,mem}`. stderr is left inherited (fd 2
    //    of THIS process, already the recorder PTY) so the TUI is untouched.
    let followed = spawn_and_follow_to_terminal_exec(target, argv, envp, 32)?;
    let pid = followed.global_pid;
    // The pid to WAIT on for the agent's exit: under bubblewrap the terminal
    // grok is a reparented GRANDCHILD (not waitable post-detach), so we wait on
    // our direct child (the bwrap monitor), which exits with grok's propagated
    // status. For a bare static agent this equals `pid`.
    let wait_pid = followed.root_child_pid;
    let terminal_exe = followed.terminal_exe.clone();
    let mut session = followed.session;
    tracing::info!(
        pid,
        terminal = %terminal_exe.display(),
        wrapper_execs = followed.wrapper_execs,
        "static-hybrid: followed exec chain to terminal no-PT_INTERP binary at pid {pid}; \
         injecting hybrid shim here"
    );

    // Inject the freestanding hybrid shim `.so` into the NOW-terminal binary
    // (its entry regs were snapshotted at the exec stop).
    let loaded = crate::inject_runtime(&mut session, shim)?;

    // 2. Scan the TERMINAL binary's executable mapping for raw syscall sites and
    //    select the exec sites (execve/execveat) to body-patch (SBI-H1/H2
    //    primary). The mapping is keyed by the TERMINAL binary's basename
    //    (`libexec/grok/grok`), NOT the wrapper `target` (`bin/grok`).
    let (text_start, text_end) = tracee_text_range(pid, &terminal_exe).ok_or_else(|| {
        StaticInjectError::ElfParse(format!(
            "could not find .text mapping for terminal binary {} (pid {pid})",
            terminal_exe.display()
        ))
    })?;
    tracing::info!(
        pid,
        text = format_args!("[0x{text_start:x},0x{text_end:x})"),
        terminal = %terminal_exe.display(),
        "static-hybrid: .text mapping found for terminal binary"
    );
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
            "static-hybrid: scan/patch execve — in-tracee body-patch of exec sites installed"
        );
        outcome.patched
    };

    // 4b. SBI-H4b guard: the in-tracee body-patch is the PRIMARY exec route. If
    //     it patched ZERO sites (e.g. real grok's `mov eax,59; syscall; …; call
    //     rel32` exec site trips the vendored decoder with
    //     UNSUPPORTED_INSTRUCTION, diag 11), the ONLY remaining route is the H3
    //     seccomp backstop — and that backstop CRASHES real grok with SIGSEGV
    //     (verified on grok 0.2.82: inject-only exits 0, arm-only exits 139).
    //     Rather than detach a grok that would run un-routed OR crash-and-leak,
    //     FAIL LOUDLY here so the caller falls back to the shipped ptrace
    //     supervisor (which rewrites grok's execve at the syscall-entry stop with
    //     no in-`.text` patch and no seccomp filter, and stays green). This keeps
    //     the invariant: grok is NEVER run un-intercepted or left crashing.
    //
    //     NOTE: we do this BEFORE arming/detaching so the crash-prone backstop is
    //     never installed. `session` (still attached) is dropped on the early
    //     return, killing the stopped terminal grok; the supervisor then respawns
    //     a fresh grok. When the body-patch DOES take (dynamic-drift agents whose
    //     exec site the decoder handles), we proceed to arm + detach as before.
    if patched == 0 {
        tracing::warn!(
            pid,
            exec_sites = exec_sites.len(),
            "static-hybrid: in-tracee body-patch routed 0 exec sites (primary route \
             unavailable on this agent) — the seccomp-backstop-only mode crashes real grok, so \
             falling back to the ptrace supervisor rather than detaching an un-routed/crashing \
             agent"
        );
        return Err(StaticInjectError::UnexpectedStop {
            context: "SBI-H4b in-tracee exec body-patch".into(),
            detail: format!(
                "patched 0 of {} exec site(s) — primary in-tracee route unavailable and the \
                 H3 seccomp backstop crashes this agent; fall back to the supervisor",
                exec_sites.len()
            ),
        });
    }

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
    tracing::info!(
        pid,
        "static-hybrid: DETACHED — terminal binary runs patched + armed with no tracer"
    );

    // 8. Wait for the agent to exit. The notifier thread services any missed
    //    exec in the meantime and exits when the listener fd goes dead. We wait
    //    on `wait_pid` (our direct child / bwrap monitor) — the reparented
    //    grandchild grok is not waitable after detach.
    let exit_code = TraceeSessionExit::wait(wait_pid);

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
