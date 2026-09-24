// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fail-closed architecture gate for child processes (§ 5.8).
//!
//! ## Why this exists
//!
//! The interpose shim confines a process two ways, and BOTH require the
//! 64-bit shim DLL to be loaded into it:
//!
//!   1. the API hooks (`hooks.rs`, `nt_hooks.rs`, `process_hooks.rs`), and
//!   2. the § 5.8 per-process DOS device map, which the shim binds to *its
//!      own* process from its DLL entry point (`ah_win_device_map`).
//!
//! Windows cannot load a DLL into a process of a different machine — not a
//! 64-bit DLL into a WOW64 (x86) process, and not an x64 DLL into a native
//! ARM64 process. Such a child therefore runs with **neither** mechanism:
//! it has no hooks and no device map, so it sees the real host volume and
//! can write straight to the host workspace. This was measured on
//! 2026-09-24: `SysWOW64\cmd.exe /c "echo x> leak32.txt"` spawned from the
//! sandboxed shell wrote to the host workspace with the § 5.8 net on and
//! off alike (see `docs/AgentHarborFS-Overhead-Research-Log.md`).
//!
//! ## What we do about it
//!
//! We cannot inject a DLL of the wrong machine, so we **refuse to run** such
//! a child: the process-creation hooks force `CREATE_SUSPENDED`, ask this
//! module to classify the created-but-not-yet-running process, and — for
//! anything that is not confinable — terminate it before it executes and
//! fail the creation with `ERROR_NOT_SUPPORTED`. There is no window in which
//! the child runs unconfined.
//!
//! The classification is machine-exact: it reuses the platform-neutral
//! predicate in `ah_win_image::pe_arch`, which the launcher's own gate
//! (`ah_sandbox_windows`) uses too, so both fail closed on the same rule and
//! are unit-tested together.

use windows_sys::Win32::Foundation::HANDLE;

use ah_win_image::pe_arch::{
    Confinability, host_machine, machine_label, running_process_confinability,
};

// `IsWow64Process2` (kernel32, Windows 10 1511+/Server 2016+) reports both
// the machine a process runs as under emulation and the host's native
// machine. It is the authoritative runtime query — more robust than reading
// the mapped image's PE header — because it accounts for WOW64 and ARM64
// x64-emulation exactly as the loader sees them.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn IsWow64Process2(
        h_process: HANDLE,
        p_process_machine: *mut u16,
        p_native_machine: *mut u16,
    ) -> i32;
    fn GetLastError() -> u32;
}

/// The Win32 error a refused creation reports to the caller
/// (`ERROR_NOT_SUPPORTED`, winerror.h). Documented in
/// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.8: a sandboxed
/// `CreateProcess*` that returns 0 / `ERROR_NOT_SUPPORTED` means the shim
/// refused to start a child it could not confine.
pub(crate) const ERROR_NOT_SUPPORTED: u32 = 50;

/// Verdict for a created-but-suspended child process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildArch {
    /// Same machine as this shim build: inject and let it run.
    Confinable,
    /// A different machine (WOW64 x86, ARM64/ARM64EC, other). The `&str` is
    /// a short label for the log line; the `u16` is the raw machine value.
    Foreign(&'static str, u16),
    /// `IsWow64Process2` failed. Treated as unconfinable (fail closed): if we
    /// cannot prove a child is confinable, we refuse it. The `u32` is
    /// `GetLastError` for the log line.
    Undetermined(u32),
}

impl ChildArch {
    /// Whether the child may run. Only `Confinable` is allowed; everything
    /// else — foreign machine or an undetermined query — fails closed.
    pub(crate) fn is_confinable(self) -> bool {
        matches!(self, ChildArch::Confinable)
    }
}

/// Classify a suspended child process by the machine it will execute as.
///
/// # Safety
///
/// `h_process` must be a valid process handle with at least
/// `PROCESS_QUERY_LIMITED_INFORMATION` access (a handle returned by
/// `CreateProcess*` has it).
pub(crate) unsafe fn classify_process(h_process: HANDLE) -> ChildArch {
    let mut process_machine: u16 = 0;
    let mut native_machine: u16 = 0;
    let ok = unsafe { IsWow64Process2(h_process, &mut process_machine, &mut native_machine) };
    if ok == 0 {
        return ChildArch::Undetermined(unsafe { GetLastError() });
    }
    match running_process_confinability(process_machine, native_machine, host_machine()) {
        Confinability::Confinable => ChildArch::Confinable,
        Confinability::Foreign { machine } => ChildArch::Foreign(machine_label(machine), machine),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_confinable_is_allowed_to_run() {
        assert!(ChildArch::Confinable.is_confinable());
        assert!(!ChildArch::Foreign("x86", 0x014c).is_confinable());
        assert!(!ChildArch::Undetermined(5).is_confinable());
    }
}
