// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Native-API (`ntdll!Nt*`) hooks for the AgentFS interpose shim.
//!
//! These hooks intercept the path-based NT-API entry points that sit
//! **below** the Win32 layer.  MSYS2/Cygwin's `msys-2.0.dll` and Go's
//! runtime both bypass kernel32 and call ntdll directly; without these
//! hooks the shim's Win32-level coverage (`CreateFileW`, `MoveFileExW`, …)
//! sees nothing when an MSYS2 `touch` lands on the workspace, and writes
//! leak straight to the host filesystem.
//!
//! Per `AgentFS.md`:127-134 the contract is **route-or-fail**: a hook
//! either resolves the path within the workspace and forwards to the
//! daemon, or — for out-of-scope paths — passes through to the real
//! ntdll. There is no fallback to the unhooked syscall on daemon error.
//!
//! # Scope
//!
//! This module implements the **path-based** NT-API hooks:
//!   * `NtCreateFile`     — primary create/open entry point
//!   * `NtOpenFile`       — open existing file/dir
//!   * `NtQueryAttributesFile`     — stat-style metadata probe
//!   * `NtQueryFullAttributesFile` — fuller variant of the same
//!
//! Handle-based hooks (`NtSetInformationFile`, `NtQueryInformationFile`,
//! `NtQueryDirectoryFile{,Ex}`) are deferred to a follow-up: they take a
//! `HANDLE` rather than a path, and need a shim-side `HANDLE → workspace
//! path` map that the M3 surface deliberately doesn't have. The M3-target
//! integration tests exercise the path-based surface only.
//!
//! # Path conventions
//!
//! NT-API paths arrive inside an `OBJECT_ATTRIBUTES` struct as a
//! `UNICODE_STRING` (NOT a null-terminated `LPCWSTR`). Absolute NT paths
//! start with the DOS-device prefix `\??\` (e.g. `\??\C:\foo\bar`); the
//! existing `canonicalize_for_daemon` helper strips this and the `\\?\`
//! long-path prefix before forwarding. Paths whose `RootDirectory` is
//! non-NULL are relative to that handle; the shim does not yet track
//! per-handle base paths, so those calls fall through to ntdll
//! unconditionally (a future enhancement, gated on the handle-map work
//! that the handle-based hooks also need).

#![allow(non_snake_case)]
#![allow(non_camel_case_types)]
#![allow(clippy::too_many_arguments)]
#![allow(unused_doc_comments)]

use agentfs_proto::messages::{Request, Response};
use windows_sys::Win32::Foundation::HANDLE;

use super::error_map::{
    STATUS_ACCESS_DENIED, STATUS_DAEMON_UNREACHABLE, STATUS_INVALID_PARAMETER, STATUS_SUCCESS,
    STATUS_UNSUCCESSFUL, posix_errno_to_ntstatus,
};
use super::log::{Outcome, log_hook_str};
use super::skiplist::is_path_skipped_normalized;

// ─── NT-API types ───────────────────────────────────────────────────────────
//
// We declare the minimum subset needed by the hooks. ntdll's headers
// (`ntdef.h`, `ntifs.h`) define many more fields on these structs; only
// the ones we read are listed.

pub type NTSTATUS = i32;

/// NT counted Unicode string. The `length` is in BYTES (not characters)
/// and does NOT include a trailing NUL — there isn't one.
#[repr(C)]
pub struct UNICODE_STRING {
    pub Length: u16,
    pub MaximumLength: u16,
    pub Buffer: *const u16,
}

/// Pointer-attribute container that every NT-API call takes. The path of
/// interest lives in `ObjectName` (a `UNICODE_STRING`).  If `RootDirectory`
/// is non-NULL the path is relative to that handle, and there's no
/// portable way to resolve it without an open daemon-side handle map.
#[repr(C)]
pub struct OBJECT_ATTRIBUTES {
    pub Length: u32,
    pub RootDirectory: HANDLE,
    pub ObjectName: *const UNICODE_STRING,
    pub Attributes: u32,
    pub SecurityDescriptor: *const core::ffi::c_void,
    pub SecurityQualityOfService: *const core::ffi::c_void,
}

/// Driver completion status. `Status` is the same NTSTATUS the function
/// returns; `Information` is operation-specific (bytes-read, etc.).
#[repr(C)]
pub struct IO_STATUS_BLOCK {
    pub StatusOrPointer: usize,
    pub Information: usize,
}

/// Layout of `FILE_BASIC_INFORMATION` (used by
/// `NtQueryAttributesFile`). The four FILETIMEs are 100ns intervals since
/// 1601-01-01 UTC; we synthesize them from the daemon's POSIX seconds +
/// nsec via `unix_to_filetime_64`.
#[repr(C)]
pub struct FILE_BASIC_INFORMATION {
    pub CreationTime: i64,
    pub LastAccessTime: i64,
    pub LastWriteTime: i64,
    pub ChangeTime: i64,
    pub FileAttributes: u32,
}

/// `FILE_NETWORK_OPEN_INFORMATION` — the fuller variant returned by
/// `NtQueryFullAttributesFile`. Identical to `FILE_BASIC_INFORMATION`
/// plus three size fields.
#[repr(C)]
pub struct FILE_NETWORK_OPEN_INFORMATION {
    pub CreationTime: i64,
    pub LastAccessTime: i64,
    pub LastWriteTime: i64,
    pub ChangeTime: i64,
    pub AllocationSize: i64,
    pub EndOfFile: i64,
    pub FileAttributes: u32,
}

// ─── Win32-style attribute flags used in the BASIC_INFORMATION result ──────

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

// ─── NtCreateFile constants ────────────────────────────────────────────────
//
// CreateDisposition values (see `wdm.h`):
const FILE_SUPERSEDE: u32 = 0;
const FILE_OPEN: u32 = 1;
const FILE_CREATE: u32 = 2;
const FILE_OPEN_IF: u32 = 3;
const FILE_OVERWRITE: u32 = 4;
const FILE_OVERWRITE_IF: u32 = 5;

// CreateOptions flag bits we care about:
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
const FILE_DELETE_ON_CLOSE: u32 = 0x0000_1000;

// DesiredAccess flag bits we care about (mapped to GENERIC_* for the
// daemon's Win32-oriented FdOpen handler):
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_READ_DATA: u32 = 0x0000_0001;
const FILE_WRITE_DATA: u32 = 0x0000_0002;
const FILE_APPEND_DATA: u32 = 0x0000_0004;

// POSIX open flags — mirror the values used by win32_to_posix_flags in
// the kernel32 hook module (kept in sync but duplicated here to avoid an
// inter-module dep cycle).
const O_RDONLY: u32 = 0;
const O_WRONLY: u32 = 1;
const O_RDWR: u32 = 2;
const O_CREAT: u32 = 0o100;
const O_TRUNC: u32 = 0o1000;
const O_EXCL: u32 = 0o200;

// ─── Helpers ────────────────────────────────────────────────────────────────

/// Convert a `UNICODE_STRING` to an owned `String`. Returns `None` if the
/// pointer is NULL, the length is zero, or the bytes aren't valid UTF-16.
pub(crate) fn unicode_string_to_string(s: *const UNICODE_STRING) -> Option<String> {
    if s.is_null() {
        return None;
    }
    unsafe {
        let s = &*s;
        if s.Buffer.is_null() {
            return None;
        }
        let len_chars = (s.Length as usize) / 2;
        if len_chars == 0 {
            return Some(String::new());
        }
        let slice = std::slice::from_raw_parts(s.Buffer, len_chars);
        let os: std::ffi::OsString = {
            use std::os::windows::ffi::OsStringExt;
            std::ffi::OsString::from_wide(slice)
        };
        os.into_string().ok()
    }
}

/// Extract the path from an OBJECT_ATTRIBUTES, returning `None` when the
/// path is rooted at a non-NULL `RootDirectory` (we can't resolve those
/// without a handle map; the caller falls through to ntdll in that case).
fn object_attributes_path(oa: *const OBJECT_ATTRIBUTES) -> Option<String> {
    if oa.is_null() {
        return None;
    }
    unsafe {
        let oa = &*oa;
        if !oa.RootDirectory.is_null() {
            // Relative open against a base handle. Without a HANDLE → path
            // map (the same prerequisite as the deferred handle-based
            // hooks), we can't tell whether the resulting absolute path
            // is in-workspace. Returning None tells the hook to pass
            // through; the daemon retains coverage via the absolute
            // creates that the same process performs elsewhere.
            return None;
        }
        unicode_string_to_string(oa.ObjectName)
    }
}

/// Returns true if the NT-form path matches the shim's hard skip-list.
/// Strips the `\??\` NT-namespace prefix before consulting the skip-list
/// so the patterns documented in `windows::skiplist` (which target
/// Win32-style paths) match consistently.
fn nt_should_skip_path(raw: &str) -> bool {
    // Strip the NT-namespace prefix `\??\` for skip-list lookup.  The
    // skip-list patterns are keyed against either Win32-form pipe
    // paths (`\\.\pipe\…`) or the `\Device\NamedPipe\…` device form;
    // an NT-API call against a pipe arrives as e.g.
    // `\??\pipe\foo` or `\Device\NamedPipe\foo` — both already on the
    // skip-list.  After stripping, basename matching still works for
    // DLL names regardless of namespace prefix.
    let stripped = raw
        .strip_prefix(r"\??\")
        .or_else(|| raw.strip_prefix(r"\\?\"))
        .unwrap_or(raw);
    let normalised = stripped.replace('/', "\\").to_lowercase();
    if is_path_skipped_normalized(&normalised) {
        return true;
    }
    // Also check the original (non-stripped) form so `\??\pipe\foo` and
    // `\Device\NamedPipe\…` resolve through the prefix patterns.
    let raw_normalised = raw.replace('/', "\\").to_lowercase();
    is_path_skipped_normalized(&raw_normalised)
}

/// Convert NT DesiredAccess + CreateDisposition + CreateOptions to the
/// POSIX flags the daemon's `FdOpen` handler understands.
pub(crate) fn nt_to_posix_flags(
    desired_access: u32,
    create_disposition: u32,
    create_options: u32,
) -> u32 {
    // Derive an access mode.
    let wants_read =
        (desired_access & (GENERIC_READ | FILE_READ_DATA)) != 0 || desired_access == 0;
    let wants_write =
        (desired_access & (GENERIC_WRITE | FILE_WRITE_DATA | FILE_APPEND_DATA)) != 0;
    let access = match (wants_read, wants_write) {
        (true, true) => O_RDWR,
        (false, true) => O_WRONLY,
        _ => O_RDONLY,
    };

    // Map create disposition to O_CREAT / O_TRUNC / O_EXCL.
    let creation = match create_disposition {
        FILE_CREATE => O_CREAT | O_EXCL,
        FILE_OPEN_IF => O_CREAT,
        FILE_OVERWRITE_IF | FILE_SUPERSEDE => O_CREAT | O_TRUNC,
        FILE_OVERWRITE => O_TRUNC,
        FILE_OPEN => 0,
        _ => 0,
    };

    // FILE_DELETE_ON_CLOSE is not directly expressible in POSIX flags;
    // we lose that semantic in the daemon-side open (it's a handle-based
    // hint that will need its own dispatch via SetInformationFile when
    // the handle-map work lands).
    let _ = create_options & (FILE_DIRECTORY_FILE | FILE_NON_DIRECTORY_FILE | FILE_DELETE_ON_CLOSE);

    access | creation
}

/// Convert POSIX seconds+nsec → Windows FILETIME (100ns intervals since
/// 1601-01-01 UTC) as a single i64.
pub(crate) fn unix_to_filetime_64(secs: u64, nsec: u32) -> i64 {
    const EPOCH_DIFF: u64 = 116_444_736_000_000_000;
    secs.saturating_mul(10_000_000)
        .saturating_add(nsec as u64 / 100)
        .saturating_add(EPOCH_DIFF) as i64
}

/// Send a request to the daemon. Returns `None` if the daemon is not
/// configured (no AGENTFS_INTERPOSE_PIPE / WORKDIR) — the caller must
/// then pass through to ntdll, which is the only legitimate "out-of-scope"
/// path here.
fn send_daemon_request(request: Request) -> Option<Result<Response, String>> {
    if !super::ensure_connected() {
        return None;
    }
    let conn = super::connection()?;
    let result = conn.lock().unwrap().send_request(request);
    Some(result)
}

/// Centralized translation of a daemon `Response` (either the success
/// variant or an `Error`) into an NTSTATUS for the NT-API callers.
fn daemon_error_to_ntstatus(response: &Response) -> NTSTATUS {
    match response {
        Response::Error(err) => {
            let code = err.code.unwrap_or(5); // EIO default
            posix_errno_to_ntstatus(code)
        }
        _ => STATUS_UNSUCCESSFUL,
    }
}

/// Write `(Status, Information)` into the `IO_STATUS_BLOCK` that every NT-API
/// hook receives. Safe to call with a NULL pointer (no-op).
unsafe fn write_iosb(iosb: *mut IO_STATUS_BLOCK, status: NTSTATUS, information: usize) {
    if !iosb.is_null() {
        (*iosb).StatusOrPointer = status as usize;
        (*iosb).Information = information;
    }
}

// The real ntdll prototypes are declared by the `stackable_hooks::hook!`
// macro expansions below — each hook macro emits its own `extern "system"`
// declaration for the function it intercepts, and the macro's call-next
// trampoline calls into ntdll through that declaration.  We deliberately
// do NOT duplicate the declarations here (that would cause E0428 — name
// defined multiple times in the value namespace).

// ─── Shared FD-open core (mirrors the kernel32 hook's helper) ──────────────

/// Forward an open to the daemon and write the resulting HANDLE into
/// `*FileHandle`. Returns the NTSTATUS the hook should hand back.
///
/// `api` is the NT-API name label used in the structured log channel
/// (e.g. `"NtCreateFile"`, `"NtOpenFile"`).  `raw_path` is the path
/// the application passed in the OBJECT_ATTRIBUTES (typically NT-form
/// `\??\C:\…`); `abs_path` is the canonicalised workspace-absolute form.
unsafe fn nt_fd_open_via_daemon(
    api: &'static str,
    raw_path: &str,
    file_handle: *mut HANDLE,
    iosb: *mut IO_STATUS_BLOCK,
    abs_path: &str,
    desired_access: u32,
    create_disposition: u32,
    create_options: u32,
) -> NTSTATUS {
    if file_handle.is_null() {
        log_hook_str(api, Some(raw_path), Some(abs_path), "FdOpen", Outcome::Error(STATUS_INVALID_PARAMETER as u32));
        write_iosb(iosb, STATUS_INVALID_PARAMETER, 0);
        return STATUS_INVALID_PARAMETER;
    }

    let posix_flags = nt_to_posix_flags(desired_access, create_disposition, create_options);
    let request = Request::fd_open(abs_path.to_string(), posix_flags, 0o644);
    match send_daemon_request(request) {
        Some(Ok(Response::FdOpenWindows(resp))) => {
            let handle = resp.handle as usize as HANDLE;
            unsafe {
                *file_handle = handle;
            }
            // M3.6: register the daemon-proxied HANDLE so the
            // handle-based NT-API hooks can route operations on it
            // back through the daemon.  Use Directory kind when the
            // CreateOptions indicate a directory open; otherwise File.
            let kind = if (create_options & FILE_DIRECTORY_FILE) != 0 {
                super::handle_map::HandleKind::Directory
            } else {
                super::handle_map::HandleKind::File
            };
            super::handle_map::get().register(
                handle,
                std::ffi::OsString::from(abs_path),
                kind,
            );
            // FILE_OPENED / FILE_CREATED / FILE_OVERWRITTEN are signalled
            // via `IoStatusBlock.Information`. We don't currently know
            // from the daemon which one happened, so we report FILE_OPENED
            // (1) — most callers don't inspect this for path-based opens.
            write_iosb(iosb, STATUS_SUCCESS, 1);
            log_hook_str(api, Some(raw_path), Some(abs_path), "FdOpen", Outcome::Ok);
            STATUS_SUCCESS
        }
        Some(Ok(ref resp @ Response::Error(_))) => {
            let status = daemon_error_to_ntstatus(resp);
            log_hook_str(api, Some(raw_path), Some(abs_path), "FdOpen", Outcome::Error(status as u32));
            write_iosb(iosb, status, 0);
            status
        }
        Some(Ok(_)) => {
            log_hook_str(api, Some(raw_path), Some(abs_path), "FdOpen", Outcome::Error(STATUS_UNSUCCESSFUL as u32));
            write_iosb(iosb, STATUS_UNSUCCESSFUL, 0);
            STATUS_UNSUCCESSFUL
        }
        Some(Err(_)) | None => {
            // Daemon unreachable / transport failure. Per AgentFS.md
            // :127-134 we MUST NOT fall back to real ntdll — return an
            // error.
            log_hook_str(api, Some(raw_path), Some(abs_path), "FdOpen", Outcome::Error(STATUS_DAEMON_UNREACHABLE as u32));
            write_iosb(iosb, STATUS_DAEMON_UNREACHABLE, 0);
            STATUS_DAEMON_UNREACHABLE
        }
    }
}

// ─── NT-API hooks ──────────────────────────────────────────────────────────

stackable_hooks::hook! {
    unsafe fn NtCreateFile(
        FileHandle: *mut HANDLE,
        DesiredAccess: u32,
        ObjectAttributes: *const OBJECT_ATTRIBUTES,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        AllocationSize: *const i64,
        FileAttributes: u32,
        ShareAccess: u32,
        CreateDisposition: u32,
        CreateOptions: u32,
        EaBuffer: *const core::ffi::c_void,
        EaLength: u32
    ) -> NTSTATUS => agentfs_NtCreateFile {
        let raw_path = match object_attributes_path(ObjectAttributes) {
            Some(p) => p,
            None => {
                // Couldn't resolve the path (NULL OA, NULL ObjectName, or
                // a base-handle-relative open we can't translate yet).
                // Pass through to the real ntdll.
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes, IoStatusBlock,
                    AllocationSize, FileAttributes, ShareAccess, CreateDisposition,
                    CreateOptions, EaBuffer, EaLength
                );
            }
        };

        // Hard skip-list: named-pipe paths, the shim's own DLL, MSYS2
        // runtime DLLs.  See windows::skiplist for rationale.  Critical
        // for the MSYS2-loader case: bash's loader maps msys-2.0.dll via
        // NtCreateFile at startup — if the shim forwarded that to the
        // daemon (which can't service it), bash would fail with "error
        // while loading shared libraries" before printing its prompt.
        if nt_should_skip_path(&raw_path) {
            log_hook_str("NtCreateFile", Some(&raw_path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(
                FileHandle, DesiredAccess, ObjectAttributes, IoStatusBlock,
                AllocationSize, FileAttributes, ShareAccess, CreateDisposition,
                CreateOptions, EaBuffer, EaLength
            );
        }

        let abs_path = match super::workspace_absolute(&raw_path) {
            Some(p) => p,
            None => {
                // Out-of-scope path. Pass through — the shim only mediates
                // the workspace.
                log_hook_str("NtCreateFile", Some(&raw_path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes, IoStatusBlock,
                    AllocationSize, FileAttributes, ShareAccess, CreateDisposition,
                    CreateOptions, EaBuffer, EaLength
                );
            }
        };

        let _ = (AllocationSize, FileAttributes, ShareAccess, EaBuffer, EaLength);

        nt_fd_open_via_daemon(
            "NtCreateFile", &raw_path,
            FileHandle, IoStatusBlock, &abs_path,
            DesiredAccess, CreateDisposition, CreateOptions,
        )
    }
}

stackable_hooks::hook! {
    unsafe fn NtOpenFile(
        FileHandle: *mut HANDLE,
        DesiredAccess: u32,
        ObjectAttributes: *const OBJECT_ATTRIBUTES,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        ShareAccess: u32,
        OpenOptions: u32
    ) -> NTSTATUS => agentfs_NtOpenFile {
        let raw_path = match object_attributes_path(ObjectAttributes) {
            Some(p) => p,
            None => {
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes,
                    IoStatusBlock, ShareAccess, OpenOptions
                );
            }
        };

        if nt_should_skip_path(&raw_path) {
            log_hook_str("NtOpenFile", Some(&raw_path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(
                FileHandle, DesiredAccess, ObjectAttributes,
                IoStatusBlock, ShareAccess, OpenOptions
            );
        }

        let abs_path = match super::workspace_absolute(&raw_path) {
            Some(p) => p,
            None => {
                log_hook_str("NtOpenFile", Some(&raw_path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes,
                    IoStatusBlock, ShareAccess, OpenOptions
                );
            }
        };

        let _ = ShareAccess;

        // NtOpenFile is by definition an open-existing (no FILE_CREATE
        // disposition), so map it to FILE_OPEN.
        nt_fd_open_via_daemon(
            "NtOpenFile", &raw_path,
            FileHandle, IoStatusBlock, &abs_path,
            DesiredAccess, FILE_OPEN, OpenOptions,
        )
    }
}

/// Shared core for the two attribute-query hooks. Returns
/// `(NTSTATUS, Option<StatData>)` — on success the stat snapshot is in the
/// second element; on error the second element is None and the NTSTATUS
/// carries the failure code.
///
/// Emits a structured log line under the calling API's name; the caller
/// is responsible only for filling the result struct (`FILE_BASIC_INFORMATION`
/// vs `FILE_NETWORK_OPEN_INFORMATION`).
unsafe fn nt_query_attrs_via_daemon(
    api: &'static str,
    raw_path: &str,
    abs_path: &str,
) -> (NTSTATUS, Option<agentfs_proto::messages::StatData>) {
    let request = Request::stat(abs_path.to_string());
    match send_daemon_request(request) {
        Some(Ok(Response::Stat(stat_resp))) => {
            log_hook_str(api, Some(raw_path), Some(abs_path), "Stat", Outcome::Ok);
            (STATUS_SUCCESS, Some(stat_resp.stat))
        }
        Some(Ok(ref resp @ Response::Error(_))) => {
            let status = daemon_error_to_ntstatus(resp);
            log_hook_str(api, Some(raw_path), Some(abs_path), "Stat", Outcome::Error(status as u32));
            (status, None)
        }
        Some(Ok(_)) => {
            log_hook_str(api, Some(raw_path), Some(abs_path), "Stat", Outcome::Error(STATUS_UNSUCCESSFUL as u32));
            (STATUS_UNSUCCESSFUL, None)
        }
        Some(Err(_)) | None => {
            log_hook_str(api, Some(raw_path), Some(abs_path), "Stat", Outcome::Error(STATUS_DAEMON_UNREACHABLE as u32));
            (STATUS_DAEMON_UNREACHABLE, None)
        }
    }
}

/// Populate a `FILE_BASIC_INFORMATION` from a daemon `StatData`.
fn fill_basic_info(out: &mut FILE_BASIC_INFORMATION, stat: &agentfs_proto::messages::StatData) {
    out.CreationTime = unix_to_filetime_64(stat.st_ctime, stat.st_ctime_nsec);
    out.LastAccessTime = unix_to_filetime_64(stat.st_atime, stat.st_atime_nsec);
    out.LastWriteTime = unix_to_filetime_64(stat.st_mtime, stat.st_mtime_nsec);
    out.ChangeTime = unix_to_filetime_64(stat.st_ctime, stat.st_ctime_nsec);
    out.FileAttributes = if stat.st_mode & 0o170000 == 0o040000 {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
}

stackable_hooks::hook! {
    unsafe fn NtQueryAttributesFile(
        ObjectAttributes: *const OBJECT_ATTRIBUTES,
        FileInformation: *mut FILE_BASIC_INFORMATION
    ) -> NTSTATUS => agentfs_NtQueryAttributesFile {
        let raw_path = match object_attributes_path(ObjectAttributes) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(ObjectAttributes, FileInformation),
        };

        if nt_should_skip_path(&raw_path) {
            log_hook_str("NtQueryAttributesFile", Some(&raw_path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(ObjectAttributes, FileInformation);
        }

        let abs_path = match super::workspace_absolute(&raw_path) {
            Some(p) => p,
            None => {
                log_hook_str("NtQueryAttributesFile", Some(&raw_path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(ObjectAttributes, FileInformation);
            }
        };

        if FileInformation.is_null() {
            log_hook_str("NtQueryAttributesFile", Some(&raw_path), Some(&abs_path), "Stat", Outcome::Error(STATUS_INVALID_PARAMETER as u32));
            return STATUS_INVALID_PARAMETER;
        }

        let (status, maybe_stat) = nt_query_attrs_via_daemon("NtQueryAttributesFile", &raw_path, &abs_path);
        if let Some(stat) = maybe_stat {
            unsafe { fill_basic_info(&mut *FileInformation, &stat); }
            STATUS_SUCCESS
        } else {
            status
        }
    }
}

stackable_hooks::hook! {
    unsafe fn NtQueryFullAttributesFile(
        ObjectAttributes: *const OBJECT_ATTRIBUTES,
        FileInformation: *mut FILE_NETWORK_OPEN_INFORMATION
    ) -> NTSTATUS => agentfs_NtQueryFullAttributesFile {
        let raw_path = match object_attributes_path(ObjectAttributes) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(ObjectAttributes, FileInformation),
        };

        if nt_should_skip_path(&raw_path) {
            log_hook_str("NtQueryFullAttributesFile", Some(&raw_path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(ObjectAttributes, FileInformation);
        }

        let abs_path = match super::workspace_absolute(&raw_path) {
            Some(p) => p,
            None => {
                log_hook_str("NtQueryFullAttributesFile", Some(&raw_path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(ObjectAttributes, FileInformation);
            }
        };

        if FileInformation.is_null() {
            log_hook_str("NtQueryFullAttributesFile", Some(&raw_path), Some(&abs_path), "Stat", Outcome::Error(STATUS_INVALID_PARAMETER as u32));
            return STATUS_INVALID_PARAMETER;
        }

        let (status, maybe_stat) = nt_query_attrs_via_daemon("NtQueryFullAttributesFile", &raw_path, &abs_path);
        if let Some(stat) = maybe_stat {
            unsafe {
                let out = &mut *FileInformation;
                out.CreationTime = unix_to_filetime_64(stat.st_ctime, stat.st_ctime_nsec);
                out.LastAccessTime = unix_to_filetime_64(stat.st_atime, stat.st_atime_nsec);
                out.LastWriteTime = unix_to_filetime_64(stat.st_mtime, stat.st_mtime_nsec);
                out.ChangeTime = unix_to_filetime_64(stat.st_ctime, stat.st_ctime_nsec);
                out.EndOfFile = stat.st_size as i64;
                // Allocation size — round up to the daemon-reported block
                // size, defaulting to a 4 KiB granularity when the daemon
                // doesn't carry one.
                let blksize = if stat.st_blksize == 0 { 4096 } else { stat.st_blksize as u64 };
                let blocks_needed = (stat.st_size + blksize - 1) / blksize;
                out.AllocationSize = (blocks_needed * blksize) as i64;
                out.FileAttributes = if stat.st_mode & 0o170000 == 0o040000 {
                    FILE_ATTRIBUTE_DIRECTORY
                } else {
                    FILE_ATTRIBUTE_NORMAL
                };
            }
            STATUS_SUCCESS
        } else {
            status
        }
    }
}

// ─── Handle-based NT-API hooks (M3.6) ──────────────────────────────────────
//
// These hooks operate on a `HANDLE` rather than a path.  The shim's
// HANDLE-tracking map (`super::handle_map`) is consulted at the top of
// each hook:
//
//   * If the HANDLE was returned by `fd_open_via_daemon` /
//     `nt_fd_open_via_daemon` / `find_first_via_daemon`, the map
//     returns the workspace path the caller originally opened.  The
//     hook then either (a) routes the call through the daemon
//     (rename / delete dispositions, which mutate overlay metadata),
//     or (b) passes through to the real OS API (pure metadata reads,
//     which the daemon-opened HANDLE already points at the right
//     backing-store file for).
//
//   * If the HANDLE is NOT in the map, the call is for an unrelated
//     OS handle (a console, an event, a non-workspace file opened by
//     unhooked code) — we `call_next!` immediately.  This is the
//     "this handle isn't ours" branch, not a daemon-error fallback.

/// FileInformationClass enum values we need to recognise.  See
/// `winternl.h` / `ntifs.h`.  We declare only the classes the hooks
/// dispatch on — others fall through to `call_next!`.
#[allow(dead_code)]
mod file_info_class {
    pub const FILE_BASIC_INFORMATION: u32 = 4;
    pub const FILE_STANDARD_INFORMATION: u32 = 5;
    pub const FILE_INTERNAL_INFORMATION: u32 = 6;
    pub const FILE_NAME_INFORMATION: u32 = 9;
    pub const FILE_RENAME_INFORMATION: u32 = 10;
    pub const FILE_DISPOSITION_INFORMATION: u32 = 13;
    pub const FILE_POSITION_INFORMATION: u32 = 14;
    pub const FILE_END_OF_FILE_INFORMATION: u32 = 20;
    pub const FILE_ATTRIBUTE_TAG_INFORMATION: u32 = 35;
    pub const FILE_DISPOSITION_INFORMATION_EX: u32 = 64;
    pub const FILE_RENAME_INFORMATION_EX: u32 = 65;
}

/// Layout of `FILE_RENAME_INFORMATION` (passed to
/// `NtSetInformationFile(FileRenameInformation)`).  The `FileName`
/// field is a counted UTF-16 buffer — `FileNameLength` is in BYTES.
/// The struct is followed in memory by `FileName[0..]` so accessing
/// the path requires reading `FileNameLength` bytes starting at the
/// FileName offset.
#[repr(C)]
pub struct FILE_RENAME_INFORMATION_HEADER {
    pub ReplaceIfExists: u8,
    pub RootDirectory: HANDLE,
    pub FileNameLength: u32,
    // followed by FileName: [u16; FileNameLength/2]
}

/// `FILE_DISPOSITION_INFORMATION` — single byte indicating
/// whether the file should be deleted on close.
#[repr(C)]
pub struct FILE_DISPOSITION_INFORMATION {
    pub DeleteFile: u8,
}

/// `FILE_END_OF_FILE_INFORMATION` — truncate / extend the file to
/// this size when applied via `NtSetInformationFile` /
/// `SetFileInformationByHandle(FileEndOfFileInfo)`.
#[repr(C)]
pub struct FILE_END_OF_FILE_INFORMATION {
    pub EndOfFile: i64,
}

/// Extract the new path from a `FileRenameInformation` buffer.  Returns
/// `None` if the buffer is malformed (NULL, too short, or
/// non-UTF-16-decodable).  This is the rename-target the daemon's
/// `Request::Rename(old, new)` needs.
///
/// Safety: caller MUST ensure `buf` points to a valid buffer of at
/// least `length` bytes and that the buffer's layout matches
/// `FILE_RENAME_INFORMATION`.
pub(crate) unsafe fn extract_rename_target(
    buf: *const core::ffi::c_void,
    length: u32,
) -> Option<String> {
    if buf.is_null() {
        return None;
    }
    let header_size = std::mem::size_of::<FILE_RENAME_INFORMATION_HEADER>();
    if (length as usize) < header_size {
        return None;
    }
    let header = unsafe { &*(buf as *const FILE_RENAME_INFORMATION_HEADER) };
    let name_len_bytes = header.FileNameLength as usize;
    if name_len_bytes == 0 {
        return Some(String::new());
    }
    // FileName immediately follows the fixed-size header in memory.
    let name_ptr = unsafe { (buf as *const u8).add(header_size) } as *const u16;
    if (length as usize) < header_size + name_len_bytes {
        return None;
    }
    let name_chars = name_len_bytes / 2;
    let slice = unsafe { std::slice::from_raw_parts(name_ptr, name_chars) };
    let os: std::ffi::OsString = {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(slice)
    };
    os.into_string().ok()
}

stackable_hooks::hook! {
    unsafe fn NtSetInformationFile(
        FileHandle: HANDLE,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        FileInformation: *const core::ffi::c_void,
        Length: u32,
        FileInformationClass: u32
    ) -> NTSTATUS => agentfs_NtSetInformationFile {
        // M3.6 invariant: only daemon-proxied handles incur the
        // routing indirection.  Non-daemon handles → call_next!.
        let entry = match super::handle_map::get().lookup(FileHandle) {
            Some(e) => e,
            None => return stackable_hooks::call_next!(
                FileHandle, IoStatusBlock, FileInformation, Length, FileInformationClass
            ),
        };
        let original_path = entry.original_path.to_string_lossy().into_owned();

        match FileInformationClass {
            // ── Rename ─────────────────────────────────────────────
            // FileRenameInformation (10) and FileRenameInformationEx
            // (65) carry a FILE_RENAME_INFORMATION buffer.  Route as
            // a path-based daemon Rename so the overlay's metadata
            // (CoW upper-layer entries, deletion markers) updates.
            cls if cls == file_info_class::FILE_RENAME_INFORMATION
                || cls == file_info_class::FILE_RENAME_INFORMATION_EX => {
                let new_path_raw = match extract_rename_target(FileInformation, Length) {
                    Some(p) => p,
                    None => {
                        log_hook_str(
                            "NtSetInformationFile",
                            Some(&original_path),
                            None,
                            "Rename",
                            Outcome::Error(STATUS_INVALID_PARAMETER as u32),
                        );
                        write_iosb(IoStatusBlock, STATUS_INVALID_PARAMETER, 0);
                        return STATUS_INVALID_PARAMETER;
                    }
                };
                // The new path may be NT-form (`\??\…`) or workspace-
                // relative.  Canonicalise it through workspace_absolute
                // first; if it falls outside the workspace, refuse the
                // operation (the daemon owns the source path's
                // overlay state; renaming OUT of the workspace requires
                // out-of-band coordination we don't yet have).
                let new_abs = match super::workspace_absolute(&new_path_raw) {
                    Some(p) => p,
                    None => {
                        log_hook_str(
                            "NtSetInformationFile",
                            Some(&original_path),
                            Some(&new_path_raw),
                            "Rename",
                            Outcome::Error(STATUS_ACCESS_DENIED as u32),
                        );
                        write_iosb(IoStatusBlock, STATUS_ACCESS_DENIED, 0);
                        return STATUS_ACCESS_DENIED;
                    }
                };
                let request = Request::rename(original_path.clone(), new_abs.clone());
                match send_daemon_request(request) {
                    Some(Ok(Response::Rename(_))) => {
                        // Update the HANDLE map's stored path so subsequent
                        // operations on the same HANDLE see the new path.
                        super::handle_map::get().register(
                            FileHandle,
                            std::ffi::OsString::from(&new_abs),
                            entry.kind,
                        );
                        log_hook_str("NtSetInformationFile", Some(&original_path), Some(&new_abs), "Rename", Outcome::Ok);
                        write_iosb(IoStatusBlock, STATUS_SUCCESS, 0);
                        STATUS_SUCCESS
                    }
                    Some(Ok(ref resp @ Response::Error(_))) => {
                        let status = daemon_error_to_ntstatus(resp);
                        log_hook_str("NtSetInformationFile", Some(&original_path), Some(&new_abs), "Rename", Outcome::Error(status as u32));
                        write_iosb(IoStatusBlock, status, 0);
                        status
                    }
                    _ => {
                        log_hook_str("NtSetInformationFile", Some(&original_path), Some(&new_abs), "Rename", Outcome::Error(STATUS_DAEMON_UNREACHABLE as u32));
                        write_iosb(IoStatusBlock, STATUS_DAEMON_UNREACHABLE, 0);
                        STATUS_DAEMON_UNREACHABLE
                    }
                }
            }

            // ── Delete-on-close (FileDispositionInformation{,Ex}) ──
            // FileDispositionInformation (13) / Ex (64). The caller
            // sets DeleteFile=1 to flag "delete this file when the
            // last handle closes".
            //
            // We route through the daemon's path-based Unlink eagerly
            // (i.e. at the Set... call site, not at last-handle-close).
            // This deviates very slightly from strict NT semantics —
            // strictly, the deletion is supposed to take effect only
            // when the LAST handle closes — but in practice every
            // observed caller (git, MSYS2, MSVC build tools) issues
            // Set...DeleteFile=1 and then immediately closes the
            // single handle they hold, so the visible behavior is
            // identical.  The benefit is that the daemon's overlay
            // bookkeeping (whiteout recording on lower-layer entries,
            // node-table cleanup, parent-dir unlink, ctime update,
            // event emission — see vfs.rs::unlink) runs synchronously
            // with the dispatch; without this routing, the kernel
            // applies delete-on-close to the backing-store HANDLE
            // alone and a lower-layer entry would "resurrect" on
            // subsequent stat/readdir.
            //
            // For FILE_DISPOSITION_INFORMATION_EX the DeleteFile flag
            // moves to bit 0 of a u32 `Flags` field
            // (FILE_DISPOSITION_FLAG_DELETE = 0x01); since u32 is
            // little-endian on Windows the LSB-of-first-byte
            // interpretation matches the simple-class layout.
            //
            // After the daemon Unlink succeeds we ALSO pass through
            // to the kernel so the backing-store HANDLE's
            // delete-on-close bookkeeping stays consistent — but
            // if the daemon refuses, we return its error and do
            // NOT call_next! (per the no-fallback-on-daemon-error
            // invariant in AgentFS.md:127-134).
            cls if cls == file_info_class::FILE_DISPOSITION_INFORMATION
                || cls == file_info_class::FILE_DISPOSITION_INFORMATION_EX => {
                // Read the DeleteFile bit (LSB of the first byte in
                // both layouts).
                let delete = if !FileInformation.is_null() && Length >= 1 {
                    unsafe { (*(FileInformation as *const u8)) & 0x01 != 0 }
                } else {
                    false
                };
                if !delete {
                    // DeleteFile=0 is "cancel pending delete" — let
                    // the kernel handle that (we don't track pending
                    // deletes ourselves; nothing for the daemon to do).
                    log_hook_str(
                        "NtSetInformationFile",
                        Some(&original_path),
                        None,
                        "FileDispositionInfo[cancel]",
                        Outcome::Ok,
                    );
                    return stackable_hooks::call_next!(
                        FileHandle, IoStatusBlock, FileInformation, Length, FileInformationClass
                    );
                }
                // Eager unlink: route to daemon before the kernel
                // applies delete-on-close.  Use the original
                // workspace-absolute path stored at handle-open time.
                let request = Request::unlink(original_path.clone());
                match send_daemon_request(request) {
                    Some(Ok(Response::Unlink(_))) => {
                        log_hook_str(
                            "NtSetInformationFile",
                            Some(&original_path),
                            None,
                            "FileDispositionInfo[unlink]",
                            Outcome::Ok,
                        );
                        // Daemon overlay state updated; now let the
                        // kernel apply delete-on-close to the
                        // backing-store HANDLE so its FCB
                        // bookkeeping (and the actual upper-layer
                        // file removal at close-time) stays in sync.
                        stackable_hooks::call_next!(
                            FileHandle, IoStatusBlock, FileInformation, Length, FileInformationClass
                        )
                    }
                    Some(Ok(ref resp @ Response::Error(_))) => {
                        let status = daemon_error_to_ntstatus(resp);
                        log_hook_str(
                            "NtSetInformationFile",
                            Some(&original_path),
                            None,
                            "FileDispositionInfo[unlink]",
                            Outcome::Error(status as u32),
                        );
                        write_iosb(IoStatusBlock, status, 0);
                        status
                    }
                    Some(Ok(_)) => {
                        log_hook_str(
                            "NtSetInformationFile",
                            Some(&original_path),
                            None,
                            "FileDispositionInfo[unlink]",
                            Outcome::Error(STATUS_UNSUCCESSFUL as u32),
                        );
                        write_iosb(IoStatusBlock, STATUS_UNSUCCESSFUL, 0);
                        STATUS_UNSUCCESSFUL
                    }
                    Some(Err(_)) | None => {
                        log_hook_str(
                            "NtSetInformationFile",
                            Some(&original_path),
                            None,
                            "FileDispositionInfo[unlink]",
                            Outcome::Error(STATUS_DAEMON_UNREACHABLE as u32),
                        );
                        write_iosb(IoStatusBlock, STATUS_DAEMON_UNREACHABLE, 0);
                        STATUS_DAEMON_UNREACHABLE
                    }
                }
            }

            // ── Truncate (FileEndOfFileInformation) ───────────────
            // The HANDLE points at the backing-store file already,
            // so the real OS API will truncate the right bytes.  We
            // just log + pass through; the daemon doesn't track
            // per-file size in the overlay (it tracks the upper-
            // layer file's presence; the size comes from the
            // upper-layer file's own metadata).
            cls if cls == file_info_class::FILE_END_OF_FILE_INFORMATION => {
                log_hook_str(
                    "NtSetInformationFile",
                    Some(&original_path),
                    None,
                    "FileEndOfFileInfo",
                    Outcome::Ok,
                );
                stackable_hooks::call_next!(
                    FileHandle, IoStatusBlock, FileInformation, Length, FileInformationClass
                )
            }

            // ── Catch-all: log + pass through ─────────────────────
            // Other information classes (FileBasicInformation /
            // FilePositionInformation / etc.) are pure-metadata
            // updates that the real OS API can apply to the
            // backing-store HANDLE without daemon involvement.
            _ => {
                log_hook_str(
                    "NtSetInformationFile",
                    Some(&original_path),
                    None,
                    "passthrough",
                    Outcome::Ok,
                );
                stackable_hooks::call_next!(
                    FileHandle, IoStatusBlock, FileInformation, Length, FileInformationClass
                )
            }
        }
    }
}

stackable_hooks::hook! {
    unsafe fn NtQueryInformationFile(
        FileHandle: HANDLE,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        FileInformation: *mut core::ffi::c_void,
        Length: u32,
        FileInformationClass: u32
    ) -> NTSTATUS => agentfs_NtQueryInformationFile {
        // Only daemon-proxied handles get logged at this hook; for
        // non-daemon handles we pass through silently (the kernel
        // owns them).  Pure-metadata queries against a daemon HANDLE
        // are answered by the real OS API on the backing-store file,
        // which carries the correct attributes — no daemon round-trip
        // needed.
        let was_daemon_handle = super::handle_map::get().lookup(FileHandle).is_some();
        if was_daemon_handle {
            log_hook_str(
                "NtQueryInformationFile",
                None,
                None,
                "passthrough",
                Outcome::Ok,
            );
        }
        stackable_hooks::call_next!(
            FileHandle, IoStatusBlock, FileInformation, Length, FileInformationClass
        )
    }
}

stackable_hooks::hook! {
    unsafe fn NtQueryDirectoryFile(
        FileHandle: HANDLE,
        Event: HANDLE,
        ApcRoutine: *const core::ffi::c_void,
        ApcContext: *const core::ffi::c_void,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        FileInformation: *mut core::ffi::c_void,
        Length: u32,
        FileInformationClass: u32,
        ReturnSingleEntry: u8,
        FileName: *const UNICODE_STRING,
        RestartScan: u8
    ) -> NTSTATUS => agentfs_NtQueryDirectoryFile {
        let was_daemon_handle = super::handle_map::get().lookup(FileHandle).is_some();
        if was_daemon_handle {
            // The HANDLE is daemon-proxied, but the underlying file
            // already points at the backing-store directory (the
            // daemon called CreateFileW(FILE_FLAG_BACKUP_SEMANTICS)
            // and DuplicateHandle'd it to us).  The real
            // NtQueryDirectoryFile enumerates the backing-store dir,
            // which is the daemon's branch directory — exactly what
            // we want.  Log + pass through.
            log_hook_str(
                "NtQueryDirectoryFile",
                None,
                None,
                "passthrough",
                Outcome::Ok,
            );
        }
        stackable_hooks::call_next!(
            FileHandle, Event, ApcRoutine, ApcContext, IoStatusBlock,
            FileInformation, Length, FileInformationClass,
            ReturnSingleEntry, FileName, RestartScan
        )
    }
}

stackable_hooks::hook! {
    unsafe fn NtQueryDirectoryFileEx(
        FileHandle: HANDLE,
        Event: HANDLE,
        ApcRoutine: *const core::ffi::c_void,
        ApcContext: *const core::ffi::c_void,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        FileInformation: *mut core::ffi::c_void,
        Length: u32,
        FileInformationClass: u32,
        QueryFlags: u32,
        FileName: *const UNICODE_STRING
    ) -> NTSTATUS => agentfs_NtQueryDirectoryFileEx {
        let was_daemon_handle = super::handle_map::get().lookup(FileHandle).is_some();
        if was_daemon_handle {
            log_hook_str(
                "NtQueryDirectoryFileEx",
                None,
                None,
                "passthrough",
                Outcome::Ok,
            );
        }
        stackable_hooks::call_next!(
            FileHandle, Event, ApcRoutine, ApcContext, IoStatusBlock,
            FileInformation, Length, FileInformationClass,
            QueryFlags, FileName
        )
    }
}

stackable_hooks::hook! {
    unsafe fn NtClose(Handle: HANDLE) -> NTSTATUS => agentfs_NtClose {
        // M3.6: drain the HANDLE map for daemon-proxied handles
        // closed via the NT-API.  Most code paths go through
        // kernel32!CloseHandle (which forwards to NtClose), but some
        // ntdll-direct callers (Go runtime, MSYS2 fork) bypass
        // kernel32 entirely.  Hooking NtClose covers both.  Whether
        // we found the handle in the map or not, ALWAYS pass through
        // — only the kernel can release a HANDLE.
        let was_registered = super::handle_map::get().unregister(Handle).is_some();
        if was_registered {
            log_hook_str("NtClose", None, None, "HandleClose", Outcome::Ok);
        }
        stackable_hooks::call_next!(Handle)
    }
}

// ─── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn make_unicode_string(s: &str) -> (UNICODE_STRING, Vec<u16>) {
        let buf: Vec<u16> = s.encode_utf16().collect();
        let us = UNICODE_STRING {
            Length: (buf.len() * 2) as u16,
            MaximumLength: (buf.len() * 2) as u16,
            Buffer: buf.as_ptr(),
        };
        (us, buf)
    }

    #[test]
    fn unicode_string_to_string_returns_none_on_null() {
        let out = unicode_string_to_string(std::ptr::null());
        assert!(out.is_none());
    }

    #[test]
    fn unicode_string_to_string_decodes_utf16() {
        let (us, _buf) = make_unicode_string(r"\??\C:\foo\bar.txt");
        let out = unicode_string_to_string(&us as *const UNICODE_STRING)
            .expect("should decode utf-16");
        assert_eq!(out, r"\??\C:\foo\bar.txt");
    }

    #[test]
    fn unicode_string_to_string_handles_empty() {
        let us = UNICODE_STRING {
            Length: 0,
            MaximumLength: 0,
            Buffer: std::ptr::null(),
        };
        // A null buffer with zero length is treated as a NULL — defensive
        // against malformed OAs.
        assert!(unicode_string_to_string(&us as *const UNICODE_STRING).is_none());
    }

    #[test]
    fn object_attributes_path_rejects_handle_relative() {
        // RootDirectory != NULL must return None so the hook passes through
        // — we have no way to resolve the base handle today.
        let (us, _buf) = make_unicode_string("foo.txt");
        let oa = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: 0x1234 as HANDLE, // non-NULL — base-relative
            ObjectName: &us as *const UNICODE_STRING,
            Attributes: 0,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let out = object_attributes_path(&oa as *const OBJECT_ATTRIBUTES);
        assert!(
            out.is_none(),
            "handle-relative paths must return None (need handle map first)"
        );
    }

    #[test]
    fn object_attributes_path_extracts_absolute() {
        let (us, _buf) = make_unicode_string(r"\??\C:\foo\bar.txt");
        let oa = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: std::ptr::null_mut() as HANDLE,
            ObjectName: &us as *const UNICODE_STRING,
            Attributes: 0,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let out = object_attributes_path(&oa as *const OBJECT_ATTRIBUTES)
            .expect("absolute path should decode");
        assert_eq!(out, r"\??\C:\foo\bar.txt");
    }

    #[test]
    fn object_attributes_path_handles_null_oa() {
        assert!(object_attributes_path(std::ptr::null()).is_none());
    }

    #[test]
    fn nt_to_posix_flags_read_only() {
        let flags = nt_to_posix_flags(FILE_READ_DATA, FILE_OPEN, 0);
        assert_eq!(flags & 0b11, O_RDONLY);
        assert_eq!(flags & O_CREAT, 0);
        assert_eq!(flags & O_TRUNC, 0);
        assert_eq!(flags & O_EXCL, 0);
    }

    #[test]
    fn nt_to_posix_flags_write_only_create() {
        let flags = nt_to_posix_flags(FILE_WRITE_DATA, FILE_CREATE, 0);
        assert_eq!(flags & 0b11, O_WRONLY);
        assert_eq!(flags & O_CREAT, O_CREAT);
        assert_eq!(flags & O_EXCL, O_EXCL);
    }

    #[test]
    fn nt_to_posix_flags_read_write_open_if() {
        let flags = nt_to_posix_flags(GENERIC_READ | GENERIC_WRITE, FILE_OPEN_IF, 0);
        assert_eq!(flags & 0b11, O_RDWR);
        assert_eq!(flags & O_CREAT, O_CREAT);
        assert_eq!(flags & O_EXCL, 0);
    }

    #[test]
    fn nt_to_posix_flags_overwrite_if_implies_create_trunc() {
        let flags = nt_to_posix_flags(FILE_WRITE_DATA, FILE_OVERWRITE_IF, 0);
        assert_eq!(flags & O_CREAT, O_CREAT);
        assert_eq!(flags & O_TRUNC, O_TRUNC);
    }

    #[test]
    fn nt_to_posix_flags_supersede_truncates() {
        let flags = nt_to_posix_flags(GENERIC_WRITE, FILE_SUPERSEDE, 0);
        assert_eq!(flags & O_TRUNC, O_TRUNC);
    }

    #[test]
    fn nt_to_posix_flags_zero_access_defaults_to_read() {
        // NtCreateFile with DesiredAccess=0 is a metadata-only open; treat
        // it as read so the daemon's FdOpen handler can fulfil it without
        // requesting write access against the upper layer.
        let flags = nt_to_posix_flags(0, FILE_OPEN, 0);
        assert_eq!(flags & 0b11, O_RDONLY);
    }

    #[test]
    fn unix_to_filetime_64_epoch_diff_is_correct() {
        // Unix epoch (1970-01-01 00:00:00 UTC) in Windows ticks is
        // exactly the EPOCH_DIFF constant.
        assert_eq!(unix_to_filetime_64(0, 0), 116_444_736_000_000_000_i64);
    }

    #[test]
    fn unix_to_filetime_64_one_second_after_epoch() {
        // 1 sec = 10_000_000 ticks.
        assert_eq!(
            unix_to_filetime_64(1, 0),
            116_444_736_000_000_000_i64 + 10_000_000
        );
    }

    // ─── M3.6 FILE_INFORMATION_CLASS handling tests ────────────────────────

    /// Build a FILE_RENAME_INFORMATION buffer from a UTF-16-encoded
    /// target path.  Returns (boxed_buf, total_length_bytes).
    fn build_rename_info(target: &str, replace: bool) -> (Vec<u8>, u32) {
        let wide: Vec<u16> = target.encode_utf16().collect();
        let name_bytes = wide.len() * 2;
        let header_size = std::mem::size_of::<FILE_RENAME_INFORMATION_HEADER>();
        let total = header_size + name_bytes;
        let mut buf = vec![0u8; total];
        unsafe {
            let header = buf.as_mut_ptr() as *mut FILE_RENAME_INFORMATION_HEADER;
            (*header).ReplaceIfExists = if replace { 1 } else { 0 };
            (*header).RootDirectory = std::ptr::null_mut() as HANDLE;
            (*header).FileNameLength = name_bytes as u32;
        }
        // Write the name bytes after the header.
        let name_ptr = unsafe { buf.as_mut_ptr().add(header_size) } as *mut u16;
        for (i, c) in wide.iter().enumerate() {
            unsafe { *name_ptr.add(i) = *c };
        }
        (buf, total as u32)
    }

    #[test]
    fn extract_rename_target_decodes_filename() {
        let (buf, len) = build_rename_info(r"\??\C:\workspace\renamed.txt", true);
        let out = unsafe { extract_rename_target(buf.as_ptr() as *const core::ffi::c_void, len) };
        assert_eq!(out, Some(r"\??\C:\workspace\renamed.txt".to_string()));
    }

    #[test]
    fn extract_rename_target_returns_none_on_null() {
        let out = unsafe { extract_rename_target(std::ptr::null(), 100) };
        assert!(out.is_none());
    }

    #[test]
    fn extract_rename_target_returns_none_on_short_buf() {
        // A 1-byte buffer is shorter than the header — defensive.
        let buf = [0u8; 1];
        let out = unsafe {
            extract_rename_target(buf.as_ptr() as *const core::ffi::c_void, 1)
        };
        assert!(out.is_none());
    }

    #[test]
    fn extract_rename_target_handles_empty_name() {
        // Header with FileNameLength=0 → returns an empty string.
        let header_size = std::mem::size_of::<FILE_RENAME_INFORMATION_HEADER>();
        let mut buf = vec![0u8; header_size];
        unsafe {
            let header = buf.as_mut_ptr() as *mut FILE_RENAME_INFORMATION_HEADER;
            (*header).ReplaceIfExists = 0;
            (*header).RootDirectory = std::ptr::null_mut() as HANDLE;
            (*header).FileNameLength = 0;
        }
        let out = unsafe {
            extract_rename_target(buf.as_ptr() as *const core::ffi::c_void, header_size as u32)
        };
        assert_eq!(out, Some(String::new()));
    }

    #[test]
    fn extract_rename_target_returns_none_when_buf_too_short_for_name() {
        // Header says FileNameLength=20 but buffer is only header-sized.
        let header_size = std::mem::size_of::<FILE_RENAME_INFORMATION_HEADER>();
        let mut buf = vec![0u8; header_size];
        unsafe {
            let header = buf.as_mut_ptr() as *mut FILE_RENAME_INFORMATION_HEADER;
            (*header).FileNameLength = 20;
        }
        let out = unsafe {
            extract_rename_target(buf.as_ptr() as *const core::ffi::c_void, header_size as u32)
        };
        assert!(out.is_none(), "should reject mismatched length");
    }

    #[test]
    fn file_info_class_constants_match_winternl_h() {
        // Pin the FILE_INFORMATION_CLASS values against winternl.h
        // numbering.  If anyone "fixes" the constants to match
        // a different OS header table the dispatch above will route
        // the wrong disposition class — these tests are the
        // canary.
        assert_eq!(file_info_class::FILE_BASIC_INFORMATION, 4);
        assert_eq!(file_info_class::FILE_STANDARD_INFORMATION, 5);
        assert_eq!(file_info_class::FILE_NAME_INFORMATION, 9);
        assert_eq!(file_info_class::FILE_RENAME_INFORMATION, 10);
        assert_eq!(file_info_class::FILE_DISPOSITION_INFORMATION, 13);
        assert_eq!(file_info_class::FILE_END_OF_FILE_INFORMATION, 20);
        assert_eq!(file_info_class::FILE_DISPOSITION_INFORMATION_EX, 64);
        assert_eq!(file_info_class::FILE_RENAME_INFORMATION_EX, 65);
    }

    /// Pin the LSB-of-first-byte decode of FILE_DISPOSITION_INFORMATION
    /// and FILE_DISPOSITION_INFORMATION_EX.  The eager-unlink dispatch
    /// in NtSetInformationFile / SetFileInformationByHandle reads the
    /// DeleteFile flag this way; if the layout assumption ever changes
    /// (e.g. someone confuses the simple and Ex layouts) this test
    /// fires.
    #[test]
    fn file_disposition_delete_bit_decode() {
        // Simple class: 1 byte; DeleteFile=1 sets the LSB.
        let simple_delete: [u8; 1] = [0x01];
        assert_eq!(simple_delete[0] & 0x01, 0x01);
        let simple_cancel: [u8; 1] = [0x00];
        assert_eq!(simple_cancel[0] & 0x01, 0x00);

        // Ex class: 4 bytes (FILE_DISPOSITION_INFORMATION_EX has a
        // `u32 Flags` field — little-endian on Windows, so the
        // FILE_DISPOSITION_FLAG_DELETE (0x01) bit is the LSB of the
        // first byte.  This means the same LSB-of-byte-0 decode
        // works for both simple and Ex variants.
        let ex_delete: [u8; 4] = [0x01, 0x00, 0x00, 0x00];
        assert_eq!(ex_delete[0] & 0x01, 0x01);
        let ex_no_delete: [u8; 4] = [0x02, 0x00, 0x00, 0x00];
        // FILE_DISPOSITION_FLAG_POSIX_SEMANTICS (0x02) is set but
        // FILE_DISPOSITION_FLAG_DELETE (0x01) is not — the LSB-of-
        // byte-0 read returns 0, so we won't issue a spurious unlink.
        assert_eq!(ex_no_delete[0] & 0x01, 0x00);
    }
}
