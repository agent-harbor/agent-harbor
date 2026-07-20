// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! # ah-static-inject — SBI-M2 ptrace suspended-start driver
//!
//! `LD_PRELOAD` is structurally ineffective for statically-linked /
//! static-pie / Go binaries: the kernel jumps straight to the binary's
//! `_start`, `ld.so` never runs, and the command-trace shim `.so` never gets
//! loaded. This crate provides the parent-side `ptrace` primitives that let
//! `ah` become the tracer of such a target and inject code into it, mirroring
//! the proven approach in codetracer's MCR (`static_inject/ptrace_driver.nim`).
//!
//! This milestone (**SBI-M2**) delivers the *ptrace mechanics only*:
//!
//! 1. **Suspended start** — `fork()`; child `ptrace(TRACEME)` +
//!    `personality(ADDR_NO_RANDOMIZE)` + `execve()`; parent `waitpid()`s for
//!    the post-exec `SIGTRAP` (child stopped at entry, no user code run).
//! 2. **Register save/restore** — `PTRACE_GETREGS` / `PTRACE_SETREGS`.
//! 3. **Child memory I/O** — bulk read/write via `/proc/<pid>/mem` plus
//!    word-level `PTRACE_PEEKTEXT` / `PTRACE_POKETEXT` helpers.
//! 4. **Syscall injection** — patch a temporary `syscall` (`0f 05`) at RIP,
//!    single-step, read `rax`, restore. Used to `mmap` an RWX scratch page.
//! 5. **Run a blob at a chosen address via an INT3 landing trap** — write a
//!    PIC blob into the scratch page, push a trap-return address whose byte is
//!    `0xCC`, set `RIP` to the blob, `PTRACE_CONT`, wait for the `SIGTRAP`.
//! 6. **Detach** — `PTRACE_DETACH` so the child resumes at its real entry.
//! 7. **Permissions** — attach / mem-write denial (yama `ptrace_scope`,
//!    missing `CAP_SYS_PTRACE`) FAILs LOUDLY with a distinct error so the
//!    caller can fall back to ACP, never silently continues.
//!
//! The full static-ELF loader (relocations, TLS, `DT_INIT_ARRAY`) is **not**
//! part of this milestone — that is SBI-M3. Here we inject a *hand-written*
//! position-independent blob to prove the ptrace machinery end-to-end.
//!
//! ## Platform
//!
//! x86_64-linux only. On other targets every entry point returns
//! [`StaticInjectError::PlatformUnsupported`]. aarch64 support (via
//! `PTRACE_GETREGSET`/`SETREGSET` with a different `user_regs_struct`) is a
//! follow-up.

mod error;

pub use error::StaticInjectError;

/// LD_PRELOAD-immunity ELF sniff (no `PT_INTERP` ⇒ static / static-pie / Go).
/// Pure byte-level parse, so it compiles on every host even though the
/// supervisor path it gates is Linux/x86_64-only.
pub mod elf_sniff;

pub use elf_sniff::{
    has_pt_interp, is_ld_preload_immune, is_ld_preload_immune_resolving_wrappers,
    resolve_terminal_elf,
};

/// SBI-macOS (Tier 1) Mach-O DYLD-injection-immunity sniff — the macOS analogue
/// of [`elf_sniff`]. A static (no `LC_LOAD_DYLINKER`) or hardened-runtime Mach-O
/// silently ignores `DYLD_INSERT_LIBRARIES`, so the leak guard must fail loud
/// for it. Pure byte parse, compiles on every host, unit-testable off-target.
pub mod macho_sniff;

pub use macho_sniff::{MachoInfo, is_dyld_immune, parse_is_dyld_immune, parse_macho_info};

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, StaticInjectError>;

/// SBI-H1 syscall-site scanner: find raw `syscall` (`0f 05`) sites in a `.text`
/// image and classify each by a preceding `mov eax, <nr>`. Host-agnostic (pure
/// byte parse), so it compiles everywhere and is unit-testable off-target.
pub mod syscall_scan;

pub use syscall_scan::{
    ScanStats, SyscallSite, scan_stats, scan_stats_aarch64, scan_syscall_sites,
    scan_syscall_sites_aarch64,
};

/// SBI-H1 FFI to the vendored (nim-stackable-hooks) absolute-jump body-patch +
/// instruction-aware trampoline + length-decoder C primitives. The x86_64 and
/// aarch64 (SBI-A) implementations live in separate source files but are mapped
/// to the same `bodypatch` module path so the rest of the crate is arch-agnostic.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub mod bodypatch;

/// SBI-A aarch64 sibling of [`bodypatch`] (16-byte `ldr x16` abs-jump, fixed
/// 4-byte decode, A64 branch relocation). Mapped to the `bodypatch` path.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[path = "bodypatch_aarch64.rs"]
pub mod bodypatch;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod driver;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use driver::{RunBlobOutcome, SyscallInjectOutcome, TraceeSession};

/// SBI-A2 aarch64 sibling of [`driver`] (`PTRACE_GETREGSET`/`NT_PRSTATUS`
/// registers, `svc #0` syscall injection, `brk #0` landing trap, `x30` link
/// register returns, `NT_ARM_TLS` thread pointer). Mapped to the `driver` path
/// so the rest of the crate is arch-agnostic.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[path = "driver_aarch64.rs"]
mod driver;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use driver::{RunBlobOutcome, SyscallInjectOutcome, TraceeSession};

/// SBI-M3 static ELF loader: parse the SBI-M1 `.so`, map + relocate it into a
/// tracee, set up TLS, and run its `DT_INIT_ARRAY`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub mod elf_loader;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use elf_loader::{LoadedImage, RelocStats, inject_runtime, spawn_and_inject};

/// SBI-A3 aarch64 sibling of [`elf_loader`]: parse an injectable freestanding
/// aarch64 `.so`, map + relocate it (`R_AARCH64_RELATIVE/GLOB_DAT/JUMP_SLOT/
/// ABS64/TLS_TPREL64`) into a tracee, set up variant-1 initial-exec TLS
/// (`tpidr_el0` → 2-word TCB, module block above it, positive TPREL offsets),
/// and run its `DT_INIT_ARRAY` via the driver's `brk #0` landing trap. Mapped to
/// the `elf_loader` path so the rest of the crate is arch-agnostic.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[path = "elf_loader_aarch64.rs"]
pub mod elf_loader;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use elf_loader::{LoadedImage, RelocStats, inject_runtime, spawn_and_inject};

/// SBI-M4a external ptrace execve-supervisor: stay attached as the tracer of a
/// static (LD_PRELOAD-immune) target and rewrite `execve`/`execveat` to a
/// substitute image per a pluggable policy. Arch-agnostic supervise loop over
/// the arch-mapped register file / syscall numbers: x86_64 (reference, `rax ==
/// -ENOSYS` entry heuristic) and aarch64 (`PTRACE_GETREGSET`/`NT_PRSTATUS`
/// registers, execve=221/execveat=281, `PTRACE_GET_SYSCALL_INFO` entry/exit
/// disambiguation) both compile this module.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub mod supervisor;

/// SBI-H4b exec-chain follower: spawn a wrapped agent (grok's `bin/grok → bwrap
/// → grok-launcher → libexec/grok/grok`) and trace its execs to the FIRST
/// LD_PRELOAD-immune (no `PT_INTERP`) binary, returning a [`TraceeSession`]
/// adopted at THAT exec stop so the hybrid injects at the terminal static grok.
/// Arch-agnostic (drives the arch-mapped driver + `PTRACE_EVENT_EXEC`): x86_64
/// (reference) and aarch64 (SBI-A5 capstone) both compile this module.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub mod exec_follow;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use exec_follow::{FollowedExec, spawn_and_follow_to_terminal_exec};

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use supervisor::{ExecDecision, ExecEvent, ExecPolicy, ExecSupervisor, SuperviseOutcome};

/// SBI-H1 hybrid-mode primary interception: driver-side orchestration of scan +
/// body-patch + trampoline (inject the H1 shim, scan the tracee `.text`,
/// request in-tracee patching via the vendored C, then the caller detaches).
/// Arch-agnostic orchestration: x86_64 (reference) and aarch64 (SBI-A5a
/// scan → body-patch → exec-route core) both compile this module.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub mod hybrid;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use hybrid::{
    BackstopArmOutcome, HybridInstallOutcome, arm_backstop, install_patches, patchable_sites,
    resolve_dynsym_vaddr,
};

/// SBI-H3 external USER_NOTIF notifier: receive the seccomp listener fd the
/// injected shim exports via `SCM_RIGHTS`, then service
/// `SECCOMP_IOCTL_NOTIF_RECV` to OBSERVE a missed `execve`/`execveat` at the
/// kernel boundary (the exec tail the in-process SIGSYS handler cannot survive).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub mod notifier;

/// SBI-A5c-2 aarch64 sibling of [`notifier`]: the external USER_NOTIF notifier
/// for the aarch64 hybrid backstop. Same mechanism (receive the listener fd via
/// `SCM_RIGHTS`, service `SECCOMP_IOCTL_NOTIF_RECV`, `PTRACE_SEIZE` the missed
/// thread and REWRITE it) with the A64 register file (`GETREGSET`/`NT_PRSTATUS`,
/// nr in `regs[8]`, args `regs[0..6]`, `pc`/`sp`) and the `svc #0; ret` gadget.
/// Mapped to the `notifier` path so the rest of the crate is arch-agnostic.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[path = "notifier_aarch64.rs"]
pub mod notifier;

/// SBI-H4 hybrid launcher: the production inject → scan+patch → arm backstop →
/// DETACH sequence (parallel to [`ExecSupervisor`]) plus the thin external
/// missed-exec notifier. Behind the hidden `ah agent static-hybrid` subcommand.
/// Arch-agnostic orchestration over the arch-mapped driver / elf_loader / hybrid
/// / notifier modules: x86_64 (reference) and aarch64 (SBI-A5 capstone) both
/// compile this module; only the syscall numbers + raw-site scanner differ.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub mod hybrid_launcher;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use hybrid_launcher::{HybridLaunchOutcome, hybrid_shim_path, run_hybrid_launch};

// Syscall numbers used by the driver's convenience helpers. cfg-gated per arch
// (x86_64 and aarch64 differ) so `mmap_anon_args` works on both; other arches
// fall back to the x86_64 values purely so the off-target stub build compiles.
// Kept public so callers can reference them in tests regardless of host.
/// `mmap(2)` syscall number on x86_64-linux.
#[cfg(target_arch = "x86_64")]
pub const SYS_MMAP: u64 = 9;
/// `mprotect(2)` syscall number on x86_64-linux.
#[cfg(target_arch = "x86_64")]
pub const SYS_MPROTECT: u64 = 10;
/// `munmap(2)` syscall number on x86_64-linux.
#[cfg(target_arch = "x86_64")]
pub const SYS_MUNMAP: u64 = 11;

/// `mmap(2)` syscall number on aarch64-linux.
#[cfg(target_arch = "aarch64")]
pub const SYS_MMAP: u64 = 222;
/// `mprotect(2)` syscall number on aarch64-linux.
#[cfg(target_arch = "aarch64")]
pub const SYS_MPROTECT: u64 = 226;
/// `munmap(2)` syscall number on aarch64-linux.
#[cfg(target_arch = "aarch64")]
pub const SYS_MUNMAP: u64 = 215;

/// `mmap(2)` syscall number (fallback for the off-target stub build).
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
pub const SYS_MMAP: u64 = 9;
/// `mprotect(2)` syscall number (fallback for the off-target stub build).
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
pub const SYS_MPROTECT: u64 = 10;
/// `munmap(2)` syscall number (fallback for the off-target stub build).
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
pub const SYS_MUNMAP: u64 = 11;

// mmap prot/flags mirrored so callers do not have to pull in `libc` directly.
/// `PROT_READ`.
pub const PROT_READ: u64 = 0x1;
/// `PROT_WRITE`.
pub const PROT_WRITE: u64 = 0x2;
/// `PROT_EXEC`.
pub const PROT_EXEC: u64 = 0x4;
/// `MAP_PRIVATE`.
pub const MAP_PRIVATE: u64 = 0x02;
/// `MAP_ANONYMOUS`.
pub const MAP_ANONYMOUS: u64 = 0x20;

/// x86_64 single-byte `INT3` software-breakpoint opcode.
pub const INT3_OPCODE: u8 = 0xCC;

/// Convenience: `mmap(NULL, len, prot, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0)`
/// argument tuple for use with [`TraceeSession::inject_syscall`].
///
/// Returned as `(nr, arg0..arg5)`; `-1` for the fd is encoded as `u64::MAX`.
#[must_use]
pub fn mmap_anon_args(len: u64, prot: u64) -> (u64, [u64; 6]) {
    (
        SYS_MMAP,
        [
            0,    // addr = NULL (kernel chooses)
            len,  // length
            prot, // protection
            MAP_PRIVATE | MAP_ANONYMOUS,
            u64::MAX, // fd = -1
            0,        // offset
        ],
    )
}

/// On hosts without a real ptrace driver (neither Linux/x86_64 nor
/// Linux/aarch64), the driver type is unavailable; this stub keeps the public
/// surface discoverable and returns a loud error.
#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
pub struct TraceeSession;

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
impl TraceeSession {
    /// Always fails on unsupported platforms.
    ///
    /// The `stderr_fd` parameter is a `std::os::fd::RawFd` on Linux/macOS
    /// (a POSIX file descriptor int) but Windows exposes only
    /// `std::os::windows::io::RawHandle` — different types, and there is no
    /// cross-platform std alias. Since this stub only exists to keep the
    /// public API discoverable on unsupported hosts, take a raw `i32` (the
    /// same width as POSIX `RawFd`) so the signature compiles on all
    /// non-Linux hosts including Windows.
    pub fn spawn_suspended(
        _target: &std::path::Path,
        _argv: &[std::ffi::CString],
        _envp: &[std::ffi::CString],
        _stderr_fd: Option<i32>,
    ) -> Result<Self> {
        Err(StaticInjectError::PlatformUnsupported)
    }
}
