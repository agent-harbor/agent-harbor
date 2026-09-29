// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows auto-propagation support for Detours-based injection.
//!
//! On Windows we propagate by re-injecting this shim DLL into child processes
//! with `DetourCreateProcessWithDllsW` instead of rewriting env vars.

use std::ffi::CString;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW};

static PROPAGATION_ENABLED: AtomicBool = AtomicBool::new(false);
static CURRENT_DLL_PATH: OnceLock<Option<CString>> = OnceLock::new();

fn current_dll_path() -> Option<&'static CString> {
    CURRENT_DLL_PATH.get_or_init(detect_current_dll_path).as_ref()
}

fn detect_current_dll_path() -> Option<CString> {
    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
    const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;

    let mut module: HMODULE = std::ptr::null_mut();
    // Cast through `*const ()` first: a direct fn-item-to-integer cast is
    // rejected by the `function_casts_as_integer` lint.
    let address = detect_current_dll_path as *const () as usize as *const u16;
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address,
            &mut module,
        )
    };
    if ok == 0 || module.is_null() {
        return None;
    }

    let mut buffer = vec![0u16; 260];
    loop {
        let len = unsafe { GetModuleFileNameW(module, buffer.as_mut_ptr(), buffer.len() as u32) };
        if len == 0 {
            return None;
        }
        let len = len as usize;
        if len < buffer.len().saturating_sub(1) {
            let path = String::from_utf16_lossy(&buffer[..len]);
            return CString::new(path).ok();
        }
        buffer.resize(buffer.len() * 2, 0);
    }
}

pub fn enable_auto_propagation() {
    PROPAGATION_ENABLED.store(true, Ordering::Release);
}

pub fn disable_auto_propagation() {
    PROPAGATION_ENABLED.store(false, Ordering::Release);
}

pub fn libraries_to_inject() -> Vec<String> {
    if !PROPAGATION_ENABLED.load(Ordering::Acquire) {
        return Vec::new();
    }
    current_dll_path()
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_propagation_toggle_is_safe() {
        disable_auto_propagation();
        enable_auto_propagation();
        disable_auto_propagation();
    }
}
