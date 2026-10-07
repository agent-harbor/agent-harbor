// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Win32 filesystem API hooks for AgentHarborFS interpose shim (Windows).
//!
//! Each hook intercepts a Win32 filesystem entry point, decides whether the
//! path is in the AgentHarborFS workspace, and forwards the operation to the
//! daemon. The contract (AgentHarborFS.md:127-134, Windows-FS-Hooks.md "No
//! Fallback to Real Syscalls") is **route-or-fail**: if the daemon is
//! unreachable or returns an error, the hook returns the appropriate Win32
//! error (`INVALID_HANDLE_VALUE` / `FALSE` with `SetLastError`) — it must
//! NOT pass the call through to the real OS API.
//!
//! Paths outside the workspace are still passed through (the shim's job is
//! to mediate the *workspace*, not to take over the entire process).

#![allow(non_snake_case)]
#![allow(clippy::too_many_arguments)]
#![allow(unused_doc_comments)]

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, Once};

use agentharborfs_proto::messages::{Request, Response};
use once_cell::sync::Lazy;
use windows_sys::Win32::Foundation::{
    CloseHandle as win32_CloseHandle, HANDLE, INVALID_HANDLE_VALUE, NTSTATUS, SetLastError,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_CREATION_DISPOSITION, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE,
    WIN32_FILE_ATTRIBUTE_DATA, WIN32_FIND_DATAW,
};

use super::error_map::{ERROR_GEN_FAILURE, posix_errno_to_win32};
use super::log::{Outcome, log_hook_str};
use super::skiplist::is_path_skipped_normalized;

// ─── Win32 constants ─────────────────────────────────────────────────────────

// Listing attributes come from `links::listing_attributes`; the tests
// compare against the same constants.
#[cfg(test)]
use super::links::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
const INVALID_FILE_ATTRIBUTES: u32 = 0xFFFFFFFF;
const ERROR_FILE_NOT_FOUND: u32 = 2;
/// `ERROR_PATH_NOT_FOUND` — a component before the last is missing.
const ERROR_PATH_NOT_FOUND: u32 = 3;
/// `ERROR_ACCESS_DENIED` — the M4 write-deny result.
const ERROR_ACCESS_DENIED: u32 = 5;
/// `ERROR_ALREADY_EXISTS` — what the real `CreateDirectoryW` returns for
/// a directory that is already there.  Used to answer `mkdir -p` walks
/// over the workspace's own ancestors without touching the host.
const ERROR_ALREADY_EXISTS: u32 = 183;
/// `ERROR_FILE_EXISTS` — what `CreateFileW` reports for a `CREATE_NEW` open
/// of a file that exists (where `ERROR_ALREADY_EXISTS` is what `CREATE_ALWAYS`
/// and `OPEN_ALWAYS` report on success).
const ERROR_FILE_EXISTS: u32 = 80;
const ERROR_NO_MORE_FILES: u32 = 18;
const ERROR_INVALID_PARAMETER: u32 = 87;

// Win32 access flags
const GENERIC_READ: u32 = 0x80000000;
const GENERIC_WRITE: u32 = 0x40000000;
// Additional Win32 access-right bits the desired-access ⇒ POSIX-flags
// mapping must recognise.  See the matching block in
// `windows/nt_hooks.rs` for the chmon-on-config.lock failure these
// bits cover; the Win32 surface needs the same treatment because
// callers like MSYS2 git also issue `CreateFileW` with attribute-only
// access masks.  Values from `winnt.h`.
const FILE_WRITE_DATA: u32 = 0x0000_0002;
const FILE_APPEND_DATA: u32 = 0x0000_0004;
const FILE_WRITE_EA: u32 = 0x0000_0010;
const FILE_WRITE_ATTRIBUTES: u32 = 0x0000_0100;
const DELETE_ACCESS: u32 = 0x0001_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const WRITE_OWNER: u32 = 0x0008_0000;
const FILE_READ_DATA: u32 = 0x0000_0001;

// Win32 creation disposition values
const CREATE_NEW: u32 = 1;
const CREATE_ALWAYS: u32 = 2;
const OPEN_ALWAYS: u32 = 4;
const TRUNCATE_EXISTING: u32 = 5;

// POSIX open flags — match agentharborfs-core::platform Linux defaults.
const O_RDONLY: u32 = 0;
const O_WRONLY: u32 = 1;
const O_RDWR: u32 = 2;
const O_CREAT: u32 = 0o100; // 64
const O_TRUNC: u32 = 0o1000; // 512
const O_EXCL: u32 = 0o200; // 128
const O_APPEND: u32 = 0o2000; // 1024
/// `O_NOFOLLOW` in the daemon's (Linux-valued) flag space —
/// `agentharborfs_core::platform::O_NOFOLLOW` on Windows.
const O_NOFOLLOW: u32 = 0o0400000;
/// `FILE_FLAG_OPEN_REPARSE_POINT` (`CreateFileW` `dwFlagsAndAttributes`).
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

// MSVCRT open flags.  These are the values used by MinGW/MSYS Git when it
// calls msvcrt.dll's `_open` / `_wopen`; they are not the POSIX values the
// AgentHarborFS daemon expects on the wire.
const CRT_O_RDONLY: i32 = 0x0000;
const CRT_O_WRONLY: i32 = 0x0001;
const CRT_O_RDWR: i32 = 0x0002;
const CRT_O_ACCMODE: i32 = 0x0003;
const CRT_O_APPEND: i32 = 0x0008;
const CRT_O_NOINHERIT: i32 = 0x0080;
const CRT_O_CREAT: i32 = 0x0100;
const CRT_O_TRUNC: i32 = 0x0200;
const CRT_O_EXCL: i32 = 0x0400;
const CRT_O_TEXT: i32 = 0x4000;
const CRT_O_BINARY: i32 = 0x8000;

const CRT_EIO: u32 = 5;

type COpenFn = unsafe extern "C" fn(*const u8, i32, i32) -> i32;
type CWOpenFn = unsafe extern "C" fn(*const u16, i32, i32) -> i32;
type CMkdirFn = unsafe extern "C" fn(*const u8) -> i32;
type CWMkdirFn = unsafe extern "C" fn(*const u16) -> i32;
type COpenOsfHandleFn = unsafe extern "C" fn(isize, i32) -> i32;
type CSetErrnoFn = unsafe extern "C" fn(i32) -> i32;

static MSVCRT_ATTACH_ONCE: Once = Once::new();
static REAL_CRT_OPEN: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_CRT_WOPEN: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_CRT_MKDIR: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_CRT_WMKDIR: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static CRT_OPEN_OSFHANDLE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static CRT_SET_ERRNO: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

// ─── Helper functions ────────────────────────────────────────────────────────

/// Convert a null-terminated wide string pointer to a Rust `String`.
fn wide_to_string(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    unsafe {
        let mut len = 0;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let os_string = OsString::from_wide(slice);
        os_string.into_string().ok()
    }
}

/// Convert a null-terminated ANSI string pointer to a Rust `String` using the
/// process ANSI code page, matching Win32 `CreateFileA` path decoding.
fn ansi_to_string(ptr: *const u8) -> Option<String> {
    if ptr.is_null() {
        return None;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MultiByteToWideChar(
            CodePage: u32,
            dwFlags: u32,
            lpMultiByteStr: *const u8,
            cbMultiByte: i32,
            lpWideCharStr: *mut u16,
            cchWideChar: i32,
        ) -> i32;
    }
    const CP_ACP: u32 = 0;

    let bytes = unsafe { std::ffi::CStr::from_ptr(ptr as *const i8).to_bytes() };
    if bytes.is_empty() {
        return Some(String::new());
    }

    let needed = unsafe {
        MultiByteToWideChar(
            CP_ACP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        )
    };
    if needed <= 0 {
        return None;
    }

    let mut wide = vec![0u16; needed as usize];
    let written = unsafe {
        MultiByteToWideChar(
            CP_ACP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            wide.as_mut_ptr(),
            wide.len() as i32,
        )
    };
    if written <= 0 {
        return None;
    }

    let os_string = OsString::from_wide(&wide[..written as usize]);
    os_string.into_string().ok()
}

fn encode_wide_nul(s: &str) -> Vec<u16> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

unsafe fn get_module_handle_w(module_name: &str) -> *mut c_void {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lpModuleName: *const u16) -> *mut c_void;
    }

    let wide = encode_wide_nul(module_name);
    unsafe { GetModuleHandleW(wide.as_ptr()) }
}

unsafe fn get_proc_address(module: *mut c_void, proc_name_nul: &'static [u8]) -> *mut c_void {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *mut c_void;
    }

    if module.is_null() || proc_name_nul.last() != Some(&0) {
        return std::ptr::null_mut();
    }
    unsafe { GetProcAddress(module, proc_name_nul.as_ptr()) }
}

unsafe fn attach_detour(
    proc_name: &'static str,
    proc_addr: *mut c_void,
    detour: *mut c_void,
    real_slot: &AtomicPtr<c_void>,
) {
    if proc_addr.is_null() {
        return;
    }

    let mut target = proc_addr;
    // The destination type is `windows::Win32::Foundation::HANDLE`, a
    // `#[repr(transparent)]` newtype over `*mut c_void` that this crate does
    // not import directly (it comes in transitively via `detours-rs`). We use
    // `_` for the target and let inference resolve it from the
    // `DetourUpdateThread` call below.
    //
    // SAFETY: The Detours API documents the pseudo-handle `-2` as
    // "current thread" (identical to what `GetCurrentThread()` returns on
    // Win32). `DetourUpdateThread` accepts that pseudo-handle by value
    // rather than dereferencing it, so any HANDLE-shaped pointer with the
    // bit pattern `usize::MAX - 1` is sound. On every Windows target `isize`
    // is pointer-sized, matching `HANDLE`'s size and provenance requirements.
    #[allow(clippy::missing_transmute_annotations)]
    let current_thread = ::core::mem::transmute::<isize, _>(-2isize);
    let begin_rc = unsafe { ::detours_rs::DetourTransactionBegin() };
    if begin_rc != 0 {
        log_hook_str(
            proc_name,
            None,
            None,
            "attach",
            Outcome::Error(begin_rc as u32),
        );
        return;
    }
    let update_rc = unsafe { ::detours_rs::DetourUpdateThread(current_thread) };
    if update_rc != 0 {
        let _ = unsafe { ::detours_rs::DetourTransactionAbort() };
        log_hook_str(
            proc_name,
            None,
            None,
            "attach",
            Outcome::Error(update_rc as u32),
        );
        return;
    }
    let attach_rc = unsafe { ::detours_rs::DetourAttach(&mut target as *mut _, detour) };
    if attach_rc != 0 {
        let _ = unsafe { ::detours_rs::DetourTransactionAbort() };
        log_hook_str(
            proc_name,
            None,
            None,
            "attach",
            Outcome::Error(attach_rc as u32),
        );
        return;
    }
    let commit_rc = unsafe { ::detours_rs::DetourTransactionCommit() };
    if commit_rc != 0 {
        let _ = unsafe { ::detours_rs::DetourTransactionAbort() };
        log_hook_str(
            proc_name,
            None,
            None,
            "attach",
            Outcome::Error(commit_rc as u32),
        );
        return;
    }

    real_slot.store(target, Ordering::Release);
    log_hook_str(proc_name, None, None, "attach", Outcome::Ok);
}

/// Attach targeted CRT hooks for MSYS2/MinGW programs that call msvcrt.dll's
/// file APIs directly.  Git's `index-pack` creates `tmp_pack_*` through
/// `_open` / `_wopen`; `git clone` also creates `.git/refs` via
/// `_mkdir` / `_wmkdir`.  Routing both surfaces keeps those entries in the
/// daemon overlay metadata instead of writing invisible backstore state.
pub(crate) fn attach_msvcrt_hooks() {
    MSVCRT_ATTACH_ONCE.call_once(|| unsafe {
        let msvcrt = get_module_handle_w("msvcrt.dll");
        if msvcrt.is_null() {
            return;
        }

        CRT_OPEN_OSFHANDLE.store(
            get_proc_address(msvcrt, b"_open_osfhandle\0"),
            Ordering::Release,
        );
        CRT_SET_ERRNO.store(get_proc_address(msvcrt, b"_set_errno\0"), Ordering::Release);

        attach_detour(
            "msvcrt!_wopen",
            get_proc_address(msvcrt, b"_wopen\0"),
            agentharborfs_msvcrt_wopen as *mut c_void,
            &REAL_CRT_WOPEN,
        );
        attach_detour(
            "msvcrt!_open",
            get_proc_address(msvcrt, b"_open\0"),
            agentharborfs_msvcrt_open as *mut c_void,
            &REAL_CRT_OPEN,
        );
        attach_detour(
            "msvcrt!_wmkdir",
            get_proc_address(msvcrt, b"_wmkdir\0"),
            agentharborfs_msvcrt_wmkdir as *mut c_void,
            &REAL_CRT_WMKDIR,
        );
        attach_detour(
            "msvcrt!_mkdir",
            get_proc_address(msvcrt, b"_mkdir\0"),
            agentharborfs_msvcrt_mkdir as *mut c_void,
            &REAL_CRT_MKDIR,
        );
    });
}

unsafe fn real_crt_open() -> Option<COpenFn> {
    let ptr = REAL_CRT_OPEN.load(Ordering::Acquire);
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute::<*mut c_void, COpenFn>(ptr) })
    }
}

unsafe fn real_crt_wopen() -> Option<CWOpenFn> {
    let ptr = REAL_CRT_WOPEN.load(Ordering::Acquire);
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute::<*mut c_void, CWOpenFn>(ptr) })
    }
}

unsafe fn real_crt_mkdir() -> Option<CMkdirFn> {
    let ptr = REAL_CRT_MKDIR.load(Ordering::Acquire);
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute::<*mut c_void, CMkdirFn>(ptr) })
    }
}

unsafe fn real_crt_wmkdir() -> Option<CWMkdirFn> {
    let ptr = REAL_CRT_WMKDIR.load(Ordering::Acquire);
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute::<*mut c_void, CWMkdirFn>(ptr) })
    }
}

unsafe fn crt_open_osfhandle() -> Option<COpenOsfHandleFn> {
    let ptr = CRT_OPEN_OSFHANDLE.load(Ordering::Acquire);
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute::<*mut c_void, COpenOsfHandleFn>(ptr) })
    }
}

unsafe fn crt_set_errno_fn() -> Option<CSetErrnoFn> {
    let ptr = CRT_SET_ERRNO.load(Ordering::Acquire);
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute::<*mut c_void, CSetErrnoFn>(ptr) })
    }
}

unsafe fn set_crt_errno(errno: u32) {
    if let Some(set_errno) = unsafe { crt_set_errno_fn() } {
        let _ = unsafe { set_errno(errno as i32) };
    }
}

fn crt_to_posix_flags(oflag: i32) -> u32 {
    let access = match oflag & CRT_O_ACCMODE {
        CRT_O_WRONLY => O_WRONLY,
        CRT_O_RDWR => O_RDWR,
        _ => O_RDONLY,
    };

    let mut out = access;
    if (oflag & CRT_O_CREAT) != 0 {
        out |= O_CREAT;
    }
    if (oflag & CRT_O_TRUNC) != 0 {
        out |= O_TRUNC;
    }
    if (oflag & CRT_O_EXCL) != 0 {
        out |= O_EXCL;
    }
    if (oflag & CRT_O_APPEND) != 0 {
        out |= O_APPEND;
    }
    out
}

fn crt_open_osfhandle_flags(oflag: i32) -> i32 {
    (oflag & (CRT_O_ACCMODE | CRT_O_APPEND | CRT_O_NOINHERIT | CRT_O_TEXT | CRT_O_BINARY))
        | match oflag & CRT_O_ACCMODE {
            CRT_O_WRONLY => CRT_O_WRONLY,
            CRT_O_RDWR => CRT_O_RDWR,
            _ => CRT_O_RDONLY,
        }
}

/// Make a workspace HANDLE the daemon forwarded inheritable when the open
/// asked for that, as the real open would have: the daemon duplicates it
/// into this process without the inherit flag, and a child created with
/// `bInheritHandles=TRUE` must still receive it (a `cmd` or CRT redirection
/// to a workspace file, a HANDLE passed on a command line).
/// <https://learn.microsoft.com/windows/win32/sysinfo/handle-inheritance>
pub(super) fn honor_inheritance(handle: HANDLE, inherit: bool) {
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    if inherit {
        // SAFETY: `handle` is the live HANDLE the daemon just forwarded.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    }
}

/// Whether a `CreateFile*` `SECURITY_ATTRIBUTES` asks for an inheritable
/// HANDLE (`bInheritHandle`).
fn security_attributes_inherit(attributes: *const SECURITY_ATTRIBUTES) -> bool {
    // SAFETY: a non-null pointer is the caller's `SECURITY_ATTRIBUTES`.
    !attributes.is_null() && unsafe { (*attributes).bInheritHandle } != 0
}

/// Whether `CreateFile2`'s `CREATEFILE2_EXTENDED_PARAMETERS` asks for an
/// inheritable HANDLE: its `lpSecurityAttributes` (after `dwSize`,
/// `dwFileAttributes`, `dwFileFlags` and `dwSecurityQosFlags`) does.
/// <https://learn.microsoft.com/windows/win32/api/fileapi/ns-fileapi-createfile2_extended_parameters>
fn create_file2_inherit(params: *const core::ffi::c_void) -> bool {
    const SECURITY_ATTRIBUTES_AT: usize = 16;
    if params.is_null() {
        return false;
    }
    // SAFETY: `params` is the caller's structure, whose `dwSize` says how
    // much of it there is.
    unsafe {
        let size = *(params as *const u32) as usize;
        if size < SECURITY_ATTRIBUTES_AT + std::mem::size_of::<usize>() {
            return false;
        }
        let attributes = *((params as *const u8).add(SECURITY_ATTRIBUTES_AT)
            as *const *const SECURITY_ATTRIBUTES);
        security_attributes_inherit(attributes)
    }
}

/// Send a request to the AgentHarborFS daemon and return the response.
/// Returns `None` if the daemon is not connected.
///
/// Per `AgentHarborFS.md`:127-134, callers MUST treat `None` (daemon unreachable)
/// as a failure to be reported back to the application — *never* as
/// permission to fall back to the unhooked syscall.
pub(super) fn send_daemon_request(request: Request) -> Option<Result<Response, String>> {
    if !super::ensure_connected() {
        return None;
    }
    let conn = super::connection()?;
    let result = conn.lock().unwrap().send_request(request);
    Some(result)
}

/// Map a daemon error response to a Win32 error code.
fn daemon_error_to_win32(response: &Response) -> u32 {
    match response {
        Response::Error(err) => {
            let code = err.code.unwrap_or(5); // default to EIO
            posix_errno_to_win32(code)
        }
        _ => 0,
    }
}

/// Convert Win32 creation disposition and desired access flags to POSIX open flags.
fn win32_to_posix_flags(desired_access: u32, creation_disposition: u32) -> u32 {
    // Mirror the predicate in `nt_hooks.rs::nt_to_posix_flags`:
    // anything that requires a write-capable HANDLE in the kernel
    // (data, append, attributes, EA, DACL, ownership, delete) must
    // produce an O_WRONLY / O_RDWR open at the daemon so the proxied
    // HANDLE carries the matching access rights.
    const WRITE_ACCESS_MASK: u32 = GENERIC_WRITE
        | FILE_WRITE_DATA
        | FILE_APPEND_DATA
        | FILE_WRITE_ATTRIBUTES
        | FILE_WRITE_EA
        | DELETE_ACCESS
        | WRITE_DAC
        | WRITE_OWNER;
    const READ_ACCESS_MASK: u32 = GENERIC_READ | FILE_READ_DATA;
    let wants_read = (desired_access & READ_ACCESS_MASK) != 0;
    let wants_write = (desired_access & WRITE_ACCESS_MASK) != 0;
    let access = match (wants_read, wants_write) {
        (true, true) => O_RDWR,
        (false, true) => O_WRONLY,
        _ => O_RDONLY,
    };

    let creation = match creation_disposition {
        CREATE_NEW => O_CREAT | O_EXCL,
        CREATE_ALWAYS => O_CREAT | O_TRUNC,
        OPEN_ALWAYS => O_CREAT,
        TRUNCATE_EXISTING => O_TRUNC,
        _ => 0,
    };

    access | creation
}

/// The last-error value a successful `CreateFileW` (`CreateFileA`,
/// `CreateFile2`) with `creation_disposition` leaves, given whether the open
/// made the file (`created`; `FdOpenWindowsResponse::created`).
///
/// <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>:
/// for `CREATE_ALWAYS` and `OPEN_ALWAYS`, "if the specified file exists …
/// the function succeeds, and the last-error code is set to
/// `ERROR_ALREADY_EXISTS` (183). If the specified file does not exist …
/// the function succeeds, and the last-error code is set to zero."  The
/// other dispositions leave zero on success too (measured on the host by
/// `e2e_windows_sandbox_an_open_reports_what_it_did_as_on_the_host`).
/// Programs use the 183 to tell a replaced file from a new one.
fn win32_open_last_error(creation_disposition: u32, created: bool) -> u32 {
    match creation_disposition {
        CREATE_ALWAYS | OPEN_ALWAYS if !created => ERROR_ALREADY_EXISTS,
        _ => 0,
    }
}

/// The last-error value a failed `CreateFileW` with `creation_disposition`
/// reports for the daemon's error `code` (already a Win32 code).  An
/// exclusive create that finds the file reports `ERROR_FILE_EXISTS` (80) —
/// "If the specified file exists, the function fails and the last-error code
/// is set to `ERROR_FILE_EXISTS`" (same page, `CREATE_NEW`) — although the
/// `EEXIST` the daemon answers maps to `ERROR_ALREADY_EXISTS`, which is the
/// right code for every other call that finds a name taken (`CreateDirectoryW`,
/// `MoveFileExW`, …).
fn win32_open_failure(creation_disposition: u32, code: u32) -> u32 {
    if creation_disposition == CREATE_NEW && code == ERROR_ALREADY_EXISTS {
        ERROR_FILE_EXISTS
    } else {
        code
    }
}

/// Convert a Unix epoch timestamp to a Windows FILETIME (low, high).
fn unix_to_filetime(secs: u64, nsec: u32) -> (u32, u32) {
    const EPOCH_DIFF: u64 = 116_444_736_000_000_000;
    let intervals = secs
        .saturating_mul(10_000_000)
        .saturating_add(nsec as u64 / 100)
        .saturating_add(EPOCH_DIFF);
    (intervals as u32, (intervals >> 32) as u32)
}

fn set_last_error(code: u32) {
    unsafe { SetLastError(code) };
}

/// Returns the workspace-absolute path the daemon should consume for the
/// given input, or None if the path is outside the workspace.
fn workspace_path(input: &str) -> Option<String> {
    super::workspace_absolute(input)
}

/// Returns true if `path` matches the shim's hard skip-list and the
/// hook should pass through to the real OS API immediately, BEFORE any
/// workspace-membership check.  See `windows::skiplist` for the full
/// rationale.  Lowercase + backslash normalisation is applied here so
/// each hook just needs the original string.
fn should_skip_path(path: &str) -> bool {
    if super::nt_device_path_to_dos_path(path).is_some() {
        return false;
    }

    let normalised = path.replace('/', "\\").to_lowercase();
    is_path_skipped_normalized(&normalised)
}

// ─── Open / Create ───────────────────────────────────────────────────────────

/// Shared core of the FdOpen-via-daemon flow. Returns the HANDLE the hook
/// should hand back to the caller, or `INVALID_HANDLE_VALUE` after setting
/// the appropriate `SetLastError` value.
///
/// `api` is the API-name label used in the structured log channel — pass
/// `"CreateFileW"`, `"CreateFile2"`, etc.  `raw_path` is the path the
/// application originally provided (pre-canonicalisation); `abs_path` is
/// the workspace-absolute form the daemon will consume.
/// What the caller of [`fd_open_via_daemon`] must do next.
///
/// The `Declined` arm exists because the shim cannot itself reach the
/// KBP mount: the only route is the hook's own `call_next!`, whose
/// trampoline pointer lives in the hook body.  See
/// `super::kbp_fallback` for why calling the unhooked API on the
/// *original* path is an open "via the mount" and not a real syscall,
/// and for the fail-closed gate that makes that true.
pub(super) enum FdOpenOutcome {
    /// Forwarding succeeded (or failed in a way the application must
    /// see).  Return this HANDLE verbatim; `SetLastError` has already
    /// been applied for the failure case.
    Handle(HANDLE),
    /// `fd_open` declined forwarding for this one file
    /// (`FORWARDING_UNAVAILABLE`) **and** the KBP mount is verifiably
    /// reachable.  The hook must pass the original call through to the
    /// next hook / the real API, which resolves into the mount via the
    /// §5.8 device map.  Specified by `AgentHarborFS-Core.md`
    /// § "Per-file fallback (KBP only, never real syscalls)"; asserted by
    /// `AgentHarborFS-Core-Testing.md` T8.
    Declined,
}

/// A `CreateFileW` call as the `NtCreateFile` call it becomes
/// (<https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-createfilew>):
/// its access, the `FILE_ATTRIBUTE_*` bits of `dwFlagsAndAttributes` (the
/// low 16; the rest are flags) and its disposition — `CREATE_NEW` is
/// `FILE_CREATE`, `CREATE_ALWAYS` `FILE_OVERWRITE_IF`, `OPEN_ALWAYS`
/// `FILE_OPEN_IF`, `TRUNCATE_EXISTING` `FILE_OVERWRITE`, anything else
/// `FILE_OPEN`.
fn win32_windows_open(
    desired_access: u32,
    creation_disposition: u32,
    flags_and_attributes: u32,
) -> agentharborfs_proto::messages::WindowsOpen {
    const FILE_OPEN: u32 = 1;
    const FILE_CREATE: u32 = 2;
    const FILE_OPEN_IF: u32 = 3;
    const FILE_OVERWRITE: u32 = 4;
    const FILE_OVERWRITE_IF: u32 = 5;
    agentharborfs_proto::messages::WindowsOpen {
        desired_access,
        file_attributes: flags_and_attributes & 0xFFFF,
        create_disposition: match creation_disposition {
            CREATE_NEW => FILE_CREATE,
            CREATE_ALWAYS => FILE_OVERWRITE_IF,
            OPEN_ALWAYS => FILE_OPEN_IF,
            TRUNCATE_EXISTING => FILE_OVERWRITE,
            _ => FILE_OPEN,
        },
    }
}

unsafe fn fd_open_via_daemon(
    api: &'static str,
    raw_path: &str,
    abs_path: &str,
    desired_access: u32,
    creation_disposition: u32,
    flags_and_attributes: u32,
    inherit: bool,
) -> FdOpenOutcome {
    let mut posix_flags = win32_to_posix_flags(desired_access, creation_disposition);
    // `FILE_FLAG_OPEN_REPARSE_POINT`: open a link itself rather than its
    // target (Windows-Sandbox-Transparency M2).
    if (flags_and_attributes & FILE_FLAG_OPEN_REPARSE_POINT) != 0 {
        posix_flags |= O_NOFOLLOW;
    }
    // What the caller asked for beyond the POSIX flags, in `NtCreateFile`'s
    // terms: the daemon opens the object's copy with it, so the file system
    // decides what it decides on the host (`Local-Sandboxing-on-Windows.md`
    // § 1.2).
    let request = Request::fd_open_windows(
        abs_path.to_string(),
        posix_flags,
        0o644,
        win32_windows_open(desired_access, creation_disposition, flags_and_attributes),
    );
    match send_daemon_request(request) {
        Some(Ok(Response::FdOpenWindows(resp))) => {
            log_hook_str(api, Some(raw_path), Some(abs_path), "FdOpen", Outcome::Ok);
            // The daemon transferred ownership of the HANDLE into our process
            // via DuplicateHandle; cast back to HANDLE and return.
            let handle = resp.handle as usize as HANDLE;
            // M3.6: register the HANDLE so handle-based hooks
            // (NtSetInformationFile, GetFileInformationByHandle, etc.)
            // can map it back to the workspace path.  Only registered
            // handles incur the daemon-routing indirection in those hooks.
            // M3.7: also pass through the daemon-side fd_id (zero for
            // file opens; non-zero for directory opens — `CreateFileW`
            // on a directory path with FILE_FLAG_BACKUP_SEMANTICS hits
            // this code path).
            super::handle_map::get().register(
                handle,
                std::ffi::OsString::from(abs_path),
                super::handle_map::kind_for_daemon_open(false, resp.fd_id),
                resp.fd_id,
            );
            // What the open's object reports beyond the handle: a link's
            // reparse tag, a workspace object's identity (§ 5.8 "File
            // identity"; `super::file_identity`).
            super::handle_map::get().record_open_reply(handle, resp.reparse_tag, resp.file_index);
            if (flags_and_attributes & FILE_FLAG_DELETE_ON_CLOSE_) != 0 {
                mark_delete_on_close(api, handle, abs_path);
            }
            honor_inheritance(handle, inherit);
            // What the open did, as the host reports it — last, so nothing
            // above can overwrite it.
            set_last_error(win32_open_last_error(creation_disposition, resp.created));
            FdOpenOutcome::Handle(handle)
        }
        Some(Ok(ref resp @ Response::Error(_))) => {
            // `FORWARDING_UNAVAILABLE` is a negotiation outcome, not a
            // failure: the specified response is to open this one file
            // through the KBP mount.  Only take that route when the
            // device map is verifiably live — otherwise the pass-through
            // would reach the host workspace, which would be a sandbox
            // escape.  See `super::kbp_fallback`.
            if super::kbp_fallback::is_forwarding_declined(resp) {
                if super::kbp_fallback::kbp_fallback_available() {
                    log_hook_str(
                        api,
                        Some(raw_path),
                        Some(abs_path),
                        "KbpFallback",
                        Outcome::Ok,
                    );
                    return FdOpenOutcome::Declined;
                }
                // Fail closed. The application sees ERROR_NOT_SUPPORTED
                // (the mapping for this errno), which is diagnosable and
                // distinct from the generic failure below.
                let code = daemon_error_to_win32(resp);
                log_hook_str(
                    api,
                    Some(raw_path),
                    Some(abs_path),
                    "KbpFallbackUnavailable",
                    Outcome::Error(code),
                );
                set_last_error(code);
                return FdOpenOutcome::Handle(INVALID_HANDLE_VALUE);
            }
            let code = win32_open_failure(creation_disposition, daemon_error_to_win32(resp));
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "FdOpen",
                Outcome::Error(code),
            );
            set_last_error(code);
            FdOpenOutcome::Handle(INVALID_HANDLE_VALUE)
        }
        Some(Ok(_)) => {
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "FdOpen",
                Outcome::Error(ERROR_GEN_FAILURE),
            );
            // Unexpected response variant; treat as error.
            set_last_error(ERROR_GEN_FAILURE);
            FdOpenOutcome::Handle(INVALID_HANDLE_VALUE)
        }
        Some(Err(_)) | None => {
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "FdOpen",
                Outcome::Error(ERROR_GEN_FAILURE),
            );
            // Daemon unreachable or transport failure. Per AgentHarborFS.md:127-134,
            // NEVER fall back to the unhooked CreateFileW — fail the call.
            set_last_error(ERROR_GEN_FAILURE);
            FdOpenOutcome::Handle(INVALID_HANDLE_VALUE)
        }
    }
}

fn daemon_error_to_errno(response: &Response) -> u32 {
    match response {
        Response::Error(err) => err.code.unwrap_or(CRT_EIO),
        _ => CRT_EIO,
    }
}

/// Returns `Some(fd_or_minus_one)` when the CRT hook must report that
/// result, or `None` when `fd_open` declined forwarding for this one file
/// (`FORWARDING_UNAVAILABLE`) **and** the KBP mount is verifiably
/// reachable — in which case the caller passes the call through to the
/// real CRT `_open`, which resolves into the AgentHarborFS branch via the
/// §5.8 device map.  See `super::kbp_fallback`.
unsafe fn crt_fd_open_via_daemon(
    api: &'static str,
    raw_path: &str,
    abs_path: &str,
    oflag: i32,
    pmode: i32,
) -> Option<i32> {
    let posix_flags = crt_to_posix_flags(oflag);
    let mode = if (oflag & CRT_O_CREAT) != 0 {
        (pmode as u32) & 0o7777
    } else {
        0o644
    };
    let request = Request::fd_open(abs_path.to_string(), posix_flags, mode);

    match send_daemon_request(request) {
        Some(Ok(Response::FdOpenWindows(resp))) => {
            let handle = resp.handle as usize as HANDLE;
            let Some(open_osfhandle) = (unsafe { crt_open_osfhandle() }) else {
                unsafe {
                    set_crt_errno(CRT_EIO);
                    win32_CloseHandle(handle);
                }
                log_hook_str(
                    api,
                    Some(raw_path),
                    Some(abs_path),
                    "FdOpen",
                    Outcome::Error(CRT_EIO),
                );
                return Some(-1);
            };

            let fd_flags = crt_open_osfhandle_flags(oflag);
            let fd = unsafe { open_osfhandle(handle as isize, fd_flags) };
            if fd < 0 {
                unsafe {
                    set_crt_errno(CRT_EIO);
                    win32_CloseHandle(handle);
                }
                log_hook_str(
                    api,
                    Some(raw_path),
                    Some(abs_path),
                    "FdOpen",
                    Outcome::Error(CRT_EIO),
                );
                return Some(-1);
            }

            super::handle_map::get().register(
                handle,
                std::ffi::OsString::from(abs_path),
                super::handle_map::HandleKind::File,
                resp.fd_id,
            );
            // The CRT opens inheritable unless `_O_NOINHERIT`
            // (<https://learn.microsoft.com/cpp/c-runtime-library/reference/open-wopen>).
            honor_inheritance(handle, (oflag & CRT_O_NOINHERIT) == 0);
            log_hook_str(api, Some(raw_path), Some(abs_path), "FdOpen", Outcome::Ok);
            Some(fd)
        }
        Some(Ok(ref resp @ Response::Error(_))) => {
            // `FORWARDING_UNAVAILABLE`: per-file KBP fallback, gated on
            // positive evidence that the device map is live.  See
            // `super::kbp_fallback`.
            if super::kbp_fallback::is_forwarding_declined(resp) {
                if super::kbp_fallback::kbp_fallback_available() {
                    log_hook_str(
                        api,
                        Some(raw_path),
                        Some(abs_path),
                        "KbpFallback",
                        Outcome::Ok,
                    );
                    return None;
                }
                let errno = daemon_error_to_errno(resp);
                unsafe { set_crt_errno(errno) };
                log_hook_str(
                    api,
                    Some(raw_path),
                    Some(abs_path),
                    "KbpFallbackUnavailable",
                    Outcome::Error(errno),
                );
                return Some(-1);
            }
            let errno = daemon_error_to_errno(resp);
            unsafe { set_crt_errno(errno) };
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "FdOpen",
                Outcome::Error(errno),
            );
            Some(-1)
        }
        Some(Ok(_)) => {
            unsafe { set_crt_errno(CRT_EIO) };
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "FdOpen",
                Outcome::Error(CRT_EIO),
            );
            Some(-1)
        }
        Some(Err(_)) | None => {
            unsafe { set_crt_errno(CRT_EIO) };
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "FdOpen",
                Outcome::Error(CRT_EIO),
            );
            Some(-1)
        }
    }
}

unsafe fn call_real_crt_open(lpFileName: *const u8, oflag: i32, pmode: i32) -> i32 {
    match unsafe { real_crt_open() } {
        Some(open) => unsafe { open(lpFileName, oflag, pmode) },
        None => {
            unsafe { set_crt_errno(CRT_EIO) };
            -1
        }
    }
}

unsafe fn call_real_crt_wopen(lpFileName: *const u16, oflag: i32, pmode: i32) -> i32 {
    match unsafe { real_crt_wopen() } {
        Some(wopen) => unsafe { wopen(lpFileName, oflag, pmode) },
        None => {
            unsafe { set_crt_errno(CRT_EIO) };
            -1
        }
    }
}

unsafe fn crt_mkdir_via_daemon(api: &'static str, raw_path: &str, abs_path: &str) -> i32 {
    let request = Request::mkdir(abs_path.to_string(), 0o755);
    match send_daemon_request(request) {
        Some(Ok(Response::Mkdir(_))) => {
            log_hook_str(api, Some(raw_path), Some(abs_path), "Mkdir", Outcome::Ok);
            0
        }
        Some(Ok(ref resp @ Response::Error(_))) => {
            let errno = daemon_error_to_errno(resp);
            unsafe { set_crt_errno(errno) };
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "Mkdir",
                Outcome::Error(errno),
            );
            -1
        }
        Some(Ok(_)) => {
            unsafe { set_crt_errno(CRT_EIO) };
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "Mkdir",
                Outcome::Error(CRT_EIO),
            );
            -1
        }
        Some(Err(_)) | None => {
            unsafe { set_crt_errno(CRT_EIO) };
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "Mkdir",
                Outcome::Error(CRT_EIO),
            );
            -1
        }
    }
}

unsafe fn call_real_crt_mkdir(lpPathName: *const u8) -> i32 {
    match unsafe { real_crt_mkdir() } {
        Some(mkdir) => unsafe { mkdir(lpPathName) },
        None => {
            unsafe { set_crt_errno(CRT_EIO) };
            -1
        }
    }
}

unsafe fn call_real_crt_wmkdir(lpPathName: *const u16) -> i32 {
    match unsafe { real_crt_wmkdir() } {
        Some(wmkdir) => unsafe { wmkdir(lpPathName) },
        None => {
            unsafe { set_crt_errno(CRT_EIO) };
            -1
        }
    }
}

unsafe fn msvcrt_open_impl(
    api: &'static str,
    raw_path: &str,
    oflag: i32,
    pmode: i32,
) -> Option<i32> {
    if should_skip_path(raw_path) {
        log_hook_str(api, Some(raw_path), None, "skip", Outcome::Ok);
        return None;
    }

    let abs_path = match workspace_path(raw_path) {
        Some(p) => p,
        None => {
            log_hook_str(api, Some(raw_path), None, "passthrough", Outcome::Ok);
            return None;
        }
    };

    // `None` propagates two distinct meanings to the hook, both of which
    // want the same action (pass through to the real CRT `_open`):
    // "not our path" from the checks above, and "declined for this file,
    // open it via the KBP mount" from `crt_fd_open_via_daemon`.
    unsafe { crt_fd_open_via_daemon(api, raw_path, &abs_path, oflag, pmode) }
}

unsafe fn msvcrt_mkdir_impl(api: &'static str, raw_path: &str) -> Option<i32> {
    if should_skip_path(raw_path) {
        log_hook_str(api, Some(raw_path), None, "skip", Outcome::Ok);
        return None;
    }

    let abs_path = match workspace_path(raw_path) {
        Some(p) => p,
        None => {
            log_hook_str(api, Some(raw_path), None, "passthrough", Outcome::Ok);
            return None;
        }
    };

    Some(unsafe { crt_mkdir_via_daemon(api, raw_path, &abs_path) })
}

unsafe extern "C" fn agentharborfs_msvcrt_open(
    lpFileName: *const u8,
    oflag: i32,
    pmode: i32,
) -> i32 {
    match std::panic::catch_unwind(|| unsafe {
        if !stackable_hooks::detours_windows::hooks_enabled() || !stackable_hooks::hooks_allowed() {
            return call_real_crt_open(lpFileName, oflag, pmode);
        }

        let Some(path) = ansi_to_string(lpFileName) else {
            return call_real_crt_open(lpFileName, oflag, pmode);
        };

        let _guard = stackable_hooks::HookGuard::new();
        match msvcrt_open_impl("msvcrt!_open", &path, oflag, pmode) {
            Some(fd) => fd,
            None => call_real_crt_open(lpFileName, oflag, pmode),
        }
    }) {
        Ok(fd) => fd,
        Err(_) => unsafe { call_real_crt_open(lpFileName, oflag, pmode) },
    }
}

unsafe extern "C" fn agentharborfs_msvcrt_wopen(
    lpFileName: *const u16,
    oflag: i32,
    pmode: i32,
) -> i32 {
    match std::panic::catch_unwind(|| unsafe {
        if !stackable_hooks::detours_windows::hooks_enabled() || !stackable_hooks::hooks_allowed() {
            return call_real_crt_wopen(lpFileName, oflag, pmode);
        }

        let Some(path) = wide_to_string(lpFileName) else {
            return call_real_crt_wopen(lpFileName, oflag, pmode);
        };

        let _guard = stackable_hooks::HookGuard::new();
        match msvcrt_open_impl("msvcrt!_wopen", &path, oflag, pmode) {
            Some(fd) => fd,
            None => call_real_crt_wopen(lpFileName, oflag, pmode),
        }
    }) {
        Ok(fd) => fd,
        Err(_) => unsafe { call_real_crt_wopen(lpFileName, oflag, pmode) },
    }
}

unsafe extern "C" fn agentharborfs_msvcrt_mkdir(lpPathName: *const u8) -> i32 {
    match std::panic::catch_unwind(|| unsafe {
        if !stackable_hooks::detours_windows::hooks_enabled() || !stackable_hooks::hooks_allowed() {
            return call_real_crt_mkdir(lpPathName);
        }

        let Some(path) = ansi_to_string(lpPathName) else {
            return call_real_crt_mkdir(lpPathName);
        };

        let _guard = stackable_hooks::HookGuard::new();
        match msvcrt_mkdir_impl("msvcrt!_mkdir", &path) {
            Some(rc) => rc,
            None => call_real_crt_mkdir(lpPathName),
        }
    }) {
        Ok(rc) => rc,
        Err(_) => unsafe { call_real_crt_mkdir(lpPathName) },
    }
}

unsafe extern "C" fn agentharborfs_msvcrt_wmkdir(lpPathName: *const u16) -> i32 {
    match std::panic::catch_unwind(|| unsafe {
        if !stackable_hooks::detours_windows::hooks_enabled() || !stackable_hooks::hooks_allowed() {
            return call_real_crt_wmkdir(lpPathName);
        }

        let Some(path) = wide_to_string(lpPathName) else {
            return call_real_crt_wmkdir(lpPathName);
        };

        let _guard = stackable_hooks::HookGuard::new();
        match msvcrt_mkdir_impl("msvcrt!_wmkdir", &path) {
            Some(rc) => rc,
            None => call_real_crt_wmkdir(lpPathName),
        }
    }) {
        Ok(rc) => rc,
        Err(_) => unsafe { call_real_crt_wmkdir(lpPathName) },
    }
}

stackable_hooks::hook! {
    unsafe fn CreateFileW(
        lpFileName: *const u16,
        dwDesiredAccess: u32,
        dwShareMode: FILE_SHARE_MODE,
        lpSecurityAttributes: *const SECURITY_ATTRIBUTES,
        dwCreationDisposition: FILE_CREATION_DISPOSITION,
        dwFlagsAndAttributes: FILE_FLAGS_AND_ATTRIBUTES,
        hTemplateFile: HANDLE
    ) -> HANDLE => agentharborfs_CreateFileW {
        let path = match wide_to_string(lpFileName) {
            Some(p) => p,
            None => {
                return stackable_hooks::call_next!(
                    lpFileName, dwDesiredAccess, dwShareMode,
                    lpSecurityAttributes, dwCreationDisposition,
                    dwFlagsAndAttributes, hTemplateFile
                );
            }
        };

        // Hard skip-list: pipe paths, the shim's own DLL, MSYS2 runtime
        // DLLs.  These MUST pass through to the real CreateFileW BEFORE
        // any workspace check — see windows::skiplist module docs.
        if should_skip_path(&path) {
            log_hook_str("CreateFileW", Some(&path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(
                lpFileName, dwDesiredAccess, dwShareMode,
                lpSecurityAttributes, dwCreationDisposition,
                dwFlagsAndAttributes, hTemplateFile
            );
        }

        let abs_path = match workspace_path(&path) {
            Some(p) => p,
            None => {
                // Path outside the workspace: pass through to the real
                // CreateFileW (this is the only legitimate passthrough — the
                // shim mediates the workspace, not unrelated paths).
                log_hook_str("CreateFileW", Some(&path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(
                    lpFileName, dwDesiredAccess, dwShareMode,
                    lpSecurityAttributes, dwCreationDisposition,
                    dwFlagsAndAttributes, hTemplateFile
                );
            }
        };

        match fd_open_via_daemon(
            "CreateFileW", &path, &abs_path, dwDesiredAccess, dwCreationDisposition,
            dwFlagsAndAttributes, security_attributes_inherit(lpSecurityAttributes),
        ) {
            FdOpenOutcome::Handle(h) => h,
            // Declined for this one file, and the §5.8 device map is
            // verifiably live — so this pass-through resolves into the
            // AgentHarborFS branch, not onto the host.  T8's "same app can
            // still open via mount".
            FdOpenOutcome::Declined => stackable_hooks::call_next!(
                lpFileName, dwDesiredAccess, dwShareMode,
                lpSecurityAttributes, dwCreationDisposition,
                dwFlagsAndAttributes, hTemplateFile
            ),
        }
    }
}

stackable_hooks::hook! {
    unsafe fn CreateFileA(
        lpFileName: *const u8,
        dwDesiredAccess: u32,
        dwShareMode: FILE_SHARE_MODE,
        lpSecurityAttributes: *const SECURITY_ATTRIBUTES,
        dwCreationDisposition: FILE_CREATION_DISPOSITION,
        dwFlagsAndAttributes: FILE_FLAGS_AND_ATTRIBUTES,
        hTemplateFile: HANDLE
    ) -> HANDLE => agentharborfs_CreateFileA {
        let path = match ansi_to_string(lpFileName) {
            Some(p) => p,
            None => {
                return stackable_hooks::call_next!(
                    lpFileName, dwDesiredAccess, dwShareMode,
                    lpSecurityAttributes, dwCreationDisposition,
                    dwFlagsAndAttributes, hTemplateFile
                );
            }
        };

        if should_skip_path(&path) {
            log_hook_str("CreateFileA", Some(&path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(
                lpFileName, dwDesiredAccess, dwShareMode,
                lpSecurityAttributes, dwCreationDisposition,
                dwFlagsAndAttributes, hTemplateFile
            );
        }

        let abs_path = match workspace_path(&path) {
            Some(p) => p,
            None => {
                log_hook_str("CreateFileA", Some(&path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(
                    lpFileName, dwDesiredAccess, dwShareMode,
                    lpSecurityAttributes, dwCreationDisposition,
                    dwFlagsAndAttributes, hTemplateFile
                );
            }
        };

        match fd_open_via_daemon(
            "CreateFileA",
            &path,
            &abs_path,
            dwDesiredAccess,
            dwCreationDisposition,
            dwFlagsAndAttributes,
            security_attributes_inherit(lpSecurityAttributes),
        ) {
            FdOpenOutcome::Handle(h) => h,
            FdOpenOutcome::Declined => stackable_hooks::call_next!(
                lpFileName, dwDesiredAccess, dwShareMode,
                lpSecurityAttributes, dwCreationDisposition,
                dwFlagsAndAttributes, hTemplateFile
            ),
        }
    }
}

stackable_hooks::hook! {
    unsafe fn CreateFile2(
        lpFileName: *const u16,
        dwDesiredAccess: u32,
        dwShareMode: u32,
        dwCreationDisposition: u32,
        pCreateExParams: *const core::ffi::c_void
    ) -> HANDLE => agentharborfs_CreateFile2 {
        let path = match wide_to_string(lpFileName) {
            Some(p) => p,
            None => {
                return stackable_hooks::call_next!(
                    lpFileName, dwDesiredAccess, dwShareMode,
                    dwCreationDisposition, pCreateExParams
                );
            }
        };

        if should_skip_path(&path) {
            log_hook_str("CreateFile2", Some(&path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(
                lpFileName, dwDesiredAccess, dwShareMode,
                dwCreationDisposition, pCreateExParams
            );
        }

        let abs_path = match workspace_path(&path) {
            Some(p) => p,
            None => {
                log_hook_str("CreateFile2", Some(&path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(
                    lpFileName, dwDesiredAccess, dwShareMode,
                    dwCreationDisposition, pCreateExParams
                );
            }
        };

        // `CREATEFILE2_EXTENDED_PARAMETERS.dwFileFlags` (offset 8, after
        // `dwSize` and `dwFileAttributes`) carries the `FILE_FLAG_*` bits.
        let file_flags = if pCreateExParams.is_null() {
            0
        } else {
            unsafe { *(pCreateExParams as *const u32).add(2) }
        };
        match fd_open_via_daemon(
            "CreateFile2", &path, &abs_path, dwDesiredAccess, dwCreationDisposition,
            file_flags, create_file2_inherit(pCreateExParams),
        ) {
            FdOpenOutcome::Handle(h) => h,
            FdOpenOutcome::Declined => stackable_hooks::call_next!(
                lpFileName, dwDesiredAccess, dwShareMode,
                dwCreationDisposition, pCreateExParams
            ),
        }
    }
}

// ─── Path-based metadata ─────────────────────────────────────────────────────

stackable_hooks::hook! {
    unsafe fn GetFileAttributesExW(
        lpFileName: *const u16,
        fInfoLevelId: u32,
        lpFileInformation: *mut core::ffi::c_void
    ) -> i32 => agentharborfs_GetFileAttributesExW {
        let path = match wide_to_string(lpFileName) {
            Some(p) => p,
            None => {
                return stackable_hooks::call_next!(lpFileName, fInfoLevelId, lpFileInformation);
            }
        };

        if should_skip_path(&path) {
            log_hook_str("GetFileAttributesExW", Some(&path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(lpFileName, fInfoLevelId, lpFileInformation);
        }

        let abs_path = match workspace_path(&path) {
            Some(p) => p,
            None => {
                log_hook_str("GetFileAttributesExW", Some(&path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(lpFileName, fInfoLevelId, lpFileInformation);
            }
        };

        let raw_path = path.clone();
        let log_path = abs_path.clone();
        // `lstat`, not `stat`: like NTFS, `GetFileAttributesExW` describes a
        // link itself, not its target
        // (<https://learn.microsoft.com/windows/win32/fileio/symbolic-link-effects-on-file-systems-functions>).
        let request = Request::lstat(abs_path.clone());
        match send_daemon_request(request) {
            Some(Ok(Response::Lstat(stat_resp))) => {
                if fInfoLevelId != 0 || lpFileInformation.is_null() {
                    log_hook_str("GetFileAttributesExW", Some(&raw_path), Some(&log_path), "Stat", Outcome::Error(ERROR_INVALID_PARAMETER));
                    set_last_error(ERROR_INVALID_PARAMETER);
                    return 0;
                }

                let mut stat = stat_resp.stat;
                let file_attributes =
                    super::links::file_attributes_for(&stat, &abs_path, stat_resp.file_attributes);
                if super::links::stat_is_link(&stat) {
                    stat.st_size = 0; // a link has no data of its own
                }
                let stat = &stat;

                let (ft_create_low, ft_create_high) = unix_to_filetime(stat.st_ctime, stat.st_ctime_nsec);
                let (ft_access_low, ft_access_high) = unix_to_filetime(stat.st_atime, stat.st_atime_nsec);
                let (ft_write_low, ft_write_high) = unix_to_filetime(stat.st_mtime, stat.st_mtime_nsec);

                let attr_data = lpFileInformation as *mut WIN32_FILE_ATTRIBUTE_DATA;
                unsafe {
                    (*attr_data).dwFileAttributes = file_attributes;
                    (*attr_data).ftCreationTime.dwLowDateTime = ft_create_low;
                    (*attr_data).ftCreationTime.dwHighDateTime = ft_create_high;
                    (*attr_data).ftLastAccessTime.dwLowDateTime = ft_access_low;
                    (*attr_data).ftLastAccessTime.dwHighDateTime = ft_access_high;
                    (*attr_data).ftLastWriteTime.dwLowDateTime = ft_write_low;
                    (*attr_data).ftLastWriteTime.dwHighDateTime = ft_write_high;
                    (*attr_data).nFileSizeHigh = (stat.st_size >> 32) as u32;
                    (*attr_data).nFileSizeLow = stat.st_size as u32;
                }
                log_hook_str("GetFileAttributesExW", Some(&raw_path), Some(&log_path), "Stat", Outcome::Ok);
                1 // TRUE
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                let code = daemon_error_to_win32(resp);
                log_hook_str("GetFileAttributesExW", Some(&raw_path), Some(&log_path), "Stat", Outcome::Error(code));
                set_last_error(code);
                0
            }
            Some(Ok(_)) => {
                log_hook_str("GetFileAttributesExW", Some(&raw_path), Some(&log_path), "Stat", Outcome::Error(ERROR_GEN_FAILURE));
                set_last_error(ERROR_GEN_FAILURE);
                0
            }
            Some(Err(_)) | None => {
                log_hook_str("GetFileAttributesExW", Some(&raw_path), Some(&log_path), "Stat", Outcome::Error(ERROR_GEN_FAILURE));
                set_last_error(ERROR_GEN_FAILURE);
                0
            }
        }
    }
}

stackable_hooks::hook! {
    unsafe fn GetFileAttributesW(
        lpFileName: *const u16
    ) -> u32 => agentharborfs_GetFileAttributesW {
        let path = match wide_to_string(lpFileName) {
            Some(p) => p,
            None => {
                return stackable_hooks::call_next!(lpFileName);
            }
        };

        if should_skip_path(&path) {
            log_hook_str("GetFileAttributesW", Some(&path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(lpFileName);
        }

        let abs_path = match workspace_path(&path) {
            Some(p) => p,
            None => {
                log_hook_str("GetFileAttributesW", Some(&path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(lpFileName);
            }
        };

        let raw_path = path.clone();
        let log_path = abs_path.clone();
        // `lstat`: a link reports its own attributes, as on NTFS.
        let request = Request::lstat(abs_path.clone());
        match send_daemon_request(request) {
            Some(Ok(Response::Lstat(stat_resp))) => {
                log_hook_str("GetFileAttributesW", Some(&raw_path), Some(&log_path), "Stat", Outcome::Ok);
                super::links::file_attributes_for(
                    &stat_resp.stat,
                    &abs_path,
                    stat_resp.file_attributes,
                )
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                let code = daemon_error_to_win32(resp);
                log_hook_str("GetFileAttributesW", Some(&raw_path), Some(&log_path), "Stat", Outcome::Error(code));
                set_last_error(code);
                INVALID_FILE_ATTRIBUTES
            }
            Some(Ok(_)) | Some(Err(_)) | None => {
                log_hook_str("GetFileAttributesW", Some(&raw_path), Some(&log_path), "Stat", Outcome::Error(ERROR_GEN_FAILURE));
                set_last_error(ERROR_GEN_FAILURE);
                INVALID_FILE_ATTRIBUTES
            }
        }
    }
}

stackable_hooks::hook! {
    unsafe fn SetFileAttributesW(
        lpFileName: *const u16,
        dwFileAttributes: u32
    ) -> i32 => agentharborfs_SetFileAttributesW {
        let path = match wide_to_string(lpFileName) {
            Some(p) => p,
            None => {
                return stackable_hooks::call_next!(lpFileName, dwFileAttributes);
            }
        };

        if should_skip_path(&path) {
            log_hook_str("SetFileAttributesW", Some(&path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(lpFileName, dwFileAttributes);
        }

        let abs_path = match workspace_path(&path) {
            Some(p) => p,
            None => {
                log_hook_str("SetFileAttributesW", Some(&path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(lpFileName, dwFileAttributes);
            }
        };

        // The object's attributes are the ones its copy in the branch has
        // (`Local-Sandboxing-on-Windows.md` § 1.2): set them there, as the
        // real `SetFileAttributesW` sets them — the object opened for
        // `FILE_WRITE_ATTRIBUTES` only (which a read-only file grants), a
        // link itself rather than its target, and `FILE_BASIC_INFO` with the
        // settable bits, `FILE_ATTRIBUTE_NORMAL` or-ed in so that "none" is
        // never 0 ("unchanged").
        const FILE_READ_ATTRIBUTES: u32 = 0x0080;
        const SYNCHRONIZE: u32 = 0x0010_0000;
        const FILE_OPEN: u32 = 1;
        const SETTABLE: u32 = 0x31a7;
        const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
        let raw_path = path.clone();
        let log_path = abs_path.clone();
        let request = Request::fd_open_windows(
            abs_path,
            O_WRONLY | O_NOFOLLOW,
            0o644,
            agentharborfs_proto::messages::WindowsOpen {
                desired_access: FILE_WRITE_ATTRIBUTES | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                file_attributes: 0,
                create_disposition: FILE_OPEN,
            },
        );
        let handle = match send_daemon_request(request) {
            Some(Ok(Response::FdOpenWindows(resp))) => {
                // A directory's open also opened a daemon-side listing
                // stream, which this open will never read.
                if resp.fd_id != 0 {
                    let _ = send_daemon_request(Request::dir_close(resp.fd_id));
                }
                resp.handle as usize as HANDLE
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                let code = daemon_error_to_win32(resp);
                log_hook_str("SetFileAttributesW", Some(&raw_path), Some(&log_path), "FdOpen", Outcome::Error(code));
                set_last_error(code);
                return 0;
            }
            Some(Ok(_)) | Some(Err(_)) | None => {
                log_hook_str("SetFileAttributesW", Some(&raw_path), Some(&log_path), "FdOpen", Outcome::Error(ERROR_GEN_FAILURE));
                set_last_error(ERROR_GEN_FAILURE);
                return 0;
            }
        };
        let basic = windows_sys::Win32::Storage::FileSystem::FILE_BASIC_INFO {
            CreationTime: 0,
            LastAccessTime: 0,
            LastWriteTime: 0,
            ChangeTime: 0,
            FileAttributes: (dwFileAttributes & SETTABLE) | FILE_ATTRIBUTE_NORMAL,
        };
        // The handle is the daemon's, on the copy, and never registered:
        // set and close it on the unhooked functions.
        let _guard = stackable_hooks::HookGuard::new();
        // SAFETY: `handle` is live; `basic` is readable for its size.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::SetFileInformationByHandle(
                handle,
                windows_sys::Win32::Storage::FileSystem::FileBasicInfo,
                (&basic as *const windows_sys::Win32::Storage::FileSystem::FILE_BASIC_INFO).cast(),
                std::mem::size_of::<windows_sys::Win32::Storage::FileSystem::FILE_BASIC_INFO>()
                    as u32,
            )
        };
        // SAFETY: reads this thread's last-error value.
        let code = if ok == 0 { unsafe { windows_sys::Win32::Foundation::GetLastError() } } else { 0 };
        // SAFETY: closes the handle the daemon duplicated into this process.
        unsafe { win32_CloseHandle(handle) };
        if ok == 0 {
            log_hook_str("SetFileAttributesW", Some(&raw_path), Some(&log_path), "SetBasicInfo", Outcome::Error(code));
            set_last_error(code);
            return 0;
        }
        log_hook_str("SetFileAttributesW", Some(&raw_path), Some(&log_path), "SetBasicInfo", Outcome::Ok);
        1
    }
}

// ─── Delete / rmdir / mkdir / rename / link ─────────────────────────────────

stackable_hooks::hook! {
    unsafe fn DeleteFileW(lpFileName: *const u16) -> i32 => agentharborfs_DeleteFileW {
        let path = match wide_to_string(lpFileName) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(lpFileName),
        };

        if should_skip_path(&path) {
            log_hook_str("DeleteFileW", Some(&path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(lpFileName);
        }

        let abs_path = match workspace_path(&path) {
            Some(p) => p,
            None => {
                log_hook_str("DeleteFileW", Some(&path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(lpFileName);
            }
        };

        let raw_path = path.clone();
        let log_path = abs_path.clone();
        // A read-only file is not deleted: NTFS refuses it
        // (`STATUS_CANNOT_DELETE`, which `DeleteFileW` reports as
        // `ERROR_ACCESS_DENIED`,
        // <https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-deletefilew>),
        // and the object's attributes are what a path query of it reports
        // (`Local-Sandboxing-on-Windows.md` § 1.2).
        if let Some(Ok(Response::Lstat(stat_resp))) =
            send_daemon_request(Request::lstat(abs_path.clone()))
        {
            const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
            if !super::links::stat_is_link(&stat_resp.stat)
                && stat_resp.file_attributes & FILE_ATTRIBUTE_READONLY != 0
            {
                log_hook_str("DeleteFileW", Some(&raw_path), Some(&log_path), "Unlink", Outcome::Error(ERROR_ACCESS_DENIED));
                set_last_error(ERROR_ACCESS_DENIED);
                return 0;
            }
        }
        let request = Request::unlink(abs_path);
        match send_daemon_request(request) {
            Some(Ok(Response::Unlink(_))) => {
                log_hook_str("DeleteFileW", Some(&raw_path), Some(&log_path), "Unlink", Outcome::Ok);
                1
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                let code = daemon_error_to_win32(resp);
                log_hook_str("DeleteFileW", Some(&raw_path), Some(&log_path), "Unlink", Outcome::Error(code));
                set_last_error(code);
                0
            }
            Some(Ok(_)) | Some(Err(_)) | None => {
                log_hook_str("DeleteFileW", Some(&raw_path), Some(&log_path), "Unlink", Outcome::Error(ERROR_GEN_FAILURE));
                set_last_error(ERROR_GEN_FAILURE);
                0
            }
        }
    }
}

stackable_hooks::hook! {
    unsafe fn RemoveDirectoryW(lpPathName: *const u16) -> i32 => agentharborfs_RemoveDirectoryW {
        let path = match wide_to_string(lpPathName) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(lpPathName),
        };

        if should_skip_path(&path) {
            log_hook_str("RemoveDirectoryW", Some(&path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(lpPathName);
        }

        let abs_path = match workspace_path(&path) {
            Some(p) => p,
            None => {
                log_hook_str("RemoveDirectoryW", Some(&path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(lpPathName);
            }
        };

        let raw_path = path.clone();
        let log_path = abs_path.clone();
        let request = Request::rmdir(abs_path);
        match send_daemon_request(request) {
            Some(Ok(Response::Rmdir(_))) => {
                log_hook_str("RemoveDirectoryW", Some(&raw_path), Some(&log_path), "Rmdir", Outcome::Ok);
                1
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                let code = daemon_error_to_win32(resp);
                log_hook_str("RemoveDirectoryW", Some(&raw_path), Some(&log_path), "Rmdir", Outcome::Error(code));
                set_last_error(code);
                0
            }
            Some(Ok(_)) | Some(Err(_)) | None => {
                log_hook_str("RemoveDirectoryW", Some(&raw_path), Some(&log_path), "Rmdir", Outcome::Error(ERROR_GEN_FAILURE));
                set_last_error(ERROR_GEN_FAILURE);
                0
            }
        }
    }
}

stackable_hooks::hook! {
    unsafe fn CreateDirectoryW(
        lpPathName: *const u16,
        lpSecurityAttributes: *const SECURITY_ATTRIBUTES
    ) -> i32 => agentharborfs_CreateDirectoryW {
        let path = match wide_to_string(lpPathName) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(lpPathName, lpSecurityAttributes),
        };

        if should_skip_path(&path) {
            log_hook_str("CreateDirectoryW", Some(&path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(lpPathName, lpSecurityAttributes);
        }

        let abs_path = match workspace_path(&path) {
            Some(p) => p,
            None => {
                // ── M4 (spec §5.2 row 3, `ReadOnlyPassthrough`) ──────
                // Directory creation is a WRITE.  Before this branch
                // existed, an out-of-workspace `mkdir` fell through to
                // the real `CreateDirectoryW` and created the directory
                // on host NTFS — visible in the shim log as
                // `hook=CreateDirectoryW req=passthrough outcome=ok`
                // — even though the very next `CreateFileW` on a path
                // inside it was correctly denied.  Directory creation
                // was simply missing from the write-deny set.
                //
                // Order mirrors `nt_hooks::NtCreateFile` exactly:
                //   blacklist → overlay-cache → carveout → ancestor →
                //   outside-workspace deny → passthrough.
                if super::is_blacklisted(&path) {
                    log_hook_str("CreateDirectoryW", Some(&path), None, "blacklisted", Outcome::Error(ERROR_ACCESS_DENIED));
                    set_last_error(ERROR_ACCESS_DENIED);
                    return 0;
                }
                // Spec §5.2 row 2: `--overlay` roots sit outside the
                // workspace but must route through the daemon so the
                // mkdir copies up into the session backstore instead of
                // mutating the host cache.
                if super::is_overlay_cache(&path) {
                    if let Some(abs) = super::canonicalize_for_daemon(&path) {
                        let raw_path = path.clone();
                        let request = Request::mkdir(abs.clone(), 0o755);
                        return match send_daemon_request(request) {
                            Some(Ok(Response::Mkdir(_))) => {
                                log_hook_str("CreateDirectoryW", Some(&raw_path), Some(&abs), "Mkdir", Outcome::Ok);
                                1
                            }
                            Some(Ok(ref resp @ Response::Error(_))) => {
                                let code = daemon_error_to_win32(resp);
                                log_hook_str("CreateDirectoryW", Some(&raw_path), Some(&abs), "Mkdir", Outcome::Error(code));
                                set_last_error(code);
                                0
                            }
                            Some(Ok(_)) | Some(Err(_)) | None => {
                                log_hook_str("CreateDirectoryW", Some(&raw_path), Some(&abs), "Mkdir", Outcome::Error(ERROR_GEN_FAILURE));
                                set_last_error(ERROR_GEN_FAILURE);
                                0
                            }
                        };
                    }
                }
                // Spec §5.2 row 4: `--mount-rw` carveouts are the
                // sanctioned outside-workspace write path.
                if super::is_carveout(&path) {
                    log_hook_str("CreateDirectoryW", Some(&path), None, "carveout-passthrough", Outcome::Ok);
                    return stackable_hooks::call_next!(lpPathName, lpSecurityAttributes);
                }
                // `mkdir -p` walks the workspace's own ancestors
                // (`D:\`, `D:\ah`, `D:\ah\dev`, …).  Those exist on the
                // host by construction, so answer exactly what the real
                // API would — ERROR_ALREADY_EXISTS — WITHOUT calling it.
                // Nothing is created; the recursive mkdir proceeds.
                if super::is_workspace_ancestor_dir(&path) {
                    log_hook_str("CreateDirectoryW", Some(&path), None, "workspace-ancestor", Outcome::Error(ERROR_ALREADY_EXISTS));
                    set_last_error(ERROR_ALREADY_EXISTS);
                    return 0;
                }
                if super::is_outside_workspace_fs_path(&path) {
                    // An outside-workspace directory that ALREADY exists
                    // creates nothing: the real API answers
                    // ERROR_ALREADY_EXISTS and leaves the host untouched,
                    // so read-only passthrough must answer the same.
                    // Denying instead broke every recursive mkdir whose
                    // target lies outside the workspace *and* outside the
                    // workspace's own ancestor chain — the walk aborts on
                    // the first pre-existing component.  See
                    // `super::host_path_exists`.
                    if super::host_path_exists(&path) {
                        log_hook_str("CreateDirectoryW", Some(&path), None, "ro-passthrough-exists", Outcome::Error(ERROR_ALREADY_EXISTS));
                        set_last_error(ERROR_ALREADY_EXISTS);
                        return 0;
                    }
                    log_hook_str("CreateDirectoryW", Some(&path), None, "ro-passthrough-write-deny", Outcome::Error(ERROR_ACCESS_DENIED));
                    set_last_error(ERROR_ACCESS_DENIED);
                    return 0;
                }
                log_hook_str("CreateDirectoryW", Some(&path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(lpPathName, lpSecurityAttributes);
            }
        };

        let raw_path = path.clone();
        let log_path = abs_path.clone();
        let request = Request::mkdir(abs_path, 0o755);
        match send_daemon_request(request) {
            Some(Ok(Response::Mkdir(_))) => {
                log_hook_str("CreateDirectoryW", Some(&raw_path), Some(&log_path), "Mkdir", Outcome::Ok);
                1
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                let code = daemon_error_to_win32(resp);
                log_hook_str("CreateDirectoryW", Some(&raw_path), Some(&log_path), "Mkdir", Outcome::Error(code));
                set_last_error(code);
                0
            }
            Some(Ok(_)) | Some(Err(_)) | None => {
                log_hook_str("CreateDirectoryW", Some(&raw_path), Some(&log_path), "Mkdir", Outcome::Error(ERROR_GEN_FAILURE));
                set_last_error(ERROR_GEN_FAILURE);
                0
            }
        }
    }
}

/// Shared rename implementation for `MoveFile{Ex,W,WithProgress}W`.
/// `api` is the structured-log label for the calling hook
/// (e.g. `"MoveFileExW"`).
unsafe fn rename_via_daemon(
    api: &'static str,
    old_w: *const u16,
    new_w: *const u16,
) -> Option<i32> {
    let old_path = wide_to_string(old_w)?;
    let new_path = wide_to_string(new_w)?;
    // If either side is on the skip-list, refuse to handle it here —
    // return None so the caller passes through to the real OS API
    // with the original wide-pointer arguments intact.
    if should_skip_path(&old_path) || should_skip_path(&new_path) {
        log_hook_str(api, Some(&old_path), Some(&new_path), "skip", Outcome::Ok);
        return None;
    }
    let old_abs = workspace_path(&old_path)?;
    let new_abs = workspace_path(&new_path)?;

    let raw_combined = format!("{} -> {}", old_path, new_path);
    let resolved_combined = format!("{} -> {}", old_abs, new_abs);
    let request = Request::rename(old_abs, new_abs);
    Some(match send_daemon_request(request) {
        Some(Ok(Response::Rename(_))) => {
            log_hook_str(
                api,
                Some(&raw_combined),
                Some(&resolved_combined),
                "Rename",
                Outcome::Ok,
            );
            1
        }
        Some(Ok(ref resp @ Response::Error(_))) => {
            let code = daemon_error_to_win32(resp);
            log_hook_str(
                api,
                Some(&raw_combined),
                Some(&resolved_combined),
                "Rename",
                Outcome::Error(code),
            );
            set_last_error(code);
            0
        }
        Some(Ok(_)) | Some(Err(_)) | None => {
            log_hook_str(
                api,
                Some(&raw_combined),
                Some(&resolved_combined),
                "Rename",
                Outcome::Error(ERROR_GEN_FAILURE),
            );
            set_last_error(ERROR_GEN_FAILURE);
            0
        }
    })
}

stackable_hooks::hook! {
    unsafe fn MoveFileExW(
        lpExistingFileName: *const u16,
        lpNewFileName: *const u16,
        dwFlags: u32
    ) -> i32 => agentharborfs_MoveFileExW {
        let _ = dwFlags; // MOVEFILE_REPLACE_EXISTING / etc — daemon's rename already replaces
        match rename_via_daemon("MoveFileExW", lpExistingFileName, lpNewFileName) {
            Some(r) => r,
            None => stackable_hooks::call_next!(lpExistingFileName, lpNewFileName, dwFlags),
        }
    }
}

stackable_hooks::hook! {
    unsafe fn MoveFileW(
        lpExistingFileName: *const u16,
        lpNewFileName: *const u16
    ) -> i32 => agentharborfs_MoveFileW {
        match rename_via_daemon("MoveFileW", lpExistingFileName, lpNewFileName) {
            Some(r) => r,
            None => stackable_hooks::call_next!(lpExistingFileName, lpNewFileName),
        }
    }
}

stackable_hooks::hook! {
    unsafe fn MoveFileWithProgressW(
        lpExistingFileName: *const u16,
        lpNewFileName: *const u16,
        lpProgressRoutine: *const core::ffi::c_void,
        lpData: *const core::ffi::c_void,
        dwFlags: u32
    ) -> i32 => agentharborfs_MoveFileWithProgressW {
        let _ = (lpProgressRoutine, lpData, dwFlags);
        match rename_via_daemon("MoveFileWithProgressW", lpExistingFileName, lpNewFileName) {
            Some(r) => r,
            None => stackable_hooks::call_next!(
                lpExistingFileName, lpNewFileName, lpProgressRoutine, lpData, dwFlags
            ),
        }
    }
}

stackable_hooks::hook! {
    unsafe fn ReplaceFileW(
        lpReplacedFileName: *const u16,
        lpReplacementFileName: *const u16,
        lpBackupFileName: *const u16,
        dwReplaceFlags: u32,
        lpExclude: *const core::ffi::c_void,
        lpReserved: *const core::ffi::c_void
    ) -> i32 => agentharborfs_ReplaceFileW {
        let _ = (lpBackupFileName, dwReplaceFlags, lpExclude, lpReserved);
        // Treat ReplaceFileW as a rename of replacement → replaced.
        // The backup-file step is best-effort and we skip it for now (it
        // doesn't affect the isolation property — any backup file requested
        // is *also* a workspace path and would route through the shim).
        match rename_via_daemon("ReplaceFileW", lpReplacementFileName, lpReplacedFileName) {
            Some(r) => r,
            None => stackable_hooks::call_next!(
                lpReplacedFileName, lpReplacementFileName, lpBackupFileName,
                dwReplaceFlags, lpExclude, lpReserved
            ),
        }
    }
}

stackable_hooks::hook! {
    unsafe fn CreateHardLinkW(
        lpFileName: *const u16,
        lpExistingFileName: *const u16,
        lpSecurityAttributes: *const SECURITY_ATTRIBUTES
    ) -> i32 => agentharborfs_CreateHardLinkW {
        let new_path = match wide_to_string(lpFileName) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(
                lpFileName, lpExistingFileName, lpSecurityAttributes
            ),
        };
        let old_path = match wide_to_string(lpExistingFileName) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(
                lpFileName, lpExistingFileName, lpSecurityAttributes
            ),
        };

        if should_skip_path(&new_path) || should_skip_path(&old_path) {
            log_hook_str("CreateHardLinkW", Some(&old_path), Some(&new_path), "skip", Outcome::Ok);
            return stackable_hooks::call_next!(
                lpFileName, lpExistingFileName, lpSecurityAttributes
            );
        }

        let new_abs = match workspace_path(&new_path) {
            Some(p) => p,
            None => {
                log_hook_str("CreateHardLinkW", Some(&new_path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(
                    lpFileName, lpExistingFileName, lpSecurityAttributes
                );
            }
        };
        let old_abs = match workspace_path(&old_path) {
            Some(p) => p,
            None => {
                // Cross-fs hardlink: source lives on the host filesystem,
                // destination lives inside the AgentHarborFS overlay.  These are
                // logically different volumes (the overlay's `FILE_ID_INFO`
                // namespace does not overlap with the host's NTFS namespace),
                // so the operation has no valid "real" link semantics —
                // a `BOOL TRUE` here would mislead the caller because no
                // subsequent inode-identity probe could match.
                //
                // Surface `ERROR_NOT_SAME_DEVICE` (Win32 17, POSIX EXDEV).
                // Every callsite that cares (git, cp, GNU coreutils, …)
                // already has a tested fallback for this: they reopen the
                // source for read, the dest for write, and stream-copy.
                // That fallback path naturally routes through the shim's
                // ordinary `CreateFileW`/`WriteFile` hooks, which DO
                // correctly land the destination in the AgentHarborFS upper
                // layer.  Pretending the link succeeded — even by content-
                // copying the bytes through the daemon — fails git's
                // post-link verification: it reads source and dest,
                // computes a checksum/inode match, and aborts with
                // "hardlink different from source".
                const ERROR_NOT_SAME_DEVICE: u32 = 17;
                log_hook_str(
                    "CreateHardLinkW",
                    Some(&old_path),
                    Some(&new_abs),
                    "ExDev",
                    Outcome::Error(ERROR_NOT_SAME_DEVICE),
                );
                set_last_error(ERROR_NOT_SAME_DEVICE);
                return 0;
            }
        };

        let raw_combined = format!("{} -> {}", old_path, new_path);
        let resolved_combined = format!("{} -> {}", old_abs, new_abs);
        let request = Request::link(old_abs, new_abs);
        match send_daemon_request(request) {
            Some(Ok(Response::Link(_))) => {
                log_hook_str("CreateHardLinkW", Some(&raw_combined), Some(&resolved_combined), "Link", Outcome::Ok);
                1
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                let code = daemon_error_to_win32(resp);
                log_hook_str("CreateHardLinkW", Some(&raw_combined), Some(&resolved_combined), "Link", Outcome::Error(code));
                set_last_error(code);
                0
            }
            Some(Ok(_)) | Some(Err(_)) | None => {
                log_hook_str("CreateHardLinkW", Some(&raw_combined), Some(&resolved_combined), "Link", Outcome::Error(ERROR_GEN_FAILURE));
                set_last_error(ERROR_GEN_FAILURE);
                0
            }
        }
    }
}

stackable_hooks::hook! {
    unsafe fn CreateSymbolicLinkW(
        lpSymlinkFileName: *const u16,
        lpTargetFileName: *const u16,
        dwFlags: u32
    ) -> u8 => agentharborfs_CreateSymbolicLinkW {
        let link_path = match wide_to_string(lpSymlinkFileName) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(
                lpSymlinkFileName, lpTargetFileName, dwFlags
            ),
        };
        let target = match wide_to_string(lpTargetFileName) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(
                lpSymlinkFileName, lpTargetFileName, dwFlags
            ),
        };

        if should_skip_path(&link_path) {
            log_hook_str("CreateSymbolicLinkW", Some(&link_path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(
                lpSymlinkFileName, lpTargetFileName, dwFlags
            );
        }

        let link_abs = match workspace_path(&link_path) {
            Some(p) => p,
            None => {
                // Outside the workspace the link is the host's to create —
                // in a writable carve-out it is host state by declaration
                // (§ 1.2); elsewhere the read-only-passthrough write-deny of
                // the `NtCreateFile` it lowers to answers.  Whatever it points
                // at, every access through it is classified by its resolved
                // target (`super::resolve_carveout_links`), so a target in the
                // workspace or a blacklisted directory is no reason to refuse
                // it (Windows-Sandbox-Transparency M3).
                log_hook_str("CreateSymbolicLinkW", Some(&link_path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(
                    lpSymlinkFileName, lpTargetFileName, dwFlags
                );
            }
        };

        let raw_combined = format!("{} -> {}", link_path, target);
        let resolved_combined = format!("{} -> {}", link_abs, target);
        // A link node in the branch (Windows-Sandbox-Transparency M2): the
        // kind `dwFlags` asks for, and the target as NTFS stores it (an
        // absolute one as its `\??\` NT path), so reading it back answers as
        // outside the sandbox.
        const SYMBOLIC_LINK_FLAG_DIRECTORY: u32 = 0x1;
        let kind = if (dwFlags & SYMBOLIC_LINK_FLAG_DIRECTORY) != 0 {
            agentharborfs_proto::messages::LINK_KIND_DIRECTORY_SYMLINK
        } else {
            agentharborfs_proto::messages::LINK_KIND_SYMLINK
        };
        let request = Request::link_create(
            link_abs,
            super::links::symlink_substitute_name(&target),
            kind,
            false,
        );
        match send_daemon_request(request) {
            Some(Ok(Response::LinkCreate(_))) => {
                log_hook_str("CreateSymbolicLinkW", Some(&raw_combined), Some(&resolved_combined), "Symlink", Outcome::Ok);
                1
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                let code = daemon_error_to_win32(resp);
                log_hook_str("CreateSymbolicLinkW", Some(&raw_combined), Some(&resolved_combined), "Symlink", Outcome::Error(code));
                set_last_error(code);
                0
            }
            Some(Ok(_)) | Some(Err(_)) | None => {
                log_hook_str("CreateSymbolicLinkW", Some(&raw_combined), Some(&resolved_combined), "Symlink", Outcome::Error(ERROR_GEN_FAILURE));
                set_last_error(ERROR_GEN_FAILURE);
                0
            }
        }
    }
}

// ─── Drive-letter aliases (§ 1.2, § 5.8, § 5.11) ───────────────────────────
//
// `subst`, and any tool that calls `DefineDosDevice` directly, define a
// drive-letter alias.  Unhooked, the call is serviced by CSRSS in the caller's
// logon-session DOS device map — the HOST's — so it never goes there: a
// drive-letter (re)definition or removal is carried out by the launcher's
// alias broker in the session's private device map, owned by the session
// (`super::alias_broker`, Windows-Sandbox-Transparency M5).  This covers both
// the direct API and `subst.exe`, a same-architecture child the shim is
// injected into whose `DefineDosDeviceW` call lands here.  Non-drive device
// definitions (COM-port remaps, etc.) pass through.
//
// Refused with `ERROR_ACCESS_DENIED`: any drive letter when the session has no
// private device map (the § 5.8 safety net is off — § 2.1), and the letters
// the session itself depends on (`super::is_reserved_drive_letter`).

/// `DefineDosDevice` of a drive letter, inside the session. `None` when
/// `name` is not a drive letter (the call passes through).
fn define_dos_device_in_session(
    api: &'static str,
    flags: u32,
    name: &str,
    target: Option<String>,
) -> Option<Result<(), u32>> {
    use super::alias_broker::{ERROR_ACCESS_DENIED as DENIED, ERROR_INVALID_PARAMETER};
    use ah_win_device_map::alias::{AliasRequest, DDD_RAW_TARGET_PATH};
    let letter = ah_win_device_map::alias::drive_letter_of_device_name(name)?;
    let target = target.filter(|t| !t.is_empty());
    // No private map to put it in (§ 2.1), or a letter the session depends on.
    let result = if super::alias_broker::broker_pipe().is_none()
        || super::is_reserved_drive_letter(letter)
    {
        Err(DENIED)
    } else {
        // A DOS target is made absolute against the caller's current
        // directory here, in the caller, as `DefineDosDevice` does before it
        // reaches CSRSS.
        let target = match target.as_deref() {
            Some(t) if flags & DDD_RAW_TARGET_PATH == 0 => match full_path_name(t) {
                Some(full) => Ok(Some(full)),
                None => Err(ERROR_INVALID_PARAMETER),
            },
            _ => Ok(target.clone()),
        };
        target.and_then(|target| {
            match super::alias_broker::send(&AliasRequest {
                flags,
                letter,
                target,
                exclusive: false,
            }) {
                0 => Ok(()),
                code => Err(code),
            }
        })
    };
    let outcome = match result {
        Ok(()) => Outcome::Ok,
        Err(code) => Outcome::Error(code),
    };
    log_hook_str(
        api,
        Some(name),
        target.as_deref(),
        "session-drive-alias",
        outcome,
    );
    Some(result)
}

/// `GetFullPathNameW(path)`, outside this shim's own hooks.
fn full_path_name(path: &str) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::GetFullPathNameW;
    let _guard = stackable_hooks::HookGuard::new();
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: `wide` is NUL-terminated; the length is in characters.
        let len = unsafe {
            GetFullPathNameW(
                wide.as_ptr(),
                buf.len() as u32,
                buf.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        } as usize;
        if len == 0 {
            return None;
        }
        if len < buf.len() {
            return Some(String::from_utf16_lossy(&buf[..len]));
        }
        if len > 32 * 1024 {
            return None;
        }
        buf.resize(len + 1, 0);
    }
}

stackable_hooks::hook! {
    unsafe fn DefineDosDeviceW(
        dwFlags: u32,
        lpDeviceName: *const u16,
        lpTargetPath: *const u16
    ) -> i32 => agentharborfs_DefineDosDeviceW {
        if let Some(name) = wide_to_string(lpDeviceName) {
            let target = wide_to_string(lpTargetPath);
            if let Some(result) = define_dos_device_in_session("DefineDosDeviceW", dwFlags, &name, target) {
                return match result {
                    Ok(()) => 1,
                    Err(code) => {
                        set_last_error(code);
                        0
                    }
                };
            }
        }
        stackable_hooks::call_next!(dwFlags, lpDeviceName, lpTargetPath)
    }
}

stackable_hooks::hook! {
    unsafe fn DefineDosDeviceA(
        dwFlags: u32,
        lpDeviceName: *const u8,
        lpTargetPath: *const u8
    ) -> i32 => agentharborfs_DefineDosDeviceA {
        if let Some(name) = ansi_to_string(lpDeviceName) {
            let target = ansi_to_string(lpTargetPath);
            if let Some(result) = define_dos_device_in_session("DefineDosDeviceA", dwFlags, &name, target) {
                return match result {
                    Ok(()) => 1,
                    Err(code) => {
                        set_last_error(code);
                        0
                    }
                };
            }
        }
        stackable_hooks::call_next!(dwFlags, lpDeviceName, lpTargetPath)
    }
}

// ─── The volume a redirected drive letter is on (§ 1.2, § 5.8) ─────────────
//
// `GetVolumeNameForVolumeMountPointW("C:\")` answers a drive root's volume
// GUID path by asking the device behind the letter
// (<https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getvolumenameforvolumemountpointw>).
// Behind a § 5.8-redirected letter is a directory on the AgentHarborFS WinFsp
// volume, which is no volume root, so the call failed `ERROR_INVALID_FUNCTION`
// inside the sandbox (`mountvol C: /L`: "Incorrect function.") where the host
// answers `\\?\Volume{…}\`.  `GetVolumePathNameW` walks the directories of
// the path it is given looking for the mount point above it, and on a
// redirected letter those are the branch's: it answered `C:\Users\` for
// `C:\Users\…` where the host answers `C:\`.  Both now answer from the host's
// own records: a redirected root's volume GUID path is the one the launcher
// resolved outside the redirect and published
// (`ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES`), and a path's mount point
// is the longest of the folders the mount manager lists for the whole system.
// A mounted folder below a redirected root, and every path on a drive the
// sandbox did not redirect, go to the real calls.

/// `GetVolumeNameForVolumeMountPointW`'s answer for `mount_point` when it is
/// the root of a drive the sandbox redirected (`C:\`, or `\\?\C:\`), from the
/// launcher-published identities: the volume GUID path with its trailing
/// separator, `\\?\Volume{…}\`.  `None` for any other mount point.  Pure.
fn redirected_root_volume_name(
    mount_point: &str,
    identities: &[ah_win_device_map::DriveVolumeIdentity],
) -> Option<String> {
    let root = mount_point.strip_prefix(r"\\?\").unwrap_or(mount_point);
    let bytes = root.as_bytes();
    // The API requires the trailing backslash; `C:` (no separator) is not a
    // mount point and keeps the real call's answer.
    if bytes.len() != 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\'
    {
        return None;
    }
    let letter = (bytes[0] as char).to_ascii_uppercase();
    let identity = identities.iter().find(|identity| identity.drive_letter == letter)?;
    let guid = identity.guid_form.trim_end_matches('\\');
    // The launcher publishes it as `GetVolumeNameForVolumeMountPointW`
    // returned it on the host (`\\?\Volume{…}`); anything else is not a
    // volume GUID path to report.
    guid.starts_with(r"\\?\Volume{").then(|| format!("{guid}\\"))
}

/// `ERROR_FILENAME_EXCED_RANGE`: what `GetVolumeNameForVolumeMountPointW`
/// and `GetVolumePathNameW` fail with on the host when the buffer cannot hold
/// the answer (measured: a 10-character buffer for the volume GUID path of
/// `C:\`, a 2-character one for the mount point `C:\`).
const ERROR_FILENAME_EXCED_RANGE: u32 = 206;

stackable_hooks::hook! {
    unsafe fn GetVolumeNameForVolumeMountPointW(
        lpszVolumeMountPoint: *const u16,
        lpszVolumeName: *mut u16,
        cchBufferLength: u32
    ) -> i32 => agentharborfs_GetVolumeNameForVolumeMountPointW {
        if let Some(mount_point) = wide_to_string(lpszVolumeMountPoint) {
            if let Some(name) = redirected_root_volume_name(&mount_point, super::redirected_drive_identities()) {
                let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                if lpszVolumeName.is_null() || (cchBufferLength as usize) < wide.len() {
                    log_hook_str("GetVolumeNameForVolumeMountPointW", Some(&mount_point), Some(&name), "redirected-drive-host-volume", Outcome::Error(ERROR_FILENAME_EXCED_RANGE));
                    set_last_error(ERROR_FILENAME_EXCED_RANGE);
                    return 0;
                }
                // SAFETY: the caller's buffer holds `cchBufferLength` >=
                // `wide.len()` characters.
                unsafe { std::ptr::copy_nonoverlapping(wide.as_ptr(), lpszVolumeName, wide.len()) };
                log_hook_str("GetVolumeNameForVolumeMountPointW", Some(&mount_point), Some(&name), "redirected-drive-host-volume", Outcome::Ok);
                return 1;
            }
        }
        stackable_hooks::call_next!(lpszVolumeMountPoint, lpszVolumeName, cchBufferLength)
    }
}

/// `GetVolumePathNameW`'s answer for the absolute drive-letter path
/// `full_path`, given every folder a volume is mounted at on that path's
/// drive (`mount_points`, each `X:\…\` with its trailing separator, as
/// `GetVolumePathNamesForVolumeNameW` lists them): the longest mount point
/// the path is at or below, spelled as the path spells it, else the drive
/// root.  `None` when `full_path` is not an absolute drive-letter path.  Pure.
///
/// That is the API's contract
/// (<https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getvolumepathnamew>:
/// "the root of the volume where the end point of the specified path is
/// located", e.g. `C:\Mnt\Ddrive\` for a path below a volume mounted there).
fn volume_path_of(full_path: &str, mount_points: &[String]) -> Option<String> {
    let path = full_path.strip_prefix(r"\\?\").unwrap_or(full_path);
    let bytes = path.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return None;
    }
    // Compare with a trailing separator, so `C:\Mnt\D` is not under a mount
    // point at `C:\Mnt\Ddrive\` and `C:\Mnt\Ddrive` is at it.
    let with_separator = if path.ends_with('\\') {
        path.to_string()
    } else {
        format!("{path}\\")
    };
    let lower = with_separator.to_ascii_lowercase();
    let longest = mount_points
        .iter()
        .map(|m| m.to_ascii_lowercase())
        .filter(|m| m.ends_with('\\') && lower.starts_with(m.as_str()))
        .map(|m| m.len())
        .max()
        .unwrap_or(3);
    Some(with_separator[..longest].to_string())
}

/// Every folder any volume is mounted at, from the mount manager — which
/// answers for the whole system, not through this process's device map, so
/// it lists the host's drive letters and mounted folders even for a drive the
/// sandbox redirected (`FindFirstVolumeW` / `GetVolumePathNamesForVolumeNameW`,
/// <https://learn.microsoft.com/windows/win32/fileio/enumerating-volume-guid-paths>).
fn host_mount_points() -> Vec<String> {
    use windows_sys::Win32::Storage::FileSystem::{
        FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetVolumePathNamesForVolumeNameW,
    };
    let _guard = stackable_hooks::HookGuard::new();
    let mut out = Vec::new();
    let mut volume = vec![0u16; 64];
    // SAFETY: the buffer holds `volume.len()` characters.
    let find = unsafe { FindFirstVolumeW(volume.as_mut_ptr(), volume.len() as u32) };
    if find == INVALID_HANDLE_VALUE {
        return out;
    }
    loop {
        let mut names = vec![0u16; 1024];
        let mut needed = 0u32;
        // SAFETY: `volume` is the NUL-terminated name the enumeration
        // returned; `names` holds `names.len()` characters.
        let ok = unsafe {
            GetVolumePathNamesForVolumeNameW(
                volume.as_ptr(),
                names.as_mut_ptr(),
                names.len() as u32,
                &mut needed,
            )
        };
        if ok != 0 {
            out.extend(
                names.split(|c| *c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy),
            );
        }
        // SAFETY: `find` is the live enumeration handle.
        if unsafe { FindNextVolumeW(find, volume.as_mut_ptr(), volume.len() as u32) } == 0 {
            break;
        }
    }
    // SAFETY: closes the enumeration opened above.
    unsafe { FindVolumeClose(find) };
    out
}

stackable_hooks::hook! {
    unsafe fn GetVolumePathNameW(
        lpszFileName: *const u16,
        lpszVolumePathName: *mut u16,
        cchBufferLength: u32
    ) -> i32 => agentharborfs_GetVolumePathNameW {
        // Only an absolute path on a redirected drive: the real call walks
        // that drive's directories, which on a redirected letter are the
        // branch's, and stops below the root (measured: `C:\Users\` for
        // `C:\Users\…`).  Every other path keeps the real answer.
        if let Some(path) = wide_to_string(lpszFileName) {
            let letter = super::drive_prefix(&path).and_then(|d| d.chars().next());
            let redirected = letter.is_some_and(|l| {
                super::redirected_drive_identities().iter().any(|identity| identity.drive_letter == l)
            });
            if redirected {
                if let Some(answer) = full_path_name(&path).and_then(|full| volume_path_of(&full, &host_mount_points())) {
                    let wide: Vec<u16> = answer.encode_utf16().chain(std::iter::once(0)).collect();
                    if lpszVolumePathName.is_null() || (cchBufferLength as usize) < wide.len() {
                        log_hook_str("GetVolumePathNameW", Some(&path), Some(&answer), "redirected-drive-host-volume", Outcome::Error(ERROR_FILENAME_EXCED_RANGE));
                        set_last_error(ERROR_FILENAME_EXCED_RANGE);
                        return 0;
                    }
                    // SAFETY: the caller's buffer holds `cchBufferLength` >=
                    // `wide.len()` characters.
                    unsafe { std::ptr::copy_nonoverlapping(wide.as_ptr(), lpszVolumePathName, wide.len()) };
                    log_hook_str("GetVolumePathNameW", Some(&path), Some(&answer), "redirected-drive-host-volume", Outcome::Ok);
                    return 1;
                }
            }
        }
        stackable_hooks::call_next!(lpszFileName, lpszVolumePathName, cchBufferLength)
    }
}

// ─── Directory enumeration ──────────────────────────────────────────────────

/// State a single FindFirst/Next/Close session keeps in the shim. A daemon
/// dir-handle is the source of truth for traversal; the shim caches the
/// most-recently-fetched entry batch and an index into it.
/// One directory entry exactly as the AgentHarborFS daemon reported it.
///
/// This used to be a bare `(String, u8)` tuple, which had nowhere to put the
/// third field the daemon actually sends -- `DirEntry::len`, the size of the
/// default data stream. The size was therefore dropped in `dir_iter_read`,
/// and `write_find_data` hard-coded `nFileSize{High,Low} = 0`, so EVERY
/// `FindFirstFileW`/`FindNextFileW` walk inside the sandbox saw correct names
/// with zero sizes. Anything that totals sizes straight from the enumeration
/// -- `cmd /c dir /s`, PowerShell
/// `Get-ChildItem -Recurse | Measure-Object Length`, Go's `filepath.Walk`,
/// any `du`-alike that trusts dirent data -- then reported ~0 bytes for a
/// multi-gigabyte workspace.
///
/// A named struct rather than a wider tuple, so the next field the daemon
/// grows cannot be silently dropped the same way.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FindEntry {
    /// Entry name, final component only.
    name: String,
    /// `DirEntry::kind`: 0 = file, 1 = directory, 2 = symlink.
    kind: u8,
    /// `DirEntry::len`: byte length of the default data stream.
    len: u64,
    /// `DirEntry::link_kind`: a link's `LINK_KIND_*` wire code, else `0`.
    link_kind: u8,
    /// `DirEntry::attributes`: the object's own `FILE_ATTRIBUTE_*` bits,
    /// `0` when the daemon does not know them.
    attributes: u32,
}

struct DirIterState {
    daemon_handle: u64,
    pending: Vec<FindEntry>,
    index: usize,
    mask: String,
    /// Cached path used for the dir_open (kept for diagnostics only).
    #[allow(dead_code)]
    path: String,
}

/// All currently-open FindFirstFileEx/FindNextFile iterators. Keyed by the
/// synthetic HANDLE the shim returns to the application (a 64-bit token cast
/// from a Box<DirIterState>* — we own the box, the application sees an
/// opaque pointer).
///
/// Using a global map (rather than just leaking pointers) lets `FindClose`
/// validate the handle and prevents a stale-handle from de-referencing
/// freed memory.
static DIR_ITERATORS: Lazy<Mutex<std::collections::HashMap<u64, Box<DirIterState>>>> =
    Lazy::new(|| Mutex::new(std::collections::HashMap::new()));

/// Fill a `WIN32_FIND_DATAW` from a daemon-reported directory entry.
///
/// `nFileSizeHigh`/`nFileSizeLow` are the split halves of one 64-bit size,
/// per
/// <https://learn.microsoft.com/en-us/windows/win32/api/minwinbase/ns-minwinbase-win32_find_dataw>.
/// They MUST carry the real length: callers are entitled to total them
/// without a follow-up `stat`, and many do. Directories report 0, matching
/// NTFS.
///
/// The timestamps are still zeroed, which is a known remaining gap rather
/// than a choice: the daemon `DirEntry` wire format carries `name`, `kind`
/// and `len` only, so there is nothing to put in them without a protocol
/// change. `NtQueryDirectoryFile` -- the other hooked enumeration family --
/// does carry sizes through (see `nt_hooks.rs`), and Cygwin/MSYS tools reach
/// sizes via `stat`, which is why this gap went unnoticed.
fn write_find_data(data: *mut WIN32_FIND_DATAW, entry: &FindEntry) {
    unsafe {
        let name = entry.name.as_str();
        let is_dir = entry.kind == 1;
        // A link is listed with `FILE_ATTRIBUTE_REPARSE_POINT` and its tag
        // in `dwReserved0`, as NTFS lists it (Windows-Sandbox-Transparency
        // M3; see `links::listing_attributes`).
        let (attrs, reparse_tag) =
            super::links::listing_attributes(is_dir, entry.link_kind, entry.attributes);
        (*data).dwFileAttributes = attrs;
        (*data).ftCreationTime = std::mem::zeroed();
        (*data).ftLastAccessTime = std::mem::zeroed();
        (*data).ftLastWriteTime = std::mem::zeroed();
        let size = if is_dir || entry.link_kind != 0 {
            0
        } else {
            entry.len
        };
        (*data).nFileSizeHigh = (size >> 32) as u32;
        (*data).nFileSizeLow = (size & 0xFFFF_FFFF) as u32;
        (*data).dwReserved0 = reparse_tag;
        (*data).dwReserved1 = 0;
        // cFileName is [u16; 260]; cAlternateFileName is [u16; 14].
        for slot in (*data).cFileName.iter_mut() {
            *slot = 0;
        }
        for slot in (*data).cAlternateFileName.iter_mut() {
            *slot = 0;
        }
        let encoded: Vec<u16> = name.encode_utf16().collect();
        let n = encoded.len().min((*data).cFileName.len().saturating_sub(1));
        for (i, c) in encoded.iter().take(n).enumerate() {
            (*data).cFileName[i] = *c;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FindSearchPattern {
    dir_path: String,
    mask: String,
}

/// Split a Win32 FindFirstFile search path into the directory the daemon can
/// enumerate and the final-component mask Windows would apply. Callers use
/// both wildcard masks (`*.nimble`) and exact names (`foo.txt`); both cases
/// are implemented by enumerating the parent directory and filtering names in
/// the shim.
fn split_find_search_pattern(path: &str) -> FindSearchPattern {
    let Some(sep_idx) = path.rfind(['\\', '/']) else {
        return FindSearchPattern {
            dir_path: ".".to_string(),
            mask: path.to_string(),
        };
    };

    let mask = if sep_idx + 1 < path.len() {
        path[sep_idx + 1..].to_string()
    } else {
        "*".to_string()
    };

    let mut dir_path = path[..sep_idx].to_string();
    if dir_path.is_empty() {
        dir_path.push(path.as_bytes()[sep_idx] as char);
    } else if dir_path.ends_with(':') {
        // Preserve drive-root searches like `D:\*`; `D:` is drive-relative,
        // while `D:\` is the root that Win32 callers intended.
        dir_path.push(path.as_bytes()[sep_idx] as char);
    }

    FindSearchPattern { dir_path, mask }
}

fn matches_find_mask(name: &str, mask: &str) -> bool {
    let mask = mask.trim();
    if mask.is_empty() || mask == "*" || mask == "*.*" {
        return true;
    }

    let name = name.to_ascii_lowercase();
    let mask = mask.to_ascii_lowercase();
    let name = name.as_bytes();
    let mask = mask.as_bytes();
    let (mut ni, mut mi) = (0usize, 0usize);
    let (mut star, mut match_after_star) = (None::<usize>, 0usize);

    while ni < name.len() {
        if mi < mask.len() && (mask[mi] == b'?' || mask[mi] == name[ni]) {
            ni += 1;
            mi += 1;
        } else if mi < mask.len() && mask[mi] == b'*' {
            star = Some(mi);
            mi += 1;
            match_after_star = ni;
        } else if let Some(star_idx) = star {
            mi = star_idx + 1;
            match_after_star += 1;
            ni = match_after_star;
        } else {
            return false;
        }
    }

    while mi < mask.len() && mask[mi] == b'*' {
        mi += 1;
    }
    mi == mask.len()
}

/// Open a daemon-side dir iterator.  On failure returns the Win32 error
/// code the caller should `SetLastError` to — but does NOT call
/// `SetLastError` itself.  This lets the caller log AFTER the daemon
/// round-trip without `eprintln!` (or other Win32 calls in
/// `log_hook_str`) clobbering the last-error before the hook returns
/// to the application.  MSYS2 git's `opendir()` reads `GetLastError()`
/// at exactly that point and reports `ENOENT` only when last-error is
/// `ERROR_FILE_NOT_FOUND` (2) — any other code (e.g. the implicit 0
/// left behind by `WriteFile` inside `eprintln!`) becomes "Bad file
/// descriptor", which is what was masking the actual "directory does
/// not exist" outcome for `.git/objects/<NN>` shard probes after
/// `git fetch` finished index-pack.
unsafe fn dir_iter_open(abs_path: &str) -> Result<u64, u32> {
    let request = Request::dir_open(abs_path.to_string());
    match send_daemon_request(request) {
        Some(Ok(Response::DirOpen(resp))) => Ok(resp.handle),
        Some(Ok(ref resp @ Response::Error(_))) => Err(daemon_error_to_win32(resp)),
        _ => Err(ERROR_GEN_FAILURE),
    }
}

/// Read one batch of dir entries.  Same set-error-from-caller contract
/// as `dir_iter_open`.
unsafe fn dir_iter_read(daemon_handle: u64) -> Result<Vec<FindEntry>, u32> {
    let request = Request::dir_read(daemon_handle);
    match send_daemon_request(request) {
        Some(Ok(Response::DirRead(resp))) => {
            let entries = resp
                .entries
                .into_iter()
                .map(|e| FindEntry {
                    name: String::from_utf8_lossy(&e.name).to_string(),
                    kind: e.kind,
                    // Carrying `len` is the whole point of `FindEntry`.
                    // Dropping it here is what zeroed every
                    // `FindFirstFileW` size.
                    len: e.len,
                    link_kind: e.link_kind,
                    attributes: e.attributes,
                })
                .collect();
            Ok(entries)
        }
        Some(Ok(ref resp @ Response::Error(_))) => Err(daemon_error_to_win32(resp)),
        _ => Err(ERROR_GEN_FAILURE),
    }
}

fn filter_find_entries(entries: Vec<FindEntry>, mask: &str) -> Vec<FindEntry> {
    entries
        .into_iter()
        .filter(|entry| matches_find_mask(&entry.name, mask))
        .collect()
}

fn find_mask_includes_dot_entries(mask: &str) -> bool {
    let mask = mask.trim();
    mask.is_empty() || mask == "*" || mask == "*.*"
}

/// Read until at least one entry matches the Win32 final-component mask, or
/// until the daemon reports end-of-directory. The daemon currently returns one
/// entry per `DirRead`, so filtering only the first response would incorrectly
/// miss matches such as `lib/*.nimble` when `stdlib.nimble` is not the first
/// child in the directory.
unsafe fn dir_iter_read_matching(daemon_handle: u64, mask: &str) -> Result<Vec<FindEntry>, u32> {
    loop {
        let entries = unsafe { dir_iter_read(daemon_handle)? };
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let filtered = filter_find_entries(entries, mask);
        if !filtered.is_empty() {
            return Ok(filtered);
        }
    }
}

unsafe fn dir_iter_close(daemon_handle: u64) {
    let request = Request::dir_close(daemon_handle);
    let _ = send_daemon_request(request);
}

/// The last-error value of a `FindFirstFile{,Ex}W` whose directory part
/// could not be opened with the Win32 error `code`.
///
/// The search opens the directory of its pattern, so that directory is
/// never the last component of the name looked up: when it is missing the
/// host reports `ERROR_PATH_NOT_FOUND` (3), not the `ERROR_FILE_NOT_FOUND`
/// (2) an open of the directory itself reports
/// (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-findfirstfilew>;
/// measured on NTFS by
/// `e2e_windows_sandbox_a_missing_path_is_told_from_a_missing_name`, cells
/// `*_FIND_IN`). A pattern whose directory exists but holds no match is
/// `ERROR_FILE_NOT_FOUND`, and is answered after the listing.
fn find_directory_open_error(code: u32) -> u32 {
    if code == ERROR_FILE_NOT_FOUND {
        ERROR_PATH_NOT_FOUND
    } else {
        code
    }
}

/// Shared implementation of `FindFirstFile{,Ex}W`. Returns either a valid
/// synthetic HANDLE (registered in `DIR_ITERATORS`) or `INVALID_HANDLE_VALUE`
/// after setting the appropriate `SetLastError` value. Returns `None` when
/// the path is outside the workspace or on the skip-list, signalling the
/// caller to pass through.
unsafe fn find_first_via_daemon(
    api: &'static str,
    raw_path: *const u16,
    find_data: *mut WIN32_FIND_DATAW,
) -> Option<HANDLE> {
    let path = wide_to_string(raw_path)?;
    if should_skip_path(&path) {
        log_hook_str(api, Some(&path), None, "skip", Outcome::Ok);
        return None;
    }
    let mut pattern = split_find_search_pattern(&path);
    // Listing a directory follows a link that names it: a host link below a
    // writable carve-out lists its target, in the session's view when that
    // is the workspace (Windows-Sandbox-Transparency M3).
    if let Some(target) = super::follow_final_carveout_link(&pattern.dir_path) {
        pattern.dir_path = target;
    }
    let abs_path = match workspace_path(&pattern.dir_path) {
        Some(p) => p,
        None => {
            log_hook_str(api, Some(&path), None, "passthrough", Outcome::Ok);
            return None;
        }
    };

    let raw_path_for_log = path.clone();
    let log_path = abs_path.clone();
    let daemon_handle = match dir_iter_open(&abs_path).map_err(find_directory_open_error) {
        Ok(h) => h,
        Err(code) => {
            // Log BEFORE the SetLastError because `log_hook_str` calls
            // `eprintln!` which invokes WriteFile and clobbers the
            // process-wide last-error.  See the comment on
            // `dir_iter_open` for the MSYS2-git-opendir bug this avoids.
            log_hook_str(
                api,
                Some(&raw_path_for_log),
                Some(&log_path),
                "DirOpen",
                Outcome::Error(code),
            );
            set_last_error(code);
            return Some(INVALID_HANDLE_VALUE);
        }
    };

    let mut entries = match dir_iter_read_matching(daemon_handle, &pattern.mask) {
        Ok(e) => e,
        Err(code) => {
            log_hook_str(
                api,
                Some(&raw_path_for_log),
                Some(&log_path),
                "DirRead",
                Outcome::Error(code),
            );
            dir_iter_close(daemon_handle);
            set_last_error(code);
            return Some(INVALID_HANDLE_VALUE);
        }
    };

    if find_mask_includes_dot_entries(&pattern.mask) {
        // Native FindFirstFileW wildcard enumeration includes "." and "..".
        // Git-for-Windows uses that behavior when deciding whether an
        // existing clone destination is empty; returning ERROR_FILE_NOT_FOUND
        // for an empty directory makes it report "already exists and is not
        // an empty directory".
        //
        // API reference:
        // https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-findfirstfilew
        // `.` and `..` are directories, so size 0 is the correct report.
        let mut with_dot_entries = vec![
            FindEntry {
                name: ".".to_string(),
                kind: 1,
                len: 0,
                link_kind: 0,
                attributes: 0,
            },
            FindEntry {
                name: "..".to_string(),
                kind: 1,
                len: 0,
                link_kind: 0,
                attributes: 0,
            },
        ];
        with_dot_entries.extend(entries);
        entries = with_dot_entries;
    }

    if entries.is_empty() {
        log_hook_str(
            api,
            Some(&raw_path_for_log),
            Some(&log_path),
            "DirRead",
            Outcome::Error(ERROR_FILE_NOT_FOUND),
        );
        dir_iter_close(daemon_handle);
        set_last_error(ERROR_FILE_NOT_FOUND);
        return Some(INVALID_HANDLE_VALUE);
    }

    log_hook_str(
        api,
        Some(&raw_path_for_log),
        Some(&log_path),
        "DirOpen",
        Outcome::Ok,
    );

    write_find_data(find_data, &entries[0]);

    let state = Box::new(DirIterState {
        daemon_handle,
        pending: entries,
        index: 1,
        mask: pattern.mask,
        path: abs_path,
    });
    let raw = Box::into_raw(state);
    DIR_ITERATORS.lock().unwrap().insert(raw as u64, Box::from_raw(raw));
    let find_handle = raw as usize as HANDLE;
    // M3.6: also register in the global HANDLE map so the audit-level
    // visibility into "is this a daemon-proxied handle?" is uniform
    // across File handles and FindHandles.  Note: FindHandles are
    // synthetic (not real OS HANDLEs) so CloseHandle won't see them;
    // FindClose drains them.  `log_path` is a clone of the workspace
    // path the daemon's dir_open consumed (abs_path was moved into
    // the DirIterState above).
    super::handle_map::get().register(
        find_handle,
        std::ffi::OsString::from(log_path),
        super::handle_map::HandleKind::FindHandle,
        daemon_handle,
    );
    Some(find_handle)
}

stackable_hooks::hook! {
    unsafe fn FindFirstFileExW(
        lpFileName: *const u16,
        fInfoLevelId: u32,
        lpFindFileData: *mut core::ffi::c_void,
        fSearchOp: u32,
        lpSearchFilter: *const core::ffi::c_void,
        dwAdditionalFlags: u32
    ) -> HANDLE => agentharborfs_FindFirstFileExW {
        let _ = (fInfoLevelId, fSearchOp, lpSearchFilter, dwAdditionalFlags);
        match find_first_via_daemon("FindFirstFileExW", lpFileName, lpFindFileData as *mut WIN32_FIND_DATAW) {
            Some(h) => h,
            None => stackable_hooks::call_next!(
                lpFileName, fInfoLevelId, lpFindFileData,
                fSearchOp, lpSearchFilter, dwAdditionalFlags
            ),
        }
    }
}

stackable_hooks::hook! {
    unsafe fn FindFirstFileW(
        lpFileName: *const u16,
        lpFindFileData: *mut core::ffi::c_void
    ) -> HANDLE => agentharborfs_FindFirstFileW {
        match find_first_via_daemon("FindFirstFileW", lpFileName, lpFindFileData as *mut WIN32_FIND_DATAW) {
            Some(h) => h,
            None => stackable_hooks::call_next!(lpFileName, lpFindFileData),
        }
    }
}

stackable_hooks::hook! {
    unsafe fn FindNextFileW(
        hFindFile: HANDLE,
        lpFindFileData: *mut core::ffi::c_void
    ) -> i32 => agentharborfs_FindNextFileW {
        let key = hFindFile as usize as u64;
        let mut map = DIR_ITERATORS.lock().unwrap();
        let state = match map.get_mut(&key) {
            Some(s) => s,
            None => return stackable_hooks::call_next!(hFindFile, lpFindFileData),
        };

        if state.index >= state.pending.len() {
            // Try one more daemon dir_read for additional entries.
            // (Our daemon returns all entries in a single call today, but
            // future versions may stream — be prepared for that.)
            let extra = unsafe { dir_iter_read_matching(state.daemon_handle, &state.mask) };
            match extra {
                Ok(e) => {
                    if e.is_empty() {
                        log_hook_str(
                            "FindNextFileW",
                            None,
                            None,
                            "DirRead",
                            Outcome::Error(ERROR_NO_MORE_FILES),
                        );
                        set_last_error(ERROR_NO_MORE_FILES);
                        return 0;
                    }
                    state.pending = e;
                    state.index = 0;
                }
                _ => {
                    log_hook_str("FindNextFileW", None, None, "DirRead", Outcome::Error(ERROR_NO_MORE_FILES));
                    set_last_error(ERROR_NO_MORE_FILES);
                    return 0;
                }
            }
        }

        let entry = state.pending[state.index].clone();
        state.index += 1;
        write_find_data(lpFindFileData as *mut WIN32_FIND_DATAW, &entry);
        log_hook_str("FindNextFileW", Some(&entry.name), None, "DirRead", Outcome::Ok);
        1
    }
}

stackable_hooks::hook! {
    unsafe fn FindClose(hFindFile: HANDLE) -> i32 => agentharborfs_FindClose {
        let key = hFindFile as usize as u64;
        let removed = DIR_ITERATORS.lock().unwrap().remove(&key);
        match removed {
            Some(state) => {
                unsafe { dir_iter_close(state.daemon_handle); }
                // M3.6: drain the HANDLE map entry that find_first_via_daemon
                // registered.  Symmetric with the open site so the
                // open-N-close-N invariant holds.
                super::handle_map::get().unregister(hFindFile);
                log_hook_str("FindClose", None, None, "DirClose", Outcome::Ok);
                1
            }
            None => stackable_hooks::call_next!(hFindFile),
        }
    }
}

// ─── HANDLE-table close site (M3.6, deferred-delete in M3.9) ────────────────
//
// `CloseHandle` is the universal close API for non-find HANDLEs
// (Win32 file/directory handles returned by `CreateFileW`,
// `CreateFile2`, `NtCreateFile`, `NtOpenFile`).  We hook it so the
// shim's HANDLE-tracking map drains in sync with the kernel AND so
// the daemon-side `Request::Unlink` fires at LAST-handle-close for
// HANDLEs that were marked delete-on-close via
// `Set...DeleteFile=1` (M3.9 deferred-delete semantics).
//
// Important: `CloseHandle` is called for MANY non-file objects
// (events, mutexes, processes, threads, …) — almost all of those
// HANDLEs will NOT be in our map.  `unregister` returns `None` for
// those and we just pass through.  The hook is essentially a
// passive observer for non-daemon handles, and the
// deferred-delete dispatcher for daemon ones.
stackable_hooks::hook! {
    unsafe fn CloseHandle(hObject: HANDLE) -> i32 => agentharborfs_CloseHandle {
        // First attempt: local HandleMap (M3.6/M3.9 invariant).
        let mut close_result = super::handle_map::get().unregister(hObject);
        // M3.10: if the HANDLE is unknown locally, ask the daemon
        // whether it was duplicated cross-process from another
        // process (or inherited via CreateProcessW).  On HIT, the
        // resolve helper registers the HANDLE into the local map,
        // and we re-run unregister so the deferred-delete logic
        // below sees a populated UnregisterResult.
        if close_result.is_none() && resolve_unknown_handle_via_daemon(hObject) {
            close_result = super::handle_map::get().unregister(hObject);
        }
        if close_result.is_some() {
            log_hook_str("CloseHandle", None, None, "HandleClose", Outcome::Ok);
        }
        // Always pass through to the real CloseHandle so the kernel
        // releases the handle.  The shim never "swallows" a close.
        let result = stackable_hooks::call_next!(hObject);
        if result != 0 {
            if let Some(ref r) = close_result {
                if r.was_last && r.pending_delete {
                    // Last reference to a fd_id flagged delete-on-close.
                    // Let the kernel close run first so a successful
                    // FileDispositionInformation delete can release the
                    // physical backstore file before the daemon removes
                    // the overlay name.
                    deferred_unlink_via_daemon("CloseHandle", &r.original_path, r.kind);
                }
            }
        }
        result
    }
}

/// Attempt to resolve an unknown HANDLE via the daemon's
/// cross-process tracking (M3.10).  Called from the close-site /
/// set-disposition hooks, and from the hooks that report a file
/// identity (`Local-Sandboxing-on-Windows.md` § 5.8 "File identity"),
/// when they encounter a HANDLE that is NOT in the local HandleMap —
/// the symptom of (a) a HANDLE duplicated cross-process from another
/// process, or (b) a HANDLE inherited via
/// `CreateProcessW(bInheritHandles=TRUE)` (see `super::passed_handles`).
///
/// On HIT, adopts the HANDLE into the local HandleMap with the
/// announced metadata — only when it is the HANDLE that was passed
/// (`passed_handles::adopt_passed_handle`) — so subsequent hooks find it
/// via the normal path.  Returns `true` if the HANDLE is now known
/// (caller can proceed with its deferred-delete or identity logic),
/// `false` if the daemon reported `UnknownHandle` or an error.
///
/// **Fast paths.** Most HANDLEs a process meets are non-workspace
/// (console, sockets, sync objects, system DLL handles), so a daemon
/// round-trip per unknown HANDLE would be wasted on almost all of them:
///
/// * Connecting reads every announcement made for this process so far
///   (`super::run_cross_process_init_query`), which covers every HANDLE
///   it inherited and every HANDLE duplicated into it before it ran.
/// * With the session's announcement counter
///   (`passed_handles::announcement_generation`), a HANDLE duplicated
///   into this process later moved the counter before the duplicate's
///   value could reach this process; the announcements are read again
///   only when it has moved, and no per-HANDLE round-trip is made.
/// * Without the counter, Fix-2 (2026-05-27): when
///   `KNOWN_CROSS_PROCESS_HANDLES_EXIST = false` the round-trip is
///   skipped, after the sparse re-query schedule
///   (`super::revalidate_cross_process_handles_lazy`).  The init-time
///   query sets the flag iff the daemon reports at least one
///   cross-process HANDLE for this PID; the cross-process branch of our
///   own `NtDuplicateObject` hook also flips it defensively after a
///   successful announce.
pub(super) fn resolve_unknown_handle_via_daemon(handle: HANDLE) -> bool {
    // Fix-3 (2026-05-31): break the bootstrap deadlock.  The init-time
    // `ListCrossProcessHandlesForPid` query runs INSIDE
    // `ensure_connected`, so connect up-front: in a process whose VERY
    // FIRST workspace-touching hook meets a passed HANDLE, that query is
    // what adopts it.  A single relaxed atomic load + branch in the
    // steady-state (already-connected) path.
    super::ensure_connected();
    let known = || super::handle_map::get().lookup_fd_id(handle).is_some();
    if known() {
        // Adopted by the announcements read on connecting.
        return true;
    }
    if !super::cross_process_handle_resolve_enabled() {
        match super::passed_handles::announcements_may_be_unread() {
            Some(true) => {
                super::reread_cross_process_announcements();
                return known();
            }
            Some(false) => return false,
            None => {
                // Fix-3 (2026-05-30): no counter — a single lazy
                // re-validation before short-circuiting, which closes
                // the init-time TOCTOU race where the parent's
                // announce lands AFTER the child's init query.
                super::revalidate_cross_process_handles_lazy();
                if known() {
                    return true;
                }
                if !super::cross_process_handle_resolve_enabled() {
                    return false;
                }
            }
        }
    }
    let req = Request::resolve_unknown_handle(handle as usize as u64);
    match send_daemon_request(req) {
        Some(Ok(Response::CrossProcessHandleMetadata(meta))) => {
            // HIT: adopt the HANDLE locally so subsequent hooks see it.
            let passed = super::passed_handles::PassedHandle {
                fd_id: meta.fd_id,
                original_path: OsString::from(
                    String::from_utf8_lossy(&meta.original_path).into_owned(),
                ),
                kind: meta.kind,
                identity: meta.identity,
            };
            let adopted = super::passed_handles::adopt_passed_handle(handle, &passed);
            log_hook_str(
                "ResolveUnknownHandle",
                None,
                None,
                if adopted {
                    "CrossProcessHandle[resolved]"
                } else {
                    "CrossProcessHandle[not-this-handle]"
                },
                Outcome::Ok,
            );
            adopted
        }
        Some(Ok(Response::UnknownHandle(_))) => {
            // MISS: not a workspace-tracked HANDLE.
            false
        }
        _ => {
            // Daemon error or unreachable — treat as MISS so the
            // caller passes through.  The kernel-side HANDLE close
            // still happens; we just can't fire deferred-delete.
            log_hook_str(
                "ResolveUnknownHandle",
                None,
                None,
                "CrossProcessHandle[resolve-failed]",
                Outcome::Ok,
            );
            false
        }
    }
}

/// Shared deferred-delete dispatcher used by both `CloseHandle`
/// (here) and `NtClose` (in `nt_hooks.rs`).  Routes the daemon-side
/// POSIX `remove()` request — which the daemon implements as
/// "`unlink` first, and on `IsADirectory` fall back to `rmdir`"
/// (see `Request::Remove` in `crates/agentharborfs-daemon/src/daemon.rs`).
/// Emits a structured log line.  We deliberately don't propagate a
/// daemon error to the caller — the caller asked us to close a
/// HANDLE; refusing to close it would leak the kernel-side HANDLE
/// and break the caller's contract.  The daemon error is visible
/// via `AGENTHARBORFS_INTERPOSE_LOG`.
///
/// **Fix, 2026-07-09** — this used to hard-code `Request::unlink`,
/// which the daemon's file-only `unlink` handler rejects with
/// `IsADirectory` (→ Win32 error 5, `ERROR_ACCESS_DENIED`) for
/// directory HANDLEs.  Every directory that Cygwin/MSYS `rm -rf`
/// or Windows Explorer's shell delete opened, marked
/// delete-on-close via `FileDispositionInformation`, and then
/// closed silently stayed in the overlay.  `rm -rf` reported
/// "Directory not empty" on the enclosing dir once its readdir
/// still saw those undeletable subtrees — the exact
/// bench-nim `ah_remove_nested_git_dir dist/checksums` failure.
/// The shim's `HandleMap` records every workspace HANDLE as
/// `HandleKind::File` today (`CreateFileW`/`NtCreateFile` at
/// lines 553/658 don't discriminate dir vs file at open time,
/// even for opens with `FILE_FLAG_BACKUP_SEMANTICS` / the
/// `FILE_DIRECTORY_FILE` disposition), so we can't dispatch on
/// `kind` at close-site.  Route through the daemon's own POSIX
/// `remove()` request instead — it handles the dir fallback
/// authoritatively.  The `kind` parameter is preserved on the
/// public signature for future telemetry / dispatch splits
/// without touching call sites again.
/// `FILE_FLAG_DELETE_ON_CLOSE` (`CreateFileW`'s `dwFlagsAndAttributes`).
const FILE_FLAG_DELETE_ON_CLOSE_: u32 = 0x0400_0000;

/// A workspace object opened delete-on-close (`CreateFileW` with
/// `FILE_FLAG_DELETE_ON_CLOSE`, `NtCreateFile` / `NtOpenFile` with
/// `FILE_DELETE_ON_CLOSE`) goes when its last handle closes
/// (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>).
/// The daemon opens the object for the shim and its open carries no such
/// flag, so the handle is marked here as a delete disposition marks it, and
/// the last close removes the object from the session
/// (`deferred_unlink_via_daemon`): a file, or a directory that is empty
/// then. NTFS judges a delete-on-close directory at the close as well: it
/// accepts the open of a non-empty one and keeps the directory.
pub(super) fn mark_delete_on_close(api: &'static str, handle: HANDLE, path: &str) {
    let marked = super::handle_map::get().set_pending_delete(handle, true);
    log_hook_str(
        api,
        Some(path),
        None,
        "DeleteOnClose[mark-pending]",
        if marked {
            Outcome::Ok
        } else {
            Outcome::Error(ERROR_GEN_FAILURE)
        },
    );
}

/// What a delete disposition about to be set on a workspace handle may do
/// (`DeleteFile = TRUE` through `NtSetInformationFile` or
/// `SetFileInformationByHandle` with `FileDispositionInformation{,Ex}`).
pub(super) enum DeleteDispositionCheck {
    /// Set it: the handle is not a directory's, or the session may remove
    /// the directory.
    Allowed,
    /// Refuse it with this daemon error, as the host refuses the
    /// disposition of a directory it may not remove (`ENOTEMPTY` →
    /// `STATUS_DIRECTORY_NOT_EMPTY` / `ERROR_DIR_NOT_EMPTY`).
    Refused(Response),
    /// The daemon did not answer; the disposition is refused rather than
    /// promised.
    Unreachable,
}

/// Ask the session whether the directory behind a workspace handle may be
/// removed, before a delete disposition is set on it.
///
/// NTFS refuses the disposition of a non-empty directory at the set call —
/// `STATUS_DIRECTORY_NOT_EMPTY`
/// (<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>,
/// <https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_disposition_info>)
/// — and the removal itself happens at the last close, which cannot fail.
/// The object behind a workspace directory handle is the directory's
/// backstore copy, which does not hold what the session sees through the
/// lower layer, so the kernel cannot be asked: it accepted the disposition
/// of a directory the session's view says is not empty, and the caller was
/// told the directory would go while the last close's `Remove` refused it
/// (`Local-Sandboxing-on-Windows.md` § 1.2). The daemon answers with the
/// rule `rmdir` applies (`Request::RmdirCheck` → `FsCore::check_rmdir`).
///
/// A file handle is not asked about: a file's disposition is the kernel's
/// to accept, and the removal its last close's.
pub(super) fn check_delete_disposition(
    entry: &super::handle_map::HandleEntry,
) -> DeleteDispositionCheck {
    if entry.kind != super::handle_map::HandleKind::Directory {
        return DeleteDispositionCheck::Allowed;
    }
    let path = entry.original_path.to_string_lossy().into_owned();
    match send_daemon_request(Request::rmdir_check(path)) {
        Some(Ok(Response::RmdirCheck(_))) => DeleteDispositionCheck::Allowed,
        Some(Ok(resp @ Response::Error(_))) => DeleteDispositionCheck::Refused(resp),
        _ => DeleteDispositionCheck::Unreachable,
    }
}

pub(super) fn deferred_unlink_via_daemon(
    api: &'static str,
    original_path: &std::ffi::OsStr,
    _kind: super::handle_map::HandleKind,
) {
    let path = original_path.to_string_lossy().into_owned();
    let request = Request::remove(path.clone());
    match send_daemon_request(request) {
        // The daemon answers `Request::Remove` with either
        // `Response::Remove` (fresh POSIX-style responder path) or
        // `Response::Unlink` (legacy fallback for daemons compiled
        // before the remove-splitting refactor).  Accept both to
        // keep the shim compatible across daemon versions the same
        // sandbox session might see (e.g. after a hot upgrade).
        Some(Ok(Response::Remove(_)))
        | Some(Ok(Response::Unlink(_)))
        | Some(Ok(Response::Rmdir(_))) => {
            log_hook_str(
                api,
                None,
                Some(&path),
                "FileDispositionInfo[deferred-unlink]",
                Outcome::Ok,
            );
        }
        Some(Ok(ref resp @ Response::Error(_))) => {
            let code = daemon_error_to_win32(resp);
            log_hook_str(
                api,
                None,
                Some(&path),
                "FileDispositionInfo[deferred-unlink]",
                Outcome::Error(code),
            );
        }
        Some(Ok(_)) => {
            log_hook_str(
                api,
                None,
                Some(&path),
                "FileDispositionInfo[deferred-unlink]",
                Outcome::Error(ERROR_GEN_FAILURE),
            );
        }
        Some(Err(_)) | None => {
            log_hook_str(
                api,
                None,
                Some(&path),
                "FileDispositionInfo[deferred-unlink]",
                Outcome::Error(ERROR_GEN_FAILURE),
            );
        }
    }
}

// ─── NtDuplicateObject hook (M3.9, M3.10) ───────────────────────────────────
//
// Duplicating a HANDLE creates a second HANDLE on the same kernel object.
// For daemon-proxied file HANDLEs the HANDLE map must follow it:
//
// * a duplicate made in this process is mirrored, so it too is recognised as
//   daemon-proxied (without this, every handle-based hook would pass it
//   through to the kernel) — M3.9;
// * a duplicate made into another process (M3.10) is announced to the
//   daemon, which the target process's shim asks when it meets the HANDLE
//   (`super::passed_handles`): the duplicate then reports the object's
//   identity, its workspace path, and completes a delete-on-close, as the
//   source's does;
// * `DUPLICATE_CLOSE_SOURCE` closes the source HANDLE inside the call,
//   "regardless of any error status returned"
//   (<https://learn.microsoft.com/windows/win32/api/handleapi/nf-handleapi-duplicatehandle>)
//   — a close no `CloseHandle` / `NtClose` hook sees. Its map entry goes
//   with it ([`account_for_duplicate`]): left behind, the next object the
//   kernel gave that value was taken for the moved workspace HANDLE — it
//   reported the workspace file's identity, and a rename through it renamed
//   the workspace file.
//
// **Why `NtDuplicateObject` and nothing above it.** Every duplication a
// process makes reaches `ntdll!NtDuplicateObject`
// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-zwduplicateobject>;
// `ZwDuplicateObject` is the same user-mode stub). `kernelbase!DuplicateHandle`
// is a thin wrapper: it replaces the `STD_INPUT_HANDLE` / `STD_OUTPUT_HANDLE`
// / `STD_ERROR_HANDLE` pseudo-handles with the process parameters' standard
// handles and calls `NtDuplicateObject` with `bInheritHandle` as
// `OBJ_INHERIT` and the same options — its only call (disassembled on
// Windows 11 26200, `KERNELBASE!_imp_NtDuplicateObject`). A program that
// skips kernel32 (a Go or MSYS2 runtime, a direct `Nt*` caller) calls
// `NtDuplicateObject` itself. So the bookkeeping is done here, once, and
// there is deliberately no `DuplicateHandle` hook: the real `DuplicateHandle`
// runs from `call_next!`, outside the hooks' re-entrancy guard, so its
// `NtDuplicateObject` call is hooked too, and a hook at both layers would
// account for every kernel32 duplication twice (two announcements, two
// close-source drops). Until 2026-10-07 the hook was on `DuplicateHandle`
// only, and a duplication through `NtDuplicateObject` left the map stale
// (`issues/2026-10-06-a-handle-moved-away-with-ntduplicateobject-stays-in-the-shims-handle-map.md`).
stackable_hooks::hook! {
    unsafe fn NtDuplicateObject(
        SourceProcessHandle: HANDLE,
        SourceHandle: HANDLE,
        TargetProcessHandle: HANDLE,
        TargetHandle: *mut HANDLE,
        DesiredAccess: u32,
        HandleAttributes: u32,
        Options: u32
    ) -> NTSTATUS => agentharborfs_NtDuplicateObject {
        let from_this_process = is_this_process(SourceProcessHandle);
        // With no target process the call makes no duplicate: it only
        // closes the source (`DUPLICATE_CLOSE_SOURCE`).
        let has_target = !TargetProcessHandle.is_null();
        let into_this_process = has_target && is_this_process(TargetProcessHandle);
        // What to announce for a cross-process duplicate, read before the
        // real call: `DUPLICATE_CLOSE_SOURCE` closes the source in it.
        let passed = if from_this_process && has_target && !into_this_process {
            super::passed_handles::passed_handle_for(SourceHandle)
        } else {
            None
        };
        // Pass through to the real call first so the kernel does the
        // actual duplication and writes the new HANDLE into
        // `*TargetHandle`.
        let status = stackable_hooks::call_next!(
            SourceProcessHandle, SourceHandle, TargetProcessHandle,
            TargetHandle, DesiredAccess, HandleAttributes, Options
        );
        let duplicated = status >= 0 && has_target;
        // The duplicate's value. `TargetHandle` may be NULL, which still
        // duplicates (and, with `DUPLICATE_CLOSE_SOURCE`, closes the source).
        let new_handle = if duplicated && !TargetHandle.is_null() {
            Some(unsafe { *TargetHandle })
        } else {
            None
        };
        let completed_delete = account_for_duplicate(
            SourceHandle,
            from_this_process && (Options & DUPLICATE_CLOSE_SOURCE) != 0,
            new_handle.filter(|_| from_this_process && into_this_process),
            duplicated,
        );
        if let Some(r) = completed_delete {
            // The source was the last HANDLE on an object marked
            // delete-on-close and no duplicate holds it: the kernel's close
            // completed the delete, as `CloseHandle`'s would have.
            deferred_unlink_via_daemon("NtDuplicateObject", &r.original_path, r.kind);
        }
        let Some(new_handle) = new_handle else {
            return status;
        };

        if from_this_process && into_this_process {
            // Same-process: mirrored by `account_for_duplicate` (M3.9).
        } else if let Some(passed) = passed {
            // Cross-process (M3.10): announce to the daemon.  Only a
            // daemon-proxied HANDLE of this process is announced — any other
            // is a HANDLE the target's shim passes through, which is right.
            let target_pid = unsafe {
                use windows_sys::Win32::System::Threading::GetProcessId;
                GetProcessId(TargetProcessHandle)
            };
            if target_pid == 0 {
                log_hook_str(
                    "NtDuplicateObject",
                    None,
                    None,
                    "DuplicateHandle[cross-process-pid-unknown]",
                    Outcome::Ok,
                );
            } else if super::passed_handles::announce_passed_handle(
                &passed,
                target_pid,
                new_handle as usize as u64,
                true,
            ) {
                // Fix-2 (2026-05-27): defensively flip our own gate flag
                // after a successful cross-process announce, in case the
                // target duplicates the HANDLE back into us.
                super::KNOWN_CROSS_PROCESS_HANDLES_EXIST
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                log_hook_str(
                    "NtDuplicateObject",
                    None,
                    None,
                    "DuplicateHandle[cross-process-announce]",
                    Outcome::Ok,
                );
            } else {
                // Daemon unreachable or error — the kernel already
                // produced the duplicate; we just can't track it.
                log_hook_str(
                    "NtDuplicateObject",
                    None,
                    None,
                    "DuplicateHandle[cross-process-announce-failed]",
                    Outcome::Ok,
                );
            }
        } else if !into_this_process {
            log_hook_str(
                "NtDuplicateObject",
                None,
                None,
                "DuplicateHandle[cross-process-non-daemon]",
                Outcome::Ok,
            );
        }
        status
    }
}

/// `DUPLICATE_CLOSE_SOURCE` (`winnt.h`): the call closes the source handle.
const DUPLICATE_CLOSE_SOURCE: u32 = 0x1;

/// Bring the HANDLE map up to date after a duplication (the
/// `NtDuplicateObject` hook; `specs/Sandboxing/Local-Sandboxing-on-Windows.md`
/// § 1.2, § 5.8 "File identity"):
///
/// * `duplicate_here` — the duplicate's value, when it was made in this
///   process from a source in this process: a workspace source's entry is
///   mirrored onto it (M3.9).
/// * `closed_source` — the call had `DUPLICATE_CLOSE_SOURCE` and the source
///   is this process's. Unless the duplicate took the source's own value
///   back (a move within the process usually does), or the source is still
///   open (`HANDLE_FLAG_PROTECT_FROM_CLOSE`), the kernel closed it, and its
///   entry is dropped: the value names nothing now, and the next object the
///   kernel gives it must not be taken for the moved HANDLE.
///
/// Returns the dropped entry when the delete-on-close it carried is now
/// complete: it was the object's last HANDLE here, it was marked
/// delete-on-close, and no duplicate holds the object open
/// (`duplicated = false`: the call failed, or it named no target process
/// and only closed the source). When a duplicate was made it holds the
/// object, and the delete completes when that is closed.
pub(super) fn account_for_duplicate(
    source: HANDLE,
    closed_source: bool,
    duplicate_here: Option<HANDLE>,
    duplicated: bool,
) -> Option<super::handle_map::UnregisterResult> {
    #[cfg(test)]
    tests::DUPLICATIONS_ACCOUNTED.with(|n| n.set(n.get() + 1));
    let map = super::handle_map::get();
    if let Some(duplicate) = duplicate_here.filter(|&d| d != source) {
        if let Some(fd_id) = map.lookup_fd_id(source) {
            if map.register_existing(duplicate, fd_id) {
                log_hook_str(
                    "NtDuplicateObject",
                    None,
                    None,
                    "DuplicateHandle[mirror]",
                    Outcome::Ok,
                );
            }
        }
    }
    if !closed_source || duplicate_here == Some(source) || handle_is_open(source) {
        return None;
    }
    let dropped = map.unregister(source)?;
    log_hook_str(
        "NtDuplicateObject",
        Some(&dropped.original_path.to_string_lossy()),
        None,
        "DuplicateHandle[close-source]",
        Outcome::Ok,
    );
    (!duplicated && dropped.was_last && dropped.pending_delete).then_some(dropped)
}

/// Whether `handle` is an open handle of this process.
fn handle_is_open(handle: HANDLE) -> bool {
    use windows_sys::Win32::Foundation::GetHandleInformation;
    let mut flags = 0u32;
    // SAFETY: `GetHandleInformation` only reads the handle table; a closed
    // or invalid value fails with `ERROR_INVALID_HANDLE`.
    unsafe { GetHandleInformation(handle, &mut flags) != 0 }
}

/// Whether `process` names this process: the `GetCurrentProcess`
/// pseudo-handle, or a real handle to it.
fn is_this_process(process: HANDLE) -> bool {
    use windows_sys::Win32::System::Threading::GetProcessId;
    // SAFETY: `GetProcessId` only reads the handle; an invalid one answers 0.
    process == current_process_pseudo_handle()
        || unsafe { GetProcessId(process) } == std::process::id()
}

/// Resolve the current-process pseudo-handle.  `GetCurrentProcess`
/// returns a sentinel constant (`(HANDLE)-1` on Win32) that
/// designates "the current process" without paying the cost of a
/// real OpenProcess.  We compare against it to gate the
/// shim-side bookkeeping in the `NtDuplicateObject` hook.
fn current_process_pseudo_handle() -> HANDLE {
    -1i64 as usize as HANDLE
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `DuplicateHandle` as a program calls it — through this process's
    /// hook, which the shim's constructors attach in the test binary too.
    fn duplicate(source: HANDLE, target_process: HANDLE, target: *mut HANDLE, options: u32) -> i32 {
        use windows_sys::Win32::Foundation::{DUPLICATE_HANDLE_OPTIONS, DuplicateHandle};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: `source` is a handle of this process; `target` is NULL or
        // writable.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                source,
                target_process,
                target,
                0,
                0,
                options as DUPLICATE_HANDLE_OPTIONS,
            )
        }
    }

    /// `DUPLICATE_SAME_ACCESS` (`winnt.h`).
    const DUPLICATE_SAME_ACCESS: u32 = 0x2;

    thread_local! {
        /// How many duplications [`account_for_duplicate`] has accounted
        /// for on this thread (the hooks run on the caller's thread).
        pub(super) static DUPLICATIONS_ACCOUNTED: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        #[link_name = "NtDuplicateObject"]
        fn ntdll_NtDuplicateObject(
            source_process: HANDLE,
            source: HANDLE,
            target_process: HANDLE,
            target: *mut HANDLE,
            access: u32,
            attributes: u32,
            options: u32,
        ) -> NTSTATUS;
    }

    /// `ntdll!NtDuplicateObject` as a program that skips kernel32 calls it
    /// — through this process's hook. Returns `DuplicateHandle`'s BOOL.
    fn nt_duplicate(
        source: HANDLE,
        target_process: HANDLE,
        target: *mut HANDLE,
        options: u32,
    ) -> i32 {
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: `source` is a handle of this process; `target` is NULL or
        // writable.
        let status = unsafe {
            ntdll_NtDuplicateObject(
                GetCurrentProcess(),
                source,
                target_process,
                target,
                0,
                0,
                options,
            )
        };
        i32::from(status >= 0)
    }

    /// A way to duplicate a handle of this process: `(source, target
    /// process, target, options)`, returning `DuplicateHandle`'s BOOL.
    type Duplicator = fn(HANDLE, HANDLE, *mut HANDLE, u32) -> i32;

    /// The two ways a program duplicates a handle, each through the shim.
    const DUPLICATORS: [(&str, Duplicator); 2] = [
        ("DuplicateHandle", duplicate),
        ("NtDuplicateObject", nt_duplicate),
    ];

    /// A process to move handles into: `cmd.exe` waiting on `ping`, killed
    /// when dropped.
    struct Receiver(std::process::Child);

    impl Receiver {
        fn start() -> Self {
            let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_string());
            let child = std::process::Command::new(comspec)
                .args(["/d", "/c", "ping -n 60 127.0.0.1 >nul"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("start a receiving process");
            Self(child)
        }

        fn process(&self) -> HANDLE {
            use std::os::windows::io::AsRawHandle;
            self.0.as_raw_handle() as HANDLE
        }
    }

    impl Drop for Receiver {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// A workspace handle moved into another process with
    /// `DUPLICATE_CLOSE_SOURCE` — through `DuplicateHandle` or directly
    /// through `NtDuplicateObject` — leaves no entry at its value, and an
    /// object opened there later is not taken for it
    /// (`issues/2026-10-06-a-handle-moved-away-with-duplicate-close-source-stays-in-the-shims-handle-map.md`,
    /// `issues/2026-10-06-a-handle-moved-away-with-ntduplicateobject-stays-in-the-shims-handle-map.md`).
    #[test]
    fn a_handle_moved_away_with_close_source_leaves_no_entry() {
        for (api, move_with) in DUPLICATORS {
            a_handle_moved_away_leaves_no_entry(api, move_with);
        }
    }

    fn a_handle_moved_away_leaves_no_entry(api: &str, move_with: Duplicator) {
        use std::os::windows::io::IntoRawHandle;
        let receiver = Receiver::start();
        let dir = tempfile::tempdir().expect("tempdir");
        let moved = std::fs::File::create(dir.path().join("moved.txt"))
            .expect("file")
            .into_raw_handle() as HANDLE;
        let map = super::super::handle_map::get();
        map.register(
            moved,
            OsString::from(r"C:\ws\moved.txt"),
            super::super::handle_map::HandleKind::File,
            0,
        );
        map.set_pending_delete(moved, true);
        let mut there: HANDLE = std::ptr::null_mut();
        let ok = move_with(
            moved,
            receiver.process(),
            &mut there,
            DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE,
        );
        assert_ne!(ok, 0, "{api}");
        assert!(
            map.lookup(moved).is_none(),
            "{api}: the moved handle's entry outlived it"
        );
        // The next open at the value is its own object.
        let mut others = Vec::new();
        for _ in 0..64 {
            let h = std::fs::File::open(dir.path().join("moved.txt"))
                .expect("reopen")
                .into_raw_handle() as HANDLE;
            others.push(h);
            if h == moved {
                assert!(
                    map.lookup(moved).is_none(),
                    "{api}: another object at the value is not a workspace handle"
                );
                break;
            }
        }
        for h in others {
            // SAFETY: handles this test opened.
            unsafe { win32_CloseHandle(h) };
        }
    }

    /// A move within the process — through `DuplicateHandle` or directly
    /// through `NtDuplicateObject` — keeps the entry, under the duplicate's
    /// value, once.
    #[test]
    fn a_handle_moved_within_the_process_keeps_its_entry() {
        for (api, move_with) in DUPLICATORS {
            a_handle_moved_within_the_process_keeps_it(api, move_with);
        }
    }

    fn a_handle_moved_within_the_process_keeps_it(api: &str, move_with: Duplicator) {
        use std::os::windows::io::IntoRawHandle;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let dir = tempfile::tempdir().expect("tempdir");
        let source = std::fs::File::create(dir.path().join("same.txt"))
            .expect("file")
            .into_raw_handle() as HANDLE;
        let map = super::super::handle_map::get();
        map.register(
            source,
            OsString::from(r"C:\ws\same.txt"),
            super::super::handle_map::HandleKind::File,
            0,
        );
        let fd_id = map.lookup_fd_id(source).expect("registered");
        let mut moved: HANDLE = std::ptr::null_mut();
        // SAFETY: the pseudo-handle names this process.
        let ok = move_with(
            source,
            unsafe { GetCurrentProcess() },
            &mut moved,
            DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE,
        );
        assert_ne!(ok, 0, "{api}");
        let entry = map
            .lookup(moved)
            .unwrap_or_else(|| panic!("{api}: the moved handle is still a workspace handle"));
        assert_eq!(entry.original_path, OsString::from(r"C:\ws\same.txt"));
        assert_eq!(map.refcount_of(fd_id), Some(1), "{api}");
        if moved != source {
            assert!(map.lookup(source).is_none(), "{api}");
        }
        let closed = map.unregister(moved).expect("registered");
        assert!(closed.was_last);
        // SAFETY: the handle the move produced.
        unsafe { win32_CloseHandle(moved) };
    }

    /// A copy made within the process — through `DuplicateHandle` or
    /// directly through `NtDuplicateObject` — is mirrored onto its value, and
    /// each duplication is accounted for exactly once: `DuplicateHandle`
    /// lowers to `NtDuplicateObject`, so a hook at both layers would see a
    /// kernel32 duplication twice.
    #[test]
    fn a_duplication_is_accounted_for_once_whichever_api_makes_it() {
        use std::os::windows::io::IntoRawHandle;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let dir = tempfile::tempdir().expect("tempdir");
        for (api, copy_with) in DUPLICATORS {
            let source = std::fs::File::create(dir.path().join(format!("{api}.txt")))
                .expect("file")
                .into_raw_handle() as HANDLE;
            let map = super::super::handle_map::get();
            map.register(
                source,
                OsString::from(format!(r"C:\ws\{api}.txt")),
                super::super::handle_map::HandleKind::File,
                0,
            );
            let fd_id = map.lookup_fd_id(source).expect("registered");
            DUPLICATIONS_ACCOUNTED.with(|n| n.set(0));
            let mut copy: HANDLE = std::ptr::null_mut();
            // SAFETY: the pseudo-handle names this process.
            let ok = copy_with(
                source,
                unsafe { GetCurrentProcess() },
                &mut copy,
                DUPLICATE_SAME_ACCESS,
            );
            assert_ne!(ok, 0, "{api}");
            assert_eq!(
                DUPLICATIONS_ACCOUNTED.with(std::cell::Cell::get),
                1,
                "{api}: one duplication, accounted for once"
            );
            assert_eq!(
                map.lookup_fd_id(copy),
                Some(fd_id),
                "{api}: the copy is mirrored"
            );
            assert_eq!(map.refcount_of(fd_id), Some(2), "{api}");
            for h in [source, copy] {
                map.unregister(h);
                // SAFETY: handles this test opened.
                unsafe { win32_CloseHandle(h) };
            }
        }
    }

    /// `NtDuplicateObject` with no target process and
    /// `DUPLICATE_CLOSE_SOURCE` makes no duplicate and closes the source — a
    /// close no close hook sees: the source's entry goes with it.
    #[test]
    fn a_handle_closed_by_nt_duplicate_object_without_a_target_leaves_no_entry() {
        use std::os::windows::io::IntoRawHandle;
        let dir = tempfile::tempdir().expect("tempdir");
        let closed = std::fs::File::create(dir.path().join("closed.txt"))
            .expect("file")
            .into_raw_handle() as HANDLE;
        let map = super::super::handle_map::get();
        map.register(
            closed,
            OsString::from(r"C:\ws\closed.txt"),
            super::super::handle_map::HandleKind::File,
            0,
        );
        let ok = nt_duplicate(
            closed,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            DUPLICATE_CLOSE_SOURCE,
        );
        assert_ne!(
            ok, 0,
            "NtDuplicateObject(no target, DUPLICATE_CLOSE_SOURCE)"
        );
        assert!(!handle_is_open(closed), "the kernel closed the source");
        assert!(
            map.lookup(closed).is_none(),
            "the closed handle's entry outlived it"
        );
    }

    /// What [`account_for_duplicate`] does with the source of a
    /// `DUPLICATE_CLOSE_SOURCE` call, case by case.
    #[test]
    fn a_closed_sources_entry_goes_and_completes_a_delete_only_when_nothing_holds_it() {
        use super::super::handle_map::{self, HandleKind};
        use std::os::windows::io::AsRawHandle;
        let map = handle_map::get();
        // Values far above any handle this test process has open.
        let (gone, gone_too) = (0x7FFF_FF00usize as HANDLE, 0x7FFF_FF04usize as HANDLE);
        assert!(!handle_is_open(gone) && !handle_is_open(gone_too));

        // Without DUPLICATE_CLOSE_SOURCE nothing is closed.
        map.register(gone, OsString::from(r"C:\ws\kept.txt"), HandleKind::File, 0);
        assert!(account_for_duplicate(gone, false, None, true).is_none());
        assert!(map.lookup(gone).is_some());

        // Moved away with a delete pending: the entry goes; the duplicate
        // holds the object, so the delete is not complete.
        map.set_pending_delete(gone, true);
        assert!(account_for_duplicate(gone, true, None, true).is_none());
        assert!(map.lookup(gone).is_none());

        // The call made no duplicate (it failed, or named no target
        // process) but closed the source: the last handle on an object
        // marked delete-on-close is gone, so the delete is complete.
        map.register(
            gone_too,
            OsString::from(r"C:\ws\deleted.txt"),
            HandleKind::File,
            0,
        );
        map.set_pending_delete(gone_too, true);
        let done = account_for_duplicate(gone_too, true, None, false)
            .expect("a completed delete-on-close");
        assert_eq!(done.original_path, OsString::from(r"C:\ws\deleted.txt"));
        assert!(map.lookup(gone_too).is_none());

        // A source that is still open (HANDLE_FLAG_PROTECT_FROM_CLOSE) keeps
        // its entry.
        let dir = tempfile::tempdir().expect("tempdir");
        let file = std::fs::File::create(dir.path().join("open.txt")).expect("file");
        let open = file.as_raw_handle() as HANDLE;
        map.register(open, OsString::from(r"C:\ws\open.txt"), HandleKind::File, 0);
        assert!(account_for_duplicate(open, true, None, true).is_none());
        assert!(map.lookup(open).is_some());
        map.unregister(open);
    }

    /// `FindFirstFileW` on a pattern in a directory that is not there is a
    /// missing path on the host (`ERROR_PATH_NOT_FOUND`), whatever the open
    /// of that directory said; every other failure is passed on.
    #[test]
    fn a_find_in_a_missing_directory_is_a_missing_path() {
        assert_eq!(
            find_directory_open_error(ERROR_FILE_NOT_FOUND),
            ERROR_PATH_NOT_FOUND
        );
        assert_eq!(
            find_directory_open_error(ERROR_PATH_NOT_FOUND),
            ERROR_PATH_NOT_FOUND
        );
        // A file where the directory should be: `ERROR_DIRECTORY`, as listed.
        assert_eq!(find_directory_open_error(267), 267);
        assert_eq!(
            find_directory_open_error(ERROR_ACCESS_DENIED),
            ERROR_ACCESS_DENIED
        );
    }

    /// The inheritance a `CreateFile*` open asks for, as the shim reads it.
    #[test]
    fn an_open_asks_for_an_inheritable_handle_as_its_parameters_say() {
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 0,
        };
        assert!(!security_attributes_inherit(std::ptr::null()));
        assert!(!security_attributes_inherit(&attributes));
        attributes.bInheritHandle = 1;
        assert!(security_attributes_inherit(&attributes));

        // CREATEFILE2_EXTENDED_PARAMETERS: four DWORDs, then
        // lpSecurityAttributes and hTemplateFile.
        #[repr(C)]
        struct CreateFile2Parameters {
            size: u32,
            file_attributes: u32,
            file_flags: u32,
            security_qos_flags: u32,
            security_attributes: *const SECURITY_ATTRIBUTES,
            template: HANDLE,
        }
        let mut params = CreateFile2Parameters {
            size: std::mem::size_of::<CreateFile2Parameters>() as u32,
            file_attributes: 0,
            file_flags: 0,
            security_qos_flags: 0,
            security_attributes: &attributes,
            template: std::ptr::null_mut(),
        };
        let as_ptr = |p: &CreateFile2Parameters| p as *const _ as *const core::ffi::c_void;
        assert!(create_file2_inherit(as_ptr(&params)));
        params.security_attributes = std::ptr::null();
        assert!(!create_file2_inherit(as_ptr(&params)));
        params.security_attributes = &attributes;
        params.size = 16; // too short to hold lpSecurityAttributes
        assert!(!create_file2_inherit(as_ptr(&params)));
        assert!(!create_file2_inherit(std::ptr::null()));
    }

    /// A forwarded HANDLE is made inheritable exactly when the open asked.
    #[test]
    fn a_forwarded_handle_is_inheritable_when_its_open_asked() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};
        let dir = tempfile::tempdir().expect("tempdir");
        let file = std::fs::File::create(dir.path().join("f.txt")).expect("file");
        let handle = file.as_raw_handle() as HANDLE;
        let flags = || {
            let mut flags = 0u32;
            // SAFETY: `handle` is live and `flags` writable.
            assert_ne!(unsafe { GetHandleInformation(handle, &mut flags) }, 0);
            flags & HANDLE_FLAG_INHERIT
        };
        assert_eq!(
            flags(),
            0,
            "std opens not inheritable, as the daemon forwards"
        );
        honor_inheritance(handle, false);
        assert_eq!(flags(), 0);
        honor_inheritance(handle, true);
        assert_eq!(flags(), HANDLE_FLAG_INHERIT);
    }

    /// `CreateFileW`'s last-error value on success: `ERROR_ALREADY_EXISTS`
    /// exactly when `CREATE_ALWAYS` or `OPEN_ALWAYS` found the file, zero
    /// otherwise (`issues/2026-10-05-replacing-a-workspace-file-reports-a-new-file.md`:
    /// the shim set no value on success).
    #[test]
    fn a_successful_open_reports_whether_it_found_the_file() {
        const OPEN_EXISTING: u32 = 3;
        assert_eq!(
            win32_open_last_error(CREATE_ALWAYS, false),
            ERROR_ALREADY_EXISTS
        );
        assert_eq!(
            win32_open_last_error(OPEN_ALWAYS, false),
            ERROR_ALREADY_EXISTS
        );
        assert_eq!(win32_open_last_error(CREATE_ALWAYS, true), 0);
        assert_eq!(win32_open_last_error(OPEN_ALWAYS, true), 0);
        assert_eq!(win32_open_last_error(CREATE_NEW, true), 0);
        assert_eq!(win32_open_last_error(OPEN_EXISTING, false), 0);
        assert_eq!(win32_open_last_error(TRUNCATE_EXISTING, false), 0);
    }

    /// `CREATE_NEW` on an existing file fails `ERROR_FILE_EXISTS`; every
    /// other failure keeps the daemon's code.
    #[test]
    fn an_exclusive_create_of_an_existing_file_fails_file_exists() {
        assert_eq!(
            win32_open_failure(CREATE_NEW, ERROR_ALREADY_EXISTS),
            ERROR_FILE_EXISTS
        );
        assert_eq!(
            win32_open_failure(CREATE_NEW, ERROR_ACCESS_DENIED),
            ERROR_ACCESS_DENIED
        );
        assert_eq!(
            win32_open_failure(CREATE_ALWAYS, ERROR_ALREADY_EXISTS),
            ERROR_ALREADY_EXISTS
        );
        assert_eq!(
            win32_open_failure(TRUNCATE_EXISTING, ERROR_FILE_NOT_FOUND),
            ERROR_FILE_NOT_FOUND
        );
    }

    #[test]
    fn a_redirected_drive_root_names_its_host_volume() {
        let identities = vec![ah_win_device_map::DriveVolumeIdentity {
            drive_letter: 'C',
            guid_form: r"\\?\Volume{ef25a17e-0538-4dae-9fbd-689dcc9cdb34}".to_string(),
            nt_form: r"\Device\HarddiskVolume5".to_string(),
        }];
        let want = Some(r"\\?\Volume{ef25a17e-0538-4dae-9fbd-689dcc9cdb34}\".to_string());
        assert_eq!(redirected_root_volume_name(r"C:\", &identities), want);
        assert_eq!(redirected_root_volume_name(r"c:\", &identities), want);
        assert_eq!(redirected_root_volume_name(r"\\?\C:\", &identities), want);
        // Not a drive root, not a redirected letter, not a mount point.
        assert_eq!(
            redirected_root_volume_name(r"C:\mnt\vol\", &identities),
            None
        );
        assert_eq!(redirected_root_volume_name(r"D:\", &identities), None);
        assert_eq!(redirected_root_volume_name("C:", &identities), None);
        assert_eq!(
            redirected_root_volume_name(r"\\?\Volume{x}\", &identities),
            None
        );
        // A published form that is no volume GUID path is not reported.
        let odd = vec![ah_win_device_map::DriveVolumeIdentity {
            drive_letter: 'C',
            guid_form: r"\Device\HarddiskVolume5".to_string(),
            nt_form: r"\Device\HarddiskVolume5".to_string(),
        }];
        assert_eq!(redirected_root_volume_name(r"C:\", &odd), None);
    }

    #[test]
    fn a_path_on_a_redirected_drive_is_under_its_longest_host_mount_point() {
        let mounts: Vec<String> = [
            r"C:\",
            r"D:\",
            r"C:\Mnt\Ddrive\",
            r"C:\Mnt\Ddrive\Mnt\Edrive\",
        ]
        .iter()
        .map(|m| m.to_string())
        .collect();
        let at = |path: &str| volume_path_of(path, &mounts);
        assert_eq!(at(r"C:\Users\zahary\x.txt").as_deref(), Some(r"C:\"));
        assert_eq!(at(r"C:\").as_deref(), Some(r"C:\"));
        assert_eq!(at(r"\\?\C:\Users").as_deref(), Some(r"C:\"));
        // The documented example, spelled as the caller spelled it.
        assert_eq!(
            at(r"C:\mnt\ddrive\Mnt\Edrive\Dir\Subdir\MyFile").as_deref(),
            Some(r"C:\mnt\ddrive\Mnt\Edrive\")
        );
        assert_eq!(at(r"C:\Mnt\Ddrive").as_deref(), Some(r"C:\Mnt\Ddrive\"));
        // A sibling whose name only starts like a mount point is not under it.
        assert_eq!(at(r"C:\Mnt\DdriveX\y").as_deref(), Some(r"C:\"));
        // No mount manager answer: the drive root.
        assert_eq!(volume_path_of(r"E:\x", &[]).as_deref(), Some(r"E:\"));
        // Not an absolute drive-letter path.
        assert_eq!(at(r"relative\x"), None);
        assert_eq!(at(r"C:relative"), None);
        assert_eq!(at(r"\\server\share\x"), None);
    }

    #[test]
    fn split_find_search_pattern_keeps_parent_for_extension_mask() {
        let pattern = split_find_search_pattern(r"D:\repo\lib\*.nimble");
        assert_eq!(
            pattern,
            FindSearchPattern {
                dir_path: r"D:\repo\lib".to_string(),
                mask: "*.nimble".to_string(),
            }
        );
    }

    #[test]
    fn split_find_search_pattern_preserves_drive_root() {
        let pattern = split_find_search_pattern(r"D:\*");
        assert_eq!(
            pattern,
            FindSearchPattern {
                dir_path: r"D:\".to_string(),
                mask: "*".to_string(),
            }
        );
    }

    #[test]
    fn split_find_search_pattern_handles_exact_name_without_parent() {
        let pattern = split_find_search_pattern("stdlib.nimble");
        assert_eq!(
            pattern,
            FindSearchPattern {
                dir_path: ".".to_string(),
                mask: "stdlib.nimble".to_string(),
            }
        );
    }

    #[test]
    fn matches_find_mask_handles_windows_wildcards_case_insensitively() {
        assert!(matches_find_mask("stdlib.nimble", "*.nimble"));
        assert!(matches_find_mask("StdLib.NIMBLE", "stdlib.nimble"));
        assert!(matches_find_mask("foo.txt", "foo.???"));
        assert!(matches_find_mask("foo", "*.*"));
        assert!(!matches_find_mask("stdlib.nimble", "*.nim"));
        assert!(!matches_find_mask("foo.txt", "foo.??"));
    }

    #[test]
    fn wildcard_find_masks_include_dot_entries() {
        assert!(find_mask_includes_dot_entries("*"));
        assert!(find_mask_includes_dot_entries("*.*"));
        assert!(find_mask_includes_dot_entries(""));
        assert!(!find_mask_includes_dot_entries("*.nim"));
        assert!(!find_mask_includes_dot_entries("README.md"));
    }

    /// **Regression gate for zero-sized `FindFirstFileW` results.**
    ///
    /// `write_find_data` used to hard-code `nFileSizeHigh = 0` and
    /// `nFileSizeLow = 0`, and `dir_iter_read` threw away the daemon-reported
    /// `DirEntry::len` before it could get there. Every
    /// `FindFirstFileW`/`FindNextFileW` enumeration inside the sandbox
    /// therefore returned correct names with zero sizes, so any consumer that
    /// totals sizes from the enumeration alone reported a near-empty
    /// workspace: a 2.27 GB tree measured as tens of kilobytes.
    ///
    /// This checks the 64-bit split explicitly, with a size above 4 GiB, so a
    /// future change that only populates the low word is caught too.
    /// `nFileSizeHigh`/`nFileSizeLow` are documented as the halves of one
    /// 64-bit size:
    /// <https://learn.microsoft.com/en-us/windows/win32/api/minwinbase/ns-minwinbase-win32_find_dataw>
    #[test]
    fn find_data_carries_the_daemon_reported_file_size() {
        // 5 in the high word, 7 in the low word: exercises both halves
        // independently, so a change that populates only one is caught.
        const SIZE: u64 = (5u64 << 32) | 7;
        let entry = FindEntry {
            name: "huge.bin".to_string(),
            kind: 0,
            len: SIZE,
            link_kind: 0,
            attributes: 0,
        };
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        write_find_data(&mut data as *mut WIN32_FIND_DATAW, &entry);

        let reported = ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64;
        assert_eq!(
            reported, SIZE,
            "FindFirstFileW/FindNextFileW must report the entry size the \
             daemon sent (DirEntry::len). A zero here makes every tree walk \
             that totals sizes from the enumeration report a near-empty \
             workspace."
        );
        assert_eq!(
            data.nFileSizeHigh, 5,
            "the high word must carry bits 32..64"
        );
        assert_eq!(data.nFileSizeLow, 7, "the low word must carry bits 0..32");
        assert_eq!(data.dwFileAttributes, FILE_ATTRIBUTE_NORMAL);
    }

    /// Directories report size 0, as NTFS does, regardless of what the daemon
    /// put in `len` for them.
    #[test]
    fn find_data_reports_zero_size_for_directories() {
        let entry = FindEntry {
            name: "subdir".to_string(),
            kind: 1,
            len: 4096,
            link_kind: 0,
            attributes: 0,
        };
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        write_find_data(&mut data as *mut WIN32_FIND_DATAW, &entry);
        assert_eq!(data.nFileSizeHigh, 0);
        assert_eq!(data.nFileSizeLow, 0);
        assert_eq!(data.dwFileAttributes, FILE_ATTRIBUTE_DIRECTORY);
    }

    /// Windows-Sandbox-Transparency M3: `FindFirstFileW` lists a link with
    /// `FILE_ATTRIBUTE_REPARSE_POINT`, its tag in `dwReserved0` and size 0,
    /// as NTFS does.
    #[test]
    fn find_data_reports_a_link_with_its_reparse_tag() {
        use agentharborfs_proto::messages::{
            IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK, LINK_KIND_JUNCTION,
            LINK_KIND_SYMLINK,
        };
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        let junction = FindEntry {
            name: "l_junc".to_string(),
            kind: 2,
            len: 40,
            link_kind: LINK_KIND_JUNCTION,
            attributes: 0,
        };
        write_find_data(&mut data as *mut WIN32_FIND_DATAW, &junction);
        assert_eq!(data.dwFileAttributes, 0x410);
        assert_eq!(data.dwReserved0, IO_REPARSE_TAG_MOUNT_POINT);
        assert_eq!((data.nFileSizeHigh, data.nFileSizeLow), (0, 0));

        let symfile = FindEntry {
            name: "l_symfile".to_string(),
            kind: 2,
            len: 9,
            link_kind: LINK_KIND_SYMLINK,
            attributes: 0,
        };
        write_find_data(&mut data as *mut WIN32_FIND_DATAW, &symfile);
        assert_eq!(data.dwFileAttributes, 0x420);
        assert_eq!(data.dwReserved0, IO_REPARSE_TAG_SYMLINK);
    }

    #[test]
    fn filter_find_entries_keeps_later_matching_entries() {
        let entries = vec![
            FindEntry {
                name: "system".to_string(),
                kind: 1,
                len: 0,
                link_kind: 0,
                attributes: 0,
            },
            FindEntry {
                name: "pure".to_string(),
                kind: 1,
                len: 0,
                link_kind: 0,
                attributes: 0,
            },
            FindEntry {
                name: "stdlib.nimble".to_string(),
                kind: 0,
                len: 1234,
                link_kind: 0,
                attributes: 0,
            },
        ];
        assert_eq!(
            filter_find_entries(entries, "*.nimble"),
            vec![FindEntry {
                name: "stdlib.nimble".to_string(),
                kind: 0,
                len: 1234,
                link_kind: 0,
                attributes: 0,
            }]
        );
    }

    #[test]
    fn ansi_to_string_decodes_ascii_createfile_path() {
        let path = b".git/objects/pack/tmp_pack_ABC123\0";
        assert_eq!(
            ansi_to_string(path.as_ptr()),
            Some(".git/objects/pack/tmp_pack_ABC123".to_string())
        );
    }

    #[test]
    fn crt_to_posix_flags_translates_msvcrt_create_exclusive() {
        let flags = crt_to_posix_flags(CRT_O_RDWR | CRT_O_CREAT | CRT_O_EXCL | CRT_O_BINARY);
        assert_eq!(flags & O_RDWR, O_RDWR);
        assert_eq!(flags & O_CREAT, O_CREAT);
        assert_eq!(flags & O_EXCL, O_EXCL);
        assert_eq!(flags & O_TRUNC, 0);
    }

    #[test]
    fn crt_to_posix_flags_preserves_append_intent() {
        let flags = crt_to_posix_flags(CRT_O_WRONLY | CRT_O_APPEND);
        assert_eq!(flags & O_WRONLY, O_WRONLY);
        assert_eq!(flags & O_APPEND, O_APPEND);
    }

    #[test]
    fn crt_open_osfhandle_flags_strips_create_disposition_bits() {
        let flags = crt_open_osfhandle_flags(
            CRT_O_RDWR | CRT_O_CREAT | CRT_O_EXCL | CRT_O_TRUNC | CRT_O_BINARY,
        );
        assert_eq!(flags & CRT_O_RDWR, CRT_O_RDWR);
        assert_eq!(flags & CRT_O_BINARY, CRT_O_BINARY);
        assert_eq!(flags & CRT_O_CREAT, 0);
        assert_eq!(flags & CRT_O_EXCL, 0);
        assert_eq!(flags & CRT_O_TRUNC, 0);
    }
}
