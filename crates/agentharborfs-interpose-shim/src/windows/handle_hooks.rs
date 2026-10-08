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
//!     the kernel owns it).
//!   * `Some(entry)`     → the dispatch logic in the hook body decides
//!     whether to route through the daemon (rename,
//!     delete) or pass through to the real OS API
//!     (pure-metadata reads — the HANDLE points at
//!     the right backing-store file).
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

use agentharborfs_proto::messages::{Request, Response};
use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HANDLE, SetLastError};

use super::error_map::{ERROR_GEN_FAILURE, posix_errno_to_win32};
use super::log::{Outcome, log_hook_str};

// ─── Win32 error constants ────────────────────────────────────────────────

const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

// ─── Win32 GetFinalPathNameByHandleW flag constants ───────────────────────
//
// Defined locally so the formatter logic (and its unit tests) can build
// flag masks without pulling in `windows-sys` constants — keeping the
// formatter pure-Rust and unit-testable on non-Windows hosts.

const VOLUME_NAME_DOS: u32 = 0x0;
const VOLUME_NAME_GUID: u32 = 0x1;
const VOLUME_NAME_NT: u32 = 0x2;
const VOLUME_NAME_NONE: u32 = 0x4;
const VOLUME_NAME_MASK: u32 =
    VOLUME_NAME_DOS | VOLUME_NAME_GUID | VOLUME_NAME_NT | VOLUME_NAME_NONE;

#[allow(dead_code)] // used only for documentation parity in tests / docs;
// the production code path tests for `FILE_NAME_OPENED` directly.
const FILE_NAME_NORMALIZED: u32 = 0x0;
const FILE_NAME_OPENED: u32 = 0x8;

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
    // CRITICAL: `size_of::<FILE_RENAME_INFO_HEADER>()` is 24 on x64
    // (Rust appends 4 bytes of trailing padding to make the struct's
    // size a multiple of its 8-byte alignment).  The kernel writes
    // `FileName` immediately after `FileNameLength` (at offset 20),
    // NOT at offset 24, so using size_of would skip 4 bytes of the
    // filename and run past the buffer end.  This matches the layout
    // bug previously fixed in `nt_hooks::extract_rename_target`.
    const FIELD_OFFSET_FILENAME: usize = 20;
    let header_size = FIELD_OFFSET_FILENAME;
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
    ) -> i32 => agentharborfs_SetFileInformationByHandle {
        let entry = match super::handle_map::get().lookup(hFile) {
            Some(e) => e,
            // A HANDLE another process passed to this one that the shim has
            // not met yet: a delete disposition set or cancelled through it
            // is the shared open's (`passed_handles`, "A delete belongs to
            // the open"), so it is resolved first, as the close hooks do.
            None if FileInformationClass == file_info_class::FILE_DISPOSITION_INFO
                && super::hooks::resolve_unknown_handle_via_daemon(hFile) =>
            {
                match super::handle_map::get().lookup(hFile) {
                    Some(e) => e,
                    None => return stackable_hooks::call_next!(
                        hFile, FileInformationClass, lpFileInformation, dwBufferSize
                    ),
                }
            }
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
                // `ReplaceIfExists`: the rename replaces an existing name only
                // when asked, as the daemon judges by NTFS's rules.
                let windows = unsafe {
                    super::nt_hooks::rename_info_request(lpFileInformation, dwBufferSize, false)
                };
                let request =
                    Request::rename_windows(original_path.clone(), new_abs.clone(), windows);
                match send_daemon_request(request) {
                    Some(Ok(Response::Rename(_))) => {
                        // Preserve the entry's fd_id / refcount /
                        // pending_delete across the rename: only the
                        // stored path changes.
                        super::handle_map::get().update_path(
                            hFile,
                            std::ffi::OsString::from(&new_abs),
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

            // ── FileDispositionInfo: defer delete-on-close to the
            // last-HANDLE-close site (M3.9, 2026-05-27).
            //
            // The Set... call ONLY flips the FdState's
            // `pending_delete` flag in the HANDLE map (per-fd_id, so
            // every duplicate HANDLE sees the same flag) and then
            // call_next!s to the kernel so its backing-store FCB
            // tracks delete-on-close.  The actual daemon
            // Request::Unlink runs from `agentharborfs_CloseHandle` /
            // `agentharborfs_NtClose` when the LAST HANDLE pointing at
            // this fd_id closes AND pending_delete is still set.
            //
            // Pre-M3.9 the unlink was issued eagerly here; that
            // worked for the common single-HANDLE case but deviated
            // from NT semantics in cross-HANDLE scenarios (open A,
            // dup to B, set delete via A, close A → file would
            // disappear from the overlay even though B is still
            // holding it open).  The new flow matches strict NT
            // delete-on-close timing.
            cls if cls == file_info_class::FILE_DISPOSITION_INFO => {
                let delete = if !lpFileInformation.is_null() && dwBufferSize >= 1 {
                    unsafe { (*(lpFileInformation as *const u8)) & 0x01 != 0 }
                } else {
                    false
                };
                // A directory the session may not remove refuses the
                // disposition here, as NTFS refuses it at this call
                // (`ERROR_DIR_NOT_EMPTY`; `check_delete_disposition`).
                if delete {
                    match super::hooks::check_delete_disposition(&entry) {
                        super::hooks::DeleteDispositionCheck::Allowed => {}
                        super::hooks::DeleteDispositionCheck::Refused(resp) => {
                            let code = daemon_error_to_win32(&resp);
                            log_hook_str(
                                "SetFileInformationByHandle",
                                Some(&original_path),
                                None,
                                "FileDispositionInfo[refused]",
                                Outcome::Error(code),
                            );
                            set_last_error(code);
                            return 0;
                        }
                        super::hooks::DeleteDispositionCheck::Unreachable => {
                            log_hook_str(
                                "SetFileInformationByHandle",
                                Some(&original_path),
                                None,
                                "FileDispositionInfo[refused]",
                                Outcome::Error(ERROR_GEN_FAILURE),
                            );
                            set_last_error(ERROR_GEN_FAILURE);
                            return 0;
                        }
                    }
                }
                // Mirror the flag into the HANDLE map's per-fd_id
                // FdState so the close-site hook can read it.
                let was_pending = super::handle_map::get().pending_delete(hFile).unwrap_or(false);
                let updated = super::handle_map::get().set_pending_delete(hFile, delete);
                if !updated {
                    log_hook_str(
                        "SetFileInformationByHandle",
                        Some(&original_path),
                        None,
                        if delete { "FileDispositionInfo[mark-vanished]" } else { "FileDispositionInfo[cancel-vanished]" },
                        Outcome::Ok,
                    );
                    return stackable_hooks::call_next!(
                        hFile, FileInformationClass, lpFileInformation, dwBufferSize
                    );
                }
                log_hook_str(
                    "SetFileInformationByHandle",
                    Some(&original_path),
                    None,
                    if delete { "FileDispositionInfo[mark-pending]" } else { "FileDispositionInfo[cancel]" },
                    Outcome::Ok,
                );
                let ok = stackable_hooks::call_next!(
                    hFile, FileInformationClass, lpFileInformation, dwBufferSize
                );
                // Refused by the file system (a read-only file, as on the
                // host): nothing is pending, and the last close must not
                // delete the object.
                if ok == 0 {
                    super::handle_map::get().set_pending_delete(hFile, was_pending);
                } else {
                    super::hooks::share_delete_disposition(
                        "SetFileInformationByHandle",
                        hFile,
                        delete,
                        false,
                    );
                }
                ok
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
            //
            // NOTE: chmod-style requests from MSYS2/cygwin do NOT
            // reach this hook — cygwin's `chmod()` lowers to
            // `NtSetSecurityObject` (DACL edit), which we do not
            // currently hook.  The proxied HANDLE has WRITE_DAC
            // granted at open-time (see `windows_fd_open` in
            // agentharborfs-daemon) so the kernel-direct DACL update
            // succeeds.  This catch-all therefore covers the
            // benign-metadata classes (FileBasicInfo's timestamps,
            // FileAllocationInfo's preallocation, etc.).
            _ => {
                let kind: &'static str = match FileInformationClass {
                    cls if cls == file_info_class::FILE_BASIC_INFO => "passthrough(FileBasicInfo)",
                    cls if cls == file_info_class::FILE_STANDARD_INFO => "passthrough(FileStandardInfo)",
                    cls if cls == file_info_class::FILE_NAME_INFO => "passthrough(FileNameInfo)",
                    _ => "passthrough(other)",
                };
                log_hook_str(
                    "SetFileInformationByHandle",
                    Some(&original_path),
                    None,
                    kind,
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
    ) -> i32 => agentharborfs_GetFileInformationByHandle {
        // A workspace HANDLE another process passed to this one is resolved
        // first, so it reports the object's identity as the owner's does
        // (§ 5.8 "File identity"; `super::passed_handles`).
        let was_daemon_handle = super::handle_map::get().lookup(hFile).is_some()
            || super::hooks::resolve_unknown_handle_via_daemon(hFile);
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
        let ok = stackable_hooks::call_next!(hFile, lpFileInformation);
        // A handle on a link itself names the link's placeholder: report
        // the link (Windows-Sandbox-Transparency M2).
        if ok != 0
            && was_daemon_handle
            && !lpFileInformation.is_null()
            && super::handle_map::get().reparse_tag(hFile) != 0
        {
            // `BY_HANDLE_FILE_INFORMATION` is 52 bytes, attributes first.
            let reply = unsafe { std::slice::from_raw_parts_mut(lpFileInformation as *mut u8, 52) };
            super::links::patch_by_handle_file_information(reply);
        }
        // A workspace object reports its own identity, not its backstore
        // copy's (§ 5.8 "File identity"). The `NtQueryInformationFile` this
        // lowers to is patched too; this covers a kernelbase that answers
        // from another class.
        if ok != 0 && was_daemon_handle && !lpFileInformation.is_null() {
            let file_index = super::handle_map::get().file_index(hFile);
            if file_index != 0 {
                let reply =
                    unsafe { std::slice::from_raw_parts_mut(lpFileInformation as *mut u8, 52) };
                super::file_identity::patch_by_handle_file_information(reply, file_index);
            }
        }
        ok
    }
}

stackable_hooks::hook! {
    unsafe fn GetFileInformationByHandleEx(
        hFile: HANDLE,
        FileInformationClass: u32,
        lpFileInformation: *mut core::ffi::c_void,
        dwBufferSize: u32
    ) -> i32 => agentharborfs_GetFileInformationByHandleEx {
        // A workspace HANDLE another process passed to this one is resolved
        // first when the reply carries something it reports of its object
        // (`super::passed_handles::file_information_ex_reports_object`).
        let was_daemon_handle = super::handle_map::get().lookup(hFile).is_some()
            || (super::passed_handles::file_information_ex_reports_object(FileInformationClass)
                && super::hooks::resolve_unknown_handle_via_daemon(hFile));
        if was_daemon_handle {
            log_hook_str(
                "GetFileInformationByHandleEx",
                None,
                None,
                "passthrough",
                Outcome::Ok,
            );
        }
        let ok = stackable_hooks::call_next!(
            hFile, FileInformationClass, lpFileInformation, dwBufferSize
        );
        if ok != 0 && was_daemon_handle && !lpFileInformation.is_null() {
            let reparse_tag = super::handle_map::get().reparse_tag(hFile);
            if reparse_tag != 0 {
                let reply = unsafe {
                    std::slice::from_raw_parts_mut(lpFileInformation as *mut u8, dwBufferSize as usize)
                };
                super::links::patch_file_information_ex_reply(
                    FileInformationClass,
                    reply,
                    reparse_tag,
                );
            }
            let file_index = super::handle_map::get().file_index(hFile);
            if file_index != 0 {
                let reply = unsafe {
                    std::slice::from_raw_parts_mut(lpFileInformation as *mut u8, dwBufferSize as usize)
                };
                super::file_identity::patch_file_information_ex_reply(
                    FileInformationClass,
                    reply,
                    file_index,
                );
            }
        }
        ok
    }
}

// ─── GetFileTime / SetFileTime ─────────────────────────────────────────────

stackable_hooks::hook! {
    unsafe fn GetFileTime(
        hFile: HANDLE,
        lpCreationTime: *mut core::ffi::c_void,
        lpLastAccessTime: *mut core::ffi::c_void,
        lpLastWriteTime: *mut core::ffi::c_void
    ) -> i32 => agentharborfs_GetFileTime {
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
    ) -> i32 => agentharborfs_SetFileTime {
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

// ─── GetFinalPathNameByHandleW: flag decoding ─────────────────────────────
//
// `dwFlags` is a bitmask that mixes two orthogonal axes:
//   * Volume form  (one of DOS / GUID / NT / NONE)
//   * Name form    (one of NORMALIZED / OPENED)
//
// We decode both axes into small Rust enums so the formatter (and its
// unit tests) can dispatch on them without re-parsing the raw bitmask.

/// Which volume prefix the caller wants in the returned path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VolumeForm {
    /// `VOLUME_NAME_DOS = 0x0` — DOS form (`\\?\C:\path\to\file`).  Default.
    Dos,
    /// `VOLUME_NAME_GUID = 0x1` — volume-GUID form
    /// (`\\?\Volume{guid}\path\to\file`).
    Guid,
    /// `VOLUME_NAME_NT = 0x2` — NT-device form
    /// (`\Device\HarddiskVolumeN\path\to\file`).
    Nt,
    /// `VOLUME_NAME_NONE = 0x4` — no volume prefix (`\path\to\file`).
    None,
}

/// Whether the caller wants the path normalised or the path
/// "as it was opened".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NameForm {
    /// `FILE_NAME_NORMALIZED = 0x0`.  Default.  Canonical absolute form,
    /// resolves `..` / `.` segments.
    Normalized,
    /// `FILE_NAME_OPENED = 0x8`.  The exact path passed at open time
    /// (may contain `..` / `.`).
    Opened,
}

/// Decode the `dwFlags` bitmask into the two orthogonal axes.  The
/// volume-form bits (0x1, 0x2, 0x4) are mutually exclusive per the
/// Win32 contract: if more than one is set we report it but pick the
/// highest-priority one (NONE > NT > GUID > DOS) — Win32 itself
/// returns `ERROR_INVALID_PARAMETER` for ambiguous flag combinations
/// but the only caller in practice is well-behaved.
pub(crate) fn decode_flags(flags: u32) -> (VolumeForm, NameForm) {
    let volume_bits = flags & VOLUME_NAME_MASK;
    let volume = if volume_bits & VOLUME_NAME_NONE != 0 {
        VolumeForm::None
    } else if volume_bits & VOLUME_NAME_NT != 0 {
        VolumeForm::Nt
    } else if volume_bits & VOLUME_NAME_GUID != 0 {
        VolumeForm::Guid
    } else {
        VolumeForm::Dos
    };
    let name = if flags & FILE_NAME_OPENED != 0 {
        NameForm::Opened
    } else {
        NameForm::Normalized
    };
    (volume, name)
}

// ─── GetFinalPathNameByHandleW: path formatting (pure, testable) ──────────

/// Resolved per-drive volume identifiers used for the non-DOS volume
/// forms of `GetFinalPathNameByHandleW`.  Cached in the global
/// `VOLUME_CACHE` (keyed by drive letter) so the kernel calls run at
/// most once per drive per process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VolumeInfo {
    /// Volume GUID form WITHOUT trailing backslash, e.g.
    /// `\\?\Volume{12345678-1234-1234-1234-123456789012}`.
    pub guid_form: String,
    /// NT device path, e.g. `\Device\HarddiskVolume3`.
    pub nt_form: String,
}

/// Splits a Win32 absolute path like `C:\foo\bar` (or `C:/foo/bar`)
/// into `(drive_letter, remainder)` where `remainder` starts with a
/// backslash, e.g. `('C', "\\foo\\bar")`.  Returns `None` if the input
/// is not in drive-letter absolute form.  Slashes in the remainder are
/// normalised to backslashes — Win32 API users mix the two freely but
/// `GetFinalPathNameByHandleW` callers expect the backslash form.
pub(crate) fn split_drive(path: &str) -> Option<(char, String)> {
    // Strip Win32 long-path prefix if present.
    let stripped = path
        .strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix(r"\??\"))
        .unwrap_or(path);
    let bytes = stripped.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let drive = bytes[0] as char;
    if !drive.is_ascii_alphabetic() || bytes[1] != b':' {
        // Not in drive-letter absolute form (e.g. a UNC path).  We
        // don't register UNC paths in HandleMap today so this is a
        // theoretical branch.
        return None;
    }
    let rest = if bytes.len() == 2 {
        // Just `C:` — treat as root.
        String::from("\\")
    } else {
        // `C:\…`  or  `C:/…`  or `C:foo` (relative, but we don't
        // expect relative paths in `original_path`).
        let tail = &stripped[2..];
        tail.replace('/', "\\")
    };
    // Ensure the remainder starts with a backslash for consistent
    // joining downstream.
    let rest = if rest.starts_with('\\') {
        rest
    } else {
        format!("\\{rest}")
    };
    Some((drive, rest))
}

/// Resolve `..` and `.` path components in a backslash-separated
/// path.  The path is expected to start with a `\` (root-relative).
/// Empty components (from double backslashes) are dropped.
pub(crate) fn normalize_path_components(path_after_volume: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for part in path_after_volume.split('\\') {
        match part {
            "" | "." => {
                // empty component (double backslash, leading slash) or `.` — skip
            }
            ".." => {
                // pop, but never go above root
                stack.pop();
            }
            other => {
                stack.push(other);
            }
        }
    }
    let mut out = String::from("\\");
    for (i, part) in stack.iter().enumerate() {
        if i > 0 {
            out.push('\\');
        }
        out.push_str(part);
    }
    out
}

/// Format the workspace-side `original_path` into the form requested
/// by the caller's `dwFlags`.  Pure function — for the GUID and NT
/// volume forms the caller passes in a `VolumeInfo` (in production
/// looked up from `VOLUME_CACHE`; in tests passed in directly).
///
/// Returns `None` if `original_path` can't be split into
/// `(drive_letter, remainder)` (e.g. it's a UNC path, which the shim
/// currently doesn't register in `HandleMap` anyway).
pub(crate) fn format_final_path(
    original_path: &str,
    volume_form: VolumeForm,
    name_form: NameForm,
    volume_info: Option<&VolumeInfo>,
) -> Option<String> {
    let (drive, raw_remainder) = split_drive(original_path)?;
    let remainder = match name_form {
        NameForm::Normalized => normalize_path_components(&raw_remainder),
        NameForm::Opened => raw_remainder.replace('/', "\\"),
    };
    let result = match volume_form {
        VolumeForm::Dos => {
            // `\\?\C:\path` — the Win32 long-path DOS form.
            format!(r"\\?\{}:{}", drive.to_ascii_uppercase(), remainder)
        }
        VolumeForm::None => {
            // No volume prefix at all — strictly the path under the
            // volume root.
            remainder
        }
        VolumeForm::Guid => {
            let info = volume_info?;
            // `info.guid_form` is `\\?\Volume{…}` (no trailing slash).
            format!("{}{}", info.guid_form, remainder)
        }
        VolumeForm::Nt => {
            let info = volume_info?;
            // `info.nt_form` is `\Device\HarddiskVolumeN` (no trailing slash).
            format!("{}{}", info.nt_form, remainder)
        }
    };
    Some(result)
}

// ─── Volume-info cache ────────────────────────────────────────────────────
//
// `GetVolumeNameForVolumeMountPointW` and `QueryDosDeviceW` are kernel
// calls.  Cache the results per drive letter — the workspace drive
// letter doesn't change mid-session so each entry is computed at most
// once per process.

static VOLUME_CACHE: OnceLock<Mutex<HashMap<char, std::sync::Arc<VolumeInfo>>>> = OnceLock::new();

fn volume_cache() -> &'static Mutex<HashMap<char, std::sync::Arc<VolumeInfo>>> {
    VOLUME_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Resolve the GUID and NT-device forms for `drive_letter` by calling
/// `GetVolumeNameForVolumeMountPointW` and `QueryDosDeviceW`.  Returns
/// `None` if either kernel call fails (the caller then short-circuits
/// the hook with `ERROR_GEN_FAILURE` so the caller can decide whether
/// to retry).
///
/// Cached: subsequent calls for the same drive letter return the
/// cached `Arc<VolumeInfo>` without re-issuing the kernel calls.
#[cfg(windows)]
pub(crate) fn lookup_volume_info(drive_letter: char) -> Option<std::sync::Arc<VolumeInfo>> {
    let key = drive_letter.to_ascii_uppercase();
    {
        let guard = volume_cache().lock().expect("VOLUME_CACHE poisoned");
        if let Some(info) = guard.get(&key) {
            return Some(info.clone());
        }
    }
    let info = resolve_volume_info_uncached(key)?;
    let arc = std::sync::Arc::new(info);
    {
        let mut guard = volume_cache().lock().expect("VOLUME_CACHE poisoned");
        guard.entry(key).or_insert_with(|| arc.clone());
    }
    Some(arc)
}

/// Stub for non-Windows targets so the formatter unit tests link.
/// The volume-info cache is only ever queried from the Win32-API hook
/// body which is `#[cfg(windows)]`-gated by the Cargo build matrix.
#[cfg(not(windows))]
#[allow(dead_code)]
pub(crate) fn lookup_volume_info(_drive_letter: char) -> Option<std::sync::Arc<VolumeInfo>> {
    None
}

/// The volume identity the sandbox launcher published for a redirected
/// drive letter, if any.
///
/// # Why this takes priority over the kernel queries below
///
/// A sandbox launch re-points the workspace's whole drive letter, and a
/// redirected letter no longer names a volume root — so
/// `GetVolumeNameForVolumeMountPointW("D:\")` fails *inside* the sandbox,
/// because it resolves through the caller's own device map, which is the
/// very thing that was replaced. Measured: `mountvol D: /L` inside a
/// sandbox reports "Incorrect function." while `mountvol C: /L` on the
/// un-redirected drive returns `\\?\Volume{…}\`.
///
/// The launcher runs before and outside the redirect, resolves the real
/// identity there, and hands it over in
/// [`ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES`]. Using it keeps the
/// non-DOS forms in the same **workspace-side** spelling the DOS form
/// already uses (`\\?\D:\…`, not the branch's backing path), which is the
/// whole point of this hook.
///
/// Read from the environment on the cold path only — `lookup_volume_info`
/// caches the result per drive letter for the life of the process.
///
/// Un-redirected drives are absent from the variable and fall through to
/// the kernel queries, so nothing about `C:` changes.
#[cfg(windows)]
fn published_volume_info(drive_letter: char) -> Option<VolumeInfo> {
    super::parse_redirected_drive_identities()
        .into_iter()
        .find(|identity| identity.drive_letter == drive_letter.to_ascii_uppercase())
        .map(|identity| VolumeInfo {
            guid_form: identity.guid_form,
            nt_form: identity.nt_form,
        })
}

/// Resolve a drive letter's GUID + NT-device forms — from the identity the
/// launcher published for a redirected drive, else by issuing the
/// `GetVolumeNameForVolumeMountPointW` and `QueryDosDeviceW` kernel
/// calls.  Called at most once per drive letter per process (the
/// outer `lookup_volume_info` caches the result).
#[cfg(windows)]
fn resolve_volume_info_uncached(drive_letter: char) -> Option<VolumeInfo> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;

    // The launcher's answer wins for a drive the sandbox redirected: the
    // kernel queries below cannot succeed for such a letter.
    if let Some(published) = published_volume_info(drive_letter) {
        return Some(published);
    }

    // ── GUID form ────────────────────────────────────────────────
    // `GetVolumeNameForVolumeMountPointW` expects the mount point WITH
    // a trailing backslash, e.g. `D:\` (NOT `D:`).
    let mount_point: Vec<u16> = std::ffi::OsStr::new(&format!("{drive_letter}:\\"))
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // The GUID volume name is at most 50 chars but allocate a comfy
    // buffer.  Microsoft's docs cite MAX_PATH (260) as a sane bound.
    let mut guid_buf = vec![0u16; 260];
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(
            mount_point.as_ptr(),
            guid_buf.as_mut_ptr(),
            guid_buf.len() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    // Convert to String, trim the NUL terminator and any trailing
    // backslash (the kernel returns the form `\\?\Volume{…}\` — the
    // trailing backslash IS the volume root in the GUID form, so we
    // strip it so the formatter can re-attach the remainder).
    use std::os::windows::ffi::OsStringExt;
    let nul = guid_buf.iter().position(|&c| c == 0).unwrap_or(guid_buf.len());
    let guid_form_raw =
        std::ffi::OsString::from_wide(&guid_buf[..nul]).to_string_lossy().into_owned();
    let guid_form = guid_form_raw.trim_end_matches('\\').to_string();

    // ── NT-device form ───────────────────────────────────────────
    // The drive's target as this process's live device map names it (the
    // drive is not redirected, else the launcher's identity above answered).
    let nt_form = super::live_query_dos_device(&format!("{drive_letter}:"))?;

    Some(VolumeInfo { guid_form, nt_form })
}

/// Compute the required wchar count (path length INCLUDING the
/// terminating NUL) for the given output string.  The Win32 contract
/// has `GetFinalPathNameByHandleW` return this value when the caller's
/// buffer is too small — see the comment block above the hook body.
#[allow(dead_code)] // referenced by unit tests; the hook uses it inline
pub(crate) fn compute_required_buffer_size_in_wchars(out: &str) -> u32 {
    // `OsStr::encode_wide` doesn't add a NUL; we add 1 for the NUL.
    let utf16_len: usize = std::ffi::OsStr::new(out).encode_wide().count();
    (utf16_len + 1) as u32
}

// ─── GetFinalPathNameByHandleW ────────────────────────────────────────────
//
// This hook is the critical one for path-hiding.  Without it, callers
// can use:
//   1. CreateFileW(workspace_path) → daemon-proxied HANDLE
//   2. GetFinalPathNameByHandleW(HANDLE) → returns daemon's backing-
//      store path (e.g. `C:\Users\…\AgentHarborFS\branch\upper\...`)
//   3. Re-CreateFileW(backing_store_path) → bypasses the shim entirely
//      because the path isn't under the workspace root.
//
// By rewriting the answer to the **original** interpose-side path,
// step 3 above re-routes through the shim and stays mediated.
//
// Flags (`dwFlags`):
//   - `FILE_NAME_NORMALIZED` (0) — normalised relative paths (resolves
//     `..` / `.`).
//   - `FILE_NAME_OPENED` (8)     — exactly as opened (no normalisation).
//   - `VOLUME_NAME_DOS` (0)      — `\\?\C:\foo` form (default).
//   - `VOLUME_NAME_GUID` (1)     — `\\?\Volume{guid}\foo`.
//   - `VOLUME_NAME_NT` (2)       — `\Device\HarddiskVolume1\foo`.
//   - `VOLUME_NAME_NONE` (4)     — `\foo` (no volume prefix).
//
// All eight combinations are supported (M3.8, 2026-05-27).  The
// returned path is ALWAYS workspace-side — we never expose the daemon's
// backing-store path through any of the volume forms.
//
// Buffer-size contract (from learn.microsoft.com on
// `GetFinalPathNameByHandleW`):
//   - On success: return value = chars WRITTEN excluding the NUL.
//     Buffer contains the path + NUL terminator.
//   - On buffer-too-small: return value = chars REQUIRED including
//     the NUL.  Caller can then realloc + retry.  We also
//     SetLastError(ERROR_INSUFFICIENT_BUFFER) for parity with the
//     real API's documented behaviour.
//   - On failure: return 0; SetLastError(…).

stackable_hooks::hook! {
    unsafe fn GetFinalPathNameByHandleW(
        hFile: HANDLE,
        lpszFilePath: *mut u16,
        cchFilePath: u32,
        dwFlags: u32
    ) -> u32 => agentharborfs_GetFinalPathNameByHandleW {
        let entry = match super::handle_map::get().lookup(hFile) {
            Some(e) => e,
            None => return stackable_hooks::call_next!(
                hFile, lpszFilePath, cchFilePath, dwFlags
            ),
        };
        let original_path = entry.original_path.to_string_lossy().into_owned();
        let (volume_form, name_form) = decode_flags(dwFlags);

        // Look up the per-drive volume info if we need it (only for
        // the GUID and NT forms).  Failures here propagate as
        // ERROR_GEN_FAILURE → 0-return; the caller's
        // VOLUME_NAME_DOS-fallback path remains a separate retry.
        let volume_info = match volume_form {
            VolumeForm::Guid | VolumeForm::Nt => {
                let drive = match split_drive(&original_path) {
                    Some((c, _)) => c,
                    None => {
                        log_hook_str(
                            "GetFinalPathNameByHandleW",
                            Some(&original_path),
                            None,
                            "FdGetFinalPath[split_drive_failed]",
                            Outcome::Error(ERROR_GEN_FAILURE),
                        );
                        set_last_error(ERROR_GEN_FAILURE);
                        return 0;
                    }
                };
                match lookup_volume_info(drive) {
                    Some(info) => Some(info),
                    None => {
                        log_hook_str(
                            "GetFinalPathNameByHandleW",
                            Some(&original_path),
                            None,
                            "FdGetFinalPath[volume_lookup_failed]",
                            Outcome::Error(ERROR_GEN_FAILURE),
                        );
                        set_last_error(ERROR_GEN_FAILURE);
                        return 0;
                    }
                }
            }
            VolumeForm::Dos | VolumeForm::None => None,
        };

        let formatted = match format_final_path(
            &original_path,
            volume_form,
            name_form,
            volume_info.as_deref(),
        ) {
            Some(s) => s,
            None => {
                log_hook_str(
                    "GetFinalPathNameByHandleW",
                    Some(&original_path),
                    None,
                    "FdGetFinalPath[format_failed]",
                    Outcome::Error(ERROR_GEN_FAILURE),
                );
                set_last_error(ERROR_GEN_FAILURE);
                return 0;
            }
        };

        // Encode the result to UTF-16; do NOT add a trailing NUL
        // ourselves — Windows expects the count to exclude the NUL on
        // the "success" return path and include it on the "buffer
        // too small" return path (we add it inline below).
        let wide: Vec<u16> = std::ffi::OsStr::new(&formatted).encode_wide().collect();
        let needed_chars = wide.len();
        let needed_with_nul = needed_chars + 1;

        log_hook_str(
            "GetFinalPathNameByHandleW",
            Some(&original_path),
            Some(&formatted),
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
        // Match the C struct's actual `FileName` field offset. Rust's
        // `size_of::<FILE_RENAME_INFO_HEADER>()` includes trailing alignment
        // padding on x64, but the counted UTF-16 name starts at byte 20.
        const FIELD_OFFSET_FILENAME: usize = 20;
        let header_size = FIELD_OFFSET_FILENAME;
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

    // ── GetFinalPathNameByHandleW flag-decoding tests (M3.8) ──────

    #[test]
    fn decode_flags_volume_form_dos() {
        // 0x0 (the literal default) → DOS.
        let (volume, _name) = decode_flags(0);
        assert_eq!(volume, VolumeForm::Dos);
    }

    #[test]
    fn decode_flags_volume_form_guid() {
        let (volume, _name) = decode_flags(VOLUME_NAME_GUID);
        assert_eq!(volume, VolumeForm::Guid);
    }

    #[test]
    fn decode_flags_volume_form_nt() {
        let (volume, _name) = decode_flags(VOLUME_NAME_NT);
        assert_eq!(volume, VolumeForm::Nt);
    }

    #[test]
    fn decode_flags_volume_form_none() {
        let (volume, _name) = decode_flags(VOLUME_NAME_NONE);
        assert_eq!(volume, VolumeForm::None);
    }

    #[test]
    fn decode_flags_name_form_normalized() {
        let (_volume, name) = decode_flags(0);
        assert_eq!(name, NameForm::Normalized);
    }

    #[test]
    fn decode_flags_name_form_opened() {
        let (_volume, name) = decode_flags(FILE_NAME_OPENED);
        assert_eq!(name, NameForm::Opened);
    }

    #[test]
    fn decode_flags_combined_guid_opened() {
        // VOLUME_NAME_GUID | FILE_NAME_OPENED — exercise the
        // bitmask-decoding path with both axes set simultaneously.
        let (volume, name) = decode_flags(VOLUME_NAME_GUID | FILE_NAME_OPENED);
        assert_eq!(volume, VolumeForm::Guid);
        assert_eq!(name, NameForm::Opened);
    }

    #[test]
    fn decode_flags_combined_nt_opened() {
        let (volume, name) = decode_flags(VOLUME_NAME_NT | FILE_NAME_OPENED);
        assert_eq!(volume, VolumeForm::Nt);
        assert_eq!(name, NameForm::Opened);
    }

    /// **Regression gate for `GetFinalPathNameByHandleW`'s non-DOS forms
    /// inside a sandbox.**
    ///
    /// A sandbox launch re-points the workspace's whole drive letter, after
    /// which `GetVolumeNameForVolumeMountPointW("<drive>:\")` fails in every
    /// process bound to that map — measured as `mountvol D: /L` reporting
    /// "Incorrect function." inside a sandbox. `resolve_volume_info_uncached`
    /// then returned `None` and the hook failed `VOLUME_NAME_GUID` /
    /// `VOLUME_NAME_NT` with `ERROR_GEN_FAILURE` (31), which is exactly what
    /// `e2e_windows_sandbox_interpose_get_final_path_honors_all_flag_variants`
    /// reported (`RESOLVED_GUID_NORMALIZED_ERR=probe-size GLE=31`). The
    /// launcher publishes the pre-redirect identity instead; this pins that
    /// the shim prefers it.
    #[cfg(windows)]
    #[test]
    fn published_volume_identity_wins_for_a_redirected_drive() {
        // A letter that no real volume is expected to occupy, so the kernel
        // fallback cannot accidentally satisfy the assertion.
        const LETTER: char = 'Q';
        let published = ah_win_device_map::format_drive_volume_identities(&[
            ah_win_device_map::DriveVolumeIdentity {
                drive_letter: LETTER,
                guid_form: r"\\?\Volume{deadbeef-0000-0000-0000-000000000001}".to_string(),
                nt_form: r"\Device\HarddiskVolume42".to_string(),
            },
        ]);
        let prior = std::env::var_os(ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES);
        // SAFETY: process-wide env mutation, restored below; the value is
        // only read on this crate's cold volume-resolution path.
        unsafe {
            std::env::set_var(ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES, &published);
        }
        let resolved = resolve_volume_info_uncached(LETTER);
        unsafe {
            match prior {
                Some(v) => std::env::set_var(ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES, v),
                None => std::env::remove_var(ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES),
            }
        }

        let resolved = resolved.expect(
            "a published identity must satisfy the lookup even though the \
             kernel queries cannot: a redirected drive letter no longer names \
             a volume root, so GetVolumeNameForVolumeMountPointW fails and the \
             hook would answer ERROR_GEN_FAILURE",
        );
        assert_eq!(
            resolved.guid_form,
            r"\\?\Volume{deadbeef-0000-0000-0000-000000000001}"
        );
        assert_eq!(resolved.nt_form, r"\Device\HarddiskVolume42");
    }

    /// The complement: a drive the launcher did NOT publish must still go
    /// to the kernel, so nothing changes for `C:` and friends.
    #[cfg(windows)]
    #[test]
    fn an_unpublished_drive_is_not_served_from_the_environment() {
        let prior = std::env::var_os(ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES);
        // SAFETY: as above.
        unsafe {
            std::env::set_var(
                ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES,
                r"Q:=\\?\Volume{1}|\Device\HarddiskVolume42",
            );
        }
        let published_for_other = published_volume_info('Z');
        unsafe {
            match prior {
                Some(v) => std::env::set_var(ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES, v),
                None => std::env::remove_var(ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES),
            }
        }
        assert!(
            published_for_other.is_none(),
            "only the drives the launcher redirected may be answered from the \
             environment; every other letter must keep using the kernel query"
        );
    }

    #[test]
    fn decode_flags_combined_none_normalized() {
        let (volume, name) = decode_flags(VOLUME_NAME_NONE);
        assert_eq!(volume, VolumeForm::None);
        assert_eq!(name, NameForm::Normalized);
    }

    // ── split_drive / normalize_path_components ───────────────────

    #[test]
    fn split_drive_recognises_drive_letter_path() {
        let (drive, rest) = split_drive(r"C:\foo\bar").unwrap();
        assert_eq!(drive, 'C');
        assert_eq!(rest, r"\foo\bar");
    }

    #[test]
    fn split_drive_strips_long_path_prefix() {
        let (drive, rest) = split_drive(r"\\?\D:\workspace\file.txt").unwrap();
        assert_eq!(drive, 'D');
        assert_eq!(rest, r"\workspace\file.txt");
    }

    #[test]
    fn split_drive_normalises_forward_slashes() {
        let (drive, rest) = split_drive("D:/workspace/file.txt").unwrap();
        assert_eq!(drive, 'D');
        assert_eq!(rest, r"\workspace\file.txt");
    }

    #[test]
    fn split_drive_returns_none_for_non_drive_path() {
        assert!(split_drive(r"\\server\share\foo").is_none());
    }

    #[test]
    fn normalize_path_components_resolves_dotdot() {
        assert_eq!(normalize_path_components(r"\foo\..\bar"), r"\bar");
        assert_eq!(normalize_path_components(r"\foo\bar\..\baz"), r"\foo\baz");
        // `..` at root stays at root.
        assert_eq!(normalize_path_components(r"\..\foo"), r"\foo");
    }

    #[test]
    fn normalize_path_components_resolves_dot() {
        assert_eq!(normalize_path_components(r"\foo\.\bar"), r"\foo\bar");
    }

    #[test]
    fn normalize_path_components_drops_empty_components() {
        assert_eq!(normalize_path_components(r"\foo\\bar"), r"\foo\bar");
    }

    // ── format_final_path: each volume/name combination ──────────

    fn fake_volume_info() -> VolumeInfo {
        VolumeInfo {
            guid_form: r"\\?\Volume{12345678-1234-1234-1234-123456789012}".to_string(),
            nt_form: r"\Device\HarddiskVolume3".to_string(),
        }
    }

    #[test]
    fn format_path_dos_normalized() {
        // `\\?\D:\bar` — `..` resolves out, drive letter upper-cased,
        // long-path prefix attached.
        let out = format_final_path(
            r"D:\foo\..\bar",
            VolumeForm::Dos,
            NameForm::Normalized,
            None,
        );
        assert_eq!(out, Some(r"\\?\D:\bar".to_string()));
    }

    #[test]
    fn format_path_dos_opened() {
        // Opened-form keeps the `..` component.
        let out = format_final_path(r"D:\foo\..\bar", VolumeForm::Dos, NameForm::Opened, None);
        assert_eq!(out, Some(r"\\?\D:\foo\..\bar".to_string()));
    }

    #[test]
    fn format_path_none_normalized() {
        let out = format_final_path(
            r"D:\foo\..\bar",
            VolumeForm::None,
            NameForm::Normalized,
            None,
        );
        assert_eq!(out, Some(r"\bar".to_string()));
    }

    #[test]
    fn format_path_none_opened() {
        let out = format_final_path(r"D:\foo\..\bar", VolumeForm::None, NameForm::Opened, None);
        assert_eq!(out, Some(r"\foo\..\bar".to_string()));
    }

    #[test]
    fn format_path_guid_normalized_uses_volume_info() {
        let info = fake_volume_info();
        let out = format_final_path(
            r"D:\foo\..\bar",
            VolumeForm::Guid,
            NameForm::Normalized,
            Some(&info),
        );
        assert_eq!(out, Some(format!("{}\\bar", info.guid_form)));
    }

    #[test]
    fn format_path_guid_opened_uses_volume_info() {
        let info = fake_volume_info();
        let out = format_final_path(
            r"D:\foo\..\bar",
            VolumeForm::Guid,
            NameForm::Opened,
            Some(&info),
        );
        assert_eq!(out, Some(format!("{}\\foo\\..\\bar", info.guid_form)));
    }

    #[test]
    fn format_path_nt_normalized_uses_volume_info() {
        let info = fake_volume_info();
        let out = format_final_path(
            r"D:\foo\..\bar",
            VolumeForm::Nt,
            NameForm::Normalized,
            Some(&info),
        );
        assert_eq!(out, Some(format!("{}\\bar", info.nt_form)));
    }

    #[test]
    fn format_path_nt_opened_uses_volume_info() {
        let info = fake_volume_info();
        let out = format_final_path(
            r"D:\foo\..\bar",
            VolumeForm::Nt,
            NameForm::Opened,
            Some(&info),
        );
        assert_eq!(out, Some(format!("{}\\foo\\..\\bar", info.nt_form)));
    }

    #[test]
    fn format_path_guid_returns_none_without_volume_info() {
        let out = format_final_path(r"D:\foo\bar", VolumeForm::Guid, NameForm::Normalized, None);
        assert!(out.is_none(), "GUID form requires VolumeInfo");
    }

    #[test]
    fn format_path_nt_returns_none_without_volume_info() {
        let out = format_final_path(r"D:\foo\bar", VolumeForm::Nt, NameForm::Normalized, None);
        assert!(out.is_none(), "NT form requires VolumeInfo");
    }

    #[test]
    fn format_path_normalises_forward_slashes_in_opened_form() {
        // The shim may receive paths with forward slashes (MSYS callers).
        // Opened-form must still produce backslash output.
        let out = format_final_path("D:/foo/bar", VolumeForm::Dos, NameForm::Opened, None);
        assert_eq!(out, Some(r"\\?\D:\foo\bar".to_string()));
    }

    // ── compute_required_buffer_size_in_wchars ───────────────────

    #[test]
    fn compute_required_buffer_size_in_wchars_counts_terminator() {
        // 4 wide chars + 1 NUL = 5.
        assert_eq!(compute_required_buffer_size_in_wchars("ABCD"), 5);
        // 0 chars + 1 NUL = 1.
        assert_eq!(compute_required_buffer_size_in_wchars(""), 1);
    }

    #[test]
    fn compute_required_buffer_size_in_wchars_for_typical_path() {
        let path = r"\\?\D:\workspace\sub\file.txt";
        let len = path.chars().count() as u32; // ASCII so chars == utf16 units
        assert_eq!(
            compute_required_buffer_size_in_wchars(path),
            len + 1,
            "size should include the NUL terminator"
        );
    }
}
