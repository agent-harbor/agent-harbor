// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! x86_64-linux ptrace suspended-start driver.
//!
//! This is a direct Rust port of the proven approach in codetracer's MCR
//! (`static_inject/ptrace_driver.nim`): `execTracee`, `waitForStop`,
//! `getRegs`/`setRegs`, `peekTextWord`/`pokeTextWord`, `injectSyscall`,
//! `openProcMem`/`readChildBytes`/`writeChildBytes`, `detach`.
//!
//! ## nix vs raw libc
//!
//! * ptrace requests (`TRACEME`, `GETREGS`, `SETREGS`, `PEEKTEXT`,
//!   `POKETEXT`, `CONT`, `SINGLESTEP`, `DETACH`) go through `nix::sys::ptrace`
//!   — nix 0.30 exposes typed wrappers for all of them and returns a typed
//!   `Errno`, which we can classify into the loud permission-denied variant.
//! * `personality(ADDR_NO_RANDOMIZE)` uses `nix::sys::personality`.
//! * `waitpid` + `WaitStatus` classification uses `nix::sys::wait`.
//! * `fork` / `execve` in the child use `nix::unistd` (the child path only
//!   calls async-signal-safe libc wrappers before `execve`).
//! * **Bulk child memory I/O** (`/proc/<pid>/mem` via `pread`/`pwrite`) drops
//!   to raw `libc` because we want positioned reads/writes of arbitrary length
//!   and precise errno classification; nix has no positioned `/proc/mem`
//!   helper. Word-level PEEK/POKE still go through nix for the 8-byte patches.

use std::ffi::CString;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::Path;

use nix::errno::Errno;
use nix::sys::personality::{self, Persona};
use nix::sys::ptrace;
use nix::sys::signal::Signal;
use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::{ForkResult, Pid, execve, fork};

use crate::Result;
use crate::error::StaticInjectError;

/// x86_64 `syscall` instruction, little-endian (`0f 05`).
const SYSCALL_OPCODE_LE: u16 = 0x050F;

/// Classify an errno into the loud [`StaticInjectError::PermissionDenied`]
/// when it is `EPERM`/`EACCES`, otherwise wrap it as a generic ptrace error.
fn classify_ptrace(op: &'static str, errno: Errno) -> StaticInjectError {
    match errno {
        Errno::EPERM | Errno::EACCES => StaticInjectError::PermissionDenied {
            context: format!("ptrace {op}"),
            errno: errno as i32,
            detail: errno.desc().to_string(),
        },
        other => StaticInjectError::Ptrace { op, source: other },
    }
}

/// The outcome of a single injected syscall.
#[derive(Debug, Clone, Copy)]
pub struct SyscallInjectOutcome {
    /// The raw `rax` value the syscall returned (may be a negative errno in
    /// the `-1..=-4095` band, encoded as a large `u64`).
    pub retval: i64,
}

/// The outcome of running an injected blob under the INT3 landing trap.
#[derive(Debug, Clone, Copy)]
pub struct RunBlobOutcome {
    /// `rax` at the moment the blob returned into the INT3 trap. Lets a blob
    /// communicate a small result back to the driver.
    pub rax: u64,
}

/// A live ptrace session over a suspended, freshly-`execve`'d static target.
///
/// Construct with [`TraceeSession::spawn_suspended`]; the child is stopped at
/// its entry point (post-exec `SIGTRAP`) with the original registers saved.
/// Use the memory / syscall / blob helpers, then [`TraceeSession::detach`] to
/// resume the child at its real entry point.
pub struct TraceeSession {
    pid: Pid,
    /// The register file captured at the post-exec stop; restored on detach.
    orig_regs: libc::user_regs_struct,
    /// `/proc/<pid>/mem` opened O_RDWR for bulk transfers.
    mem: OwnedFd,
    detached: bool,
}

impl TraceeSession {
    /// The tracee pid.
    #[must_use]
    pub fn pid(&self) -> i32 {
        self.pid.as_raw()
    }

    /// **Piece 1 — suspended start.**
    ///
    /// `fork()`; the child does `ptrace(TRACEME)`,
    /// `personality(ADDR_NO_RANDOMIZE)`, optionally redirects fd 2, then
    /// `execve(target, argv, envp)`. The parent `waitpid`s for the post-exec
    /// `SIGTRAP` (the child is stopped at its entry point, no user code run),
    /// captures the entry registers, and opens `/proc/<pid>/mem`.
    ///
    /// `argv` must already include argv[0]; `envp` is the full environment.
    /// `stderr_fd`, when `Some`, is `dup2`'d over the child's fd 2 before
    /// `execve` — the injected-blob test uses this to capture the child's
    /// stderr in a pipe.
    pub fn spawn_suspended(
        target: &Path,
        argv: &[CString],
        envp: &[CString],
        stderr_fd: Option<RawFd>,
    ) -> Result<Self> {
        if !target.exists() {
            return Err(StaticInjectError::BadTarget(format!(
                "{} does not exist",
                target.display()
            )));
        }
        let c_target = CString::new(target.as_os_str().as_encoded_bytes())
            .map_err(|_| StaticInjectError::BadTarget("path contains NUL".into()))?;

        // SAFETY: fork() in a multi-threaded Rust program is delicate. The
        // child path below calls only async-signal-safe libc wrappers
        // (ptrace, personality, dup2, execve) and never returns to Rust
        // runtime code, so it is safe here.
        match unsafe { fork() }.map_err(StaticInjectError::Fork)? {
            ForkResult::Child => {
                // --- child ---
                // 1. Become traceable. Without this the post-exec SIGTRAP
                //    never fires and the parent would wedge in waitpid.
                if ptrace::traceme().is_err() {
                    unsafe { libc::_exit(127) };
                }
                // 2. Disable ASLR for deterministic injection (best-effort).
                let _ = personality::set(Persona::ADDR_NO_RANDOMIZE);
                // 3. Optionally redirect stderr so the parent can capture the
                //    blob's write(2, ...) marker.
                if let Some(fd) = stderr_fd {
                    if unsafe { libc::dup2(fd, 2) } < 0 {
                        unsafe { libc::_exit(127) };
                    }
                }
                // 4. execve — kernel raises SIGTRAP just before _start.
                let _ = execve(&c_target, argv, envp);
                // execve only returns on failure.
                unsafe { libc::_exit(127) };
            }
            ForkResult::Parent { child } => {
                // --- parent / tracer ---
                let first = wait_for_stop(child)?;
                if first != Signal::SIGTRAP {
                    let _ = ptrace::detach(child, None);
                    return Err(StaticInjectError::ExecStopMissing(format!(
                        "first stop was {first:?}, expected SIGTRAP (execve may have failed)"
                    )));
                }

                let orig_regs =
                    ptrace::getregs(child).map_err(|e| classify_ptrace("GETREGS", e))?;

                let mem = open_proc_mem(child)?;

                Ok(TraceeSession {
                    pid: child,
                    orig_regs,
                    mem,
                    detached: false,
                })
            }
        }
    }

    /// **SBI-H4b — adopt a tracee already stopped at a `PTRACE_EVENT_EXEC`.**
    ///
    /// Unlike [`Self::spawn_suspended`] (which forks + `execve`s + waits for the
    /// FIRST post-exec `SIGTRAP`), this constructs a session over a pid the
    /// caller has *already* traced through an exec chain (e.g. grok's
    /// `bin/grok → bwrap … → grok-launcher → libexec/grok/grok`) and left stopped
    /// at the `PTRACE_EVENT_EXEC` of the terminal LD_PRELOAD-immune binary. The
    /// tracee's CURRENT registers ARE the terminal image's entry-point registers
    /// (RIP at `_start`, no user code run yet), so they are captured verbatim as
    /// `orig_regs` — exactly the invariant `inject_runtime` / `detach` rely on.
    ///
    /// The caller must have already set ptrace options and be the tracer; this
    /// only snapshots regs and opens `/proc/<pid>/mem`. `detached` starts `false`
    /// so — exactly like [`Self::spawn_suspended`] — this session OWNS the tracee
    /// and its `Drop` kills the stopped tracee if it is dropped before a
    /// successful [`Self::detach`] (an inject/arm error path). The follow driver
    /// hands ownership over by returning this session, so the terminal binary is
    /// never leaked stopped-and-abandoned when the hybrid falls back.
    pub fn adopt_at_exec_stop(pid: i32) -> Result<Self> {
        let child = Pid::from_raw(pid);
        let orig_regs = ptrace::getregs(child).map_err(|e| classify_ptrace("GETREGS", e))?;
        let mem = open_proc_mem(child)?;
        Ok(TraceeSession {
            pid: child,
            orig_regs,
            mem,
            detached: false,
        })
    }

    /// **Piece 2 (read half) — register save.** The registers captured at the
    /// post-exec stop (restored on detach).
    #[must_use]
    pub fn original_regs(&self) -> libc::user_regs_struct {
        self.orig_regs
    }

    /// **Piece 2 — GETREGS.** Read the tracee's current register file.
    pub fn get_regs(&self) -> Result<libc::user_regs_struct> {
        ptrace::getregs(self.pid).map_err(|e| classify_ptrace("GETREGS", e))
    }

    /// **Piece 2 — SETREGS.** Write the tracee's register file.
    pub fn set_regs(&self, regs: libc::user_regs_struct) -> Result<()> {
        ptrace::setregs(self.pid, regs).map_err(|e| classify_ptrace("SETREGS", e))
    }

    /// **SBI-M3 — install a persistent FS base (thread pointer) for TLS.**
    ///
    /// `SETREGS` writes `fs_base`, and every helper here (`inject_syscall`,
    /// `run_blob_with_trap`, `detach`) restores the *saved entry* registers
    /// afterwards. A one-off `arch_prctl(ARCH_SET_FS)` would therefore be
    /// clobbered by the very next restore. To make the thread pointer stick
    /// for the DT_INIT_ARRAY ctors and beyond, we fold it into the saved entry
    /// registers so every restore (and the final detach) carries it, then push
    /// it to the tracee immediately. This is the register-level twin of
    /// `arch_prctl(ARCH_SET_FS, tp)`.
    pub fn set_persistent_fs_base(&mut self, tp: u64) -> Result<()> {
        self.orig_regs.fs_base = tp;
        let mut cur = self.get_regs()?;
        cur.fs_base = tp;
        self.set_regs(cur)
    }

    /// **Piece 3 (word) — PEEKTEXT.** Read one 8-byte word at `addr`.
    ///
    /// `ptrace(PEEK...)` returns `-1` as a *valid* word, so nix clears errno
    /// internally and reports the failure via `Err`.
    pub fn peek_word(&self, addr: u64) -> Result<u64> {
        ptrace::read(self.pid, addr as ptrace::AddressType)
            .map(|v| v as u64)
            .map_err(|e| classify_ptrace("PEEKTEXT", e))
    }

    /// **Piece 3 (word) — POKETEXT.** Write one 8-byte word at `addr`.
    ///
    /// Note: writing arbitrary words into another process's text is a
    /// deliberate poke; the caller must ensure `addr` is a valid,
    /// writable-by-ptrace location (any mapped page is, via COW) and that
    /// clobbering it is intended (we only ever patch-then-restore).
    pub fn poke_word(&self, addr: u64, word: u64) -> Result<()> {
        ptrace::write(self.pid, addr as ptrace::AddressType, word as libc::c_long)
            .map_err(|e| classify_ptrace("POKETEXT", e))
    }

    /// **Piece 3 (bulk) — read child memory** via positioned `pread` on
    /// `/proc/<pid>/mem`. Returns the bytes actually read.
    pub fn read_mem(&self, addr: u64, buf: &mut [u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = unsafe {
            libc::pread(
                self.mem.as_raw_fd(),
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

    /// **Piece 3 (bulk) — write child memory** via positioned `pwrite` on
    /// `/proc/<pid>/mem`. Returns the bytes actually written. This is where a
    /// hostile host with restrictive `ptrace_scope` typically denies us with
    /// EPERM/EACCES — surfaced as the loud permission-denied variant.
    pub fn write_mem(&self, addr: u64, buf: &[u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = unsafe {
            libc::pwrite(
                self.mem.as_raw_fd(),
                buf.as_ptr().cast(),
                buf.len(),
                addr as libc::off_t,
            )
        };
        if n < 0 {
            return Err(proc_mem_error("pwrite", "writing child memory"));
        }
        Ok(n as usize)
    }

    /// Write the whole buffer, erroring on a short write.
    pub fn write_mem_all(&self, addr: u64, buf: &[u8]) -> Result<()> {
        let n = self.write_mem(addr, buf)?;
        if n != buf.len() {
            return Err(StaticInjectError::ProcMem {
                op: "pwrite",
                detail: format!("short write: {n} of {}", buf.len()),
            });
        }
        Ok(())
    }

    /// **Piece 4 — syscall injection.**
    ///
    /// Runs an arbitrary syscall in the stopped child by:
    /// 1. GETREGS to save the current regs (incl. RIP).
    /// 2. PEEKTEXT the 8 bytes at RIP, remember them.
    /// 3. POKETEXT a `syscall` (`0f 05`) into the low 16 bits at RIP.
    /// 4. SETREGS with `nr` in rax/orig_rax and args in rdi,rsi,rdx,r10,r8,r9.
    /// 5. SINGLESTEP → wait → GETREGS to read rax.
    /// 6. Restore the original text word and registers.
    ///
    /// The syscall executes at the target's own `.text` RIP (the entry
    /// point), so we do not need any pre-existing `0f 05` in the image.
    pub fn inject_syscall(&self, nr: u64, args: [u64; 6]) -> Result<SyscallInjectOutcome> {
        let orig_regs = self.get_regs()?;
        let rip = orig_regs.rip;

        let orig_word = self.peek_word(rip)?;
        let patched = (orig_word & !0xFFFF_u64) | u64::from(SYSCALL_OPCODE_LE);

        // Helper to restore on any mid-sequence failure.
        let restore = |sess: &Self| {
            let _ = sess.poke_word(rip, orig_word);
            let _ = sess.set_regs(orig_regs);
        };

        // No restore needed yet: if this first poke fails nothing was patched.
        self.poke_word(rip, patched)?;

        let mut inj = orig_regs;
        inj.rax = nr;
        inj.orig_rax = nr;
        inj.rdi = args[0];
        inj.rsi = args[1];
        inj.rdx = args[2];
        inj.r10 = args[3];
        inj.r8 = args[4];
        inj.r9 = args[5];

        if let Err(e) = self.set_regs(inj) {
            restore(self);
            return Err(e);
        }

        if let Err(e) = ptrace::step(self.pid, None).map_err(|e| classify_ptrace("SINGLESTEP", e)) {
            restore(self);
            return Err(e);
        }

        let sig = match wait_for_stop(self.pid) {
            Ok(s) => s,
            Err(e) => {
                restore(self);
                return Err(e);
            }
        };
        if sig != Signal::SIGTRAP {
            restore(self);
            return Err(StaticInjectError::UnexpectedStop {
                context: "single-stepping injected syscall".into(),
                detail: format!("stopped for {sig:?}, expected SIGTRAP"),
            });
        }

        let post = match self.get_regs() {
            Ok(r) => r,
            Err(e) => {
                restore(self);
                return Err(e);
            }
        };
        let retval = post.rax as i64;

        // Restore original text word and registers.
        self.poke_word(rip, orig_word)?;
        self.set_regs(orig_regs)?;

        Ok(SyscallInjectOutcome { retval })
    }

    /// Convenience wrapper around [`Self::inject_syscall`] that treats a
    /// return value in the `-1..=-4095` errno band as an error.
    pub fn inject_syscall_checked(&self, nr: u64, args: [u64; 6]) -> Result<u64> {
        let out = self.inject_syscall(nr, args)?;
        if out.retval < 0 && out.retval >= -4095 {
            let errno = (-out.retval) as i32;
            return Err(StaticInjectError::InjectedSyscall {
                nr,
                errno,
                detail: Errno::from_raw(errno).desc().to_string(),
            });
        }
        Ok(out.retval as u64)
    }

    /// **Piece 4 (helper) — mmap a scratch page in the child.** Injects
    /// `mmap(NULL, len, prot, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0)` and returns
    /// the mapped address. `len` is rounded up to a page by the kernel.
    pub fn mmap_scratch(&self, len: u64, prot: u64) -> Result<u64> {
        let (nr, args) = crate::mmap_anon_args(len, prot);
        self.inject_syscall_checked(nr, args)
    }

    /// **Piece 5 — run a function/blob at a chosen address via an INT3
    /// landing trap.**
    ///
    /// Writes `blob` into the child at `blob_addr` (caller supplies the page,
    /// typically from [`Self::mmap_scratch`]), plants an `INT3` (`0xCC`) at
    /// `trap_addr`, pushes `trap_addr` as the return address on the child's
    /// stack, sets `RIP = blob_addr`, `PTRACE_CONT`s, and waits for the
    /// `SIGTRAP` that fires when the blob `ret`s into the trap byte. The
    /// original registers are restored afterwards so a later detach resumes
    /// the child cleanly.
    ///
    /// `trap_addr` must be an executable, mapped address distinct from the
    /// blob body (commonly `blob_addr + blob.len()` rounded up, still inside
    /// the mmap'd RWX region).
    pub fn run_blob_with_trap(
        &self,
        blob_addr: u64,
        blob: &[u8],
        trap_addr: u64,
    ) -> Result<RunBlobOutcome> {
        // 1. Write the blob.
        self.write_mem_all(blob_addr, blob)?;

        // 2. Plant the INT3 trap byte.
        self.write_mem_all(trap_addr, &[crate::INT3_OPCODE])?;

        // 3. Push trap_addr as the return address at (orig_rsp - 8), 16-byte
        //    ABI alignment preserved (kernel gives _start a 16-aligned RSP, so
        //    rsp-8 % 16 == 8 == post-`call` alignment the blob's prologue
        //    expects).
        let orig_rsp = self.orig_regs.rsp;
        let ret_slot = orig_rsp - 8;
        self.write_mem_all(ret_slot, &trap_addr.to_le_bytes())?;

        // 4. Set RIP=blob, RSP=ret_slot, clear DF (SysV ABI entry requires
        //    DF=0), PTRACE_CONT.
        let mut regs = self.orig_regs;
        regs.rip = blob_addr;
        regs.rsp = ret_slot;
        regs.eflags &= !0x400_u64; // clear direction flag (bit 10)
        self.set_regs(regs)?;

        ptrace::cont(self.pid, None).map_err(|e| classify_ptrace("CONT", e))?;

        let sig = wait_for_stop(self.pid)?;
        if sig != Signal::SIGTRAP {
            // Read RIP so the caller can localise a crash (e.g. SIGSEGV).
            let crash_rip = self.get_regs().map(|r| r.rip).unwrap_or(0);
            // Restore before erroring so a subsequent detach is still clean.
            let _ = self.set_regs(self.orig_regs);
            return Err(StaticInjectError::UnexpectedStop {
                context: "running injected blob".into(),
                detail: format!(
                    "stopped for {sig:?} (crash RIP=0x{crash_rip:x}, blob=0x{blob_addr:x}, \
                     trap=0x{trap_addr:x}), expected INT3 SIGTRAP"
                ),
            });
        }

        let post = self.get_regs()?;
        // After an INT3 fault, RIP points one byte past the 0xCC.
        if post.rip != trap_addr + 1 {
            let _ = self.set_regs(self.orig_regs);
            return Err(StaticInjectError::UnexpectedStop {
                context: "running injected blob".into(),
                detail: format!(
                    "blob did not return to INT3 trap (RIP=0x{:x}, expected 0x{:x})",
                    post.rip,
                    trap_addr + 1
                ),
            });
        }
        let rax = post.rax;

        // 5. Restore the entry-point registers so detach resumes _start.
        self.set_regs(self.orig_regs)?;

        Ok(RunBlobOutcome { rax })
    }

    /// **SBI-H1 — call an already-loaded function with one argument via an INT3
    /// landing trap.**
    ///
    /// Like [`Self::run_blob_with_trap`] but instead of writing a blob it sets
    /// `RIP = fn_addr` (a symbol already resident in the tracee, e.g. the
    /// injected H1 installer) and `RDI = arg0` (SysV first integer arg), plants
    /// the INT3 return trap, and reads `RAX` (the function's return value) after
    /// the callee `ret`s. Registers are restored afterward so a later detach
    /// resumes the child cleanly.
    ///
    /// `trap_addr` must be an executable, mapped address (commonly a dedicated
    /// scratch page).
    pub fn call_fn_with_trap(&self, fn_addr: u64, arg0: u64, trap_addr: u64) -> Result<u64> {
        // Plant the INT3 return trap.
        self.write_mem_all(trap_addr, &[crate::INT3_OPCODE])?;

        // Push trap_addr as the return address at (orig_rsp - 8), preserving the
        // post-`call` 16-byte ABI alignment the callee prologue expects.
        let orig_rsp = self.orig_regs.rsp;
        let ret_slot = orig_rsp - 8;
        self.write_mem_all(ret_slot, &trap_addr.to_le_bytes())?;

        let mut regs = self.orig_regs;
        regs.rip = fn_addr;
        regs.rdi = arg0;
        regs.rsp = ret_slot;
        regs.eflags &= !0x400_u64; // clear direction flag (bit 10)
        self.set_regs(regs)?;

        ptrace::cont(self.pid, None).map_err(|e| classify_ptrace("CONT", e))?;

        let sig = wait_for_stop(self.pid)?;
        if sig != Signal::SIGTRAP {
            let crash_rip = self.get_regs().map(|r| r.rip).unwrap_or(0);
            let _ = self.set_regs(self.orig_regs);
            return Err(StaticInjectError::UnexpectedStop {
                context: "running injected function".into(),
                detail: format!(
                    "stopped for {sig:?} (crash RIP=0x{crash_rip:x}, fn=0x{fn_addr:x}, \
                     trap=0x{trap_addr:x}), expected INT3 SIGTRAP"
                ),
            });
        }

        let post = self.get_regs()?;
        if post.rip != trap_addr + 1 {
            let _ = self.set_regs(self.orig_regs);
            return Err(StaticInjectError::UnexpectedStop {
                context: "running injected function".into(),
                detail: format!(
                    "function did not return to INT3 trap (RIP=0x{:x}, expected 0x{:x})",
                    post.rip,
                    trap_addr + 1
                ),
            });
        }
        let rax = post.rax;
        self.set_regs(self.orig_regs)?;
        Ok(rax)
    }

    /// **Piece 6 — detach.** Restores the entry-point registers (belt and
    /// braces; blob-run already restores) and `PTRACE_DETACH`s so the child
    /// resumes at its real entry point and runs normally.
    pub fn detach(mut self) -> Result<()> {
        self.set_regs(self.orig_regs)?;
        ptrace::detach(self.pid, None).map_err(|e| classify_ptrace("DETACH", e))?;
        self.detached = true;
        Ok(())
    }

    /// Transfer teardown responsibility to another owner without detaching.
    ///
    /// The tracee remains stopped and traced. This is crate-private because a
    /// caller must immediately assume responsibility for killing and reaping
    /// it on every failure path.
    pub(crate) fn relinquish_teardown_ownership(&mut self) {
        self.detached = true;
    }

    /// Reap the child after detach and return its exit code. Convenience for
    /// tests that want to assert the child exited 0.
    pub fn wait_child_exit(pid: i32) -> Result<i32> {
        let p = Pid::from_raw(pid);
        match waitpid(p, None) {
            Ok(WaitStatus::Exited(_, code)) => Ok(code),
            Ok(WaitStatus::Signaled(_, sig, _)) => Err(StaticInjectError::ChildAbnormalExit(
                format!("killed by {sig:?}"),
            )),
            Ok(other) => Err(StaticInjectError::ChildAbnormalExit(format!(
                "unexpected wait status {other:?}"
            ))),
            Err(e) => Err(StaticInjectError::ChildAbnormalExit(format!(
                "waitpid failed: {e}"
            ))),
        }
    }
}

impl Drop for TraceeSession {
    fn drop(&mut self) {
        // If the session was never detached (e.g. an error path dropped it),
        // kill the stopped tracee so we do not leak a permanently-stopped
        // child. A stopped, un-detached tracee would otherwise linger.
        if !self.detached {
            let _ = ptrace::kill(self.pid);
            let _ = waitpid(self.pid, None);
        }
    }
}

/// waitpid + classify. Returns the stop signal on WIFSTOPPED, else a loud
/// error describing why the child is not stopped.
fn wait_for_stop(pid: Pid) -> Result<Signal> {
    match waitpid(pid, None) {
        Ok(WaitStatus::Stopped(_, sig)) => Ok(sig),
        Ok(WaitStatus::Exited(_, code)) => Err(StaticInjectError::ExecStopMissing(format!(
            "child exited prematurely with code {code}"
        ))),
        Ok(WaitStatus::Signaled(_, sig, _)) => Err(StaticInjectError::ExecStopMissing(format!(
            "child killed by {sig:?}"
        ))),
        Ok(other) => Err(StaticInjectError::ExecStopMissing(format!(
            "child not stopped (status {other:?})"
        ))),
        Err(Errno::EPERM) | Err(Errno::EACCES) => Err(StaticInjectError::PermissionDenied {
            context: "waitpid on tracee".into(),
            errno: Errno::last() as i32,
            detail: "ptrace wait denied".into(),
        }),
        Err(e) => Err(StaticInjectError::Ptrace {
            op: "waitpid",
            source: e,
        }),
    }
}

/// Open `/proc/<pid>/mem` O_RDWR, classifying EPERM/EACCES as the loud
/// permission-denied variant (this is a common denial point under yama).
fn open_proc_mem(pid: Pid) -> Result<OwnedFd> {
    use std::os::fd::FromRawFd;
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
    // SAFETY: fd is a freshly-opened, owned file descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Build a proc-mem error from the current errno, classifying permission
/// denials loudly.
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
