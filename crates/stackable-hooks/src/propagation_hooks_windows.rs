// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Low-priority Windows process creation hook for auto-propagation.
//!
//! We keep this as the last hook in the chain and only replace process
//! creation when at least one library requested propagation.

#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(private_interfaces)]
#![allow(static_mut_refs)]

use crate::auto_propagation_windows::libraries_to_inject;
use std::cell::Cell;
use std::ffi::c_void;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Threading::{PROCESS_INFORMATION, STARTUPINFOW};

const PROPAGATION_PRIORITY: i32 = 1000;

#[link(name = "detours", kind = "static")]
unsafe extern "system" {
    fn DetourCreateProcessWithDllsW(
        lpApplicationName: *const u16,
        lpCommandLine: *mut u16,
        lpProcessAttributes: *const SECURITY_ATTRIBUTES,
        lpThreadAttributes: *const SECURITY_ATTRIBUTES,
        bInheritHandles: i32,
        dwCreationFlags: u32,
        lpEnvironment: *const c_void,
        lpCurrentDirectory: *const u16,
        lpStartupInfo: *const STARTUPINFOW,
        lpProcessInformation: *mut PROCESS_INFORMATION,
        nDlls: u32,
        rlpDlls: *mut *const i8,
        pfCreateProcessW: *const c_void,
    ) -> i32;
}

thread_local! {
    static IN_PROPAGATION_CREATE: Cell<bool> = const { Cell::new(false) };
}

fn with_propagation_guard<F, R>(f: F) -> R
where
    F: FnOnce(bool) -> R,
{
    IN_PROPAGATION_CREATE.with(|cell| {
        if cell.get() {
            f(false)
        } else {
            cell.set(true);
            let result = f(true);
            cell.set(false);
            result
        }
    })
}

crate::hook! {
    priority: PROPAGATION_PRIORITY,
    unsafe fn CreateProcessW(
        lpApplicationName: *const u16,
        lpCommandLine: *mut u16,
        lpProcessAttributes: *const SECURITY_ATTRIBUTES,
        lpThreadAttributes: *const SECURITY_ATTRIBUTES,
        bInheritHandles: i32,
        dwCreationFlags: u32,
        lpEnvironment: *const c_void,
        lpCurrentDirectory: *const u16,
        lpStartupInfo: *const STARTUPINFOW,
        lpProcessInformation: *mut PROCESS_INFORMATION
    ) -> i32 => propagate_CreateProcessW {
        with_propagation_guard(|active| {
            if !active {
                return crate::call_next!(
                    lpApplicationName,
                    lpCommandLine,
                    lpProcessAttributes,
                    lpThreadAttributes,
                    bInheritHandles,
                    dwCreationFlags,
                    lpEnvironment,
                    lpCurrentDirectory,
                    lpStartupInfo,
                    lpProcessInformation
                );
            }

            let dlls = libraries_to_inject();
            if dlls.is_empty() {
                return crate::call_next!(
                    lpApplicationName,
                    lpCommandLine,
                    lpProcessAttributes,
                    lpThreadAttributes,
                    bInheritHandles,
                    dwCreationFlags,
                    lpEnvironment,
                    lpCurrentDirectory,
                    lpStartupInfo,
                    lpProcessInformation
                );
            }

            let mut dll_ptrs = dlls.iter().map(|s| s.as_ptr()).collect::<Vec<*const i8>>();
            let result = DetourCreateProcessWithDllsW(
                lpApplicationName,
                lpCommandLine,
                lpProcessAttributes,
                lpThreadAttributes,
                bInheritHandles,
                dwCreationFlags,
                lpEnvironment,
                lpCurrentDirectory,
                lpStartupInfo,
                lpProcessInformation,
                dll_ptrs.len() as u32,
                dll_ptrs.as_mut_ptr(),
                std::ptr::null(),
            );
            if result != 0 {
                return result;
            }

            crate::call_next!(
                lpApplicationName,
                lpCommandLine,
                lpProcessAttributes,
                lpThreadAttributes,
                bInheritHandles,
                dwCreationFlags,
                lpEnvironment,
                lpCurrentDirectory,
                lpStartupInfo,
                lpProcessInformation
            )
        })
    }
}
