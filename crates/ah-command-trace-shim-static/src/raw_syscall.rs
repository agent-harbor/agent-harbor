// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linux raw-syscall layer (x86_64 + aarch64).
//!
//! These stubs issue the syscall-trap instruction directly via
//! `core::arch::asm!` and therefore have ZERO dependency on libc. They are the
//! foundation the injected static shim uses for every side effect: it cannot
//! call into the target's libc (there may not be one — static-pie / Go), so
//! every I/O primitive bottoms out here.
//!
//! ## ABI — x86_64 (System V AMD64 syscall convention)
//!
//! - Syscall number in `rax`.
//! - Arguments in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`
//!   (note: `r10`, NOT `rcx`, for the 4th arg — the kernel clobbers `rcx`).
//! - Return value in `rax`.
//! - Trap instruction `syscall`.
//! - The kernel clobbers `rcx` (return address) and `r11` (saved rflags), and
//!   may write memory, so those are declared clobbered.
//!
//! ## ABI — aarch64 (Linux AArch64 syscall convention)
//!
//! - Syscall number in `x8`.
//! - Arguments in `x0`, `x1`, `x2`, `x3`, `x4`, `x5`.
//! - Return value in `x0`.
//! - Trap instruction `svc #0`.
//! - `svc #0` clobbers no general-purpose register other than the `x0` return
//!   (unlike x86_64's `rcx`/`r11`); memory is clobbered (the asm! default) so
//!   no extra clobbers are declared.
//!
//! Mirrors `stackable_linux_raw_syscall6` from the Nim reference port
//! (`nim-stackable-hooks/.../linux_raw_syscalls.nim`).
//!
//! NOTE (follow-up): this layer is the natural thing to promote into
//! `crates/stackable-hooks` once a second consumer appears, but that crate
//! currently pulls in `libc`/`ctor` and is not `no_std`, so hoisting it now
//! would contaminate the zero-dependency build. Kept local for SBI-M1.

#![allow(dead_code)]

use core::arch::asm;

/// x86_64 Linux syscall numbers used by the M1 substrate.
#[cfg(target_arch = "x86_64")]
pub mod nr {
    pub const READ: usize = 0;
    pub const WRITE: usize = 1;
    pub const OPEN: usize = 2;
    pub const CLOSE: usize = 3;
    pub const MMAP: usize = 9;
    pub const MUNMAP: usize = 11;
    pub const GETPID: usize = 39;
    pub const EXIT: usize = 60;
    pub const FUTEX: usize = 202;
    pub const OPENAT: usize = 257;
    pub const EXIT_GROUP: usize = 231;
}

/// aarch64 Linux syscall numbers used by the M1 substrate.
///
/// Values verified against `<asm/unistd.h>` on aarch64-linux-gnu. Note that
/// aarch64 has no `__NR_open` (only `openat`), so no `OPEN` constant exists.
#[cfg(target_arch = "aarch64")]
pub mod nr {
    pub const READ: usize = 63;
    pub const WRITE: usize = 64;
    pub const CLOSE: usize = 57;
    pub const MMAP: usize = 222;
    pub const MUNMAP: usize = 215;
    pub const GETPID: usize = 172;
    pub const EXIT: usize = 93;
    pub const FUTEX: usize = 98;
    pub const OPENAT: usize = 56;
    pub const EXIT_GROUP: usize = 94;
}

/// `openat` special dirfd meaning "resolve relative to CWD".
pub const AT_FDCWD: isize = -100;

// Open flags (x86_64 Linux values).
pub const O_RDONLY: usize = 0o0;
pub const O_WRONLY: usize = 0o1;
pub const O_CREAT: usize = 0o100;
pub const O_TRUNC: usize = 0o1000;
pub const O_APPEND: usize = 0o2000;

// mmap flags/prot (x86_64 Linux values).
pub const PROT_READ: usize = 0x1;
pub const PROT_WRITE: usize = 0x2;
pub const MAP_PRIVATE: usize = 0x02;
pub const MAP_ANONYMOUS: usize = 0x20;
pub const MAP_FAILED: isize = -1;

// futex ops.
pub const FUTEX_WAIT: usize = 0;
pub const FUTEX_WAKE: usize = 1;
pub const FUTEX_PRIVATE_FLAG: usize = 128;

#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn raw_syscall0(n: usize) -> isize {
    let ret: isize;
    asm!(
        "syscall",
        inlateout("rax") n => ret,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack),
    );
    ret
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn raw_syscall1(n: usize, a1: usize) -> isize {
    let ret: isize;
    asm!(
        "syscall",
        inlateout("rax") n => ret,
        in("rdi") a1,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack),
    );
    ret
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn raw_syscall2(n: usize, a1: usize, a2: usize) -> isize {
    let ret: isize;
    asm!(
        "syscall",
        inlateout("rax") n => ret,
        in("rdi") a1,
        in("rsi") a2,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack),
    );
    ret
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn raw_syscall3(n: usize, a1: usize, a2: usize, a3: usize) -> isize {
    let ret: isize;
    asm!(
        "syscall",
        inlateout("rax") n => ret,
        in("rdi") a1,
        in("rsi") a2,
        in("rdx") a3,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack),
    );
    ret
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn raw_syscall4(n: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> isize {
    let ret: isize;
    // The 4th syscall arg lives in r10, not rcx.
    asm!(
        "syscall",
        inlateout("rax") n => ret,
        in("rdi") a1,
        in("rsi") a2,
        in("rdx") a3,
        in("r10") a4,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack),
    );
    ret
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn raw_syscall5(
    n: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> isize {
    let ret: isize;
    asm!(
        "syscall",
        inlateout("rax") n => ret,
        in("rdi") a1,
        in("rsi") a2,
        in("rdx") a3,
        in("r10") a4,
        in("r8") a5,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack),
    );
    ret
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn raw_syscall6(
    n: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
) -> isize {
    let ret: isize;
    asm!(
        "syscall",
        inlateout("rax") n => ret,
        in("rdi") a1,
        in("rsi") a2,
        in("rdx") a3,
        in("r10") a4,
        in("r8") a5,
        in("r9") a6,
        lateout("rcx") _,
        lateout("r11") _,
        options(nostack),
    );
    ret
}

// --- aarch64 raw-syscall stubs ---
//
// nr in x8, args in x0..x5, return in x0, trap `svc #0`. `svc #0` clobbers no
// GPR other than the x0 return, so (unlike x86_64) no scratch registers are
// declared clobbered. Memory is clobbered by the asm! default.

#[cfg(target_arch = "aarch64")]
#[inline]
pub unsafe fn raw_syscall0(n: usize) -> isize {
    let ret: isize;
    asm!(
        "svc #0",
        in("x8") n,
        lateout("x0") ret,
        options(nostack),
    );
    ret
}

#[cfg(target_arch = "aarch64")]
#[inline]
pub unsafe fn raw_syscall1(n: usize, a1: usize) -> isize {
    let ret: isize;
    asm!(
        "svc #0",
        in("x8") n,
        inlateout("x0") a1 => ret,
        options(nostack),
    );
    ret
}

#[cfg(target_arch = "aarch64")]
#[inline]
pub unsafe fn raw_syscall2(n: usize, a1: usize, a2: usize) -> isize {
    let ret: isize;
    asm!(
        "svc #0",
        in("x8") n,
        inlateout("x0") a1 => ret,
        in("x1") a2,
        options(nostack),
    );
    ret
}

#[cfg(target_arch = "aarch64")]
#[inline]
pub unsafe fn raw_syscall3(n: usize, a1: usize, a2: usize, a3: usize) -> isize {
    let ret: isize;
    asm!(
        "svc #0",
        in("x8") n,
        inlateout("x0") a1 => ret,
        in("x1") a2,
        in("x2") a3,
        options(nostack),
    );
    ret
}

#[cfg(target_arch = "aarch64")]
#[inline]
pub unsafe fn raw_syscall4(n: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> isize {
    let ret: isize;
    asm!(
        "svc #0",
        in("x8") n,
        inlateout("x0") a1 => ret,
        in("x1") a2,
        in("x2") a3,
        in("x3") a4,
        options(nostack),
    );
    ret
}

#[cfg(target_arch = "aarch64")]
#[inline]
pub unsafe fn raw_syscall5(
    n: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
) -> isize {
    let ret: isize;
    asm!(
        "svc #0",
        in("x8") n,
        inlateout("x0") a1 => ret,
        in("x1") a2,
        in("x2") a3,
        in("x3") a4,
        in("x4") a5,
        options(nostack),
    );
    ret
}

#[cfg(target_arch = "aarch64")]
#[inline]
pub unsafe fn raw_syscall6(
    n: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
) -> isize {
    let ret: isize;
    asm!(
        "svc #0",
        in("x8") n,
        inlateout("x0") a1 => ret,
        in("x1") a2,
        in("x2") a3,
        in("x3") a4,
        in("x4") a5,
        in("x5") a6,
        options(nostack),
    );
    ret
}

// --- Thin typed wrappers over the raw layer (still libc-free) ---

#[inline]
pub unsafe fn sys_write(fd: i32, buf: *const u8, len: usize) -> isize {
    raw_syscall3(nr::WRITE, fd as usize, buf as usize, len)
}

#[inline]
pub unsafe fn sys_read(fd: i32, buf: *mut u8, len: usize) -> isize {
    raw_syscall3(nr::READ, fd as usize, buf as usize, len)
}

#[inline]
pub unsafe fn sys_openat(dirfd: isize, path: *const u8, flags: usize, mode: usize) -> isize {
    raw_syscall4(nr::OPENAT, dirfd as usize, path as usize, flags, mode)
}

#[inline]
pub unsafe fn sys_close(fd: i32) -> isize {
    raw_syscall1(nr::CLOSE, fd as usize)
}

#[inline]
pub unsafe fn sys_mmap(
    addr: usize,
    len: usize,
    prot: usize,
    flags: usize,
    fd: isize,
    off: usize,
) -> isize {
    raw_syscall6(nr::MMAP, addr, len, prot, flags, fd as usize, off)
}

#[inline]
pub unsafe fn sys_munmap(addr: usize, len: usize) -> isize {
    raw_syscall2(nr::MUNMAP, addr, len)
}

#[inline]
pub unsafe fn sys_futex(uaddr: *const u32, op: usize, val: u32) -> isize {
    raw_syscall6(nr::FUTEX, uaddr as usize, op, val as usize, 0, 0, 0)
}

#[inline]
pub unsafe fn sys_getpid() -> isize {
    raw_syscall0(nr::GETPID)
}

/// Terminate the whole process without unwinding (used by the panic handler).
#[inline]
pub unsafe fn sys_exit_group(code: i32) -> ! {
    raw_syscall1(nr::EXIT_GROUP, code as usize);
    // Should never return; loop as a safety net for the `!` contract.
    loop {
        raw_syscall1(nr::EXIT, code as usize);
    }
}
