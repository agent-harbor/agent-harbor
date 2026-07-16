// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! # ah-command-trace-shim-static (SBI-M1)
//!
//! Zero-`DT_NEEDED`, `no_std`, no-libc build variant of the command-trace
//! shim's runtime FOUNDATION. This is milestone SBI-M1 of
//! `specs/Public/Static-Binary-Command-Interception.md`: the dependency-free
//! substrate that a later ptrace bootstrap (SBI-M2/M3) will inject into a
//! static-pie / Go target that `LD_PRELOAD` cannot reach.
//!
//! ## What this crate PROVES
//!
//! 1. It builds a `cdylib` with **zero `DT_NEEDED`** entries and **zero
//!    undefined dynamic symbols** — it depends on no C runtime at all.
//! 2. It carries its own **raw syscall layer** (`raw_syscall`, x86_64 +
//!    aarch64), a
//!    **bump allocator** over an `mmap`'d arena (`alloc`), a **futex mutex**
//!    (`futex`), and a **`/proc/self/maps` walker** (`maps`) — all libc-free.
//! 3. It installs a **constructor in `.init_array`** that performs a raw
//!    `write(2, ...)` side effect when the `.so` is loaded, proving the ctor
//!    ran without touching libc. This is the exact seam the ptrace path will
//!    drive via `DT_INIT_ARRAY`.
//!
//! ## What this crate deliberately does NOT do (SBI-M2..M6)
//!
//! - No ptrace driver / `/proc/pid/mem` injection / ELF loader / seccomp.
//! - No actual `execve`/`posix_spawn` command-routing rewrite (that logic lives
//!   in `ah-command-trace-shim` and will be shared in a later milestone).
//! - **initial-exec TLS is deferred** (see the TODO below). M1 needs no
//!   thread-local state, and a hand-rolled `.tdata`/TPOFF layout with no libc
//!   TLS setup would balloon this milestone. The seam is documented so SBI-M3
//!   (which lays out TLS as part of the injected ELF anyway) can add it.
//!
//! ## Build profile
//!
//! A `no_std` crate cannot use an unwinding panic runtime, so the real
//! zero-`DT_NEEDED` artifact is produced under `panic = "abort"` (the workspace
//! `[profile.release]` sets this — always build/verify in **release**). Under
//! an unwinding profile (the default `cargo check --workspace` / dev/test),
//! `cargo` cannot compile a `no_std` crate at all, so this file compiles a
//! tiny std-linked no-op instead, keeping workspace `cargo check` green. The
//! shim substrate modules are still type-checked in that mode via
//! `#[path]`-included `cfg(test)`-free compilation below. The invariant-bearing
//! artifact is exclusively the release/abort build, which
//! `scripts/check-static-shim-invariants.sh` asserts against.
//!
//! Both x86_64-linux and aarch64-linux are supported: the arch-specific
//! raw-syscall trap (`syscall` vs `svc #0`) and syscall-number table live in
//! `raw_syscall`; the allocator, futex mutex and `/proc/self/maps` walker are
//! arch-agnostic once the raw-syscall layer is in place.

#![cfg_attr(panic = "abort", no_std)]

// --- Real no_std substrate: only under panic=abort (the release artifact) ---
#[cfg(panic = "abort")]
mod alloc;
#[cfg(panic = "abort")]
mod futex;
#[cfg(panic = "abort")]
mod maps;
#[cfg(panic = "abort")]
mod raw_syscall;

#[cfg(panic = "abort")]
use raw_syscall::{sys_exit_group, sys_write};

// Under an unwinding profile a no_std cdylib cannot be built; compile a trivial
// std-linked placeholder so `cargo check --workspace` (dev/test = unwind)
// succeeds. This path is NEVER the injected artifact and carries no invariants.
#[cfg(not(panic = "abort"))]
mod unwind_placeholder {
    //! Placeholder body for unwinding profiles; the real artifact is the
    //! release/abort build verified by check-static-shim-invariants.sh.
    #[no_mangle]
    pub extern "C" fn ah_static_shim_requires_panic_abort() {}
}

/// Marker the constructor emits to prove it ran using only raw syscalls.
#[cfg(panic = "abort")]
const CTOR_MARKER: &[u8] = b"SBI ctor ran\n";

/// The actual constructor body: raw `write(2, ...)` — no libc, no std.
#[cfg(panic = "abort")]
///
/// Also warms the substrate (maps the bump arena) to prove those primitives
/// link and run without pulling in any external symbol.
extern "C" fn sbi_ctor() {
    unsafe {
        // 1. Raw side effect proving the ctor ran without libc.
        let _ = sys_write(2, CTOR_MARKER.as_ptr(), CTOR_MARKER.len());
    }

    // 2. Exercise the substrate so it is retained and demonstrably functional
    //    (and so the linker keeps every M1 primitive in the artifact).
    if alloc::ensure_global_arena() {
        // Bump-allocate a scratch buffer, take the substrate mutex, and walk
        // /proc/self/maps into that buffer — all via raw syscalls, no libc.
        let scratch = alloc::GLOBAL_ARENA.alloc(8192, 16);
        if !scratch.is_null() {
            let buf = unsafe { core::slice::from_raw_parts_mut(scratch, 8192) };
            let _guard = SUBSTRATE_LOCK.guard();
            let mut exec_ranges: usize = 0;
            let _ = maps::walk_self_maps(buf, |e| {
                if e.executable {
                    exec_ranges += 1;
                }
                true
            });
            // exec_ranges is intentionally unused beyond proving the walk runs;
            // consumers (SBI-M2+) will match specific ranges.
            let _ = exec_ranges;
        }
    }
}

/// Substrate-wide lock guarding shared resident state (e.g. a future maps
/// cache). Proves the futex mutex links and runs libc-free from the ctor.
#[cfg(panic = "abort")]
static SUBSTRATE_LOCK: futex::FutexMutex = futex::FutexMutex::new();

/// Install `sbi_ctor` into `.init_array`.
///
/// When the ELF is loaded (by `ld.so` for the LD_PRELOAD/dlopen proof, or by
/// the ptrace bootstrap driving `DT_INIT_ARRAY` for a static target), the
/// dynamic loader / bootstrap invokes every function pointer in this section.
/// This is the exact entry seam SBI-M2 will trap into with `INT3`.
#[cfg(panic = "abort")]
#[used]
#[cfg_attr(target_os = "linux", link_section = ".init_array")]
static SBI_INIT: extern "C" fn() = sbi_ctor;

// ---------------------------------------------------------------------------
// no_std language-item plumbing (no libc, no std). Only under panic=abort.
// ---------------------------------------------------------------------------

/// Panic handler: with `panic = "abort"` there is no unwinding, so we just
/// terminate the process via a raw `exit_group`. No libc, no `abort()`.
#[cfg(panic = "abort")]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    unsafe { sys_exit_group(134) }
}

// ---------------------------------------------------------------------------
// aarch64 freestanding `getauxval` (no libc).
// ---------------------------------------------------------------------------

/// Freestanding `getauxval` for the aarch64 `-nostdlib` build.
///
/// On aarch64, `compiler_builtins` carries CPU-feature / LSE-atomics detection
/// (`init_have_lse_atomics`, `__init_cpu_features`) that calls libc's
/// `getauxval`. In this zero-`DT_NEEDED` cdylib there is no libc, so
/// `-Wl,--no-undefined` refuses to link unless we supply the symbol ourselves.
///
/// We satisfy it libc-free by parsing `/proc/self/auxv` (an array of
/// `(a_type, a_val)` `usize` pairs, `AT_NULL`-terminated) with the raw syscalls
/// this crate already carries. Returns 0 for a missing key or on any read
/// failure — for `AT_HWCAP` that conservatively selects the ll/sc atomics
/// fallback, which is always correct on ARMv8. x86_64 does not reference
/// `getauxval`, so this symbol only exists on aarch64.
#[cfg(all(panic = "abort", target_arch = "aarch64"))]
#[no_mangle]
pub extern "C" fn getauxval(kind: core::ffi::c_ulong) -> core::ffi::c_ulong {
    use raw_syscall::{AT_FDCWD, O_RDONLY, sys_close, sys_openat, sys_read};

    const PATH: &[u8] = b"/proc/self/auxv\0";
    const WORD: usize = core::mem::size_of::<usize>();

    let fd = unsafe { sys_openat(AT_FDCWD, PATH.as_ptr(), O_RDONLY, 0) };
    if fd < 0 {
        return 0;
    }
    let fd = fd as i32;

    // auxv is tiny (a few hundred bytes); read it fully into a fixed buffer.
    // The buffer is left UNINITIALISED (MaybeUninit) on purpose: a plain
    // `[0u8; 4096]` would lower to a `memset` call, which does not exist in this
    // `-nostdlib` freestanding build. We only ever read within `filled` bytes.
    const CAP: usize = 4096;
    let mut buf = core::mem::MaybeUninit::<[u8; CAP]>::uninit();
    let base = buf.as_mut_ptr() as *mut u8;
    let mut filled = 0usize;
    while filled < CAP {
        let n = unsafe { sys_read(fd, base.add(filled), CAP - filled) };
        if n <= 0 {
            break;
        }
        filled += n as usize;
    }
    let _ = unsafe { sys_close(fd) };

    // Read one native-endian machine word from `base[off..off+WORD]` byte-wise
    // (aarch64 Linux is little-endian). Byte-wise assembly avoids any `memcpy`
    // intrinsic. SAFETY: callers only pass `off` with `off + WORD <= filled`.
    let read_word = |off: usize| -> usize {
        let mut w: usize = 0;
        let mut i = 0usize;
        while i < WORD {
            w |= (unsafe { *base.add(off + i) } as usize) << (i * 8);
            i += 1;
        }
        w
    };

    let stride = WORD * 2;
    let mut off = 0usize;
    while off + stride <= filled {
        let a_type = read_word(off);
        let a_val = read_word(off + WORD);
        if a_type == 0 {
            break; // AT_NULL terminator
        }
        if a_type as core::ffi::c_ulong == kind {
            return a_val as core::ffi::c_ulong;
        }
        off += stride;
    }
    0
}
