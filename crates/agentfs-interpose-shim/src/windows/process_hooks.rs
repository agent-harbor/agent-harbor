// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Child-process auto-propagation hooks for the Windows interpose shim.
//!
//! ## Why this exists
//!
//! `ah-sandbox-windows` launches the **immediate** child of the sandbox host
//! (typically `bash.exe` or a probe binary) via
//! `DetourCreateProcessWithDllsW`, which arranges for the shim DLL to be
//! injected into that child during process initialization.  Detours stores
//! the list of injected DLLs ONLY when the slow `DetourProcessViaHelper*`
//! path is taken (architecture mismatch); the fast `DetourUpdateProcessWithDll`
//! path used for same-arch DLLs writes the `DETOUR_EXE_RESTORE_GUID`
//! payload but NOT the helper payload, so we cannot rely on
//! `DetourFindPayload(DETOUR_EXE_HELPER_GUID)` to find the list of DLLs
//! that should be injected into grandchildren.
//!
//! Detours does **NOT** auto-propagate to grandchildren — if the
//! immediate child calls plain `CreateProcessW(child_exe, …)`, the
//! grandchild is created without the shim DLL.  That breaks every
//! integration test that drives a probe binary through `bash -c
//! "<probe> …"` (the probe is the grandchild, and the shim must be loaded
//! into it for cross-process HANDLE / deferred-delete tracking to work).
//!
//! ## How we fix it
//!
//! During DllMain we:
//!
//!   1. Call `DetourRestoreAfterWith()` to restore the parent's import
//!      table — required by the Detours documentation before any other
//!      Detours operation can run safely after injection.
//!   2. Discover our own DLL's on-disk path via
//!      `GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS)` +
//!      `GetModuleFileNameW`.
//!   3. Write that path as a payload under our own custom GUID
//!      (`AGENTFS_INTERPOSE_DLL_LIST_GUID`) into the current process via
//!      `DetourCopyPayloadToProcess(GetCurrentProcess(), guid, ...)`.
//!      `DetourCopyPayloadToProcess` allocates a small synthetic PE
//!      section in our address space so subsequent `DetourFindPayload`
//!      calls can find it.
//!
//! Then we hook `kernel32!CreateProcessW`, `CreateProcessAsUserW`,
//! `CreateProcessA`, and `CreateProcessAsUserA` so that whenever the
//! injected process spawns a child, we re-route the call through
//! `DetourCreateProcessWithDllsW/A` with the same DLL list, propagating
//! injection to the grandchild (and recursively, to every descendant
//! through the same hook-then-re-inject mechanism).
//!
//! ## Failure mode
//!
//! If the DLL path lookup fails (e.g. the shim was loaded by some path
//! we can't query — extremely unusual), all spawn hooks pass through to
//! `call_next!` unchanged.  The shim still works for the current process;
//! it just won't propagate to children.

#![allow(non_snake_case)]
#![allow(clippy::too_many_arguments)]

use std::ffi::CString;
use std::os::raw::c_void;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::HANDLE;

use super::log::{Outcome, log_hook_str};

// ─── Payload GUID ──────────────────────────────────────────────────────────
//
// Detours has a layout (`DETOUR_SECTION_RECORD`) for payloads, and the
// outer module-section format that `DetourCopyPayloadToProcess` builds
// can hold any caller-chosen GUID + opaque byte blob.  We use our own
// GUID here so we don't conflict with `DETOUR_EXE_HELPER_GUID`/
// `DETOUR_EXE_RESTORE_GUID`, which Detours owns.
//
// Layout of the payload (`rgPayload`):
//   - `n_dlls: u32`   number of DLL paths
//   - `dlls`          `n_dlls` concatenated NUL-terminated ASCII strings

/// `{f0a8c3a4-5b7e-4d1c-9a3f-2e4d6f8b1c0a}` — agentfs-interpose-shim's
/// own payload GUID for the DLL-propagation list.  This is NOT a
/// Detours-defined GUID; we generated it for this purpose.
#[repr(C)]
#[derive(Copy, Clone)]
struct DetoursGuid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const AGENTFS_INTERPOSE_DLL_LIST_GUID: DetoursGuid = DetoursGuid {
    data1: 0xf0a8c3a4,
    data2: 0x5b7e,
    data3: 0x4d1c,
    data4: [0x9a, 0x3f, 0x2e, 0x4d, 0x6f, 0x8b, 0x1c, 0x0a],
};

// ─── Detours FFI ───────────────────────────────────────────────────────────
//
// We declare our own raw FFI signatures rather than going through the
// `detours-rs` bindings because that crate's signatures use `&STARTUPINFOW`
// and `windows::core::OsStr` references (Rust-side stricter types) that
// don't match the raw pointers we need to forward verbatim.  The static
// `detours` library is already linked into the shim via `detours-rs` so
// these `#[link]` blocks resolve at link time.

#[link(name = "detours", kind = "static")]
unsafe extern "system" {
    fn DetourRestoreAfterWith() -> i32;

    fn DetourFindPayloadEx(rguid: *const DetoursGuid, pcb_data: *mut u32) -> *mut c_void;

    fn DetourCopyPayloadToProcess(
        h_process: HANDLE,
        rguid: *const DetoursGuid,
        pv_data: *const c_void,
        cb_data: u32,
    ) -> i32;

    fn DetourCreateProcessWithDllsW(
        lpApplicationName: *const u16,
        lpCommandLine: *mut u16,
        lpProcessAttributes: *const c_void,
        lpThreadAttributes: *const c_void,
        bInheritHandles: i32,
        dwCreationFlags: u32,
        lpEnvironment: *const c_void,
        lpCurrentDirectory: *const u16,
        lpStartupInfo: *const c_void,
        lpProcessInformation: *mut c_void,
        nDlls: u32,
        rlpDlls: *mut *const i8,
        pfCreateProcessW: *const c_void,
    ) -> i32;

    fn DetourCreateProcessWithDllsA(
        lpApplicationName: *const i8,
        lpCommandLine: *mut i8,
        lpProcessAttributes: *const c_void,
        lpThreadAttributes: *const c_void,
        bInheritHandles: i32,
        dwCreationFlags: u32,
        lpEnvironment: *const c_void,
        lpCurrentDirectory: *const i8,
        lpStartupInfo: *const c_void,
        lpProcessInformation: *mut c_void,
        nDlls: u32,
        rlpDlls: *mut *const i8,
        pfCreateProcessA: *const c_void,
    ) -> i32;
}

// ─── Payload cache ─────────────────────────────────────────────────────────

/// Cached list of DLL paths (as null-terminated `CString`s) for
/// propagation to children.  Populated by `init_child_propagation`
/// during DllMain by writing the shim's own DLL path to a Detours
/// payload in the current process, then reading it back on first use.
///
/// When `None`, the shim couldn't determine its own DLL path (very
/// unusual) and child propagation falls through to `call_next!`.
static PAYLOAD_DLLS: OnceLock<Option<Vec<CString>>> = OnceLock::new();

fn payload_dlls() -> &'static Option<Vec<CString>> {
    PAYLOAD_DLLS.get_or_init(load_payload_dlls)
}

/// Read the DLL list from our own payload (written during init).
/// Format: `n_dlls: u32` little-endian, followed by `n_dlls`
/// NUL-terminated ASCII strings.
fn load_payload_dlls() -> Option<Vec<CString>> {
    let mut cb_data: u32 = 0;
    let raw = unsafe { DetourFindPayloadEx(&AGENTFS_INTERPOSE_DLL_LIST_GUID, &mut cb_data) };
    if raw.is_null() || (cb_data as usize) < std::mem::size_of::<u32>() {
        return None;
    }

    let n_dlls = unsafe { *(raw as *const u32) } as usize;
    if n_dlls == 0 || n_dlls > 4096 {
        return None;
    }

    let header_size = std::mem::size_of::<u32>();
    let total = cb_data as usize;
    if total <= header_size {
        return None;
    }
    let strings_len = total - header_size;
    let strings_start = unsafe { (raw as *const u8).add(header_size) };
    let strings = unsafe { std::slice::from_raw_parts(strings_start, strings_len) };

    let mut out: Vec<CString> = Vec::with_capacity(n_dlls);
    let mut cursor = 0usize;
    while out.len() < n_dlls && cursor < strings.len() {
        let remaining = &strings[cursor..];
        let nul_pos = match remaining.iter().position(|&b| b == 0) {
            Some(p) => p,
            None => break,
        };
        let bytes = &remaining[..nul_pos];
        let cstr = match CString::new(bytes) {
            Ok(c) => c,
            Err(_) => break,
        };
        out.push(cstr);
        cursor += nul_pos + 1;
    }

    if out.len() != n_dlls {
        return None;
    }
    Some(out)
}

/// Resolve the shim DLL's on-disk path so we can hand it to
/// `DetourCreateProcessWithDllsW` when propagating to children.
///
/// Uses `GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS)`
/// against the address of a function in this module to find our own
/// HMODULE, then `GetModuleFileNameW` to read its path.  Returns the
/// path as ASCII because `DetourCreateProcessWithDllsW` only accepts
/// ASCII DLL paths.
fn current_dll_path() -> Option<CString> {
    use std::os::windows::ffi::OsStringExt;

    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
    const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExW(
            dw_flags: u32,
            lp_module_name: *const u16,
            ph_module: *mut *mut c_void,
        ) -> i32;
        fn GetModuleFileNameW(
            h_module: *mut c_void,
            lp_filename: *mut u16,
            n_size: u32,
        ) -> u32;
    }

    let mut module: *mut c_void = std::ptr::null_mut();
    let probe_addr = current_dll_path as *const u16;
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            probe_addr,
            &mut module,
        )
    };
    if ok == 0 || module.is_null() {
        return None;
    }
    let mut buf = vec![0u16; 260];
    loop {
        let len = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) };
        if len == 0 {
            return None;
        }
        let len = len as usize;
        if len < buf.len().saturating_sub(1) {
            let os_string = std::ffi::OsString::from_wide(&buf[..len]);
            let s = os_string.to_string_lossy().into_owned();
            return CString::new(s).ok();
        }
        // Buffer too small — grow and retry.
        buf.resize(buf.len() * 2, 0);
    }
}

/// Encode the DLL list into the payload byte layout
/// `[n_dlls: u32 LE][NUL-terminated ASCII path]*`.
fn encode_payload(dlls: &[CString]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + dlls.iter().map(|c| c.as_bytes().len() + 1).sum::<usize>());
    out.extend_from_slice(&(dlls.len() as u32).to_le_bytes());
    for c in dlls {
        out.extend_from_slice(c.as_bytes_with_nul());
    }
    out
}

/// Build the `*mut *const i8` array Detours wants from the cached
/// `CString`s.  Returned `Vec` must outlive the
/// `DetourCreateProcessWithDlls*` call.
fn dll_ptr_vec(dlls: &[CString]) -> Vec<*const i8> {
    dlls.iter().map(|c| c.as_ptr()).collect()
}

// ─── kernel32 declarations (passthrough targets) ───────────────────────────
//
// We declare these so the hooks can be registered against the real
// kernel32 entry points.  `stackable_hooks::hook!` discovers the symbol
// by name using its own infra; the `extern "system"` block here is
// what the macro's `extern "C" { fn <name>(...) -> _; }` expansion
// resolves against in this crate.

// CreateProcessW signature (Win32 SDK).
type LpcwSTR = *const u16;
type LpwSTR = *mut u16;
type Lpcstr = *const i8;
type Lpstr = *mut i8;
type LpVoid = *const c_void;
type LpVoidMut = *mut c_void;

// ─── Hooks ─────────────────────────────────────────────────────────────────

stackable_hooks::hook! {
    unsafe fn CreateProcessW(
        lpApplicationName: LpcwSTR,
        lpCommandLine: LpwSTR,
        lpProcessAttributes: LpVoid,
        lpThreadAttributes: LpVoid,
        bInheritHandles: i32,
        dwCreationFlags: u32,
        lpEnvironment: LpVoid,
        lpCurrentDirectory: LpcwSTR,
        lpStartupInfo: LpVoid,
        lpProcessInformation: LpVoidMut
    ) -> i32 => agentfs_CreateProcessW {
        let dlls = match payload_dlls() {
            Some(d) => d,
            None => {
                // No payload — this process wasn't launched by Detours.
                // Pass through unmodified.
                return stackable_hooks::call_next!(
                    lpApplicationName, lpCommandLine, lpProcessAttributes,
                    lpThreadAttributes, bInheritHandles, dwCreationFlags,
                    lpEnvironment, lpCurrentDirectory, lpStartupInfo,
                    lpProcessInformation
                );
            }
        };

        let mut dll_ptrs = dll_ptr_vec(dlls);
        log_hook_str(
            "CreateProcessW",
            None,
            None,
            "ChildPropagate",
            Outcome::Ok,
        );
        unsafe {
            DetourCreateProcessWithDllsW(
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
            )
        }
    }
}

stackable_hooks::hook! {
    unsafe fn CreateProcessAsUserW(
        hToken: HANDLE,
        lpApplicationName: LpcwSTR,
        lpCommandLine: LpwSTR,
        lpProcessAttributes: LpVoid,
        lpThreadAttributes: LpVoid,
        bInheritHandles: i32,
        dwCreationFlags: u32,
        lpEnvironment: LpVoid,
        lpCurrentDirectory: LpcwSTR,
        lpStartupInfo: LpVoid,
        lpProcessInformation: LpVoidMut
    ) -> i32 => agentfs_CreateProcessAsUserW {
        let dlls = match payload_dlls() {
            Some(d) => d,
            None => {
                return stackable_hooks::call_next!(
                    hToken, lpApplicationName, lpCommandLine, lpProcessAttributes,
                    lpThreadAttributes, bInheritHandles, dwCreationFlags,
                    lpEnvironment, lpCurrentDirectory, lpStartupInfo,
                    lpProcessInformation
                );
            }
        };

        // Detours doesn't expose a `DetourCreateProcessAsUserWithDllsW` —
        // CreateProcessAsUserW takes an extra token HANDLE that the
        // standard helper doesn't pass through.  For now, the safest
        // path is to fall through to the real CreateProcessAsUserW but
        // log that we'd lose propagation here.  Practical workloads in
        // the test matrix don't go through this entry point (it's used
        // for restricted-token launches that the launcher does via
        // CreateProcessAsUserW directly without injection).
        //
        // If a future workload exercises this path, we'll need to
        // re-implement the Detours injection sequence
        // (CreateProcessAsUserW + DetourUpdateProcessWithDll) manually.
        log_hook_str(
            "CreateProcessAsUserW",
            None,
            None,
            "ChildPropagate[passthrough-as-user]",
            Outcome::Ok,
        );
        let _ = dlls; // silence unused warning when neither branch fires the lib path
        stackable_hooks::call_next!(
            hToken, lpApplicationName, lpCommandLine, lpProcessAttributes,
            lpThreadAttributes, bInheritHandles, dwCreationFlags,
            lpEnvironment, lpCurrentDirectory, lpStartupInfo,
            lpProcessInformation
        )
    }
}

stackable_hooks::hook! {
    unsafe fn CreateProcessA(
        lpApplicationName: Lpcstr,
        lpCommandLine: Lpstr,
        lpProcessAttributes: LpVoid,
        lpThreadAttributes: LpVoid,
        bInheritHandles: i32,
        dwCreationFlags: u32,
        lpEnvironment: LpVoid,
        lpCurrentDirectory: Lpcstr,
        lpStartupInfo: LpVoid,
        lpProcessInformation: LpVoidMut
    ) -> i32 => agentfs_CreateProcessA {
        let dlls = match payload_dlls() {
            Some(d) => d,
            None => {
                return stackable_hooks::call_next!(
                    lpApplicationName, lpCommandLine, lpProcessAttributes,
                    lpThreadAttributes, bInheritHandles, dwCreationFlags,
                    lpEnvironment, lpCurrentDirectory, lpStartupInfo,
                    lpProcessInformation
                );
            }
        };

        let mut dll_ptrs = dll_ptr_vec(dlls);
        log_hook_str(
            "CreateProcessA",
            None,
            None,
            "ChildPropagate",
            Outcome::Ok,
        );
        unsafe {
            DetourCreateProcessWithDllsA(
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
            )
        }
    }
}

stackable_hooks::hook! {
    unsafe fn CreateProcessAsUserA(
        hToken: HANDLE,
        lpApplicationName: Lpcstr,
        lpCommandLine: Lpstr,
        lpProcessAttributes: LpVoid,
        lpThreadAttributes: LpVoid,
        bInheritHandles: i32,
        dwCreationFlags: u32,
        lpEnvironment: LpVoid,
        lpCurrentDirectory: Lpcstr,
        lpStartupInfo: LpVoid,
        lpProcessInformation: LpVoidMut
    ) -> i32 => agentfs_CreateProcessAsUserA {
        let dlls = match payload_dlls() {
            Some(d) => d,
            None => {
                return stackable_hooks::call_next!(
                    hToken, lpApplicationName, lpCommandLine, lpProcessAttributes,
                    lpThreadAttributes, bInheritHandles, dwCreationFlags,
                    lpEnvironment, lpCurrentDirectory, lpStartupInfo,
                    lpProcessInformation
                );
            }
        };

        log_hook_str(
            "CreateProcessAsUserA",
            None,
            None,
            "ChildPropagate[passthrough-as-user]",
            Outcome::Ok,
        );
        let _ = dlls;
        stackable_hooks::call_next!(
            hToken, lpApplicationName, lpCommandLine, lpProcessAttributes,
            lpThreadAttributes, bInheritHandles, dwCreationFlags,
            lpEnvironment, lpCurrentDirectory, lpStartupInfo,
            lpProcessInformation
        )
    }
}

// ─── DllMain-time initialization ───────────────────────────────────────────

/// `GetCurrentProcess` returns a pseudo-handle (`(HANDLE)-1`) that
/// always refers to the calling process.  `DetourCopyPayloadToProcess`
/// accepts it and uses `WriteProcessMemory` against it just fine.
fn current_process_pseudo_handle() -> HANDLE {
    -1isize as usize as HANDLE
}

/// Restores the import table modified by Detours during DLL injection,
/// then writes our own DLL path as a payload so the CreateProcess*
/// hooks can find it later.
///
/// `DetourRestoreAfterWith` returns FALSE if there's no Detours payload
/// to restore — fine when the shim is loaded outside a Detours-injected
/// context.  We still write the propagation payload in that case so
/// LoadLibrary-loaded uses also propagate to children if they spawn
/// any.
pub fn init_child_propagation() {
    unsafe {
        DetourRestoreAfterWith();
    }

    // Discover our own DLL path and write it as a payload.  This is
    // idempotent because PAYLOAD_DLLS is OnceLock-gated.
    if PAYLOAD_DLLS.get().is_some() {
        return;
    }

    let dll = match current_dll_path() {
        Some(p) => p,
        None => {
            // Couldn't resolve our own path — child propagation
            // won't work but the shim still functions in-process.
            let _ = PAYLOAD_DLLS.set(None);
            return;
        }
    };

    // Encode and copy to our own process's payload table.
    let dlls = vec![dll];
    let payload = encode_payload(&dlls);
    let ok = unsafe {
        DetourCopyPayloadToProcess(
            current_process_pseudo_handle(),
            &AGENTFS_INTERPOSE_DLL_LIST_GUID,
            payload.as_ptr() as *const c_void,
            payload.len() as u32,
        )
    };
    if ok == 0 {
        // Payload write failed — set None so we don't reattempt or
        // mis-propagate.
        let _ = PAYLOAD_DLLS.set(None);
        return;
    }

    // Prime the cache immediately so the first spawn hook hits the
    // populated path without re-parsing.
    let _ = PAYLOAD_DLLS.set(Some(dlls));
}

// ─── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_guid_is_stable() {
        // The GUID is the join point between init (write) and the
        // CreateProcess hooks (read).  If anyone changes it on one
        // side without the other, propagation silently breaks.
        assert_eq!(AGENTFS_INTERPOSE_DLL_LIST_GUID.data1, 0xf0a8c3a4);
        assert_eq!(AGENTFS_INTERPOSE_DLL_LIST_GUID.data2, 0x5b7e);
        assert_eq!(AGENTFS_INTERPOSE_DLL_LIST_GUID.data3, 0x4d1c);
        assert_eq!(
            AGENTFS_INTERPOSE_DLL_LIST_GUID.data4,
            [0x9a, 0x3f, 0x2e, 0x4d, 0x6f, 0x8b, 0x1c, 0x0a]
        );
    }

    #[test]
    fn encode_payload_round_trips_a_single_path() {
        // The byte layout must match the loader's expectations:
        //   - first 4 bytes: n_dlls (LE u32)
        //   - then n_dlls concatenated NUL-terminated ASCII strings.
        let dlls = vec![CString::new("C:\\path\\to\\shim.dll").unwrap()];
        let blob = encode_payload(&dlls);
        // n_dlls
        assert_eq!(&blob[0..4], &1u32.to_le_bytes());
        // string + NUL
        assert_eq!(&blob[4..], b"C:\\path\\to\\shim.dll\0");
    }

    #[test]
    fn encode_payload_handles_multiple_paths() {
        // Two DLL paths — verify the second one starts right after
        // the first one's NUL.  This is the layout decode_payload_dlls
        // expects.
        let dlls = vec![
            CString::new("first.dll").unwrap(),
            CString::new("second.dll").unwrap(),
        ];
        let blob = encode_payload(&dlls);
        assert_eq!(&blob[0..4], &2u32.to_le_bytes());
        // first.dll\0second.dll\0
        assert_eq!(&blob[4..14], b"first.dll\0");
        assert_eq!(&blob[14..25], b"second.dll\0");
    }

    #[test]
    fn current_dll_path_resolves_for_test_binary() {
        // The unit-test binary IS a module that GetModuleHandleEx can
        // find from a code-address probe.  This proves the
        // GetModuleHandleEx + GetModuleFileNameW dance returns a
        // valid path.  We don't compare exact strings (the test
        // binary's filename varies) — we just confirm the result is
        // Some and non-empty.
        let path = current_dll_path();
        assert!(
            path.is_some(),
            "current_dll_path should resolve for the test executable",
        );
        let p = path.unwrap();
        assert!(!p.as_bytes().is_empty(), "resolved path should not be empty");
    }
}
