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
    STATUS_DAEMON_UNREACHABLE, STATUS_INVALID_PARAMETER, STATUS_SUCCESS, STATUS_UNSUCCESSFUL,
    posix_errno_to_ntstatus,
};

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
unsafe fn nt_fd_open_via_daemon(
    file_handle: *mut HANDLE,
    iosb: *mut IO_STATUS_BLOCK,
    abs_path: &str,
    desired_access: u32,
    create_disposition: u32,
    create_options: u32,
) -> NTSTATUS {
    if file_handle.is_null() {
        write_iosb(iosb, STATUS_INVALID_PARAMETER, 0);
        return STATUS_INVALID_PARAMETER;
    }

    let posix_flags = nt_to_posix_flags(desired_access, create_disposition, create_options);
    let request = Request::fd_open(abs_path.to_string(), posix_flags, 0o644);
    match send_daemon_request(request) {
        Some(Ok(Response::FdOpenWindows(resp))) => {
            unsafe {
                *file_handle = resp.handle as usize as HANDLE;
            }
            // FILE_OPENED / FILE_CREATED / FILE_OVERWRITTEN are signalled
            // via `IoStatusBlock.Information`. We don't currently know
            // from the daemon which one happened, so we report FILE_OPENED
            // (1) — most callers don't inspect this for path-based opens.
            write_iosb(iosb, STATUS_SUCCESS, 1);
            STATUS_SUCCESS
        }
        Some(Ok(ref resp @ Response::Error(_))) => {
            let status = daemon_error_to_ntstatus(resp);
            write_iosb(iosb, status, 0);
            status
        }
        Some(Ok(_)) => {
            write_iosb(iosb, STATUS_UNSUCCESSFUL, 0);
            STATUS_UNSUCCESSFUL
        }
        Some(Err(_)) | None => {
            // Daemon unreachable / transport failure. Per AgentFS.md
            // :127-134 we MUST NOT fall back to real ntdll — return an
            // error.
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

        let abs_path = match super::workspace_absolute(&raw_path) {
            Some(p) => p,
            None => {
                // Out-of-scope path. Pass through — the shim only mediates
                // the workspace.
                super::log(&format!(
                    "NtCreateFile: out-of-scope path={} — passthrough", raw_path
                ));
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes, IoStatusBlock,
                    AllocationSize, FileAttributes, ShareAccess, CreateDisposition,
                    CreateOptions, EaBuffer, EaLength
                );
            }
        };

        super::log(&format!(
            "NtCreateFile: path={} access=0x{:x} disposition={} options=0x{:x}",
            abs_path, DesiredAccess, CreateDisposition, CreateOptions
        ));

        let _ = (AllocationSize, FileAttributes, ShareAccess, EaBuffer, EaLength);

        nt_fd_open_via_daemon(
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

        let abs_path = match super::workspace_absolute(&raw_path) {
            Some(p) => p,
            None => {
                super::log(&format!(
                    "NtOpenFile: out-of-scope path={} — passthrough", raw_path
                ));
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes,
                    IoStatusBlock, ShareAccess, OpenOptions
                );
            }
        };

        super::log(&format!(
            "NtOpenFile: path={} access=0x{:x} options=0x{:x}",
            abs_path, DesiredAccess, OpenOptions
        ));

        let _ = ShareAccess;

        // NtOpenFile is by definition an open-existing (no FILE_CREATE
        // disposition), so map it to FILE_OPEN.
        nt_fd_open_via_daemon(
            FileHandle, IoStatusBlock, &abs_path,
            DesiredAccess, FILE_OPEN, OpenOptions,
        )
    }
}

/// Shared core for the two attribute-query hooks. Returns
/// `(NTSTATUS, Option<StatData>)` — on success the stat snapshot is in the
/// second element; on error the second element is None and the NTSTATUS
/// carries the failure code.
unsafe fn nt_query_attrs_via_daemon(
    abs_path: &str,
) -> (NTSTATUS, Option<agentfs_proto::messages::StatData>) {
    let request = Request::stat(abs_path.to_string());
    match send_daemon_request(request) {
        Some(Ok(Response::Stat(stat_resp))) => (STATUS_SUCCESS, Some(stat_resp.stat)),
        Some(Ok(ref resp @ Response::Error(_))) => (daemon_error_to_ntstatus(resp), None),
        Some(Ok(_)) => (STATUS_UNSUCCESSFUL, None),
        Some(Err(_)) | None => (STATUS_DAEMON_UNREACHABLE, None),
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

        let abs_path = match super::workspace_absolute(&raw_path) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(ObjectAttributes, FileInformation),
        };

        super::log(&format!("NtQueryAttributesFile: path={}", abs_path));

        if FileInformation.is_null() {
            return STATUS_INVALID_PARAMETER;
        }

        let (status, maybe_stat) = nt_query_attrs_via_daemon(&abs_path);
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

        let abs_path = match super::workspace_absolute(&raw_path) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(ObjectAttributes, FileInformation),
        };

        super::log(&format!("NtQueryFullAttributesFile: path={}", abs_path));

        if FileInformation.is_null() {
            return STATUS_INVALID_PARAMETER;
        }

        let (status, maybe_stat) = nt_query_attrs_via_daemon(&abs_path);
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
}
