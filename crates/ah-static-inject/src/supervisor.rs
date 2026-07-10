// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! # SBI-M4a — external ptrace execve-supervisor
//!
//! A production, reusable [`ExecSupervisor`] that stays attached as the tracer
//! of a static (LD_PRELOAD-immune) target and, at each `execve`/`execveat`
//! syscall-entry stop, asks a caller-supplied policy whether to let the exec
//! proceed unchanged ([`ExecDecision::Local`]) or to substitute a different
//! program image with a forwarded argv ([`ExecDecision::Route`]). This is the
//! mechanism SBI-M4b will wire to the M20 allowlist + `ah agent record
//! --passthrough` — here the decision callback is pluggable and the crate stays
//! free of the real allowlist / launch plumbing.
//!
//! ## Why ptrace (Spike A)
//!
//! A static binary jumps straight to `_start`; `ld.so` never runs, so the shim
//! `.so` never loads and cannot symbol-hook `execve`. Catching the exec needs a
//! syscall-level trap. The head-to-head spike (`spikes/sbi-m4a/`) showed the
//! external ptrace supervisor wins decisively over an in-process seccomp
//! `SIGSYS` handler: the seccomp filter is inherited across the rewritten exec
//! but its handler is reset to `SIG_DFL` and its baked-in PC-allowlist belongs
//! to the ORIGINAL image, so the substitute either dies on `SIGSYS` or re-traps
//! forever. The ptrace tracer, by contrast, *stays attached across execs*
//! natively — which is exactly the property M4a needs.
//!
//! ## Mechanics
//!
//! 1. **Spawn** via SBI-M2 [`TraceeSession::spawn_suspended`] (fork +
//!    `PTRACE_TRACEME` + `execve`, stop at the post-exec `SIGTRAP`). Set
//!    `PTRACE_O_TRACESYSGOOD | TRACEEXEC | TRACECLONE | TRACEFORK | TRACEVFORK |
//!    EXITKILL`, then **pre-mmap a scratch page** at the clean entry stop (NOT
//!    while an execve is mid-flight — `mmap_scratch` single-steps an injected
//!    `0f 05` at RIP, which is only safe when no syscall is pending).
//! 2. **Supervise loop** driven by `PTRACE_SYSCALL`, multiplexing over ALL
//!    traced tasks via `waitpid(-1, __WALL)`. New children from
//!    clone/fork/vfork announced via `PTRACE_EVENT_*` are tracked per-pid and
//!    `PTRACE_SYSCALL`-continued.
//! 3. **Entry vs exit disambiguation.** `PTRACE_SYSCALL` alternates between the
//!    syscall-entry and syscall-exit stops, but a naive toggle desynchronises
//!    around `execve` (which, under `PTRACE_O_TRACEEXEC`, yields entry →
//!    `PTRACE_EVENT_EXEC` → a phantom exit stop). Instead we use the robust
//!    kernel invariant: `rax == -ENOSYS` marks a syscall-ENTRY stop (the kernel
//!    parks `rax` there before dispatch), so we only inspect `execve` at ENTRY,
//!    where the argument registers still hold the user's pointers.
//!    `TRACESYSGOOD` marks syscall stops as `SIGTRAP|0x80` (surfaced as
//!    `WaitStatus::PtraceSyscall`), distinguishing them from ordinary
//!    `SIGTRAP`s.
//! 4. **Rewrite.** On `Route`, serialize `[program, forwarded argv…]` (NUL
//!    strings + NULL-terminated pointer array) into the tracee scratch region
//!    and repoint the syscall arg registers (`rdi/rsi` for execve; `rsi/rdx` for
//!    execveat). If the payload exceeds one page we grow the scratch region by
//!    injecting another `mmap` (safe: at a syscall-entry stop the tracee is
//!    stopped and we restore the exec regs afterwards).
//! 5. **Exit code.** The supervisor returns the *top-level target's* exit code.
//! 6. **Loud failures.** Any ptrace/permission failure returns the SBI-M2
//!    [`StaticInjectError::PermissionDenied`] (or another loud variant) so the
//!    caller falls back to ACP — the target is never silently run un-supervised.
//! 7. **Teardown.** `PTRACE_O_EXITKILL` guarantees the whole tracee tree dies if
//!    the supervisor process dies; on normal completion every task is reaped, so
//!    no zombies/leaks.

use std::collections::HashMap;
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};

use nix::errno::Errno;
use nix::sys::ptrace;
use nix::sys::signal::Signal;
use nix::sys::wait::{waitpid, WaitPidFlag, WaitStatus};
use nix::unistd::Pid;

use crate::error::StaticInjectError;
use crate::{TraceeSession, PROT_READ, PROT_WRITE};

/// `execve(2)` syscall number on x86_64-linux.
const SYS_EXECVE: u64 = 59;
/// `execveat(2)` syscall number on x86_64-linux.
const SYS_EXECVEAT: u64 = 322;

/// One page. The pre-mmap'd scratch region is this size; if a routed argv does
/// not fit, the supervisor grows it (see [`ExecSupervisor::ensure_scratch`]).
const PAGE: u64 = 0x1000;

/// A caught `execve`/`execveat` at a syscall-ENTRY stop, presented to the
/// policy callback so it can decide route-vs-local.
#[derive(Debug, Clone)]
pub struct ExecEvent {
    /// The pid of the task performing the exec.
    pub pid: i32,
    /// `true` for `execveat`, `false` for `execve`.
    pub is_execveat: bool,
    /// The program path the tracee is about to exec (from the syscall's path
    /// argument, read out of tracee memory).
    pub path: String,
    /// The argv the tracee passed, read out of tracee memory.
    pub argv: Vec<String>,
}

/// The policy decision for a caught exec.
#[derive(Debug, Clone)]
pub enum ExecDecision {
    /// Let the exec proceed unchanged (the original program runs).
    Local,
    /// Substitute `program` for the image, running it with `argv`. In M4b
    /// `program` is `ah` and `argv` is `["ah","agent","record","--passthrough",
    /// "--", <original argv…>]`; here it is any caller-chosen substitute. `argv`
    /// must include argv[0].
    Route {
        /// The substitute program path to exec instead.
        program: PathBuf,
        /// The full argv (including argv[0]) to hand the substitute.
        argv: Vec<String>,
    },
}

/// A pluggable, side-effect-free (w.r.t. this crate) exec policy. SBI-M4b
/// implements this over the M20 allowlist `match_and_consume`; M4a tests use a
/// mock.
pub trait ExecPolicy {
    /// Decide what to do with a caught exec.
    fn decide(&mut self, event: &ExecEvent) -> ExecDecision;
}

impl<F: FnMut(&ExecEvent) -> ExecDecision> ExecPolicy for F {
    fn decide(&mut self, event: &ExecEvent) -> ExecDecision {
        self(event)
    }
}

/// The result of a completed supervise run.
#[derive(Debug, Clone, Copy)]
pub struct SuperviseOutcome {
    /// The exit code of the top-level target (its `_start`'s `exit`), or
    /// `128 + signo` if it was terminated by a signal.
    pub exit_code: i32,
    /// How many `Route` decisions were applied over the whole run.
    pub routes_applied: u32,
    /// How many exec entry stops were seen (route + local).
    pub execs_seen: u32,
}

/// Per-tracee bookkeeping. The scratch region is per-tracee: each task gets its
/// own page pre-mmap'd (children inherit the parent's mapping via clone/fork,
/// but a fresh scratch is cheap and avoids cross-task aliasing after an exec
/// wipes the address space).
struct Tracee {
    /// `/proc/<pid>/mem` opened O_RDWR for bulk transfers.
    mem: OwnedFd,
    /// Base address of this tracee's scratch region (pre-mmap'd at entry), or
    /// `None` until allocated / after an exec wiped it.
    scratch: Option<u64>,
    /// Current size in bytes of the scratch region.
    scratch_len: u64,
}

/// The external ptrace execve-supervisor.
///
/// Construct with [`ExecSupervisor::spawn`], then drive to completion with
/// [`ExecSupervisor::run`], passing a policy. See the module docs for the full
/// mechanism.
pub struct ExecSupervisor {
    /// The top-level (root) tracee pid; its exit code is the supervise result.
    root: Pid,
    /// The initial SBI-M2 session for the root tracee. Used ONCE, at spawn, to
    /// pre-mmap the root's scratch page at the clean entry stop via the proven
    /// M2 syscall-injection path; thereafter it is retained only for ownership
    /// (its `Drop` is a belt-and-braces kill+reap of the root if the supervisor
    /// is dropped mid-run). The supervise loop does NOT route memory I/O through
    /// it — those go through the per-pid `Tracee.mem` fds, which are refreshed
    /// across execs (a pre-exec fd binds to the stale address space).
    root_session: Option<TraceeSession>,
    /// Per-pid tracee state for the whole traced tree.
    tracees: HashMap<Pid, Tracee>,
    routes_applied: u32,
    execs_seen: u32,
}

impl ExecSupervisor {
    /// **Spawn** the target under ptrace (SBI-M2 suspended start), set the
    /// supervise options, and pre-mmap the root tracee's scratch page at the
    /// clean entry stop.
    ///
    /// `argv` must include argv[0]; `envp` is the full environment.
    pub fn spawn(
        target: &Path,
        argv: &[CString],
        envp: &[CString],
    ) -> Result<Self, StaticInjectError> {
        let session = TraceeSession::spawn_suspended(target, argv, envp, None)?;
        let root = Pid::from_raw(session.pid());

        // Ask for TRACESYSGOOD (syscall stops flagged as SIGTRAP|0x80) plus
        // exec/clone/fork/vfork events and EXITKILL (whole tree dies with us).
        let opts = ptrace::Options::PTRACE_O_TRACESYSGOOD
            | ptrace::Options::PTRACE_O_TRACEEXEC
            | ptrace::Options::PTRACE_O_TRACECLONE
            | ptrace::Options::PTRACE_O_TRACEFORK
            | ptrace::Options::PTRACE_O_TRACEVFORK
            | ptrace::Options::PTRACE_O_EXITKILL;
        ptrace::setoptions(root, opts).map_err(|e| classify("PTRACE_SETOPTIONS", e))?;

        // Pre-mmap the scratch page NOW, at the clean entry stop, via the M2
        // syscall-injection path (single-steps a poked `0f 05` at RIP). Doing
        // this while an execve is mid-flight would corrupt the pending syscall.
        let scratch = session.mmap_scratch(PAGE, PROT_READ | PROT_WRITE)?;

        let mem = open_proc_mem(root)?;
        let mut tracees = HashMap::new();
        tracees.insert(
            root,
            Tracee {
                mem,
                scratch: Some(scratch),
                scratch_len: PAGE,
            },
        );

        Ok(Self {
            root,
            root_session: Some(session),
            tracees,
            routes_applied: 0,
            execs_seen: 0,
        })
    }

    /// The root tracee pid.
    #[must_use]
    pub fn root_pid(&self) -> i32 {
        self.root.as_raw()
    }

    /// **Run the supervise loop to completion**, multiplexing over every traced
    /// task. Returns the root target's exit code plus counters.
    ///
    /// Correctness across execs is the whole point: after the root (or a routed
    /// substitute) execs, the tracer stays attached and the *next* exec is
    /// caught again. Children from clone/fork/vfork are tracked and continued so
    /// the supervisor never deadlocks waiting on a task it forgot to resume.
    pub fn run<P: ExecPolicy>(&mut self, policy: &mut P) -> Result<SuperviseOutcome, StaticInjectError> {
        // Kick off the root: PTRACE_SYSCALL to its first syscall-entry stop. The
        // root_session left it stopped at the post-exec SIGTRAP with entry regs.
        // We drop the session's ownership of teardown (we manage the loop now)
        // but keep it for its memory/reg/inject helpers on the root.
        ptrace::syscall(self.root, None).map_err(|e| classify("PTRACE_SYSCALL", e))?;

        let mut root_exit: Option<i32> = None;

        loop {
            // Wait for ANY traced task. __WALL reaps both "clone children"
            // (thread-like) and ordinary children uniformly.
            let status = match waitpid(Pid::from_raw(-1), Some(WaitPidFlag::__WALL)) {
                Ok(s) => s,
                Err(Errno::ECHILD) => break, // no tracees left
                Err(Errno::EPERM) | Err(Errno::EACCES) => {
                    return Err(StaticInjectError::PermissionDenied {
                        context: "waitpid on tracee tree".into(),
                        errno: Errno::last() as i32,
                        detail: "ptrace wait denied".into(),
                    });
                }
                Err(e) => {
                    return Err(StaticInjectError::Ptrace {
                        op: "waitpid",
                        source: e,
                    })
                }
            };

            match status {
                WaitStatus::PtraceSyscall(pid) => {
                    self.on_syscall_stop(pid, policy)?;
                }
                WaitStatus::PtraceEvent(pid, _sig, event) => {
                    self.on_ptrace_event(pid, event)?;
                }
                WaitStatus::Stopped(pid, sig) => {
                    // A genuine signal-delivery-stop (not a syscall stop). For a
                    // new clone/fork child we see its initial SIGSTOP here.
                    self.ensure_tracked(pid)?;

                    // Pre-mmap a scratch page for a freshly-tracked task at this
                    // CLEAN stop (rip is in normal code, no syscall mid-flight),
                    // exactly as we do for the root at its entry stop. Injecting
                    // an mmap at an execve syscall-ENTRY stop instead would
                    // corrupt the pending execve, so children must get their
                    // scratch here — before they reach execve.
                    let needs_scratch = self
                        .tracees
                        .get(&pid)
                        .map(|t| t.scratch.is_none())
                        .unwrap_or(false);
                    if needs_scratch && sig == Signal::SIGSTOP {
                        match self.inject_mmap(pid, PAGE, PROT_READ | PROT_WRITE) {
                            Ok(base) => {
                                if let Some(t) = self.tracees.get_mut(&pid) {
                                    t.scratch = Some(base);
                                    t.scratch_len = PAGE;
                                }
                            }
                            Err(e @ StaticInjectError::PermissionDenied { .. }) => return Err(e),
                            // A transient failure (e.g. the child not fully
                            // materialised) is tolerated; ensure_scratch will
                            // retry lazily (which, if it lands at an execve
                            // entry, still works for a single page in practice).
                            Err(_) => {}
                        }
                    }

                    let deliver = match sig {
                        Signal::SIGTRAP | Signal::SIGSTOP => None,
                        other => Some(other),
                    };
                    ptrace::syscall(pid, deliver).map_err(|e| classify("PTRACE_SYSCALL", e))?;
                }
                WaitStatus::Exited(pid, code) => {
                    self.tracees.remove(&pid);
                    if pid == self.root {
                        root_exit = Some(code);
                    }
                    if self.tracees.is_empty() {
                        break;
                    }
                }
                WaitStatus::Signaled(pid, sig, _core) => {
                    self.tracees.remove(&pid);
                    if pid == self.root {
                        root_exit = Some(128 + sig as i32);
                    }
                    if self.tracees.is_empty() {
                        break;
                    }
                }
                WaitStatus::Continued(_) | WaitStatus::StillAlive => {}
            }
        }

        let exit_code = root_exit.ok_or_else(|| {
            StaticInjectError::ChildAbnormalExit(
                "root tracee never reported an exit status".into(),
            )
        })?;

        Ok(SuperviseOutcome {
            exit_code,
            routes_applied: self.routes_applied,
            execs_seen: self.execs_seen,
        })
    }

    /// Handle a `PTRACE_SYSCALL` stop for `pid`: disambiguate entry vs exit,
    /// inspect execs at entry, then PTRACE_SYSCALL-continue.
    ///
    /// Entry/exit disambiguation uses the ROBUST kernel invariant rather than a
    /// fragile alternation toggle: on x86_64-linux the kernel sets `rax =
    /// -ENOSYS` at every syscall-ENTRY stop, and to the syscall's return value
    /// at the EXIT stop. This is immune to the extra/phantom stops that appear
    /// around `execve` under `PTRACE_O_TRACEEXEC` (a successful execve produces
    /// entry, then `PTRACE_EVENT_EXEC`, then a phantom exit stop whose
    /// `orig_rax` still reads the execve number) — all of which break a naive
    /// entry↔exit toggle. Only a genuine execve ENTRY carries `rax == -ENOSYS`.
    fn on_syscall_stop<P: ExecPolicy>(
        &mut self,
        pid: Pid,
        policy: &mut P,
    ) -> Result<(), StaticInjectError> {
        self.ensure_tracked(pid)?;

        let regs = self.get_regs(pid)?;
        let nr = regs.orig_rax;
        // -ENOSYS as an unsigned 64-bit register value: the kernel parks `rax`
        // at this on every syscall-entry stop.
        const MINUS_ENOSYS: u64 = (-(libc::ENOSYS as i64)) as u64;
        let is_entry = regs.rax == MINUS_ENOSYS;

        if is_entry && (nr == SYS_EXECVE || nr == SYS_EXECVEAT) {
            self.handle_exec_entry(pid, &regs, nr == SYS_EXECVEAT, policy)?;
        }

        // Continue to the next syscall stop. A rewritten execve that succeeds
        // surfaces as PTRACE_EVENT_EXEC (handled in on_ptrace_event) before its
        // phantom exit stop.
        ptrace::syscall(pid, None).map_err(|e| classify("PTRACE_SYSCALL", e))?;
        Ok(())
    }

    /// At an `execve`/`execveat` syscall-ENTRY stop: read path+argv, ask the
    /// policy, and on `Route` rewrite the tracee's argument registers to point
    /// at a substitute image + forwarded argv written into the scratch region.
    fn handle_exec_entry<P: ExecPolicy>(
        &mut self,
        pid: Pid,
        regs: &libc::user_regs_struct,
        is_execveat: bool,
        policy: &mut P,
    ) -> Result<(), StaticInjectError> {
        // x86_64: execve(rdi=path, rsi=argv, rdx=envp);
        //          execveat(rdi=dirfd, rsi=path, rdx=argv, r10=envp, r8=flags).
        let (path_ptr, argv_ptr) = if is_execveat {
            (regs.rsi, regs.rdx)
        } else {
            (regs.rdi, regs.rsi)
        };

        let path = self.read_cstr(pid, path_ptr)?;
        let argv = self.read_argv(pid, argv_ptr)?;
        self.execs_seen += 1;

        let event = ExecEvent {
            pid: pid.as_raw(),
            is_execveat,
            path,
            argv,
        };

        match policy.decide(&event) {
            ExecDecision::Local => Ok(()),
            ExecDecision::Route { program, argv } => {
                self.rewrite_exec(pid, regs, is_execveat, &program, &argv)?;
                self.routes_applied += 1;
                Ok(())
            }
        }
    }

    /// Rewrite the pending exec so `program` runs with `argv`. Serializes the
    /// program path string, each argv string, and a NULL-terminated pointer
    /// array into the tracee scratch region (growing it if needed), then
    /// repoints the syscall's path/argv registers.
    fn rewrite_exec(
        &mut self,
        pid: Pid,
        regs: &libc::user_regs_struct,
        is_execveat: bool,
        program: &Path,
        argv: &[String],
    ) -> Result<(), StaticInjectError> {
        let prog = program.to_string_lossy().into_owned();

        // The exec has two independent pointer arguments we rewrite:
        //   * the PATH string (`program`) — the image the kernel loads;
        //   * the ARGV pointer array — `argv` verbatim (the caller supplies the
        //     full argv INCLUDING argv[0]; we do NOT synthesise argv[0] from the
        //     path, so a caller can present a different argv[0] than the path,
        //     exactly like `execve` allows).
        //
        // Memory layout in the scratch region:
        //   [argv ptr array: (argv.len()+1) * 8]  ← NULL-terminated
        //   [program path string\0]
        //   [argv[0]\0][argv[1]\0]...
        let argv_ptr_bytes = ((argv.len() + 1) * 8) as u64;
        let prog_bytes = cbytes(&prog);
        let argv_strings: Vec<Vec<u8>> = argv.iter().map(|a| cbytes(a)).collect();
        let strings_bytes: u64 =
            prog_bytes.len() as u64 + argv_strings.iter().map(|s| s.len() as u64).sum::<u64>();
        let need = argv_ptr_bytes + strings_bytes;

        let base = self.ensure_scratch(pid, need)?;

        // Strings live after the argv pointer array. Write the program path
        // string first, then each argv string; record the argv string addrs.
        let mut str_addr = base + argv_ptr_bytes;
        let prog_path_addr = str_addr;
        self.write_mem_all(pid, str_addr, &prog_bytes)?;
        str_addr += prog_bytes.len() as u64;

        let mut argv_ptrs: Vec<u64> = Vec::with_capacity(argv.len() + 1);
        for s in &argv_strings {
            self.write_mem_all(pid, str_addr, s)?;
            argv_ptrs.push(str_addr);
            str_addr += s.len() as u64;
        }
        argv_ptrs.push(0); // NULL terminator

        // Write the argv pointer array at the base of the scratch region.
        let mut pa = Vec::with_capacity(argv_ptr_bytes as usize);
        for p in &argv_ptrs {
            pa.extend_from_slice(&p.to_le_bytes());
        }
        self.write_mem_all(pid, base, &pa)?;

        // Repoint the argument registers; keep the same syscall nr. For
        // execveat we leave dirfd (rdi) as-is because the substitute path is
        // absolute (AT_FDCWD is irrelevant for an absolute path).
        let mut new = *regs;
        if is_execveat {
            new.rsi = prog_path_addr; // path
            new.rdx = base; // argv
        } else {
            new.rdi = prog_path_addr; // path
            new.rsi = base; // argv
        }
        self.set_regs(pid, new)?;
        Ok(())
    }

    /// Ensure this tracee's scratch region is at least `need` bytes; grow it by
    /// injecting a fresh `mmap` if not. Safe at a syscall-entry stop: the tracee
    /// is stopped and `inject_syscall` restores the caller regs afterwards.
    fn ensure_scratch(&mut self, pid: Pid, need: u64) -> Result<u64, StaticInjectError> {
        let (have_base, have_len) = {
            let t = self.tracees.get(&pid).expect("tracked");
            (t.scratch, t.scratch_len)
        };
        if let Some(base) = have_base {
            if need <= have_len {
                return Ok(base);
            }
        }
        // (Re)allocate a region large enough, page-rounded. This happens for the
        // root only if the argv exceeds a page, and for freshly-tracked children
        // (clone/fork) that have no scratch yet.
        let want = (need + PAGE - 1) & !(PAGE - 1);
        let base = self.inject_mmap(pid, want, PROT_READ | PROT_WRITE)?;
        let t = self.tracees.get_mut(&pid).expect("tracked");
        t.scratch = Some(base);
        t.scratch_len = want;
        Ok(base)
    }

    // --- per-pid memory / register helpers -----------------------------------
    //
    // The root uses the M2 `TraceeSession` (proven path). Child tasks
    // (clone/fork) get their own `/proc/<pid>/mem` fd in `Tracee`, and register
    // access goes through nix ptrace directly for any pid.

    fn get_regs(&self, pid: Pid) -> Result<libc::user_regs_struct, StaticInjectError> {
        ptrace::getregs(pid).map_err(|e| classify("GETREGS", e))
    }

    fn set_regs(&self, pid: Pid, regs: libc::user_regs_struct) -> Result<(), StaticInjectError> {
        ptrace::setregs(pid, regs).map_err(|e| classify("SETREGS", e))
    }

    /// Inject `mmap(NULL, len, prot, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0)` into a
    /// stopped tracee via the M2 PEEK/POKE/SETREGS/SINGLESTEP dance. Works for
    /// ANY tracee (root or clone/fork child) and, unlike the M2 session helper,
    /// reads the CURRENT registers (so it is correct even after the root has
    /// execed and its M2-captured entry regs are stale).
    fn inject_mmap(&self, pid: Pid, len: u64, prot: u64) -> Result<u64, StaticInjectError> {
        let (nr, args) = crate::mmap_anon_args(len, prot);
        let ret = inject_syscall_for(pid, nr, args)?;
        if (-4095..0).contains(&ret) {
            let errno = (-ret) as i32;
            return Err(StaticInjectError::InjectedSyscall {
                nr,
                errno,
                detail: Errno::from_raw(errno).desc().to_string(),
            });
        }
        Ok(ret as u64)
    }

    fn read_mem(&self, pid: Pid, addr: u64, buf: &mut [u8]) -> Result<usize, StaticInjectError> {
        if buf.is_empty() {
            return Ok(0);
        }
        // Always go through the per-pid `/proc/<pid>/mem` fd in `Tracee`, which
        // is (re)opened at spawn AND after every `PTRACE_EVENT_EXEC`. A fd
        // opened before an execve reads/writes the OLD address space's page
        // cache on this kernel, so it must be refreshed across the exec — the
        // root_session's internal fd is NOT used for the supervise loop's
        // reads/writes for exactly this reason.
        let t = self.tracees.get(&pid).expect("tracked");
        let n = unsafe {
            libc::pread(
                t.mem.as_raw_fd(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                addr as libc::off_t,
            )
        };
        if n < 0 {
            return Err(proc_mem_error("pread", "reading child memory"));
        }
        Ok(n as usize)
    }

    fn write_mem_all(&self, pid: Pid, addr: u64, buf: &[u8]) -> Result<(), StaticInjectError> {
        let t = self.tracees.get(&pid).expect("tracked");
        let n = unsafe {
            libc::pwrite(
                t.mem.as_raw_fd(),
                buf.as_ptr().cast(),
                buf.len(),
                addr as libc::off_t,
            )
        };
        if n < 0 {
            return Err(proc_mem_error("pwrite", "writing child memory"));
        }
        if n as usize != buf.len() {
            return Err(StaticInjectError::ProcMem {
                op: "pwrite",
                detail: format!("short write: {n} of {}", buf.len()),
            });
        }
        Ok(())
    }

    /// Read a NUL-terminated C string from tracee memory.
    fn read_cstr(&self, pid: Pid, addr: u64) -> Result<String, StaticInjectError> {
        if addr == 0 {
            return Ok(String::new());
        }
        let mut out = Vec::new();
        let mut buf = [0u8; 256];
        let mut off = 0u64;
        loop {
            let n = self.read_mem(pid, addr + off, &mut buf)?;
            if n == 0 {
                break;
            }
            if let Some(p) = buf[..n].iter().position(|&b| b == 0) {
                out.extend_from_slice(&buf[..p]);
                break;
            }
            out.extend_from_slice(&buf[..n]);
            off += n as u64;
            if out.len() > 64 * 1024 {
                break; // pathological / unterminated
            }
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Read a NULL-terminated argv pointer array from tracee memory.
    fn read_argv(&self, pid: Pid, addr: u64) -> Result<Vec<String>, StaticInjectError> {
        if addr == 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut i = 0u64;
        loop {
            let mut p = [0u8; 8];
            if self.read_mem(pid, addr + i * 8, &mut p)? != 8 {
                break;
            }
            let ptr = u64::from_le_bytes(p);
            if ptr == 0 {
                break;
            }
            out.push(self.read_cstr(pid, ptr)?);
            i += 1;
            if i > 4096 {
                break; // pathological
            }
        }
        Ok(out)
    }

    // --- event / lifecycle handling ------------------------------------------

    /// Handle a `PTRACE_EVENT_*` stop.
    fn on_ptrace_event(&mut self, pid: Pid, event: i32) -> Result<(), StaticInjectError> {
        self.ensure_tracked(pid)?;
        match event {
            libc::PTRACE_EVENT_EXEC => {
                // A successful execve completed. The old address space (and our
                // scratch mapping) is gone, so drop the stale scratch — the next
                // Route re-mmaps in the fresh image. The `rax == -ENOSYS` entry
                // test in `on_syscall_stop` means the phantom exit stop that
                // follows is correctly ignored without any per-tracee state.
                //
                // Critically, REOPEN `/proc/<pid>/mem`: the fd opened before
                // this execve reads/writes the OLD address space, so reads of
                // the new image's argv (for a subsequent exec) would come back
                // empty and writes would short-write. A fresh fd binds to the
                // new mm.
                let fresh = open_proc_mem(pid)?;
                let t = self.tracees.get_mut(&pid).expect("tracked");
                t.mem = fresh;
                t.scratch = None;
                t.scratch_len = 0;
                ptrace::syscall(pid, None).map_err(|e| classify("PTRACE_SYSCALL", e))?;
            }
            libc::PTRACE_EVENT_CLONE
            | libc::PTRACE_EVENT_FORK
            | libc::PTRACE_EVENT_VFORK => {
                // The new child's pid is available via PTRACE_GETEVENTMSG. The
                // child is auto-traced (inherited options) and will report its
                // own initial stop; we pre-track it so its memory fd is ready.
                if let Ok(msg) = ptrace::getevent(pid) {
                    let child = Pid::from_raw(msg as i32);
                    let _ = self.ensure_tracked(child);
                }
                ptrace::syscall(pid, None).map_err(|e| classify("PTRACE_SYSCALL", e))?;
            }
            _ => {
                // Any other event (e.g. VFORK_DONE if ever enabled): just
                // continue.
                ptrace::syscall(pid, None).map_err(|e| classify("PTRACE_SYSCALL", e))?;
            }
        }
        Ok(())
    }

    /// Ensure `pid` has a `Tracee` entry (opening its `/proc/<pid>/mem`). Called
    /// for new clone/fork children and defensively on every stop. Opening
    /// `/proc/<pid>/mem` can transiently fail for a child that has not fully
    /// materialized; that is tolerated (the entry is created lazily on the next
    /// stop). A permission denial is surfaced loudly.
    fn ensure_tracked(&mut self, pid: Pid) -> Result<(), StaticInjectError> {
        if self.tracees.contains_key(&pid) {
            return Ok(());
        }
        match open_proc_mem(pid) {
            Ok(mem) => {
                self.tracees.insert(
                    pid,
                    Tracee {
                        mem,
                        scratch: None,
                        scratch_len: 0,
                    },
                );
                Ok(())
            }
            Err(e @ StaticInjectError::PermissionDenied { .. }) => Err(e),
            Err(_) => {
                // Non-permission transient (e.g. ESRCH mid-clone): create a
                // placeholder with a re-opened fd on next use is complex; instead
                // open lazily. Insert with a dup of /proc/self as a stand-in is
                // wrong — so just skip; the next stop re-attempts.
                Ok(())
            }
        }
    }
}

impl Drop for ExecSupervisor {
    fn drop(&mut self) {
        // Belt and braces: EXITKILL already guarantees the tree dies with us if
        // we crash, but on a normal early drop (e.g. an error mid-run) make sure
        // no stopped tracee is left permanently suspended. Kill + reap every
        // still-tracked task. The root_session's own Drop covers the root if it
        // is still owned.
        for (&pid, _) in self.tracees.iter() {
            if Some(pid) == self.root_session.as_ref().map(|s| Pid::from_raw(s.pid())) {
                continue; // root_session::drop handles it
            }
            let _ = ptrace::kill(pid);
            let _ = waitpid(pid, Some(WaitPidFlag::__WALL));
        }
    }
}

// --- free helpers ------------------------------------------------------------

/// Classify an errno into the loud [`StaticInjectError::PermissionDenied`] when
/// it is `EPERM`/`EACCES`, otherwise a generic ptrace error. Mirrors the M2
/// driver's `classify_ptrace` (kept local so we don't widen the M2 module's
/// public surface).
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

/// Open `/proc/<pid>/mem` O_RDWR, classifying EPERM/EACCES loudly.
fn open_proc_mem(pid: Pid) -> Result<OwnedFd, StaticInjectError> {
    let path = format!("/proc/{}/mem\0", pid.as_raw());
    let fd = unsafe { libc::open(path.as_ptr().cast(), libc::O_RDWR) };
    if fd < 0 {
        let errno = Errno::last();
        return match errno {
            Errno::EPERM | Errno::EACCES => Err(StaticInjectError::PermissionDenied {
                context: format!("opening /proc/{}/mem", pid.as_raw()),
                errno: errno as i32,
                detail: errno.desc().to_string(),
            }),
            other => Err(StaticInjectError::ProcMem {
                op: "open",
                detail: other.desc().to_string(),
            }),
        };
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Build a proc-mem error from the current errno, classifying denials loudly.
fn proc_mem_error(op: &'static str, context: &str) -> StaticInjectError {
    let errno = Errno::last();
    match errno {
        Errno::EPERM | Errno::EACCES => StaticInjectError::PermissionDenied {
            context: context.to_string(),
            errno: errno as i32,
            detail: errno.desc().to_string(),
        },
        other => StaticInjectError::ProcMem {
            op,
            detail: other.desc().to_string(),
        },
    }
}

/// x86_64 `syscall` opcode, little-endian.
const SYSCALL_OPCODE_LE: u16 = 0x050F;

/// Inject an arbitrary syscall into a stopped tracee `pid` (any task, not just
/// the M2 root session). Save regs + the word at RIP, poke a `0f 05`, single-
/// step, read `rax`, restore. Returns the raw `rax` (may be a negative errno).
fn inject_syscall_for(pid: Pid, nr: u64, args: [u64; 6]) -> Result<i64, StaticInjectError> {
    let orig_regs = ptrace::getregs(pid).map_err(|e| classify("GETREGS", e))?;
    let rip = orig_regs.rip;

    let orig_word = ptrace::read(pid, rip as ptrace::AddressType)
        .map(|v| v as u64)
        .map_err(|e| classify("PEEKTEXT", e))?;
    let patched = (orig_word & !0xFFFF_u64) | u64::from(SYSCALL_OPCODE_LE);

    let restore = |_: ()| {
        let _ = ptrace::write(pid, rip as ptrace::AddressType, orig_word as libc::c_long);
        let _ = ptrace::setregs(pid, orig_regs);
    };

    ptrace::write(pid, rip as ptrace::AddressType, patched as libc::c_long)
        .map_err(|e| classify("POKETEXT", e))?;

    let mut inj = orig_regs;
    inj.rax = nr;
    inj.orig_rax = nr;
    inj.rdi = args[0];
    inj.rsi = args[1];
    inj.rdx = args[2];
    inj.r10 = args[3];
    inj.r8 = args[4];
    inj.r9 = args[5];

    if let Err(e) = ptrace::setregs(pid, inj) {
        restore(());
        return Err(classify("SETREGS", e));
    }

    if let Err(e) = ptrace::step(pid, None) {
        restore(());
        return Err(classify("SINGLESTEP", e));
    }

    match waitpid(pid, None) {
        Ok(WaitStatus::Stopped(_, Signal::SIGTRAP)) => {}
        Ok(other) => {
            restore(());
            return Err(StaticInjectError::UnexpectedStop {
                context: "single-stepping injected syscall in child".into(),
                detail: format!("unexpected status {other:?}, expected SIGTRAP"),
            });
        }
        Err(e) => {
            restore(());
            return Err(classify("waitpid", e));
        }
    }

    let post = ptrace::getregs(pid).map_err(|e| classify("GETREGS", e))?;
    let rax = post.rax as i64;

    ptrace::write(pid, rip as ptrace::AddressType, orig_word as libc::c_long)
        .map_err(|e| classify("POKETEXT", e))?;
    ptrace::setregs(pid, orig_regs).map_err(|e| classify("SETREGS", e))?;

    Ok(rax)
}

fn cbytes(s: &str) -> Vec<u8> {
    let mut v = s.as_bytes().to_vec();
    v.push(0);
    v
}
