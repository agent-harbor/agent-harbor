// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:ignore aarch svc brk blr eret adr adrp cbz cbnz tbz tbnz movz tpidr
// cspell:ignore getregset setregset regset iovec prstatus pstate poketext peektext
// cspell:ignore munmap mprotect execve waitpid errno aapcs traceme

//! aarch64-linux ptrace suspended-start driver.
//!
//! This is the aarch64 sibling of [`crate::driver`] (the x86_64 port of
//! codetracer's MCR `static_inject/ptrace_driver.nim`). It exposes the SAME
//! public API — [`TraceeSession`] with `spawn_suspended`, `get_regs`/`set_regs`,
//! `peek_word`/`poke_word`, `read_mem`/`write_mem`, `inject_syscall`,
//! `mmap_scratch`, `run_blob_with_trap`, `call_fn_with_trap`, `detach` — but
//! adapts every register / trap detail to the A64 ABI:
//!
//! * **Registers** go through `PTRACE_GETREGSET`/`PTRACE_SETREGSET` with the
//!   `NT_PRSTATUS` regset (nix's `getregs`/`setregs` are x86-only). The aarch64
//!   `user_regs_struct` is `{ regs: [u64;31], sp, pc, pstate }`.
//! * **Syscall ABI**: nr in `x8` (`regs[8]`), args in `x0..x5` (`regs[0..6]`),
//!   return in `x0` (`regs[0]`). The syscall instruction is `svc #0`
//!   (`0xD4000001`).
//! * **Breakpoint trap**: `brk #0` (`0xD4200000`, bytes `00 00 20 d4`). Unlike
//!   x86 `INT3`, `brk` leaves `pc` pointing AT the trap instruction, so the
//!   landing check is `pc == trap_addr` (not `+ 1`).
//! * **Return address**: A64 has no pushed return address — a `ret` branches to
//!   the link register `x30` (`regs[30]`). So `run_blob_with_trap` /
//!   `call_fn_with_trap` set `regs[30] = trap_addr` instead of pushing onto the
//!   stack.
//! * **TLS**: the thread pointer is `tpidr_el0` (not in `user_regs_struct`),
//!   set via the `NT_ARM_TLS` regset.
//!
//! nix is still used for `traceme`, `cont`, `step`, `detach`, `kill`, word-level
//! `read`/`write` (PEEK/POKE) and `waitpid` — those requests are arch-agnostic.

use std::ffi::{CString, c_void};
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

/// aarch64 `svc #0` instruction word (little-endian bytes `01 00 00 d4`).
const SVC0_WORD: u32 = 0xD400_0001;

/// aarch64 `brk #0` instruction word (little-endian bytes `00 00 20 d4`).
const BRK0_WORD: u32 = 0xD420_0000;

/// `NT_ARM_TLS` regset selector (not exposed by libc 0.2). Reads/writes the
/// single `u64` `tpidr_el0` thread pointer via `PTRACE_GET/SETREGSET`.
const NT_ARM_TLS: i32 = 0x401;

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
    /// The raw `x0` value the syscall returned (may be a negative errno in the
    /// `-1..=-4095` band, encoded as a large `u64`).
    pub retval: i64,
}

/// The outcome of running an injected blob under the `brk #0` landing trap.
#[derive(Debug, Clone, Copy)]
pub struct RunBlobOutcome {
    /// `x0` at the moment the blob returned into the `brk` trap. Lets a blob
    /// communicate a small result back to the driver. (Named `rax` for API
    /// parity with the x86_64 driver; on aarch64 it holds `x0`.)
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
    /// A persistent `tpidr_el0` thread pointer installed via
    /// [`Self::set_persistent_fs_base`]. Unlike x86_64's `fs_base` this is NOT
    /// part of `user_regs_struct`, so a `SETREGSET(NT_PRSTATUS)` restore never
    /// clobbers it; we still re-apply it on detach for belt-and-braces.
    persistent_tp: Option<u64>,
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

                let orig_regs = getregset(child)?;

                let mem = open_proc_mem(child)?;

                Ok(TraceeSession {
                    pid: child,
                    orig_regs,
                    persistent_tp: None,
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
    /// caller has *already* traced through an exec chain and left stopped at the
    /// `PTRACE_EVENT_EXEC` of the terminal LD_PRELOAD-immune binary. The tracee's
    /// CURRENT registers ARE the terminal image's entry-point registers (pc at
    /// `_start`, no user code run yet), so they are captured verbatim.
    pub fn adopt_at_exec_stop(pid: i32) -> Result<Self> {
        let child = Pid::from_raw(pid);
        let orig_regs = getregset(child)?;
        let mem = open_proc_mem(child)?;
        Ok(TraceeSession {
            pid: child,
            orig_regs,
            persistent_tp: None,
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

    /// **Piece 2 — GETREGSET.** Read the tracee's current register file via
    /// `PTRACE_GETREGSET`/`NT_PRSTATUS`.
    pub fn get_regs(&self) -> Result<libc::user_regs_struct> {
        getregset(self.pid)
    }

    /// **Piece 2 — SETREGSET.** Write the tracee's register file via
    /// `PTRACE_SETREGSET`/`NT_PRSTATUS`.
    pub fn set_regs(&self, regs: libc::user_regs_struct) -> Result<()> {
        setregset(self.pid, &regs)
    }

    /// **SBI-M3 — install a persistent thread pointer (`tpidr_el0`) for TLS.**
    ///
    /// The aarch64 analogue of x86_64's `set_persistent_fs_base`. The thread
    /// pointer lives in `tpidr_el0`, NOT in `user_regs_struct`, so it is set via
    /// the `NT_ARM_TLS` regset. Because a `SETREGSET(NT_PRSTATUS)` restore never
    /// touches `tpidr_el0`, a single write here already survives every
    /// register-restore in `inject_syscall` / `run_blob_with_trap` / `detach`;
    /// we still remember it and re-apply on detach for belt-and-braces.
    pub fn set_persistent_fs_base(&mut self, tp: u64) -> Result<()> {
        self.persistent_tp = Some(tp);
        set_tls_base(self.pid, tp)
    }

    /// **Piece 3 (word) — PEEKTEXT.** Read one 8-byte word at `addr`.
    pub fn peek_word(&self, addr: u64) -> Result<u64> {
        ptrace::read(self.pid, addr as ptrace::AddressType)
            .map(|v| v as u64)
            .map_err(|e| classify_ptrace("PEEKTEXT", e))
    }

    /// **Piece 3 (word) — POKETEXT.** Write one 8-byte word at `addr`.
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
    /// `/proc/<pid>/mem`. Returns the bytes actually written.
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
    /// 1. GETREGSET to save the current regs (incl. `pc`).
    /// 2. PEEKTEXT the 8 bytes at `pc`, remember them.
    /// 3. POKETEXT an `svc #0` (`0xD4000001`) into the low 32 bits at `pc`.
    /// 4. SETREGSET with `nr` in `x8` and args in `x0..x5`.
    /// 5. SINGLESTEP → wait → GETREGSET to read `x0`.
    /// 6. Restore the original text word and registers.
    pub fn inject_syscall(&self, nr: u64, args: [u64; 6]) -> Result<SyscallInjectOutcome> {
        let orig_regs = self.get_regs()?;
        let pc = orig_regs.pc;

        let orig_word = self.peek_word(pc)?;
        let patched = (orig_word & !0xFFFF_FFFF_u64) | u64::from(SVC0_WORD);

        // Helper to restore on any mid-sequence failure.
        let restore = |sess: &Self| {
            let _ = sess.poke_word(pc, orig_word);
            let _ = sess.set_regs(orig_regs);
        };

        // No restore needed yet: if this first poke fails nothing was patched.
        self.poke_word(pc, patched)?;

        let mut inj = orig_regs;
        inj.regs[8] = nr; // x8 = syscall number
        inj.regs[0] = args[0];
        inj.regs[1] = args[1];
        inj.regs[2] = args[2];
        inj.regs[3] = args[3];
        inj.regs[4] = args[4];
        inj.regs[5] = args[5];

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
        let retval = post.regs[0] as i64;

        // Restore original text word and registers.
        self.poke_word(pc, orig_word)?;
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

    /// **Piece 5 — run a function/blob at a chosen address via a `brk #0`
    /// landing trap.**
    ///
    /// Writes `blob` into the child at `blob_addr` (caller supplies the page,
    /// typically from [`Self::mmap_scratch`]), plants a `brk #0` (`0xD4200000`)
    /// at `trap_addr`, sets the link register `x30 = trap_addr` (A64 has no
    /// pushed return address — `ret` branches to `x30`), sets `pc = blob_addr`,
    /// `PTRACE_CONT`s, and waits for the `SIGTRAP` that fires when the blob
    /// `ret`s into the trap. The original registers are restored afterwards so a
    /// later detach resumes the child cleanly.
    ///
    /// `trap_addr` must be an executable, mapped address distinct from the blob
    /// body (commonly `blob_addr + blob.len()` rounded up, still inside the
    /// mmap'd RWX region).
    pub fn run_blob_with_trap(
        &self,
        blob_addr: u64,
        blob: &[u8],
        trap_addr: u64,
    ) -> Result<RunBlobOutcome> {
        // 1. Write the blob.
        self.write_mem_all(blob_addr, blob)?;

        // 2. Plant the `brk #0` trap word (4 bytes).
        self.write_mem_all(trap_addr, &BRK0_WORD.to_le_bytes())?;

        // 3. Set pc=blob, x30=trap_addr (link register — the blob returns via
        //    `ret` which branches to x30). No stack push: A64 has no pushed
        //    return address, and no direction-flag concern.
        let mut regs = self.orig_regs;
        regs.pc = blob_addr;
        regs.regs[30] = trap_addr;
        self.set_regs(regs)?;

        ptrace::cont(self.pid, None).map_err(|e| classify_ptrace("CONT", e))?;

        let sig = wait_for_stop(self.pid)?;
        if sig != Signal::SIGTRAP {
            // Read pc so the caller can localise a crash (e.g. SIGSEGV).
            let crash_pc = self.get_regs().map(|r| r.pc).unwrap_or(0);
            // Restore before erroring so a subsequent detach is still clean.
            let _ = self.set_regs(self.orig_regs);
            return Err(StaticInjectError::UnexpectedStop {
                context: "running injected blob".into(),
                detail: format!(
                    "stopped for {sig:?} (crash pc=0x{crash_pc:x}, blob=0x{blob_addr:x}, \
                     trap=0x{trap_addr:x}), expected brk SIGTRAP"
                ),
            });
        }

        let post = self.get_regs()?;
        // Unlike x86 INT3, aarch64 `brk` leaves pc pointing AT the trap word.
        if post.pc != trap_addr {
            let _ = self.set_regs(self.orig_regs);
            return Err(StaticInjectError::UnexpectedStop {
                context: "running injected blob".into(),
                detail: format!(
                    "blob did not return to brk trap (pc=0x{:x}, expected 0x{:x})",
                    post.pc, trap_addr
                ),
            });
        }
        let rax = post.regs[0];

        // 5. Restore the entry-point registers so detach resumes _start.
        self.set_regs(self.orig_regs)?;

        Ok(RunBlobOutcome { rax })
    }

    /// **SBI-H1 — call an already-loaded function with one argument via a
    /// `brk #0` landing trap.**
    ///
    /// Like [`Self::run_blob_with_trap`] but instead of writing a blob it sets
    /// `pc = fn_addr` (a symbol already resident in the tracee), `x0 = arg0`
    /// (AAPCS64 first integer arg) and `x30 = trap_addr`, plants the `brk`
    /// return trap, and reads `x0` (the function's return value) after the
    /// callee `ret`s. Registers are restored afterward so a later detach resumes
    /// the child cleanly.
    pub fn call_fn_with_trap(&self, fn_addr: u64, arg0: u64, trap_addr: u64) -> Result<u64> {
        // Plant the `brk #0` return trap word (4 bytes).
        self.write_mem_all(trap_addr, &BRK0_WORD.to_le_bytes())?;

        let mut regs = self.orig_regs;
        regs.pc = fn_addr;
        regs.regs[0] = arg0; // x0 = first argument
        regs.regs[30] = trap_addr; // x30 = link register (return trap)
        self.set_regs(regs)?;

        ptrace::cont(self.pid, None).map_err(|e| classify_ptrace("CONT", e))?;

        let sig = wait_for_stop(self.pid)?;
        if sig != Signal::SIGTRAP {
            let crash_pc = self.get_regs().map(|r| r.pc).unwrap_or(0);
            let _ = self.set_regs(self.orig_regs);
            return Err(StaticInjectError::UnexpectedStop {
                context: "running injected function".into(),
                detail: format!(
                    "stopped for {sig:?} (crash pc=0x{crash_pc:x}, fn=0x{fn_addr:x}, \
                     trap=0x{trap_addr:x}), expected brk SIGTRAP"
                ),
            });
        }

        let post = self.get_regs()?;
        if post.pc != trap_addr {
            let _ = self.set_regs(self.orig_regs);
            return Err(StaticInjectError::UnexpectedStop {
                context: "running injected function".into(),
                detail: format!(
                    "function did not return to brk trap (pc=0x{:x}, expected 0x{:x})",
                    post.pc, trap_addr
                ),
            });
        }
        let rax = post.regs[0];
        self.set_regs(self.orig_regs)?;
        Ok(rax)
    }

    /// **Piece 6 — detach.** Restores the entry-point registers (belt and
    /// braces; blob-run already restores), re-applies any persistent thread
    /// pointer, and `PTRACE_DETACH`s so the child resumes at its real entry
    /// point and runs normally.
    pub fn detach(mut self) -> Result<()> {
        self.set_regs(self.orig_regs)?;
        if let Some(tp) = self.persistent_tp {
            set_tls_base(self.pid, tp)?;
        }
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

/// `PTRACE_GETREGSET(NT_PRSTATUS)` — read the aarch64 GP register file.
fn getregset(pid: Pid) -> Result<libc::user_regs_struct> {
    let mut regs: libc::user_regs_struct = unsafe { std::mem::zeroed() };
    let mut iov = libc::iovec {
        iov_base: (&mut regs as *mut libc::user_regs_struct).cast::<c_void>(),
        iov_len: std::mem::size_of::<libc::user_regs_struct>(),
    };
    let rc = unsafe {
        libc::ptrace(
            libc::PTRACE_GETREGSET,
            pid.as_raw(),
            libc::NT_PRSTATUS as *mut c_void,
            (&mut iov as *mut libc::iovec).cast::<c_void>(),
        )
    };
    if rc < 0 {
        return Err(classify_ptrace("GETREGSET", Errno::last()));
    }
    Ok(regs)
}

/// `PTRACE_SETREGSET(NT_PRSTATUS)` — write the aarch64 GP register file.
fn setregset(pid: Pid, regs: &libc::user_regs_struct) -> Result<()> {
    let mut iov = libc::iovec {
        iov_base: (regs as *const libc::user_regs_struct as *mut libc::user_regs_struct)
            .cast::<c_void>(),
        iov_len: std::mem::size_of::<libc::user_regs_struct>(),
    };
    let rc = unsafe {
        libc::ptrace(
            libc::PTRACE_SETREGSET,
            pid.as_raw(),
            libc::NT_PRSTATUS as *mut c_void,
            (&mut iov as *mut libc::iovec).cast::<c_void>(),
        )
    };
    if rc < 0 {
        return Err(classify_ptrace("SETREGSET", Errno::last()));
    }
    Ok(())
}

/// `PTRACE_SETREGSET(NT_ARM_TLS)` — set the tracee's `tpidr_el0` thread pointer.
fn set_tls_base(pid: Pid, tp: u64) -> Result<()> {
    let mut val = tp;
    let mut iov = libc::iovec {
        iov_base: (&mut val as *mut u64).cast::<c_void>(),
        iov_len: std::mem::size_of::<u64>(),
    };
    let rc = unsafe {
        libc::ptrace(
            libc::PTRACE_SETREGSET,
            pid.as_raw(),
            NT_ARM_TLS as *mut c_void,
            (&mut iov as *mut libc::iovec).cast::<c_void>(),
        )
    };
    if rc < 0 {
        return Err(classify_ptrace("SETREGSET(NT_ARM_TLS)", Errno::last()));
    }
    Ok(())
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
