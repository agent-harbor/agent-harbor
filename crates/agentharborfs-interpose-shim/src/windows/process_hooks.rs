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
//!      (`AGENTHARBORFS_INTERPOSE_DLL_LIST_GUID`) into the current process via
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
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use agentharborfs_proto::{Request, Response};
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

/// `{f0a8c3a4-5b7e-4d1c-9a3f-2e4d6f8b1c0a}` — agentharborfs-interpose-shim's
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

const AGENTHARBORFS_INTERPOSE_DLL_LIST_GUID: DetoursGuid = DetoursGuid {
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
static MATERIALIZED_EXEC_COUNTER: AtomicU64 = AtomicU64::new(0);
static SEARCH_PATH_MATERIALIZED_EXECUTABLES: OnceLock<
    Mutex<Vec<RememberedMaterializedExecutable>>,
> = OnceLock::new();
const MATERIALIZED_ORIGINAL_EXE_ENV: &str = "AGENTHARBORFS_INTERPOSE_ORIGINAL_EXE";
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_FILE_NOT_FOUND: u32 = 2;

fn payload_dlls() -> &'static Option<Vec<CString>> {
    PAYLOAD_DLLS.get_or_init(load_payload_dlls)
}

/// Sibling-visible accessor for the DLL list, used by `resume_hook` to
/// force-inject into Cygwin/MSYS-forked children whose entry point
/// Detours' standard injection bypasses.
pub(super) fn payload_dlls_for_resume_inject() -> Option<&'static [CString]> {
    payload_dlls().as_deref()
}

/// Read the DLL list from our own payload (written during init).
/// Format: `n_dlls: u32` little-endian, followed by `n_dlls`
/// NUL-terminated ASCII strings.
fn load_payload_dlls() -> Option<Vec<CString>> {
    let mut cb_data: u32 = 0;
    let raw = unsafe { DetourFindPayloadEx(&AGENTHARBORFS_INTERPOSE_DLL_LIST_GUID, &mut cb_data) };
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
        fn GetModuleFileNameW(h_module: *mut c_void, lp_filename: *mut u16, n_size: u32) -> u32;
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
    let mut out =
        Vec::with_capacity(4 + dlls.iter().map(|c| c.as_bytes().len() + 1).sum::<usize>());
    out.extend_from_slice(&(dlls.len() as u32).to_le_bytes());
    for c in dlls {
        out.extend_from_slice(c.as_bytes_with_nul());
    }
    out
}

/// Build the `*mut *const i8` array Detours wants from the cached
/// `CString`s.  Returned `Vec` must outlive the
/// `DetourCreateProcessWithDlls*` call.
/// Read a NUL-terminated UTF-16 string from a Win32 LPCWSTR pointer (lossy).
/// Returns None if pointer is null. Capped at 32K chars to avoid runaway.
unsafe fn read_lpcwstr_lossy(p: *const u16) -> Option<String> {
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

/// Mutable variant — same semantics.
unsafe fn read_lpwstr_lossy(p: *mut u16) -> Option<String> {
    unsafe { read_lpcwstr_lossy(p as *const u16) }
}

unsafe fn read_cstr_lossy(p: *const i8) -> Option<String> {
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
    let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, len) };
    Some(String::from_utf8_lossy(bytes).into_owned())
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLastError() -> u32;
    fn GetCurrentDirectoryW(nBufferLength: u32, lpBuffer: *mut u16) -> u32;
    fn SetLastError(dwErrCode: u32);
    fn TerminateProcess(h_process: HANDLE, u_exit_code: u32) -> i32;
    fn ResumeThread(h_thread: HANDLE) -> u32;
    fn CloseHandle(h_object: HANDLE) -> i32;
}

/// `CREATE_SUSPENDED` (winbase.h). The process-creation hooks force this so
/// the § 5.8 architecture gate ([`super::process_arch`]) can inspect a child
/// before it runs — there must be no window in which an unconfinable child
/// executes.
const CREATE_SUSPENDED: u32 = 0x0000_0004;

/// The subset of `PROCESS_INFORMATION` (processthreadsapi.h) the gate reads
/// back after a suspended spawn. Layout-compatible with the caller's buffer,
/// which every `CreateProcess*` caller must supply.
#[repr(C)]
struct ProcessInformation {
    h_process: HANDLE,
    h_thread: HANDLE,
    dw_process_id: u32,
    dw_thread_id: u32,
}

/// Enforce the § 5.8 architecture gate on a child that a `CreateProcess*`
/// hook created **suspended** (with DLL injection attempted).
///
/// `spawn_result` is the raw return of the `DetourCreateProcessWithDlls*`
/// call; `lp_process_information` is the caller's `PROCESS_INFORMATION*`.
/// `caller_requested_suspended` records whether the *original* caller asked
/// for `CREATE_SUSPENDED` (in which case we must leave the child suspended
/// for it to resume) — the hooks always add the flag themselves for the
/// gate. `announce_inherited` is set when the child inherits handles
/// (`bInheritHandles=TRUE`) and runs the shim: this process's inheritable
/// workspace handles are then announced for it before it can run
/// (`super::passed_handles::announce_inherited_handles`), so they report
/// in the child what they report here (§ 5.8 "File identity").
///
/// Returns the value the hook must return to its caller:
///   * a confinable child is resumed (unless the caller wanted it suspended)
///     and `1` (success) is returned;
///   * an unconfinable child, an undetermined architecture, or a spawn that
///     already failed (Detours terminates on a cross-bitness injection
///     failure) is refused: the process is terminated, its handles closed,
///     the caller's `PROCESS_INFORMATION` zeroed, `ERROR_NOT_SUPPORTED` set,
///     and `0` returned.
///
/// # Safety
///
/// `lp_process_information` must point at the `PROCESS_INFORMATION` buffer
/// passed to the spawn call.
unsafe fn enforce_child_arch_gate(
    spawn_result: i32,
    lp_process_information: *mut c_void,
    caller_requested_suspended: bool,
    announce_inherited: bool,
    image: &str,
) -> i32 {
    use super::process_arch::{ChildArch, ERROR_NOT_SUPPORTED, classify_process};

    if spawn_result == 0 {
        // The child was not created. Two cases funnel here and both are
        // already fail-closed: a cross-bitness injection failure (Detours
        // creates the child suspended, fails to inject, TerminateProcess()es
        // it and returns FALSE), or an ordinary creation failure (bad path,
        // access denied, …). We do NOT overwrite the error — the caller's
        // `GetLastError` is the more informative one (e.g. `ERROR_BAD_EXE_FORMAT`
        // for a mismatched image, `ERROR_FILE_NOT_FOUND` for a missing one) —
        // and only log so the refusal is diagnosable.
        let gle = unsafe { GetLastError() };
        super::log::log_line(&format!(
            "process gate: child not created image={image} gle={gle} \
             — if this is a cross-architecture image (e.g. a 32-bit tool on x64) \
             the shim DLL could not be injected and the child was refused"
        ));
        return 0;
    }

    if lp_process_information.is_null() {
        // A well-formed CreateProcess* caller always supplies this buffer;
        // without it we cannot inspect the child. Do not silently pass an
        // uninspectable child through — but we also cannot terminate what we
        // cannot name, so leave the (already-created) result as-is and log.
        super::log::log_line(&format!(
            "process gate: cannot inspect child (null PROCESS_INFORMATION) image={image}"
        ));
        return spawn_result;
    }

    let pi = unsafe { &mut *(lp_process_information as *mut ProcessInformation) };
    let verdict = unsafe { classify_process(pi.h_process) };
    if verdict.is_confinable() {
        if announce_inherited {
            super::passed_handles::announce_inherited_handles(pi.dw_process_id);
        }
        if !caller_requested_suspended {
            unsafe { ResumeThread(pi.h_thread) };
        }
        return spawn_result;
    }

    let reason = match verdict {
        ChildArch::Foreign(label, machine) => {
            format!("foreign architecture {label} (0x{machine:04x})")
        }
        ChildArch::Undetermined(gle) => {
            format!("architecture undetermined (IsWow64Process2 gle={gle})")
        }
        ChildArch::Confinable => unreachable!("confinable handled above"),
    };
    super::log::log_line(&format!(
        "process gate: REFUSED image={image} reason={reason} pid={} \
         — Windows cannot load this build's shim DLL into it, so it would run \
         with neither the interpose hooks nor the § 5.8 device map and could \
         write to the host workspace; terminating it before it runs",
        pi.dw_process_id
    ));
    unsafe {
        TerminateProcess(pi.h_process, ERROR_NOT_SUPPORTED);
        CloseHandle(pi.h_thread);
        CloseHandle(pi.h_process);
    }
    pi.h_process = std::ptr::null_mut();
    pi.h_thread = std::ptr::null_mut();
    pi.dw_process_id = 0;
    pi.dw_thread_id = 0;
    unsafe { SetLastError(ERROR_NOT_SUPPORTED) };
    0
}

/// `ERROR_ACCESS_DENIED` (winerror.h): the Win32 error a refused broker launch
/// reports. A blocked launch looks like a permission denial, which every
/// spawner already handles.
const ERROR_ACCESS_DENIED: u32 = 5;

/// Resolve the image a `CreateProcess*` call will launch, for the § 2.1 broker
/// defense-in-depth check: the explicit application name when supplied,
/// otherwise the first (possibly quoted) token of the command line.
fn launch_image_name(app: Option<&str>, cmd: Option<&str>) -> Option<String> {
    if let Some(a) = app {
        if !a.trim().is_empty() {
            return Some(a.to_string());
        }
    }
    let cmd = cmd?.trim_start();
    if let Some(rest) = cmd.strip_prefix('"') {
        let end = rest.find('"')?;
        Some(rest[..end].to_string())
    } else {
        Some(cmd.split_whitespace().next()?.to_string())
    }
}

/// § 2.1 broker defense-in-depth: refuse to launch a pure out-of-process
/// activation CLI (`wmic.exe`, `schtasks.exe`, `sc.exe`, `at.exe`). Returns the
/// value the hook must produce (`Some(0)`, having zeroed the caller's
/// `PROCESS_INFORMATION` and set `ERROR_ACCESS_DENIED`), or `None` when the
/// launch is allowed and the hook should proceed normally.
///
/// Belt-and-suspenders: those tools are ordinarily injected and their internal
/// activation is refused by the COM/SCM hooks in `super::activation_hooks`;
/// this layer also covers the case where one is reached without its client-side
/// hook firing (e.g. a hypothetical injection gap). General-purpose
/// interpreters are deliberately NOT in the list — they are covered by the
/// client-API chokepoint, not a launch ban (see `ah_win_image::activation_policy`).
///
/// # Safety
/// `lp_process_information` must be null or point at the caller's
/// `PROCESS_INFORMATION` buffer.
unsafe fn refuse_broker_launcher(
    api: &str,
    app: Option<&str>,
    cmd: Option<&str>,
    lp_process_information: *mut c_void,
) -> Option<i32> {
    // Unconditional: there is deliberately no in-process switch that turns
    // this off (see `super::activation_hooks`, "No opt-out, by design").
    let image = launch_image_name(app, cmd)?;
    let broker_exe = ah_win_image::activation_policy::is_broker_launcher_exe(&image)?;
    super::log::log_line(&format!(
        "broker gate: REFUSED {api} of {broker_exe} (image={image}) — a pure \
         out-of-process activation CLI whose work runs in an unconfined broker \
         (WMI / Task Scheduler / SCM); returning ERROR_ACCESS_DENIED"
    ));
    if !lp_process_information.is_null() {
        let pi = unsafe { &mut *(lp_process_information as *mut ProcessInformation) };
        pi.h_process = std::ptr::null_mut();
        pi.h_thread = std::ptr::null_mut();
        pi.dw_process_id = 0;
        pi.dw_thread_id = 0;
    }
    unsafe { SetLastError(ERROR_ACCESS_DENIED) };
    Some(0)
}

fn win32_current_directory_string() -> Option<String> {
    let needed = unsafe { GetCurrentDirectoryW(0, std::ptr::null_mut()) };
    if needed == 0 {
        return None;
    }
    let mut buf = vec![0u16; needed as usize];
    let len = unsafe { GetCurrentDirectoryW(needed, buf.as_mut_ptr()) };
    if len == 0 || len >= needed {
        return None;
    }
    buf.truncate(len as usize);
    String::from_utf16(&buf).ok()
}

fn wide_nul_from_string(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn shell_pwd_to_windows_path(path: &str) -> Option<String> {
    let path = path.trim();
    if path.is_empty() {
        return None;
    }

    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some(path.replace('/', "\\"));
    }

    if let Some(rest) = path.strip_prefix("//") {
        return Some(format!(r"\\{}", rest.replace('/', "\\")));
    }

    if bytes.len() >= 2
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && (bytes.len() == 2 || bytes[2] == b'/')
    {
        let drive = bytes[1].to_ascii_uppercase() as char;
        let rest = if bytes.len() > 3 { &path[3..] } else { "" };
        return if rest.is_empty() {
            Some(format!(r"{drive}:\"))
        } else {
            Some(format!(r"{drive}:\{}", rest.replace('/', "\\")))
        };
    }

    if let Some(rest) = path.strip_prefix("/cygdrive/") {
        let mut parts = rest.splitn(2, '/');
        let drive = parts.next()?;
        let drive_byte = drive.as_bytes().first().copied()?;
        if drive.len() == 1 && drive_byte.is_ascii_alphabetic() {
            let drive = drive_byte.to_ascii_uppercase() as char;
            let rest = parts.next().unwrap_or("");
            return if rest.is_empty() {
                Some(format!(r"{drive}:\"))
            } else {
                Some(format!(r"{drive}:\{}", rest.replace('/', "\\")))
            };
        }
    }

    None
}

fn logical_current_directory_from_pwd() -> Option<String> {
    let pwd = std::env::var("PWD").ok()?;
    let cwd = shell_pwd_to_windows_path(&pwd)?;
    super::workspace_absolute(&cwd)
}

fn materialized_process_current_directory_string() -> Option<String> {
    // MSYS2/Cygwin can spawn native PE images while their Win32 CWD points at
    // a temp/helper directory; PWD is the shell's logical directory and is the
    // one relative probes in the child must observe.
    logical_current_directory_from_pwd().or_else(win32_current_directory_string)
}

fn inherited_logical_current_directory(
    explicit_current_directory: Option<&str>,
    prefer_pwd_for_null: bool,
) -> Option<String> {
    if let Some(explicit) = explicit_current_directory.filter(|cwd| !cwd.trim().is_empty()) {
        if let Some(logical) = super::workspace_absolute(explicit) {
            return Some(logical);
        }
    }

    if let Ok(logical) = std::env::var(super::ENV_INTERPOSE_LOGICAL_CWD) {
        if let Some(logical) = super::workspace_absolute(&logical) {
            return Some(logical);
        }
    }

    if prefer_pwd_for_null {
        logical_current_directory_from_pwd().or_else(|| {
            win32_current_directory_string().and_then(|cwd| super::workspace_absolute(&cwd))
        })
    } else {
        win32_current_directory_string()
            .and_then(|cwd| super::workspace_absolute(&cwd))
            .or_else(logical_current_directory_from_pwd)
    }
}

/// Whether a child must be started in the **backstore** copy of its logical
/// current directory, rather than in the logical (workspace) directory.
///
/// Only when this process is not covered by the § 5.8 device map. Without
/// the map, a directory that exists only in the overlay does not exist on
/// the host, so `CreateProcess` could not start the child there at all; the
/// backstore copy is a real directory that stands for it (and
/// `backstore_names` answers `GetCurrentDirectory` with the logical path).
///
/// With the map bound, the child inherits the map at creation (a process's
/// device map is copied from its creator), so the logical spelling resolves
/// into the branch and is the right directory — and the backstore spelling
/// is actively wrong: through the map it is a read-only view of an outside
/// directory, so creating it failed with `ERROR_ACCESS_DENIED` on every
/// spawn (7 adapter operations each — 5 005 of a Nim bootstrap's,
/// attributed by the escape census to "unhooked" traffic), and when it
/// existed the child's current directory — which `GetCurrentDirectoryW`,
/// relative opens and every `getcwd` report — was a backstore path (the
/// 2026-09-23 census's `.git\config` / `tmp_pack_*` / `*.gch` rows, from
/// children of MSYS2 processes that had not bound the map).
fn child_needs_backstore_cwd(bind_status: super::DeviceMapBindStatus) -> bool {
    bind_status != super::DeviceMapBindStatus::Bound
}

fn backstore_current_directory_for_child(logical_cwd: &str) -> Option<String> {
    if !child_needs_backstore_cwd(super::device_map_bind_status()) {
        return None;
    }
    let physical = super::workspace_to_backstore_path(logical_cwd)?;
    if physical.eq_ignore_ascii_case(logical_cwd) {
        return None;
    }

    let workspace_root = std::env::var("AGENTHARBORFS_INTERPOSE_WORKDIR").ok()?;
    if logical_cwd
        .trim_end_matches(['\\', '/'])
        .eq_ignore_ascii_case(workspace_root.trim_end_matches(['\\', '/']))
    {
        return None;
    }

    if let Err(err) = std::fs::create_dir_all(&physical) {
        if super::log::is_enabled() {
            super::log::log_line(&format!(
                "failed to create backstore cwd {physical:?}: {err}"
            ));
        }
        return None;
    }
    Some(physical)
}

fn materialized_process_current_directory_wide_nul() -> Option<Vec<u16>> {
    materialized_process_current_directory_string().map(|cwd| wide_nul_from_string(&cwd))
}

fn materialized_process_current_directory_cstring() -> Option<CString> {
    CString::new(materialized_process_current_directory_string()?).ok()
}

fn materialized_original_exe_from_env() -> Option<String> {
    let path = std::env::var(MATERIALIZED_ORIGINAL_EXE_ENV).ok()?;
    if path.trim().is_empty() {
        return None;
    }
    super::workspace_absolute(&path)
}

fn write_wide_result_to_buffer(value: &str, output: *mut u16, capacity: u32) -> u32 {
    if output.is_null() || capacity == 0 {
        unsafe { SetLastError(ERROR_INSUFFICIENT_BUFFER) };
        return 0;
    }

    let wide: Vec<u16> = value.encode_utf16().collect();
    let capacity = capacity as usize;
    if wide.len() >= capacity {
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), output, capacity);
            SetLastError(ERROR_INSUFFICIENT_BUFFER);
        }
        capacity as u32
    } else {
        unsafe {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), output, wide.len());
            *output.add(wide.len()) = 0;
        }
        wide.len() as u32
    }
}

fn write_ansi_result_to_buffer(value: &str, output: *mut i8, capacity: u32) -> u32 {
    if output.is_null() || capacity == 0 {
        unsafe { SetLastError(ERROR_INSUFFICIENT_BUFFER) };
        return 0;
    }

    let bytes = value.as_bytes();
    let capacity = capacity as usize;
    if bytes.len() >= capacity {
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const i8, output, capacity);
            SetLastError(ERROR_INSUFFICIENT_BUFFER);
        }
        capacity as u32
    } else {
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const i8, output, bytes.len());
            *output.add(bytes.len()) = 0;
        }
        bytes.len() as u32
    }
}

fn wide_file_part_offset(value: &str) -> usize {
    let wide: Vec<u16> = value.encode_utf16().collect();
    wide.iter()
        .rposition(|ch| *ch == b'\\' as u16 || *ch == b'/' as u16)
        .map(|idx| idx + 1)
        .unwrap_or(0)
}

fn ansi_file_part_offset(value: &str) -> usize {
    value
        .as_bytes()
        .iter()
        .rposition(|ch| *ch == b'\\' || *ch == b'/')
        .map(|idx| idx + 1)
        .unwrap_or(0)
}

fn write_search_path_wide_result_to_buffer(
    value: &str,
    output: *mut u16,
    capacity: u32,
    file_part: *mut *mut u16,
) -> u32 {
    let wide: Vec<u16> = value.encode_utf16().collect();
    let required = wide.len().saturating_add(1);
    let capacity = capacity as usize;

    if output.is_null() || capacity < required {
        unsafe {
            if !file_part.is_null() {
                *file_part = std::ptr::null_mut();
            }
            SetLastError(ERROR_INSUFFICIENT_BUFFER);
        }
        return required as u32;
    }

    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), output, wide.len());
        *output.add(wide.len()) = 0;
        if !file_part.is_null() {
            *file_part = output.add(wide_file_part_offset(value));
        }
    }
    wide.len() as u32
}

fn write_search_path_ansi_result_to_buffer(
    value: &str,
    output: *mut i8,
    capacity: u32,
    file_part: *mut *mut i8,
) -> u32 {
    let bytes = value.as_bytes();
    let required = bytes.len().saturating_add(1);
    let capacity = capacity as usize;

    if output.is_null() || capacity < required {
        unsafe {
            if !file_part.is_null() {
                *file_part = std::ptr::null_mut();
            }
            SetLastError(ERROR_INSUFFICIENT_BUFFER);
        }
        return required as u32;
    }

    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const i8, output, bytes.len());
        *output.add(bytes.len()) = 0;
        if !file_part.is_null() {
            *file_part = output.add(ansi_file_part_offset(value));
        }
    }
    bytes.len() as u32
}

fn should_inject_current_directory(
    materialized_app: bool,
    current_directory_is_null: bool,
) -> bool {
    materialized_app && current_directory_is_null
}

fn send_daemon_request(request: Request) -> Option<Result<Response, String>> {
    if !super::ensure_connected() {
        return None;
    }
    let conn = super::connection()?;
    let result = conn.lock().unwrap().send_request(request);
    Some(result)
}

fn is_absolute_or_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('\\')
        || path.starts_with('/')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

fn extract_executable_token(command_line: &str) -> Option<String> {
    let trimmed = command_line.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let token = &rest[..end];
        if token.is_empty() {
            None
        } else {
            Some(token.to_string())
        }
    } else {
        let end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
        let token = &trimmed[..end];
        if token.is_empty() {
            None
        } else {
            Some(token.to_string())
        }
    }
}

fn executable_candidate(
    application_name: Option<&str>,
    command_line: Option<&str>,
) -> Option<String> {
    application_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| command_line.and_then(extract_executable_token))
}

fn resolve_process_path(candidate: &str, current_directory: Option<&str>) -> Option<String> {
    let candidate = candidate.trim();
    if candidate.is_empty() {
        return None;
    }

    let candidate_path = Path::new(candidate);
    if is_absolute_or_drive_path(candidate) {
        Some(candidate.to_string())
    } else if let Some(cwd) = current_directory.filter(|s| !s.is_empty()) {
        Some(PathBuf::from(cwd).join(candidate_path).to_string_lossy().to_string())
    } else {
        super::canonicalize_for_daemon(candidate)
    }
}

fn resolve_executable_path(candidate: &str, current_directory: Option<&str>) -> Option<String> {
    let resolved = resolve_process_path(candidate, current_directory)?;
    super::workspace_absolute(&resolved)
}

fn resolve_executable_candidate(
    application_name: Option<&str>,
    command_line: Option<&str>,
    current_directory: Option<&str>,
) -> Option<String> {
    let candidate = executable_candidate(application_name, command_line)?;
    resolve_executable_path(&candidate, current_directory)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExecutableMaterializationCandidate {
    path: String,
    force_exe_suffix: bool,
    require_pe_magic: bool,
}

fn has_exe_extension(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("exe"))
        .unwrap_or(false)
}

fn has_any_extension(path: &str) -> bool {
    Path::new(path).extension().is_some()
}

fn executable_materialization_candidates(path: &str) -> Vec<ExecutableMaterializationCandidate> {
    if has_exe_extension(path) {
        return vec![ExecutableMaterializationCandidate {
            path: path.to_string(),
            force_exe_suffix: false,
            require_pe_magic: false,
        }];
    }

    if has_any_extension(path) {
        return Vec::new();
    }

    vec![
        ExecutableMaterializationCandidate {
            path: path.to_string(),
            force_exe_suffix: true,
            require_pe_magic: true,
        },
        ExecutableMaterializationCandidate {
            path: format!("{path}.exe"),
            force_exe_suffix: false,
            require_pe_magic: false,
        },
    ]
}

fn materialized_exec_path(original_path: &str, force_exe_suffix: bool) -> Result<PathBuf, String> {
    let mut base = Path::new(original_path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("agentharborfs-exec.exe")
        .to_string();
    if force_exe_suffix && !has_exe_extension(&base) {
        base.push_str(".exe");
    }

    materialized_exec_path_for_base(&base, materialization_temp_roots())
}

fn materialized_exec_path_for_base(
    base: &str,
    temp_roots: impl IntoIterator<Item = PathBuf>,
) -> Result<PathBuf, String> {
    let mut errors = Vec::new();
    for temp_root in temp_roots {
        let dir = temp_root.join(format!(
            "agentharborfs-interpose-exec-{}",
            std::process::id()
        ));
        match std::fs::create_dir_all(&dir) {
            Ok(()) => {
                let seq = MATERIALIZED_EXEC_COUNTER.fetch_add(1, Ordering::Relaxed);
                return Ok(dir.join(format!("{seq}-{base}")));
            }
            Err(err) => errors.push(format!("{}: {}", dir.display(), err)),
        }
    }

    Err(format!(
        "failed to create materialization dir in any temp root: {}",
        errors.join("; ")
    ))
}

fn materialization_temp_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    push_unique_path(&mut roots, std::env::temp_dir());
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        push_unique_path(&mut roots, PathBuf::from(local_app_data).join("Temp"));
    }
    if let Some(local_app_data_temp) = known_local_app_data_temp_root() {
        push_unique_path(&mut roots, local_app_data_temp);
    }
    if let Some(user_profile) = std::env::var_os("USERPROFILE") {
        push_unique_path(
            &mut roots,
            PathBuf::from(user_profile).join("AppData").join("Local").join("Temp"),
        );
    }
    roots
}

fn known_local_app_data_temp_root() -> Option<PathBuf> {
    // `std::env::temp_dir()` can degrade to `C:\Windows` when MSYS2
    // children strip TEMP/TMP from the environment.  The Known Folder
    // API gives us the user's local app-data directory without relying
    // on those environment variables.
    const FOLDERID_LOCAL_APP_DATA: DetoursGuid = DetoursGuid {
        data1: 0xf1b32785,
        data2: 0x6fba,
        data3: 0x4fcf,
        data4: [0x9d, 0x55, 0x7b, 0x8e, 0x7f, 0x15, 0x70, 0x91],
    };

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetKnownFolderPath(
            rfid: *const DetoursGuid,
            dwFlags: u32,
            hToken: HANDLE,
            ppszPath: *mut *mut u16,
        ) -> i32;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoTaskMemFree(pv: *const c_void);
    }

    let mut raw_path: *mut u16 = std::ptr::null_mut();
    let hr = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_LOCAL_APP_DATA,
            0,
            std::ptr::null_mut(),
            &mut raw_path,
        )
    };
    if hr != 0 || raw_path.is_null() {
        return None;
    }

    let path = unsafe { read_lpcwstr_lossy(raw_path as *const u16) }
        .map(|path| PathBuf::from(path).join("Temp"));
    unsafe { CoTaskMemFree(raw_path as *const c_void) };
    path
}

fn push_unique_path(paths: &mut Vec<PathBuf>, candidate: PathBuf) {
    let normalized = candidate.to_string_lossy().replace('/', "\\").to_lowercase();
    if !paths
        .iter()
        .any(|path| path.to_string_lossy().replace('/', "\\").to_lowercase() == normalized)
    {
        paths.push(candidate);
    }
}

fn materialize_candidate(
    candidate: &ExecutableMaterializationCandidate,
) -> Result<PathBuf, String> {
    let request = Request::fd_open(candidate.path.clone(), 0, 0o755);
    let response =
        send_daemon_request(request).ok_or_else(|| "daemon connection unavailable".to_string())?;
    let handle = match response {
        Ok(Response::FdOpenWindows(resp)) => resp.handle as usize as HANDLE,
        Ok(Response::Error(err)) => {
            let message = String::from_utf8_lossy(&err.error);
            return Err(format!(
                "daemon returned error code={:?} message={}",
                err.code, message
            ));
        }
        Ok(other) => return Err(format!("unexpected daemon response: {other:?}")),
        Err(err) => return Err(err),
    };

    let copy_result = (|| -> std::io::Result<PathBuf> {
        use std::io::{Read as _, Write as _};
        use std::os::windows::io::FromRawHandle as _;

        let mut input = unsafe { std::fs::File::from_raw_handle(handle as *mut c_void) };
        let out_path = materialized_exec_path(&candidate.path, candidate.force_exe_suffix)
            .map_err(std::io::Error::other)?;
        let mut output = std::fs::File::create(&out_path)?;
        let mut buf = [0u8; 64 * 1024];
        let mut prefix = Vec::with_capacity(2);
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if candidate.require_pe_magic && prefix.len() < 2 {
                let needed = 2 - prefix.len();
                prefix.extend_from_slice(&buf[..n.min(needed)]);
            }
            output.write_all(&buf[..n])?;
        }
        if candidate.require_pe_magic && prefix.as_slice() != b"MZ" {
            drop(output);
            let _ = std::fs::remove_file(&out_path);
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "extensionless executable candidate is not a PE image",
            ));
        }
        output.flush()?;
        Ok(out_path)
    })();

    copy_result.map_err(|err| err.to_string())
}

#[derive(Debug, Clone)]
struct MaterializedExecutable {
    original_path: String,
    materialized_path: PathBuf,
}

#[derive(Debug, Clone)]
struct RememberedMaterializedExecutable {
    normalized_materialized_path: String,
    original_path: String,
}

fn normalized_materialized_lookup_path(path: &str) -> String {
    super::canonicalize_for_daemon(path)
        .unwrap_or_else(|| path.to_string())
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn remembered_search_path_materializations() -> &'static Mutex<Vec<RememberedMaterializedExecutable>>
{
    SEARCH_PATH_MATERIALIZED_EXECUTABLES.get_or_init(|| Mutex::new(Vec::new()))
}

fn remember_search_path_materialization(materialized: &MaterializedExecutable) {
    let entry = RememberedMaterializedExecutable {
        normalized_materialized_path: normalized_materialized_lookup_path(
            &materialized.materialized_path.to_string_lossy(),
        ),
        original_path: materialized.original_path.clone(),
    };
    if let Ok(mut entries) = remembered_search_path_materializations().lock() {
        entries.push(entry);
    }
}

fn remembered_search_path_original(
    candidate: &str,
    current_directory: Option<&str>,
) -> Option<String> {
    let resolved = resolve_process_path(candidate, current_directory)?;
    let normalized = normalized_materialized_lookup_path(&resolved);
    let entries = remembered_search_path_materializations().lock().ok()?;
    entries
        .iter()
        .rev()
        .find(|entry| entry.normalized_materialized_path == normalized)
        .map(|entry| entry.original_path.clone())
}

fn materialize_workspace_executable(original_path: &str) -> Option<MaterializedExecutable> {
    let candidates = executable_materialization_candidates(original_path);
    if candidates.is_empty() {
        return None;
    }

    for candidate in &candidates {
        match materialize_candidate(candidate) {
            Ok(out_path) => {
                log_hook_str(
                    "CreateProcess",
                    Some(&candidate.path),
                    Some(&out_path.to_string_lossy()),
                    "ExecMaterialize",
                    Outcome::Ok,
                );
                return Some(MaterializedExecutable {
                    original_path: candidate.path.clone(),
                    materialized_path: out_path,
                });
            }
            Err(err) => {
                if super::log_enabled() {
                    super::log::log_line(&format!(
                        "ExecMaterialize failed path={} error={}",
                        candidate.path, err
                    ));
                }
                log_hook_str(
                    "CreateProcess",
                    Some(&candidate.path),
                    None,
                    "ExecMaterialize",
                    Outcome::Error(1),
                );
                continue;
            }
        }
    }

    log_hook_str(
        "CreateProcess",
        Some(original_path),
        None,
        "ExecMaterialize",
        Outcome::Error(1),
    );
    None
}

struct MaterializedExecutableW {
    original_path: String,
    application_name: Vec<u16>,
}

fn maybe_materialize_executable_w(
    application_name: Option<&str>,
    command_line: Option<&str>,
    current_directory: Option<&str>,
) -> Option<MaterializedExecutableW> {
    if let Some(candidate) = executable_candidate(application_name, command_line) {
        if let Some(original_path) = remembered_search_path_original(&candidate, current_directory)
        {
            let resolved_materialized = resolve_process_path(&candidate, current_directory)?;
            use std::os::windows::ffi::OsStrExt as _;
            return Some(MaterializedExecutableW {
                original_path,
                application_name: Path::new(&resolved_materialized)
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect(),
            });
        }
    }

    let workspace_exe =
        resolve_executable_candidate(application_name, command_line, current_directory)?;
    let materialized = materialize_workspace_executable(&workspace_exe)?;
    use std::os::windows::ffi::OsStrExt as _;
    Some(MaterializedExecutableW {
        original_path: materialized.original_path,
        application_name: materialized
            .materialized_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect(),
    })
}

struct MaterializedExecutableA {
    application_name: CString,
}

fn maybe_materialize_executable_a(
    application_name: Option<&str>,
    command_line: Option<&str>,
    current_directory: Option<&str>,
) -> Option<MaterializedExecutableA> {
    if let Some(candidate) = executable_candidate(application_name, command_line) {
        if remembered_search_path_original(&candidate, current_directory).is_some() {
            let resolved_materialized = resolve_process_path(&candidate, current_directory)?;
            return Some(MaterializedExecutableA {
                application_name: CString::new(resolved_materialized.as_bytes()).ok()?,
            });
        }
    }

    let workspace_exe =
        resolve_executable_candidate(application_name, command_line, current_directory)?;
    let materialized = materialize_workspace_executable(&workspace_exe)?;
    Some(MaterializedExecutableA {
        application_name: CString::new(materialized.materialized_path.to_string_lossy().as_bytes())
            .ok()?,
    })
}

fn path_has_directory_component(path: &str) -> bool {
    is_absolute_or_drive_path(path) || path.contains('\\') || path.contains('/')
}

fn search_path_file_name_variants(file_name: &str, extension: Option<&str>) -> Vec<String> {
    let file_name = file_name.trim();
    if file_name.is_empty() {
        return Vec::new();
    }

    if has_any_extension(file_name) {
        return vec![file_name.to_string()];
    }

    match extension.map(str::trim).filter(|ext| !ext.is_empty()) {
        Some(ext) if ext.eq_ignore_ascii_case(".exe") => {
            vec![format!("{file_name}{ext}")]
        }
        Some(_) => Vec::new(),
        None => vec![file_name.to_string()],
    }
}

fn split_search_path_list(path_list: &str) -> impl Iterator<Item = &str> {
    path_list.split(';').map(str::trim)
}

fn search_path_directory_candidates(
    path_list: Option<&str>,
    current_directory: Option<&str>,
) -> Vec<String> {
    let mut dirs = Vec::new();
    if let Some(path_list) = path_list {
        for raw_dir in split_search_path_list(path_list) {
            if raw_dir.is_empty() {
                if let Some(cwd) = current_directory {
                    dirs.push(cwd.to_string());
                }
            } else if is_absolute_or_drive_path(raw_dir) {
                dirs.push(raw_dir.to_string());
            } else if let Some(cwd) = current_directory {
                dirs.push(PathBuf::from(cwd).join(raw_dir).to_string_lossy().to_string());
            }
        }
    } else {
        if let Some(cwd) = current_directory {
            dirs.push(cwd.to_string());
        }
        if let Some(path_env) = std::env::var_os("PATH") {
            for raw_dir in split_search_path_list(&path_env.to_string_lossy()) {
                if raw_dir.is_empty() {
                    continue;
                }
                if is_absolute_or_drive_path(raw_dir) {
                    dirs.push(raw_dir.to_string());
                } else if let Some(cwd) = current_directory {
                    dirs.push(PathBuf::from(cwd).join(raw_dir).to_string_lossy().to_string());
                }
            }
        }
    }
    dirs
}

fn search_path_executable_candidates(
    path_list: Option<&str>,
    file_name: &str,
    extension: Option<&str>,
    current_directory: Option<&str>,
) -> Vec<String> {
    let variants = search_path_file_name_variants(file_name, extension);
    if variants.is_empty() {
        return Vec::new();
    }

    let mut candidates = Vec::new();
    if path_has_directory_component(file_name) {
        for variant in variants {
            if let Some(resolved) = resolve_process_path(&variant, current_directory) {
                candidates.push(resolved);
            }
        }
    } else {
        for dir in search_path_directory_candidates(path_list, current_directory) {
            for variant in &variants {
                candidates.push(PathBuf::from(&dir).join(variant).to_string_lossy().to_string());
            }
        }
    }

    let mut seen = Vec::<String>::new();
    candidates
        .into_iter()
        .filter(|candidate| {
            let normalized = candidate.replace('/', "\\").to_lowercase();
            if seen.iter().any(|existing| existing == &normalized) {
                false
            } else {
                seen.push(normalized);
                true
            }
        })
        .collect()
}

fn materialize_search_path_executable(
    path_list: Option<&str>,
    file_name: &str,
    extension: Option<&str>,
) -> Option<MaterializedExecutable> {
    let current_directory =
        inherited_logical_current_directory(None, false).or_else(win32_current_directory_string);
    for candidate in search_path_executable_candidates(
        path_list,
        file_name,
        extension,
        current_directory.as_deref(),
    ) {
        let workspace_exe = match super::workspace_absolute(&candidate) {
            Some(path) => path,
            None => continue,
        };
        if let Some(materialized) = materialize_workspace_executable(&workspace_exe) {
            remember_search_path_materialization(&materialized);
            return Some(materialized);
        }
    }
    None
}

fn binary_type_current_directory() -> Option<String> {
    inherited_logical_current_directory(None, false).or_else(win32_current_directory_string)
}

fn resolve_binary_type_application_path(
    application_name: &str,
    current_directory: Option<&str>,
) -> Option<String> {
    resolve_process_path(application_name, current_directory)
}

fn resolve_binary_type_application(application_name: &str) -> Option<String> {
    let current_directory = binary_type_current_directory();
    let resolved =
        resolve_binary_type_application_path(application_name, current_directory.as_deref())?;
    super::workspace_absolute(&resolved)
}

fn materialize_binary_type_application(application_name: &str) -> Option<MaterializedExecutable> {
    let workspace_exe = resolve_binary_type_application(application_name)?;
    materialize_workspace_executable(&workspace_exe)
}

fn dll_ptr_vec(dlls: &[CString]) -> Vec<*const i8> {
    dlls.iter().map(|c| c.as_ptr()).collect()
}

/// Environment variables that propagate to all shim-injected children.
/// These configure the shim's daemon endpoint, workspace root, and
/// fail-fast / logging modes.  MSYS2 / Cygwin processes construct their
/// own environment blocks when spawning children and may strip Win32 vars
/// that aren't on their allowlist; we re-inject these into every
/// `CreateProcessW` invocation so every shim instance — including
/// grandchildren spawned via MSYS2 bash — sees them.
const PROPAGATED_ENV_VARS: &[&str] = &[
    "AGENTHARBORFS_INTERPOSE_PIPE",
    "AGENTHARBORFS_INTERPOSE_WORKDIR",
    super::ENV_INTERPOSE_BACKSTORE,
    "AGENTHARBORFS_INTERPOSE_FAIL_FAST",
    "AGENTHARBORFS_INTERPOSE_LOG",
    // Per-process log-file directory.  Must propagate for the same
    // MSYS2-env-strip reason as the entries below: the whole point of the
    // per-process sink is that EVERY process in the tree writes its own
    // file, so a grandchild that loses this var would silently fall back
    // to the shared stderr pipe and re-introduce the interleaving the
    // directory sink exists to eliminate.
    super::log::ENV_INTERPOSE_LOG_DIR,
    "AGENTHARBORFS_CONTROL_PATH",
    // Milestone M3 (spec §5.2 row 5, `Blacklisted`): must be re-injected
    // into every shim-hosted child because MSYS2 / Cygwin bash strips
    // arbitrary Win32 env vars when spawning native Windows binaries
    // (`cat.exe`, `git.exe`, etc.).  Without this line the shim in the
    // grandchild (the process that actually opens the blacklisted
    // target — bash forks a subshell then execve's cat) sees
    // BLACKLIST_ROOTS empty at init time and every read falls through
    // to real NTFS, leaking the target's contents through the agent's
    // stdout (see `blacklisted_path_denies_read_and_does_not_leak_contents`
    // in `crates/ah-cli/tests/sandbox_path_classes.rs`).
    super::ENV_INTERPOSE_BLACKLIST,
    // Milestone M4 (spec §5.2 row 4, `WritableCarveout`): same MSYS2-
    // bash env-strip issue as blacklist — the grandchild's shim init
    // needs the carveout list to know which outside-workspace writes
    // to EXEMPT from the M4 write-deny.  Without this line, `touch`
    // to a `--mount-rw` target inside a `bash -c` command would be
    // wrongly denied by M4 (the shim in the exec'd `touch.exe` would
    // see CARVEOUT_ROOTS empty).
    super::ENV_INTERPOSE_CARVEOUT,
    // T8's per-file KBP fallback (`AgentHarborFS-Core-Testing.md`:19).
    // Same MSYS2-bash env-strip issue as the two above, and the same
    // consequence shape: without these, a grandchild that receives a
    // `FORWARDING_UNAVAILABLE` decline has no way to know a device map
    // exists, so it fails the open closed instead of satisfying it
    // through the mount. Observed exactly that way — `bash` satisfied the
    // fallback while the `od.exe` it spawned logged
    // `req=gate:no-kbp-env` and returned STATUS_NOT_SUPPORTED.
    //
    // Propagating a *permission* into a child is only safe because it is
    // not trusted on its own: before its first fallback the shim calls
    // `QueryDosDeviceW` and requires the drive to actually resolve to the
    // handed-over NT target in **its own** process (see
    // `super::kbp_fallback`). A grandchild that somehow lacks the device
    // map therefore still fails closed — the variable grants nothing by
    // itself.
    super::kbp_fallback::ENV_KBP_DRIVE,
    super::kbp_fallback::ENV_KBP_DEVICE,
    // § 5.8 safety net (`Local-Sandboxing-on-Windows.md`): the private DOS
    // device map is bound per process, by the shim's DLL entry point, from
    // the directory this variable names (`super::bind_private_device_map`),
    // because `NtSetInformationProcess(ProcessDeviceMap)` is not inherited.
    // Same MSYS2 env-strip issue as the entries above, and it was measured,
    // not inferred: with this line absent, an MSYS2 program run by a forked
    // `bash` (`sleep.exe`, `true.exe`, and in a Nim bootstrap every `sh`,
    // `sed`, `cp`, …) logged `device-map status … status=not-configured`
    // while the native `gcc.exe` beside it logged `bound` — i.e. the safety
    // net silently did not cover that whole class of process, and an
    // unhooked syscall there resolved the workspace drive to the HOST
    // volume.  See the 2026-09-23 entry in
    // `docs/AgentHarborFS-Overhead-Research-Log.md` and
    // `e2e_windows_sandbox_interpose_escape_census_leaves_nothing_unclassified`.
    //
    // Propagating it grants nothing a process could not already name: the
    // bind opens the directory with `DIRECTORY_TRAVERSE` only and the
    // launcher owns every object in it, so a child can use the map it was
    // meant to have and cannot alter it.
    ah_win_device_map::ENV_DEVICE_MAP_DIRECTORY,
    // Each redirected drive's pre-redirect volume identity.  Same MSYS2
    // env-strip issue, and two consumers depend on it in every process:
    // the path classifier's 8.3 short-name lookups (`super::short_names`),
    // which use it to ask the HOST volume rather than walk through the
    // device map into the AgentHarborFS adapter; and the § 5.10 volume-GUID
    // classification (`super::nt_device_path_to_dos_path`), without which a
    // process cannot recognise `\??\Volume{<workspace volume>}\…` as a
    // workspace path.  It describes drives; it grants nothing.
    ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES,
    // Spec § 5.2 row 2 (`OverlayBackedCache`): the same omission as the
    // blacklist and carve-out lists above had.  A grandchild that loses it
    // treats an `--overlay` root as ordinary read-only passthrough: its
    // writes there are denied and its reads miss the session's own
    // overlay writes.
    super::ENV_INTERPOSE_OVERLAY,
    // Session-owned drive-letter aliases (§ 1.2, Windows-Sandbox-
    // Transparency M5): the launcher's alias broker and its generation
    // counter.  Same MSYS2 env-strip issue: a `subst.exe` run from `bash`
    // that lost the pipe name would refuse its alias, and a grandchild that
    // lost the generation would never cache a drive letter.  Neither grants
    // anything — the broker serves only processes in the session's job.
    ah_win_device_map::alias::ENV_ALIAS_BROKER_PIPE,
    ah_win_device_map::alias::ENV_ALIAS_GENERATION,
];

/// Build a UTF-16 environment block (`KEY=VALUE\0KEY=VALUE\0\0`) that
/// starts from the caller-supplied block (or the current process env if
/// the caller passed NULL) and overlays the shim's propagated vars.
///
/// The returned `Vec<u16>` is double-NUL-terminated and may be passed
/// directly as `lpEnvironment` to a `CreateProcess` family call.  Returns
/// `None` if the caller asked for an ANSI environment block (low byte of
/// `dwCreationFlags`) — that path is rare and we leave it to the caller.
unsafe fn build_propagated_env_block(
    orig: *const c_void,
    unicode: bool,
    extra: &[(&str, &str)],
) -> Option<Vec<u16>> {
    if !unicode {
        // ANSI env handling is more annoying; skip for now.  If
        // a caller ever uses it we'll lose env propagation but the
        // child will still load the DLL via Detours.
        return None;
    }

    // 1. Read existing block (if any) into a Vec<(key, value)>.
    let mut entries: Vec<(String, String)> = Vec::new();
    if !orig.is_null() {
        let ptr = orig as *const u16;
        let mut idx = 0usize;
        loop {
            if unsafe { *ptr.add(idx) } == 0 {
                break;
            }
            // Read one entry up to the next NUL.
            let start = idx;
            while unsafe { *ptr.add(idx) } != 0 {
                idx += 1;
                if idx - start > 32_768 {
                    return None;
                }
            }
            let slice = unsafe { std::slice::from_raw_parts(ptr.add(start), idx - start) };
            let s = String::from_utf16_lossy(slice);
            if let Some(eq) = s.find('=') {
                entries.push((s[..eq].to_string(), s[eq + 1..].to_string()));
            }
            idx += 1; // skip the NUL terminator
        }
    } else {
        // Inherit current process env.
        for (k, v) in std::env::vars() {
            entries.push((k, v));
        }
    }

    // 2. Drop one-shot materialization metadata unless this child needs a
    // fresh value, then overlay each persistent propagated var with the value
    // from our process env.
    entries.retain(|(k, _)| {
        !k.eq_ignore_ascii_case(MATERIALIZED_ORIGINAL_EXE_ENV)
            && !k.eq_ignore_ascii_case(super::ENV_INTERPOSE_LOGICAL_CWD)
    });

    //    If our env doesn't have it, leave the entry alone (don't blank).
    for name in PROPAGATED_ENV_VARS {
        let our_value = match std::env::var_os(name) {
            Some(v) => v.to_string_lossy().into_owned(),
            None => continue,
        };
        // Remove any existing entry with this key (case-insensitive — Windows env is case-insensitive).
        entries.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        entries.push((name.to_string(), our_value));
    }

    for (name, value) in extra {
        entries.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        entries.push(((*name).to_string(), (*value).to_string()));
    }

    // 3. Serialise as UTF-16 with KEY=VALUE\0...\0\0 framing.
    let mut out: Vec<u16> = Vec::new();
    for (k, v) in entries {
        out.extend(k.encode_utf16());
        out.push(b'=' as u16);
        out.extend(v.encode_utf16());
        out.push(0);
    }
    out.push(0); // double-NUL terminator
    Some(out)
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
    unsafe fn GetModuleFileNameW(
        hModule: LpVoidMut,
        lpFilename: *mut u16,
        nSize: u32
    ) -> u32 => agentharborfs_GetModuleFileNameW {
        if hModule.is_null() {
            if let Some(original) = materialized_original_exe_from_env() {
                log_hook_str(
                    "GetModuleFileNameW",
                    Some(&original),
                    None,
                    "MaterializedOriginalExe",
                    Outcome::Ok,
                );
                return write_wide_result_to_buffer(&original, lpFilename, nSize);
            }
        }

        stackable_hooks::call_next!(hModule, lpFilename, nSize)
    }
}

stackable_hooks::hook! {
    unsafe fn GetModuleFileNameA(
        hModule: LpVoidMut,
        lpFilename: *mut i8,
        nSize: u32
    ) -> u32 => agentharborfs_GetModuleFileNameA {
        if hModule.is_null() {
            if let Some(original) = materialized_original_exe_from_env() {
                log_hook_str(
                    "GetModuleFileNameA",
                    Some(&original),
                    None,
                    "MaterializedOriginalExe",
                    Outcome::Ok,
                );
                return write_ansi_result_to_buffer(&original, lpFilename, nSize);
            }
        }

        stackable_hooks::call_next!(hModule, lpFilename, nSize)
    }
}

stackable_hooks::hook! {
    unsafe fn SearchPathW(
        lpPath: LpcwSTR,
        lpFileName: LpcwSTR,
        lpExtension: LpcwSTR,
        nBufferLength: u32,
        lpBuffer: *mut u16,
        lpFilePart: *mut *mut u16
    ) -> u32 => agentharborfs_SearchPathW {
        let path_list = unsafe { read_lpcwstr_lossy(lpPath) };
        let file_name = unsafe { read_lpcwstr_lossy(lpFileName) };
        let extension = unsafe { read_lpcwstr_lossy(lpExtension) };

        if let Some(file_name) = file_name.as_deref() {
            if let Some(materialized) = materialize_search_path_executable(
                path_list.as_deref(),
                file_name,
                extension.as_deref(),
            ) {
                let materialized_path = materialized.materialized_path.to_string_lossy();
                let result = write_search_path_wide_result_to_buffer(
                    &materialized_path,
                    lpBuffer,
                    nBufferLength,
                    lpFilePart,
                );
                log_hook_str(
                    "SearchPathW",
                    Some(file_name),
                    Some(&materialized_path),
                    "ExecMaterialize",
                    Outcome::Ok,
                );
                return result;
            }
        }

        stackable_hooks::call_next!(
            lpPath,
            lpFileName,
            lpExtension,
            nBufferLength,
            lpBuffer,
            lpFilePart
        )
    }
}

stackable_hooks::hook! {
    unsafe fn SearchPathA(
        lpPath: Lpcstr,
        lpFileName: Lpcstr,
        lpExtension: Lpcstr,
        nBufferLength: u32,
        lpBuffer: *mut i8,
        lpFilePart: *mut *mut i8
    ) -> u32 => agentharborfs_SearchPathA {
        let path_list = unsafe { read_cstr_lossy(lpPath) };
        let file_name = unsafe { read_cstr_lossy(lpFileName) };
        let extension = unsafe { read_cstr_lossy(lpExtension) };

        if let Some(file_name) = file_name.as_deref() {
            if let Some(materialized) = materialize_search_path_executable(
                path_list.as_deref(),
                file_name,
                extension.as_deref(),
            ) {
                let materialized_path = materialized.materialized_path.to_string_lossy();
                let result = write_search_path_ansi_result_to_buffer(
                    &materialized_path,
                    lpBuffer,
                    nBufferLength,
                    lpFilePart,
                );
                log_hook_str(
                    "SearchPathA",
                    Some(file_name),
                    Some(&materialized_path),
                    "ExecMaterialize",
                    Outcome::Ok,
                );
                return result;
            }
        }

        stackable_hooks::call_next!(
            lpPath,
            lpFileName,
            lpExtension,
            nBufferLength,
            lpBuffer,
            lpFilePart
        )
    }
}

stackable_hooks::hook! {
    unsafe fn GetBinaryTypeW(
        lpApplicationName: LpcwSTR,
        lpBinaryType: *mut u32
    ) -> i32 => agentharborfs_GetBinaryTypeW {
        let application_name = unsafe { read_lpcwstr_lossy(lpApplicationName) };
        if let Some(application_name) = application_name.as_deref() {
            if resolve_binary_type_application(application_name).is_some() {
                let materialized = match materialize_binary_type_application(application_name) {
                    Some(materialized) => materialized,
                    None => {
                        unsafe { SetLastError(ERROR_FILE_NOT_FOUND) };
                        log_hook_str(
                            "GetBinaryTypeW",
                            Some(application_name),
                            None,
                            "ExecMaterialize",
                            Outcome::Error(ERROR_FILE_NOT_FOUND),
                        );
                        return 0;
                    }
                };
                let materialized_path = materialized.materialized_path.to_string_lossy();
                let materialized_wide = wide_nul_from_string(&materialized_path);
                let result = stackable_hooks::call_next!(materialized_wide.as_ptr(), lpBinaryType);
                let outcome = if result == 0 {
                    Outcome::Error(unsafe { GetLastError() })
                } else {
                    Outcome::Ok
                };
                log_hook_str(
                    "GetBinaryTypeW",
                    Some(application_name),
                    Some(&materialized_path),
                    "ExecMaterialize",
                    outcome,
                );
                return result;
            }
        }

        stackable_hooks::call_next!(lpApplicationName, lpBinaryType)
    }
}

stackable_hooks::hook! {
    unsafe fn GetBinaryTypeA(
        lpApplicationName: Lpcstr,
        lpBinaryType: *mut u32
    ) -> i32 => agentharborfs_GetBinaryTypeA {
        let application_name = unsafe { read_cstr_lossy(lpApplicationName) };
        if let Some(application_name) = application_name.as_deref() {
            if resolve_binary_type_application(application_name).is_some() {
                let materialized = match materialize_binary_type_application(application_name) {
                    Some(materialized) => materialized,
                    None => {
                        unsafe { SetLastError(ERROR_FILE_NOT_FOUND) };
                        log_hook_str(
                            "GetBinaryTypeA",
                            Some(application_name),
                            None,
                            "ExecMaterialize",
                            Outcome::Error(ERROR_FILE_NOT_FOUND),
                        );
                        return 0;
                    }
                };
                let materialized_path = materialized.materialized_path.to_string_lossy();
                let materialized_ansi = match CString::new(materialized_path.as_bytes()) {
                    Ok(path) => path,
                    Err(_) => {
                        unsafe { SetLastError(ERROR_FILE_NOT_FOUND) };
                        return 0;
                    }
                };
                let result = stackable_hooks::call_next!(materialized_ansi.as_ptr(), lpBinaryType);
                let outcome = if result == 0 {
                    Outcome::Error(unsafe { GetLastError() })
                } else {
                    Outcome::Ok
                };
                log_hook_str(
                    "GetBinaryTypeA",
                    Some(application_name),
                    Some(&materialized_path),
                    "ExecMaterialize",
                    outcome,
                );
                return result;
            }
        }

        stackable_hooks::call_next!(lpApplicationName, lpBinaryType)
    }
}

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
    ) -> i32 => agentharborfs_CreateProcessW {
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
        let app_name = unsafe { read_lpcwstr_lossy(lpApplicationName) };
        let cmd_line = unsafe { read_lpwstr_lossy(lpCommandLine) };
        // § 2.1 broker defense-in-depth: refuse a pure out-of-process
        // activation CLI before spawning it (see `refuse_broker_launcher`).
        if let Some(rc) = unsafe {
            refuse_broker_launcher(
                "CreateProcessW",
                app_name.as_deref(),
                cmd_line.as_deref(),
                lpProcessInformation,
            )
        } {
            return rc;
        }
        let current_dir = unsafe { read_lpcwstr_lossy(lpCurrentDirectory) };
        let materialized_app = maybe_materialize_executable_w(
            app_name.as_deref(),
            cmd_line.as_deref(),
            current_dir.as_deref(),
        );
        let effective_application_name = materialized_app
            .as_ref()
            .map(|app| app.application_name.as_ptr())
            .unwrap_or(lpApplicationName);
        let logical_child_cwd =
            inherited_logical_current_directory(current_dir.as_deref(), materialized_app.is_some());
        let backstore_current_dir = logical_child_cwd
            .as_deref()
            .and_then(backstore_current_directory_for_child)
            .map(|cwd| wide_nul_from_string(&cwd));
        let materialized_current_dir = if backstore_current_dir.is_none()
            && should_inject_current_directory(materialized_app.is_some(), lpCurrentDirectory.is_null())
        {
            materialized_process_current_directory_wide_nul()
        } else {
            None
        };
        let effective_current_directory = backstore_current_dir
            .as_ref()
            .map(|dir| dir.as_ptr())
            .or_else(|| materialized_current_dir.as_ref().map(|dir| dir.as_ptr()))
            .unwrap_or(lpCurrentDirectory);

        // Inject AGENTHARBORFS_INTERPOSE_* into the child env block.  Required
        // because MSYS2 / Cygwin bash strips Win32 env vars not on their
        // allowlist when spawning children, so cat / git / etc. would
        // otherwise see AGENTHARBORFS_INTERPOSE_PIPE / WORKDIR as unset and
        // their shims would classify all paths as out-of-workspace.
        let unicode_env = (dwCreationFlags & 0x400 /* CREATE_UNICODE_ENVIRONMENT */) != 0
            || lpEnvironment.is_null();
        let mut extra_env = Vec::new();
        if let Some(app) = materialized_app.as_ref() {
            extra_env.push((MATERIALIZED_ORIGINAL_EXE_ENV, app.original_path.as_str()));
        }
        if backstore_current_dir.is_some() {
            if let Some(logical_cwd) = logical_child_cwd.as_ref() {
                extra_env.push((super::ENV_INTERPOSE_LOGICAL_CWD, logical_cwd.as_str()));
            }
        }
        let env_block =
            unsafe { build_propagated_env_block(lpEnvironment, unicode_env, &extra_env) };
        let env_ptr: *const c_void = match env_block.as_ref() {
            Some(blob) => blob.as_ptr() as *const c_void,
            None => lpEnvironment,
        };
        // Force CREATE_SUSPENDED so the § 5.8 architecture gate can inspect
        // the child before it runs (`super::process_arch`). A child the shim
        // cannot be injected into — every WOW64 (x86) image on x64, and every
        // ARM64/ARM64EC image — must be refused, not started: it would run
        // with neither the hooks nor the device map and could write to the
        // host workspace. `caller_requested_suspended` records the caller's
        // own intent so a legitimately-suspended launch is left suspended.
        let caller_requested_suspended = (dwCreationFlags & CREATE_SUSPENDED) != 0;
        let effective_flags = if env_block.is_some() {
            dwCreationFlags | 0x400 // ensure CREATE_UNICODE_ENVIRONMENT for our blob
        } else {
            dwCreationFlags
        } | CREATE_SUSPENDED;

        let detail = format!(
            "app={:?} cmdline={:?} materialized_app={} cwd_injected={} dlls={} flags=0x{:x} env_injected={}",
            app_name.as_deref().unwrap_or("<null>"),
            cmd_line.as_deref().unwrap_or("<null>"),
            materialized_app.is_some(),
            backstore_current_dir.is_some() || materialized_current_dir.is_some(),
            dll_ptrs.len(),
            effective_flags,
            env_block.is_some(),
        );
        log_hook_str(
            "CreateProcessW",
            Some(&detail),
            None,
            "ChildPropagate",
            Outcome::Ok,
        );
        let result = unsafe {
            DetourCreateProcessWithDllsW(
                effective_application_name,
                lpCommandLine,
                lpProcessAttributes,
                lpThreadAttributes,
                bInheritHandles,
                effective_flags,
                env_ptr,
                effective_current_directory,
                lpStartupInfo,
                lpProcessInformation,
                dll_ptrs.len() as u32,
                dll_ptrs.as_mut_ptr(),
                std::ptr::null(),
            )
        };
        if result == 0 && super::log::is_enabled() {
            let err = unsafe { GetLastError() };
            super::log::log_line(&format!(
                "CreateProcessW DetourCreateProcessWithDllsW FAILED rc=0 GLE={err} \
                 app={:?} cmd={:?}",
                app_name.as_deref().unwrap_or("<null>"),
                cmd_line.as_deref().unwrap_or("<null>"),
            ));
        }
        // § 5.8 architecture gate: refuse (and terminate) any child the shim
        // cannot be injected into, then either resume a confinable child or
        // report the refusal to the caller as ERROR_NOT_SUPPORTED.
        let gate_image = app_name
            .as_deref()
            .or(cmd_line.as_deref())
            .unwrap_or("<null>")
            .to_string();
        unsafe {
            enforce_child_arch_gate(
                result,
                lpProcessInformation,
                caller_requested_suspended,
                bInheritHandles != 0,
                &gate_image,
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
    ) -> i32 => agentharborfs_CreateProcessAsUserW {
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
        // This path does not inject the shim (Detours exposes no
        // `AsUser`-with-DLLs helper), but it must still fail closed against
        // a foreign-architecture child: such a child cannot be confined by
        // any means and must not run (§ 5.8). Force CREATE_SUSPENDED, let the
        // real API create the child, then apply the architecture gate.
        let caller_requested_suspended = (dwCreationFlags & CREATE_SUSPENDED) != 0;
        let app_name = unsafe { read_lpcwstr_lossy(lpApplicationName) };
        let cmd_line = unsafe { read_lpwstr_lossy(lpCommandLine) };
        // § 2.1 broker defense-in-depth (see `refuse_broker_launcher`).
        if let Some(rc) = unsafe {
            refuse_broker_launcher(
                "CreateProcessAsUserW",
                app_name.as_deref(),
                cmd_line.as_deref(),
                lpProcessInformation,
            )
        } {
            return rc;
        }
        let result = stackable_hooks::call_next!(
            hToken, lpApplicationName, lpCommandLine, lpProcessAttributes,
            lpThreadAttributes, bInheritHandles, dwCreationFlags | CREATE_SUSPENDED,
            lpEnvironment, lpCurrentDirectory, lpStartupInfo,
            lpProcessInformation
        );
        let gate_image = app_name
            .as_deref()
            .or(cmd_line.as_deref())
            .unwrap_or("<as-user>")
            .to_string();
        unsafe {
            enforce_child_arch_gate(
                result,
                lpProcessInformation,
                caller_requested_suspended,
                false, // no shim in the child to adopt what is announced
                &gate_image,
            )
        }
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
    ) -> i32 => agentharborfs_CreateProcessA {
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
        let app_name = unsafe { read_cstr_lossy(lpApplicationName) };
        let cmd_line = unsafe { read_cstr_lossy(lpCommandLine) };
        // § 2.1 broker defense-in-depth (see `refuse_broker_launcher`).
        if let Some(rc) = unsafe {
            refuse_broker_launcher(
                "CreateProcessA",
                app_name.as_deref(),
                cmd_line.as_deref(),
                lpProcessInformation,
            )
        } {
            return rc;
        }
        let current_dir = unsafe { read_cstr_lossy(lpCurrentDirectory) };
        let materialized_app = maybe_materialize_executable_a(
            app_name.as_deref(),
            cmd_line.as_deref(),
            current_dir.as_deref(),
        );
        let effective_application_name = materialized_app
            .as_ref()
            .map(|app| app.application_name.as_ptr())
            .unwrap_or(lpApplicationName);
        let materialized_current_dir =
            if should_inject_current_directory(materialized_app.is_some(), lpCurrentDirectory.is_null()) {
                materialized_process_current_directory_cstring()
            } else {
                None
            };
        let effective_current_directory = materialized_current_dir
            .as_ref()
            .map(|dir| dir.as_ptr())
            .unwrap_or(lpCurrentDirectory);
        let detail = format!(
            "app={:?} cmdline={:?} materialized_app={} cwd_injected={} dlls={}",
            app_name.as_deref().unwrap_or("<null>"),
            cmd_line.as_deref().unwrap_or("<null>"),
            materialized_app.is_some(),
            materialized_current_dir.is_some(),
            dll_ptrs.len(),
        );
        log_hook_str(
            "CreateProcessA",
            Some(&detail),
            None,
            "ChildPropagate",
            Outcome::Ok,
        );
        // § 5.8 architecture gate — same rationale as `CreateProcessW`.
        let caller_requested_suspended = (dwCreationFlags & CREATE_SUSPENDED) != 0;
        let result = unsafe {
            DetourCreateProcessWithDllsA(
                effective_application_name,
                lpCommandLine,
                lpProcessAttributes,
                lpThreadAttributes,
                bInheritHandles,
                dwCreationFlags | CREATE_SUSPENDED,
                lpEnvironment,
                effective_current_directory,
                lpStartupInfo,
                lpProcessInformation,
                dll_ptrs.len() as u32,
                dll_ptrs.as_mut_ptr(),
                std::ptr::null(),
            )
        };
        let gate_image = app_name
            .as_deref()
            .or(cmd_line.as_deref())
            .unwrap_or("<null>")
            .to_string();
        unsafe {
            enforce_child_arch_gate(
                result,
                lpProcessInformation,
                caller_requested_suspended,
                bInheritHandles != 0,
                &gate_image,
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
    ) -> i32 => agentharborfs_CreateProcessAsUserA {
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
        // Fail closed against a foreign-architecture child — see the W variant.
        let caller_requested_suspended = (dwCreationFlags & CREATE_SUSPENDED) != 0;
        let app_name = unsafe { read_cstr_lossy(lpApplicationName) };
        let cmd_line = unsafe { read_cstr_lossy(lpCommandLine) };
        // § 2.1 broker defense-in-depth (see `refuse_broker_launcher`).
        if let Some(rc) = unsafe {
            refuse_broker_launcher(
                "CreateProcessAsUserA",
                app_name.as_deref(),
                cmd_line.as_deref(),
                lpProcessInformation,
            )
        } {
            return rc;
        }
        let result = stackable_hooks::call_next!(
            hToken, lpApplicationName, lpCommandLine, lpProcessAttributes,
            lpThreadAttributes, bInheritHandles, dwCreationFlags | CREATE_SUSPENDED,
            lpEnvironment, lpCurrentDirectory, lpStartupInfo,
            lpProcessInformation
        );
        let gate_image = app_name
            .as_deref()
            .or(cmd_line.as_deref())
            .unwrap_or("<as-user>")
            .to_string();
        unsafe {
            enforce_child_arch_gate(
                result,
                lpProcessInformation,
                caller_requested_suspended,
                false, // no shim in the child to adopt what is announced
                &gate_image,
            )
        }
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
            &AGENTHARBORFS_INTERPOSE_DLL_LIST_GUID,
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

    /// The § 5.8 device-map directory must survive a child whose caller
    /// built the environment block itself and left it out — the MSYS2
    /// spawn path, which is how `true.exe`/`sed.exe` run by a forked `bash`
    /// lost the safety net.  Unit-level half of the regression; the
    /// end-to-end half is
    /// `e2e_windows_sandbox_interpose_escape_census_leaves_nothing_unclassified`,
    /// which asserts every shimmed process in a real sandbox reports
    /// `device-map status … status=bound`.
    #[test]
    fn the_device_map_directory_is_reinjected_into_a_stripped_child_environment() {
        let name = ah_win_device_map::ENV_DEVICE_MAP_DIRECTORY;
        let value = r"\Sessions\1\BaseNamedObjects\ah-sandbox-propagation-test";
        let prior = std::env::var_os(name);
        // SAFETY: single-threaded mutation of this test process's own
        // environment, restored below; nextest runs each test in its own
        // process.
        unsafe { std::env::set_var(name, value) };

        // A caller-built block that carries only PATH, as MSYS2 hands
        // CreateProcessW a block of its own construction.
        let stripped: Vec<u16> = "PATH=C:\\Windows\0\0".encode_utf16().collect();
        let block = unsafe { build_propagated_env_block(stripped.as_ptr().cast(), true, &[]) }
            .expect("a unicode environment block is always rebuilt");

        match prior {
            Some(v) => unsafe { std::env::set_var(name, v) },
            None => unsafe { std::env::remove_var(name) },
        }

        let text = String::from_utf16_lossy(&block);
        let entries: Vec<&str> = text.split('\0').filter(|e| !e.is_empty()).collect();
        assert!(
            entries.contains(&format!("{name}={value}").as_str()),
            "{name} was not re-injected into the child's environment: {entries:?}"
        );
        assert!(entries.contains(&"PATH=C:\\Windows"), "{entries:?}");
    }

    /// The classifier's inputs must survive an MSYS2-built environment
    /// block like the device-map directory does: without the drive
    /// identities a grandchild's 8.3 short-name lookups walk through the
    /// device map into the adapter (the cost the 2026-09-24 research-log
    /// entry removed), and without the overlay list it misclassifies
    /// `--overlay` roots.
    #[test]
    fn classifier_inputs_are_reinjected_into_a_stripped_child_environment() {
        let vars = [
            (
                ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES,
                r"D=\\?\Volume{x}|\Device\HarddiskVolume9",
            ),
            (super::super::ENV_INTERPOSE_OVERLAY, r"C:\cache"),
        ];
        let priors: Vec<_> = vars.iter().map(|(n, _)| std::env::var_os(n)).collect();
        for (name, value) in vars {
            // SAFETY: this test process's own environment, restored below;
            // nextest runs each test in its own process.
            unsafe { std::env::set_var(name, value) };
        }
        let stripped: Vec<u16> = "PATH=C:\\Windows\0\0".encode_utf16().collect();
        let block = unsafe { build_propagated_env_block(stripped.as_ptr().cast(), true, &[]) }
            .expect("a unicode environment block is always rebuilt");
        for ((name, _), prior) in vars.iter().zip(priors) {
            match prior {
                Some(v) => unsafe { std::env::set_var(name, v) },
                None => unsafe { std::env::remove_var(name) },
            }
        }
        let text = String::from_utf16_lossy(&block);
        let entries: Vec<&str> = text.split('\0').filter(|e| !e.is_empty()).collect();
        for (name, value) in vars {
            assert!(
                entries.contains(&format!("{name}={value}").as_str()),
                "{name} was not re-injected into the child's environment: {entries:?}"
            );
        }
    }

    #[test]
    fn payload_guid_is_stable() {
        // The GUID is the join point between init (write) and the
        // CreateProcess hooks (read).  If anyone changes it on one
        // side without the other, propagation silently breaks.
        assert_eq!(AGENTHARBORFS_INTERPOSE_DLL_LIST_GUID.data1, 0xf0a8c3a4);
        assert_eq!(AGENTHARBORFS_INTERPOSE_DLL_LIST_GUID.data2, 0x5b7e);
        assert_eq!(AGENTHARBORFS_INTERPOSE_DLL_LIST_GUID.data3, 0x4d1c);
        assert_eq!(
            AGENTHARBORFS_INTERPOSE_DLL_LIST_GUID.data4,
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
        assert!(
            !p.as_bytes().is_empty(),
            "resolved path should not be empty"
        );
    }

    #[test]
    fn extract_executable_token_handles_quoted_paths() {
        let token = extract_executable_token(r#""D:\repo\bin\nim.exe" c koch"#);
        assert_eq!(token.as_deref(), Some(r"D:\repo\bin\nim.exe"));
    }

    #[test]
    fn extract_executable_token_handles_unquoted_paths() {
        let token = extract_executable_token(r".\bin\nim.exe c koch");
        assert_eq!(token.as_deref(), Some(r".\bin\nim.exe"));
    }

    #[test]
    fn executable_candidate_prefers_application_name() {
        let candidate = executable_candidate(
            Some(r"D:\repo\bin\nim.exe"),
            Some(r#""D:\other\bin\nim.exe" c koch"#),
        );
        assert_eq!(candidate.as_deref(), Some(r"D:\repo\bin\nim.exe"));
    }

    #[test]
    fn materialization_candidates_keep_explicit_exe_paths() {
        let candidates = executable_materialization_candidates(r"D:\repo\bin\nim.exe");
        assert_eq!(
            candidates,
            vec![ExecutableMaterializationCandidate {
                path: r"D:\repo\bin\nim.exe".to_string(),
                force_exe_suffix: false,
                require_pe_magic: false,
            }]
        );
    }

    #[test]
    fn materialization_candidates_probe_extensionless_windows_aliases() {
        let candidates = executable_materialization_candidates(r"D:\repo\bin\nim");
        assert_eq!(
            candidates,
            vec![
                ExecutableMaterializationCandidate {
                    path: r"D:\repo\bin\nim".to_string(),
                    force_exe_suffix: true,
                    require_pe_magic: true,
                },
                ExecutableMaterializationCandidate {
                    path: r"D:\repo\bin\nim.exe".to_string(),
                    force_exe_suffix: false,
                    require_pe_magic: false,
                },
            ]
        );
    }

    #[test]
    fn materialization_candidates_skip_non_exe_extensions() {
        assert!(executable_materialization_candidates(r"D:\repo\bin\script.sh").is_empty());
    }

    #[test]
    fn materialized_exec_path_adds_exe_suffix_for_extensionless_candidates() {
        let path = materialized_exec_path(r"D:\repo\bin\nim", true)
            .expect("materialized path should be allocated");
        let file_name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
        assert!(
            file_name.ends_with("-nim.exe"),
            "materialized filename should be suffixed as an executable: {file_name}"
        );
    }

    #[test]
    fn materialized_exec_path_falls_back_after_unusable_temp_root() {
        let root = std::env::current_dir().expect("current dir").join("target").join(format!(
            "agentharborfs-materialized-exec-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create test root");
        let blocked_root = root.join("blocked");
        std::fs::write(&blocked_root, b"not a directory").expect("create blocking file");
        let usable_root = root.join("usable");

        let path = materialized_exec_path_for_base(
            "nim.exe",
            vec![blocked_root.clone(), usable_root.clone()],
        )
        .expect("second temp root should be usable");

        assert!(
            path.starts_with(usable_root.join(format!(
                "agentharborfs-interpose-exec-{}",
                std::process::id()
            ))),
            "materialized path should use fallback temp root: {}",
            path.display()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn materialized_processes_need_explicit_cwd_when_caller_passes_null() {
        assert!(should_inject_current_directory(true, true));
        assert!(!should_inject_current_directory(false, true));
        assert!(!should_inject_current_directory(true, false));
    }

    /// Regression gate for the backstore current-directory leak (research
    /// log 2026-09-25): a process covered by the § 5.8 device map must start
    /// its children in the logical directory, never in the backstore.
    #[test]
    fn children_of_a_device_mapped_process_never_start_in_the_backstore() {
        use super::super::DeviceMapBindStatus;
        assert!(!child_needs_backstore_cwd(DeviceMapBindStatus::Bound));
        // Without the map a sandbox-only directory does not exist on the
        // host; the backstore copy is the only directory that stands for it.
        assert!(child_needs_backstore_cwd(
            DeviceMapBindStatus::NotConfigured
        ));
        assert!(child_needs_backstore_cwd(DeviceMapBindStatus::Failed));
    }

    #[test]
    fn shell_pwd_to_windows_path_converts_common_shell_paths() {
        assert_eq!(
            shell_pwd_to_windows_path("/d/blocksense/agent-harbor").as_deref(),
            Some(r"D:\blocksense\agent-harbor")
        );
        assert_eq!(
            shell_pwd_to_windows_path("/cygdrive/c/tmp").as_deref(),
            Some(r"C:\tmp")
        );
        assert_eq!(
            shell_pwd_to_windows_path("D:/work/tree").as_deref(),
            Some(r"D:\work\tree")
        );
        assert_eq!(shell_pwd_to_windows_path("/usr/bin"), None);
    }

    #[test]
    fn module_filename_override_writes_original_executable_path() {
        let original =
            r"D:\blocksense\agent-harbor\main\resources\bench-repos\nim-bootstrap\koch.exe";

        let mut wide = vec![0u16; 256];
        let wide_len = write_wide_result_to_buffer(original, wide.as_mut_ptr(), wide.len() as u32);
        let wide_value = String::from_utf16(&wide[..wide_len as usize]).unwrap();
        assert_eq!(wide_value, original);
        assert_eq!(wide[wide_len as usize], 0);

        let mut ansi = vec![0i8; 256];
        let ansi_len = write_ansi_result_to_buffer(original, ansi.as_mut_ptr(), ansi.len() as u32);
        let ansi_bytes: Vec<u8> = ansi[..ansi_len as usize].iter().map(|b| *b as u8).collect();
        assert_eq!(String::from_utf8(ansi_bytes).unwrap(), original);
        assert_eq!(ansi[ansi_len as usize], 0);
    }

    #[test]
    fn search_path_candidates_resolve_relative_directory_exe_against_cwd() {
        let candidates =
            search_path_executable_candidates(None, r"bin\nim.exe", None, Some(r"D:\repo"));
        assert_eq!(candidates, vec![r"D:\repo\bin\nim.exe".to_string()]);
    }

    #[test]
    fn binary_type_candidate_resolves_relative_directory_exe_against_cwd() {
        let candidate = resolve_binary_type_application_path(r"bin\nim.exe", Some(r"D:\repo"));
        assert_eq!(candidate.as_deref(), Some(r"D:\repo\bin\nim.exe"));
    }

    #[test]
    fn search_path_candidates_append_exe_extension_for_bare_name() {
        let candidates = search_path_executable_candidates(
            Some(r"D:\repo\bin"),
            "nim",
            Some(".exe"),
            Some(r"D:\repo"),
        );
        assert_eq!(candidates, vec![r"D:\repo\bin\nim.exe".to_string()]);
    }

    #[test]
    fn search_path_candidates_skip_non_executable_extensions() {
        let candidates = search_path_executable_candidates(
            Some(r"D:\repo\bin"),
            "nim",
            Some(".com"),
            Some(r"D:\repo"),
        );
        assert!(candidates.is_empty());
    }

    #[test]
    fn search_path_wide_result_uses_searchpath_buffer_contract() {
        let value = r"C:\Users\zahary\AppData\Local\Temp\agentharborfs-interpose-exec-1\0-nim.exe";
        let required = value.encode_utf16().count() + 1;

        let mut small = vec![0u16; 4];
        let mut small_file_part = std::ptr::null_mut();
        let small_len = write_search_path_wide_result_to_buffer(
            value,
            small.as_mut_ptr(),
            small.len() as u32,
            &mut small_file_part,
        );
        assert_eq!(small_len as usize, required);
        assert!(small_file_part.is_null());

        let mut wide = vec![0u16; required];
        let mut file_part = std::ptr::null_mut();
        let len = write_search_path_wide_result_to_buffer(
            value,
            wide.as_mut_ptr(),
            wide.len() as u32,
            &mut file_part,
        );
        assert_eq!(len as usize, required - 1);
        assert_eq!(String::from_utf16(&wide[..len as usize]).unwrap(), value);
        assert_eq!(wide[len as usize], 0);
        assert_eq!(
            unsafe { file_part.offset_from(wide.as_mut_ptr()) } as usize,
            wide_file_part_offset(value)
        );
    }

    #[test]
    fn remembered_search_path_materialization_preserves_original_executable() {
        let original = r"D:\repo\bin\nim.exe";
        let materialized_path = std::env::temp_dir().join(format!(
            "agentharborfs-searchpath-map-test-{}-nim.exe",
            std::process::id()
        ));
        let materialized = MaterializedExecutable {
            original_path: original.to_string(),
            materialized_path: materialized_path.clone(),
        };

        remember_search_path_materialization(&materialized);

        let found = remembered_search_path_original(&materialized_path.to_string_lossy(), None);
        assert_eq!(found.as_deref(), Some(original));
    }
}
