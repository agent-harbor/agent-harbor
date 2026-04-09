// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Win32 filesystem API hooks for AgentFS interpose shim.
//!
//! Each hook intercepts a Win32 filesystem function, checks if the path is
//! within the interposed working directory, and if so forwards the operation
//! to the AgentFS daemon over named pipes. Paths outside the working directory
//! are passed through transparently.
//!
//! If the daemon is not connected, all hooks pass through transparently.

#![allow(non_snake_case)]
#![allow(clippy::too_many_arguments)]
#![allow(unused_doc_comments)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;

use agentfs_proto::messages::{Request, Response};
use windows_sys::Win32::Foundation::{HANDLE, SetLastError};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_CREATION_DISPOSITION, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE,
    WIN32_FILE_ATTRIBUTE_DATA,
};

// Win32 constants
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
const ERROR_FILE_NOT_FOUND: u32 = 2;

// Win32 access flags
const GENERIC_READ: u32 = 0x80000000;
const GENERIC_WRITE: u32 = 0x40000000;

// Win32 creation disposition values
const CREATE_NEW: u32 = 1;
const CREATE_ALWAYS: u32 = 2;
#[allow(dead_code)]
const OPEN_EXISTING: u32 = 3;
const OPEN_ALWAYS: u32 = 4;
const TRUNCATE_EXISTING: u32 = 5;

// POSIX open flags
const O_RDONLY: u32 = 0;
const O_WRONLY: u32 = 1;
const O_RDWR: u32 = 2;
const O_CREAT: u32 = 0x40;
const O_TRUNC: u32 = 0x200;
const O_EXCL: u32 = 0x80;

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
/// Returns `None` if the daemon is not connected (passthrough mode).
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
            super::error_map::posix_errno_to_win32(code)
        }
        _ => 0,
    }
}

/// Convert Win32 creation disposition and desired access flags to POSIX open flags.
fn win32_to_posix_flags(desired_access: u32, creation_disposition: u32) -> u32 {
    let access = if (desired_access & GENERIC_READ != 0) && (desired_access & GENERIC_WRITE != 0) {
        O_RDWR
    } else if desired_access & GENERIC_WRITE != 0 {
        O_WRONLY
    } else {
        O_RDONLY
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

/// Try to relativize a path to the daemon's working directory.
/// Returns None if the path is outside the workdir (should be passed through).
fn try_relativize(abs_path: &str) -> Option<String> {
    super::relativize_path(abs_path)
}

// ─── Hooks ───────────────────────────────────────────────────────────────────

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
        // On Windows, FsCore::fd_open is a stub (FD forwarding is Unix-only).
        // We pass through to the real CreateFileW. The daemon tracks file state
        // via stat/mkdir/rmdir/unlink/rename hooks instead. The actual file I/O
        // (ReadFile/WriteFile) goes directly to the kernel on the real handle.
        //
        // Future: implement a VFS-only "register_open" request that doesn't
        // require FD forwarding, so the daemon can track opens without needing
        // to return a file descriptor.
        stackable_hooks::call_next!(
            lpFileName, dwDesiredAccess, dwShareMode,
            lpSecurityAttributes, dwCreationDisposition,
            dwFlagsAndAttributes, hTemplateFile
        )
    }
}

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

        let rel_path = match try_relativize(&path) {
            Some(r) => r,
            None => {
                return stackable_hooks::call_next!(lpFileName, fInfoLevelId, lpFileInformation);
            }
        };

        let request = Request::stat(rel_path);
        match send_daemon_request(request) {
            None => {
                stackable_hooks::call_next!(lpFileName, fInfoLevelId, lpFileInformation)
            }
            Some(Ok(Response::Stat(stat_resp))) => {
                if fInfoLevelId != 0 || lpFileInformation.is_null() {
                    return stackable_hooks::call_next!(lpFileName, fInfoLevelId, lpFileInformation);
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
                1 // TRUE
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                set_last_error(daemon_error_to_win32(resp));
                0 // FALSE
            }
            Some(Err(_)) => {
                set_last_error(ERROR_FILE_NOT_FOUND);
                0
            }
            Some(Ok(_)) => {
                stackable_hooks::call_next!(lpFileName, fInfoLevelId, lpFileInformation)
            }
        }
    }
}

stackable_hooks::hook! {
    unsafe fn DeleteFileW(lpFileName: *const u16) -> i32 => agentfs_DeleteFileW {
        let path = match wide_to_string(lpFileName) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(lpFileName),
        };

        let rel_path = match try_relativize(&path) {
            Some(r) => r,
            None => return stackable_hooks::call_next!(lpFileName),
        };

        let request = Request::unlink(rel_path);
        match send_daemon_request(request) {
            None | Some(Ok(Response::Unlink(_))) => {
                stackable_hooks::call_next!(lpFileName)
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                set_last_error(daemon_error_to_win32(resp));
                0
            }
            Some(Err(_)) => { set_last_error(ERROR_FILE_NOT_FOUND); 0 }
            Some(Ok(_)) => stackable_hooks::call_next!(lpFileName),
        }
    }
}

stackable_hooks::hook! {
    unsafe fn RemoveDirectoryW(lpPathName: *const u16) -> i32 => agentfs_RemoveDirectoryW {
        let path = match wide_to_string(lpPathName) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(lpPathName),
        };

        let rel_path = match try_relativize(&path) {
            Some(r) => r,
            None => return stackable_hooks::call_next!(lpPathName),
        };

        let request = Request::rmdir(rel_path);
        match send_daemon_request(request) {
            None | Some(Ok(Response::Rmdir(_))) => {
                stackable_hooks::call_next!(lpPathName)
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                set_last_error(daemon_error_to_win32(resp));
                0
            }
            Some(Err(_)) => { set_last_error(ERROR_FILE_NOT_FOUND); 0 }
            Some(Ok(_)) => stackable_hooks::call_next!(lpPathName),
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

        let rel_path = match try_relativize(&path) {
            Some(r) => r,
            None => return stackable_hooks::call_next!(lpPathName, lpSecurityAttributes),
        };

        let request = Request::mkdir(rel_path, 0o755);
        match send_daemon_request(request) {
            None | Some(Ok(Response::Mkdir(_))) => {
                stackable_hooks::call_next!(lpPathName, lpSecurityAttributes)
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                set_last_error(daemon_error_to_win32(resp));
                0
            }
            Some(Err(_)) => { set_last_error(ERROR_FILE_NOT_FOUND); 0 }
            Some(Ok(_)) => stackable_hooks::call_next!(lpPathName, lpSecurityAttributes),
        }
    }
}

stackable_hooks::hook! {
    unsafe fn MoveFileExW(
        lpExistingFileName: *const u16,
        lpNewFileName: *const u16,
        dwFlags: u32
    ) -> i32 => agentfs_MoveFileExW {
        let old_path = match wide_to_string(lpExistingFileName) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(lpExistingFileName, lpNewFileName, dwFlags),
        };
        let new_path = match wide_to_string(lpNewFileName) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(lpExistingFileName, lpNewFileName, dwFlags),
        };

        let old_rel = match try_relativize(&old_path) {
            Some(r) => r,
            None => return stackable_hooks::call_next!(lpExistingFileName, lpNewFileName, dwFlags),
        };
        let new_rel = match try_relativize(&new_path) {
            Some(r) => r,
            None => return stackable_hooks::call_next!(lpExistingFileName, lpNewFileName, dwFlags),
        };

        let request = Request::rename(old_rel, new_rel);
        match send_daemon_request(request) {
            None | Some(Ok(Response::Rename(_))) => {
                stackable_hooks::call_next!(lpExistingFileName, lpNewFileName, dwFlags)
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                set_last_error(daemon_error_to_win32(resp));
                0
            }
            Some(Err(_)) => { set_last_error(ERROR_FILE_NOT_FOUND); 0 }
            Some(Ok(_)) => stackable_hooks::call_next!(lpExistingFileName, lpNewFileName, dwFlags),
        }
    }
}
