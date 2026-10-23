// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Native-API (`ntdll!Nt*`) hooks for the AgentHarborFS interpose shim.
//!
//! These hooks intercept the path-based NT-API entry points that sit
//! **below** the Win32 layer.  MSYS2/Cygwin's `msys-2.0.dll` and Go's
//! runtime both bypass kernel32 and call ntdll directly; without these
//! hooks the shim's Win32-level coverage (`CreateFileW`, `MoveFileExW`, …)
//! sees nothing when an MSYS2 `touch` lands on the workspace, and writes
//! leak straight to the host filesystem.
//!
//! Per `AgentHarborFS.md`:127-134 the contract is **route-or-fail**: a hook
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
//!   * `NtQueryInformationByName`  — a stat-class query by name
//!     (`GetFileInformationByName`, Python's `os.stat`; `super::by_name`)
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
//! non-NULL are relative to that handle; the shim anchors them via the
//! handle map when it minted the base handle, and otherwise asks the object
//! manager (`NtQueryObject`) what that handle names. The second route is not
//! optional: ntdll lowers every simple relative filename to
//! `NtCreateFile(RootDirectory = PEB CurrentDirectory.Handle, …)`, and the
//! current-directory handle is opened by the kernel at process creation, so
//! it is never in the handle map. Treating that miss as "not ours" let every
//! relative-path file operation in every sandboxed native process bypass
//! AgentFS — see the regression tests at the bottom of this file.

#![allow(non_snake_case)]
#![allow(non_camel_case_types)]
#![allow(clippy::too_many_arguments)]
#![allow(unused_doc_comments)]

use agentharborfs_proto::dot_entries;
use agentharborfs_proto::messages::{Request, Response, WindowsRename};
use windows_sys::Win32::Foundation::HANDLE;

use super::error_map::{
    STATUS_ACCESS_DENIED, STATUS_BUFFER_OVERFLOW, STATUS_DAEMON_UNREACHABLE,
    STATUS_FILE_IS_A_DIRECTORY, STATUS_INVALID_INFO_CLASS, STATUS_INVALID_PARAMETER,
    STATUS_NO_MORE_FILES, STATUS_NO_SUCH_FILE, STATUS_OBJECT_NAME_COLLISION,
    STATUS_OBJECT_NAME_INVALID, STATUS_SUCCESS, STATUS_UNSUCCESSFUL, posix_errno_to_ntstatus,
};
use super::handle_map::PendingDirEntry;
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
/// interest lives in `ObjectName` (a `UNICODE_STRING`). If `RootDirectory`
/// is non-NULL the path is relative to that handle; the shim resolves it via
/// the handle map when it minted the handle, and otherwise falls back to
/// [`query_handle_dos_path`] (see [`resolve_handle_relative_path`]).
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

// Directory-listing attributes come from `links::listing_attributes`; the
// tests compare against the same constants.
#[cfg(test)]
use super::links::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};

// ─── NtCreateFile constants ────────────────────────────────────────────────
//
// CreateDisposition values (see `wdm.h`):
const FILE_SUPERSEDE: u32 = 0;
const FILE_OPEN: u32 = 1;
const FILE_CREATE: u32 = 2;
const FILE_OPEN_IF: u32 = 3;
const FILE_OVERWRITE: u32 = 4;
const FILE_OVERWRITE_IF: u32 = 5;

// `IoStatusBlock.Information` of a successful create (see `wdm.h`):
const FILE_SUPERSEDED: usize = 0;
const FILE_OPENED: usize = 1;
const FILE_CREATED: usize = 2;
const FILE_OVERWRITTEN: usize = 3;

/// What a successful `NtCreateFile` / `NtOpenFile` with `create_disposition`
/// reports in `IoStatusBlock.Information`, given whether the open made the
/// file (`created`; `FdOpenWindowsResponse::created`).
///
/// <https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile>:
/// `Information` is `FILE_CREATED`, `FILE_OPENED`, `FILE_OVERWRITTEN` or
/// `FILE_SUPERSEDED` — an open that made the file reports `FILE_CREATED`,
/// one that superseded an existing file `FILE_SUPERSEDED`, one that
/// overwrote it `FILE_OVERWRITTEN`, any other `FILE_OPENED`.  Programs — and
/// `CreateFileW` itself, for its `ERROR_ALREADY_EXISTS` — tell "created" from
/// "replaced" by it.
fn nt_open_information(create_disposition: u32, created: bool) -> usize {
    if created {
        return FILE_CREATED;
    }
    match create_disposition {
        FILE_SUPERSEDE => FILE_SUPERSEDED,
        FILE_OVERWRITE | FILE_OVERWRITE_IF => FILE_OVERWRITTEN,
        _ => FILE_OPENED,
    }
}

// CreateOptions flag bits we care about:
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
const FILE_DELETE_ON_CLOSE: u32 = 0x0000_1000;

// DesiredAccess flag bits we care about (mapped to GENERIC_* for the
// daemon's Win32-oriented FdOpen handler):
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
/// `GENERIC_ALL` — full-access superset (`FILE_ALL_ACCESS`).  Not used in
/// `nt_to_posix_flags` (which only cares about read/write bit resolution)
/// but needed by M4's [`M4_WRITE_ACCESS_MASK`] below because a caller
/// asking for `GENERIC_ALL` is implicitly asking for write.
const GENERIC_ALL: u32 = 0x1000_0000;
const FILE_READ_DATA: u32 = 0x0000_0001;
const FILE_WRITE_DATA: u32 = 0x0000_0002;
const FILE_APPEND_DATA: u32 = 0x0000_0004;
// Additional FILE_* access mask bits we need to inspect when
// translating a Win32/NT DesiredAccess into POSIX open-mode flags.
// Cygwin/MSYS2 `chmod()` opens the target with FILE_WRITE_ATTRIBUTES
// alone (no FILE_WRITE_DATA) and then issues
// `NtSetInformationFile(FileBasicInformation)` to flip the read-only
// bit — without these bits in the "wants_write" predicate the
// proxied HANDLE would be opened read-only and the kernel-direct
// `SetInformationFile` would fail with STATUS_ACCESS_DENIED.
// Values from `winnt.h` (SDK 10.x).
#[allow(dead_code)]
const FILE_READ_EA: u32 = 0x0000_0008;
const FILE_WRITE_EA: u32 = 0x0000_0010;
#[allow(dead_code)]
const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
const FILE_WRITE_ATTRIBUTES: u32 = 0x0000_0100;
const DELETE_ACCESS: u32 = 0x0001_0000;
#[allow(dead_code)]
const READ_CONTROL: u32 = 0x0002_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const WRITE_OWNER: u32 = 0x0008_0000;

// POSIX open flags — mirror the values used by win32_to_posix_flags in
// the kernel32 hook module (kept in sync but duplicated here to avoid an
// inter-module dep cycle).
const O_RDONLY: u32 = 0;
const O_WRONLY: u32 = 1;
const O_RDWR: u32 = 2;
const O_CREAT: u32 = 0o100;
const O_TRUNC: u32 = 0o1000;
const O_EXCL: u32 = 0o200;
/// `O_NOFOLLOW` in the daemon's (Linux-valued) flag space.
const O_NOFOLLOW: u32 = 0o0400000;
/// `FILE_OPEN_REPARSE_POINT` (`NtCreateFile` `CreateOptions`): open a link
/// itself, not its target.
const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// Milestone M4 (spec §5.2 row 3, `ReadOnlyPassthrough`): `DesiredAccess`
/// bits that imply the caller wants to MUTATE the target — data, EA,
/// attribute, DAC, ownership, deletion, or any of the "generic-write"
/// aliases (`GENERIC_WRITE` / `GENERIC_ALL`).  If the target sits outside
/// the workspace and any of these bits is set, we return
/// `STATUS_ACCESS_DENIED` from `NtCreateFile` / `NtOpenFile` — that's
/// the write-deny half of ReadOnlyPassthrough.
///
/// This is a strict SUPERSET of the write-mask used by
/// [`nt_to_posix_flags`] (which additionally handles the more nuanced
/// case of MSYS `chmod` opening with `FILE_WRITE_ATTRIBUTES` alone —
/// we include the same rationale by keeping the mask permissive enough
/// to catch every mutation intent).  We DELIBERATELY include
/// `GENERIC_ALL` here even though `nt_to_posix_flags` does not, because
/// M4 must catch it and `nt_to_posix_flags` treats `GENERIC_ALL` as
/// `O_RDWR` implicitly via other bit interactions — the difference is
/// intentional and documented in each mask's use site.
const M4_WRITE_ACCESS_MASK: u32 = GENERIC_WRITE
    | GENERIC_ALL
    | FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_ATTRIBUTES
    | FILE_WRITE_EA
    | DELETE_ACCESS
    | WRITE_DAC
    | WRITE_OWNER;

/// Milestone M4: returns true if `CreateDisposition` is a *destructive*
/// disposition — one that mutates the target regardless of
/// `DesiredAccess`.  Named-after-the-low-nibble because bits above 0x7
/// are reserved / unused per `wdm.h`.
///
/// * `FILE_SUPERSEDE` (0) — replaces existing file with a new one.
/// * `FILE_OVERWRITE` (4) — opens existing and truncates (fails if
///   missing).
/// * `FILE_OVERWRITE_IF` (5) — opens existing and truncates, creates if
///   missing.
///
/// * `FILE_CREATE` (2) — creates a NEW object and fails if one already
///   exists.  This one used to be treated as a *conditional* write on
///   the theory that it only mutates when `DesiredAccess` asks for
///   write.  That is wrong, and it is exactly how directory creation
///   escaped the M4 deny: `CreateDirectoryW` (and MSYS/Cygwin `mkdir`,
///   which calls `NtCreateFile` directly) issues
///   `FILE_CREATE` + `FILE_DIRECTORY_FILE` with `DesiredAccess =
///   FILE_LIST_DIRECTORY | SYNCHRONIZE` — **no write bits at all** — so
///   neither `M4_WRITE_ACCESS_MASK` nor the old disposition set fired
///   and the directory was really created on host NTFS.  The same holds
///   for a `FILE_CREATE` of a plain file with `GENERIC_READ`: NTFS
///   still creates a zero-byte file.  A disposition whose entire
///   purpose is "bring a new object into existence" is a write.
///
/// The remaining dispositions (`FILE_OPEN`, `FILE_OPEN_IF`) stay
/// conditional: `FILE_OPEN` never creates, and `FILE_OPEN_IF` only
/// creates when the target is missing — a read-intent `FILE_OPEN_IF`
/// on an existing outside-workspace file (e.g. `open(O_RDONLY|O_CREAT)`
/// against a toolchain header) must keep working, and any genuine
/// write intent is already caught by `M4_WRITE_ACCESS_MASK`.
fn nt_disposition_forces_write(create_disposition: u32) -> bool {
    matches!(
        create_disposition & 0xF,
        FILE_SUPERSEDE | FILE_CREATE | FILE_OVERWRITE | FILE_OVERWRITE_IF
    )
}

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

/// Does `path` name a target that **ignores** `ObjectAttributes.RootDirectory`?
///
/// Only two shapes do: a drive-letter path (`D:\…`), and a rooted NT /
/// Win32 *namespace* path (`\??\…`, `\\?\…`, `\\.\…`, `\Device\…`, or a
/// UNC `\\server\share`).  Everything else is resolved relative to the
/// `RootDirectory` handle.
///
/// A bare `\Name` does NOT qualify, even though it starts with a
/// separator.  That distinction matters because Windows' console driver
/// opens its sub-objects exactly that way: after obtaining a handle to
/// `\Device\ConDrv\Connect`, ntdll's console code issues
/// `NtCreateFile` with `RootDirectory` = that handle and `ObjectName` =
/// `\Reference` (also `\Input`, `\Output`, `\Server`).  Treating those
/// as absolute paths made [`object_attributes_path`] hand
/// `"\Reference"` to the filesystem classifier, which resolved it
/// against the current drive, found it outside the workspace, and
/// answered `STATUS_ACCESS_DENIED` — 760 times in a single Nim
/// bootstrap bench run.  That directly contradicts the invariant
/// documented on the M4 deny in `NtCreateFile` below ("NT device /
/// named-pipe / reserved-console names return false and pass
/// through"): a console object is not a filesystem path and the shim
/// must never deny it.
fn ignores_root_directory(path: &str) -> bool {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    // `\??\`, `\\?\`, `\\.\` and UNC `\\server\…` all start with two
    // separators or the NT `\??\` alias.
    if path.starts_with(r"\??\") || path.starts_with(r"\\") || path.starts_with("//") {
        return true;
    }
    // `\Device\…` — the NT device tree root.
    let lowered = path.to_ascii_lowercase().replace('/', "\\");
    lowered.starts_with(r"\device\")
}

/// Collapse `.` and `..` segments in `path` without touching the filesystem.
/// `GetFullPathNameW`-style semantics: leading `..` above the root are
/// preserved verbatim (not resolved to an absolute anchor).  Empty input
/// yields `"."`.
///
/// Exposed at module scope (not just to this file's callers) so that the
/// Win32 CreateFileW code path in `mod.rs::canonicalize_for_daemon` can
/// apply the same collapse for cwd-joined relative paths — otherwise a
/// process running in `<ws>/sub` that opens `../bin/target` ships
/// `<ws>/sub/../bin/target` to the daemon, which does not match the
/// backstore key later probes look up as `<ws>/bin/target`.
pub(super) fn lexical_normalize_path(path: std::path::PathBuf) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};

    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(std::path::MAIN_SEPARATOR_STR),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push("..");
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    if normalized.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        normalized
    }
}

#[link(name = "ntdll")]
unsafe extern "system" {
    /// `ObjectNameInformation` (class 1) yields the object's full NT name,
    /// e.g. `\Device\HarddiskVolume7\ah\dev\ws`.
    /// <https://learn.microsoft.com/windows/win32/api/winternl/nf-winternl-ntqueryobject>
    fn NtQueryObject(
        Handle: HANDLE,
        ObjectInformationClass: u32,
        ObjectInformation: *mut core::ffi::c_void,
        ObjectInformationLength: u32,
        ReturnLength: *mut u32,
    ) -> NTSTATUS;
}

/// `OBJECT_INFORMATION_CLASS::ObjectNameInformation`.
const OBJECT_NAME_INFORMATION: u32 = 1;

/// Ask the object manager for the NT name a `HANDLE` refers to (e.g.
/// `\Device\HarddiskVolume7\ah\dev\ws`), so a handle-relative NT open can be
/// anchored even when the shim did not mint the handle itself.
///
/// This is the fallback half of [`resolve_handle_relative_path`]. It exists
/// because the single most important `RootDirectory` a process ever uses —
/// its **current directory** — is opened by the kernel during process
/// creation (`RTL_USER_PROCESS_PARAMETERS::CurrentDirectory.Handle`, see
/// <https://learn.microsoft.com/windows/win32/api/winternl/ns-winternl-rtl_user_process_parameters>)
/// and is therefore never seen by any of our hooks. Relative opens are
/// issued against that handle by ntdll's path resolver
/// (`RtlDosPathNameToRelativeNtPathName_U`, which every CRT `fopen`/`open`
/// ends up in), so treating an unknown `RootDirectory` as "not ours" made
/// every relative-path file operation in every sandboxed native process
/// bypass AgentFS entirely — reading stale host content and leaking writes
/// into the host workspace.
///
/// `NtQueryObject` is deliberately used rather than
/// `GetFinalPathNameByHandleW`: the latter is a Win32 wrapper that re-enters
/// the very hooks this function is called from.
pub(crate) fn query_handle_nt_name(root: HANDLE) -> Option<String> {
    if root.is_null() {
        return None;
    }
    // OBJECT_NAME_INFORMATION is a UNICODE_STRING header immediately
    // followed by the characters. A `MAX_PATH`-class buffer is not enough
    // for deep workspace paths; NT names cap at 32767 UTF-16 units, so
    // size for the header plus that.
    const BUF_U16: usize = 32 * 1024;
    let mut buf = vec![0u16; BUF_U16 + core::mem::size_of::<UNICODE_STRING>()];
    let mut ret_len: u32 = 0;
    let status = unsafe {
        NtQueryObject(
            root,
            OBJECT_NAME_INFORMATION,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            (buf.len() * core::mem::size_of::<u16>()) as u32,
            &mut ret_len,
        )
    };
    if status != STATUS_SUCCESS {
        return None;
    }
    // SAFETY: on success ntdll filled the buffer with an
    // OBJECT_NAME_INFORMATION, i.e. a UNICODE_STRING header whose `Buffer`
    // points at the characters that follow it inside `buf`.
    let nt_name = unicode_string_to_string(buf.as_ptr() as *const UNICODE_STRING)?;
    if nt_name.is_empty() {
        return None;
    }
    Some(nt_name)
}

/// Translate a handle's NT name into a usable DOS anchor.
///
/// Split out from [`query_handle_dos_path`] so the translation + guard can be
/// unit-tested without the process-global `OnceCell`s that back
/// `nt_device_path_to_dos_path` and `workspace_absolute`.
fn dos_anchor_from_nt_name(
    nt_name: &str,
    to_dos: impl Fn(&str) -> Option<String>,
    is_in_workspace: impl Fn(&str) -> bool,
) -> Option<String> {
    // Only volume-backed objects can anchor a filesystem path. Pipes,
    // sockets, console objects and the like must keep passing through, and
    // `nt_device_path_to_dos_path` returns `None` for anything that is not
    // one of the interpose session's known volumes.
    let dos = to_dos(nt_name)?;
    // Deliberately conservative: adopt the queried anchor ONLY when it lands
    // inside the workspace. Everything else keeps the historical
    // pass-through, so this fallback can add coverage but can never turn a
    // previously-passed-through open into an M4 write-deny.
    if !is_in_workspace(&dos) {
        return None;
    }
    Some(dos)
}

/// [`query_handle_nt_name`] plus [`dos_anchor_from_nt_name`], wired to the
/// live session mappings.
fn query_handle_dos_path(root: HANDLE) -> Option<String> {
    let nt_name = query_handle_nt_name(root)?;
    dos_anchor_from_nt_name(&nt_name, super::nt_device_path_to_dos_path, |p| {
        super::workspace_absolute(p).is_some()
    })
}

fn resolve_handle_relative_path(root: HANDLE, relative: &str) -> Option<String> {
    resolve_handle_relative_path_with(root, relative, query_handle_dos_path)
}

/// Body of [`resolve_handle_relative_path`] with the unknown-handle anchor
/// resolver injected, so tests can pin the contract that a handle-map MISS
/// must consult the fallback instead of short-circuiting to a host
/// pass-through.
fn resolve_handle_relative_path_with(
    root: HANDLE,
    relative: &str,
    anchor_fallback: impl Fn(HANDLE) -> Option<String>,
) -> Option<String> {
    // Prefer the shim's own record: it already holds the *workspace*
    // (logical) path for handles we minted, which is what the daemon keys
    // on. Only fall back to asking the object manager when the handle is
    // one we never saw — most importantly the process current directory.
    let base = match super::handle_map::get().lookup(root) {
        Some(entry) => entry.original_path,
        None => anchor_fallback(root)?.into(),
    };
    let mut joined = std::path::PathBuf::from(base);
    // A handle-relative name may carry a leading separator (ConDrv's
    // `\Reference` shape).  `PathBuf::push` treats a rooted component as
    // a full replacement, which would silently discard the root
    // directory, so strip the separators first and keep the join
    // relative.
    let relative = relative.trim_start_matches(['\\', '/']);
    if !relative.is_empty() {
        joined.push(relative);
    }
    Some(lexical_normalize_path(joined).to_string_lossy().to_string())
}

/// Extract the path from an OBJECT_ATTRIBUTES. If the path is relative to a
/// registered daemon-proxied `RootDirectory` handle, resolve it to the
/// workspace-absolute path recorded for that handle; otherwise return `None`
/// so the caller can pass through to ntdll.
fn object_attributes_path(oa: *const OBJECT_ATTRIBUTES) -> Option<String> {
    if oa.is_null() {
        return None;
    }
    unsafe {
        let oa = &*oa;
        let path = unicode_string_to_string(oa.ObjectName)?;
        if !oa.RootDirectory.is_null() {
            // Drive-letter and namespaced ObjectName values ignore
            // RootDirectory. Relative values are common in Git checkout
            // hot paths: Git opens a directory once, then creates
            // children by NtCreateFile with RootDirectory set to that
            // directory handle. Passing those through bypasses the
            // overlay and can silently drop nested checkout files.
            //
            // A bare `\Name` is RELATIVE here, not absolute — see
            // `ignores_root_directory` for why (ConDrv console objects).
            if ignores_root_directory(&path) {
                return Some(path);
            }
            return resolve_handle_relative_path(oa.RootDirectory, &path);
        }
        Some(path)
    }
}

/// Returns true if the NT-form path matches the shim's hard skip-list.
/// Strips the `\??\` NT-namespace prefix before consulting the skip-list
/// so the patterns documented in `windows::skiplist` (which target
/// Win32-style paths) match consistently.
fn nt_should_skip_path(raw: &str) -> bool {
    if super::nt_device_path_to_dos_path(raw).is_some() {
        return false;
    }

    // Strip the NT-namespace prefix `\??\` for skip-list lookup.  The
    // skip-list patterns are keyed against either Win32-form pipe
    // paths (`\\.\pipe\…`) or the `\Device\NamedPipe\…` device form;
    // an NT-API call against a pipe arrives as e.g.
    // `\??\pipe\foo` or `\Device\NamedPipe\foo` — both already on the
    // skip-list.  After stripping, basename matching still works for
    // DLL names regardless of namespace prefix.
    let stripped = raw.strip_prefix(r"\??\").or_else(|| raw.strip_prefix(r"\\?\")).unwrap_or(raw);
    let normalised = stripped.replace('/', "\\").to_lowercase();
    if is_path_skipped_normalized(&normalised) {
        return true;
    }
    // Also check the original (non-stripped) form so `\??\pipe\foo` and
    // `\Device\NamedPipe\…` resolve through the prefix patterns.
    let raw_normalised = raw.replace('/', "\\").to_lowercase();
    is_path_skipped_normalized(&raw_normalised)
}

// ─── Device-map-independent pass-through respelling ────────────────────────
//
// See the block comment above `super::nt_passthrough_respelling` for the
// mechanism, the measurements and the security argument.  The two items below
// are the call-site half of that argument.

/// Can this open ever produce a HANDLE that an `NtCreateFile` /
/// `NtOpenFile` caller could use as a `RootDirectory` anchor?
///
/// This is the one containment condition the respelling needs.  A respelled
/// handle names its file through the volume-GUID namespace, so
/// [`query_handle_nt_name`] reports it as `\Device\HarddiskVolumeN\…`.  If
/// such a handle could anchor a *relative* open, a sandboxed process could
/// open a read-only ancestor of the workspace (`D:\ah\dev` — outside the
/// workspace, so pass-through) and then create `agent-harbor\file` relative to
/// it, reaching the host workspace directly.  Today that attempt is contained
/// because the un-respelled handle lives inside the AgentHarborFS branch, so
/// the relative open lands in the session overlay — which is precisely the
/// defense-in-depth property §5.8 describes.
///
/// Only **directory** handles can anchor a relative NT open: the object
/// manager fails `RootDirectory`-relative parsing against a file object.  So
/// respelling an open that is guaranteed non-directory cannot create the
/// anchor in the first place, and the containment is preserved without
/// relaxing any of the existing checks.
///
/// The predicate is deliberately positive rather than negative — it requires
/// `FILE_NON_DIRECTORY_FILE` to be *set*, not merely
/// `FILE_DIRECTORY_FILE` to be clear.  With neither flag the kernel is free to
/// return a directory handle, and "the caller did not say" must not be read as
/// "the caller promised".  Both of the hot producers do set it: `kernel32`'s
/// `CreateFileW` adds `FILE_NON_DIRECTORY_FILE` unless
/// `FILE_FLAG_BACKUP_SEMANTICS` was requested, and the NT image loader opens
/// module files with it (`FILE_SYNCHRONOUS_IO_NONALERT |
/// FILE_NON_DIRECTORY_FILE`).
fn open_cannot_yield_directory_handle(create_options: u32) -> bool {
    (create_options & FILE_DIRECTORY_FILE) == 0 && (create_options & FILE_NON_DIRECTORY_FILE) != 0
}

/// A substituted `OBJECT_ATTRIBUTES` plus the storage its `ObjectName` points
/// at, so both outlive the `call_next!` that consumes them.
///
/// The `Vec<u16>` and the `Box<UNICODE_STRING>` own heap allocations whose
/// addresses do not change when this struct is moved, so the interior pointers
/// stay valid for the lifetime of the value.
struct RespelledObjectAttributes {
    /// Backing store for `_unicode.Buffer`.  Held, never read: dropping it
    /// early would leave the `UNICODE_STRING` pointing at freed memory.
    #[allow(dead_code)]
    _name: Vec<u16>,
    /// Backing store for `object_attributes.ObjectName`.  Held for the same
    /// reason as `_name`.
    #[allow(dead_code)]
    _unicode: Box<UNICODE_STRING>,
    /// The copy to hand to the real syscall.
    object_attributes: OBJECT_ATTRIBUTES,
}

/// Build a copy of `oa` whose `ObjectName` is `respelled`.
///
/// Returns `None` — meaning "use the original, unchanged" — when the caller's
/// `OBJECT_ATTRIBUTES` is not of the shape this substitution is valid for:
///
/// * a NULL `oa` (there is nothing to copy), or
/// * a non-NULL `RootDirectory`.  A relative name anchored on a handle cannot
///   be replaced by an absolute one without also reasoning about what that
///   handle names, and the pass-through branch never legitimately sees that
///   combination: `object_attributes_path` only resolves a handle-relative
///   name when the anchor lands inside the workspace, which routes to the
///   daemon instead.
///
/// `Length` is carried over verbatim rather than recomputed: the caller's
/// value has already passed the kernel's `sizeof(OBJECT_ATTRIBUTES)`
/// validation, and copying it keeps the substitution invisible to that check.
///
/// # Safety
///
/// `oa`, if non-NULL, must point at a valid `OBJECT_ATTRIBUTES` for the
/// duration of the call.
unsafe fn respell_object_attributes(
    oa: *const OBJECT_ATTRIBUTES,
    respelled: &str,
) -> Option<RespelledObjectAttributes> {
    if oa.is_null() {
        return None;
    }
    // SAFETY: the caller guarantees `oa` is a valid, live pointer.
    let source = unsafe { &*oa };
    if !source.RootDirectory.is_null() {
        return None;
    }

    let name: Vec<u16> = respelled.encode_utf16().collect();
    // `UNICODE_STRING::Length` counts BYTES in a u16, so a name that cannot be
    // described by the struct must not be truncated into a different path.
    let byte_len = name.len().checked_mul(2)?;
    if byte_len == 0 || byte_len > u16::MAX as usize {
        return None;
    }
    let unicode = Box::new(UNICODE_STRING {
        Length: byte_len as u16,
        MaximumLength: byte_len as u16,
        Buffer: name.as_ptr(),
    });
    let object_attributes = OBJECT_ATTRIBUTES {
        Length: source.Length,
        RootDirectory: core::ptr::null_mut(),
        ObjectName: &*unicode as *const UNICODE_STRING,
        Attributes: source.Attributes,
        SecurityDescriptor: source.SecurityDescriptor,
        SecurityQualityOfService: source.SecurityQualityOfService,
    };
    Some(RespelledObjectAttributes {
        _name: name,
        _unicode: unicode,
        object_attributes,
    })
}

/// Combine [`super::nt_passthrough_respelling`] with the containment guard and
/// the `OBJECT_ATTRIBUTES` substitution, for the two open hooks.
///
/// # Safety
///
/// Same contract as [`respell_object_attributes`].
unsafe fn respelled_passthrough_for_open(
    oa: *const OBJECT_ATTRIBUTES,
    raw_path: &str,
    create_options: u32,
) -> Option<RespelledObjectAttributes> {
    // Cheapest check first: two bitwise ANDs reject the majority of callers
    // before any string work happens.
    if !open_cannot_yield_directory_handle(create_options) {
        return None;
    }
    let respelled = super::nt_passthrough_respelling(raw_path)?;
    // SAFETY: forwarded from this function's own contract.
    unsafe { respell_object_attributes(oa, &respelled) }
}

/// Convert NT DesiredAccess + CreateDisposition + CreateOptions to the
/// POSIX flags the daemon's `FdOpen` handler understands.
pub(crate) fn nt_to_posix_flags(
    desired_access: u32,
    create_disposition: u32,
    create_options: u32,
) -> u32 {
    // Derive an access mode.
    //
    // "wants_write" must include the attribute / EA / DAC /
    // ownership / delete bits — NOT just the data-write bits.
    // Concrete callers that depend on this:
    //
    //   * MSYS2/cygwin `chmod()` opens the file with
    //     `DesiredAccess = FILE_WRITE_ATTRIBUTES` (0x100) alone and
    //     then issues `NtSetInformationFile(FileBasicInformation)`
    //     to flip the FILE_ATTRIBUTE_READONLY bit.  Treating that
    //     open as read-only made the kernel-direct
    //     `SetInformationFile` fail with STATUS_ACCESS_DENIED — git
    //     surfaced this as "error: chmod on .git/config.lock failed:
    //     Permission denied".  See commit hash of this fix.
    //   * Native Win32 `SetFileSecurity` /
    //     `SetNamedSecurityInfo` flows that open with WRITE_DAC /
    //     WRITE_OWNER alone.
    //   * Delete-on-close callers that open with `DELETE` alone
    //     (no FILE_WRITE_DATA) and then issue
    //     `NtSetInformationFile(FileDispositionInformation)`.
    const WRITE_ACCESS_MASK: u32 = GENERIC_WRITE
        | FILE_WRITE_DATA
        | FILE_APPEND_DATA
        | FILE_WRITE_ATTRIBUTES
        | FILE_WRITE_EA
        | DELETE_ACCESS
        | WRITE_DAC
        | WRITE_OWNER;
    let wants_read = (desired_access & (GENERIC_READ | FILE_READ_DATA)) != 0 || desired_access == 0;
    let wants_write = (desired_access & WRITE_ACCESS_MASK) != 0;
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

    // FILE_DELETE_ON_CLOSE is not expressible in POSIX flags: the daemon's
    // open does not carry it, and `nt_fd_open_via_daemon` marks the
    // registered handle delete-on-close instead.
    let _ = create_options & FILE_NON_DIRECTORY_FILE;

    // FILE_DIRECTORY_FILE: caller wants a directory.  Without this bit
    // the daemon's `fd_open_windows_resolve` would materialise the upper-
    // layer entry as a regular file (`std::fs::File::create`), so e.g.
    // `git clone` creating `csources_v3/.git` would end up with a plain
    // file named `.git` and every subsequent stat / readdir fails with
    // EINVAL.  Pass this through as O_DIRECTORY so the daemon creates
    // a real directory in the backstore.  Value matches Linux fcntl.h
    // (0200000 octal = 0x10000) — kept in sync with
    // `agentharborfs_core::platform::O_DIRECTORY`.
    const O_DIRECTORY_LINUX: u32 = 0o0200000;
    let directory_flag = if (create_options & FILE_DIRECTORY_FILE) != 0 {
        O_DIRECTORY_LINUX
    } else {
        0
    };

    // FILE_OPEN_REPARSE_POINT: the caller opens a link itself (Windows-
    // Sandbox-Transparency M2) — the daemon then serves the link node's
    // placeholder and reports its reparse tag.
    let nofollow = if (create_options & FILE_OPEN_REPARSE_POINT) != 0 {
        O_NOFOLLOW
    } else {
        0
    };

    access | creation | directory_flag | nofollow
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
/// configured (no AGENTHARBORFS_INTERPOSE_PIPE / WORKDIR) — the caller must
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
/// Returns `Some(status)` when the hook must report that NTSTATUS, or
/// `None` when `fd_open` declined forwarding for this one file
/// (`FORWARDING_UNAVAILABLE`) **and** the KBP mount is verifiably
/// reachable — in which case the caller passes the original call through
/// to the next hook / real ntdll, which resolves into the AgentHarborFS
/// branch via the §5.8 device map rather than onto the host.  Specified
/// by `AgentHarborFS-Core.md` § "Per-file fallback (KBP only, never real
/// syscalls)"; asserted by `AgentHarborFS-Core-Testing.md` T8.  The
/// fail-closed gate lives in `super::kbp_fallback`.
/// Whether an open's `OBJECT_ATTRIBUTES` ask for an inheritable HANDLE
/// (`OBJ_INHERIT`, `0x2`; `InitializeObjectAttributes` in `ntdef.h`,
/// <https://learn.microsoft.com/windows/win32/api/ntdef/nf-ntdef-initializeobjectattributes>).
fn object_attributes_inherit(attributes: *const OBJECT_ATTRIBUTES) -> bool {
    const OBJ_INHERIT_: u32 = 0x2;
    // SAFETY: a non-null pointer is the caller's `OBJECT_ATTRIBUTES`.
    !attributes.is_null() && unsafe { (*attributes).Attributes } & OBJ_INHERIT_ != 0
}

unsafe fn nt_fd_open_via_daemon(
    api: &'static str,
    raw_path: &str,
    file_handle: *mut HANDLE,
    iosb: *mut IO_STATUS_BLOCK,
    abs_path: &str,
    desired_access: u32,
    create_disposition: u32,
    create_options: u32,
    inherit: bool,
    file_attributes: u32,
) -> Option<NTSTATUS> {
    if file_handle.is_null() {
        log_hook_str(
            api,
            Some(raw_path),
            Some(abs_path),
            "FdOpen",
            Outcome::Error(STATUS_INVALID_PARAMETER as u32),
        );
        write_iosb(iosb, STATUS_INVALID_PARAMETER, 0);
        return Some(STATUS_INVALID_PARAMETER);
    }

    let posix_flags = nt_to_posix_flags(desired_access, create_disposition, create_options);
    // What the caller asked for beyond the POSIX flags: the daemon opens the
    // object's copy with it, so the file system decides what it decides on
    // the host — a read-only file refuses a data write, a hidden one an
    // overwrite that does not name it (`Local-Sandboxing-on-Windows.md`
    // § 1.2).
    let request = Request::fd_open_windows(
        abs_path.to_string(),
        posix_flags,
        0o644,
        agentharborfs_proto::messages::WindowsOpen {
            desired_access,
            file_attributes,
            create_disposition,
        },
    );
    match send_daemon_request(request) {
        Some(Ok(Response::FdOpenWindows(resp))) => {
            if super::hooks::opens_a_directory_as_a_file(
                &resp,
                (create_options & FILE_NON_DIRECTORY_FILE) != 0,
            ) {
                super::hooks::release_forwarded_open(&resp);
                log_hook_str(
                    api,
                    Some(raw_path),
                    Some(abs_path),
                    "FdOpen",
                    Outcome::Error(STATUS_FILE_IS_A_DIRECTORY as u32),
                );
                write_iosb(iosb, STATUS_FILE_IS_A_DIRECTORY, 0);
                return Some(STATUS_FILE_IS_A_DIRECTORY);
            }
            let handle = resp.handle as usize as HANDLE;
            unsafe {
                *file_handle = handle;
            }
            // M3.6: register the daemon-proxied HANDLE so the
            // handle-based NT-API hooks can route operations on it
            // back through the daemon.  Use Directory kind when the
            // CreateOptions indicate a directory open; otherwise File.
            // M3.7: thread the daemon-side fd_id (the dir-stream
            // HandleId for directory opens, 0 for file opens) into
            // the map so `NtQueryDirectoryFile{,Ex}` can route through
            // `Request::DirRead { handle: fd_id }` (which applies
            // upper/lower merge + whiteout filtering) instead of
            // passing through to the kernel on the backing-store
            // HANDLE.  The daemon's `windows_fd_open` allocates the
            // dir stream when it detects the backstore path is a
            // directory; see `daemon.rs::windows_fd_open` step 6.
            super::hooks::record_forwarded_open(
                api,
                handle,
                abs_path,
                super::hooks::ForwardedOpen {
                    directory_requested: (create_options & FILE_DIRECTORY_FILE) != 0,
                    inherit,
                    delete_on_close: (create_options & FILE_DELETE_ON_CLOSE) != 0,
                },
                &resp,
            );
            // What the open did, as the host reports it: the daemon says
            // whether it made the file (`nt_open_information`).
            write_iosb(
                iosb,
                STATUS_SUCCESS,
                nt_open_information(create_disposition, resp.created),
            );
            log_hook_str(api, Some(raw_path), Some(abs_path), "FdOpen", Outcome::Ok);
            Some(STATUS_SUCCESS)
        }
        Some(Ok(ref resp @ Response::Error(_))) => {
            // `FORWARDING_UNAVAILABLE`: the specified per-file fallback
            // is to open this file through the mounted volume.  Only
            // legal when the device map is verifiably live; otherwise
            // fail closed with the (distinct, diagnosable)
            // STATUS_NOT_SUPPORTED this errno maps to.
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
                let status = daemon_error_to_ntstatus(resp);
                log_hook_str(
                    api,
                    Some(raw_path),
                    Some(abs_path),
                    "KbpFallbackUnavailable",
                    Outcome::Error(status as u32),
                );
                write_iosb(iosb, status, 0);
                return Some(status);
            }
            let status = daemon_error_to_ntstatus(resp);
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "FdOpen",
                Outcome::Error(status as u32),
            );
            write_iosb(iosb, status, 0);
            Some(status)
        }
        Some(Ok(_)) => {
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "FdOpen",
                Outcome::Error(STATUS_UNSUCCESSFUL as u32),
            );
            write_iosb(iosb, STATUS_UNSUCCESSFUL, 0);
            Some(STATUS_UNSUCCESSFUL)
        }
        Some(Err(_)) | None => {
            // Daemon unreachable / transport failure. Per AgentHarborFS.md
            // :127-134 we MUST NOT fall back to real ntdll — return an
            // error.
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "FdOpen",
                Outcome::Error(STATUS_DAEMON_UNREACHABLE as u32),
            );
            write_iosb(iosb, STATUS_DAEMON_UNREACHABLE, 0);
            Some(STATUS_DAEMON_UNREACHABLE)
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
    ) -> NTSTATUS => agentharborfs_NtCreateFile {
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

        // An open that follows links, of a host link below a writable
        // carve-out, reaches the link's target: classify it there
        // (Windows-Sandbox-Transparency M3).  A pass-through still hands the
        // kernel the caller's own spelling, which it follows to the same
        // object.
        let raw_path = follow_final_link_for_open(raw_path, CreateOptions);

        // Milestone M3 (spec §5.2 row 5, `Blacklisted`): deny access to
        // any path under a configured blacklist root BEFORE the
        // workspace_absolute check.  This has to run at the shim layer
        // because blacklist paths typically sit OUTSIDE the workspace
        // and would otherwise fall through to real NTFS via `call_next!`
        // in the passthrough branch below, leaking the target's
        // contents through the agent's read hook (see the failing
        // integration test `blacklisted_path_denies_read_and_does_not_leak_contents`
        // in `crates/ah-cli/tests/sandbox_path_classes.rs`).
        if super::is_blacklisted(&raw_path) {
            log_hook_str("NtCreateFile", Some(&raw_path), None, "blacklisted", Outcome::Error(STATUS_ACCESS_DENIED as u32));
            write_iosb(IoStatusBlock, STATUS_ACCESS_DENIED, 0);
            return STATUS_ACCESS_DENIED;
        }

        let abs_path = match super::workspace_absolute(&raw_path) {
            Some(p) => p,
            None => {
                // Spec §5.2 row 2 (`OverlayBackedCache`): `--overlay`
                // paths sit OUTSIDE the workspace by design but must
                // route through the daemon so reads see the host
                // cache and writes copy-up into the session backstore.
                // This branch fires BEFORE the M4 write-deny below so
                // the deny never rejects an overlay-cache write, and
                // BEFORE the passthrough fallback so overlay-cache
                // reads don't reach real NTFS (which would miss any
                // previous overlay write on the same path).  The
                // daemon's `fd_open_windows_resolve` implements the
                // per-category read/write policy — see
                // `milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org`
                // M2.
                if super::is_overlay_cache(&raw_path) {
                    if let Some(abs) = super::canonicalize_for_daemon(&raw_path) {
                        return match nt_fd_open_via_daemon(
                            "NtCreateFile", &raw_path,
                            FileHandle, IoStatusBlock, &abs,
                            DesiredAccess, CreateDisposition, CreateOptions,
                            object_attributes_inherit(ObjectAttributes),
                            FileAttributes,
                        ) {
                            Some(status) => status,
                            None => stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes, IoStatusBlock,
                    AllocationSize, FileAttributes, ShareAccess, CreateDisposition,
                    CreateOptions, EaBuffer, EaLength
                ),
                        };
                    }
                }

                // Milestone M4 (spec §5.2 row 3, `ReadOnlyPassthrough`):
                // deny WRITES to paths that resolve to a real filesystem
                // target OUTSIDE the workspace.  Reads must still succeed
                // (that's the whole point of read-only passthrough), so
                // we look at DesiredAccess + CreateDisposition and only
                // fire on writes.
                //
                // Carveouts (`--mount-rw`) are the sanctioned outside-
                // workspace-write path; they're EXEMPTED here so the
                // shim's existing passthrough branch below can hand the
                // write to real NTFS.
                //
                // `is_outside_workspace_fs_path` is DISJOINT from
                // `nt_should_skip_path` (already ran above) and
                // `is_blacklisted` (also ran above): it returns true
                // only for real drive-letter/UNC paths outside the
                // workspace root — NT device / named-pipe / reserved-
                // console names return false and pass through.
                //
                // See the failing integration test
                // `readonly_passthrough_reads_succeed_writes_denied`
                // in `crates/ah-cli/tests/sandbox_path_classes.rs`.
                if super::is_outside_workspace_fs_path(&raw_path)
                    && !super::is_carveout(&raw_path)
                    // `mkdir -p` into the workspace walks its ancestors
                    // (the drive root, then each parent) with
                    // FILE_CREATE + FILE_DIRECTORY_FILE.  Those all
                    // exist, so the real call answers
                    // STATUS_OBJECT_NAME_COLLISION and the recursive
                    // mkdir continues; denying them instead breaks every
                    // `mkdir -p` / `create_dir_all` that targets the
                    // workspace.  Nothing can be created here - the
                    // workspace root exists, hence so does every
                    // ancestor.  See `is_workspace_ancestor_dir`.
                    && !super::is_workspace_ancestor_dir(&raw_path)
                {
                    let disposition_writes = nt_disposition_forces_write(CreateDisposition);
                    let access_writes = (DesiredAccess & M4_WRITE_ACCESS_MASK) != 0;
                    if disposition_writes || access_writes {
                        // An EXCLUSIVE create (`FILE_CREATE`) against a
                        // target that already exists creates nothing —
                        // the real API answers
                        // STATUS_OBJECT_NAME_COLLISION and leaves the
                        // host untouched, so read-only passthrough must
                        // answer the same.  This is the NT-level twin of
                        // the `CreateDirectoryW` case: Cygwin/MSYS
                        // `mkdir -p` issues FILE_CREATE +
                        // FILE_DIRECTORY_FILE for every component of the
                        // target path, and a spurious ACCESS_DENIED on
                        // the first pre-existing component aborts the
                        // whole walk.  Only FILE_CREATE gets this
                        // treatment: FILE_SUPERSEDE / FILE_OVERWRITE{,_IF}
                        // and plain write access DO mutate an existing
                        // object, so those keep the deny.  See
                        // `super::host_path_exists`.
                        if (CreateDisposition & 0xF) == FILE_CREATE
                            && super::host_path_exists(&raw_path)
                        {
                            log_hook_str(
                                "NtCreateFile",
                                Some(&raw_path),
                                None,
                                "ro-passthrough-exists",
                                Outcome::Error(STATUS_OBJECT_NAME_COLLISION as u32),
                            );
                            write_iosb(IoStatusBlock, STATUS_OBJECT_NAME_COLLISION, 0);
                            return STATUS_OBJECT_NAME_COLLISION;
                        }
                        log_hook_str(
                            "NtCreateFile",
                            Some(&raw_path),
                            None,
                            "ro-passthrough-write-deny",
                            Outcome::Error(STATUS_ACCESS_DENIED as u32),
                        );
                        write_iosb(IoStatusBlock, STATUS_ACCESS_DENIED, 0);
                        return STATUS_ACCESS_DENIED;
                    }
                }

                // Out-of-scope path (and not an M4 write-deny). Pass
                // through — the shim only mediates the workspace.
                //
                // Spec §5.2 row 3 (`ReadOnlyPassthrough`): hand the real
                // syscall a spelling that does NOT resolve through this
                // process's DOS device map, so a read the sandbox has
                // decided not to mediate costs one NTFS open instead of a
                // WinFsp round-trip through the session branch.  See
                // `super::nt_passthrough_respelling` for the mechanism and
                // for why this cannot weaken the write-deny that just ran.
                if let Some(respelled) = unsafe {
                    respelled_passthrough_for_open(ObjectAttributes, &raw_path, CreateOptions)
                } {
                    log_hook_str("NtCreateFile", Some(&raw_path), None, "passthrough-respelled", Outcome::Ok);
                    return stackable_hooks::call_next!(
                        FileHandle, DesiredAccess,
                        &respelled.object_attributes as *const OBJECT_ATTRIBUTES,
                        IoStatusBlock,
                        AllocationSize, FileAttributes, ShareAccess, CreateDisposition,
                        CreateOptions, EaBuffer, EaLength
                    );
                }
                log_hook_str("NtCreateFile", Some(&raw_path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes, IoStatusBlock,
                    AllocationSize, FileAttributes, ShareAccess, CreateDisposition,
                    CreateOptions, EaBuffer, EaLength
                );
            }
        };

        let _ = (AllocationSize, ShareAccess, EaBuffer, EaLength);

        match nt_fd_open_via_daemon(
            "NtCreateFile", &raw_path,
            FileHandle, IoStatusBlock, &abs_path,
            DesiredAccess, CreateDisposition, CreateOptions,
            object_attributes_inherit(ObjectAttributes),
            FileAttributes,
        ) {
            Some(status) => status,
            None => stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes, IoStatusBlock,
                    AllocationSize, FileAttributes, ShareAccess, CreateDisposition,
                    CreateOptions, EaBuffer, EaLength
                ),
        }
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
    ) -> NTSTATUS => agentharborfs_NtOpenFile {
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

        // See `NtCreateFile`: a carve-out link is classified by its target.
        let raw_path = follow_final_link_for_open(raw_path, OpenOptions);

        // Milestone M3: see `NtCreateFile` above for rationale.  Same
        // early deny before workspace_absolute so paths OUTSIDE the
        // workspace can be blacklisted.
        if super::is_blacklisted(&raw_path) {
            log_hook_str("NtOpenFile", Some(&raw_path), None, "blacklisted", Outcome::Error(STATUS_ACCESS_DENIED as u32));
            write_iosb(IoStatusBlock, STATUS_ACCESS_DENIED, 0);
            return STATUS_ACCESS_DENIED;
        }

        let abs_path = match super::workspace_absolute(&raw_path) {
            Some(p) => p,
            None => {
                // Spec §5.2 row 2 (`OverlayBackedCache`): reroute
                // overlay-cache opens through the daemon so reads see
                // any prior copy-up in the session upper AND writes
                // never touch the host cache.  See the corresponding
                // branch in `NtCreateFile` above for the full rationale
                // and the M2 milestone reference.
                if super::is_overlay_cache(&raw_path) {
                    if let Some(abs) = super::canonicalize_for_daemon(&raw_path) {
                        // NtOpenFile is by definition open-existing (no
                        // creation), so hand FILE_OPEN to the daemon
                        // path resolver — same convention the workspace
                        // branch below uses.
                        return match nt_fd_open_via_daemon(
                            "NtOpenFile", &raw_path,
                            FileHandle, IoStatusBlock, &abs,
                            DesiredAccess, FILE_OPEN, OpenOptions,
                            object_attributes_inherit(ObjectAttributes),
                            0,
                        ) {
                            Some(status) => status,
                            None => stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes,
                    IoStatusBlock, ShareAccess, OpenOptions
                ),
                        };
                    }
                }

                // Milestone M4: same write-deny as `NtCreateFile`.
                // `NtOpenFile` has no `CreateDisposition` (open-existing
                // by definition), so only the DesiredAccess mask
                // matters — write intent means deny outside the
                // workspace unless the target is a carveout.
                if super::is_outside_workspace_fs_path(&raw_path)
                    && !super::is_carveout(&raw_path)
                    // `mkdir -p` into the workspace walks its ancestors
                    // (the drive root, then each parent) with
                    // FILE_CREATE + FILE_DIRECTORY_FILE.  Those all
                    // exist, so the real call answers
                    // STATUS_OBJECT_NAME_COLLISION and the recursive
                    // mkdir continues; denying them instead breaks every
                    // `mkdir -p` / `create_dir_all` that targets the
                    // workspace.  Nothing can be created here - the
                    // workspace root exists, hence so does every
                    // ancestor.  See `is_workspace_ancestor_dir`.
                    && !super::is_workspace_ancestor_dir(&raw_path)
                    && (DesiredAccess & M4_WRITE_ACCESS_MASK) != 0
                {
                    log_hook_str(
                        "NtOpenFile",
                        Some(&raw_path),
                        None,
                        "ro-passthrough-write-deny",
                        Outcome::Error(STATUS_ACCESS_DENIED as u32),
                    );
                    write_iosb(IoStatusBlock, STATUS_ACCESS_DENIED, 0);
                    return STATUS_ACCESS_DENIED;
                }

                // Spec §5.2 row 3 (`ReadOnlyPassthrough`): see the identical
                // branch in `NtCreateFile` above.  `NtOpenFile`'s
                // `OpenOptions` carries the same `FILE_{NON_,}DIRECTORY_FILE`
                // bits `CreateOptions` does, so the containment guard is the
                // same predicate.
                if let Some(respelled) = unsafe {
                    respelled_passthrough_for_open(ObjectAttributes, &raw_path, OpenOptions)
                } {
                    log_hook_str("NtOpenFile", Some(&raw_path), None, "passthrough-respelled", Outcome::Ok);
                    return stackable_hooks::call_next!(
                        FileHandle, DesiredAccess,
                        &respelled.object_attributes as *const OBJECT_ATTRIBUTES,
                        IoStatusBlock, ShareAccess, OpenOptions
                    );
                }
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
        match nt_fd_open_via_daemon(
            "NtOpenFile", &raw_path,
            FileHandle, IoStatusBlock, &abs_path,
            DesiredAccess, FILE_OPEN, OpenOptions,
            object_attributes_inherit(ObjectAttributes),
            0,
        ) {
            Some(status) => status,
            None => stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes,
                    IoStatusBlock, ShareAccess, OpenOptions
                ),
        }
    }
}

/// Shared core for the two attribute-query hooks. Returns
/// `(NTSTATUS, Option<(StatData, attributes, metadata)>)` — on success the
/// stat snapshot, the object's attributes and what an open of it reports of
/// its size and times, as the daemon reports them
/// (`LstatResponse::file_attributes`, `LstatResponse::windows`), are in the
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
) -> (
    NTSTATUS,
    Option<(
        agentharborfs_proto::messages::StatData,
        u32,
        Option<agentharborfs_proto::messages::WindowsMetadata>,
    )>,
) {
    // `lstat`: like NTFS, the attribute queries describe a link itself, not
    // its target (Windows-Sandbox-Transparency M2).
    let request = Request::lstat(abs_path.to_string());
    match send_daemon_request(request) {
        Some(Ok(Response::Lstat(stat_resp))) => {
            log_hook_str(api, Some(raw_path), Some(abs_path), "Stat", Outcome::Ok);
            (
                STATUS_SUCCESS,
                Some((stat_resp.stat, stat_resp.file_attributes, stat_resp.windows)),
            )
        }
        Some(Ok(ref resp @ Response::Error(_))) => {
            let status = daemon_error_to_ntstatus(resp);
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "Stat",
                Outcome::Error(status as u32),
            );
            (status, None)
        }
        Some(Ok(_)) => {
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "Stat",
                Outcome::Error(STATUS_UNSUCCESSFUL as u32),
            );
            (STATUS_UNSUCCESSFUL, None)
        }
        Some(Err(_)) | None => {
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "Stat",
                Outcome::Error(STATUS_DAEMON_UNREACHABLE as u32),
            );
            (STATUS_DAEMON_UNREACHABLE, None)
        }
    }
}

/// Populate a `FILE_BASIC_INFORMATION` with what an open of the object
/// reports (`super::object_metadata::queried`).
fn fill_basic_info(
    out: &mut FILE_BASIC_INFORMATION,
    reported: &agentharborfs_proto::messages::WindowsMetadata,
    file_attributes: u32,
) {
    out.CreationTime = reported.creation_time as i64;
    out.LastAccessTime = reported.last_access_time as i64;
    out.LastWriteTime = reported.last_write_time as i64;
    out.ChangeTime = reported.change_time as i64;
    out.FileAttributes = file_attributes;
}

stackable_hooks::hook! {
    unsafe fn NtQueryAttributesFile(
        ObjectAttributes: *const OBJECT_ATTRIBUTES,
        FileInformation: *mut FILE_BASIC_INFORMATION
    ) -> NTSTATUS => agentharborfs_NtQueryAttributesFile {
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
                // Spec §5.2 row 3 (`ReadOnlyPassthrough`): respell so the
                // metadata probe reaches NTFS directly.  No containment guard
                // is needed here — an attribute query returns no HANDLE at
                // all, so it cannot produce a `RootDirectory` anchor.  This
                // hook is a large share of a build's syscall count: every
                // `stat`, every `-I` include-path probe and every `access()`
                // lands here.
                if let Some(respelled) = super::nt_passthrough_respelling(&raw_path)
                    .and_then(|s| unsafe { respell_object_attributes(ObjectAttributes, &s) })
                {
                    log_hook_str("NtQueryAttributesFile", Some(&raw_path), None, "passthrough-respelled", Outcome::Ok);
                    return stackable_hooks::call_next!(
                        &respelled.object_attributes as *const OBJECT_ATTRIBUTES,
                        FileInformation
                    );
                }
                log_hook_str("NtQueryAttributesFile", Some(&raw_path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(ObjectAttributes, FileInformation);
            }
        };

        if FileInformation.is_null() {
            log_hook_str("NtQueryAttributesFile", Some(&raw_path), Some(&abs_path), "Stat", Outcome::Error(STATUS_INVALID_PARAMETER as u32));
            return STATUS_INVALID_PARAMETER;
        }

        let (status, maybe_stat) = nt_query_attrs_via_daemon("NtQueryAttributesFile", &raw_path, &abs_path);
        if let Some((stat, attributes, windows)) = maybe_stat {
            let file_attributes = super::links::file_attributes_for(&stat, &abs_path, attributes);
            let reported = super::object_metadata::queried(&stat, windows);
            unsafe { fill_basic_info(&mut *FileInformation, &reported, file_attributes); }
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
    ) -> NTSTATUS => agentharborfs_NtQueryFullAttributesFile {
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
                // Spec §5.2 row 3 (`ReadOnlyPassthrough`): as in
                // `NtQueryAttributesFile` above — no HANDLE is produced, so no
                // containment guard applies.  `GetFileAttributesW` lowers to
                // this entry point, which makes it the busiest metadata hook
                // in the shim.
                if let Some(respelled) = super::nt_passthrough_respelling(&raw_path)
                    .and_then(|s| unsafe { respell_object_attributes(ObjectAttributes, &s) })
                {
                    log_hook_str("NtQueryFullAttributesFile", Some(&raw_path), None, "passthrough-respelled", Outcome::Ok);
                    return stackable_hooks::call_next!(
                        &respelled.object_attributes as *const OBJECT_ATTRIBUTES,
                        FileInformation
                    );
                }
                log_hook_str("NtQueryFullAttributesFile", Some(&raw_path), None, "passthrough", Outcome::Ok);
                return stackable_hooks::call_next!(ObjectAttributes, FileInformation);
            }
        };

        if FileInformation.is_null() {
            log_hook_str("NtQueryFullAttributesFile", Some(&raw_path), Some(&abs_path), "Stat", Outcome::Error(STATUS_INVALID_PARAMETER as u32));
            return STATUS_INVALID_PARAMETER;
        }

        let (status, maybe_stat) = nt_query_attrs_via_daemon("NtQueryFullAttributesFile", &raw_path, &abs_path);
        if let Some((stat, attributes, windows)) = maybe_stat {
            let file_attributes = super::links::file_attributes_for(&stat, &abs_path, attributes);
            // What an open of the object reports, a link no size of its
            // own (§ 5.8 "File size and times"; `object_metadata`).
            let reported = super::object_metadata::queried(&stat, windows);
            unsafe {
                let out = &mut *FileInformation;
                out.CreationTime = reported.creation_time as i64;
                out.LastAccessTime = reported.last_access_time as i64;
                out.LastWriteTime = reported.last_write_time as i64;
                out.ChangeTime = reported.change_time as i64;
                out.EndOfFile = reported.size as i64;
                out.AllocationSize = reported.allocation_size as i64;
                out.FileAttributes = file_attributes;
            }
            STATUS_SUCCESS
        } else {
            status
        }
    }
}

/// `STATUS_INFO_LENGTH_MISMATCH`: what the host answers a query by name
/// whose buffer is shorter than its class's reply (measured on Windows 11
/// 26200, before it looks the name up).
const STATUS_INFO_LENGTH_MISMATCH_BY_NAME: NTSTATUS = 0xC000_0004_u32 as i32;
/// `STATUS_ACCESS_VIOLATION`: a buffer the kernel could not write.
const STATUS_ACCESS_VIOLATION: NTSTATUS = 0xC000_0005_u32 as i32;

/// The answer to a query by name of the workspace object at `abs_path`, in
/// information class `class` (whose reply is `out.len()` bytes): the daemon
/// looks it up as a path query does and gives the host's answer for the
/// host object behind it (`Request::StatByName`), and the overlay's
/// identity, attributes and link tag go into it (`super::by_name`). `api`
/// names the hook asking, for the log.
fn query_by_name_via_daemon(
    api: &'static str,
    raw_path: &str,
    abs_path: &str,
    class: u32,
    out: &mut [u8],
) -> NTSTATUS {
    let request = Request::stat_by_name(abs_path.to_string(), class, out.len() as u32);
    match send_daemon_request(request) {
        Some(Ok(Response::StatByName(answer))) => {
            let (attributes, reparse_tag) = if answer.link_kind != 0 {
                (
                    super::links::link_file_attributes(answer.link_kind),
                    agentharborfs_proto::messages::reparse_tag_for_link_kind(answer.link_kind),
                )
            } else {
                let is_dir = answer.stat.st_mode & 0o170000 == 0o040000;
                (
                    super::links::object_attributes(is_dir, answer.file_attributes),
                    0,
                )
            };
            super::by_name::fill_reply(
                class,
                &super::by_name::ByNameAnswer {
                    stat: &answer.stat,
                    attributes,
                    reparse_tag,
                    file_index: answer.file_index,
                    host_reply: &answer.host_reply,
                    host_reply_is_object: answer.host_reply_is_object,
                },
                out,
            );
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "StatByName",
                Outcome::Ok,
            );
            STATUS_SUCCESS
        }
        Some(Ok(ref resp @ Response::Error(_))) => {
            let status = daemon_error_to_ntstatus(resp);
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "StatByName",
                Outcome::Error(status as u32),
            );
            status
        }
        Some(Ok(_)) => {
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "StatByName",
                Outcome::Error(STATUS_UNSUCCESSFUL as u32),
            );
            STATUS_UNSUCCESSFUL
        }
        Some(Err(_)) | None => {
            log_hook_str(
                api,
                Some(raw_path),
                Some(abs_path),
                "StatByName",
                Outcome::Error(STATUS_DAEMON_UNREACHABLE as u32),
            );
            STATUS_DAEMON_UNREACHABLE
        }
    }
}

/// Answer a query of `class` on `handle` that the volume serving the handle
/// declined (`status`), when the AgentHarborFS volume serves it for a drive
/// the § 5.8 map redirects: a carve-out's object, a host object beside the
/// workspace — anything an open reached through the map rather than as a
/// forwarded handle (`super::volume_info::branch_view_path_of_handle`). The
/// WinFsp driver implements none of `FileStatInformation`,
/// `FileStatLxInformation`, `FileCaseSensitiveInformation`,
/// `FileStatBasicInformation` and `FileIdInformation` and answers each
/// `STATUS_INVALID_PARAMETER`, where the host answers them (agent-harbor-pm
/// `issues/2026-10-08-a-handle-on-a-carve-out-file-fails-the-stat-information-classes.md`).
/// The answer is the host's to the class that holds it
/// (`super::by_name::handle_class_by_name`; `FileIdInformation` is read from
/// `FileStatBasicInformation`), about the object the handle is open on
/// ([`declined_class_reply`]).
///
/// The I/O manager has already done the call's own checks — the class's
/// access (`FileStatLxInformation` needs `FILE_READ_EA`) and its minimum
/// buffer — so only a declining status is answered. What cannot be answered
/// keeps the volume's status.
///
/// # Safety
/// `iosb` and `info` (`length` bytes) are the caller's, as the kernel took them.
unsafe fn answer_declined_class(
    handle: HANDLE,
    iosb: *mut IO_STATUS_BLOCK,
    info: *mut core::ffi::c_void,
    length: u32,
    class: u32,
    status: NTSTATUS,
) -> NTSTATUS {
    let Some((by_name_class, size)) = super::by_name::handle_class_by_name(class) else {
        return status;
    };
    if !super::volume_info::serving_volume_declined(status)
        || info.is_null()
        || iosb.is_null()
        || (length as usize) < size
    {
        return status;
    }
    // A handle the AgentHarborFS volume serves, named by the path it was
    // opened by; the adapter's device control is sent to no other.
    let Some(path) = super::volume_info::branch_view_path_of_handle(handle) else {
        return status;
    };
    let Some(answer) = declined_class_reply(handle, &path, by_name_class) else {
        return status;
    };
    let reply = super::by_name::handle_reply_from_by_name(class, &answer);
    let returned = reply.len().min(size);
    // SAFETY: the caller's buffer is `length >= size` bytes and its
    // IO_STATUS_BLOCK the caller's, both as the kernel accepted them.
    unsafe {
        std::ptr::copy_nonoverlapping(reply.as_ptr(), info as *mut u8, returned);
        write_iosb(iosb, STATUS_SUCCESS, returned);
    }
    STATUS_SUCCESS
}

/// The reply of the stat class `class` for the object `handle` is open on —
/// a handle the AgentHarborFS volume serves, opened by the drive-letter path
/// `path` — or `None` when neither source below can give it:
///
/// 1. the host's reply about that very object, which the WinFsp adapter asks
///    of the host handle it holds on it (`super::handle_query::query_class`,
///    sent on `handle` itself), with the attributes and reparse tag the
///    volume reports for the handle put into it
///    (`super::by_name::fill_handle_reply`). It answers whatever has become
///    of the object's name since the open — a delete pending on it, a delete
///    with POSIX semantics that took the name, a rename on the host past the
///    volume, another object made at the name — as the host's handle does;
/// 2. where the adapter holds no host handle on the object
///    (`STATUS_INVALID_DEVICE_REQUEST`: an object of the branch, whose opens
///    the shim forwards but for the rare one the volume serves), the query
///    **by name** of `path` through the daemon, outside the map, with the
///    overlay's rules, as for `NtQueryInformationByName` (on the host a
///    handle's reply and the query by name's are the same bytes) — which can
///    answer only while the object still has that name.
fn declined_class_reply(handle: HANDLE, path: &str, class: u32) -> Option<Vec<u8>> {
    const API: &str = "NtQueryInformationFile";
    let size = super::by_name::reply_size(class)?;
    let mut out = vec![0u8; size];
    match super::handle_query::query_class(handle, class, size) {
        Ok(host_reply) if host_reply.len() == size => {
            let (attributes, reparse_tag) = super::handle_query::attribute_tag(handle)?;
            super::by_name::fill_handle_reply(
                class,
                &host_reply,
                attributes,
                reparse_tag,
                &mut out,
            );
            log_hook_str(API, Some(path), None, "HandleQuery", Outcome::Ok);
            return Some(out);
        }
        Err(status) if status == super::error_map::STATUS_INVALID_DEVICE_REQUEST => {}
        answer => {
            // The host could not answer about the object (or answered short).
            let status = answer.err().unwrap_or(STATUS_INFO_LENGTH_MISMATCH_BY_NAME);
            log_hook_str(
                API,
                Some(path),
                None,
                "HandleQuery",
                Outcome::Error(status as u32),
            );
            return None;
        }
    }
    // The workspace's own objects are the overlay's (a handle the volume
    // serves for one is rare: the shim forwards their opens); every other
    // path is a host object, named past the links on its way as a query by
    // name of it is.
    let abs_path =
        super::workspace_absolute(path).or_else(|| super::canonicalize_for_daemon(path))?;
    (query_by_name_via_daemon(API, path, &abs_path, class, &mut out) >= 0).then_some(out)
}

// `NtQueryInformationByName`: a metadata query of a path, with no handle
// the caller sees (`super::by_name`). `kernelbase!GetFileInformationByName`
// is a wrapper whose only call is this one (disassembled on Windows 11
// 26200), and it runs from `call_next!` outside the re-entrancy guard, so
// hooking this layer covers it and a direct caller alike, each query once;
// a hook at both layers would answer a kernelbase query twice.
//
// A workspace path is answered from the daemon (route-or-fail, as
// `NtQueryFullAttributesFile` is), and so is a host path on a drive the
// § 5.8 map redirects, unless the session respells read-only passthrough
// past the map (§ 5.10), in which case the kernel answers it from the host
// volume; anything else goes to the kernel. No HANDLE is produced, so no
// containment guard applies. Until 2026-10-07 no hook existed: the kernel looked a workspace
// path up through the device map on the AgentHarborFS volume, which
// answered "not found", so Python's `os.stat` saw no workspace file
// (agent-harbor-pm
// `issues/2026-10-07-getfileinformationbyname-of-a-workspace-file-fails-not-found.md`).
stackable_hooks::hook! {
    unsafe fn NtQueryInformationByName(
        ObjectAttributes: *const OBJECT_ATTRIBUTES,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        FileInformation: *mut core::ffi::c_void,
        Length: u32,
        FileInformationClass: u32
    ) -> NTSTATUS => agentharborfs_NtQueryInformationByName {
        let raw_path = match object_attributes_path(ObjectAttributes) {
            Some(p) => p,
            None => return stackable_hooks::call_next!(
                ObjectAttributes, IoStatusBlock, FileInformation, Length, FileInformationClass
            ),
        };

        if nt_should_skip_path(&raw_path) {
            log_hook_str("NtQueryInformationByName", Some(&raw_path), None, "skip", Outcome::Ok);
            return stackable_hooks::call_next!(
                ObjectAttributes, IoStatusBlock, FileInformation, Length, FileInformationClass
            );
        }

        let abs_path = match super::workspace_absolute(&raw_path) {
            Some(p) => p,
            None => {
                if let Some(respelled) = super::nt_passthrough_respelling(&raw_path)
                    .and_then(|s| unsafe { respell_object_attributes(ObjectAttributes, &s) })
                {
                    log_hook_str("NtQueryInformationByName", Some(&raw_path), None, "passthrough-respelled", Outcome::Ok);
                    return stackable_hooks::call_next!(
                        &respelled.object_attributes as *const OBJECT_ATTRIBUTES,
                        IoStatusBlock, FileInformation, Length, FileInformationClass
                    );
                }
                // A host object on a drive the § 5.8 map redirects (a
                // carve-out, a read-only directory beside the workspace)
                // is reached by the kernel through the AgentHarborFS
                // volume, which does not implement these classes: the
                // daemon, outside the map, asks the host instead.
                match super::on_redirected_drive(&raw_path)
                    .then(|| super::canonicalize_for_daemon(&raw_path))
                    .flatten()
                {
                    Some(host_path) => host_path,
                    None => {
                        log_hook_str("NtQueryInformationByName", Some(&raw_path), None, "passthrough", Outcome::Ok);
                        return stackable_hooks::call_next!(
                            ObjectAttributes, IoStatusBlock, FileInformation, Length, FileInformationClass
                        );
                    }
                }
            }
        };

        // The call's own checks come before the lookup, as on the host: a
        // class it does not take, then a buffer too short for the class.
        let Some(size) = super::by_name::reply_size(FileInformationClass) else {
            log_hook_str("NtQueryInformationByName", Some(&raw_path), Some(&abs_path), "StatByName", Outcome::Error(STATUS_INVALID_PARAMETER as u32));
            return STATUS_INVALID_PARAMETER;
        };
        if (Length as usize) < size {
            log_hook_str("NtQueryInformationByName", Some(&raw_path), Some(&abs_path), "StatByName", Outcome::Error(STATUS_INFO_LENGTH_MISMATCH_BY_NAME as u32));
            return STATUS_INFO_LENGTH_MISMATCH_BY_NAME;
        }
        if FileInformation.is_null() || IoStatusBlock.is_null() {
            log_hook_str("NtQueryInformationByName", Some(&raw_path), Some(&abs_path), "StatByName", Outcome::Error(STATUS_ACCESS_VIOLATION as u32));
            return STATUS_ACCESS_VIOLATION;
        }

        let mut reply = vec![0u8; size];
        let status = query_by_name_via_daemon("NtQueryInformationByName", &raw_path, &abs_path, FileInformationClass, &mut reply);
        if status >= 0 {
            // SAFETY: the caller's buffer is `Length >= size` bytes, and the
            // IO_STATUS_BLOCK is the caller's.
            unsafe {
                std::ptr::copy_nonoverlapping(reply.as_ptr(), FileInformation as *mut u8, size);
                write_iosb(IoStatusBlock, STATUS_SUCCESS, size);
            }
        }
        status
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
    // CRITICAL: the offset of the `FileName` field in the C
    // `FILE_RENAME_INFORMATION` struct is NOT
    // `size_of::<FILE_RENAME_INFORMATION_HEADER>()` — Rust's `size_of`
    // includes trailing struct-alignment padding (4 bytes on x64), but
    // the kernel writes `FileName` immediately after `FileNameLength`.
    // The C layout on Windows x64:
    //   offset 0  : BOOLEAN ReplaceIfExists  (1 byte)
    //   offset 1  : 7 bytes padding (HANDLE alignment)
    //   offset 8  : HANDLE  RootDirectory    (8 bytes)
    //   offset 16 : DWORD   FileNameLength   (4 bytes)
    //   offset 20 : WCHAR   FileName[]       (FileNameLength bytes)
    // Using `size_of` would skip 4 bytes of the FileName.
    const FIELD_OFFSET_FILENAME: usize = 20;
    let header_size = FIELD_OFFSET_FILENAME;
    if (length as usize) < header_size {
        return None;
    }
    let header = unsafe { &*(buf as *const FILE_RENAME_INFORMATION_HEADER) };
    let name_len_bytes = header.FileNameLength as usize;
    if name_len_bytes == 0 {
        return Some(String::new());
    }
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

/// The Windows rename a `FILE_RENAME_INFORMATION` buffer asks for: its
/// `ReplaceIfExists` (a `BOOLEAN` at offset 0) for `FileRenameInformation`,
/// or its `Flags` (a `ULONG` at offset 0) for `FileRenameInformationEx`, of
/// which the daemon judges `FILE_RENAME_REPLACE_IF_EXISTS`,
/// `FILE_RENAME_POSIX_SEMANTICS` and `FILE_RENAME_IGNORE_READONLY_ATTRIBUTE`
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information>).
/// The Win32 `FILE_RENAME_INFO` of `FileRenameInfo` / `FileRenameInfoEx` has
/// the same layout. A buffer too short for the field asks for nothing.
///
/// Safety: `buf` is NULL or points to at least `length` readable bytes.
pub(crate) unsafe fn rename_info_request(
    buf: *const core::ffi::c_void,
    length: u32,
    ex: bool,
) -> WindowsRename {
    const KNOWN: u32 = WindowsRename::REPLACE_IF_EXISTS
        | WindowsRename::POSIX_SEMANTICS
        | WindowsRename::IGNORE_READONLY_ATTRIBUTE;
    if buf.is_null() {
        return WindowsRename::default();
    }
    if ex {
        if length < 4 {
            return WindowsRename::default();
        }
        // SAFETY: the caller's buffer holds at least 4 bytes.
        let flags = unsafe { std::ptr::read_unaligned(buf as *const u32) };
        WindowsRename::with_flags(flags & KNOWN)
    } else {
        if length < 1 {
            return WindowsRename::default();
        }
        // SAFETY: the caller's buffer holds at least 1 byte.
        let replace = unsafe { *(buf as *const u8) } != 0;
        WindowsRename::with_flags(if replace {
            WindowsRename::REPLACE_IF_EXISTS
        } else {
            0
        })
    }
}

stackable_hooks::hook! {
    unsafe fn NtSetInformationFile(
        FileHandle: HANDLE,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        FileInformation: *const core::ffi::c_void,
        Length: u32,
        FileInformationClass: u32
    ) -> NTSTATUS => agentharborfs_NtSetInformationFile {
        // M3.6 invariant: only daemon-proxied handles incur the
        // routing indirection.  Non-daemon handles → call_next!.
        let entry = match super::handle_map::get().lookup(FileHandle) {
            Some(e) => e,
            // A HANDLE another process passed to this one that the shim has
            // not met yet: a delete disposition set or cancelled through it
            // is the shared open's (`passed_handles`, "A delete belongs to
            // the open"), so it is resolved first, as the close hooks do.
            None if (FileInformationClass == file_info_class::FILE_DISPOSITION_INFORMATION
                || FileInformationClass == file_info_class::FILE_DISPOSITION_INFORMATION_EX)
                && super::hooks::resolve_unknown_handle_via_daemon(FileHandle) =>
            {
                match super::handle_map::get().lookup(FileHandle) {
                    Some(e) => e,
                    None => return stackable_hooks::call_next!(
                        FileHandle, IoStatusBlock, FileInformation, Length, FileInformationClass
                    ),
                }
            }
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
                let windows = unsafe {
                    rename_info_request(
                        FileInformation,
                        Length,
                        cls == file_info_class::FILE_RENAME_INFORMATION_EX,
                    )
                };
                let request =
                    Request::rename_windows(original_path.clone(), new_abs.clone(), windows);
                match send_daemon_request(request) {
                    Some(Ok(Response::Rename(_))) => {
                        // Update the HANDLE map's stored path so subsequent
                        // operations on the same HANDLE see the new path.
                        // `update_path` preserves the entry's fd_id and
                        // refcount — the daemon-side dir stream id is
                        // unaffected by a rename (the daemon keeps the
                        // same HandleId, just with the new path).
                        super::handle_map::get().update_path(
                            FileHandle,
                            std::ffi::OsString::from(&new_abs),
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
            // M3.9 (2026-05-27): we DEFER the daemon-side Unlink
            // until last-HANDLE-close, matching strict NT semantics.
            // At this Set... call site we (a) flip the FdState's
            // `pending_delete` flag in the HANDLE map (per-fd_id, so
            // every duplicate HANDLE sees the same flag), and
            // (b) call_next! to the kernel so its backing-store
            // FCB tracks delete-on-close as well — that's what makes
            // OTHER openers of the same backing-store path observe
            // STATUS_DELETE_PENDING per NT contract.
            //
            // The actual daemon Request::Unlink runs from
            // `agentharborfs_CloseHandle` / `agentharborfs_NtClose` when the
            // last HANDLE pointing at this fd_id closes AND
            // pending_delete is still set.  Before M3.9 we did the
            // unlink eagerly here — see the M3.9 milestone block in
            // milestones/AgentHarborFS/Windows-Interpose-Parity.milestones.org
            // for the rationale and the test that exercises cross-
            // HANDLE deferred deletion (the M3.6 eager dispatch was
            // observable as a deviation in shared-HANDLE scenarios).
            //
            // For FILE_DISPOSITION_INFORMATION_EX the DeleteFile flag
            // moves to bit 0 of a u32 `Flags` field
            // (FILE_DISPOSITION_FLAG_DELETE = 0x01); since u32 is
            // little-endian on Windows the LSB-of-first-byte
            // interpretation matches the simple-class layout.
            cls if cls == file_info_class::FILE_DISPOSITION_INFORMATION
                || cls == file_info_class::FILE_DISPOSITION_INFORMATION_EX => {
                // Read the DeleteFile bit (LSB of the first byte in
                // both layouts).
                let delete = if !FileInformation.is_null() && Length >= 1 {
                    unsafe { (*(FileInformation as *const u8)) & 0x01 != 0 }
                } else {
                    false
                };
                // A directory the session may not remove refuses the
                // disposition here, as NTFS refuses it at this call
                // (`check_delete_disposition`); the kernel would answer for
                // the directory's backstore copy, not for the session's
                // view. `FILE_DISPOSITION_FLAG_ON_CLOSE` asks for the
                // delete-on-close state instead, which is the kernel's to
                // accept or refuse, and judged at the close.
                const FILE_DISPOSITION_FLAG_ON_CLOSE: u32 = 0x08;
                let on_close = cls == file_info_class::FILE_DISPOSITION_INFORMATION_EX
                    && !FileInformation.is_null()
                    && Length >= 4
                    && unsafe { std::ptr::read_unaligned(FileInformation as *const u32) }
                        & FILE_DISPOSITION_FLAG_ON_CLOSE
                        != 0;
                if delete && !on_close {
                    match super::hooks::check_delete_disposition(&entry) {
                        super::hooks::DeleteDispositionCheck::Allowed => {}
                        super::hooks::DeleteDispositionCheck::Refused(resp) => {
                            let status = daemon_error_to_ntstatus(&resp);
                            log_hook_str(
                                "NtSetInformationFile",
                                Some(&original_path),
                                None,
                                "FileDispositionInfo[refused]",
                                Outcome::Error(status as u32),
                            );
                            write_iosb(IoStatusBlock, status, 0);
                            return status;
                        }
                        super::hooks::DeleteDispositionCheck::Unreachable => {
                            log_hook_str(
                                "NtSetInformationFile",
                                Some(&original_path),
                                None,
                                "FileDispositionInfo[refused]",
                                Outcome::Error(STATUS_DAEMON_UNREACHABLE as u32),
                            );
                            write_iosb(IoStatusBlock, STATUS_DAEMON_UNREACHABLE, 0);
                            return STATUS_DAEMON_UNREACHABLE;
                        }
                    }
                }
                // Mirror the flag into the HANDLE map's per-fd_id
                // FdState so the close-site hook can read it.  Set
                // BEFORE call_next! so a concurrent thread that
                // closes between our set and the kernel's set sees
                // pending_delete=true (worst case: the kernel hasn't
                // yet flipped delete-on-close on the backing-store
                // HANDLE — but the daemon Unlink at close-time still
                // happens, so the workspace-side state is correct).
                let was_pending =
                    super::handle_map::get().pending_delete(FileHandle).unwrap_or(false);
                let updated = super::handle_map::get().set_pending_delete(FileHandle, delete);
                if !updated {
                    // HANDLE disappeared from the map between lookup
                    // and now (extremely rare; defensive).  Just
                    // pass through to the kernel.
                    log_hook_str(
                        "NtSetInformationFile",
                        Some(&original_path),
                        None,
                        if delete { "FileDispositionInfo[mark-vanished]" } else { "FileDispositionInfo[cancel-vanished]" },
                        Outcome::Ok,
                    );
                    return stackable_hooks::call_next!(
                        FileHandle, IoStatusBlock, FileInformation, Length, FileInformationClass
                    );
                }
                log_hook_str(
                    "NtSetInformationFile",
                    Some(&original_path),
                    None,
                    if delete { "FileDispositionInfo[mark-pending]" } else { "FileDispositionInfo[cancel]" },
                    Outcome::Ok,
                );
                // Pass through so the kernel updates its FCB.  The
                // daemon Unlink runs at last-close.
                let status = stackable_hooks::call_next!(
                    FileHandle, IoStatusBlock, FileInformation, Length, FileInformationClass
                );
                // The file system refused it — a read-only file
                // (`STATUS_CANNOT_DELETE`, as on the host,
                // `Local-Sandboxing-on-Windows.md` § 1.2): nothing is
                // pending, so the last close must not delete the object
                // either.
                if status < 0 {
                    super::handle_map::get().set_pending_delete(FileHandle, was_pending);
                } else {
                    super::hooks::share_delete_disposition(
                        "NtSetInformationFile",
                        FileHandle,
                        delete,
                        on_close,
                    );
                }
                status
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
            //
            // NOTE: the actual NTSTATUS the kernel returns from
            // `call_next!` is propagated to the caller, but the log
            // line below currently records `outcome=ok` because the
            // shim's *own* dispatch succeeded — we do not inspect
            // the kernel's status here.  When diagnosing chmod-style
            // failures, look at the `req=passthrough(cls=...)` tag
            // emitted here and cross-reference with the caller's
            // observed NTSTATUS in its trace.
            _ => {
                let kind: &'static str = match FileInformationClass {
                    cls if cls == file_info_class::FILE_BASIC_INFORMATION => "passthrough(FileBasicInformation)",
                    cls if cls == file_info_class::FILE_STANDARD_INFORMATION => "passthrough(FileStandardInformation)",
                    cls if cls == file_info_class::FILE_INTERNAL_INFORMATION => "passthrough(FileInternalInformation)",
                    cls if cls == file_info_class::FILE_NAME_INFORMATION => "passthrough(FileNameInformation)",
                    cls if cls == file_info_class::FILE_POSITION_INFORMATION => "passthrough(FilePositionInformation)",
                    cls if cls == file_info_class::FILE_ATTRIBUTE_TAG_INFORMATION => "passthrough(FileAttributeTagInformation)",
                    _ => "passthrough(other)",
                };
                log_hook_str(
                    "NtSetInformationFile",
                    Some(&original_path),
                    None,
                    kind,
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
    ) -> NTSTATUS => agentharborfs_NtQueryInformationFile {
        // Only daemon-proxied handles get logged at this hook; for
        // non-daemon handles we pass through silently (the kernel
        // owns them).  Pure-metadata queries against a daemon HANDLE
        // are answered by the real OS API on the backing-store file,
        // which carries the correct attributes — no daemon round-trip
        // needed.  A workspace HANDLE another process passed to this one
        // is resolved first when the reply carries something the handle
        // reports of its object — a file identity, a link's attributes and
        // tag — so it reports what the owner's does (§ 5.8 "File identity";
        // `super::passed_handles`).
        let was_daemon_handle = super::handle_map::get().lookup(FileHandle).is_some()
            || (super::passed_handles::query_information_reports_object(FileInformationClass)
                && super::hooks::resolve_unknown_handle_via_daemon(FileHandle));
        if was_daemon_handle {
            log_hook_str(
                "NtQueryInformationFile",
                None,
                None,
                "passthrough",
                Outcome::Ok,
            );
        }
        let status = stackable_hooks::call_next!(
            FileHandle, IoStatusBlock, FileInformation, Length, FileInformationClass
        );
        // A handle on a link itself names the link's empty placeholder in the
        // backstore; report it as the link (Windows-Sandbox-Transparency M2).
        if was_daemon_handle && status >= 0 && !FileInformation.is_null() {
            let reparse_tag = super::handle_map::get().reparse_tag(FileHandle);
            if reparse_tag != 0 {
                let reply = unsafe {
                    std::slice::from_raw_parts_mut(FileInformation as *mut u8, Length as usize)
                };
                super::links::patch_query_information_reply(
                    FileInformationClass,
                    reply,
                    reparse_tag,
                );
            }
        }
        // A workspace object's handle is on its backstore copy; report the
        // object's own identity (§ 5.8 "File identity"). A
        // `STATUS_BUFFER_OVERFLOW` reply (a name longer than the buffer) has
        // its fixed part, `FileAllInformation`'s index included, filled.
        if was_daemon_handle
            && (status >= 0 || status == STATUS_BUFFER_OVERFLOW)
            && !FileInformation.is_null()
        {
            let file_index = super::handle_map::get().file_index(FileHandle);
            if file_index != 0 {
                let reply = unsafe {
                    std::slice::from_raw_parts_mut(FileInformation as *mut u8, Length as usize)
                };
                super::file_identity::patch_query_information_reply(
                    FileInformationClass,
                    reply,
                    file_index,
                );
            }
        }
        // A handle the AgentHarborFS volume serves for a redirected drive (a
        // carve-out's object): a stat or 128-bit identity class it declines
        // is answered for its object, as the host answers it.
        let status = if was_daemon_handle {
            status
        } else {
            // SAFETY: the caller's arguments, as the kernel just took them.
            unsafe {
                answer_declined_class(
                    FileHandle,
                    IoStatusBlock,
                    FileInformation,
                    Length,
                    FileInformationClass,
                    status,
                )
            }
        };
        // A daemon handle IS a backstore object, so the name classes would
        // answer with the backstore's name (`GetFileInformationByHandleEx`
        // `FileNameInfo` / `FileNormalizedNameInfo` land here too). Rewrite
        // those to the workspace object's name — for any handle, not only
        // mapped ones: an inherited or duplicated handle names the same
        // object. See `backstore_names`.
        match super::backstore_names::file_name_reply_prefix_len(FileInformationClass) {
            Some(prefix_len) => unsafe {
                super::backstore_names::rewrite_file_name_reply(
                    status,
                    prefix_len,
                    IoStatusBlock,
                    FileInformation,
                    Length,
                    &mut |buf, len, iosb| {
                        stackable_hooks::call_next!(FileHandle, iosb, buf, len, FileInformationClass)
                    },
                )
            },
            None => status,
        }
    }
}

/// The path an open is classified by: `raw_path`, or — when the open follows
/// links (`create_options` without `FILE_OPEN_REPARSE_POINT`) and its final
/// component is a host link below a writable carve-out — where that link
/// leads (`super::follow_final_carveout_link`).  Links in the middle of a
/// path are followed by the classifier itself (`canonicalize_for_daemon`).
fn follow_final_link_for_open(raw_path: String, create_options: u32) -> String {
    if create_options & FILE_OPEN_REPARSE_POINT != 0 {
        return raw_path;
    }
    match super::follow_final_carveout_link(&raw_path) {
        Some(target) => {
            log_hook_str(
                "shim:carveout-link",
                Some(&raw_path),
                Some(&target),
                "follow-final",
                Outcome::Ok,
            );
            target
        }
        None => raw_path,
    }
}

// ─── M3.7: daemon-forward NtQueryDirectoryFile{,Ex} ───────────────────────
//
// Before M3.7 these hooks passed through to the real ntdll for any
// daemon-proxied directory HANDLE.  The kernel then enumerated the
// backing-store directory directly, which gave the caller a view of
// the upper layer only — bypassing the daemon's overlay merge
// (lower + upper minus whiteouts).  On a workspace with a lower layer
// that contained a file the upper layer has marked deleted via a
// whiteout, the deleted entry would resurrect through this code path.
//
// M3.7 routes the call through `Request::DirRead { handle: fd_id }`,
// which the daemon services via `FsCore::readdir` against the dir
// stream allocated at fd_open time.  That stream applies the full
// overlay semantics, so whiteouts mask correctly and merged entries
// appear once.

/// FILE_INFORMATION_CLASS values understood by `NtQueryDirectoryFile`.
/// Numbers from `winternl.h` / `ntifs.h`.
#[allow(dead_code)]
mod dir_info_class {
    pub const FILE_DIRECTORY_INFORMATION: u32 = 1;
    pub const FILE_FULL_DIRECTORY_INFORMATION: u32 = 2;
    pub const FILE_BOTH_DIRECTORY_INFORMATION: u32 = 3;
    pub const FILE_NAMES_INFORMATION: u32 = 12;
    pub const FILE_ID_BOTH_DIRECTORY_INFORMATION: u32 = 37;
    pub const FILE_ID_FULL_DIRECTORY_INFORMATION: u32 = 38;
    pub const FILE_ID_EXTD_DIRECTORY_INFORMATION: u32 = 60;
    pub const FILE_ID_EXTD_BOTH_DIRECTORY_INFORMATION: u32 = 63;
}

/// Fixed-size prefix of `FILE_DIRECTORY_INFORMATION`.  The variable-
/// length `FileName` field follows immediately in memory.  Sizes
/// MUST match the Windows SDK layouts exactly — they're consumed by
/// production callers (PowerShell, MSYS2 ls, Go runtime).
#[repr(C)]
#[allow(non_snake_case)]
struct FILE_DIRECTORY_INFORMATION_HEADER {
    NextEntryOffset: u32,
    FileIndex: u32,
    CreationTime: i64,
    LastAccessTime: i64,
    LastWriteTime: i64,
    ChangeTime: i64,
    EndOfFile: i64,
    AllocationSize: i64,
    FileAttributes: u32,
    FileNameLength: u32,
    // followed by FileName: [u16; FileNameLength/2]
}

#[repr(C)]
#[allow(non_snake_case)]
struct FILE_FULL_DIRECTORY_INFORMATION_HEADER {
    NextEntryOffset: u32,
    FileIndex: u32,
    CreationTime: i64,
    LastAccessTime: i64,
    LastWriteTime: i64,
    ChangeTime: i64,
    EndOfFile: i64,
    AllocationSize: i64,
    FileAttributes: u32,
    FileNameLength: u32,
    EaSize: u32,
    // followed by FileName: [u16; FileNameLength/2]
}

#[repr(C)]
#[allow(non_snake_case)]
struct FILE_BOTH_DIRECTORY_INFORMATION_HEADER {
    NextEntryOffset: u32,
    FileIndex: u32,
    CreationTime: i64,
    LastAccessTime: i64,
    LastWriteTime: i64,
    ChangeTime: i64,
    EndOfFile: i64,
    AllocationSize: i64,
    FileAttributes: u32,
    FileNameLength: u32,
    EaSize: u32,
    ShortNameLength: i8,
    Reserved: u8, // padding so ShortName is 2-byte aligned
    ShortName: [u16; 12],
    // followed by FileName: [u16; FileNameLength/2]
}

#[repr(C)]
#[allow(non_snake_case)]
struct FILE_ID_BOTH_DIRECTORY_INFORMATION_HEADER {
    NextEntryOffset: u32,
    FileIndex: u32,
    CreationTime: i64,
    LastAccessTime: i64,
    LastWriteTime: i64,
    ChangeTime: i64,
    EndOfFile: i64,
    AllocationSize: i64,
    FileAttributes: u32,
    FileNameLength: u32,
    EaSize: u32,
    ShortNameLength: i8,
    Reserved: u8,
    ShortName: [u16; 12],
    FileId: i64,
    // followed by FileName: [u16; FileNameLength/2]
}

#[repr(C)]
#[allow(non_snake_case)]
struct FILE_ID_FULL_DIRECTORY_INFORMATION_HEADER {
    NextEntryOffset: u32,
    FileIndex: u32,
    CreationTime: i64,
    LastAccessTime: i64,
    LastWriteTime: i64,
    ChangeTime: i64,
    EndOfFile: i64,
    AllocationSize: i64,
    FileAttributes: u32,
    FileNameLength: u32,
    EaSize: u32,
    FileId: i64,
    // followed by FileName: [u16; FileNameLength/2]
}

/// `FILE_ID_EXTD_DIR_INFORMATION`: the full-directory layout with a reparse
/// tag of its own and a 128-bit `FILE_ID_128` file ID.
#[repr(C)]
#[allow(non_snake_case)]
struct FILE_ID_EXTD_DIRECTORY_INFORMATION_HEADER {
    NextEntryOffset: u32,
    FileIndex: u32,
    CreationTime: i64,
    LastAccessTime: i64,
    LastWriteTime: i64,
    ChangeTime: i64,
    EndOfFile: i64,
    AllocationSize: i64,
    FileAttributes: u32,
    FileNameLength: u32,
    EaSize: u32,
    ReparsePointTag: u32,
    FileId: [u8; 16],
    // followed by FileName: [u16; FileNameLength/2]
}

/// `FILE_ID_EXTD_BOTH_DIR_INFORMATION`: [`FILE_ID_EXTD_DIRECTORY_INFORMATION_HEADER`]
/// with the 8.3 short name.
#[repr(C)]
#[allow(non_snake_case)]
struct FILE_ID_EXTD_BOTH_DIRECTORY_INFORMATION_HEADER {
    NextEntryOffset: u32,
    FileIndex: u32,
    CreationTime: i64,
    LastAccessTime: i64,
    LastWriteTime: i64,
    ChangeTime: i64,
    EndOfFile: i64,
    AllocationSize: i64,
    FileAttributes: u32,
    FileNameLength: u32,
    EaSize: u32,
    ReparsePointTag: u32,
    FileId: [u8; 16],
    ShortNameLength: i8,
    Reserved: u8,
    ShortName: [u16; 12],
    // followed by FileName: [u16; FileNameLength/2]
}

#[repr(C)]
#[allow(non_snake_case)]
struct FILE_NAMES_INFORMATION_HEADER {
    NextEntryOffset: u32,
    FileIndex: u32,
    FileNameLength: u32,
    // followed by FileName: [u16; FileNameLength/2]
}

/// One overlay-merged directory entry, decoded from the daemon's
/// `Response::DirRead`.  Carries the minimum the
/// `write_dir_entries_to_buffer` helper needs to format any of the
/// supported FILE_INFORMATION_CLASS variants.
#[derive(Clone)]
pub(crate) struct DirEntryView {
    /// UTF-16 encoded name.  Computed once at decode time so the
    /// per-class formatters can copy raw bytes without re-encoding.
    pub name_utf16: Vec<u16>,
    /// Whether this entry is a directory.  Drives the
    /// `FILE_ATTRIBUTE_DIRECTORY` bit in the output.
    pub is_dir: bool,
    /// File length in bytes.  Windows command processors inspect this
    /// field from directory-query results when deciding whether a
    /// discovered `.exe` is runnable.
    pub len: u64,
    /// For a link, its `LINK_KIND_*` wire code (`DirEntry::link_kind`);
    /// `0` otherwise.  A link is listed as NTFS lists it — with
    /// `FILE_ATTRIBUTE_REPARSE_POINT` and its reparse tag
    /// (Windows-Sandbox-Transparency M3).
    pub link_kind: u8,
    /// The file index of the object the entry names, as an open of it
    /// reports it (`DirEntry::file_index`): the `FileId` of the classes that
    /// carry one (`Local-Sandboxing-on-Windows.md` § 5.8 "File identity";
    /// `super::file_identity`).  `0` for an entry with no identity.
    pub file_index: u64,
    /// The object's own `FILE_ATTRIBUTE_*` bits (`DirEntry::attributes`),
    /// which the entry is listed with (`links::listing_attributes`); `0`
    /// when the daemon does not know them.
    pub attributes: u32,
    /// What an open of the object reports of its size and times
    /// (`DirEntry::windows`), which the entry is listed with
    /// (`super::object_metadata::listed`); `None` when the daemon does not
    /// know it.
    pub windows: Option<agentharborfs_proto::messages::WindowsMetadata>,
}

impl From<PendingDirEntry> for DirEntryView {
    fn from(e: PendingDirEntry) -> Self {
        Self {
            name_utf16: e.name_utf16,
            is_dir: e.is_dir,
            len: e.len,
            link_kind: e.link_kind,
            file_index: e.file_index,
            attributes: e.attributes,
            windows: e.windows,
        }
    }
}

impl From<&DirEntryView> for PendingDirEntry {
    fn from(e: &DirEntryView) -> Self {
        Self {
            name_utf16: e.name_utf16.clone(),
            is_dir: e.is_dir,
            len: e.len,
            link_kind: e.link_kind,
            file_index: e.file_index,
            attributes: e.attributes,
            windows: e.windows,
        }
    }
}

/// Byte offset of the variable-length `FileName` field for a given
/// FILE_INFORMATION_CLASS.  These are Windows C ABI field offsets, not
/// Rust `size_of::<HEADER>()`: some layouts have tail padding in Rust before
/// the synthetic variable-length member would start.
///
/// See the FILE_*_DIR_INFORMATION structures in ntifs.h:
/// https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/
fn dir_info_file_name_offset(class: u32) -> Option<usize> {
    use dir_info_class::*;
    Some(match class {
        FILE_DIRECTORY_INFORMATION => 64,
        FILE_FULL_DIRECTORY_INFORMATION => 68,
        FILE_BOTH_DIRECTORY_INFORMATION => 94,
        FILE_ID_BOTH_DIRECTORY_INFORMATION => 104,
        FILE_ID_FULL_DIRECTORY_INFORMATION => 80,
        FILE_ID_EXTD_DIRECTORY_INFORMATION => 88,
        FILE_ID_EXTD_BOTH_DIRECTORY_INFORMATION => 114,
        FILE_NAMES_INFORMATION => 12,
        _ => return None,
    })
}

/// Round `n` up to the next multiple of 8.  NtQueryDirectoryFile
/// requires every entry to start at an 8-byte-aligned offset so the
/// embedded i64 fields don't generate unaligned-access faults on
/// ARM64.  `NextEntryOffset` is set to the rounded-up size.
fn align_up_8(n: usize) -> usize {
    (n + 7) & !7
}

/// Format one entry into `buf[offset..]` using the specified
/// FILE_INFORMATION_CLASS layout.  Returns the number of bytes
/// written (including padding for the next-entry alignment) on
/// success, or `None` if the entry doesn't fit (the caller then
/// returns `STATUS_BUFFER_OVERFLOW` if no entries have been written
/// yet, or `STATUS_SUCCESS` with the partial buffer if at least one
/// entry already made it in).
///
/// `is_last` controls the `NextEntryOffset` field: 0 for the final
/// entry, otherwise the rounded-up entry size.
///
/// # Safety
/// `buf` must be valid for writes of at least `buf_len` bytes
/// starting from `buf.add(offset)`.  The caller is responsible for
/// honoring the alignment guarantees of the FILE_*_INFORMATION
/// layouts (8-byte alignment of the i64 fields); `offset` itself
/// must be 8-byte-aligned.
pub(crate) unsafe fn write_one_entry(
    buf: *mut u8,
    buf_len: usize,
    offset: usize,
    entry: &DirEntryView,
    class: u32,
    is_last: bool,
) -> Option<usize> {
    let name_offset = dir_info_file_name_offset(class)?;
    let name_bytes = entry.name_utf16.len() * 2;
    let raw_size = name_offset + name_bytes;
    let padded_size = if is_last {
        raw_size
    } else {
        align_up_8(raw_size)
    };

    if offset.checked_add(raw_size)? > buf_len {
        // The entry's raw bytes (header + name) don't fit.  Padding
        // for next-entry alignment is allowed to spill into the
        // tail of the buffer (the kernel does the same), but the
        // entry itself must fit.
        return None;
    }

    let entry_ptr = unsafe { buf.add(offset) };
    let next_offset: u32 = if is_last { 0 } else { padded_size as u32 };
    // `ea_size` is the reparse tag for a link: the `EaSize` member of the
    // classes that have one holds the tag whenever `FileAttributes` carries
    // `FILE_ATTRIBUTE_REPARSE_POINT` (see `links::listing_attributes`).
    let (attrs, ea_size) =
        super::links::listing_attributes(entry.is_dir, entry.link_kind, entry.attributes);
    // Size, allocation size and times: what an open of the object reports
    // (`Local-Sandboxing-on-Windows.md` § 5.8 "File size and times";
    // `super::object_metadata`). Until 2026-10-07 the size was the overlay
    // node's — 0 for a file the session wrote through its forwarded handle —
    // the allocation size the size, and the times 0.
    let reported =
        super::object_metadata::listed(entry.is_dir, entry.link_kind, entry.len, entry.windows);
    let end_of_file = reported.size as i64;
    let allocation_size = reported.allocation_size as i64;

    // Zero the header first so unused fields (ShortName, etc.) are
    // deterministic.
    unsafe { std::ptr::write_bytes(entry_ptr, 0, name_offset) };
    // Every class but `FileNamesInformation` has the four times at the same
    // offsets (8, 16, 24, 32), right after `NextEntryOffset` / `FileIndex`
    // (ntifs.h `FILE_*_DIR_INFORMATION`).
    if class != dir_info_class::FILE_NAMES_INFORMATION {
        for (at, time) in [
            (8, reported.creation_time),
            (16, reported.last_access_time),
            (24, reported.last_write_time),
            (32, reported.change_time),
        ] {
            // SAFETY: the header (`name_offset` > 40 bytes for these
            // classes) was checked to fit above; unaligned writes, as the
            // caller's buffer need not be 8-aligned.
            unsafe { std::ptr::write_unaligned(entry_ptr.add(at).cast::<i64>(), time as i64) };
        }
    }

    use dir_info_class::*;
    match class {
        FILE_DIRECTORY_INFORMATION => {
            let h = entry_ptr as *mut FILE_DIRECTORY_INFORMATION_HEADER;
            unsafe {
                (*h).NextEntryOffset = next_offset;
                (*h).FileIndex = 0;
                (*h).EndOfFile = end_of_file;
                (*h).AllocationSize = allocation_size;
                (*h).FileAttributes = attrs;
                (*h).FileNameLength = name_bytes as u32;
            }
        }
        FILE_FULL_DIRECTORY_INFORMATION => {
            let h = entry_ptr as *mut FILE_FULL_DIRECTORY_INFORMATION_HEADER;
            unsafe {
                (*h).NextEntryOffset = next_offset;
                (*h).FileIndex = 0;
                (*h).EndOfFile = end_of_file;
                (*h).AllocationSize = allocation_size;
                (*h).FileAttributes = attrs;
                (*h).FileNameLength = name_bytes as u32;
                (*h).EaSize = ea_size;
            }
        }
        FILE_BOTH_DIRECTORY_INFORMATION => {
            let h = entry_ptr as *mut FILE_BOTH_DIRECTORY_INFORMATION_HEADER;
            unsafe {
                (*h).NextEntryOffset = next_offset;
                (*h).FileIndex = 0;
                (*h).EndOfFile = end_of_file;
                (*h).AllocationSize = allocation_size;
                (*h).FileAttributes = attrs;
                (*h).FileNameLength = name_bytes as u32;
                (*h).EaSize = ea_size;
                (*h).ShortNameLength = 0;
                // ShortName left zeroed by the write_bytes above.
            }
        }
        FILE_ID_BOTH_DIRECTORY_INFORMATION => {
            let h = entry_ptr as *mut FILE_ID_BOTH_DIRECTORY_INFORMATION_HEADER;
            unsafe {
                (*h).NextEntryOffset = next_offset;
                (*h).FileIndex = 0;
                (*h).EndOfFile = end_of_file;
                (*h).AllocationSize = allocation_size;
                (*h).FileAttributes = attrs;
                (*h).FileNameLength = name_bytes as u32;
                (*h).EaSize = ea_size;
                (*h).ShortNameLength = 0;
                (*h).FileId = entry.file_index as i64;
            }
        }
        FILE_ID_FULL_DIRECTORY_INFORMATION => {
            let h = entry_ptr as *mut FILE_ID_FULL_DIRECTORY_INFORMATION_HEADER;
            unsafe {
                (*h).NextEntryOffset = next_offset;
                (*h).FileIndex = 0;
                (*h).EndOfFile = end_of_file;
                (*h).AllocationSize = allocation_size;
                (*h).FileAttributes = attrs;
                (*h).FileNameLength = name_bytes as u32;
                (*h).EaSize = ea_size;
                (*h).FileId = entry.file_index as i64;
            }
        }
        // The extended classes carry the reparse tag in a field of its own
        // (`EaSize` is then the extended attributes' size, which the
        // overlay does not keep) and the 128-bit form of the file ID.
        FILE_ID_EXTD_DIRECTORY_INFORMATION => {
            let h = entry_ptr as *mut FILE_ID_EXTD_DIRECTORY_INFORMATION_HEADER;
            unsafe {
                (*h).NextEntryOffset = next_offset;
                (*h).FileIndex = 0;
                (*h).EndOfFile = end_of_file;
                (*h).AllocationSize = allocation_size;
                (*h).FileAttributes = attrs;
                (*h).FileNameLength = name_bytes as u32;
                (*h).ReparsePointTag = ea_size;
                (*h).FileId = super::file_identity::file_id_128(entry.file_index);
            }
        }
        FILE_ID_EXTD_BOTH_DIRECTORY_INFORMATION => {
            let h = entry_ptr as *mut FILE_ID_EXTD_BOTH_DIRECTORY_INFORMATION_HEADER;
            unsafe {
                (*h).NextEntryOffset = next_offset;
                (*h).FileIndex = 0;
                (*h).EndOfFile = end_of_file;
                (*h).AllocationSize = allocation_size;
                (*h).FileAttributes = attrs;
                (*h).FileNameLength = name_bytes as u32;
                (*h).ReparsePointTag = ea_size;
                (*h).FileId = super::file_identity::file_id_128(entry.file_index);
                (*h).ShortNameLength = 0;
            }
        }
        FILE_NAMES_INFORMATION => {
            let h = entry_ptr as *mut FILE_NAMES_INFORMATION_HEADER;
            unsafe {
                (*h).NextEntryOffset = next_offset;
                (*h).FileIndex = 0;
                (*h).FileNameLength = name_bytes as u32;
            }
        }
        _ => return None,
    }

    // Copy the UTF-16 name immediately after the fixed-size header.
    if name_bytes > 0 {
        let name_dst = unsafe { entry_ptr.add(name_offset) } as *mut u16;
        for (i, c) in entry.name_utf16.iter().enumerate() {
            unsafe { *name_dst.add(i) = *c };
        }
    }

    Some(padded_size)
}

/// Format a sequence of entries into the caller's buffer using the
/// requested FILE_INFORMATION_CLASS layout.  Returns
/// `Ok(bytes_written)` on success, or
/// `Err(STATUS_BUFFER_OVERFLOW)` when no entry fits.
///
/// `single` honours the NtQueryDirectoryFile `ReturnSingleEntry`
/// parameter — at most ONE entry is written when true.
///
/// Thin wrapper over [`write_dir_entries_to_buffer_counted`] for
/// callers that only need the byte count.
///
/// # Safety
/// `buf` must be valid for writes of at least `buf_len` bytes.
#[cfg(test)]
pub(crate) unsafe fn write_dir_entries_to_buffer(
    buf: *mut u8,
    buf_len: usize,
    entries: &[DirEntryView],
    class: u32,
    single: bool,
) -> Result<usize, NTSTATUS> {
    unsafe { write_dir_entries_to_buffer_counted(buf, buf_len, entries, class, single) }
        .map(|(bytes, _count)| bytes)
}

/// As [`write_dir_entries_to_buffer`], but also reports **how many
/// entries** were actually formatted.
///
/// The count is what makes resumable enumeration possible: a caller
/// whose buffer holds fewer entries than we have must be able to hand
/// the un-formatted tail back on its next call.  Before this existed,
/// `nt_query_directory_via_daemon` drained the daemon's whole dir
/// stream, wrote whatever fit, and DISCARDED the rest — so a
/// `FindFirstFileW`/`FindNextFileW` caller (which sets
/// `ReturnSingleEntry` on the first call) saw exactly ONE entry per
/// directory and then `ERROR_NO_MORE_FILES`.
///
/// # Safety
/// `buf` must be valid for writes of at least `buf_len` bytes.
pub(crate) unsafe fn write_dir_entries_to_buffer_counted(
    buf: *mut u8,
    buf_len: usize,
    entries: &[DirEntryView],
    class: u32,
    single: bool,
) -> Result<(usize, usize), NTSTATUS> {
    if dir_info_file_name_offset(class).is_none() {
        return Err(STATUS_INVALID_INFO_CLASS);
    }
    if entries.is_empty() {
        return Err(STATUS_NO_MORE_FILES);
    }
    let effective: &[DirEntryView] = if single { &entries[..1] } else { entries };

    let mut offset: usize = 0;
    let mut written_count: usize = 0;
    for (idx, entry) in effective.iter().enumerate() {
        let is_last = idx == effective.len() - 1;
        match unsafe { write_one_entry(buf, buf_len, offset, entry, class, is_last) } {
            Some(sz) => {
                offset += sz;
                written_count += 1;
            }
            None => {
                // The next entry didn't fit.  If we've written at
                // least one already, fix up the previous entry's
                // NextEntryOffset to 0 (it WAS pointing at the
                // entry we couldn't write) and return success with
                // bytes_written.  If nothing has been written,
                // signal STATUS_BUFFER_OVERFLOW so the caller knows
                // to grow the buffer.
                if written_count == 0 {
                    return Err(STATUS_BUFFER_OVERFLOW);
                }
                // Walk back to the previous entry's start offset
                // and clear its NextEntryOffset.  We do this by
                // re-formatting the previous entry as if it were
                // the last; safer than scanning the chain.
                let prev = &effective[idx - 1];
                let prev_name_offset = dir_info_file_name_offset(class).expect("checked above");
                let prev_name_bytes = prev.name_utf16.len() * 2;
                let prev_raw = prev_name_offset + prev_name_bytes;
                let prev_offset = offset - align_up_8(prev_raw);
                unsafe {
                    let _ = write_one_entry(
                        buf,
                        buf_len,
                        prev_offset,
                        prev,
                        class,
                        /*is_last*/ true,
                    );
                }
                break;
            }
        }
    }
    Ok((offset, written_count))
}

/// Format as many of `entries` as fit into the caller's buffer and hand
/// whatever is left back to `fd_id`'s surplus buffer so the caller's
/// NEXT `NtQueryDirectoryFile{,Ex}` call serves it.
///
/// This is the whole of the shim's resumable-enumeration contract, in
/// one place:
///
/// * **Partial fill is success.**  A caller whose buffer holds fewer
///   entries than are available gets `STATUS_SUCCESS` plus the entries
///   that fit; the remainder is buffered here.  That is what the real
///   `NtQueryDirectoryFile` does — the caller is expected to keep
///   calling until the enumeration reports end-of-enumeration.  See the
///   `Length` / `ReturnSingleEntry` remarks in
///   <https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-zwquerydirectoryfile>
///   and
///   <https://learn.microsoft.com/en-us/windows/win32/api/ntifs/nf-ntifs-ntquerydirectoryfileex>.
///
///   The shim has no choice about owning the surplus: `Request::DirRead`
///   returns the whole remaining listing in one response and advances
///   the daemon's own cursor, so entries the caller's buffer could not
///   take are unrecoverable from the daemon.  Dropping them is a
///   silent truncation that no status code communicates.  Measured on
///   the pre-fix build: `cmd.exe /c dir /b` over a 12-file workspace
///   directory listed exactly **one** file, because `cmd`'s first
///   `NtQueryDirectoryFileEx` sets `ReturnSingleEntry` (so "whatever
///   fits" is one entry) and its second call was then answered
///   `STATUS_NO_MORE_FILES` by the already-drained daemon stream.
///   `kernel32!FindFirstFileW` lowers to the same shape, so every Win32
///   directory walk — `os.walkDir`, `Directory.EnumerateFiles`,
///   installers — saw a one-file directory.  MSYS/Cygwin `ls` did NOT,
///   which is why the bug hid: it passes a large buffer with
///   `ReturnSingleEntry` clear, so its single call took all 12.
///
/// * **A failed fill owes the entries back.**  When not even one entry
///   fits, the real API answers `STATUS_BUFFER_OVERFLOW` and the caller
///   retries with a bigger buffer — so the entries must still be there
///   on the retry.  We took them out of the surplus buffer to try the
///   fill, so every error path puts them back.
///
/// # Safety
/// `buf` must be valid for writes of at least `buf_len` bytes.
unsafe fn fill_buffer_and_retain_surplus(
    fd_id: u64,
    buf: *mut u8,
    buf_len: usize,
    entries: &[DirEntryView],
    class: u32,
    single: bool,
) -> Result<usize, NTSTATUS> {
    match unsafe { write_dir_entries_to_buffer_counted(buf, buf_len, entries, class, single) } {
        Ok((bytes_written, written_count)) => {
            // `written_count == entries.len()` leaves the surplus buffer
            // empty (the caller already drained it), which is exactly
            // right: the next call re-asks the daemon and gets the
            // empty response that ends the enumeration.
            if written_count < entries.len() {
                super::handle_map::get().set_pending_dir_entries(
                    fd_id,
                    entries[written_count..].iter().map(PendingDirEntry::from).collect(),
                );
            }
            Ok(bytes_written)
        }
        Err(status) => {
            super::handle_map::get().set_pending_dir_entries(
                fd_id,
                entries.iter().map(PendingDirEntry::from).collect(),
            );
            Err(status)
        }
    }
}

/// Fetch directory entries from the daemon, looping `Request::DirRead`
/// calls until the stream is exhausted (the daemon returns
/// `entries.is_empty()`).
///
/// The daemon answers a single `Request::DirRead` with the whole
/// remaining listing (`AgentHarborFsDaemon::handle_dir_read` calls
/// `FsCore::readdir_all`), so in practice this loops exactly twice: once
/// for the listing, once for the empty terminator.  The loop shape is
/// kept because the wire protocol permits streaming.
///
/// For RestartScan semantics, the caller closes + reopens the daemon
/// dir stream BEFORE invoking this function — that resets the
/// position-cursor in `FsCore::readdir`.
unsafe fn drain_daemon_dir_entries(
    fd_id: u64,
    with_dot_entries: bool,
) -> Result<Vec<DirEntryView>, NTSTATUS> {
    let mut out: Vec<DirEntryView> = Vec::new();
    // Defensive upper bound — directories beyond this are pathological;
    // we'd rather truncate than spin forever if a daemon bug makes the
    // stream non-terminating.
    const MAX_ENTRIES: usize = 65536;
    for _ in 0..MAX_ENTRIES {
        // Always with identities (§ 5.8 "File identity"): the classes that
        // carry a `FileId` report each entry's, and the entries this call
        // cannot take are served from the surplus buffer to a later call,
        // whatever class that one asks for.
        //
        // The stream's first read leads with `.` and `..` when the scan
        // lists them ([`dot_entries_listed`]).
        let request = Request::dir_read_windows(fd_id, true, with_dot_entries);
        match send_daemon_request(request) {
            Some(Ok(Response::DirRead(resp))) => {
                if resp.entries.is_empty() {
                    return Ok(out);
                }
                for e in resp.entries {
                    let name = String::from_utf8_lossy(&e.name).into_owned();
                    let name_utf16: Vec<u16> = name.encode_utf16().collect();
                    let is_dir = e.kind == 1;
                    out.push(DirEntryView {
                        name_utf16,
                        is_dir,
                        len: e.len,
                        link_kind: e.link_kind,
                        file_index: e.file_index,
                        attributes: e.attributes,
                        windows: e.windows,
                    });
                }
            }
            Some(Ok(ref resp @ Response::Error(_))) => {
                return Err(daemon_error_to_ntstatus(resp));
            }
            Some(Ok(_)) => return Err(STATUS_UNSUCCESSFUL),
            Some(Err(_)) | None => return Err(STATUS_DAEMON_UNREACHABLE),
        }
    }
    Ok(out)
}

/// Filter `entries` in place to retain only those matching `name_mask`.
/// `name_mask` is the FileName parameter from NtQueryDirectoryFile;
/// callers typically pass `*` (or the equivalent NULL/empty pattern)
/// to mean "all entries", but MSYS2 and PowerShell can pass real
/// wildcards (`*.txt`).  Empty mask = no filter.
///
/// We implement only the basic `*` and `?` wildcards — production
/// callers using `<` `>` `"` (DOS wildcard set) are rare.  Unsupported
/// metacharacters are treated as literals; that may over-match but
/// won't under-match, so a caller using exotic patterns will see
/// extra entries (visible non-issue) rather than missing entries
/// (silent bug).
fn matches_name_mask(name: &str, mask: &str) -> bool {
    if mask.is_empty() || mask == "*" || mask == "*.*" {
        return true;
    }
    // Simple wildcard matcher: '*' matches any run, '?' matches one char.
    fn rec(name: &[u8], mask: &[u8]) -> bool {
        if mask.is_empty() {
            return name.is_empty();
        }
        match mask[0] {
            b'*' => {
                // Match zero-or-more chars; greedy backtrack.
                if rec(name, &mask[1..]) {
                    return true;
                }
                if name.is_empty() {
                    return false;
                }
                rec(&name[1..], mask)
            }
            b'?' => {
                if name.is_empty() {
                    false
                } else {
                    rec(&name[1..], &mask[1..])
                }
            }
            c => {
                if name.is_empty() {
                    false
                } else if name[0].eq_ignore_ascii_case(&c) {
                    rec(&name[1..], &mask[1..])
                } else {
                    false
                }
            }
        }
    }
    rec(name.as_bytes(), mask.as_bytes())
}

/// What a directory query that yields no entry answers: the query that
/// starts a scan, `STATUS_NO_SUCH_FILE` — no name matches the search
/// pattern — and a later one `STATUS_NO_MORE_FILES`, the scan is drained
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntquerydirectoryfile>,
/// "Return value"). `FindFirstFile{A,ExA}` reports the first as
/// `ERROR_FILE_NOT_FOUND`; answering it `STATUS_NO_MORE_FILES` made a find of
/// a missing workspace name `ERROR_NO_MORE_FILES` (until 2026-10-07).
///
/// A listing holds `.` and `..` ([`dot_entries_listed`]) wherever the
/// host's does, so a first query that finds nothing found nothing on the
/// host either. (Until 2026-10-09 the shim listed neither, and answered such
/// a query whose pattern matched them `STATUS_NO_MORE_FILES` in their
/// stead.)
fn empty_query_status(first_query: bool) -> NTSTATUS {
    if first_query {
        STATUS_NO_SUCH_FILE
    } else {
        STATUS_NO_MORE_FILES
    }
}

/// Whether a scan with the search pattern `mask` (none: every entry) lists
/// the directory's `.` and `..`: both exactly when the pattern matches `.`,
/// as NTFS and ReFS list them (`agentharborfs_proto::dot_entries`). The
/// daemon is asked for them only then (`drain_daemon_dir_entries`).
fn dot_entries_listed(mask: Option<&str>) -> bool {
    dot_entries::pattern_lists_dot_entries(mask.is_none_or(|mask| matches_name_mask(".", mask)))
}

/// Restart the daemon-side directory stream by closing + reopening it.
/// Returns the new fd_id, or an NTSTATUS error on failure.  The shim
/// caller is responsible for updating the HANDLE map entry's fd_id
/// after a successful restart so subsequent DirReads use the new
/// stream.
unsafe fn restart_daemon_dir_stream(old_fd_id: u64, workspace_path: &str) -> Result<u64, NTSTATUS> {
    // Best-effort close of the previous stream — failure here is OK
    // because the daemon will reap it on connection close anyway.
    let _ = send_daemon_request(Request::dir_close(old_fd_id));

    // Through the handle the caller holds: a directory with a delete
    // pending still lists through it (`Request::dir_reopen`).
    let request = Request::dir_reopen(workspace_path.to_string());
    match send_daemon_request(request) {
        Some(Ok(Response::DirOpen(resp))) => Ok(resp.handle),
        Some(Ok(ref resp @ Response::Error(_))) => Err(daemon_error_to_ntstatus(resp)),
        Some(Ok(_)) => Err(STATUS_UNSUCCESSFUL),
        Some(Err(_)) | None => Err(STATUS_DAEMON_UNREACHABLE),
    }
}

/// Outcome of the M3.7 daemon-forward `NtQueryDirectoryFile{,Ex}`
/// dispatch.  `Passthrough` means "this HANDLE isn't a daemon-proxied
/// directory; the hook should fall through to the real ntdll via
/// `call_next!`".  `Handled(status)` means the daemon-forward path
/// produced the result (status code, IO_STATUS_BLOCK already
/// populated) and the hook should return `status` directly.
enum NtQueryDirOutcome {
    Passthrough,
    Handled(NTSTATUS),
}

/// Shared core for NtQueryDirectoryFile / NtQueryDirectoryFileEx
/// daemon-forward dispatch.  Returns either `Passthrough` (the hook
/// invokes `call_next!`) or `Handled(status)` with the IO_STATUS_BLOCK
/// already populated.
///
/// # Safety
/// `file_information` must be valid for writes of `length` bytes;
/// `iosb` may be NULL.
unsafe fn nt_query_directory_via_daemon(
    api: &'static str,
    file_handle: HANDLE,
    iosb: *mut IO_STATUS_BLOCK,
    file_information: *mut core::ffi::c_void,
    length: u32,
    file_information_class: u32,
    return_single_entry: bool,
    file_name_mask: Option<String>,
    restart_scan: bool,
) -> NtQueryDirOutcome {
    // Look up the HANDLE; only daemon-proxied directory handles
    // route through here.  Files / non-daemon handles fall through
    // to the caller's call_next!.
    let entry = match super::handle_map::get().lookup(file_handle) {
        Some(e) => e,
        None => return NtQueryDirOutcome::Passthrough,
    };
    if entry.kind != super::handle_map::HandleKind::Directory {
        return NtQueryDirOutcome::Passthrough;
    }

    // If the daemon didn't allocate a dir stream at open time, we have
    // no choice but to pass through.  This shouldn't happen for any
    // directory open performed via the M3.7 codepath, but defensive
    // fallback covers (a) older daemons that pre-date the fd_id wire
    // extension and (b) the "dir stream allocation failed" branch in
    // `windows_fd_open`.
    //
    // Both spellings of "no dir stream" must be caught: the daemon's
    // own `fd_id = 0` sentinel, AND the SYNTHETIC key that
    // `handle_map::register` substitutes for 0 to keep each such open
    // in its own `by_fd_id` row.  Checking only `== 0` let the
    // synthetic key reach `Request::DirRead`, where the daemon has no
    // matching `HandleId` — see `handle_map::is_synthetic_fd_id` for
    // the bench failure this produced.
    if entry.fd_id == 0 || super::handle_map::is_synthetic_fd_id(entry.fd_id) {
        log_hook_str(
            api,
            None,
            Some(&entry.original_path.to_string_lossy()),
            "passthrough[no-fd-id]",
            Outcome::Ok,
        );
        return NtQueryDirOutcome::Passthrough;
    }

    let original_path = entry.original_path.to_string_lossy().into_owned();

    // Honour RestartScan by closing + reopening the daemon dir stream.
    let mut active_fd_id = entry.fd_id;
    if restart_scan {
        match restart_daemon_dir_stream(active_fd_id, &original_path) {
            Ok(new_fd_id) => {
                active_fd_id = new_fd_id;
                // Update the HANDLE map so subsequent calls use the
                // new stream id.  `update_fd_id` swaps the fd_id
                // associated with this HANDLE without touching
                // refcount on either side (the old fd_id's row is
                // removed iff its refcount hits zero, which it will
                // because this HANDLE was the sole holder of the
                // restart-scan dir stream).
                super::handle_map::get().update_fd_id(file_handle, active_fd_id);
                // RestartScan abandons the enumeration position, so
                // anything this handle had buffered from the previous
                // scan is stale and MUST NOT be replayed:
                //
                //   RestartScan — "Set to TRUE if the scan is to start
                //   at the first entry in the directory.  Set to FALSE
                //   if resuming the scan from a previous call."
                //   https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-zwquerydirectoryfile
                //   (`NtQueryDirectoryFileEx` spells the same thing
                //   `QueryFlags & SL_RESTART_SCAN`.)
                //
                // `update_fd_id` clears the surplus as a side effect of
                // swapping rows, but it short-circuits when the daemon
                // hands back the SAME stream id (`old == new`), which
                // would leave the stale tail in place and make a
                // restarted scan emit the end of the abandoned one
                // before its own first entry.  Clear explicitly so the
                // invariant does not depend on the daemon's id
                // allocation.
                super::handle_map::get().restart_dir_scan(active_fd_id);
            }
            Err(status) => {
                log_hook_str(
                    api,
                    None,
                    Some(&original_path),
                    "RestartScan",
                    Outcome::Error(status as u32),
                );
                write_iosb(iosb, status, 0);
                return NtQueryDirOutcome::Handled(status);
            }
        }
    }

    // Validate the output buffer BEFORE touching any enumeration state.
    // Both the surplus buffer and the daemon's own cursor are consumed
    // destructively below, so bailing out after either would strand the
    // entries we can no longer re-fetch — the caller would get
    // STATUS_INVALID_PARAMETER for this call and a short listing for
    // every call after it.
    if file_information.is_null() || length == 0 {
        log_hook_str(
            api,
            None,
            Some(&original_path),
            "DirRead",
            Outcome::Error(STATUS_INVALID_PARAMETER as u32),
        );
        write_iosb(iosb, STATUS_INVALID_PARAMETER, 0);
        return NtQueryDirOutcome::Handled(STATUS_INVALID_PARAMETER);
    }

    // A pattern that is exactly `.` or `..` names no entry a scan could
    // return: NTFS and ReFS refuse it, `STATUS_OBJECT_NAME_INVALID`, on
    // every query (`agentharborfs_proto::dot_entries::pattern_is_invalid`).
    if file_name_mask.as_deref().is_some_and(dot_entries::pattern_is_invalid) {
        log_hook_str(
            api,
            None,
            Some(&original_path),
            "DirRead",
            Outcome::Error(STATUS_OBJECT_NAME_INVALID as u32),
        );
        write_iosb(iosb, STATUS_OBJECT_NAME_INVALID, 0);
        return NtQueryDirOutcome::Handled(STATUS_OBJECT_NAME_INVALID);
    }

    // Whether this query starts the scan: one that finds nothing answers
    // differently from a later one (`empty_query_status`).
    let first_query = super::handle_map::get().begin_dir_query(active_fd_id);

    // Serve anything a previous partial fill left over BEFORE asking
    // the daemon for more — see `fill_buffer_and_retain_surplus` for why
    // the shim, not the daemon, owns the un-consumed tail.  Consuming it
    // first is what makes the enumeration resumable instead of
    // truncated.
    let carried_over: Vec<DirEntryView> = super::handle_map::get()
        .take_pending_dir_entries(active_fd_id)
        .into_iter()
        .map(DirEntryView::from)
        .collect();
    let served_from_surplus = !carried_over.is_empty();
    let mut entries = if served_from_surplus {
        carried_over
    } else {
        // Fetch entries from the daemon.
        match drain_daemon_dir_entries(active_fd_id, dot_entries_listed(file_name_mask.as_deref()))
        {
            Ok(e) => e,
            Err(status) => {
                log_hook_str(
                    api,
                    None,
                    Some(&original_path),
                    "DirRead",
                    Outcome::Error(status as u32),
                );
                write_iosb(iosb, status, 0);
                return NtQueryDirOutcome::Handled(status);
            }
        }
    };

    // Apply the FileName mask — but ONLY to entries freshly fetched from
    // the daemon.
    //
    // The NT search pattern belongs to the *scan*, not to the
    // individual call: it is captured when the enumeration starts (the
    // first query on the handle, or any query with `RestartScan`) and is
    // then retained for the rest of the scan, so a continuation query's
    // `FileName` argument does not re-select which entries are visible:
    //
    //   "The FileName is used as a search expression and is captured on
    //    the very first call to NtQueryDirectoryFileEx for a given
    //    handle.  Subsequent calls to NtQueryDirectoryFileEx will use
    //    the search expression set in the first call.  The FileName
    //    parameter passed to subsequent calls will be ignored."
    //   https://learn.microsoft.com/en-us/windows/win32/api/ntifs/nf-ntifs-ntquerydirectoryfileex
    //   https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-zwquerydirectoryfile
    //
    // Entries carried over from a previous call were already filtered by
    // the pattern that started the scan.  Re-filtering them with
    // whatever this call happens to pass would drop entries the caller
    // is entitled to see — a silent truncation of exactly the kind the
    // surplus buffer exists to prevent.
    //
    // `.` and `..` go as a pair, by whether the pattern matches `.`
    // ([`dot_entries_listed`]): `?` lists `..` too.
    if !served_from_surplus {
        if let Some(mask) = file_name_mask.as_deref() {
            let mask_lower = mask.to_ascii_lowercase();
            let dots = dot_entries_listed(Some(&mask_lower));
            entries.retain(|e| {
                let name: String = std::char::decode_utf16(e.name_utf16.iter().copied())
                    .filter_map(|r| r.ok())
                    .collect();
                if dot_entries::is_dot_entry(&name) {
                    dots
                } else {
                    matches_name_mask(&name, &mask_lower)
                }
            });
        }
    }

    if entries.is_empty() {
        let status = empty_query_status(first_query);
        log_hook_str(
            api,
            None,
            Some(&original_path),
            "DirRead[no-more]",
            Outcome::Error(status as u32),
        );
        write_iosb(iosb, status, 0);
        return NtQueryDirOutcome::Handled(status);
    }

    // Format into the caller's buffer (validated above).
    let buf = file_information as *mut u8;
    let buf_len = length as usize;
    let status = match unsafe {
        fill_buffer_and_retain_surplus(
            active_fd_id,
            buf,
            buf_len,
            &entries,
            file_information_class,
            return_single_entry,
        )
    } {
        Ok(bytes_written) => {
            log_hook_str(api, None, Some(&original_path), "DirRead", Outcome::Ok);
            write_iosb(iosb, STATUS_SUCCESS, bytes_written);
            STATUS_SUCCESS
        }
        Err(status) => {
            log_hook_str(
                api,
                None,
                Some(&original_path),
                "DirRead",
                Outcome::Error(status as u32),
            );
            write_iosb(iosb, status, 0);
            status
        }
    };
    NtQueryDirOutcome::Handled(status)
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
    ) -> NTSTATUS => agentharborfs_NtQueryDirectoryFile {
        // M3.7: route daemon-proxied directory HANDLEs through the
        // daemon's overlay-aware enumeration.  Non-daemon HANDLEs
        // (or daemon File handles, find handles) pass through.
        let mask = if !FileName.is_null() {
            unicode_string_to_string(FileName)
        } else {
            None
        };
        match nt_query_directory_via_daemon(
            "NtQueryDirectoryFile",
            FileHandle,
            IoStatusBlock,
            FileInformation,
            Length,
            FileInformationClass,
            ReturnSingleEntry != 0,
            mask,
            RestartScan != 0,
        ) {
            NtQueryDirOutcome::Handled(s) => s,
            NtQueryDirOutcome::Passthrough => stackable_hooks::call_next!(
                FileHandle, Event, ApcRoutine, ApcContext, IoStatusBlock,
                FileInformation, Length, FileInformationClass,
                ReturnSingleEntry, FileName, RestartScan
            ),
        }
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
    ) -> NTSTATUS => agentharborfs_NtQueryDirectoryFileEx {
        // QueryFlags bits (winternl.h):
        //   SL_RESTART_SCAN          0x01
        //   SL_RETURN_SINGLE_ENTRY   0x02
        //   SL_INDEX_SPECIFIED       0x04  — not honored, see comment below
        //   SL_RETURN_ON_DISK_ENTRIES_ONLY 0x08 — daemon has no on-disk distinction
        const SL_RESTART_SCAN: u32 = 0x01;
        const SL_RETURN_SINGLE_ENTRY: u32 = 0x02;
        let mask = if !FileName.is_null() {
            unicode_string_to_string(FileName)
        } else {
            None
        };
        match nt_query_directory_via_daemon(
            "NtQueryDirectoryFileEx",
            FileHandle,
            IoStatusBlock,
            FileInformation,
            Length,
            FileInformationClass,
            (QueryFlags & SL_RETURN_SINGLE_ENTRY) != 0,
            mask,
            (QueryFlags & SL_RESTART_SCAN) != 0,
        ) {
            NtQueryDirOutcome::Handled(s) => s,
            NtQueryDirOutcome::Passthrough => stackable_hooks::call_next!(
                FileHandle, Event, ApcRoutine, ApcContext, IoStatusBlock,
                FileInformation, Length, FileInformationClass,
                QueryFlags, FileName
            ),
        }
    }
}

stackable_hooks::hook! {
    unsafe fn NtClose(Handle: HANDLE) -> NTSTATUS => agentharborfs_NtClose {
        // M3.6: drain the HANDLE map for daemon-proxied handles
        // closed via the NT-API.  Most code paths go through
        // kernel32!CloseHandle (which forwards to NtClose), but some
        // ntdll-direct callers (Go runtime, MSYS2 fork) bypass
        // kernel32 entirely.  Hooking NtClose covers both.  Whether
        // we found the handle in the map or not, ALWAYS pass through
        // — only the kernel can release a HANDLE.
        //
        // M3.9: at LAST close of a HANDLE that's been flagged
        // delete-on-close via `Set...DeleteFile=1`, route
        // `Request::Unlink` through the daemon after a successful
        // kernel close has released the backing-store HANDLE.  See
        // the M3.9 milestone block for the deferred-delete-on-close
        // design.
        //
        // M3.10: cross-process HANDLE resolution.  If the HANDLE is
        // unknown locally, ask the daemon whether it was duplicated
        // into us from another process (or inherited via
        // CreateProcessW).
        let mut close_result = super::handle_map::get().unregister(Handle);
        if close_result.is_none()
            && super::hooks::resolve_unknown_handle_via_daemon(Handle)
        {
            close_result = super::handle_map::get().unregister(Handle);
        }
        if close_result.is_some() {
            log_hook_str("NtClose", None, None, "HandleClose", Outcome::Ok);
        }
        let status = stackable_hooks::call_next!(Handle);
        if status >= 0 {
            if let Some(ref r) = close_result {
                // Mirror Win32 CloseHandle behavior: let a successful
                // kernel close complete delete-on-close for the physical
                // backstore file, then remove the overlay name through
                // the daemon (or end this process's hold on a shared open).
                super::hooks::complete_last_close("NtClose", r);
            }
        }
        status
    }
}

// ─── Aliases and links at the NT layer (§ 5.11) ───────────────────────────
//
// `DefineDosDevice` and `subst` are the Win32 route to a drive-letter alias;
// a process can reach the same object-manager symlink directly through
// `NtCreateSymbolicLinkObject`, which refuses the same drive-letter aliases
// the Win32 hooks refuse, so a tool that skips kernel32 (Go, an MSYS2 fork
// child, a direct-`Nt*` caller) cannot slip past.  A junction / mount point
// is set with `FSCTL_SET_REPARSE_POINT`, which `kernel32!DeviceIoControl`
// and `mklink /J` lower to `NtFsControlFile`: on a workspace object it
// becomes a link node in the branch (M2); in a writable carve-out it is
// created on the host and every access through it is classified by its
// resolved target (M3).

/// `FSCTL_SET_REPARSE_POINT` — the file-system control code that writes a
/// reparse point (junction, mount point or symlink) onto an open handle.
/// (`CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 41, METHOD_BUFFERED, FILE_SPECIAL_ACCESS)`.)
const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
/// `FSCTL_GET_REPARSE_POINT` (`CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 42,
/// METHOD_BUFFERED, FILE_ANY_ACCESS)`) — reads a handle's reparse point.
const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
/// `FSCTL_DELETE_REPARSE_POINT` (`CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 43,
/// METHOD_BUFFERED, FILE_SPECIAL_ACCESS)`) — removes a handle's reparse
/// point, leaving the object:
/// <https://learn.microsoft.com/windows-hardware/drivers/ifs/fsctl-delete-reparse-point>.
const FSCTL_DELETE_REPARSE_POINT: u32 = 0x0009_00AC;
/// The 8-byte `REPARSE_DATA_BUFFER` header (tag, data length, reserved): the
/// least `FSCTL_GET_REPARSE_POINT` output buffer that is not
/// `STATUS_BUFFER_TOO_SMALL`.
const REPARSE_DATA_BUFFER_HEADER_SIZE: u32 = 8;
const STATUS_NOT_A_REPARSE_POINT: NTSTATUS = 0xC000_0275_u32 as i32;
const STATUS_BUFFER_TOO_SMALL: NTSTATUS = 0xC000_0023_u32 as i32;

/// The workspace path of the object an open handle names, if it is one:
/// the handle's object name translated back from its backstore spelling
/// (`workspace_absolute` does that for every spelling), or the path the
/// shim registered it under.  The object name comes first because it is
/// what the handle actually opened — after the daemon followed any links
/// on the way, which the registered (requested) path does not reflect.
fn handle_workspace_path(handle: HANDLE) -> Option<String> {
    query_handle_nt_name(handle)
        .and_then(|name| super::workspace_absolute(&name))
        .or_else(|| {
            super::handle_map::get()
                .lookup(handle)
                .map(|entry| entry.original_path.to_string_lossy().into_owned())
        })
}

/// `FSCTL_SET_REPARSE_POINT` on a workspace object
/// (Windows-Sandbox-Transparency M2): a junction or symbolic link becomes a
/// link node in the branch (`Request::LinkCreate`), and the call never
/// reaches NTFS — a reparse point on the backstore copy would be followed
/// by the kernel to the HOST target (measured in milestone M1; see the M2
/// notes of `Windows-Sandbox-Transparency.milestones.org`).
/// Another name-surrogate tag is refused for the same reason.  `None` when
/// the call is not for this path (not a workspace object, a malformed
/// buffer, or a tag that redirects nothing).
unsafe fn set_reparse_point_in_branch(
    handle: HANDLE,
    iosb: *mut IO_STATUS_BLOCK,
    buf: &[u8],
) -> Option<NTSTATUS> {
    use super::links::{SetReparseRoute, route_set_reparse};
    let link_path = handle_workspace_path(handle)?;
    // Only a workspace object becomes a link node (the registered path is
    // workspace-absolute already; the object name may not be).
    super::workspace_absolute(&link_path)?;
    let tag = super::links::reparse_tag_of(buf)?;
    let kind = match route_set_reparse(tag) {
        SetReparseRoute::LinkNode(kind) => kind,
        SetReparseRoute::PassThrough => return None,
        SetReparseRoute::Refuse => {
            log_hook_str(
                "NtFsControlFile",
                Some(&link_path),
                None,
                "refused-unsupported-name-surrogate",
                Outcome::Error(STATUS_ACCESS_DENIED as u32),
            );
            write_iosb(iosb, STATUS_ACCESS_DENIED, 0);
            return Some(STATUS_ACCESS_DENIED);
        }
    };
    let Some(target) = super::reparse_substitute_name(buf) else {
        write_iosb(iosb, STATUS_INVALID_PARAMETER, 0);
        return Some(STATUS_INVALID_PARAMETER);
    };
    let status = match send_daemon_request(Request::link_create(
        link_path.clone(),
        target.clone(),
        kind,
        true,
    )) {
        Some(Ok(Response::LinkCreate(_))) => {
            // The handle now names the link, as it does on NTFS once the
            // reparse point is set: `FSCTL_GET_REPARSE_POINT` and
            // `FSCTL_DELETE_REPARSE_POINT` on this same handle answer for the
            // link (the mirror of `delete_reparse_point_in_branch` clearing
            // the tag). Until 2026-10-05 the handle kept the tag it was
            // opened with, 0, so a set followed by a get on one handle failed
            // `STATUS_NOT_A_REPARSE_POINT` (`drive_alias_probe features`).
            super::handle_map::get().set_reparse_tag(handle, tag);
            STATUS_SUCCESS
        }
        Some(Ok(ref resp @ Response::Error(_))) => daemon_error_to_ntstatus(resp),
        Some(Ok(_)) => STATUS_UNSUCCESSFUL,
        Some(Err(_)) | None => STATUS_DAEMON_UNREACHABLE,
    };
    let outcome = if status >= 0 {
        Outcome::Ok
    } else {
        Outcome::Error(status as u32)
    };
    log_hook_str(
        "NtFsControlFile",
        Some(&link_path),
        Some(&target),
        "LinkCreate",
        outcome,
    );
    write_iosb(iosb, status, 0);
    Some(status)
}

/// `FSCTL_GET_REPARSE_POINT` on a handle that names a link node itself:
/// the reparse buffer NTFS would return for that link, built from the node
/// (`Request::LinkQuery`).  `None` for any other handle — its object is a
/// real one (a placeholder is never a reparse point; a host object answers
/// for itself), so the file system answers.
unsafe fn get_reparse_point_from_branch(
    handle: HANDLE,
    iosb: *mut IO_STATUS_BLOCK,
    out: *mut core::ffi::c_void,
    out_len: u32,
) -> Option<NTSTATUS> {
    if super::handle_map::get().reparse_tag(handle) == 0 {
        return None;
    }
    let link_path = handle_workspace_path(handle)?;
    let (status, written) = match super::links::query_link(&link_path) {
        super::links::LinkAnswer::Link { target, kind } => {
            match super::links::reparse_data_buffer(kind, &target) {
                Some(_) if out.is_null() || out_len < REPARSE_DATA_BUFFER_HEADER_SIZE => {
                    (STATUS_BUFFER_TOO_SMALL, 0)
                }
                Some(buffer) => {
                    let n = buffer.len().min(out_len as usize);
                    unsafe {
                        std::ptr::copy_nonoverlapping(buffer.as_ptr(), out as *mut u8, n);
                    }
                    if n < buffer.len() {
                        (STATUS_BUFFER_OVERFLOW, n)
                    } else {
                        (STATUS_SUCCESS, n)
                    }
                }
                None => (STATUS_NOT_A_REPARSE_POINT, 0),
            }
        }
        super::links::LinkAnswer::NotALink => (STATUS_NOT_A_REPARSE_POINT, 0),
        super::links::LinkAnswer::Error(errno) => (posix_errno_to_ntstatus(errno), 0),
        super::links::LinkAnswer::Unreachable => (STATUS_DAEMON_UNREACHABLE, 0),
    };
    let outcome = if status >= 0 {
        Outcome::Ok
    } else {
        Outcome::Error(status as u32)
    };
    log_hook_str(
        "NtFsControlFile",
        Some(&link_path),
        None,
        "LinkQuery",
        outcome,
    );
    write_iosb(iosb, status, written);
    Some(status)
}

/// `FSCTL_DELETE_REPARSE_POINT` on a handle that names a link node itself
/// (Windows-Sandbox-Transparency M3): the request is checked as NTFS checks
/// it (`links::check_delete_reparse`), then the node loses its reparse data
/// and stays behind as an empty directory or file (`Request::LinkDelete`),
/// and the handle stops reporting a reparse point.  `None` for any other
/// handle: its object is a real one (a placeholder is never a reparse point;
/// a host object answers for itself), so the file system answers.
unsafe fn delete_reparse_point_in_branch(
    handle: HANDLE,
    iosb: *mut IO_STATUS_BLOCK,
    buf: &[u8],
) -> Option<NTSTATUS> {
    const EINVAL: u32 = 22;
    let link_tag = super::handle_map::get().reparse_tag(handle);
    if link_tag == 0 {
        return None;
    }
    let link_path = handle_workspace_path(handle)?;
    let status = match super::links::check_delete_reparse(buf, link_tag) {
        Err(status) => status,
        Ok(()) => match send_daemon_request(Request::link_delete(link_path.clone())) {
            Some(Ok(Response::LinkDelete(_))) => {
                super::handle_map::get().set_reparse_tag(handle, 0);
                STATUS_SUCCESS
            }
            Some(Ok(Response::Error(err))) if err.code == Some(EINVAL) => {
                STATUS_NOT_A_REPARSE_POINT
            }
            Some(Ok(ref resp @ Response::Error(_))) => daemon_error_to_ntstatus(resp),
            Some(Ok(_)) => STATUS_UNSUCCESSFUL,
            Some(Err(_)) | None => STATUS_DAEMON_UNREACHABLE,
        },
    };
    let outcome = if status >= 0 {
        Outcome::Ok
    } else {
        Outcome::Error(status as u32)
    };
    log_hook_str(
        "NtFsControlFile",
        Some(&link_path),
        None,
        "LinkDelete",
        outcome,
    );
    write_iosb(iosb, status, 0);
    Some(status)
}

/// Where a drive-letter `NtCreateSymbolicLinkObject` would put its link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DriveLinkPlace {
    /// The session's private device map: a session-owned alias.
    SessionMap,
    /// A DOS-device directory of the host (`\GLOBAL??`, a logon session's
    /// `\Sessions\<n>\DosDevices\<luid>`, or `\??` in a process the shim
    /// could not bind) — never.
    HostMap,
    /// Some other object directory: not a device map, left to the kernel.
    Elsewhere,
}

/// Classify a drive-letter link's fully-qualified name (its root directory's
/// name joined with the relative name). Pure, so it is unit-tested.
fn drive_link_place(
    full_name: &str,
    bound: bool,
    session_directory: Option<&str>,
) -> DriveLinkPlace {
    if super::alias_broker::names_session_map(full_name, bound, session_directory) {
        return DriveLinkPlace::SessionMap;
    }
    let parent = full_name.rsplit_once('\\').map(|(p, _)| p).unwrap_or("");
    let lower = parent.to_ascii_lowercase();
    let components: Vec<&str> = lower.split('\\').filter(|c| !c.is_empty()).collect();
    let host_dos_devices = matches!(
        components.as_slice(),
        ["global??"] | ["??"] | ["dosdevices"]
    ) || matches!(components.as_slice(), ["sessions", _, "dosdevices", _]);
    if host_dos_devices {
        DriveLinkPlace::HostMap
    } else {
        DriveLinkPlace::Elsewhere
    }
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtOpenSymbolicLinkObject(
        LinkHandle: *mut HANDLE,
        DesiredAccess: u32,
        ObjectAttributes: *const OBJECT_ATTRIBUTES,
    ) -> NTSTATUS;
}

stackable_hooks::hook! {
    unsafe fn NtCreateSymbolicLinkObject(
        LinkHandle: *mut HANDLE,
        DesiredAccess: u32,
        ObjectAttributes: *const OBJECT_ATTRIBUTES,
        LinkTarget: *const UNICODE_STRING
    ) -> NTSTATUS => agentharborfs_NtCreateSymbolicLinkObject {
        // A drive-letter link (`\??\X:`, or `X:` under a directory handle) is
        // a drive-letter alias (§ 1.2): in the session's private map it is a
        // session-owned entry the launcher's broker makes; in a host DOS-device
        // directory it is refused.
        if !ObjectAttributes.is_null() {
            let oa = unsafe { &*ObjectAttributes };
            if let Some(name) = unicode_string_to_string(oa.ObjectName) {
                let leaf = name.rsplit('\\').next().unwrap_or(&name);
                if let Some(letter) = ah_win_device_map::alias::drive_letter_of_device_name(leaf) {
                    let full_name = if oa.RootDirectory.is_null() {
                        Some(name.clone())
                    } else {
                        // SAFETY: the caller's root directory handle, live for
                        // the call.
                        unsafe { ah_win_device_map::object_name(oa.RootDirectory) }
                            .ok()
                            .map(|root| format!(r"{}\{}", root.trim_end_matches('\\'), leaf))
                    };
                    let session_directory = std::env::var(ah_win_device_map::ENV_DEVICE_MAP_DIRECTORY).ok();
                    let place = match &full_name {
                        Some(full) => drive_link_place(full, super::device_map_bound(), session_directory.as_deref()),
                        // A root we cannot name: fail closed.
                        None => DriveLinkPlace::HostMap,
                    };
                    match place {
                        DriveLinkPlace::Elsewhere => {}
                        DriveLinkPlace::HostMap => {
                            log_hook_str(
                                "NtCreateSymbolicLinkObject",
                                full_name.as_deref().or(Some(&name)),
                                None,
                                "refused-host-drive-alias",
                                Outcome::Error(STATUS_ACCESS_DENIED as u32),
                            );
                            return STATUS_ACCESS_DENIED;
                        }
                        DriveLinkPlace::SessionMap => {
                            let target = unicode_string_to_string(LinkTarget);
                            let status = unsafe {
                                create_session_drive_link(LinkHandle, DesiredAccess, oa.Attributes, letter, target, session_directory.as_deref())
                            };
                            let outcome = if status >= 0 { Outcome::Ok } else { Outcome::Error(status as u32) };
                            log_hook_str("NtCreateSymbolicLinkObject", Some(&name), None, "session-drive-alias", outcome);
                            return status;
                        }
                    }
                }
            }
        }
        stackable_hooks::call_next!(LinkHandle, DesiredAccess, ObjectAttributes, LinkTarget)
    }
}

/// Have the broker create `<letter>:` in the session's map (an exclusive,
/// raw definition — `NtCreateSymbolicLinkObject` fails on an existing name)
/// and return the caller a handle to it, opened with the access it asked
/// for. The link is the session's, like any alias: it outlives the handle.
unsafe fn create_session_drive_link(
    link_handle: *mut HANDLE,
    desired_access: u32,
    attributes: u32,
    letter: char,
    target: Option<String>,
    session_directory: Option<&str>,
) -> NTSTATUS {
    const OBJ_INHERIT: u32 = 0x2;
    const OBJ_CASE_INSENSITIVE: u32 = 0x40;
    if link_handle.is_null() {
        return STATUS_INVALID_PARAMETER;
    }
    if super::alias_broker::broker_pipe().is_none() || super::is_reserved_drive_letter(letter) {
        return STATUS_ACCESS_DENIED;
    }
    let Some(directory) = session_directory else {
        return STATUS_ACCESS_DENIED;
    };
    let code = super::alias_broker::send(&ah_win_device_map::alias::AliasRequest {
        flags: ah_win_device_map::alias::DDD_RAW_TARGET_PATH,
        letter,
        target,
        exclusive: true,
    });
    if code != 0 {
        return super::alias_broker::ntstatus_for(code);
    }
    let name: Vec<u16> = format!(r"{}\{letter}:", directory.trim_end_matches('\\'))
        .encode_utf16()
        .collect();
    let us = UNICODE_STRING {
        Length: (name.len() * 2) as u16,
        MaximumLength: (name.len() * 2) as u16,
        Buffer: name.as_ptr(),
    };
    let oa = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: std::ptr::null_mut(),
        ObjectName: &us,
        Attributes: OBJ_CASE_INSENSITIVE | (attributes & OBJ_INHERIT),
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    // SAFETY: every pointer is live for the call; `link_handle` was checked.
    unsafe { NtOpenSymbolicLinkObject(link_handle, desired_access, &oa) }
}

// ─── What a redirected drive letter reports (§ 1.2, § 5.8) ─────────────────
//
// The § 5.8 map points each redirected drive letter at the session's
// AgentHarborFS branch (`\Device\…\branches\<id>`, or its `@<L>` view of
// another drive), so the letter's symbolic link in the private directory
// names the branch.  Every API that reads a drive letter's definition reads
// that link — `QueryDosDeviceW` / `QueryDosDeviceA` open `\??\<L>:` and call
// `NtQuerySymbolicLinkObject`, and so do MSYS2's and Cygwin's drive mappings
// and any direct `Nt*` caller — so before this hook a sandboxed process was
// told the branch's location where the host answers `\Device\HarddiskVolumeN`
// (issue `2026-10-03-querydosdevice-reports-the-branch-for-a-redirected-drive-inside-the-sandbox`, fixed in `1b5138cd13`).
// § 1.2: within the boundary "the APIs that report on [operations] answer as
// they would there".
//
// The hook answers a query on one of the launcher's redirect links with the
// letter's pre-redirect NT device name, which the launcher resolved outside
// the redirect and published (`ah_win_device_map::ENV_DRIVE_VOLUME_IDENTITIES`,
// the `nt_form` the host's own `QueryDosDeviceW` returned).  It changes the
// report and nothing else: the link itself, and every path resolved through
// it, still lead into the branch.  The shim's own reads of the live map
// (`super::live_query_dos_device` — the T8 fallback gate must see the
// redirect target) run under a hook guard and reach the unhooked function.
// A session alias (M5) is a different link in the same directory, on a
// letter the launcher never redirects, and keeps its own answer; a link
// anywhere else — `\GLOBAL??\C:`, the logon session's map — is the host's
// and is never touched.

/// The session's private device-map directory, as the launcher published it
/// (an absolute object path).  Latched: a launch-time property.
fn session_device_map_directory() -> Option<&'static str> {
    static DIRECTORY: once_cell::sync::OnceCell<Option<String>> = once_cell::sync::OnceCell::new();
    DIRECTORY
        .get_or_init(|| std::env::var(ah_win_device_map::ENV_DEVICE_MAP_DIRECTORY).ok())
        .as_deref()
}

/// The pre-redirect identity of the drive letter a symbolic link object is
/// the § 5.8 redirect of: `link_name` (the object's full name, from
/// `NtQueryObject`) is a drive letter in the session's private `directory`
/// and the launcher published an identity for that letter.  `None` for a
/// link anywhere else and for a letter the launcher did not redirect — a
/// session alias.  Pure, so it is unit-tested.
fn redirect_identity_of_link<'a>(
    link_name: &str,
    directory: Option<&str>,
    identities: &'a [ah_win_device_map::DriveVolumeIdentity],
) -> Option<&'a ah_win_device_map::DriveVolumeIdentity> {
    // Only the directory's absolute name: the object manager reports a link's
    // full name, never the caller's `\??` spelling of it.
    if !super::alias_broker::names_session_map(link_name, false, directory) {
        return None;
    }
    let leaf = link_name.rsplit('\\').next()?;
    let letter = ah_win_device_map::alias::drive_letter_of_device_name(leaf)?;
    identities
        .iter()
        .find(|identity| identity.drive_letter.eq_ignore_ascii_case(&letter))
}

/// What `NtQuerySymbolicLinkObject` returns for a link whose target is
/// `target_chars` UTF-16 units long and stored, as the system stores the links
/// it creates for volumes, with a terminating NUL — so the link's
/// `MaximumLength` is two bytes more than its `Length`.
///
/// The object manager's contract (ReactOS `NtQuerySymbolicLinkObject`,
/// <https://github.com/reactos/reactos/blob/master/ntoskrnl/ob/oblink.c>,
/// matching <https://learn.microsoft.com/windows-hardware/drivers/ddi/wdm/nf-wdm-zwquerysymboliclinkobject>):
/// with a `ReturnedLength` the caller is given the whole stored value
/// (`MaximumLength` bytes), without one only `Length` bytes; a buffer smaller
/// than that fails with `STATUS_BUFFER_TOO_SMALL` and writes nothing; either
/// way `ReturnedLength` receives `MaximumLength`.  Pure.
#[derive(Debug, PartialEq, Eq)]
struct SymbolicLinkReply {
    status: NTSTATUS,
    /// Bytes of the stored value copied to the caller's buffer.
    copied_bytes: usize,
    /// The `Length` the caller's `UNICODE_STRING` is given on success.
    length: u16,
    /// What `*ReturnedLength` receives.
    returned_length: u32,
}

fn symbolic_link_reply(
    target_chars: usize,
    caller_maximum_bytes: u16,
    wants_returned_length: bool,
) -> Option<SymbolicLinkReply> {
    let length = u16::try_from(target_chars.checked_mul(2)?).ok()?;
    let maximum = length.checked_add(2)?;
    let used = if wants_returned_length {
        maximum
    } else {
        length
    };
    Some(if caller_maximum_bytes >= used {
        SymbolicLinkReply {
            status: 0,
            copied_bytes: usize::from(used),
            length,
            returned_length: u32::from(maximum),
        }
    } else {
        SymbolicLinkReply {
            status: STATUS_BUFFER_TOO_SMALL,
            copied_bytes: 0,
            length: 0,
            returned_length: u32::from(maximum),
        }
    })
}

stackable_hooks::hook! {
    unsafe fn NtQuerySymbolicLinkObject(
        LinkHandle: HANDLE,
        LinkTarget: *mut UNICODE_STRING,
        ReturnedLength: *mut u32
    ) -> NTSTATUS => agentharborfs_NtQuerySymbolicLinkObject {
        // The kernel's answer first: an invalid handle, a handle without
        // `SYMBOLIC_LINK_QUERY` or an unwritable buffer keeps the kernel's own
        // error, exactly as outside the sandbox. Only an answer — or a
        // too-small buffer for the branch's longer name — is replaced.
        let status = stackable_hooks::call_next!(LinkHandle, LinkTarget, ReturnedLength);
        if (status < 0 && status != STATUS_BUFFER_TOO_SMALL) || LinkTarget.is_null() {
            return status;
        }
        let identities = super::redirected_drive_identities();
        if identities.is_empty() {
            return status;
        }
        // SAFETY: `LinkHandle` is the caller's handle, which the kernel just
        // accepted for a query.
        let Ok(name) = (unsafe { ah_win_device_map::object_name(LinkHandle) }) else {
            return status;
        };
        let Some(identity) = redirect_identity_of_link(&name, session_device_map_directory(), identities) else {
            return status;
        };
        let target: Vec<u16> = identity.nt_form.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: non-null, and the kernel accepted it as the caller's
        // `UNICODE_STRING` for this call.
        let caller = unsafe { &mut *LinkTarget };
        // What the kernel already wrote into the caller's buffer (the
        // branch's name), so none of it is left behind the host's.
        let kernel_written = if status < 0 {
            0
        } else if ReturnedLength.is_null() {
            usize::from(caller.Length)
        } else {
            // SAFETY: the kernel just wrote it.
            (unsafe { *ReturnedLength }) as usize
        }
        .min(usize::from(caller.MaximumLength));
        let Some(reply) = symbolic_link_reply(target.len() - 1, caller.MaximumLength, !ReturnedLength.is_null()) else {
            return status;
        };
        if reply.status >= 0 {
            let buffer = caller.Buffer as *mut u8;
            let source = target.as_ptr() as *const u8;
            // SAFETY: `reply.copied_bytes` is at most the caller's
            // `MaximumLength` (checked by `symbolic_link_reply`) and at most
            // `target`'s size in bytes; the zeroed tail stays within what the
            // kernel wrote, itself within `MaximumLength`.
            unsafe {
                std::ptr::copy_nonoverlapping(source, buffer, reply.copied_bytes);
                if kernel_written > reply.copied_bytes {
                    std::ptr::write_bytes(buffer.add(reply.copied_bytes), 0, kernel_written - reply.copied_bytes);
                }
            }
            caller.Length = reply.length;
        } else if kernel_written > 0 {
            // The host's answer does not fit where the branch's did: fail as
            // the kernel would, with nothing of the branch's name left behind.
            // SAFETY: the kernel wrote these bytes, within `MaximumLength`.
            unsafe { std::ptr::write_bytes(caller.Buffer as *mut u8, 0, kernel_written) };
            caller.Length = 0;
        }
        if !ReturnedLength.is_null() {
            // SAFETY: the caller's out-pointer, which the kernel just wrote.
            unsafe { *ReturnedLength = reply.returned_length };
        }
        let outcome = if reply.status >= 0 { Outcome::Ok } else { Outcome::Error(reply.status as u32) };
        log_hook_str("NtQuerySymbolicLinkObject", Some(&name), Some(&identity.nt_form), "redirected-drive-host-volume", outcome);
        reply.status
    }
}

stackable_hooks::hook! {
    unsafe fn NtFsControlFile(
        FileHandle: HANDLE,
        Event: HANDLE,
        ApcRoutine: *const core::ffi::c_void,
        ApcContext: *const core::ffi::c_void,
        IoStatusBlock: *mut IO_STATUS_BLOCK,
        FsControlCode: u32,
        InputBuffer: *const core::ffi::c_void,
        InputBufferLength: u32,
        OutputBuffer: *mut core::ffi::c_void,
        OutputBufferLength: u32
    ) -> NTSTATUS => agentharborfs_NtFsControlFile {
        // A HANDLE another process passed to this one names the link its
        // owner's does once it is resolved (`super::passed_handles`).
        if (FsControlCode == FSCTL_GET_REPARSE_POINT
            || FsControlCode == FSCTL_DELETE_REPARSE_POINT)
            && super::handle_map::get().lookup_fd_id(FileHandle).is_none()
        {
            super::hooks::resolve_unknown_handle_via_daemon(FileHandle);
        }
        // Reading a link created in the workspace: answered from its node.
        if FsControlCode == FSCTL_GET_REPARSE_POINT {
            if let Some(status) = unsafe {
                get_reparse_point_from_branch(FileHandle, IoStatusBlock, OutputBuffer, OutputBufferLength)
            } {
                return status;
            }
        }
        // Removing a link's reparse data: the node stays, as an empty
        // directory or file (Windows-Sandbox-Transparency M3).
        if FsControlCode == FSCTL_DELETE_REPARSE_POINT {
            let buf: &[u8] = if InputBuffer.is_null() {
                &[]
            } else {
                unsafe {
                    std::slice::from_raw_parts(InputBuffer as *const u8, InputBufferLength as usize)
                }
            };
            if let Some(status) = unsafe { delete_reparse_point_in_branch(FileHandle, IoStatusBlock, buf) } {
                return status;
            }
        }
        // A reparse-point write on a workspace object becomes a link node in
        // the branch, never a reparse point in the backstore
        // (Windows-Sandbox-Transparency M2).  Anywhere else — a writable
        // carve-out — the link is created on the host, which is host state by
        // declaration; every later access through it is classified by its
        // resolved target (`super::resolve_carveout_links`), so it is not
        // refused (Windows-Sandbox-Transparency M3, § 1.2).
        if FsControlCode == FSCTL_SET_REPARSE_POINT
            && !InputBuffer.is_null()
            && InputBufferLength as usize >= 8
        {
            let buf = unsafe {
                std::slice::from_raw_parts(InputBuffer as *const u8, InputBufferLength as usize)
            };
            if let Some(status) = unsafe { set_reparse_point_in_branch(FileHandle, IoStatusBlock, buf) } {
                return status;
            }
        }
        stackable_hooks::call_next!(
            FileHandle, Event, ApcRoutine, ApcContext, IoStatusBlock, FsControlCode,
            InputBuffer, InputBufferLength, OutputBuffer, OutputBufferLength
        )
    }
}

// ─── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// A rename buffer asks the daemon for what its first field says:
    /// `ReplaceIfExists` (a BOOLEAN) for `FileRenameInformation` /
    /// `FileRenameInfo`, the known `FILE_RENAME_*` flags (a ULONG) for the
    /// `Ex` classes; a buffer too short for it, or none, asks for nothing.
    /// Until 2026-10-07 every handle rename was sent as a replacing one
    /// (issue `2026-10-07-a-rename-that-may-not-replace-replaces-an-existing-workspace-object`, fixed in `aab5cb9cc3`).
    #[test]
    fn a_rename_buffer_asks_for_the_replace_its_caller_set() {
        let ask = |bytes: &[u8], ex: bool| {
            // SAFETY: the buffer holds `bytes.len()` readable bytes.
            unsafe { rename_info_request(bytes.as_ptr().cast(), bytes.len() as u32, ex) }
        };
        let mut buf = [0u8; 24];
        assert!(!ask(&buf, false).replace_if_exists());
        buf[0] = 1;
        assert_eq!(
            ask(&buf, false),
            WindowsRename::with_flags(WindowsRename::REPLACE_IF_EXISTS)
        );
        // Ex: REPLACE | POSIX | IGNORE_READONLY, and bits the daemon does
        // not judge (SUPPRESS_PIN_STATE_INHERITANCE, 0x4) dropped.
        buf[0..4].copy_from_slice(&(0x1u32 | 0x2 | 0x4 | 0x40).to_le_bytes());
        assert_eq!(
            ask(&buf, true),
            WindowsRename::with_flags(
                WindowsRename::REPLACE_IF_EXISTS
                    | WindowsRename::POSIX_SEMANTICS
                    | WindowsRename::IGNORE_READONLY_ATTRIBUTE
            )
        );
        buf[0..4].copy_from_slice(&0x2u32.to_le_bytes());
        let posix_only = ask(&buf, true);
        assert!(posix_only.posix_semantics() && !posix_only.replace_if_exists());
        assert_eq!(ask(&buf[..3], true), WindowsRename::default());
        assert_eq!(ask(&[], false), WindowsRename::default());
        // SAFETY: a NULL buffer is not read.
        assert_eq!(
            unsafe { rename_info_request(std::ptr::null(), 24, true) },
            WindowsRename::default()
        );
    }

    #[test]
    fn an_nt_open_asks_for_an_inheritable_handle_with_obj_inherit() {
        let mut attributes = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: std::ptr::null_mut(),
            ObjectName: std::ptr::null(),
            Attributes: 0x40, // OBJ_CASE_INSENSITIVE
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        assert!(!object_attributes_inherit(std::ptr::null()));
        assert!(!object_attributes_inherit(&attributes));
        attributes.Attributes |= 0x2; // OBJ_INHERIT
        assert!(object_attributes_inherit(&attributes));
    }

    /// `IoStatusBlock.Information` of every disposition, on a file the open
    /// found and on one it made, as NTFS reports them (measured by
    /// `e2e_windows_sandbox_an_open_reports_what_it_did_as_on_the_host`).
    /// Until 2026-10-06 every forwarded open reported `FILE_OPENED`
    /// (issue `2026-10-05-replacing-a-workspace-file-reports-a-new-file`, fixed in `ec3e088bb3`).
    #[test]
    fn an_open_reports_what_it_did_in_its_information() {
        for (disposition, found, made) in [
            (FILE_SUPERSEDE, FILE_SUPERSEDED, FILE_CREATED),
            (FILE_OPEN, FILE_OPENED, FILE_CREATED),
            (FILE_CREATE, FILE_OPENED, FILE_CREATED),
            (FILE_OPEN_IF, FILE_OPENED, FILE_CREATED),
            (FILE_OVERWRITE, FILE_OVERWRITTEN, FILE_CREATED),
            (FILE_OVERWRITE_IF, FILE_OVERWRITTEN, FILE_CREATED),
        ] {
            assert_eq!(
                nt_open_information(disposition, false),
                found,
                "{disposition}"
            );
            assert_eq!(
                nt_open_information(disposition, true),
                made,
                "{disposition}"
            );
        }
        assert_eq!(
            (FILE_SUPERSEDED, FILE_OPENED, FILE_CREATED, FILE_OVERWRITTEN),
            (0, 1, 2, 3),
            "the `wdm.h` values"
        );
    }

    fn identities() -> Vec<ah_win_device_map::DriveVolumeIdentity> {
        vec![
            ah_win_device_map::DriveVolumeIdentity {
                drive_letter: 'C',
                guid_form: r"\\?\Volume{0000000c-0000-0000-0000-000000000000}".to_string(),
                nt_form: r"\Device\HarddiskVolume3".to_string(),
            },
            ah_win_device_map::DriveVolumeIdentity {
                drive_letter: 'D',
                guid_form: r"\\?\Volume{0000000d-0000-0000-0000-000000000000}".to_string(),
                nt_form: r"\Device\HarddiskVolume7".to_string(),
            },
        ]
    }

    #[test]
    fn only_the_launchers_redirect_links_report_the_host_volume() {
        let dir = Some(r"\Sessions\0\DosDevices\00000000-0001\ah-sandbox-7");
        let ids = identities();
        let nt = |name: &str, dir: Option<&str>| {
            redirect_identity_of_link(name, dir, &ids).map(|i| i.nt_form.clone())
        };
        // The launcher's redirect of each drive, in any case.
        assert_eq!(
            nt(r"\Sessions\0\DosDevices\00000000-0001\ah-sandbox-7\C:", dir).as_deref(),
            Some(r"\Device\HarddiskVolume3")
        );
        assert_eq!(
            nt(r"\SESSIONS\0\DOSDEVICES\00000000-0001\AH-SANDBOX-7\d:", dir).as_deref(),
            Some(r"\Device\HarddiskVolume7")
        );
        // A session alias (M5): a letter the launcher did not redirect.
        assert_eq!(
            nt(r"\Sessions\0\DosDevices\00000000-0001\ah-sandbox-7\X:", dir),
            None
        );
        // The host's own links, another session's directory, a name that is
        // not a drive letter, and no session at all.
        assert_eq!(nt(r"\GLOBAL??\C:", dir), None);
        assert_eq!(nt(r"\Sessions\0\DosDevices\00000000-0001\C:", dir), None);
        assert_eq!(
            nt(r"\Sessions\0\DosDevices\00000000-0001\ah-sandbox-8\C:", dir),
            None
        );
        assert_eq!(
            nt(
                r"\Sessions\0\DosDevices\00000000-0001\ah-sandbox-7\COM1",
                dir
            ),
            None
        );
        assert_eq!(
            nt(
                r"\Sessions\0\DosDevices\00000000-0001\ah-sandbox-7\C:",
                None
            ),
            None
        );
        // `\??` is the caller's spelling, never an object's own name.
        assert_eq!(nt(r"\??\C:", dir), None);
    }

    #[test]
    fn a_redirect_link_answers_as_a_volume_link_the_system_created() {
        // `\Device\HarddiskVolume3`: 23 characters, stored with a NUL.
        let ok = |copied_bytes, returned_length| SymbolicLinkReply {
            status: 0,
            copied_bytes,
            length: 46,
            returned_length,
        };
        let too_small = SymbolicLinkReply {
            status: STATUS_BUFFER_TOO_SMALL,
            copied_bytes: 0,
            length: 0,
            returned_length: 48,
        };
        // With a `ReturnedLength`, the whole stored value (NUL included).
        assert_eq!(symbolic_link_reply(23, 48, true), Some(ok(48, 48)));
        assert_eq!(symbolic_link_reply(23, 4096, true), Some(ok(48, 48)));
        assert_eq!(symbolic_link_reply(23, 46, true), Some(too_small));
        // Without one, only `Length` bytes.
        assert_eq!(symbolic_link_reply(23, 46, false), Some(ok(46, 48)));
        assert_eq!(
            symbolic_link_reply(23, 45, false),
            Some(SymbolicLinkReply {
                status: STATUS_BUFFER_TOO_SMALL,
                copied_bytes: 0,
                length: 0,
                returned_length: 48,
            })
        );
        // A target no `UNICODE_STRING` can hold is not answered.
        assert_eq!(symbolic_link_reply(40_000, u16::MAX, true), None);
    }

    #[test]
    fn drive_letter_links_are_placed_by_the_directory_they_name() {
        let dir = Some(r"\Sessions\0\DosDevices\00000000-0001\ah-sandbox-7");
        let place = |full: &str, bound: bool| drive_link_place(full, bound, dir);
        assert_eq!(place(r"\??\X:", true), DriveLinkPlace::SessionMap);
        assert_eq!(
            place(
                r"\Sessions\0\DosDevices\00000000-0001\ah-sandbox-7\X:",
                false
            ),
            DriveLinkPlace::SessionMap
        );
        // Unbound, `\??` is the logon session's map: the host's.
        assert_eq!(place(r"\??\X:", false), DriveLinkPlace::HostMap);
        assert_eq!(place(r"\GLOBAL??\X:", true), DriveLinkPlace::HostMap);
        assert_eq!(
            place(r"\Sessions\0\DosDevices\00000000-0001\X:", true),
            DriveLinkPlace::HostMap
        );
        assert_eq!(
            place(r"\Sessions\2\DosDevices\00000000-00ff\X:", true),
            DriveLinkPlace::HostMap
        );
        // An application's own object directory is not a device map.
        assert_eq!(
            place(r"\BaseNamedObjects\MyApp\X:", true),
            DriveLinkPlace::Elsewhere
        );
        // No session map at all (§ 5.8 safety net off): `\??` is the host's.
        assert_eq!(
            drive_link_place(r"\??\X:", false, None),
            DriveLinkPlace::HostMap
        );
    }
    use crate::windows::handle_map;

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
        let out =
            unicode_string_to_string(&us as *const UNICODE_STRING).expect("should decode utf-16");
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
    fn object_attributes_path_rejects_unknown_handle_relative() {
        let (us, _buf) = make_unicode_string("foo.txt");
        let oa = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: 0x1234 as HANDLE,
            ObjectName: &us as *const UNICODE_STRING,
            Attributes: 0,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let out = object_attributes_path(&oa as *const OBJECT_ATTRIBUTES);
        assert!(
            out.is_none(),
            "unknown handle-relative paths must return None so the hook can pass through"
        );
    }

    #[test]
    fn object_attributes_path_resolves_registered_handle_relative() {
        let root = 0x1234_5678 as HANDLE;
        let fd_id = 0xabc0_ffee;
        handle_map::get().register(
            root,
            std::ffi::OsString::from(r"D:\workspace\checkout"),
            handle_map::HandleKind::Directory,
            fd_id,
        );

        let (us, _buf) = make_unicode_string(r"c_code\a.txt");
        let oa = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: root,
            ObjectName: &us as *const UNICODE_STRING,
            Attributes: 0,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let out =
            object_attributes_path(&oa as *const OBJECT_ATTRIBUTES).expect("path should resolve");
        assert_eq!(out, r"D:\workspace\checkout\c_code\a.txt");

        let _ = handle_map::get().unregister(root);
    }

    #[test]
    fn object_attributes_path_normalizes_registered_handle_relative_parent() {
        let root = 0x1234_5679 as HANDLE;
        let fd_id = 0xabc0_ffef;
        handle_map::get().register(
            root,
            std::ffi::OsString::from(r"D:\workspace\checkout\dir"),
            handle_map::HandleKind::Directory,
            fd_id,
        );

        let (us, _buf) = make_unicode_string(r"..\sibling.txt");
        let oa = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: root,
            ObjectName: &us as *const UNICODE_STRING,
            Attributes: 0,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let out =
            object_attributes_path(&oa as *const OBJECT_ATTRIBUTES).expect("path should resolve");
        assert_eq!(out, r"D:\workspace\checkout\sibling.txt");

        let _ = handle_map::get().unregister(root);
    }

    /// Regression: Windows' console driver opens its sub-objects with
    /// `RootDirectory` = the `\Device\ConDrv\Connect` handle and a
    /// leading-backslash relative `ObjectName` (`\Reference`, `\Input`,
    /// `\Output`, `\Server`).  Those must resolve through the handle
    /// map — which returns `None` for the unregistered console handle,
    /// so the hook passes through to ntdll.
    ///
    /// Before the fix, the leading `\` made them look absolute, the M4
    /// outside-workspace write-deny classified `\Reference` as a
    /// filesystem path on the current drive, and every console-object
    /// open was answered `STATUS_ACCESS_DENIED` (760 times in one Nim
    /// bootstrap bench run).
    #[test]
    fn object_attributes_path_treats_condrv_leading_slash_names_as_handle_relative() {
        for name in [r"\Reference", r"\Input", r"\Output", r"\Server"] {
            let (us, _buf) = make_unicode_string(name);
            let oa = OBJECT_ATTRIBUTES {
                Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
                // A console handle the shim never registered.
                RootDirectory: 0x7ea1 as HANDLE,
                ObjectName: &us as *const UNICODE_STRING,
                Attributes: 0,
                SecurityDescriptor: std::ptr::null(),
                SecurityQualityOfService: std::ptr::null(),
            };
            let out = object_attributes_path(&oa as *const OBJECT_ATTRIBUTES);
            assert!(
                out.is_none(),
                "`{name}` with a non-NULL RootDirectory is a handle-relative NT object \
                 name, not a filesystem path; returning Some(...) lets the M4 deny answer \
                 STATUS_ACCESS_DENIED for a console object, got {out:?}"
            );
        }
    }

    /// The complement: a leading-backslash relative name against a
    /// handle the shim DOES track must join onto that directory rather
    /// than replacing it (`PathBuf::push` of a rooted component would
    /// silently drop the root).
    #[test]
    fn object_attributes_path_joins_leading_slash_relative_onto_registered_root() {
        let root = 0x1234_567a as HANDLE;
        let fd_id = 0xabc0_fff0;
        handle_map::get().register(
            root,
            std::ffi::OsString::from(r"D:\workspace\checkout"),
            handle_map::HandleKind::Directory,
            fd_id,
        );

        let (us, _buf) = make_unicode_string(r"\nested\file.txt");
        let oa = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: root,
            ObjectName: &us as *const UNICODE_STRING,
            Attributes: 0,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let out =
            object_attributes_path(&oa as *const OBJECT_ATTRIBUTES).expect("path should resolve");
        assert_eq!(
            out, r"D:\workspace\checkout\nested\file.txt",
            "a leading separator on a handle-relative name must not discard the root \
             directory the handle stands for"
        );

        let _ = handle_map::get().unregister(root);
    }

    /// `RootDirectory` is ignored only for drive-letter and namespaced
    /// names.  Pinning both sides keeps the classifier honest.
    #[test]
    fn ignores_root_directory_only_for_drive_letter_and_namespaced_names() {
        for absolute in [
            r"C:\Windows",
            r"d:/tmp",
            r"\??\C:\foo",
            r"\\?\C:\foo",
            r"\\.\PhysicalDrive0",
            r"\\server\share\f.txt",
            r"\Device\HarddiskVolume3\x",
            r"\device\condrv\connect",
        ] {
            assert!(
                ignores_root_directory(absolute),
                "`{absolute}` is drive-letter or namespaced, so RootDirectory is ignored"
            );
        }
        for relative in [
            "foo.txt",
            r"sub\foo.txt",
            r"..\sibling",
            r"\Reference",
            r"\Input",
            // A single-separator name that merely *looks* device-ish.
            r"\DeviceLike",
        ] {
            assert!(
                !ignores_root_directory(relative),
                "`{relative}` must be resolved against RootDirectory, not treated as an \
                 absolute filesystem path"
            );
        }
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
        // Match the C struct's actual `FileName` offset, NOT Rust's
        // size_of which would include trailing-alignment padding.
        const FIELD_OFFSET_FILENAME: usize = 20;
        let header_size = FIELD_OFFSET_FILENAME;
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
        let out = unsafe { extract_rename_target(buf.as_ptr() as *const core::ffi::c_void, 1) };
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

    // ─── M3.7 NtQueryDirectoryFile dispatch tests ─────────────────────────

    /// Build a fake daemon entry for tests.
    fn fake_entry(name: &str, is_dir: bool) -> DirEntryView {
        fake_entry_with_len(name, is_dir, 0)
    }

    fn fake_entry_with_len(name: &str, is_dir: bool, len: u64) -> DirEntryView {
        DirEntryView {
            name_utf16: name.encode_utf16().collect(),
            is_dir,
            len,
            link_kind: 0,
            file_index: 0,
            attributes: 0,
            windows: None,
        }
    }

    /// Helper: extract the FileNameLength field from a freshly-written
    /// FILE_DIRECTORY_INFORMATION entry at the given buffer offset.
    fn name_len_at(buf: &[u8], offset: usize) -> u32 {
        let h = unsafe { &*(buf.as_ptr().add(offset) as *const FILE_DIRECTORY_INFORMATION_HEADER) };
        h.FileNameLength
    }

    fn next_offset_at(buf: &[u8], offset: usize) -> u32 {
        let h = unsafe { &*(buf.as_ptr().add(offset) as *const FILE_DIRECTORY_INFORMATION_HEADER) };
        h.NextEntryOffset
    }

    fn attrs_at(buf: &[u8], offset: usize) -> u32 {
        let h = unsafe { &*(buf.as_ptr().add(offset) as *const FILE_DIRECTORY_INFORMATION_HEADER) };
        h.FileAttributes
    }

    fn end_of_file_at(buf: &[u8], offset: usize) -> i64 {
        let h = unsafe { &*(buf.as_ptr().add(offset) as *const FILE_DIRECTORY_INFORMATION_HEADER) };
        h.EndOfFile
    }

    fn allocation_size_at(buf: &[u8], offset: usize) -> i64 {
        let h = unsafe { &*(buf.as_ptr().add(offset) as *const FILE_DIRECTORY_INFORMATION_HEADER) };
        h.AllocationSize
    }

    fn name_at(buf: &[u8], offset: usize, name_len_bytes: u32) -> String {
        name_at_for_class(
            buf,
            offset,
            dir_info_class::FILE_DIRECTORY_INFORMATION,
            name_len_bytes,
        )
    }

    fn name_at_for_class(buf: &[u8], offset: usize, class: u32, name_len_bytes: u32) -> String {
        let name_off = offset + dir_info_file_name_offset(class).expect("known test class");
        let n = (name_len_bytes as usize) / 2;
        let slice =
            unsafe { std::slice::from_raw_parts(buf.as_ptr().add(name_off) as *const u16, n) };
        String::from_utf16_lossy(slice)
    }

    #[test]
    fn write_dir_entries_to_buffer_emits_correct_layout_file_directory_information() {
        // Single-entry round-trip: header laid out correctly, name copied,
        // NextEntryOffset is 0 because it's the only entry.
        let entries = vec![fake_entry("alpha.txt", false)];
        let mut buf = vec![0u8; 512];
        let n = unsafe {
            write_dir_entries_to_buffer(
                buf.as_mut_ptr(),
                buf.len(),
                &entries,
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                false,
            )
        }
        .expect("write should succeed");
        assert!(n > 0, "should write some bytes");
        assert_eq!(name_len_at(&buf, 0), ("alpha.txt".len() * 2) as u32);
        assert_eq!(
            next_offset_at(&buf, 0),
            0,
            "single entry → NextEntryOffset 0"
        );
        assert_eq!(attrs_at(&buf, 0), FILE_ATTRIBUTE_NORMAL);
        assert_eq!(name_at(&buf, 0, name_len_at(&buf, 0)), "alpha.txt");
    }

    #[test]
    fn write_dir_entries_to_buffer_chains_next_entry_offset_correctly() {
        // Three entries → entry 0 and 1 chain to next, entry 2's
        // NextEntryOffset is 0.  Walking the chain reaches every entry.
        let entries = vec![
            fake_entry("a.txt", false),
            fake_entry("b.txt", false),
            fake_entry("c.txt", false),
        ];
        let mut buf = vec![0u8; 1024];
        let _n = unsafe {
            write_dir_entries_to_buffer(
                buf.as_mut_ptr(),
                buf.len(),
                &entries,
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                false,
            )
        }
        .expect("write should succeed");

        // Walk the chain by following NextEntryOffset starting at 0.
        let mut offset = 0usize;
        let mut collected = Vec::new();
        loop {
            let len = name_len_at(&buf, offset);
            collected.push(name_at(&buf, offset, len));
            let next = next_offset_at(&buf, offset);
            if next == 0 {
                break;
            }
            offset += next as usize;
        }
        assert_eq!(collected, vec!["a.txt", "b.txt", "c.txt"]);
    }

    #[test]
    fn write_dir_entries_to_buffer_returns_buffer_overflow_when_too_small() {
        // Single entry, but buffer can't even hold the header.
        let entries = vec![fake_entry(
            "entry-with-a-much-longer-than-needed-name.txt",
            false,
        )];
        // 8 bytes is far smaller than any FILE_DIRECTORY_INFORMATION_HEADER.
        let mut tiny = vec![0u8; 8];
        let err = unsafe {
            write_dir_entries_to_buffer(
                tiny.as_mut_ptr(),
                tiny.len(),
                &entries,
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                false,
            )
        }
        .expect_err("undersized buffer should return STATUS_BUFFER_OVERFLOW");
        assert_eq!(
            err, STATUS_BUFFER_OVERFLOW,
            "expected STATUS_BUFFER_OVERFLOW, got 0x{:x}",
            err as u32
        );
    }

    #[test]
    fn write_dir_entries_to_buffer_respects_return_single_entry() {
        // Even though three entries are supplied, ReturnSingleEntry must
        // emit only the first one.  The single entry's NextEntryOffset
        // is 0 (it's the last/only one), so a caller that respects
        // the chain reads exactly one name back.
        let entries = vec![
            fake_entry("a.txt", false),
            fake_entry("b.txt", false),
            fake_entry("c.txt", false),
        ];
        let mut buf = vec![0u8; 1024];
        let _n = unsafe {
            write_dir_entries_to_buffer(
                buf.as_mut_ptr(),
                buf.len(),
                &entries,
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                true, /* single */
            )
        }
        .expect("write should succeed");

        assert_eq!(next_offset_at(&buf, 0), 0, "single → no chain");
        assert_eq!(name_at(&buf, 0, name_len_at(&buf, 0)), "a.txt");
    }

    /// Regression: the formatter must report how many entries it
    /// actually consumed, because the surplus has to survive into the
    /// caller's next `NtQueryDirectoryFile(Ex)` call.
    ///
    /// `FindFirstFileW` sets `ReturnSingleEntry`, so before the count
    /// existed the shim wrote entry 0, threw entries 1..n away, and the
    /// following `FindNextFileW` got `ERROR_NO_MORE_FILES` — every
    /// Win32 directory walk over a workspace directory saw exactly ONE
    /// file.  Reproduced end-to-end as `cmd /c dir /b bin` listing 1 of
    /// 31 files inside an interpose sandbox.
    #[test]
    fn write_dir_entries_to_buffer_counted_reports_single_entry_consumption() {
        let entries = vec![
            fake_entry("a.txt", false),
            fake_entry("b.txt", false),
            fake_entry("c.txt", false),
        ];
        let mut buf = vec![0u8; 1024];
        let (_bytes, count) = unsafe {
            write_dir_entries_to_buffer_counted(
                buf.as_mut_ptr(),
                buf.len(),
                &entries,
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                true, /* single */
            )
        }
        .expect("write should succeed");
        assert_eq!(
            count,
            1,
            "ReturnSingleEntry consumes exactly one entry; the caller must be told so it \
             can buffer the other {} for the next call",
            entries.len() - 1
        );
    }

    /// The same contract for the buffer-too-small case: the count must
    /// match how many entries were actually laid down, so the tail is
    /// buffered rather than lost.
    #[test]
    fn write_dir_entries_to_buffer_counted_reports_partial_fill_consumption() {
        let entries: Vec<DirEntryView> = (0..20)
            .map(|i| fake_entry(&format!("entry-{i:02}-with-a-longish-name.txt"), false))
            .collect();
        // Deliberately too small for all 20 but big enough for several.
        let mut buf = vec![0u8; 400];
        let (bytes, count) = unsafe {
            write_dir_entries_to_buffer_counted(
                buf.as_mut_ptr(),
                buf.len(),
                &entries,
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                false,
            )
        }
        .expect("a partial fill is success, not an error");
        assert!(
            count >= 1 && count < entries.len(),
            "expected a genuine partial fill, got count={count} of {}",
            entries.len()
        );
        assert!(bytes <= buf.len(), "must not overrun the caller's buffer");
        // And the last written entry must terminate the chain so the
        // caller does not walk into the un-written region.
        let mut offset = 0usize;
        let mut walked = 0usize;
        loop {
            walked += 1;
            let next = next_offset_at(&buf, offset) as usize;
            if next == 0 {
                break;
            }
            offset += next;
        }
        assert_eq!(
            walked, count,
            "the NextEntryOffset chain must contain exactly the entries we counted"
        );
    }

    /// A synthetic (no-daemon-stream) fd_id must never be mistaken for
    /// a real `FsCore::HandleId`.
    #[test]
    fn synthetic_fd_ids_are_distinguishable_from_real_daemon_handle_ids() {
        // Real FsCore HandleIds are a monotonic u64 from 1 upward.
        for real in [1u64, 2, 42, 1_000_000, (1u64 << 62) - 1] {
            assert!(
                !super::super::handle_map::is_synthetic_fd_id(real),
                "{real} is in the range FsCore allocates; treating it as synthetic would \
                 make the shim pass a genuine directory enumeration through to the kernel \
                 and bypass the overlay"
            );
        }
        // The shim's synthetic keys carry bit 63.
        for handle_bits in [0x1u64, 0xa4, 0x1c8, 0xffff_ffff] {
            let synthetic = handle_bits | (1u64 << 63);
            assert!(
                super::super::handle_map::is_synthetic_fd_id(synthetic),
                "0x{synthetic:x} is a synthetic key; sending it to the daemon as a dir \
                 stream id yields readdir InvalidArgument → STATUS_UNSUCCESSFUL → \
                 ERROR_GEN_FAILURE"
            );
        }
    }

    #[test]
    fn write_dir_entries_to_buffer_handles_directory_attribute() {
        // Mix of file and directory entries — attrs bit must reflect kind.
        let entries = vec![fake_entry("subdir", true), fake_entry("file.txt", false)];
        let mut buf = vec![0u8; 1024];
        let _ = unsafe {
            write_dir_entries_to_buffer(
                buf.as_mut_ptr(),
                buf.len(),
                &entries,
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                false,
            )
        }
        .expect("write should succeed");
        assert_eq!(attrs_at(&buf, 0), FILE_ATTRIBUTE_DIRECTORY);
        let off2 = next_offset_at(&buf, 0) as usize;
        assert_eq!(attrs_at(&buf, off2), FILE_ATTRIBUTE_NORMAL);
    }

    /// Windows-Sandbox-Transparency M3: a link is listed as NTFS lists it —
    /// `FILE_ATTRIBUTE_REPARSE_POINT` (with `FILE_ATTRIBUTE_DIRECTORY` for a
    /// directory link), size 0, and the reparse tag in `EaSize` for every
    /// class that has one.
    #[test]
    fn write_dir_entries_to_buffer_reports_links_with_their_reparse_tag() {
        use agentharborfs_proto::messages::{
            IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK, LINK_KIND_JUNCTION,
            LINK_KIND_SYMLINK,
        };
        let mut junction = fake_entry_with_len("l_junc", false, 99);
        junction.link_kind = LINK_KIND_JUNCTION;
        let mut symfile = fake_entry_with_len("l_symfile", false, 9);
        symfile.link_kind = LINK_KIND_SYMLINK;
        let entries = vec![junction, symfile];
        // (class, offset of EaSize) for the classes that carry it.
        for (class, ea_size_at) in [
            (dir_info_class::FILE_FULL_DIRECTORY_INFORMATION, 64usize),
            (dir_info_class::FILE_BOTH_DIRECTORY_INFORMATION, 64),
            (dir_info_class::FILE_ID_BOTH_DIRECTORY_INFORMATION, 64),
            (dir_info_class::FILE_ID_FULL_DIRECTORY_INFORMATION, 64),
        ] {
            let mut buf = vec![0u8; 1024];
            let _ = unsafe {
                write_dir_entries_to_buffer(buf.as_mut_ptr(), buf.len(), &entries, class, false)
            }
            .expect("write should succeed");
            let ea_size = |at: usize| {
                u32::from_le_bytes(buf[at + ea_size_at..at + ea_size_at + 4].try_into().unwrap())
            };
            assert_eq!(attrs_at(&buf, 0), 0x410, "class {class}: a junction");
            assert_eq!(ea_size(0), IO_REPARSE_TAG_MOUNT_POINT, "class {class}");
            assert_eq!(
                end_of_file_at(&buf, 0),
                0,
                "class {class}: a link has no size"
            );
            let second = next_offset_at(&buf, 0) as usize;
            assert_eq!(
                attrs_at(&buf, second),
                0x420,
                "class {class}: a file symlink"
            );
            assert_eq!(ea_size(second), IO_REPARSE_TAG_SYMLINK, "class {class}");
        }
        // FILE_DIRECTORY_INFORMATION has no EaSize, but the attributes still
        // say "reparse point".
        let mut buf = vec![0u8; 1024];
        let _ = unsafe {
            write_dir_entries_to_buffer(
                buf.as_mut_ptr(),
                buf.len(),
                &entries,
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                false,
            )
        }
        .expect("write should succeed");
        assert_eq!(attrs_at(&buf, 0), 0x410);
    }

    /// `Local-Sandboxing-on-Windows.md` § 5.8 "File identity": every class
    /// with a file ID reports the entry's — the index an open of the entry
    /// reports — in its 64-bit form, or zero-extended in the 128-bit
    /// `FILE_ID_128` of the extended classes, with the name where the C
    /// layout puts it. Until 2026-10-05 every entry's `FileId` was 0 and the
    /// extended classes failed `STATUS_INVALID_INFO_CLASS`.
    #[test]
    fn write_dir_entries_to_buffer_reports_the_file_id_of_each_entry() {
        use agentharborfs_proto::messages::{IO_REPARSE_TAG_MOUNT_POINT, LINK_KIND_JUNCTION};
        let mut one = fake_entry_with_len("one.txt", false, 3);
        one.file_index = 0x6000_0000_565b_b6f1;
        let mut new = fake_entry("new.txt", false);
        new.file_index = 0x0000_8000_0000_002a;
        let mut link = fake_entry("link", false);
        link.link_kind = LINK_KIND_JUNCTION;
        link.file_index = 0x0000_8000_0000_0031;
        let entries = vec![one.clone(), new.clone(), link.clone()];
        let u64_at =
            |buf: &[u8], at: usize| u64::from_le_bytes(buf[at..at + 8].try_into().unwrap());
        let u32_at =
            |buf: &[u8], at: usize| u32::from_le_bytes(buf[at..at + 4].try_into().unwrap());
        // (class, FileId offset, 128-bit?, FileName offset)
        for (class, id_at, wide, name_at) in [
            (
                dir_info_class::FILE_ID_BOTH_DIRECTORY_INFORMATION,
                96usize,
                false,
                104usize,
            ),
            (
                dir_info_class::FILE_ID_FULL_DIRECTORY_INFORMATION,
                72,
                false,
                80,
            ),
            (
                dir_info_class::FILE_ID_EXTD_DIRECTORY_INFORMATION,
                72,
                true,
                88,
            ),
            (
                dir_info_class::FILE_ID_EXTD_BOTH_DIRECTORY_INFORMATION,
                72,
                true,
                114,
            ),
        ] {
            let mut buf = vec![0u8; 2048];
            let (_, count) = unsafe {
                write_dir_entries_to_buffer_counted(
                    buf.as_mut_ptr(),
                    buf.len(),
                    &entries,
                    class,
                    false,
                )
            }
            .expect("write should succeed");
            assert_eq!(count, entries.len(), "class {class}");
            let mut at = 0usize;
            for entry in &entries {
                assert_eq!(u64_at(&buf, at + id_at), entry.file_index, "class {class}");
                if wide {
                    assert_eq!(
                        u64_at(&buf, at + id_at + 8),
                        0,
                        "class {class}: zero-extended"
                    );
                    // The reparse tag has a field of its own; `EaSize` is 0.
                    let tag = if entry.link_kind != 0 {
                        IO_REPARSE_TAG_MOUNT_POINT
                    } else {
                        0
                    };
                    assert_eq!(u32_at(&buf, at + 68), tag, "class {class}: ReparsePointTag");
                    assert_eq!(u32_at(&buf, at + 64), 0, "class {class}: EaSize");
                }
                let name_len = u32_at(&buf, at + 60) as usize;
                let name: Vec<u16> = buf[at + name_at..at + name_at + name_len]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                assert_eq!(name, entry.name_utf16, "class {class}: name at {name_at}");
                at += next_offset_at(&buf, at) as usize;
            }
        }
    }

    #[test]
    fn write_dir_entries_to_buffer_sets_file_size_fields() {
        let entries = vec![fake_entry_with_len("nim.exe", false, 1_048_576)];
        let mut buf = vec![0u8; 1024];
        let _ = unsafe {
            write_dir_entries_to_buffer(
                buf.as_mut_ptr(),
                buf.len(),
                &entries,
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                false,
            )
        }
        .expect("write should succeed");

        assert_eq!(end_of_file_at(&buf, 0), 1_048_576);
        assert_eq!(allocation_size_at(&buf, 0), 1_048_576);
    }

    /// § 5.8 "File size and times": every class that carries them lists an
    /// entry with the size, allocation size and four times an open of the
    /// object reports (`DirEntry::windows`) — not the overlay's `len`, which
    /// is 0 for a file the session wrote through its forwarded handle, and
    /// not the 0 times every listing reported until 2026-10-07.
    #[test]
    fn write_dir_entries_to_buffer_reports_what_an_open_reports() {
        use agentharborfs_proto::messages::WindowsMetadata;
        let record = WindowsMetadata {
            size: 9,
            allocation_size: 16,
            creation_time: 0x01dc_3700_0000_0001,
            last_access_time: 0x01dc_3700_0000_0002,
            last_write_time: 0x01dc_3700_0000_0003,
            change_time: 0x01dc_3700_0000_0004,
        };
        let entries = vec![DirEntryView {
            windows: Some(record),
            ..fake_entry_with_len("written.txt", false, 0)
        }];
        use dir_info_class::*;
        for class in [
            FILE_DIRECTORY_INFORMATION,
            FILE_FULL_DIRECTORY_INFORMATION,
            FILE_BOTH_DIRECTORY_INFORMATION,
            FILE_ID_BOTH_DIRECTORY_INFORMATION,
            FILE_ID_FULL_DIRECTORY_INFORMATION,
            FILE_ID_EXTD_DIRECTORY_INFORMATION,
            FILE_ID_EXTD_BOTH_DIRECTORY_INFORMATION,
        ] {
            let mut buf = vec![0u8; 1024];
            unsafe {
                write_dir_entries_to_buffer(buf.as_mut_ptr(), buf.len(), &entries, class, false)
            }
            .expect("write should succeed");
            let at =
                |offset: usize| i64::from_le_bytes(buf[offset..offset + 8].try_into().unwrap());
            assert_eq!(
                [at(8), at(16), at(24), at(32)],
                [
                    record.creation_time as i64,
                    record.last_access_time as i64,
                    record.last_write_time as i64,
                    record.change_time as i64,
                ],
                "class {class}: the four times"
            );
            assert_eq!(
                (at(40), at(48)),
                (9, 16),
                "class {class}: EndOfFile, AllocationSize"
            );
        }
    }

    /// A query that starts a scan and finds nothing is `STATUS_NO_SUCH_FILE`
    /// (`FindFirstFileA` of a missing name: `ERROR_FILE_NOT_FOUND`), a later
    /// one `STATUS_NO_MORE_FILES`.
    #[test]
    fn an_empty_query_that_starts_a_scan_is_no_such_file() {
        assert_eq!(empty_query_status(true), STATUS_NO_SUCH_FILE);
        assert_eq!(empty_query_status(false), STATUS_NO_MORE_FILES);
    }

    /// A scan lists `.` and `..` exactly when its pattern matches `.`, as
    /// NTFS and ReFS do (`?` included) — and not for a mask naming other
    /// entries.
    #[test]
    fn a_scan_lists_the_dot_entries_when_its_pattern_matches_dot() {
        for listed in [
            None,
            Some("*"),
            Some("*.*"),
            Some(".*"),
            Some(""),
            Some("?"),
        ] {
            assert!(dot_entries_listed(listed), "{listed:?}");
        }
        for unlisted in [Some("nope.txt"), Some("*.rs"), Some("a*"), Some("??")] {
            assert!(!dot_entries_listed(unlisted), "{unlisted:?}");
        }
    }

    #[test]
    fn write_dir_entries_to_buffer_uses_c_file_name_offsets_for_tail_padded_layouts() {
        let entries = vec![fake_entry_with_len("nim.exe", false, 1_048_576)];
        let mut full_buf = vec![0u8; 256];
        let _ = unsafe {
            write_dir_entries_to_buffer(
                full_buf.as_mut_ptr(),
                full_buf.len(),
                &entries,
                dir_info_class::FILE_FULL_DIRECTORY_INFORMATION,
                true,
            )
        }
        .expect("FILE_FULL_DIRECTORY_INFORMATION write should succeed");

        let full =
            unsafe { &*(full_buf.as_ptr() as *const FILE_FULL_DIRECTORY_INFORMATION_HEADER) };
        assert_eq!(
            dir_info_file_name_offset(dir_info_class::FILE_FULL_DIRECTORY_INFORMATION),
            Some(68)
        );
        assert_eq!(
            std::mem::size_of::<FILE_FULL_DIRECTORY_INFORMATION_HEADER>(),
            72,
            "Rust repr(C) includes tail padding that is not part of the Windows variable-name offset"
        );
        assert_eq!(
            name_at_for_class(
                &full_buf,
                0,
                dir_info_class::FILE_FULL_DIRECTORY_INFORMATION,
                full.FileNameLength,
            ),
            "nim.exe"
        );

        let mut both_buf = vec![0u8; 256];
        let _ = unsafe {
            write_dir_entries_to_buffer(
                both_buf.as_mut_ptr(),
                both_buf.len(),
                &entries,
                dir_info_class::FILE_BOTH_DIRECTORY_INFORMATION,
                true,
            )
        }
        .expect("FILE_BOTH_DIRECTORY_INFORMATION write should succeed");

        let both =
            unsafe { &*(both_buf.as_ptr() as *const FILE_BOTH_DIRECTORY_INFORMATION_HEADER) };
        assert_eq!(
            dir_info_file_name_offset(dir_info_class::FILE_BOTH_DIRECTORY_INFORMATION),
            Some(94)
        );
        assert_eq!(
            std::mem::size_of::<FILE_BOTH_DIRECTORY_INFORMATION_HEADER>(),
            96,
            "Rust repr(C) includes tail padding that is not part of the Windows variable-name offset"
        );
        assert_eq!(
            name_at_for_class(
                &both_buf,
                0,
                dir_info_class::FILE_BOTH_DIRECTORY_INFORMATION,
                both.FileNameLength,
            ),
            "nim.exe"
        );
    }

    /// Decode the `FileName` of every entry in a filled
    /// FILE_DIRECTORY_INFORMATION buffer by walking the
    /// `NextEntryOffset` chain — i.e. exactly the way a Win32 caller
    /// (`kernel32!FindNextFileW`, `cmd.exe`'s `dir`) reads it.
    fn decode_filled_buffer(buf: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        let mut offset = 0usize;
        loop {
            let len = name_len_at(buf, offset);
            out.push(name_at(buf, offset, len));
            let next = next_offset_at(buf, offset) as usize;
            if next == 0 {
                break;
            }
            offset += next;
        }
        out
    }

    /// The end-to-end resumable-enumeration contract, exercised through
    /// the same two primitives production uses: the buffer filler
    /// (`fill_buffer_and_retain_surplus`) and the handle map's surplus
    /// buffer (`take_pending_dir_entries`).
    ///
    /// A caller that keeps calling until end-of-enumeration MUST see
    /// every entry, exactly once, in the order the daemon reported them
    /// — no matter how small its buffer is.  Before the surplus buffer
    /// existed, entry 0 was written and the rest were dropped on the
    /// floor, so `cmd.exe`'s `dir /b` over a 12-file workspace
    /// directory listed only the ones that fit its FIRST buffer and the
    /// continuation call was answered "no more files".
    #[test]
    fn resumable_enumeration_serves_every_entry_exactly_once() {
        let map = handle_map::get();
        // A dedicated fd_id / HANDLE pair so this test cannot collide
        // with the other tests that share the process-wide handle map.
        let fd_id = 0x0d17_5ca0u64;
        let handle = 0x0d17_5ca0usize as HANDLE;
        map.register(
            handle,
            std::ffi::OsString::from(r"D:\ws\listing"),
            handle_map::HandleKind::Directory,
            fd_id,
        );

        let names: Vec<String> =
            (0..12).map(|i| format!("entry-{i:02}-with-a-longish-name.txt")).collect();
        let all: Vec<DirEntryView> = names.iter().map(|n| fake_entry(n, false)).collect();

        // A buffer far too small for the whole listing, so the fill is
        // partial on every round.
        const SMALL: usize = 256;
        let mut seen: Vec<String> = Vec::new();
        let mut pending: Vec<DirEntryView> = all.clone();
        let mut rounds = 0usize;
        loop {
            rounds += 1;
            assert!(
                rounds <= names.len() + 2,
                "the enumeration must terminate; it has run {rounds} rounds for \
                 {} entries, which means the surplus is being re-served instead of \
                 consumed",
                names.len()
            );
            let mut buf = vec![0u8; SMALL];
            let res = unsafe {
                fill_buffer_and_retain_surplus(
                    fd_id,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &pending,
                    dir_info_class::FILE_DIRECTORY_INFORMATION,
                    /*single*/ false,
                )
            };
            match res {
                Ok(bytes) => {
                    assert!(bytes <= SMALL, "must never overrun the caller's buffer");
                    seen.extend(decode_filled_buffer(&buf));
                }
                Err(status) => panic!("a partial fill must be success, got {status:#x}"),
            }
            // The next call takes whatever the fill could not consume —
            // exactly what `nt_query_directory_via_daemon` does before
            // it asks the daemon for more.
            pending = map
                .take_pending_dir_entries(fd_id)
                .into_iter()
                .map(DirEntryView::from)
                .collect();
            if pending.is_empty() {
                break;
            }
        }
        assert!(
            rounds > 1,
            "the fixture must actually force a partial fill, otherwise it proves nothing"
        );
        assert_eq!(
            seen, names,
            "every directory entry must be served exactly once and in the daemon's \
             order across the whole NtQueryDirectoryFile loop"
        );

        // Enumeration exhausted: the surplus buffer is empty, so the
        // next call re-asks the daemon and gets the response that ends
        // the scan.  Formatting an empty listing is the shim's
        // end-of-enumeration signal.
        assert!(map.take_pending_dir_entries(fd_id).is_empty());
        let mut buf = vec![0u8; SMALL];
        let err = unsafe {
            fill_buffer_and_retain_surplus(
                fd_id,
                buf.as_mut_ptr(),
                buf.len(),
                &[],
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                false,
            )
        }
        .expect_err("an exhausted enumeration must not report success");
        assert_eq!(
            err, STATUS_NO_MORE_FILES,
            "end-of-enumeration is STATUS_NO_MORE_FILES, which kernel32 surfaces as \
             ERROR_NO_MORE_FILES — the code every FindNextFileW loop terminates on"
        );

        let _ = map.unregister(handle);
    }

    /// A `ReturnSingleEntry` caller — which is what
    /// `kernel32!FindFirstFileW` lowers to — must still walk the whole
    /// directory across successive calls.
    #[test]
    fn resumable_enumeration_honours_return_single_entry_without_losing_the_tail() {
        let map = handle_map::get();
        let fd_id = 0x0d17_51a6u64;
        let handle = 0x0d17_51a6usize as HANDLE;
        map.register(
            handle,
            std::ffi::OsString::from(r"D:\ws\bin"),
            handle_map::HandleKind::Directory,
            fd_id,
        );

        let names = ["a.txt", "b.txt", "sub", "z.txt"];
        let mut pending: Vec<DirEntryView> =
            names.iter().map(|n| fake_entry(n, *n == "sub")).collect();
        let mut seen: Vec<String> = Vec::new();
        for _ in 0..names.len() {
            // A generous buffer — the only thing limiting the fill is
            // ReturnSingleEntry.
            let mut buf = vec![0u8; 4096];
            let bytes = unsafe {
                fill_buffer_and_retain_surplus(
                    fd_id,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &pending,
                    dir_info_class::FILE_DIRECTORY_INFORMATION,
                    /*single*/ true,
                )
            }
            .expect("each single-entry fill is a success");
            assert!(bytes > 0);
            let decoded = decode_filled_buffer(&buf);
            assert_eq!(
                decoded.len(),
                1,
                "ReturnSingleEntry must place exactly one entry in the buffer"
            );
            seen.extend(decoded);
            pending = map
                .take_pending_dir_entries(fd_id)
                .into_iter()
                .map(DirEntryView::from)
                .collect();
        }
        assert_eq!(
            seen, names,
            "a FindFirstFileW/FindNextFileW walk must see every entry; seeing only the \
             first is the truncation that made `dir /b` report a one-file directory"
        );
        assert!(
            pending.is_empty(),
            "the surplus must be fully drained after {} single-entry calls",
            names.len()
        );

        let _ = map.unregister(handle);
    }

    /// A fill that cannot place even ONE entry answers
    /// `STATUS_BUFFER_OVERFLOW`, which tells the caller to retry with a
    /// bigger buffer.  The retry must therefore still find the entries:
    /// the failed attempt already took them out of the surplus buffer,
    /// so it owes them back.  Dropping them there is a silent
    /// truncation that no status code communicates.
    #[test]
    fn a_failed_fill_returns_the_entries_to_the_surplus_buffer() {
        let map = handle_map::get();
        let fd_id = 0x0d17_0e3fu64;
        let handle = 0x0d17_0e3fusize as HANDLE;
        map.register(
            handle,
            std::ffi::OsString::from(r"D:\ws\lib"),
            handle_map::HandleKind::Directory,
            fd_id,
        );

        let entries = vec![
            fake_entry("a-long-enough-name.txt", false),
            fake_entry("b.txt", false),
        ];
        // FILE_DIRECTORY_INFORMATION's FileName starts at byte 64, so a
        // 32-byte buffer cannot hold any entry at all.
        let mut tiny = vec![0u8; 32];
        let err = unsafe {
            fill_buffer_and_retain_surplus(
                fd_id,
                tiny.as_mut_ptr(),
                tiny.len(),
                &entries,
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                false,
            )
        }
        .expect_err("a buffer too small for one entry must not report success");
        assert_eq!(err, STATUS_BUFFER_OVERFLOW);

        // The retry with a real buffer sees the SAME entries.
        let retained: Vec<DirEntryView> = map
            .take_pending_dir_entries(fd_id)
            .into_iter()
            .map(DirEntryView::from)
            .collect();
        assert_eq!(
            retained.len(),
            entries.len(),
            "STATUS_BUFFER_OVERFLOW means `retry with a larger buffer`, so the entries \
             must survive the failed attempt; losing them truncates the listing with no \
             error visible to the caller"
        );
        let mut buf = vec![0u8; 4096];
        let bytes = unsafe {
            fill_buffer_and_retain_surplus(
                fd_id,
                buf.as_mut_ptr(),
                buf.len(),
                &retained,
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                false,
            )
        }
        .expect("the retry with a large buffer succeeds");
        assert!(bytes > 0);
        assert_eq!(
            decode_filled_buffer(&buf),
            vec!["a-long-enough-name.txt".to_string(), "b.txt".to_string()],
            "the retry must serve the entries the overflowing call could not"
        );

        let _ = map.unregister(handle);
    }

    /// `RestartScan = TRUE` restarts at the first entry of the
    /// directory, so any surplus buffered for the abandoned scan must be
    /// discarded.  `handle_map::set_pending_dir_entries(fd, vec![])` is
    /// the mechanism `nt_query_directory_via_daemon` uses for that; pin
    /// that it really clears, because `update_fd_id` alone does not when
    /// the daemon re-issues the same stream id.
    #[test]
    fn restart_scan_clear_discards_the_abandoned_scans_surplus() {
        let map = handle_map::get();
        let fd_id = 0x0d17_ae57u64;
        let handle = 0x0d17_ae57usize as HANDLE;
        map.register(
            handle,
            std::ffi::OsString::from(r"D:\ws\restart"),
            handle_map::HandleKind::Directory,
            fd_id,
        );

        let mut buf = vec![0u8; 256];
        let entries: Vec<DirEntryView> =
            (0..8).map(|i| fake_entry(&format!("stale-{i:02}-entry.txt"), false)).collect();
        let _ = unsafe {
            fill_buffer_and_retain_surplus(
                fd_id,
                buf.as_mut_ptr(),
                buf.len(),
                &entries,
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                false,
            )
        }
        .expect("partial fill succeeds");
        let stale = map.take_pending_dir_entries(fd_id);
        assert!(
            !stale.is_empty(),
            "the fixture must leave a surplus behind, otherwise it proves nothing"
        );
        // Put it back so the clear below is what actually removes it.
        map.set_pending_dir_entries(fd_id, stale);

        // What the RestartScan branch does when the daemon hands back
        // the SAME stream id.
        assert!(map.update_fd_id(handle, fd_id));
        map.set_pending_dir_entries(fd_id, Vec::new());
        assert!(
            map.take_pending_dir_entries(fd_id).is_empty(),
            "a restarted scan must start at the directory's first entry; replaying the \
             tail of the abandoned scan reports entries out of order and can duplicate \
             them once the restarted scan reaches them again"
        );

        let _ = map.unregister(handle);
    }

    #[test]
    fn write_dir_entries_to_buffer_returns_no_more_files_on_empty() {
        // Zero entries → STATUS_NO_MORE_FILES.  This pins the caller's
        // "filter rejected everything" branch (NtQueryDirectoryFile
        // with a FileName mask that matches nothing).
        let mut buf = vec![0u8; 256];
        let err = unsafe {
            write_dir_entries_to_buffer(
                buf.as_mut_ptr(),
                buf.len(),
                &[],
                dir_info_class::FILE_DIRECTORY_INFORMATION,
                false,
            )
        }
        .expect_err("empty entries should return STATUS_NO_MORE_FILES");
        assert_eq!(err, STATUS_NO_MORE_FILES);
    }

    #[test]
    fn write_dir_entries_rejects_unsupported_info_class() {
        let entries = vec![fake_entry("x.txt", false)];
        let mut buf = vec![0u8; 256];
        let err = unsafe {
            write_dir_entries_to_buffer(
                buf.as_mut_ptr(),
                buf.len(),
                &entries,
                /* deliberately bogus class */ 9999,
                false,
            )
        }
        .expect_err("unknown FILE_INFORMATION_CLASS should return STATUS_INVALID_INFO_CLASS");
        assert_eq!(err, STATUS_INVALID_INFO_CLASS);
    }

    #[test]
    fn write_dir_entries_to_buffer_supports_file_names_information() {
        // FILE_NAMES_INFORMATION has no FileAttributes field — just
        // NextEntryOffset, FileIndex, FileNameLength, then the name.
        let entries = vec![fake_entry("a.txt", false), fake_entry("b.txt", false)];
        let mut buf = vec![0u8; 256];
        let _ = unsafe {
            write_dir_entries_to_buffer(
                buf.as_mut_ptr(),
                buf.len(),
                &entries,
                dir_info_class::FILE_NAMES_INFORMATION,
                false,
            )
        }
        .expect("write should succeed");

        // Decode via the FILE_NAMES_INFORMATION_HEADER layout.
        let h0 = unsafe { &*(buf.as_ptr() as *const FILE_NAMES_INFORMATION_HEADER) };
        assert_eq!(h0.FileNameLength as usize, "a.txt".len() * 2);
        let name_off = std::mem::size_of::<FILE_NAMES_INFORMATION_HEADER>();
        let n = h0.FileNameLength as usize / 2;
        let slice =
            unsafe { std::slice::from_raw_parts(buf.as_ptr().add(name_off) as *const u16, n) };
        assert_eq!(String::from_utf16_lossy(slice), "a.txt");
        // Chain must point at b.txt.
        assert_ne!(h0.NextEntryOffset, 0);
    }

    #[test]
    fn matches_name_mask_basic_wildcards() {
        assert!(matches_name_mask("foo.txt", "*"));
        assert!(matches_name_mask("foo.txt", "*.*"));
        assert!(matches_name_mask("foo.txt", ""));
        assert!(matches_name_mask("foo.txt", "*.txt"));
        assert!(!matches_name_mask("foo.txt", "*.md"));
        assert!(matches_name_mask("foo.txt", "foo.???"));
        assert!(!matches_name_mask("foo.txt", "foo.??"));
        // Case-insensitive
        assert!(matches_name_mask("Foo.TXT", "foo.txt"));
        assert!(matches_name_mask("Foo.TXT", "*.txt"));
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

    /// Fix-3.5: pin the wire-format the
    /// `NtQueryAttributesFile` / `NtQueryFullAttributesFile` hooks
    /// must produce when forwarding a workspace path to the daemon.
    /// The hooks themselves are unsafe `extern "system"` macros and
    /// can't be invoked from unit-test context, but the
    /// shim-internal helper that drives them (`Request::stat(...)`)
    /// is a thin wrapper on the proto type — so by asserting that
    /// constructor produces the exact variant + path bytes the
    /// daemon's Stat arm reads at `daemon.rs:Request::Stat(...)`,
    /// we lock the contract without needing to spin up ntdll.
    #[test]
    fn nt_query_attributes_file_with_known_workspace_path_routes_through_stat() {
        use agentharborfs_proto::messages::Request;
        let abs_path = r"C:\workspace\greeting.txt".to_string();
        let request = Request::stat(abs_path.clone());
        match request {
            Request::Stat((_version, stat_req)) => {
                assert_eq!(
                    String::from_utf8_lossy(&stat_req.path),
                    abs_path,
                    "Request::stat must round-trip the path bytes the \
                     hook canonicalised via super::workspace_absolute(...)"
                );
            }
            other => panic!(
                "NtQueryAttributesFile hook MUST route the canonical \
                 workspace path through Request::Stat — the daemon's \
                 dispatcher reads the path off the StatRequest in the \
                 `Request::Stat((_version, stat_req)) =>` arm of \
                 `agentharborfs-daemon::daemon::handle_client_connection`.  \
                 Pre-Fix-3.5 the absence of an explicit pinning test \
                 here meant a wire-format drift would only surface \
                 end-to-end as STATUS_DAEMON_UNREACHABLE.  Got: {:?}",
                other,
            ),
        }
    }

    // ─── Regression: handle-relative NT opens must resolve through a
    // `RootDirectory` the shim never minted (bench-nim `koch boot` failure)
    //
    // ntdll turns a plain relative filename into
    //   NtCreateFile(RootDirectory = PEB CurrentDirectory.Handle,
    //                ObjectName   = <name>)
    // via `RtlDosPathNameToRelativeNtPathName_U`, and that is the route every
    // CRT `fopen`/`open` takes.  The current-directory handle is opened by the
    // kernel during process creation, so no shim hook ever sees it and it is
    // never in the handle map.  While `resolve_handle_relative_path` bailed on
    // a handle-map miss, EVERY relative-path file operation in EVERY sandboxed
    // native process silently bypassed AgentFS: reads saw stale host content
    // and writes leaked into the host workspace.
    //
    // The observable failure that led here: `just bench-nim` died in
    // `koch-boot` because nim writes `nim_linkerArgs.txt` (which lands in the
    // AgentFS branch) and then runs `gcc @nim_linkerArgs.txt`; gcc's libiberty
    // `expandargv` opens that RELATIVE name, got ENOENT from the host,
    // silently left `@nim_linkerArgs.txt` in argv, and `ld` — which expands
    // `@file` itself — reported `unrecognized option '-Wl,-Bstatic'`.

    /// Per the repo test guidelines every test writes its full output to a
    /// unique log file, stays quiet on success, and prints the log path on
    /// failure.
    struct TestLog {
        path: std::path::PathBuf,
        buf: String,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "agentfs-interpose-nt-hooks-{name}-{}-{unique}.log",
                std::process::id()
            ));
            Self {
                path,
                buf: String::new(),
            }
        }

        fn line(&mut self, msg: impl AsRef<str>) {
            self.buf.push_str(msg.as_ref());
            self.buf.push('\n');
        }

        /// Flush the captured probe log and return a suffix for an assertion
        /// message.  Only ever interpolated into a panic, so the path is
        /// surfaced exactly when a developer needs it.
        fn fail(&self, extra: &str) -> String {
            let _ = std::fs::write(&self.path, &self.buf);
            format!(
                "{extra}\nfull probe log ({} bytes): {}",
                self.buf.len(),
                self.path.display()
            )
        }
    }

    /// Open a directory handle that was NOT produced by any shim hook —
    /// exactly like a process's kernel-opened current-directory handle.
    fn open_unregistered_dir_handle(dir: &std::path::Path) -> HANDLE {
        // Use the canonical windows-sys declarations rather than a local
        // `extern` block: two divergent extern declarations for the same
        // symbol trip `-Wclashing-extern-declarations` and can miscompile
        // the call's stack layout (see the same note in `mod.rs`).
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::GENERIC_READ;
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, OPEN_EXISTING,
        };

        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        }
    }

    fn close_handle(h: HANDLE) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(h);
        }
    }

    fn handle_is_valid(h: HANDLE) -> bool {
        !h.is_null() && h as isize != -1
    }

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "agentfs-nt-hooks-{name}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    /// The primitive the fallback rests on: the object manager can name a
    /// handle the shim never created.
    #[test]
    fn query_handle_nt_name_names_a_handle_the_shim_never_minted() {
        let mut log = TestLog::new("nt-name");
        let dir = scratch_dir("ntname");
        log.line(format!("scratch dir: {}", dir.display()));

        let h = open_unregistered_dir_handle(&dir);
        assert!(
            handle_is_valid(h),
            "{}",
            log.fail("could not open a directory handle for the scratch dir")
        );

        let nt_name = query_handle_nt_name(h);
        close_handle(h);
        log.line(format!("query_handle_nt_name -> {nt_name:?}"));

        let nt_name = match nt_name {
            Some(name) => name,
            None => panic!(
                "{}",
                log.fail(
                    "query_handle_nt_name returned None for a live directory handle; \
                     without it an unregistered RootDirectory cannot be anchored"
                )
            ),
        };

        assert!(
            nt_name.to_ascii_lowercase().starts_with(r"\device\"),
            "{}",
            log.fail(&format!("expected an NT device path, got {nt_name:?}"))
        );
        // The volume-relative tail must match the scratch dir minus its drive
        // letter, so the name really identifies THIS directory.
        let tail = dir
            .to_string_lossy()
            .chars()
            .skip(2) // drop the `X:` drive prefix
            .collect::<String>()
            .to_ascii_lowercase();
        assert!(
            nt_name.to_ascii_lowercase().ends_with(&tail),
            "{}",
            log.fail(&format!(
                "NT name {nt_name:?} does not end with the scratch dir tail {tail:?}"
            ))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// THE regression test.
    ///
    /// A handle-map MISS must consult the anchor fallback instead of
    /// short-circuiting.  Before the fix `resolve_handle_relative_path` was
    /// `let entry = handle_map.lookup(root)?;` — a miss returned `None`, the
    /// caller passed the open through to ntdll, and the operation landed on
    /// the HOST filesystem.  Since the process current-directory handle is
    /// opened by the kernel and is therefore *always* a miss, that made every
    /// relative-path file operation in every sandboxed native process escape
    /// the sandbox.
    ///
    /// The anchor resolver is injected so the assertion does not depend on
    /// the process-global `OnceCell`s (`DOS_DEVICE_MAPPINGS`, `WORKDIR_ROOT`)
    /// that a sibling test in this same binary may have initialised first.
    #[test]
    fn handle_map_miss_resolves_through_the_anchor_fallback() {
        let mut log = TestLog::new("map-miss-fallback");
        let workspace = scratch_dir("workspace");
        log.line(format!("workspace: {}", workspace.display()));

        let h = open_unregistered_dir_handle(&workspace);
        assert!(
            handle_is_valid(h),
            "{}",
            log.fail("could not open a directory handle for the workspace")
        );
        // Deliberately NOT registered — this mirrors the kernel-opened
        // current-directory handle that ntdll uses as `RootDirectory`.
        assert!(
            handle_map::get().lookup(h).is_none(),
            "{}",
            log.fail("test setup error: handle unexpectedly present in the handle map")
        );

        let anchor = workspace.to_string_lossy().into_owned();
        let mut fallback_calls = std::cell::Cell::new(0usize);
        let resolved = resolve_handle_relative_path_with(h, "nim_linkerArgs.txt", |root| {
            fallback_calls.set(fallback_calls.get() + 1);
            assert_eq!(root, h, "fallback must be asked about the handle we passed");
            Some(anchor.clone())
        });
        close_handle(h);
        log.line(format!(
            "fallback_calls={} resolved={resolved:?}",
            fallback_calls.get_mut()
        ));

        assert_eq!(
            fallback_calls.get(),
            1,
            "{}",
            log.fail(
                "a handle-map miss did NOT consult the anchor fallback.  That is the \
                 exact regression: an unregistered RootDirectory (the process current \
                 directory) then falls through to the host filesystem, so relative \
                 reads miss AgentFS-only files and relative writes leak out of the \
                 sandbox."
            )
        );

        let resolved = match resolved {
            Some(path) => path,
            None => panic!(
                "{}",
                log.fail(
                    "resolve_handle_relative_path_with returned None despite a \
                          resolvable anchor"
                )
            ),
        };
        let expected = workspace.join("nim_linkerArgs.txt");
        assert_eq!(
            resolved.to_lowercase().replace('/', "\\"),
            expected.to_string_lossy().to_lowercase().replace('/', "\\"),
            "{}",
            log.fail("resolved path does not point at the workspace-relative target")
        );

        // And when the fallback cannot name the handle, the historical
        // pass-through is preserved.
        let h2 = open_unregistered_dir_handle(&workspace);
        assert!(handle_is_valid(h2), "{}", log.fail("second dir handle"));
        let passthrough = resolve_handle_relative_path_with(h2, "whatever.txt", |_| None);
        close_handle(h2);
        assert!(
            passthrough.is_none(),
            "{}",
            log.fail("an unresolvable anchor must keep passing the open through")
        );

        let _ = std::fs::remove_dir_all(&workspace);
    }

    /// The translation + guard the live fallback applies to an NT name.
    #[test]
    fn dos_anchor_adopts_in_workspace_names_and_rejects_the_rest() {
        let mut log = TestLog::new("dos-anchor");
        let to_dos = |nt: &str| -> Option<String> {
            nt.strip_prefix(r"\Device\HarddiskVolume7").map(|tail| format!(r"D:{tail}"))
        };
        let in_ws = |p: &str| p.to_lowercase().starts_with(r"d:\ws");

        let inside = dos_anchor_from_nt_name(r"\Device\HarddiskVolume7\ws\proj", to_dos, in_ws);
        log.line(format!("inside -> {inside:?}"));
        assert_eq!(
            inside.as_deref(),
            Some(r"D:\ws\proj"),
            "{}",
            log.fail("an in-workspace NT name must produce a DOS anchor")
        );

        let outside = dos_anchor_from_nt_name(r"\Device\HarddiskVolume7\other", to_dos, in_ws);
        log.line(format!("outside -> {outside:?}"));
        assert!(
            outside.is_none(),
            "{}",
            log.fail("an out-of-workspace NT name must NOT be adopted")
        );

        // Non-volume objects (pipes, console devices) can never anchor a path.
        let non_volume = dos_anchor_from_nt_name(r"\Device\NamedPipe\foo", to_dos, in_ws);
        log.line(format!("non_volume -> {non_volume:?}"));
        assert!(
            non_volume.is_none(),
            "{}",
            log.fail("a non-volume NT object must NOT be adopted as a path anchor")
        );
    }

    /// The fallback must stay conservative: a directory handle OUTSIDE the
    /// workspace keeps the historical pass-through, so this change can add
    /// coverage but can never turn a previously passed-through open into an
    /// M4 write-deny.
    #[test]
    fn handle_relative_path_still_passes_through_outside_the_workspace() {
        let mut log = TestLog::new("outside-workspace");
        // `C:\Windows\System32` is always present and is never a workspace.
        let outside = std::path::PathBuf::from(r"C:\Windows\System32");
        let h = open_unregistered_dir_handle(&outside);
        if !handle_is_valid(h) {
            log.line("could not open C:\\Windows\\System32; nothing to assert");
            return;
        }
        let resolved = resolve_handle_relative_path(h, "kernel32.dll");
        close_handle(h);
        log.line(format!("resolve_handle_relative_path -> {resolved:?}"));
        assert!(
            resolved.is_none(),
            "{}",
            log.fail(
                "an out-of-workspace RootDirectory must not be adopted by the \
                 NtQueryObject fallback — passing it through is what keeps \
                 out-of-scope opens out of the daemon and out of the M4 deny"
            )
        );
    }

    // ── Pass-through respelling: containment + substitution ───────────────

    /// The containment condition that makes respelling safe. A respelled
    /// DIRECTORY handle would name itself `\Device\HarddiskVolumeN\…`, and the
    /// `NtQueryObject` anchor fallback above deliberately refuses an
    /// out-of-workspace anchor — so a relative open under such a handle would
    /// pass through and reach the HOST workspace, where today it lands in the
    /// session's overlay branch instead. Only directory handles can anchor a
    /// relative NT open, so the guard is "this open provably cannot return
    /// one".
    #[test]
    fn only_provably_non_directory_opens_may_be_respelled() {
        assert!(
            open_cannot_yield_directory_handle(FILE_NON_DIRECTORY_FILE),
            "a FILE_NON_DIRECTORY_FILE open cannot return a directory handle, \
             so it cannot become a RootDirectory anchor"
        );
        assert!(open_cannot_yield_directory_handle(
            FILE_NON_DIRECTORY_FILE | 0x0000_0020 /* FILE_SYNCHRONOUS_IO_NONALERT */
        ));

        assert!(
            !open_cannot_yield_directory_handle(FILE_DIRECTORY_FILE),
            "an explicit directory open must never be respelled"
        );
        assert!(
            !open_cannot_yield_directory_handle(0),
            "with neither flag the kernel may return a directory handle; \
             'the caller did not say' must not be read as 'the caller promised'"
        );
        assert!(
            !open_cannot_yield_directory_handle(FILE_DIRECTORY_FILE | FILE_NON_DIRECTORY_FILE),
            "a contradictory request must take the conservative branch"
        );
    }

    #[test]
    fn respelled_object_attributes_substitute_only_the_name() {
        let (us, _buf) = make_unicode_string(r"\??\D:\outside\gcc.exe");
        let sqos = 0x4321usize as *const core::ffi::c_void;
        let oa = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: std::ptr::null_mut(),
            ObjectName: &us as *const UNICODE_STRING,
            // OBJ_CASE_INSENSITIVE: carrying the caller's attributes over
            // verbatim matters — dropping it would make the open
            // case-SENSITIVE and break every Windows path lookup.
            Attributes: 0x0000_0040,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: sqos,
        };
        let respelled = r"\??\Volume{0f9a1c33-1111-2222-3333-444455556666}\outside\gcc.exe";
        let built =
            unsafe { respell_object_attributes(&oa as *const OBJECT_ATTRIBUTES, respelled) }
                .expect("a NULL-RootDirectory OA must be substitutable");

        assert_eq!(
            unicode_string_to_string(built.object_attributes.ObjectName).as_deref(),
            Some(respelled)
        );
        assert_eq!(built.object_attributes.Attributes, 0x0000_0040);
        assert_eq!(built.object_attributes.SecurityQualityOfService, sqos);
        assert_eq!(
            built.object_attributes.Length,
            std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            "Length is carried over verbatim; the caller's value already \
             satisfied the kernel's sizeof() validation"
        );
        assert!(built.object_attributes.RootDirectory.is_null());
    }

    #[test]
    fn respelling_refuses_a_handle_relative_object_attributes() {
        let (us, _buf) = make_unicode_string("gcc.exe");
        let oa = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: 0x1234 as HANDLE,
            ObjectName: &us as *const UNICODE_STRING,
            Attributes: 0,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        assert!(
            unsafe {
                respell_object_attributes(&oa as *const OBJECT_ATTRIBUTES, r"\??\Volume{x}\y")
            }
            .is_none(),
            "a relative name anchored on a handle must not be replaced by an \
             absolute one — the anchor's identity is what decides the class"
        );
        assert!(
            unsafe { respell_object_attributes(std::ptr::null(), r"\??\Volume{x}\y") }.is_none(),
            "a NULL OBJECT_ATTRIBUTES has nothing to substitute into"
        );

        // Same check on an otherwise-substitutable OA, so the refusal is
        // attributable to the empty name rather than to the RootDirectory.
        let absolute = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: std::ptr::null_mut(),
            ObjectName: &us as *const UNICODE_STRING,
            Attributes: 0,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        assert!(
            unsafe { respell_object_attributes(&absolute as *const OBJECT_ATTRIBUTES, "") }
                .is_none(),
            "an empty replacement name would open a different object"
        );
    }
}
