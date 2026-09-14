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
//! Linux x86_64 + aarch64. The orchestration (follow exec chain → inject → scan
//! → body-patch → arm backstop → detach → notifier) is arch-agnostic once it
//! calls the arch-mapped `driver` / `elf_loader` / `hybrid` / `notifier` modules;
//! only the syscall numbers and the raw-syscall-site scanner differ per arch, and
//! those are `cfg`-selected below. The x86_64 codegen is unchanged.

#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use std::ffi::CString;
use std::path::{Path, PathBuf};

use crate::Result;
use crate::error::StaticInjectError;
use crate::{hybrid, notifier, spawn_and_follow_to_terminal_exec};

// The raw-syscall-site scanner is arch-specific (`0f 05` on x86_64, `svc #0` on
// aarch64). Alias the arch-mapped scanner to a single name so the launcher body
// stays identical across arches.
#[cfg(target_arch = "x86_64")]
use crate::scan_syscall_sites;
#[cfg(target_arch = "aarch64")]
use crate::scan_syscall_sites_aarch64 as scan_syscall_sites;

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
    /// Missed exec + H5 non-exec syscalls the notifier observed after detach
    /// (F3 exec + F2 openat/write/close/connect).
    pub missed_execs_observed: u64,
    /// Missed syscalls the notifier REWROTE/redirected: F3 exec argv rewrite
    /// (`PTRACE_SEIZE` + gadget) or F2 openat prefix redirect (`ADDFD`).
    pub missed_execs_routed: u64,
}

/// x86_64 `execve` / `execveat` syscall numbers (the exec sites we patch and
/// the backstop routes to USER_NOTIF).
#[cfg(target_arch = "x86_64")]
const NR_EXECVE: i64 = 59;
#[cfg(target_arch = "x86_64")]
const NR_EXECVEAT: i64 = 322;

/// SBI-H5 non-exec syscall numbers (x86_64) the in-tracee file/connect policies
/// interpose. `connect` (42) is redirected in place per `AH_H5_CONNECT_REDIRECT`;
/// the file-MUTATING ops (`openat`/`mkdirat`/`unlinkat`/`renameat`/`renameat2`)
/// are forwarded to `AH_H5_FS_INTERPOSE_SOCKET` when the path is under
/// `AH_H5_FS_INTERPOSE_PREFIX`. The C installer (`ah_h1_install`) selects the
/// right policy per site from the `nr` we pass alongside each site address, so
/// wiring these here is just "also patch these classified sites".
#[cfg(target_arch = "x86_64")]
const NR_CONNECT: i64 = 42;
#[cfg(target_arch = "x86_64")]
const NR_OPENAT: i64 = 257;
#[cfg(target_arch = "x86_64")]
const NR_MKDIRAT: i64 = 258;
#[cfg(target_arch = "x86_64")]
const NR_UNLINKAT: i64 = 263;
#[cfg(target_arch = "x86_64")]
const NR_RENAMEAT: i64 = 264;
#[cfg(target_arch = "x86_64")]
const NR_RENAMEAT2: i64 = 316;
/// SBI-F1: the byte-lifecycle syscalls a forwarded openat implies. A write/close
/// (and best-effort read) on a synthetic fd minted at openat time must be caught
/// at ITS OWN patched site so the actual file bytes reach the AgentHarborFS daemon by
/// handle. The in-tracee policy fast-passes any fd NOT in its synthetic table,
/// so patching these sites is harmless for unrelated I/O.
#[cfg(target_arch = "x86_64")]
const NR_READ: i64 = 0;
#[cfg(target_arch = "x86_64")]
const NR_WRITE: i64 = 1;
#[cfg(target_arch = "x86_64")]
const NR_CLOSE: i64 = 3;

/// aarch64 (asm-generic ABI) `execve` / `execveat` syscall numbers.
#[cfg(target_arch = "aarch64")]
const NR_EXECVE: i64 = 221;
#[cfg(target_arch = "aarch64")]
const NR_EXECVEAT: i64 = 281;

/// SBI-H5 non-exec syscall numbers (aarch64, asm-generic ABI) — the aarch64
/// analogue of the x86_64 set above. Same semantics: `connect` redirect + the
/// file-mutating ops forwarded to the AgentHarborFS interpose socket, selected per site
/// by the C installer from the `nr` we pass.
#[cfg(target_arch = "aarch64")]
const NR_CONNECT: i64 = 203;
#[cfg(target_arch = "aarch64")]
const NR_OPENAT: i64 = 56;
#[cfg(target_arch = "aarch64")]
const NR_MKDIRAT: i64 = 34;
#[cfg(target_arch = "aarch64")]
const NR_UNLINKAT: i64 = 35;
#[cfg(target_arch = "aarch64")]
const NR_RENAMEAT: i64 = 38;
#[cfg(target_arch = "aarch64")]
const NR_RENAMEAT2: i64 = 276;
/// SBI-F1 byte-lifecycle syscalls (aarch64) — see the x86_64 doc above.
#[cfg(target_arch = "aarch64")]
const NR_READ: i64 = 63;
#[cfg(target_arch = "aarch64")]
const NR_WRITE: i64 = 64;
#[cfg(target_arch = "aarch64")]
const NR_CLOSE: i64 = 57;

/// True when the site's `nr` is a SBI-H5 non-exec interpose target (file
/// mutation or connect). The installer only meaningfully patches these when the
/// corresponding `AH_H5_*` env is set; the policy is fail-safe (passthrough)
/// otherwise, so patching them unconditionally is harmless.
fn is_h5_nonexec_nr(nr: i64) -> bool {
    matches!(
        nr,
        NR_CONNECT
            | NR_OPENAT
            | NR_MKDIRAT
            | NR_UNLINKAT
            | NR_RENAMEAT
            | NR_RENAMEAT2
            | NR_READ
            | NR_WRITE
            | NR_CLOSE
    )
}

/// Look up `key` in the tracee's `envp` (`KEY=VALUE` C strings). The tracee's H5
/// policies read the SAME env from `/proc/self/environ`, so the launcher's
/// decision to patch H5 sites MUST be sourced from `envp` (not the launcher's
/// ambient env) to stay consistent — and to be drivable from tests with a
/// custom env.
fn envp_lookup<'a>(envp: &'a [CString], key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    envp.iter()
        .find_map(|kv| kv.to_str().ok().and_then(|s| s.strip_prefix(&prefix)))
}

/// Whether SBI-H5 non-exec (file / connect) interposition is REQUESTED in the
/// agent's `envp`. When neither the FS-interpose socket+prefix nor a
/// connect-redirect rule is configured we do NOT patch the extra sites — keeping
/// exec-only hybrid byte-identical for the common case (and for dynamic agents,
/// which never reach the hybrid launcher at all).
fn h5_nonexec_requested(envp: &[CString]) -> bool {
    let fs = envp_lookup(envp, "AH_H5_FS_INTERPOSE_SOCKET").is_some_and(|v| !v.is_empty())
        && envp_lookup(envp, "AH_H5_FS_INTERPOSE_PREFIX").is_some_and(|v| !v.is_empty());
    let connect = envp_lookup(envp, "AH_H5_CONNECT_REDIRECT").is_some_and(|v| !v.is_empty());
    fs || connect
}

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

    // SBI-H5: when file/connect interposition is requested via the ambient
    // `AH_H5_*` env (translated from the AgentHarborFS interpose socket by the
    // static-binary leak guard, or a connect-redirect rule), ALSO select the
    // classified file-mutating (openat/mkdirat/unlinkat/renameat/renameat2) and
    // connect sites to body-patch. The C installer picks the H5 file vs connect
    // policy per site from the `nr` we pass. The exec-only path (no H5 env) is
    // unchanged. The H5 policies are fail-safe (passthrough) if their env is
    // absent, so patching is harmless even without config; we gate on
    // `h5_nonexec_requested()` purely to keep the common exec-only path
    // byte-identical.
    let h5_wanted = h5_nonexec_requested(envp);
    let h5_sites: Vec<(u64, i64)> = if h5_wanted {
        sites
            .iter()
            .filter_map(|s| match s.nr {
                Some(nr) if is_h5_nonexec_nr(i64::from(nr)) => Some((s.addr, i64::from(nr))),
                _ => None,
            })
            .collect()
    } else {
        Vec::new()
    };

    tracing::info!(
        pid,
        sites_scanned,
        exec_sites = exec_sites.len(),
        h5_nonexec_sites = h5_sites.len(),
        h5_interpose_requested = h5_wanted,
        text = format_args!("[0x{text_start:x},0x{text_end:x})"),
        "static-hybrid: scanned agent .text for exec + H5 non-exec syscall sites"
    );

    // 3. Resolve the installer + arm entry points in the injected shim.
    let shim_bytes = std::fs::read(shim).map_err(|e| {
        StaticInjectError::ElfParse(format!("read hybrid shim {}: {e}", shim.display()))
    })?;
    let install_vaddr = hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h1_install")
        .ok_or_else(|| StaticInjectError::ElfParse("hybrid shim missing ah_h1_install".into()))?;
    let arm_vaddr = hybrid::resolve_dynsym_vaddr(&shim_bytes, "ah_h3_arm_req")
        .ok_or_else(|| StaticInjectError::ElfParse("hybrid shim missing ah_h3_arm_req".into()))?;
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

    // SBI-H5: after the exec sites (the critical primary route), body-patch the
    // requested file/connect sites in a SECOND install call. The shared hook
    // pool persists across calls, so this appends to the same allowlisted PC
    // range the backstop discovers. This is BEST-EFFORT: unlike exec routing, a
    // MISSED non-exec site cannot be SIGSYS-backstopped on a multithreaded
    // runtime (the patch IS the interception), so failure to patch a file/connect
    // site does NOT trigger the exec fallback — we log it and proceed. The pool
    // caps the COMBINED exec+H5 sites; keep H5 within the remaining budget so the
    // exec sites (already installed) are never crowded out.
    if !h5_sites.is_empty() {
        const POOL_SITE_BUDGET: usize = 64; // AH_H1_MAX_SITES (shared pool cap)
        let remaining = POOL_SITE_BUDGET.saturating_sub(exec_sites.len());
        let h5_to_patch: Vec<(u64, i64)> = h5_sites.iter().take(remaining).copied().collect();
        if h5_to_patch.len() < h5_sites.len() {
            tracing::warn!(
                pid,
                h5_sites = h5_sites.len(),
                h5_patchable = h5_to_patch.len(),
                exec_sites = exec_sites.len(),
                "static-hybrid: H5 non-exec sites exceed the shared hook-pool budget after \
                 exec sites — patching the first {} (interception is the patch; unpatched \
                 sites pass through un-interposed)",
                h5_to_patch.len()
            );
        }
        if !h5_to_patch.is_empty() {
            match hybrid::install_patches(&session, install_child, &h5_to_patch) {
                Ok(outcome) => tracing::info!(
                    pid,
                    requested = h5_to_patch.len(),
                    patched = outcome.patched,
                    last_diagnostic = outcome.last_diagnostic,
                    fs_socket = envp_lookup(envp, "AH_H5_FS_INTERPOSE_SOCKET"),
                    "static-hybrid: SBI-H5 scan/patch file+connect — in-tracee non-exec \
                     interpose sites installed (forwarding to the AgentHarborFS / redirect endpoint)"
                ),
                Err(e) => tracing::warn!(
                    pid,
                    error = %e,
                    "static-hybrid: SBI-H5 non-exec site patch failed — file/connect \
                     interposition unavailable this run (exec routing unaffected)"
                ),
            }
        }
    }

    // 4b. Guard: the in-tracee body-patch is the PRIMARY exec route. SBI-H4c
    //     fixed the two grok-specific blockers that used to force patched==0:
    //       * the vendored decoder now RELOCATES the `e8 <rel32>` (`call
    //         __syscall_ret`) in grok's `mov eax,59; syscall; mov rdi,rax; call`
    //         exec stub, so the 14-byte window measures + patches (patched==1);
    //       * the H3 backstop no longer traps non-exec syscalls to an in-process
    //         SIGSYS handler in production (USER_NOTIF) mode — it RET_ALLOWs
    //         them — so it no longer crashes grok's multithreaded runtime.
    //     grok therefore now takes the PURE inject path (patched>=1 → arm +
    //     detach). We keep the loud fallback ONLY for a genuine patched==0 (an
    //     agent whose exec stub the decoder still can't relocate, or a scan that
    //     found no exec site): there the pure-backstop-only route would be the
    //     sole exec observer and we prefer the proven supervisor. When
    //     patched>=1 we proceed to arm + detach as the pure hybrid.
    //
    //     NOTE: on the patched==0 fallback `session` (still attached) is dropped
    //     on the early return, killing the stopped terminal agent; the caller
    //     then falls back to the supervisor, which respawns a fresh agent.
    if patched == 0 {
        tracing::warn!(
            pid,
            exec_sites = exec_sites.len(),
            "static-hybrid: in-tracee body-patch routed 0 exec sites (primary route \
             unavailable on this agent) — falling back to the ptrace supervisor rather than \
             detaching with only the USER_NOTIF backstop as the sole exec route"
        );
        return Err(StaticInjectError::UnexpectedStop {
            context: "SBI-H4b in-tracee exec body-patch".into(),
            detail: format!(
                "patched 0 of {} exec site(s) — primary in-tracee route unavailable; \
                 fall back to the supervisor",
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
    // The launcher waits on its own `wait_pid` (a bwrap monitor pid distinct
    // from the reparented agent), so the notifier must NOT reap `pid` (that would
    // double-wait). reap_exit=false; missed execs (hence notifier SEIZEs) are
    // rare on the patched primary path, so the notifier's transient ptrace stops
    // do not meaningfully race the launcher's monitor wait.
    let notifier_handle = notifier::spawn_missed_exec_notifier_ex(listener, pid, false);

    // 6. Arm the seccomp PC-range backstop with USER_NOTIF (execve → notifier),
    //    exporting the listener fd to the notifier socket. want_notif=true so a
    //    missed exec reaches the external observer (a rewritten execve resets an
    //    in-process SIGSYS handler — the SBI-M4a failure).
    let arm = hybrid::arm_backstop(&session, arm_child, true, notify_sock.to_str())?;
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

    // Publish the shim's allowlisted .text bounds so the notifier's F3 exec
    // rewrite can locate a `syscall` gadget to run a rewritten missed exec
    // un-filtered (a plain USER_NOTIF CONTINUE would re-notify forever).
    notifier_handle.set_shim_text(arm.text_start, arm.text_end);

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
