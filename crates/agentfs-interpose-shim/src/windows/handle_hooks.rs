// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Win32 handle-based filesystem hooks (M3.6).
//!
//! These hooks complement the path-based hooks in `hooks.rs` and the
//! handle-based NT-API hooks in `nt_hooks.rs`.  They cover the
//! Win32-layer surface for operations on an already-open HANDLE:
//!
//!   * `SetFileInformationByHandle` — Win32 counterpart to
//!     `NtSetInformationFile`; choke point for `FileRenameInfo`,
//!     `FileDispositionInfo`, `FileEndOfFileInfo`, etc.
//!   * `GetFileInformationByHandle`, `GetFileInformationByHandleEx` —
//!     handle-based stat-style queries.
//!   * `GetFileTime`, `SetFileTime` — handle-based timestamp
//!     read/write.
//!   * `GetFinalPathNameByHandleW` — handle → path resolution.  CRITICAL:
//!     for daemon-proxied handles this MUST return the original
//!     **interpose-side** path (the workspace path the caller used to
//!     open the file), NOT the daemon's backing-store path.  Without
//!     this rewrite, callers that round-trip the path
//!     (`GetFinalPathNameByHandleW` → reopen with `CreateFileW`) learn
//!     the backing-store location and bypass the shim entirely.
//!
//! ## Routing decision
//!
//! Every hook starts with a `handle_map::get().lookup(handle)`.
//! Outcomes:
//!
//!   * `None`            → `call_next!` immediately (non-daemon handle;
//!                          the kernel owns it).
//!   * `Some(entry)`     → the dispatch logic in the hook body decides
//!                          whether to route through the daemon (rename,
//!                          delete) or pass through to the real OS API
//!                          (pure-metadata reads — the HANDLE points at
//!                          the right backing-store file).
//!
//! ## "No fallback on daemon error" still holds
//!
//! For operations that DO route through the daemon (rename), a daemon
//! error must propagate to the caller as the matching Win32 error
//! (`SetLastError` + `FALSE` return).  We do not fall back to
//! `call_next!` to retry against the kernel — that would defeat the
//! whole point of routing rename through the daemon (overlay metadata
//! would never update).

#![allow(non_snake_case)]
#![allow(non_camel_case_types)]
#![allow(clippy::too_many_arguments)]

use agentfs_proto::messages::{Request, Response};
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::Foundation::{HANDLE, SetLastError};

use super::error_map::{ERROR_GEN_FAILURE, posix_errno_to_win32};
use super::log::{Outcome, log_hook_str};

// ─── Win32 error constants ────────────────────────────────────────────────

const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

fn set_last_error(code: u32) {
    unsafe { SetLastError(code) };
}

/// Send a request to the daemon.  Mirrors the helper in `hooks.rs`.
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
        Response::Error(err) => posix_errno_to_win32(err.code.unwrap_or(5)),
        _ => 0,
    }
}

// ─── FILE_INFO_BY_HANDLE_CLASS values ─────────────────────────────────────
//
// Win32 declares these in `<winbase.h>` as a FILE_INFO_BY_HANDLE_CLASS
// enum.  We declare the discriminant values directly so the dispatch
// in SetFileInformationByHandle / GetFileInformationByHandleEx
// matches against the same numeric values the kernel sees.

#[allow(dead_code)]
mod file_info_class {
    /// FileBasicInfo
    pub const FILE_BASIC_INFO: u32 = 0;
    /// FileStandardInfo
    pub const FILE_STANDARD_INFO: u32 = 1;
    /// FileNameInfo
    pub const FILE_NAME_INFO: u32 = 2;
    /// FileRenameInfo
    pub const FILE_RENAME_INFO: u32 = 3;
    /// FileDispositionInfo
    pub const FILE_DISPOSITION_INFO: u32 = 4;
    /// FileAllocationInfo
    pub const FILE_ALLOCATION_INFO: u32 = 5;
    /// FileEndOfFileInfo
    pub const FILE_END_OF_FILE_INFO: u32 = 6;
}

/// Win32 `FILE_RENAME_INFO` layout (identical to the NT-API
/// `FILE_RENAME_INFORMATION`).  `FileNameLength` is in BYTES.
#[repr(C)]
struct FILE_RENAME_INFO_HEADER {
    ReplaceIfExists: u8,
    _padding: [u8; 7], // ReplaceIfExists is 1 byte but next u64 needs 8-aligned offset
    RootDirectory: HANDLE,
    FileNameLength: u32,
    // followed by FileName: [u16; FileNameLength/2]
}

/// Extract the new path from a Win32 FILE_RENAME_INFO buffer.  Returns
/// `None` if the buffer is too short or non-UTF-16-decodable.
///
/// Note: the Win32 `FILE_RENAME_INFO` struct uses a `BOOL`
/// (`ReplaceIfExists`) where the NT `FILE_RENAME_INFORMATION` uses a
/// `BOOLEAN` (single byte); see SetFileInformationByHandle's docs.
/// We use the single-byte form (`u8`) here matching the NT shape
/// because most modern compilers actually emit `FILE_RENAME_INFO`
/// with `ReplaceIfExists` as a single byte plus padding to align
/// `RootDirectory`.  The `FileName` offset is reliably:
/// `offsetof(FILE_RENAME_INFO, FileName)` which is the same as
/// `size_of::<FILE_RENAME_INFO_HEADER>` thanks to the explicit padding.
///
/// Safety: caller MUST ensure `buf` points to a valid buffer of at
/// least `length` bytes.
unsafe fn extract_rename_info_target(buf: *const core::ffi::c_void, length: u32) -> Option<String> {
    if buf.is_null() {
        return None;
    }
    let header_size = std::mem::size_of::<FILE_RENAME_INFO_HEADER>();
    if (length as usize) < header_size {
        return None;
    }
    let header = unsafe { &*(buf as *const FILE_RENAME_INFO_HEADER) };
    let name_len_bytes = header.FileNameLength as usize;
    if name_len_bytes == 0 {
        return Some(String::new());
    }
    if (length as usize) < header_size + name_len_bytes {
        return None;
    }
    let name_ptr = unsafe { (buf as *const u8).add(header_size) } as *const u16;
    let name_chars = name_len_bytes / 2;
    let slice = unsafe { std::slice::from_raw_parts(name_ptr, name_chars) };
    let os: std::ffi::OsString = {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(slice)
    };
    os.into_string().ok()
}

// ─── SetFileInformationByHandle ────────────────────────────────────────────

stackable_hooks::hook! {
    unsafe fn SetFileInformationByHandle(
        hFile: HANDLE,
        FileInformationClass: u32,
        lpFileInformation: *const core::ffi::c_void,
        dwBufferSize: u32
    ) -> i32 => agentfs_SetFileInformationByHandle {
        let entry = match super::handle_map::get().lookup(hFile) {
            Some(e) => e,
            None => return stackable_hooks::call_next!(
                hFile, FileInformationClass, lpFileInformation, dwBufferSize
            ),
        };
        let original_path = entry.original_path.to_string_lossy().into_owned();

        match FileInformationClass {
            // ── FileRenameInfo: route through daemon Rename ──────
            cls if cls == file_info_class::FILE_RENAME_INFO => {
                let new_path_raw = match extract_rename_info_target(lpFileInformation, dwBufferSize) {
                    Some(p) => p,
                    None => {
                        log_hook_str(
                            "SetFileInformationByHandle",
                            Some(&original_path),
                            None,
                            "Rename",
                            Outcome::Error(ERROR_INVALID_PARAMETER),
                        );
                        set_last_error(ERROR_INVALID_PARAMETER);
                        return 0;
                    }
                };
                let new_abs = match super::workspace_absolute(&new_path_raw) {
                    Some(p) => p,
                    None => {
                        log_hook_str(
                            "SetFileInformationByHandle",
                            Some(&original_path),
                            Some(&new_path_raw),
                            "Rename",
                            Outcome::Error(5),
                        );
                        set_last_error(5); // ERROR_ACCESS_DENIED
                        return 0;
                    }
                };
                let request = Request::rename(original_path.clone(), new_abs.clone());
                match send_daemon_request(request) {
                    Some(Ok(Response::Rename(_))) => {
                        // Preserve the entry's fd_id across the rename
                        // (M3.7): the daemon's directory-stream HandleId
                        // is unchanged by the rename — only the stored
                        // path is updated.
                        super::handle_map::get().register(
                            hFile,
                            std::ffi::OsString::from(&new_abs),
                            entry.kind,
                            entry.fd_id,
                        );
                        log_hook_str("SetFileInformationByHandle", Some(&original_path), Some(&new_abs), "Rename", Outcome::Ok);
                        1
                    }
                    Some(Ok(ref resp @ Response::Error(_))) => {
                        let code = daemon_error_to_win32(resp);
                        log_hook_str("SetFileInformationByHandle", Some(&original_path), Some(&new_abs), "Rename", Outcome::Error(code));
                        set_last_error(code);
                        0
                    }
                    _ => {
                        log_hook_str("SetFileInformationByHandle", Some(&original_path), Some(&new_abs), "Rename", Outcome::Error(ERROR_GEN_FAILURE));
                        set_last_error(ERROR_GEN_FAILURE);
                        0
                    }
                }
            }

            // ── FileDispositionInfo: route delete-on-close through
            // the daemon's path-based Unlink so the overlay's
            // bookkeeping (whiteout recording, node-table cleanup,
            // parent-dir unlink, ctime update, event emission — see
            // vfs.rs::unlink) runs synchronously.
            //
            // We route EAGERLY (at the Set... call site, not at
            // last-handle-close). Strictly speaking NT semantics
            // delete the file when the LAST handle closes; in
            // practice every observed caller issues
            // Set...DeleteFile=1 and immediately closes their
            // single handle, so the visible behavior matches.
            // Without this routing, the kernel applies delete-on-
            // close to the backing-store HANDLE alone and a
            // lower-layer entry would "resurrect" on subsequent
            // stat/readdir.
            //
            // After a successful daemon Unlink we ALSO pass through
            // so the kernel's delete-on-close bookkeeping on the
            // backing-store HANDLE stays consistent; on daemon
            // error we return the matching Win32 error WITHOUT
            // call_next! (no-fallback-on-daemon-error invariant).
            cls if cls == file_info_class::FILE_DISPOSITION_INFO => {
                let delete = if !lpFileInformation.is_null() && dwBufferSize >= 1 {
                    unsafe { (*(lpFileInformation as *const u8)) & 0x01 != 0 }
                } else {
                    false
                };
                if !delete {
                    log_hook_str(
                        "SetFileInformationByHandle",
                        Some(&original_path),
                        None,
                        "FileDispositionInfo[cancel]",
                        Outcome::Ok,
                    );
                    return stackable_hooks::call_next!(
                        hFile, FileInformationClass, lpFileInformation, dwBufferSize
                    );
                }
                let request = Request::unlink(original_path.clone());
                match send_daemon_request(request) {
                    Some(Ok(Response::Unlink(_))) => {
                        log_hook_str(
                            "SetFileInformationByHandle",
                            Some(&original_path),
                            None,
                            "FileDispositionInfo[unlink]",
                            Outcome::Ok,
                        );
                        stackable_hooks::call_next!(
                            hFile, FileInformationClass, lpFileInformation, dwBufferSize
                        )
                    }
                    Some(Ok(ref resp @ Response::Error(_))) => {
                        let code = daemon_error_to_win32(resp);
                        log_hook_str(
                            "SetFileInformationByHandle",
                            Some(&original_path),
                            None,
                            "FileDispositionInfo[unlink]",
                            Outcome::Error(code),
                        );
                        set_last_error(code);
                        0
                    }
                    _ => {
                        log_hook_str(
                            "SetFileInformationByHandle",
                            Some(&original_path),
                            None,
                            "FileDispositionInfo[unlink]",
                            Outcome::Error(ERROR_GEN_FAILURE),
                        );
                        set_last_error(ERROR_GEN_FAILURE);
                        0
                    }
                }
            }

            // ── FileEndOfFileInfo / FileAllocationInfo: log + pass
            // through (HANDLE already on backing store).
            cls if cls == file_info_class::FILE_END_OF_FILE_INFO
                || cls == file_info_class::FILE_ALLOCATION_INFO => {
                log_hook_str(
                    "SetFileInformationByHandle",
                    Some(&original_path),
                    None,
                    "FileEndOfFileInfo",
                    Outcome::Ok,
                );
                stackable_hooks::call_next!(
                    hFile, FileInformationClass, lpFileInformation, dwBufferSize
                )
            }

            // ── Catch-all (FileBasicInfo, etc.): log + pass through
            _ => {
                log_hook_str(
                    "SetFileInformationByHandle",
                    Some(&original_path),
                    None,
                    "passthrough",
                    Outcome::Ok,
                );
                stackable_hooks::call_next!(
                    hFile, FileInformationClass, lpFileInformation, dwBufferSize
                )
            }
        }
    }
}

// ─── GetFileInformationByHandle ────────────────────────────────────────────

stackable_hooks::hook! {
    unsafe fn GetFileInformationByHandle(
        hFile: HANDLE,
        lpFileInformation: *mut core::ffi::c_void
    ) -> i32 => agentfs_GetFileInformationByHandle {
        let was_daemon_handle = super::handle_map::get().lookup(hFile).is_some();
        if was_daemon_handle {
            log_hook_str(
                "GetFileInformationByHandle",
                None,
                None,
                "passthrough",
                Outcome::Ok,
            );
        }
        // The daemon-side HANDLE already points at the backing-store
        // file — the real OS API returns the correct metadata.  No
        // daemon round-trip needed.
        stackable_hooks::call_next!(hFile, lpFileInformation)
    }
}

stackable_hooks::hook! {
    unsafe fn GetFileInformationByHandleEx(
        hFile: HANDLE,
        FileInformationClass: u32,
        lpFileInformation: *mut core::ffi::c_void,
        dwBufferSize: u32
    ) -> i32 => agentfs_GetFileInformationByHandleEx {
        let was_daemon_handle = super::handle_map::get().lookup(hFile).is_some();
        if was_daemon_handle {
            log_hook_str(
                "GetFileInformationByHandleEx",
                None,
                None,
                "passthrough",
                Outcome::Ok,
            );
        }
        stackable_hooks::call_next!(
            hFile, FileInformationClass, lpFileInformation, dwBufferSize
        )
    }
}

// ─── GetFileTime / SetFileTime ─────────────────────────────────────────────

stackable_hooks::hook! {
    unsafe fn GetFileTime(
        hFile: HANDLE,
        lpCreationTime: *mut core::ffi::c_void,
        lpLastAccessTime: *mut core::ffi::c_void,
        lpLastWriteTime: *mut core::ffi::c_void
    ) -> i32 => agentfs_GetFileTime {
        let was_daemon_handle = super::handle_map::get().lookup(hFile).is_some();
        if was_daemon_handle {
            log_hook_str("GetFileTime", None, None, "passthrough", Outcome::Ok);
        }
        stackable_hooks::call_next!(
            hFile, lpCreationTime, lpLastAccessTime, lpLastWriteTime
        )
    }
}

stackable_hooks::hook! {
    unsafe fn SetFileTime(
        hFile: HANDLE,
        lpCreationTime: *const core::ffi::c_void,
        lpLastAccessTime: *const core::ffi::c_void,
        lpLastWriteTime: *const core::ffi::c_void
    ) -> i32 => agentfs_SetFileTime {
        let was_daemon_handle = super::handle_map::get().lookup(hFile).is_some();
        if was_daemon_handle {
            log_hook_str("SetFileTime", None, None, "passthrough", Outcome::Ok);
        }
        // The HANDLE already points at the backing-store file — the
        // real OS API applies the timestamps to the right inode.
        stackable_hooks::call_next!(
            hFile, lpCreationTime, lpLastAccessTime, lpLastWriteTime
        )
    }
}

// ─── GetFinalPathNameByHandleW ────────────────────────────────────────────
//
// This hook is the critical one for path-hiding.  Without it, callers
// can use:
//   1. CreateFileW(workspace_path) → daemon-proxied HANDLE
//   2. GetFinalPathNameByHandleW(HANDLE) → returns daemon's backing-
//      store path (e.g. `C:\Users\…\AgentFS\branch\upper\...`)
//   3. Re-CreateFileW(backing_store_path) → bypasses the shim entirely
//      because the path isn't under the workspace root.
//
// By rewriting the answer to the **original** interpose-side path,
// step 3 above re-routes through the shim and stays mediated.
//
// Flags (`dwFlags`):
//   - `FILE_NAME_NORMALIZED` (0) — normalised relative paths
//   - `FILE_NAME_OPENED` (8)     — exactly as opened
//   - `VOLUME_NAME_DOS` (0)      — `C:\foo` form (default)
//   - `VOLUME_NAME_GUID` (1)     — `\\?\Volume{guid}\foo`
//   - `VOLUME_NAME_NT` (2)       — `\Device\HarddiskVolume1\foo`
//   - `VOLUME_NAME_NONE` (4)     — `\foo` (no volume prefix)
//
// We return the stored `original_path` (which is already the Win32
// DOS form), and honor the buffer-size contract:
//   - If the path fits in the buffer: copy + null-terminate + return
//     length WITHOUT the null.
//   - If the buffer is too small: return the REQUIRED length
//     INCLUDING the null (this is the Win32 convention for "buffer
//     too small" — the caller can then allocate the right size and
//     retry).

stackable_hooks::hook! {
    unsafe fn GetFinalPathNameByHandleW(
        hFile: HANDLE,
        lpszFilePath: *mut u16,
        cchFilePath: u32,
        dwFlags: u32
    ) -> u32 => agentfs_GetFinalPathNameByHandleW {
        let _ = dwFlags; // FILE_NAME_NORMALIZED | VOLUME_NAME_DOS — the only
                         // combination we support; other combinations would
                         // require a richer rewrite path.
        let entry = match super::handle_map::get().lookup(hFile) {
            Some(e) => e,
            None => return stackable_hooks::call_next!(
                hFile, lpszFilePath, cchFilePath, dwFlags
            ),
        };
        let original_path = entry.original_path.clone();

        // Encode to UTF-16; do NOT add a trailing NUL ourselves —
        // Windows expects the count to exclude the NUL on the
        // "success" return path and include it on the "buffer too
        // small" return path.
        let wide: Vec<u16> = std::ffi::OsStr::new(&original_path)
            .encode_wide()
            .collect();
        let needed_chars = wide.len();
        let needed_with_nul = needed_chars + 1;

        log_hook_str(
            "GetFinalPathNameByHandleW",
            Some(&original_path.to_string_lossy()),
            None,
            "FdGetFinalPath",
            Outcome::Ok,
        );

        if cchFilePath as usize >= needed_with_nul {
            // Buffer is big enough: copy + null-terminate, return
            // length WITHOUT the NUL.
            if !lpszFilePath.is_null() {
                unsafe {
                    for (i, c) in wide.iter().enumerate() {
                        *lpszFilePath.add(i) = *c;
                    }
                    *lpszFilePath.add(needed_chars) = 0;
                }
            }
            needed_chars as u32
        } else {
            // Buffer too small: return required size INCLUDING the
            // terminator so the caller can retry with the right
            // allocation.  Also SetLastError(ERROR_INSUFFICIENT_BUFFER)
            // per the documented contract.
            set_last_error(ERROR_INSUFFICIENT_BUFFER);
            needed_with_nul as u32
        }
    }
}

// ─── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn build_rename_info(target: &str, replace: bool) -> (Vec<u8>, u32) {
        let wide: Vec<u16> = target.encode_utf16().collect();
        let name_bytes = wide.len() * 2;
        let header_size = std::mem::size_of::<FILE_RENAME_INFO_HEADER>();
        let total = header_size + name_bytes;
        let mut buf = vec![0u8; total];
        unsafe {
            let header = buf.as_mut_ptr() as *mut FILE_RENAME_INFO_HEADER;
            (*header).ReplaceIfExists = if replace { 1 } else { 0 };
            (*header).RootDirectory = std::ptr::null_mut() as HANDLE;
            (*header).FileNameLength = name_bytes as u32;
        }
        let name_ptr = unsafe { buf.as_mut_ptr().add(header_size) } as *mut u16;
        for (i, c) in wide.iter().enumerate() {
            unsafe { *name_ptr.add(i) = *c };
        }
        (buf, total as u32)
    }

    #[test]
    fn extract_rename_info_decodes_target() {
        let (buf, len) = build_rename_info(r"C:\workspace\new.txt", true);
        let out =
            unsafe { extract_rename_info_target(buf.as_ptr() as *const core::ffi::c_void, len) };
        assert_eq!(out, Some(r"C:\workspace\new.txt".to_string()));
    }

    #[test]
    fn extract_rename_info_rejects_null() {
        let out = unsafe { extract_rename_info_target(std::ptr::null(), 100) };
        assert!(out.is_none());
    }

    #[test]
    fn extract_rename_info_rejects_truncated_buffer() {
        // Header says FileNameLength=20 but buffer is only header-sized.
        let header_size = std::mem::size_of::<FILE_RENAME_INFO_HEADER>();
        let mut buf = vec![0u8; header_size];
        unsafe {
            let header = buf.as_mut_ptr() as *mut FILE_RENAME_INFO_HEADER;
            (*header).FileNameLength = 20;
        }
        let out = unsafe {
            extract_rename_info_target(buf.as_ptr() as *const core::ffi::c_void, header_size as u32)
        };
        assert!(out.is_none());
    }

    #[test]
    fn file_info_class_constants_pinned() {
        // Pin against winbase.h's FILE_INFO_BY_HANDLE_CLASS enum.
        // Reordering or "fixing" these would route the wrong
        // disposition class through the daemon — these tests are
        // the canary.
        assert_eq!(file_info_class::FILE_BASIC_INFO, 0);
        assert_eq!(file_info_class::FILE_STANDARD_INFO, 1);
        assert_eq!(file_info_class::FILE_NAME_INFO, 2);
        assert_eq!(file_info_class::FILE_RENAME_INFO, 3);
        assert_eq!(file_info_class::FILE_DISPOSITION_INFO, 4);
        assert_eq!(file_info_class::FILE_ALLOCATION_INFO, 5);
        assert_eq!(file_info_class::FILE_END_OF_FILE_INFO, 6);
    }
}
