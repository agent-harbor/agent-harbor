// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error type for the ptrace static-injection driver.
//!
//! The single most important contract of this crate (per the spec's
//! Constraints & risks) is that **permission denial must fail loudly** so the
//! caller falls back to ACP rather than silently letting the target run
//! un-intercepted. [`StaticInjectError::PermissionDenied`] is the distinct
//! variant callers match on for that fallback.

use thiserror::Error;

/// Errors surfaced by the ptrace suspended-start driver.
#[derive(Debug, Error)]
pub enum StaticInjectError {
    /// The driver only supports x86_64-linux.
    #[error("static-binary ptrace injection is only supported on x86_64-linux")]
    PlatformUnsupported,

    /// The target binary path does not exist / is not executable.
    #[error("target binary is not usable: {0}")]
    BadTarget(String),

    /// `fork()` failed.
    #[error("fork() failed: {0}")]
    Fork(#[source] nix_errno_source::NixError),

    /// The child did not stop with the expected post-exec `SIGTRAP` (it may
    /// have exited, been killed, or `execve` failed).
    #[error("did not observe post-exec SIGTRAP: {0}")]
    ExecStopMissing(String),

    /// A `ptrace` request (GETREGS/SETREGS/PEEK/POKE/CONT/STEP/DETACH) failed
    /// for a reason other than an obvious permission denial.
    #[error("ptrace {op} failed: {source}")]
    Ptrace {
        /// The failing operation, e.g. `"GETREGS"`.
        op: &'static str,
        /// Underlying errno.
        #[source]
        source: nix_errno_source::NixError,
    },

    /// **Loud permission failure.** ptrace attach, `/proc/<pid>/mem` write, or
    /// process-memory access was denied — typically yama `ptrace_scope` > 0
    /// without matching UID, or a missing `CAP_SYS_PTRACE` in a hardened
    /// container. Callers MUST treat this as "cannot inject; fall back to ACP",
    /// never as "continue un-intercepted".
    #[error(
        "ptrace/process-memory access DENIED while {context} (errno {errno}: {detail}). \
         This host forbids the injection (yama ptrace_scope>0 without matching UID, or \
         missing CAP_SYS_PTRACE). The caller MUST fall back to ACP — do NOT run the \
         target un-intercepted."
    )]
    PermissionDenied {
        /// What we were attempting when denied, e.g. `"opening /proc/<pid>/mem"`.
        context: String,
        /// The raw errno value (EPERM=1, EACCES=13).
        errno: i32,
        /// Human-readable errno string.
        detail: String,
    },

    /// Opening or performing I/O on `/proc/<pid>/mem` failed (non-permission).
    #[error("/proc/<pid>/mem {op} failed: {detail}")]
    ProcMem {
        /// The failing operation, e.g. `"open"`, `"pread"`, `"pwrite"`.
        op: &'static str,
        /// Detail string (errno description or short count).
        detail: String,
    },

    /// The exec supervisor could not establish a race-free lifecycle resource
    /// before assuming ownership of a tracee.
    #[error("static exec supervisor lifecycle setup failed: {0}")]
    SupervisorLifecycle(String),

    /// An injected syscall returned a kernel error (negative retval in the
    /// `-1..=-4095` errno band).
    #[error("injected syscall {nr} returned errno {errno} ({detail})")]
    InjectedSyscall {
        /// The syscall number that failed.
        nr: u64,
        /// The errno value.
        errno: i32,
        /// Human-readable errno string.
        detail: String,
    },

    /// The child stopped for an unexpected signal (e.g. SIGSEGV from a bad
    /// blob) instead of the INT3 SIGTRAP we planted.
    #[error("unexpected stop while {context}: {detail}")]
    UnexpectedStop {
        /// What we were driving, e.g. `"running injected blob"`.
        context: String,
        /// Detail (signal name, RIP, etc.).
        detail: String,
    },

    /// The child exited/was killed abnormally after detach.
    #[error("child exited abnormally: {0}")]
    ChildAbnormalExit(String),

    /// **SBI-M3.** The `.so` could not be parsed as a self-contained ET_DYN
    /// static shim (bad magic / class / not ET_DYN / DT_NEEDED present / a
    /// table vaddr out of bounds, etc.).
    #[error("static ELF loader: {0}")]
    ElfParse(String),

    /// **SBI-M3.** A relocation referenced a dynamic symbol that is undefined
    /// in the `.so`. For a zero-`DT_NEEDED` shim every symbol must be local;
    /// an undefined one means the .so is not self-contained.
    #[error("static ELF loader: {0}")]
    UnresolvedSymbol(String),

    /// **SBI-M3.** The `.so` emitted a relocation type the loader does not
    /// implement. We fail loudly (never silently skip) so an unexpected reloc
    /// is caught rather than producing a subtly-broken image.
    #[error("static ELF loader: {0}")]
    UnsupportedReloc(String),
}

impl StaticInjectError {
    /// Returns `true` for the loud permission-denied variant callers use to
    /// trigger the ACP fallback.
    #[must_use]
    pub fn is_permission_denied(&self) -> bool {
        matches!(self, StaticInjectError::PermissionDenied { .. })
    }
}

/// Wrapper module so the public error type does not leak the exact `nix`
/// version in its signature (nix is only a dependency on x86_64-linux). On
/// other platforms `NixError` is `std::io::Error`.
pub mod nix_errno_source {
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    /// Underlying OS error source.
    pub type NixError = nix::errno::Errno;

    #[cfg(not(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )))]
    /// Underlying OS error source (non-supported platforms).
    pub type NixError = std::io::Error;
}
