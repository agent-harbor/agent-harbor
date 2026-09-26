// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fail-closed architecture gate for the process the launcher starts.
//!
//! The interpose shim confines a child only if it can be injected into it,
//! and Windows refuses to load a DLL of a different machine — a 64-bit shim
//! cannot load into a WOW64 (x86) process, nor an x64 shim into a native
//! ARM64 one. Such a process would run with neither the interpose hooks nor
//! the § 5.8 per-process device map and could write straight to the host
//! workspace (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.8).
//!
//! The launcher already resolves 32-bit *launcher stubs* (scoop shims) to
//! their 64-bit target before starting them, and `ah-cli` refuses a
//! top-level program that is a foreign-architecture image
//! (`sandbox_shim_injection_blocker`). This module is the last line: after
//! the process is created **suspended**, and before it is resumed, we verify
//! the machine it will actually execute as and refuse to run anything the
//! shim cannot confine. It shares the machine-exact predicate in
//! `ah_win_image::pe_arch` with the shim's own gate, so both fail closed on
//! the same rule.

use windows_sys::Win32::Foundation::HANDLE;

use ah_win_image::pe_arch::{
    Confinability, host_machine, machine_label, running_process_confinability,
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn IsWow64Process2(
        h_process: HANDLE,
        p_process_machine: *mut u16,
        p_native_machine: *mut u16,
    ) -> i32;
    fn GetLastError() -> u32;
}

/// Whether a suspended child may be resumed, or the reason it must not.
///
/// `Ok(())` means the child executes as this build's own machine and can be
/// injected and device-map-bound. `Err(reason)` is a human-readable
/// explanation for the caller to surface and to terminate the child by.
///
/// # Safety
///
/// `h_process` must be a valid process handle with at least
/// `PROCESS_QUERY_LIMITED_INFORMATION` access.
pub unsafe fn confirm_child_is_confinable(h_process: HANDLE) -> Result<(), String> {
    let mut process_machine: u16 = 0;
    let mut native_machine: u16 = 0;
    let ok = unsafe { IsWow64Process2(h_process, &mut process_machine, &mut native_machine) };
    if ok == 0 {
        let gle = unsafe { GetLastError() };
        return Err(format!(
            "could not determine the child's architecture (IsWow64Process2 failed, \
             GetLastError={gle}); refusing to run a process that cannot be confirmed \
             confinable by the sandbox"
        ));
    }
    match running_process_confinability(process_machine, native_machine, host_machine()) {
        Confinability::Confinable => Ok(()),
        Confinability::Foreign { machine } => Err(format!(
            "the child is a {} image (IMAGE_FILE_MACHINE 0x{machine:04x}) but this build \
             of the sandbox ships only a {} shim DLL. Windows cannot load a DLL of a \
             different architecture into a process, so the interpose hooks and the § 5.8 \
             device map would not be installed — nothing would confine the process or its \
             descendants, and it could write to the host workspace. Refusing to run it.",
            machine_label(machine),
            machine_label(host_machine()),
        )),
    }
}
