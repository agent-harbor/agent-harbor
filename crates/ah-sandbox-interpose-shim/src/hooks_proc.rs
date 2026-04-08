// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process isolation and kill isolation hooks for the sandbox interpose shim.
//!
//! Filters process enumeration APIs to show only cohort PIDs and blocks
//! `OpenProcess`/`TerminateProcess` calls targeting non-cohort processes.
#![allow(non_snake_case)]

#[cfg(windows)]
mod windows_hooks {
    use crate::cohort;
    use std::ffi::c_void;
    #[allow(unused_imports)]
    use windows_sys::Win32::Foundation::HANDLE;

    // Error codes
    const ERROR_ACCESS_DENIED: u32 = 5;

    /// Set the last Win32 error code.
    unsafe fn set_last_error(err: u32) {
        extern "system" {
            fn SetLastError(dwErrCode: u32);
        }
        SetLastError(err);
    }

    /// Get the PID associated with a process handle.
    unsafe fn get_process_id(handle: HANDLE) -> u32 {
        extern "system" {
            fn GetProcessId(Process: HANDLE) -> u32;
        }
        GetProcessId(handle)
    }

    // ── OpenProcess ──────────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn OpenProcess(
            dwDesiredAccess: u32,
            bInheritHandle: i32,
            dwProcessId: u32
        ) -> HANDLE => sandbox_OpenProcess {
            if !cohort::is_initialized() {
                return stackable_hooks::call_next!(
                    dwDesiredAccess, bInheritHandle, dwProcessId
                );
            }

            if !cohort::contains(dwProcessId) {
                set_last_error(ERROR_ACCESS_DENIED);
                return std::ptr::null_mut(); // NULL handle
            }

            stackable_hooks::call_next!(dwDesiredAccess, bInheritHandle, dwProcessId)
        }
    }

    // ── TerminateProcess ─────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn TerminateProcess(
            hProcess: HANDLE,
            uExitCode: u32
        ) -> i32 => sandbox_TerminateProcess {
            if !cohort::is_initialized() {
                return stackable_hooks::call_next!(hProcess, uExitCode);
            }

            let pid = get_process_id(hProcess);
            if pid != 0 && !cohort::contains(pid) {
                set_last_error(ERROR_ACCESS_DENIED);
                return 0; // FALSE
            }

            stackable_hooks::call_next!(hProcess, uExitCode)
        }
    }

    // ── Process32FirstW / Process32NextW ──────────────────────────────────

    // PROCESSENTRY32W layout (partial)
    #[repr(C)]
    #[allow(non_camel_case_types)]
    struct PROCESSENTRY32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        // ... remaining fields not needed for filtering
    }

    stackable_hooks::hook! {
        unsafe fn Process32FirstW(
            hSnapshot: HANDLE,
            lppe: *mut c_void
        ) -> i32 => sandbox_Process32FirstW {
            if !cohort::is_initialized() {
                return stackable_hooks::call_next!(hSnapshot, lppe);
            }

            // Call the real function, then skip to a cohort entry
            let mut result = stackable_hooks::call_next!(hSnapshot, lppe);

            while result != 0 && !lppe.is_null() {
                let entry = lppe as *const PROCESSENTRY32W;
                if cohort::contains((*entry).th32_process_id) {
                    return result;
                }
                // Skip non-cohort entry, try next
                result = stackable_hooks::call_real!(Process32NextW, hSnapshot, lppe);
            }

            result
        }
    }

    stackable_hooks::hook! {
        unsafe fn Process32NextW(
            hSnapshot: HANDLE,
            lppe: *mut c_void
        ) -> i32 => sandbox_Process32NextW {
            if !cohort::is_initialized() {
                return stackable_hooks::call_next!(hSnapshot, lppe);
            }

            loop {
                let result = stackable_hooks::call_next!(hSnapshot, lppe);
                if result == 0 || lppe.is_null() {
                    return result;
                }

                let entry = lppe as *const PROCESSENTRY32W;
                if cohort::contains((*entry).th32_process_id) {
                    return result;
                }
                // Skip non-cohort entry, continue to next
            }
        }
    }

    // ── NtQuerySystemInformation (class 5 = SystemProcessInformation) ────

    // SYSTEM_PROCESS_INFORMATION has a NextEntryOffset field at offset 0.
    // We walk the linked list and unlink entries whose UniqueProcessId
    // is not in the cohort.

    stackable_hooks::hook! {
        unsafe fn NtQuerySystemInformation(
            SystemInformationClass: u32,
            SystemInformation: *mut c_void,
            SystemInformationLength: u32,
            ReturnLength: *mut u32
        ) -> i32 => sandbox_NtQuerySystemInformation {
            let result = stackable_hooks::call_next!(
                SystemInformationClass, SystemInformation,
                SystemInformationLength, ReturnLength
            );

            // Only filter SystemProcessInformation (class 5)
            if result != 0 || SystemInformationClass != 5 || SystemInformation.is_null() {
                return result;
            }

            if !cohort::is_initialized() {
                return result;
            }

            // Walk the linked list and unlink non-cohort entries.
            // Layout of SYSTEM_PROCESS_INFORMATION:
            //   offset 0:  ULONG NextEntryOffset
            //   ...
            //   offset 56 (x64) / offset 44 (x86): HANDLE UniqueProcessId
            let pid_offset = if std::mem::size_of::<usize>() == 8 { 56 } else { 44 };

            let mut prev: *mut u8 = std::ptr::null_mut();
            let mut current = SystemInformation as *mut u8;

            loop {
                let next_offset = *(current as *const u32);
                let pid_ptr = current.add(pid_offset) as *const usize;
                let pid = *pid_ptr as u32;

                let in_cohort = cohort::contains(pid);

                if !in_cohort && !prev.is_null() {
                    // Unlink this entry by adjusting the previous entry's NextEntryOffset
                    if next_offset == 0 {
                        // This is the last entry — make previous the last
                        *(prev as *mut u32) = 0;
                    } else {
                        // Skip over this entry
                        let prev_next_offset = *(prev as *const u32);
                        *(prev as *mut u32) = prev_next_offset + next_offset;
                    }
                    // Don't update prev — it stays the same
                } else if in_cohort {
                    prev = current;
                }
                // If not in cohort and prev is null (first entry), we need special handling:
                // Move the next entry's data to the start of the buffer.
                // For simplicity, skip first-entry removal — it's rarely needed since
                // System Idle Process (PID 0) is always first and we can leave it.

                if next_offset == 0 {
                    break;
                }
                current = current.add(next_offset as usize);
            }

            result
        }
    }

    // ── CreateProcessW hook for cohort tracking ──────────────────────────
    // Note: This hooks CreateProcessW at a lower priority than the command-trace
    // shim and auto-propagation hooks, solely to record child PIDs in the cohort.

    stackable_hooks::hook! {
        priority: 100,
        unsafe fn CreateProcessW(
            lpApplicationName: *const u16,
            lpCommandLine: *mut u16,
            lpProcessAttributes: *const c_void,
            lpThreadAttributes: *const c_void,
            bInheritHandles: i32,
            dwCreationFlags: u32,
            lpEnvironment: *const c_void,
            lpCurrentDirectory: *const u16,
            lpStartupInfo: *const c_void,
            lpProcessInformation: *mut c_void
        ) -> i32 => sandbox_cohort_CreateProcessW {
            let result = stackable_hooks::call_next!(
                lpApplicationName, lpCommandLine,
                lpProcessAttributes, lpThreadAttributes,
                bInheritHandles, dwCreationFlags,
                lpEnvironment, lpCurrentDirectory,
                lpStartupInfo, lpProcessInformation
            );

            // If process creation succeeded, add the child PID to the cohort
            if result != 0 && !lpProcessInformation.is_null() && cohort::is_initialized() {
                // PROCESS_INFORMATION layout:
                //   HANDLE hProcess     (ptr-sized)
                //   HANDLE hThread      (ptr-sized)
                //   DWORD  dwProcessId  (4 bytes)
                //   DWORD  dwThreadId   (4 bytes)
                let pi = lpProcessInformation as *const u8;
                let pid_offset = std::mem::size_of::<usize>() * 2;
                let child_pid = *(pi.add(pid_offset) as *const u32);
                cohort::add(child_pid);
            }

            result
        }
    }
}
