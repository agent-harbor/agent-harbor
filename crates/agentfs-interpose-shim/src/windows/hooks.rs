// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Win32 filesystem API hooks for AgentFS interpose shim (Windows).
//!
//! Each hook intercepts a Win32 filesystem entry point, decides whether the
//! path is in the AgentFS workspace, and forwards the operation to the
//! daemon. The contract (AgentFS.md:127-134, Windows-FS-Hooks.md "No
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

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::Mutex;

use agentfs_proto::messages::{Request, Response};
use once_cell::sync::Lazy;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, SetLastError};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_CREATION_DISPOSITION, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE,
    WIN32_FILE_ATTRIBUTE_DATA, WIN32_FIND_DATAW,
};

use super::error_map::{ERROR_GEN_FAILURE, posix_errno_to_win32};
use super::log::{Outcome, log_hook_str};
use super::skiplist::is_path_skipped_normalized;

// ─── Win32 constants ─────────────────────────────────────────────────────────

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
const INVALID_FILE_ATTRIBUTES: u32 = 0xFFFFFFFF;
const ERROR_FILE_NOT_FOUND: u32 = 2;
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

// POSIX open flags — match agentfs-core::platform Linux defaults.
const O_RDONLY: u32 = 0;
const O_WRONLY: u32 = 1;
const O_RDWR: u32 = 2;
const O_CREAT: u32 = 0o100; // 64
const O_TRUNC: u32 = 0o1000; // 512
const O_EXCL: u32 = 0o200; // 128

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

/// Send a request to the AgentFS daemon and return the response.
/// Returns `None` if the daemon is not connected.
///
/// Per `AgentFS.md`:127-134, callers MUST treat `None` (daemon unreachable)
/// as a failure to be reported back to the application — *never* as
/// permission to fall back to the unhooked syscall.
fn send_daemon_request(request: Request) -> Option<Result<Response, String>> {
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
unsafe fn fd_open_via_daemon(
    api: &'static str,
    raw_path: &str,
    abs_path: &str,
    desired_access: u32,
    creation_disposition: u32,
) -> HANDLE {
    let posix_flags = win32_to_posix_flags(desired_access, creation_disposition);
    let request = Request::fd_open(abs_path.to_string(), posix_flags, 0o644);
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
                super::handle_map::HandleKind::File,
                resp.fd_id,
            );
            handle
        }
        Some(Ok(ref resp @ Response::Error(_))) => {
            let code = daemon_error_to_win32(resp);
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "FdOpen",
                Outcome::Error(code),
            );
            set_last_error(code);
            INVALID_HANDLE_VALUE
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
            INVALID_HANDLE_VALUE
        }
        Some(Err(_)) | None => {
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "FdOpen",
                Outcome::Error(ERROR_GEN_FAILURE),
            );
            // Daemon unreachable or transport failure. Per AgentFS.md:127-134,
            // NEVER fall back to the unhooked CreateFileW — fail the call.
            set_last_error(ERROR_GEN_FAILURE);
            INVALID_HANDLE_VALUE
        }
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
    ) -> HANDLE => agentfs_CreateFileW {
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

        fd_open_via_daemon("CreateFileW", &path, &abs_path, dwDesiredAccess, dwCreationDisposition)
    }
}

stackable_hooks::hook! {
    unsafe fn CreateFile2(
        lpFileName: *const u16,
        dwDesiredAccess: u32,
        dwShareMode: u32,
        dwCreationDisposition: u32,
        pCreateExParams: *const core::ffi::c_void
    ) -> HANDLE => agentfs_CreateFile2 {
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

        fd_open_via_daemon("CreateFile2", &path, &abs_path, dwDesiredAccess, dwCreationDisposition)
    }
}

// ─── Path-based metadata ─────────────────────────────────────────────────────

stackable_hooks::hook! {
    unsafe fn GetFileAttributesExW(
        lpFileName: *const u16,
        fInfoLevelId: u32,
        lpFileInformation: *mut core::ffi::c_void
    ) -> i32 => agentfs_GetFileAttributesExW {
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
        let request = Request::stat(abs_path);
        match send_daemon_request(request) {
            Some(Ok(Response::Stat(stat_resp))) => {
                if fInfoLevelId != 0 || lpFileInformation.is_null() {
                    log_hook_str("GetFileAttributesExW", Some(&raw_path), Some(&log_path), "Stat", Outcome::Error(ERROR_INVALID_PARAMETER));
                    set_last_error(ERROR_INVALID_PARAMETER);
                    return 0;
                }

                let stat = &stat_resp.stat;
                let file_attributes = if stat.st_mode & 0o170000 == 0o040000 {
                    FILE_ATTRIBUTE_DIRECTORY
                } else {
                    FILE_ATTRIBUTE_NORMAL
                };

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
    ) -> u32 => agentfs_GetFileAttributesW {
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
        let request = Request::stat(abs_path);
        match send_daemon_request(request) {
            Some(Ok(Response::Stat(stat_resp))) => {
                let stat = &stat_resp.stat;
                log_hook_str("GetFileAttributesW", Some(&raw_path), Some(&log_path), "Stat", Outcome::Ok);
                if stat.st_mode & 0o170000 == 0o040000 {
                    FILE_ATTRIBUTE_DIRECTORY
                } else {
                    FILE_ATTRIBUTE_NORMAL
                }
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
    ) -> i32 => agentfs_SetFileAttributesW {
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

        // Translate Win32 attributes into a POSIX-ish mode. We can't faithfully
        // round-trip every bit, but we can convey read-only via 0o444 vs 0o644.
        const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
        let mode = if dwFileAttributes & FILE_ATTRIBUTE_READONLY != 0 {
            0o444
        } else {
            0o644
        };

        let raw_path = path.clone();
        let log_path = abs_path.clone();
        let request = Request::chmod(abs_path, mode);
        match send_daemon_request(request) {
            Some(Ok(Response::Chmod(_))) => {
                log_hook_str("SetFileAttributesW", Some(&raw_path), Some(&log_path), "Chmod", Outcome::Ok);
                1
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                let code = daemon_error_to_win32(resp);
                log_hook_str("SetFileAttributesW", Some(&raw_path), Some(&log_path), "Chmod", Outcome::Error(code));
                set_last_error(code);
                0
            }
            Some(Ok(_)) | Some(Err(_)) | None => {
                log_hook_str("SetFileAttributesW", Some(&raw_path), Some(&log_path), "Chmod", Outcome::Error(ERROR_GEN_FAILURE));
                set_last_error(ERROR_GEN_FAILURE);
                0
            }
        }
    }
}

// ─── Delete / rmdir / mkdir / rename / link ─────────────────────────────────

stackable_hooks::hook! {
    unsafe fn DeleteFileW(lpFileName: *const u16) -> i32 => agentfs_DeleteFileW {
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
    unsafe fn RemoveDirectoryW(lpPathName: *const u16) -> i32 => agentfs_RemoveDirectoryW {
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
    ) -> i32 => agentfs_CreateDirectoryW {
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
    ) -> i32 => agentfs_MoveFileExW {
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
    ) -> i32 => agentfs_MoveFileW {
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
    ) -> i32 => agentfs_MoveFileWithProgressW {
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
    ) -> i32 => agentfs_ReplaceFileW {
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
    ) -> i32 => agentfs_CreateHardLinkW {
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
                log_hook_str("CreateHardLinkW", Some(&old_path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(
                    lpFileName, lpExistingFileName, lpSecurityAttributes
                );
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
    ) -> u8 => agentfs_CreateSymbolicLinkW {
        let _ = dwFlags;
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
                log_hook_str("CreateSymbolicLinkW", Some(&link_path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(
                    lpSymlinkFileName, lpTargetFileName, dwFlags
                );
            }
        };

        let raw_combined = format!("{} -> {}", link_path, target);
        let resolved_combined = format!("{} -> {}", link_abs, target);
        let request = Request::symlink(target, link_abs);
        match send_daemon_request(request) {
            Some(Ok(Response::Symlink(_))) => {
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

// ─── Directory enumeration ──────────────────────────────────────────────────

/// State a single FindFirst/Next/Close session keeps in the shim. A daemon
/// dir-handle is the source of truth for traversal; the shim caches the
/// most-recently-fetched entry batch and an index into it.
struct DirIterState {
    daemon_handle: u64,
    pending: Vec<(String, u8)>,
    index: usize,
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

/// Encode a Vec<u16> into the fixed-size cFileName array.
fn write_find_data(data: *mut WIN32_FIND_DATAW, name: &str, kind: u8) {
    unsafe {
        let attrs = if kind == 1 {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        (*data).dwFileAttributes = attrs;
        (*data).ftCreationTime = std::mem::zeroed();
        (*data).ftLastAccessTime = std::mem::zeroed();
        (*data).ftLastWriteTime = std::mem::zeroed();
        (*data).nFileSizeHigh = 0;
        (*data).nFileSizeLow = 0;
        (*data).dwReserved0 = 0;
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

/// Strip the trailing `\*` or `/*` wildcard that callers of FindFirstFile
/// append. The daemon's `dir_open` expects a directory path, not a glob.
fn strip_search_wildcard(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.ends_with(b"\\*") || bytes.ends_with(b"/*") {
        return path[..path.len() - 2].to_string();
    }
    if bytes.ends_with(b"*") {
        return path[..path.len() - 1].to_string();
    }
    path.to_string()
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
unsafe fn dir_iter_read(daemon_handle: u64) -> Result<Vec<(String, u8)>, u32> {
    let request = Request::dir_read(daemon_handle);
    match send_daemon_request(request) {
        Some(Ok(Response::DirRead(resp))) => {
            let entries = resp
                .entries
                .into_iter()
                .map(|e| (String::from_utf8_lossy(&e.name).to_string(), e.kind))
                .collect();
            Ok(entries)
        }
        Some(Ok(ref resp @ Response::Error(_))) => Err(daemon_error_to_win32(resp)),
        _ => Err(ERROR_GEN_FAILURE),
    }
}

unsafe fn dir_iter_close(daemon_handle: u64) {
    let request = Request::dir_close(daemon_handle);
    let _ = send_daemon_request(request);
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
    let dir_only = strip_search_wildcard(&path);
    let abs_path = match workspace_path(&dir_only) {
        Some(p) => p,
        None => {
            log_hook_str(api, Some(&path), None, "passthrough", Outcome::Ok);
            return None;
        }
    };

    let raw_path_for_log = path.clone();
    let log_path = abs_path.clone();
    let daemon_handle = match dir_iter_open(&abs_path) {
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

    let entries = match dir_iter_read(daemon_handle) {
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

    let (first_name, first_kind) = (&entries[0].0, entries[0].1);
    write_find_data(find_data, first_name, first_kind);

    let state = Box::new(DirIterState {
        daemon_handle,
        pending: entries,
        index: 1,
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
    ) -> HANDLE => agentfs_FindFirstFileExW {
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
    ) -> HANDLE => agentfs_FindFirstFileW {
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
    ) -> i32 => agentfs_FindNextFileW {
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
            let extra = unsafe { dir_iter_read(state.daemon_handle) };
            match extra {
                Ok(e) if !e.is_empty() => {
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

        let (name, kind) = (state.pending[state.index].0.clone(), state.pending[state.index].1);
        state.index += 1;
        write_find_data(lpFindFileData as *mut WIN32_FIND_DATAW, &name, kind);
        log_hook_str("FindNextFileW", Some(&name), None, "DirRead", Outcome::Ok);
        1
    }
}

stackable_hooks::hook! {
    unsafe fn FindClose(hFindFile: HANDLE) -> i32 => agentfs_FindClose {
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
    unsafe fn CloseHandle(hObject: HANDLE) -> i32 => agentfs_CloseHandle {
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
        if let Some(ref r) = close_result {
            log_hook_str("CloseHandle", None, None, "HandleClose", Outcome::Ok);
            if r.was_last && r.pending_delete {
                // Last reference to a fd_id flagged delete-on-close
                // — issue Request::Unlink BEFORE the kernel closes
                // the backing-store HANDLE.  We deliberately keep
                // running through `call_next!` regardless of the
                // daemon's response: failing the CloseHandle return
                // value here would force the caller to leak the
                // HANDLE (Win32 CloseHandle's "0 = failure" mode is
                // for already-closed / invalid handles; we always
                // want the kernel side to release).  A daemon error
                // is logged so it's visible in AGENTFS_INTERPOSE_LOG.
                deferred_unlink_via_daemon("CloseHandle", &r.original_path);
            }
        }
        // Always pass through to the real CloseHandle so the kernel
        // releases the handle.  The shim never "swallows" a close.
        stackable_hooks::call_next!(hObject)
    }
}

/// Attempt to resolve an unknown HANDLE via the daemon's
/// cross-process tracking (M3.10).  Called from the close-site /
/// set-disposition hooks when they encounter a HANDLE that is NOT
/// in the local HandleMap — this is the symptom of (a) a HANDLE
/// duplicated cross-process from another process, or (b) a HANDLE
/// inherited via `CreateProcessW(bInheritHandles=TRUE)`.
///
/// On HIT, registers the HANDLE in the local HandleMap with the
/// returned metadata so subsequent hooks find it via the normal
/// path.  Returns `true` if the HANDLE was resolved (caller can
/// proceed with its deferred-delete logic), `false` if the
/// daemon reported `UnknownHandle` or an error.
///
/// **Fix-2 (2026-05-27) fast path**: when
/// `KNOWN_CROSS_PROCESS_HANDLES_EXIST = false` (the default for
/// processes that have no cross-process HANDLE registrations at
/// shim init), the daemon round-trip is skipped entirely and this
/// function returns `false`.  Most HANDLEs in a typical process
/// are non-workspace (console, sockets, sync objects, system DLL
/// handles), so the per-close daemon query was wasted on the
/// overwhelming majority of unknown HANDLEs.  The init-time
/// `Request::ListCrossProcessHandlesForPid` query (in
/// `super::run_cross_process_init_query`) sets the flag to `true`
/// iff the daemon reports at least one cross-process HANDLE for
/// this PID; the cross-process branch of our own `DuplicateHandle`
/// hook also flips it defensively after a successful announce.
pub(super) fn resolve_unknown_handle_via_daemon(handle: HANDLE) -> bool {
    // Fix-2: gate the daemon round-trip on the process-wide opt-in
    // flag.  Single relaxed atomic load; false-by-default for the
    // common no-cross-process case.
    if !super::cross_process_handle_resolve_enabled() {
        return false;
    }
    let req = Request::resolve_unknown_handle(handle as usize as u64);
    match send_daemon_request(req) {
        Some(Ok(Response::CrossProcessHandleMetadata(meta))) => {
            // HIT: register the HANDLE locally so subsequent hooks
            // see it.  We translate the kind byte back to
            // HandleKind; only File / Directory are duplicable.
            let kind = match meta.kind {
                1 => super::handle_map::HandleKind::Directory,
                _ => super::handle_map::HandleKind::File,
            };
            let path = OsString::from(String::from_utf8_lossy(&meta.original_path).into_owned());
            super::handle_map::get().register(handle, path, kind, meta.fd_id);
            log_hook_str(
                "ResolveUnknownHandle",
                None,
                None,
                "CrossProcessHandle[resolved]",
                Outcome::Ok,
            );
            true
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

/// Shared deferred-unlink dispatcher used by both `CloseHandle`
/// (here) and `NtClose` (in `nt_hooks.rs`).  Routes the daemon-side
/// `Request::Unlink(original_path)` and emits a structured log
/// line.  We deliberately don't propagate a daemon error to the
/// caller — the caller asked us to close a HANDLE; refusing to
/// close it would leak the kernel-side HANDLE and break the
/// caller's contract.  The daemon error is visible via
/// AGENTFS_INTERPOSE_LOG.
pub(super) fn deferred_unlink_via_daemon(api: &'static str, original_path: &std::ffi::OsStr) {
    let path = original_path.to_string_lossy().into_owned();
    let request = Request::unlink(path.clone());
    match send_daemon_request(request) {
        Some(Ok(Response::Unlink(_))) => {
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

// ─── DuplicateHandle hook (M3.9) ────────────────────────────────────────────
//
// `DuplicateHandle` creates a second HANDLE that points at the same
// kernel object as the source HANDLE.  For daemon-proxied file
// HANDLEs we MUST mirror this in our HANDLE map so the duplicate is
// also recognised as daemon-proxied (without this, the duplicate
// looks like a non-daemon HANDLE and every handle-based hook would
// pass through to the kernel for it).
//
// Cross-process duplication (source or target process != current)
// is a documented limitation: the returned HANDLE is only valid in
// the target process, not ours.  In that case we pass through
// without touching our map — the target process's shim (if any)
// would need to track the duplicate, but it has no way of knowing
// the fd_id the source process associated with the source HANDLE.
// This is identical to the situation a non-interposed process would
// be in.
stackable_hooks::hook! {
    unsafe fn DuplicateHandle(
        hSourceProcessHandle: HANDLE,
        hSourceHandle: HANDLE,
        hTargetProcessHandle: HANDLE,
        lpTargetHandle: *mut HANDLE,
        dwDesiredAccess: u32,
        bInheritHandle: i32,
        dwOptions: u32
    ) -> i32 => agentfs_DuplicateHandle {
        // Pass through to the real API first so the kernel does
        // the actual duplication and writes the new HANDLE into
        // `*lpTargetHandle`.
        let rc = stackable_hooks::call_next!(
            hSourceProcessHandle, hSourceHandle, hTargetProcessHandle,
            lpTargetHandle, dwDesiredAccess, bInheritHandle, dwOptions
        );
        if rc == 0 || lpTargetHandle.is_null() {
            return rc;
        }

        // Same-process duplication: mirror into our map directly.
        // Cross-process duplication: announce to the daemon so the
        // target process's shim can resolve the unknown HANDLE on
        // first workspace-relevant operation.
        let cur = current_process_pseudo_handle();
        let new_handle = unsafe { *lpTargetHandle };
        let source_fd_id = super::handle_map::get().lookup_fd_id(hSourceHandle);

        if hSourceProcessHandle == cur && hTargetProcessHandle == cur {
            // Same-process: mirror locally (existing M3.9 behaviour).
            if let Some(fd_id) = source_fd_id {
                if super::handle_map::get().register_existing(new_handle, fd_id) {
                    log_hook_str("DuplicateHandle", None, None, "DuplicateHandle[mirror]", Outcome::Ok);
                }
            }
        } else {
            // Cross-process (M3.10): announce to the daemon.  We
            // only bother if the source HANDLE was daemon-proxied —
            // otherwise the target process's shim would see a
            // non-workspace HANDLE and pass through to the kernel,
            // which is correct.
            if let Some(fd_id) = source_fd_id {
                // Resolve the target process PID.  When the caller
                // passed a real (not pseudo) process HANDLE we can
                // ask the kernel for its PID via GetProcessId; the
                // shim-side code only sees the HANDLE value here.
                let target_pid = unsafe {
                    use windows_sys::Win32::System::Threading::GetProcessId;
                    GetProcessId(hTargetProcessHandle)
                };
                if target_pid != 0 {
                    let req = Request::announce_cross_process_handle(
                        fd_id,
                        target_pid,
                        new_handle as usize as u64,
                    );
                    match send_daemon_request(req) {
                        Some(Ok(Response::AnnounceCrossProcessHandleAck(_))) => {
                            // Fix-2 (2026-05-27): defensively flip our
                            // own gate flag to `true` after a successful
                            // cross-process announce.  Rationale: the
                            // target process is now tracked daemon-side,
                            // and if that process later duplicates the
                            // HANDLE BACK into us, we have no way to
                            // know via an async daemon → shim push — but
                            // we MIGHT then see an "unknown" HANDLE that
                            // actually IS workspace-tracked.  Flipping
                            // the flag now keeps the resolve path armed
                            // for that rare scenario, at the cost of a
                            // few extra per-close round-trips.
                            super::KNOWN_CROSS_PROCESS_HANDLES_EXIST
                                .store(true, std::sync::atomic::Ordering::Relaxed);
                            log_hook_str(
                                "DuplicateHandle",
                                None,
                                None,
                                "DuplicateHandle[cross-process-announce]",
                                Outcome::Ok,
                            );
                        }
                        Some(Ok(_)) | Some(Err(_)) | None => {
                            // Daemon unreachable or error — log and
                            // continue.  The kernel already produced
                            // the duplicate; we just can't track it.
                            log_hook_str(
                                "DuplicateHandle",
                                None,
                                None,
                                "DuplicateHandle[cross-process-announce-failed]",
                                Outcome::Ok,
                            );
                        }
                    }
                } else {
                    log_hook_str(
                        "DuplicateHandle",
                        None,
                        None,
                        "DuplicateHandle[cross-process-pid-unknown]",
                        Outcome::Ok,
                    );
                }
            } else {
                log_hook_str(
                    "DuplicateHandle",
                    None,
                    None,
                    "DuplicateHandle[cross-process-non-daemon]",
                    Outcome::Ok,
                );
            }
        }
        rc
    }
}

/// Resolve the current-process pseudo-handle.  `GetCurrentProcess`
/// returns a sentinel constant (`(HANDLE)-1` on Win32) that
/// designates "the current process" without paying the cost of a
/// real OpenProcess.  We compare against it to gate the
/// shim-side bookkeeping in the `DuplicateHandle` hook.
fn current_process_pseudo_handle() -> HANDLE {
    -1i64 as usize as HANDLE
}
