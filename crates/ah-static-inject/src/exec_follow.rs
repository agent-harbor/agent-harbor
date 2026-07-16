// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SBI-H4b — follow an agent's exec chain through wrapper scripts / bubblewrap
//! to the FIRST exec of an LD_PRELOAD-immune (no `PT_INTERP`) binary, and hand
//! the caller a [`TraceeSession`] adopted at THAT `PTRACE_EVENT_EXEC` stop so it
//! can inject → scan → patch → arm → detach on the *terminal static binary*
//! instead of the first (wrapper) exec.
//!
//! ## Why
//!
//! `grok` is not a static ELF at its launch path: it is
//! `bin/grok` (`#!bash`) → `exec bwrap … -- grok-launcher` → `grok-launcher`
//! (`#!bash`, `exec -a "grok" …`) → the static-pie `libexec/grok/grok`. bwrap
//! runs the terminal binary in a NEW mount + PID namespace. The shipped hybrid
//! launcher injected at the FIRST exec, which lands on the bash/bwrap wrapper
//! (dynamic, has `PT_INTERP`); scanning for grok's `.text` then fails and the
//! hybrid falls back to the supervisor. This driver mirrors the shipped
//! [`crate::ExecSupervisor`]'s exec-following (`PTRACE_O_TRACEEXEC |
//! TRACECLONE | TRACEFORK | TRACEVFORK`) but STOPS at the first no-`PT_INTERP`
//! exec and returns rather than staying attached per-syscall.
//!
//! ## Namespace handling
//!
//! ptrace works across PID namespaces: the tracer (this process, OUTSIDE bwrap's
//! namespaces) sees GLOBAL pids from `waitpid`, and uses those for
//! `/proc/<globalpid>/exe`, `/proc/<globalpid>/maps` and `/proc/<globalpid>/mem`.
//! The shim `.so` is read from the HOST filesystem by the tracer and written
//! into target memory, so bwrap's MOUNT namespace does not block injection. The
//! immunity test reads `/proc/<globalpid>/exe` (the real on-host resolved path,
//! immune to the tracee's mount view).
//!
//! Linux x86_64 + aarch64. The follow mechanism is arch-agnostic: it drives the
//! arch-mapped [`crate::TraceeSession`] (aarch64 uses `PTRACE_GETREGSET`) plus
//! `waitpid` + `PTRACE_EVENT_EXEC`, so the SAME module compiles on both arches.

#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use std::collections::HashSet;
use std::ffi::CString;
use std::path::{Path, PathBuf};

use nix::errno::Errno;
use nix::sys::ptrace;
use nix::sys::signal::Signal;
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::{ForkResult, Pid, execve, fork};

use nix::sys::personality::{self, Persona};

use crate::Result;
use crate::TraceeSession;
use crate::elf_sniff::is_ld_preload_immune;
use crate::error::StaticInjectError;

/// Classify an errno into the loud permission-denied variant, else generic.
fn classify(op: &'static str, errno: Errno) -> StaticInjectError {
    match errno {
        Errno::EPERM | Errno::EACCES => StaticInjectError::PermissionDenied {
            context: format!("ptrace {op}"),
            errno: errno as i32,
            detail: errno.desc().to_string(),
        },
        other => StaticInjectError::Ptrace { op, source: other },
    }
}

/// The result of following an agent's exec chain to its terminal static binary.
pub struct FollowedExec {
    /// A [`TraceeSession`] adopted at the terminal binary's `PTRACE_EVENT_EXEC`
    /// stop (regs = its `_start` entry regs). Ready for `inject_runtime` etc.
    pub session: TraceeSession,
    /// The GLOBAL pid of the terminal binary (== `session.pid()`), kept explicit
    /// for the caller's `/proc/<globalpid>/{maps,mem}` reads across namespaces.
    pub global_pid: i32,
    /// The pid of the ORIGINAL direct child of THIS process (the fork'd wrapper,
    /// which `exec`s down the chain: `bash → bwrap`). Under bubblewrap the
    /// terminal binary is a GRANDCHILD reparented into bwrap's namespace, so it
    /// is NOT waitable via `waitpid` after we detach it; the direct child (the
    /// bwrap MONITOR) stays our child and exits with the terminal's PROPAGATED
    /// exit code. The launcher waits on THIS pid for the agent's exit status.
    /// When there is no wrapper chain (a bare static agent) this equals
    /// `global_pid`.
    pub root_child_pid: i32,
    /// The on-host resolved path of the terminal binary (`/proc/<pid>/exe`).
    pub terminal_exe: PathBuf,
    /// How many execs were traversed before the terminal (wrapper hops).
    pub wrapper_execs: u32,
}

/// Track a pid whose whole subtree must be killed if we bail before detach.
struct KillTree {
    pids: HashSet<i32>,
    disarmed: bool,
}

impl KillTree {
    fn new() -> Self {
        Self {
            pids: HashSet::new(),
            disarmed: false,
        }
    }
    fn track(&mut self, pid: i32) {
        self.pids.insert(pid);
    }
    fn untrack(&mut self, pid: i32) {
        self.pids.remove(&pid);
    }
    /// Once we have successfully adopted the terminal session (about to hand it
    /// to the caller), we must NOT kill it on drop — the caller owns it.
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for KillTree {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        // EXITKILL guarantees the tree dies if WE die, but on a normal error
        // return (we survive and fall back to the supervisor, which re-spawns a
        // FRESH agent) we must not leave the stopped tree abandoned. Kill+reap.
        for &pid in &self.pids {
            let p = Pid::from_raw(pid);
            let _ = ptrace::kill(p);
            let _ = waitpid(p, Some(WaitPidFlag::__WALL));
        }
    }
}

/// **Spawn `target argv` under `envp` and follow its exec chain to the terminal
/// LD_PRELOAD-immune binary.**
///
/// Forks a `PTRACE_TRACEME` child (ADDR_NO_RANDOMIZE, so the terminal binary
/// also loads without ASLR), sets `PTRACE_O_TRACEEXEC | TRACECLONE | TRACEFORK |
/// TRACEVFORK | EXITKILL`, then `PTRACE_CONT`s the whole tree, inspecting each
/// `PTRACE_EVENT_EXEC`. At each exec it resolves `/proc/<globalpid>/exe` and
/// tests LD_PRELOAD-immunity ([`is_ld_preload_immune`]); the first immune exec
/// is the terminal static binary — we snapshot regs there and return an adopted
/// [`TraceeSession`] (the tracee stays STOPPED at that exec, ready to inject).
///
/// If the whole chain runs to completion without ever hitting a no-`PT_INTERP`
/// exec, we return [`StaticInjectError::ElfParse`] (loud → caller falls back to
/// the supervisor). Permission denial is surfaced verbatim.
///
/// `max_execs` bounds the wrapper depth we will traverse (defensive against a
/// pathological exec loop). grok is 3 hops; 32 is generous.
pub fn spawn_and_follow_to_terminal_exec(
    target: &Path,
    argv: &[CString],
    envp: &[CString],
    max_execs: u32,
) -> Result<FollowedExec> {
    if !target.exists() {
        return Err(StaticInjectError::BadTarget(format!(
            "{} does not exist",
            target.display()
        )));
    }
    let c_target = CString::new(target.as_os_str().as_encoded_bytes())
        .map_err(|_| StaticInjectError::BadTarget("path contains NUL".into()))?;

    // SAFETY: the child path calls only async-signal-safe libc wrappers
    // (ptrace, personality, execve) and never returns to Rust runtime code.
    let child = match unsafe { fork() }.map_err(StaticInjectError::Fork)? {
        ForkResult::Child => {
            if ptrace::traceme().is_err() {
                unsafe { libc::_exit(127) };
            }
            // ADDR_NO_RANDOMIZE is a process attribute that survives execve, so
            // the terminal static binary (after the wrapper chain) also loads
            // deterministically — the invariant `inject_runtime` relies on.
            let _ = personality::set(Persona::ADDR_NO_RANDOMIZE);
            let _ = execve(&c_target, argv, envp);
            unsafe { libc::_exit(127) };
        }
        ForkResult::Parent { child } => child,
    };

    let mut kt = KillTree::new();
    kt.track(child.as_raw());

    // The first stop is the post-exec SIGTRAP of the FIRST image (the wrapper).
    match waitpid(child, Some(WaitPidFlag::__WALL)) {
        Ok(WaitStatus::Stopped(_, Signal::SIGTRAP)) => {}
        Ok(WaitStatus::Exited(_, code)) => {
            kt.untrack(child.as_raw());
            return Err(StaticInjectError::ExecStopMissing(format!(
                "target exited prematurely with code {code} before any exec stop"
            )));
        }
        Ok(other) => {
            return Err(StaticInjectError::ExecStopMissing(format!(
                "first stop was {other:?}, expected post-exec SIGTRAP"
            )));
        }
        Err(Errno::EPERM) | Err(Errno::EACCES) => {
            return Err(StaticInjectError::PermissionDenied {
                context: "waitpid on tracee (follow first stop)".into(),
                errno: Errno::last() as i32,
                detail: "ptrace wait denied".into(),
            });
        }
        Err(e) => return Err(classify("waitpid", e)),
    }

    // Set exec/clone/fork/vfork tracing + EXITKILL, exactly like the supervisor.
    let opts = ptrace::Options::PTRACE_O_TRACEEXEC
        | ptrace::Options::PTRACE_O_TRACECLONE
        | ptrace::Options::PTRACE_O_TRACEFORK
        | ptrace::Options::PTRACE_O_TRACEVFORK
        | ptrace::Options::PTRACE_O_EXITKILL;
    ptrace::setoptions(child, opts).map_err(|e| classify("PTRACE_SETOPTIONS", e))?;

    // Check whether the FIRST image is already the terminal (a bare static agent
    // with no wrapper chain): if `/proc/<child>/exe` is immune, inject here.
    if let Some(exe) = proc_exe(child.as_raw()) {
        if is_ld_preload_immune(&exe) {
            tracing::info!(
                global_pid = child.as_raw(),
                exe = %exe.display(),
                "static-hybrid: first exec is already the terminal no-PT_INTERP binary"
            );
            return adopt_terminal(&mut kt, child.as_raw(), child.as_raw(), exe, 0);
        }
    }

    // Otherwise CONT the tree and follow execs.
    ptrace::cont(child, None).map_err(|e| classify("PTRACE_CONT", e))?;

    let mut wrapper_execs: u32 = 0;

    loop {
        let status = match waitpid(Pid::from_raw(-1), Some(WaitPidFlag::__WALL)) {
            Ok(s) => s,
            Err(Errno::ECHILD) => {
                return Err(StaticInjectError::ElfParse(
                    "exec chain ran to completion without any LD_PRELOAD-immune \
                     (no PT_INTERP) exec — no terminal static binary to inject into"
                        .into(),
                ));
            }
            Err(Errno::EPERM) | Err(Errno::EACCES) => {
                return Err(StaticInjectError::PermissionDenied {
                    context: "waitpid on tracee tree (follow loop)".into(),
                    errno: Errno::last() as i32,
                    detail: "ptrace wait denied".into(),
                });
            }
            Err(e) => return Err(classify("waitpid", e)),
        };

        match status {
            WaitStatus::PtraceEvent(pid, _sig, event) if event == libc::PTRACE_EVENT_EXEC => {
                // A successful execve completed in `pid`. Resolve the on-host
                // exe path (immune to the tracee's mount namespace) and test
                // immunity.
                let gp = pid.as_raw();
                let exe = proc_exe(gp);
                let immune = exe.as_deref().map(is_ld_preload_immune).unwrap_or(false);
                tracing::info!(
                    global_pid = gp,
                    exe = exe.as_deref().map(|p| p.display().to_string()).unwrap_or_default(),
                    immune,
                    wrapper_execs,
                    "static-hybrid: PTRACE_EVENT_EXEC on the followed chain"
                );
                if immune {
                    let exe = exe.expect("immune implies Some(exe)");
                    tracing::info!(
                        global_pid = gp,
                        exe = %exe.display(),
                        wrapper_execs,
                        "static-hybrid: followed exec chain to terminal no-PT_INTERP binary at \
                         pid {gp}"
                    );
                    return adopt_terminal(&mut kt, gp, child.as_raw(), exe, wrapper_execs);
                }
                // Still a wrapper (bash/bwrap, dynamic) — keep following.
                wrapper_execs += 1;
                if wrapper_execs > max_execs {
                    return Err(StaticInjectError::ElfParse(format!(
                        "followed {wrapper_execs} execs without reaching an LD_PRELOAD-immune \
                         binary (bounded at {max_execs}) — refusing to follow further"
                    )));
                }
                ptrace::cont(pid, None).map_err(|e| classify("PTRACE_CONT", e))?;
            }
            WaitStatus::PtraceEvent(pid, _sig, _event) => {
                // CLONE/FORK/VFORK: a new child (e.g. bwrap's pid-ns init). It is
                // auto-traced (inherited options); track it for kill-on-error and
                // continue the parent. The child reports its own SIGSTOP below.
                if let Ok(msg) = ptrace::getevent(pid) {
                    kt.track(msg as i32);
                }
                ptrace::cont(pid, None).map_err(|e| classify("PTRACE_CONT", e))?;
            }
            WaitStatus::Stopped(pid, sig) => {
                kt.track(pid.as_raw());
                // Deliver real signals, swallow the synthetic SIGSTOP/SIGTRAP the
                // new-child / exec announcements carry.
                let deliver = match sig {
                    Signal::SIGSTOP | Signal::SIGTRAP => None,
                    other => Some(other),
                };
                ptrace::cont(pid, deliver).map_err(|e| classify("PTRACE_CONT", e))?;
            }
            WaitStatus::Exited(pid, _code) => {
                kt.untrack(pid.as_raw());
                // The whole tree is gone only when waitpid returns ECHILD (top).
            }
            WaitStatus::Signaled(pid, _sig, _core) => {
                kt.untrack(pid.as_raw());
            }
            WaitStatus::PtraceSyscall(pid) => {
                // We did not request TRACESYSGOOD, but be robust: just continue.
                ptrace::cont(pid, None).map_err(|e| classify("PTRACE_CONT", e))?;
            }
            WaitStatus::Continued(_) | WaitStatus::StillAlive => {}
        }
    }
}

/// Snapshot the terminal binary's entry regs into an adopted [`TraceeSession`]
/// and hand it to the caller. Disarms the kill-tree for this pid: the caller now
/// owns the tracee lifecycle (inject → detach, or explicit kill on its own
/// error path via the returned session's Drop, which is why we re-arm its Drop).
fn adopt_terminal(
    kt: &mut KillTree,
    global_pid: i32,
    root_child_pid: i32,
    terminal_exe: PathBuf,
    wrapper_execs: u32,
) -> Result<FollowedExec> {
    // CRITICAL: at the `PTRACE_EVENT_EXEC` stop the tracee is NOT yet at a clean,
    // single-steppable instruction boundary — it is parked mid-execve-completion
    // (verified on real grok: `orig_rax == 59` (execve), `rax == -ENOSYS`). If we
    // inject here, the M2 syscall-injection single-step does NOT execute our
    // poked `0f 05` (the kernel consumes the resume finishing the exec), so the
    // injected `mmap` "returns" 0 and every subsequent `/proc/<pid>/mem` write
    // EIOs against the NULL page — the exact SBI-H4b inject failure.
    //
    // Do ONE `PTRACE_SINGLESTEP` + wait to advance PAST the execve completion to
    // the terminal image's real first-instruction stop (RIP unchanged at
    // `_start`, `rax` now the execve return). THEN the entry regs we snapshot are
    // the clean, injectable state the M3 loader (`inject_runtime`) requires —
    // exactly what `spawn_suspended`'s post-exec `SIGTRAP` gives for the
    // no-wrapper case.
    let p = Pid::from_raw(global_pid);
    ptrace::step(p, None).map_err(|e| classify("PTRACE_SINGLESTEP(settle exec)", e))?;
    match waitpid(p, Some(WaitPidFlag::__WALL)) {
        Ok(WaitStatus::Stopped(_, Signal::SIGTRAP)) => {}
        Ok(other) => {
            return Err(StaticInjectError::UnexpectedStop {
                context: "settling the terminal exec to its first-instruction stop".into(),
                detail: format!("unexpected status {other:?}, expected first-instruction SIGTRAP"),
            });
        }
        Err(Errno::EPERM) | Err(Errno::EACCES) => {
            return Err(StaticInjectError::PermissionDenied {
                context: "waitpid settling terminal exec".into(),
                errno: Errno::last() as i32,
                detail: "ptrace wait denied".into(),
            });
        }
        Err(e) => return Err(classify("waitpid", e)),
    }

    let session = TraceeSession::adopt_at_exec_stop(global_pid)?;
    // The caller owns the terminal from here; do NOT let the kill-tree reap it.
    // (Any OTHER tracked wrapper/child pids are still RUNNING — e.g. the bwrap
    // monitor, our direct child, which waits for the sandboxed terminal and
    // exits with its propagated status. They are NOT our ptrace-tracees in a
    // stopped state anymore, so leave them be; EXITKILL still reaps the tree if
    // WE die. The launcher waits on `root_child_pid` for the exit code.)
    kt.disarm();
    Ok(FollowedExec {
        session,
        global_pid,
        root_child_pid,
        terminal_exe,
        wrapper_execs,
    })
}

/// Resolve `/proc/<pid>/exe` to the on-host binary path. This is the REAL
/// resolved path as the TRACER (outside bwrap's mount namespace) sees it, so it
/// is immune to the tracee's private mount view and is exactly what we must
/// sniff for `PT_INTERP`.
fn proc_exe(pid: i32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}
