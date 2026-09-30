// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fail-closed hooks for **out-of-process activation brokers** (§ 2.1, § 5.8).
//!
//! ## The gap these close
//!
//! The § 5.8 architecture gate refuses a child the shim cannot be injected
//! into, but a sandboxed process can still get an **unconfined** process
//! created on its behalf without ever calling `CreateProcess*`: it asks a
//! broker service to do it. The COM SCM (`rpcss` in `svchost`), the WMI
//! provider host (`WmiPrvSE.exe`), the Task Scheduler service and the SCM
//! (`services.exe`) all create the new process as a child of themselves — none
//! of which the shim is loaded into — so the § 5.8 device map and the API
//! hooks never reach it and it writes straight to the host.
//!
//! The request, however, *originates* in the sandboxed (shimmed) process
//! through a small set of client-side APIs. This module hooks those and refuses
//! the ones that reach a process-launching broker, before the request leaves
//! the process:
//!
//! - `ole32!CoCreateInstance`, `CoCreateInstanceEx`, `CoGetClassObject` —
//!   refused when the requested CLSID is a known broker
//!   (`ah_win_image::activation_policy::deny_com_activation`). The refusal is
//!   independent of `CLSCTX`: the WMI / Task Scheduler / `Shell.Application`
//!   proxies are created **in-process** and only then broker the
//!   out-of-process call, so gating on the local-server bit would miss them.
//! - `ole32!CoGetObject` — refused for the `winmgmts:` (WMI) and `new:`
//!   (class-by-moniker) monikers WSH/PowerShell use.
//! - `advapi32!CreateServiceW/A`, `StartServiceW/A` — refused outright:
//!   installing or starting a Windows service is never part of a build
//!   toolchain and is a direct route to an unconfined `services.exe` child.
//!
//! Only the specific broker CLSIDs are touched; every other COM class — in-proc
//! or out — passes through, so real tools that use COM are unaffected. The
//! rationale, the CLSID table and the toolchain-safety argument live in
//! `ah_win_image::activation_policy`; this file is only the Windows FFI + hook
//! wiring.
//!
//! ## No opt-out, by design
//!
//! The refusals are **unconditional**: there is no environment variable (or
//! any other in-process setting) that disables them. Every environment
//! variable is fully controllable by the sandboxed process itself — it can
//! `SetEnvironmentVariableW` before its first COM call, or hand a child any
//! environment block it likes — so an env-read "off" switch would itself be a
//! one-line escape. A debugging opt-out, if one is ever needed, must come from
//! the launcher's trusted configuration (a payload written at injection time),
//! never from state the sandboxed code can rewrite. Pinned by
//! `e2e_windows_sandbox_interpose_broker_policy_cannot_be_disabled_from_inside`.

#![allow(non_snake_case)]

use std::ffi::c_void;

use ah_win_image::activation_policy::{Broker, deny_com_activation, deny_com_moniker};

use super::log::log_line;

/// `E_ACCESSDENIED` (winerror.h): the HRESULT a refused COM activation returns.
/// Chosen because it is the exact failure a caller would see if the class were
/// present but the caller lacked rights — indistinguishable from a hardening
/// policy on the host, and one every COM client already handles.
const E_ACCESSDENIED: i32 = 0x8007_0005u32 as i32;

/// `ERROR_ACCESS_DENIED` (winerror.h): the Win32 error a refused SCM call sets.
const ERROR_ACCESS_DENIED: u32 = 5;

/// Read the 16-byte `GUID` a `REFCLSID`/`REFIID` points at, or `None` if the
/// pointer is null.
///
/// # Safety
/// `p` must be null or point at 16 readable bytes (a `GUID`).
unsafe fn read_guid(p: *const c_void) -> Option<[u8; 16]> {
    if p.is_null() {
        return None;
    }
    let mut bytes = [0u8; 16];
    unsafe {
        std::ptr::copy_nonoverlapping(p as *const u8, bytes.as_mut_ptr(), 16);
    }
    Some(bytes)
}

/// Read a NUL-terminated UTF-16 string (an `LPCWSTR`) lossily, capped so a
/// malformed pointer cannot spin. Returns `None` for a null pointer.
///
/// # Safety
/// `p` must be null or a NUL-terminated UTF-16 string.
unsafe fn read_wide(p: *const u16) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let mut len = 0usize;
    while unsafe { *p.add(len) } != 0 {
        len += 1;
        if len > 32_768 {
            break;
        }
    }
    let slice = unsafe { std::slice::from_raw_parts(p, len) };
    Some(String::from_utf16_lossy(slice))
}

fn log_com_refusal(api: &str, broker: Broker) {
    log_line(&format!(
        "broker gate: REFUSED {api} of {} — an out-of-process COM server is a \
         process the shim is not injected into, so it would run unconfined; \
         returning E_ACCESSDENIED",
        broker.label()
    ));
}

// ─── ole32 activation hooks ─────────────────────────────────────────────────
//
// `ole32.dll` is already imported by this shim (SHGetKnownFolderPath pulls in
// shell32 → ole32; CoTaskMemFree is an ole32 import), so hooking these adds no
// new module load to a sandboxed process. The `hook!` macro takes the real
// export's address and Detours-attaches to it. Only a denylisted broker CLSID
// is refused; every other class is forwarded unchanged.

stackable_hooks::hook! {
    unsafe fn CoCreateInstance(
        rclsid: *const c_void,
        pUnkOuter: *mut c_void,
        dwClsContext: u32,
        riid: *const c_void,
        ppv: *mut *mut c_void
    ) -> i32 => agentharborfs_CoCreateInstance {
        if let Some(clsid) = unsafe { read_guid(rclsid) } {
            if let Some(broker) = deny_com_activation(&clsid, dwClsContext) {
                log_com_refusal("CoCreateInstance", broker);
                if !ppv.is_null() {
                    unsafe { *ppv = std::ptr::null_mut() };
                }
                return E_ACCESSDENIED;
            }
        }
        stackable_hooks::call_next!(rclsid, pUnkOuter, dwClsContext, riid, ppv)
    }
}

stackable_hooks::hook! {
    unsafe fn CoCreateInstanceEx(
        rclsid: *const c_void,
        punkOuter: *mut c_void,
        dwClsCtx: u32,
        pServerInfo: *mut c_void,
        dwCount: u32,
        pResults: *mut c_void
    ) -> i32 => agentharborfs_CoCreateInstanceEx {
        if let Some(clsid) = unsafe { read_guid(rclsid) } {
            if let Some(broker) = deny_com_activation(&clsid, dwClsCtx) {
                log_com_refusal("CoCreateInstanceEx", broker);
                return E_ACCESSDENIED;
            }
        }
        stackable_hooks::call_next!(
            rclsid, punkOuter, dwClsCtx, pServerInfo, dwCount, pResults
        )
    }
}

stackable_hooks::hook! {
    unsafe fn CoGetClassObject(
        rclsid: *const c_void,
        dwClsContext: u32,
        pvReserved: *mut c_void,
        riid: *const c_void,
        ppv: *mut *mut c_void
    ) -> i32 => agentharborfs_CoGetClassObject {
        if let Some(clsid) = unsafe { read_guid(rclsid) } {
            if let Some(broker) = deny_com_activation(&clsid, dwClsContext) {
                log_com_refusal("CoGetClassObject", broker);
                if !ppv.is_null() {
                    unsafe { *ppv = std::ptr::null_mut() };
                }
                return E_ACCESSDENIED;
            }
        }
        stackable_hooks::call_next!(rclsid, dwClsContext, pvReserved, riid, ppv)
    }
}

stackable_hooks::hook! {
    unsafe fn CoGetObject(
        pszName: *const u16,
        pBindOptions: *const c_void,
        riid: *const c_void,
        ppv: *mut *mut c_void
    ) -> i32 => agentharborfs_CoGetObject {
        if let Some(name) = unsafe { read_wide(pszName) } {
            if deny_com_moniker(&name) {
                log_line(&format!(
                    "broker gate: REFUSED CoGetObject moniker={name} — it binds a                      process-launching broker (WMI / class-by-moniker) that runs                      unconfined; returning E_ACCESSDENIED"
                ));
                if !ppv.is_null() {
                    unsafe { *ppv = std::ptr::null_mut() };
                }
                return E_ACCESSDENIED;
            }
        }
        stackable_hooks::call_next!(pszName, pBindOptions, riid, ppv)
    }
}

// ─── advapi32 SCM hooks ─────────────────────────────────────────────────────
//
// Creating or starting a Windows service reaches `services.exe`, which creates
// the service process as its own child — unconfined. No build toolchain does
// this from inside the sandbox, so both are refused unconditionally (fail
// closed) and the real API is never reached. The full argument lists are
// declared only so the detour matches the real export's ABI.

// Force `advapi32.lib` onto the link line so the `CreateServiceW`/
// `StartServiceW` imports below resolve. `CloseServiceHandle` is a stable,
// side-effect-free export used purely as the `#[link]` anchor.
#[link(name = "advapi32")]
unsafe extern "system" {
    fn CloseServiceHandle(hSCObject: *mut c_void) -> i32;
}

/// Keep the anchor import referenced so the linker cannot drop it.
#[used]
static _ADVAPI32_ANCHOR: unsafe extern "system" fn(*mut c_void) -> i32 = CloseServiceHandle;

/// Refuse an SCM call: log it and set `ERROR_ACCESS_DENIED` for the caller.
fn refuse_scm(api: &str, detail: &str) {
    log_line(&format!(
        "broker gate: REFUSED {api}{detail} — the SCM would run the service as an          unconfined child of services.exe; returning ERROR_ACCESS_DENIED"
    ));
    unsafe { set_last_error(ERROR_ACCESS_DENIED) };
}

stackable_hooks::hook! {
    unsafe fn CreateServiceW(
        hSCManager: *mut c_void,
        lpServiceName: *const u16,
        lpDisplayName: *const u16,
        dwDesiredAccess: u32,
        dwServiceType: u32,
        dwStartType: u32,
        dwErrorControl: u32,
        lpBinaryPathName: *const u16,
        lpLoadOrderGroup: *const u16,
        lpdwTagId: *mut u32,
        lpDependencies: *const u16,
        lpServiceStartName: *const u16,
        lpPassword: *const u16
    ) -> *mut c_void => agentharborfs_CreateServiceW {
        let name = unsafe { read_wide(lpServiceName) }.unwrap_or_default();
        let bin = unsafe { read_wide(lpBinaryPathName) }.unwrap_or_default();
        refuse_scm("CreateServiceW", &format!(" name={name} binary={bin}"));
        std::ptr::null_mut()
    }
}

stackable_hooks::hook! {
    unsafe fn CreateServiceA(
        hSCManager: *mut c_void,
        lpServiceName: *const i8,
        lpDisplayName: *const i8,
        dwDesiredAccess: u32,
        dwServiceType: u32,
        dwStartType: u32,
        dwErrorControl: u32,
        lpBinaryPathName: *const i8,
        lpLoadOrderGroup: *const i8,
        lpdwTagId: *mut u32,
        lpDependencies: *const i8,
        lpServiceStartName: *const i8,
        lpPassword: *const i8
    ) -> *mut c_void => agentharborfs_CreateServiceA {
        refuse_scm("CreateServiceA", "");
        std::ptr::null_mut()
    }
}

stackable_hooks::hook! {
    unsafe fn StartServiceW(
        hService: *mut c_void,
        dwNumServiceArgs: u32,
        lpServiceArgVectors: *const *const u16
    ) -> i32 => agentharborfs_StartServiceW {
        refuse_scm("StartServiceW", "");
        0
    }
}

stackable_hooks::hook! {
    unsafe fn StartServiceA(
        hService: *mut c_void,
        dwNumServiceArgs: u32,
        lpServiceArgVectors: *const *const i8
    ) -> i32 => agentharborfs_StartServiceA {
        refuse_scm("StartServiceA", "");
        0
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetLastError(dwErrCode: u32);
}

/// # Safety
/// Thin wrapper over `kernel32!SetLastError`.
unsafe fn set_last_error(code: u32) {
    unsafe { SetLastError(code) };
}

/// No-op called from the shim's DLL-attach ctor to keep this module's object
/// file — and therefore its `#[ctor]` hook registrations — from being
/// dead-code-eliminated. Mirrors `resume_hook::touch_resume_hook_module`;
/// without a live reference the linker may drop the whole module and silently
/// disable every broker refusal above.
pub fn touch_activation_hooks_module() {}
