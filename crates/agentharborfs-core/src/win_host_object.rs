// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the host says about one of its objects, read the way a Windows file
//! system reports it: from **one handle**, never following a final link.
//!
//! The WinFsp adapter passes host objects through to the sandbox (a
//! carve-out, a read-only directory, the directories above the workspace)
//! and must report them as the host does
//! (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2): their four
//! times, attributes, size and — the reason this module exists — their
//! **file index**, the 64-bit `FileInternalInformation::IndexNumber` that,
//! with the volume serial number, is the identity programs compare to decide
//! whether two paths name the same file (§ 5.8 "File identity"). The
//! overlay's lower layer reports the same index for a workspace object the
//! branch has not changed, and pins it on the node a copy-up makes
//! ([`crate::ObjectIdentity`]).
//!
//! `std::fs::symlink_metadata` reads the index too, but exposes it only
//! through the unstable `windows_by_handle` accessors, so this module issues
//! the queries itself — one `NtQueryInformationFile(FileAllInformation)` on
//! one handle, which is what `GetFileInformationByHandle` does under the
//! hood, plus `FileAttributeTagInformation` for a reparse point.
//! Directories are listed with `FileIdBothDirectoryInformation`, whose
//! entries carry each child's index and reparse tag, so a listing costs one
//! handle however many entries it has.
//!
//! References:
//! - `FILE_ALL_INFORMATION`:
//!   <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_all_information>
//! - `FILE_INTERNAL_INFORMATION`:
//!   <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_internal_information>
//! - `FILE_ID_BOTH_DIR_INFO` (`EaSize` holds the reparse tag of a reparse
//!   point, as `WIN32_FIND_DATAW::dwReserved0` does):
//!   <https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_id_both_dir_info>,
//!   <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_id_both_dir_information>

use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use agentharborfs_proto::dot_entries::DotDotRecord;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_BOTH_DIR_INFO,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo, GetFileAttributesW,
    GetFileInformationByHandleEx, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING, SYNCHRONIZE,
};

/// What [`query`] reads about a host object. Times are `FILETIME`s (100 ns
/// units since 1601-01-01 UTC), as the host reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostObject {
    pub attributes: u32,
    pub creation_time: u64,
    pub last_access_time: u64,
    pub last_write_time: u64,
    pub change_time: u64,
    /// `EndOfFile`.
    pub size: u64,
    pub allocation_size: u64,
    /// `FileInternalInformation::IndexNumber`.
    pub file_index: u64,
    /// The number of names the object has (hard links).
    pub links: u32,
    /// The reparse tag when the object is a reparse point, else 0.
    pub reparse_tag: u32,
}

impl HostObject {
    pub fn is_dir(&self) -> bool {
        self.attributes & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY != 0
    }

    /// What an open of the object reports of it besides its identity
    /// ([`crate::ObjectMetadata`]).
    pub fn metadata(&self) -> crate::ObjectMetadata {
        crate::ObjectMetadata {
            attributes: self.attributes,
            size: self.size,
            allocation_size: self.allocation_size,
            creation_time: self.creation_time,
            last_access_time: self.last_access_time,
            last_write_time: self.last_write_time,
            change_time: self.change_time,
        }
    }
}

/// One entry of [`list_dir`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostDirEntry {
    pub name: String,
    pub attributes: u32,
    /// `EndOfFile`, as the directory's own listing reports it — which, on
    /// NTFS, is what the directory entry last recorded, not necessarily
    /// what an open of a file still being written reports now.
    pub size: u64,
    /// `AllocationSize`, as the listing reports it.
    pub allocation_size: u64,
    /// The four times, as the listing reports them (`FILETIME`s).
    pub creation_time: u64,
    pub last_access_time: u64,
    pub last_write_time: u64,
    pub change_time: u64,
    /// The child's `FileId` — its file index.
    pub file_index: u64,
    /// The child's reparse tag when it is a reparse point, else 0.
    pub reparse_tag: u32,
}

impl HostDirEntry {
    /// What the listing reports of the entry's object besides its identity
    /// ([`crate::ObjectMetadata`]).
    pub fn metadata(&self) -> crate::ObjectMetadata {
        crate::ObjectMetadata {
            attributes: self.attributes,
            size: self.size,
            allocation_size: self.allocation_size,
            creation_time: self.creation_time,
            last_access_time: self.last_access_time,
            last_write_time: self.last_write_time,
            change_time: self.change_time,
        }
    }
}

/// `FILE_INFORMATION_CLASS::FileAllInformation`.
const FILE_ALL_INFORMATION: u32 = 18;
/// `FILE_INFORMATION_CLASS::FileAttributeTagInformation`.
const FILE_ATTRIBUTE_TAG_INFORMATION: u32 = 35;
/// `STATUS_BUFFER_OVERFLOW`: the fixed part was filled, the name did not fit.
const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005_u32 as i32;

/// Byte offsets in `FILE_ALL_INFORMATION`: `Basic` (40 bytes: four times,
/// attributes, padding), `Standard` (24: allocation size, end of file,
/// links, delete-pending, directory, padding), `Internal` (8), then the
/// rest, which this module does not read.
const ALL_CREATION: usize = 0;
const ALL_LAST_ACCESS: usize = 8;
const ALL_LAST_WRITE: usize = 16;
const ALL_CHANGE: usize = 24;
const ALL_ATTRIBUTES: usize = 32;
const ALL_ALLOCATION: usize = 40;
const ALL_END_OF_FILE: usize = 48;
const ALL_LINKS: usize = 56;
const ALL_INDEX: usize = 64;
/// Fixed part of `FILE_ALL_INFORMATION` up to and including the name length.
const ALL_FIXED: usize = 100;

#[repr(C)]
struct IoStatusBlock {
    status: isize,
    information: usize,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationFile(
        file_handle: HANDLE,
        io_status_block: *mut IoStatusBlock,
        file_information: *mut core::ffi::c_void,
        length: u32,
        file_information_class: u32,
    ) -> i32;
    /// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntsetinformationfile>
    fn NtSetInformationFile(
        file_handle: HANDLE,
        io_status_block: *mut IoStatusBlock,
        file_information: *const core::ffi::c_void,
        length: u32,
        file_information_class: u32,
    ) -> i32;
    /// So a failed query surfaces as the Win32 error the caller would see
    /// from the kernel32 equivalent.
    fn RtlNtStatusToDosError(status: i32) -> u32;
    /// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntqueryattributesfile>
    fn NtQueryAttributesFile(
        object_attributes: *const ObjectAttributes,
        file_information: *mut core::ffi::c_void,
    ) -> i32;
}

/// A handle closed on drop.
struct Handle(HANDLE);

impl Handle {
    /// The handle, borrowed for the calls that take one.
    fn borrow(&self) -> BorrowedHandle<'_> {
        // SAFETY: `self.0` is a live handle `open` returned, closed only by
        // `drop`, which the borrow outlives not.
        unsafe { BorrowedHandle::borrow_raw(self.0) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by `open` and is closed exactly once.
        unsafe { CloseHandle(self.0) };
    }
}

/// `path` encoded as a NUL-terminated UTF-16 string for a raw Win32 file
/// API call (`CreateFileW`, `GetFileAttributesW`, `SetFileAttributesW`, …),
/// adding the `\\?\` extended-length prefix when (and only when) the path is
/// long enough to need it.
///
/// `std::fs` does this automatically
/// (`std::sys::windows::path::maybe_verbatim`): Win32 file APIs enforce
/// `MAX_PATH` (260 UTF-16 code units, including the terminating NUL) UNLESS
/// the path carries the `\\?\` prefix, which bypasses that limit (and the
/// drive-relative / `.` / `..` / 8.3-alias resolution that goes with it —
/// see
/// <https://learn.microsoft.com/windows/win32/fileio/maximum-file-path-limitation>).
/// Every call in this module goes straight to the Win32 API (it needs a raw
/// `HANDLE`, or a one-shot query, outside of `std::fs`'s abstractions), so
/// none of them get that for free.
///
/// This matters in particular for an **overlay-backed cache** object's
/// backstore path (`FsCore::overlay_cache_upper_path`), which nests the
/// cache file's ENTIRE original absolute path a second time under the
/// session backstore root (see that function's doc comment) — pushing an
/// otherwise unremarkable host path past 260 UTF-16 units on a sufficiently
/// deep or long-named temp root. Unprefixed, the Win32 call then failed
/// `ERROR_PATH_NOT_FOUND` (`CreateFileW`) or simply reported the object
/// missing (`GetFileAttributesW`), which — for `CreateFileW` via
/// `agentharborfs-daemon`'s `windows_fd_open` — is mapped to `ENOENT` and
/// then to `STATUS_OBJECT_NAME_NOT_FOUND`: indistinguishable, from the
/// sandboxed process's point of view, from "this file genuinely doesn't
/// exist", even though the path is perfectly valid and NTFS/ReFS support it
/// fine once asked the right way. Not specific to any drive letter: purely
/// a function of the resulting path's length. agent-harbor-pm
/// `issues/2026-10-14-overlay-cache-creates-fail-object-name-not-found-when-the-session-is-on-c.md`.
///
/// Below the threshold the path is passed through unprefixed, preserving
/// the host-faithful handling of a trailing dot/space in the final
/// component (verbatim paths take such a component literally instead of
/// stripping it, per the same Microsoft Learn article) for the overwhelming
/// majority of opens, which never come close to the limit.
pub fn long_path_wide(path: &Path) -> Vec<u16> {
    // The practical ceiling Win32 enforces without the verbatim prefix is
    // 260 UTF-16 code units INCLUDING the terminating NUL (`MAX_PATH`);
    // anything at or above that must opt into `\\?\`.
    const MAX_PATH_UNITS: usize = 260;
    let plain: Vec<u16> = path.as_os_str().encode_wide().collect();
    if plain.len() + 1 < MAX_PATH_UNITS {
        let mut out = plain;
        out.push(0);
        return out;
    }
    let spelled = path.to_string_lossy();
    if spelled.starts_with(r"\\?\") || spelled.starts_with(r"\\.\") {
        // Already verbatim/device-namespaced: nothing to add.
        let mut out = plain;
        out.push(0);
        return out;
    }
    let prefixed = match spelled.strip_prefix(r"\\") {
        // UNC: `\\server\share\...` -> `\\?\UNC\server\share\...`.
        Some(rest) => format!(r"\\?\UNC\{rest}"),
        // Drive-absolute: `C:\...` -> `\\?\C:\...`.
        None => format!(r"\\?\{spelled}"),
    };
    prefixed.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide(path: &Path) -> Vec<u16> {
    long_path_wide(path)
}

/// Open `path` itself (a link is not followed) for metadata queries, as
/// `std::fs::symlink_metadata` does: no data access, every share mode, so
/// the open never conflicts with the object's other users.
fn open(path: &Path, access: u32, flags: u32) -> std::io::Result<Handle> {
    open_sharing(
        path,
        access,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        flags,
    )
}

/// Open `path` for `access`, sharing `share`.
fn open_sharing(path: &Path, access: u32, share: u32, flags: u32) -> std::io::Result<Handle> {
    let name = wide(path);
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            share,
            std::ptr::null(),
            OPEN_EXISTING,
            flags,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Handle(handle))
}

fn status_error(status: i32) -> std::io::Error {
    // SAFETY: pure conversion.
    let code = unsafe { RtlNtStatusToDosError(status) };
    std::io::Error::from_raw_os_error(code as i32)
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap_or_default())
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap_or_default())
}

/// The host object at `path`, not following a final link.
pub fn query(path: &Path) -> std::io::Result<HostObject> {
    let handle = open(
        path,
        0,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    )?;
    query_handle(handle.borrow())
}

/// [`query`] on a handle already open on the object (any access: an
/// object's attributes are readable through every handle). The WinFsp adapter
/// asks its own handle on an object it holds open, which answers while a
/// delete is pending on the object and an open of its name fails.
pub fn query_handle(handle: BorrowedHandle<'_>) -> std::io::Result<HostObject> {
    let handle: HANDLE = handle.as_raw_handle();
    // `u64` storage keeps the structure 8-aligned; room for a short name so
    // most queries return `STATUS_SUCCESS`.
    let mut storage = [0u64; 64];
    let mut iosb = IoStatusBlock {
        status: 0,
        information: 0,
    };
    // SAFETY: `storage` is writable for its whole size, `iosb` for the call.
    let status = unsafe {
        NtQueryInformationFile(
            handle,
            &mut iosb,
            storage.as_mut_ptr().cast(),
            std::mem::size_of_val(&storage) as u32,
            FILE_ALL_INFORMATION,
        )
    };
    if status < 0 && status != STATUS_BUFFER_OVERFLOW {
        return Err(status_error(status));
    }
    // SAFETY: plain bytes of the `u64` storage.
    let bytes: &[u8] = unsafe {
        std::slice::from_raw_parts(storage.as_ptr().cast(), std::mem::size_of_val(&storage))
    };
    debug_assert!(bytes.len() >= ALL_FIXED);
    let attributes = u32_at(bytes, ALL_ATTRIBUTES);
    let reparse_tag = if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        // FILE_ATTRIBUTE_TAG_INFORMATION: FileAttributes, ReparseTag.
        let mut tag = [0u32; 2];
        // SAFETY: `tag` is writable for 8 bytes, `iosb` for the call.
        let status = unsafe {
            NtQueryInformationFile(
                handle,
                &mut iosb,
                tag.as_mut_ptr().cast(),
                8,
                FILE_ATTRIBUTE_TAG_INFORMATION,
            )
        };
        if status < 0 {
            return Err(status_error(status));
        }
        tag[1]
    } else {
        0
    };
    Ok(HostObject {
        attributes,
        creation_time: u64_at(bytes, ALL_CREATION),
        last_access_time: u64_at(bytes, ALL_LAST_ACCESS),
        last_write_time: u64_at(bytes, ALL_LAST_WRITE),
        change_time: u64_at(bytes, ALL_CHANGE),
        size: u64_at(bytes, ALL_END_OF_FILE),
        allocation_size: u64_at(bytes, ALL_ALLOCATION),
        file_index: u64_at(bytes, ALL_INDEX),
        links: u32_at(bytes, ALL_LINKS),
        reparse_tag,
    })
}

/// The entries of the host directory at `path` (`.` and `..` excluded), each
/// with its file index and reparse tag, from one handle. Like
/// `FindFirstFileW`, a link at `path` itself is followed.
pub fn list_dir(path: &Path) -> std::io::Result<Vec<HostDirEntry>> {
    let handle = open(
        path,
        FILE_LIST_DIRECTORY | SYNCHRONIZE,
        FILE_FLAG_BACKUP_SEMANTICS,
    )?;
    list_dir_handle(handle.borrow())
}

/// [`list_dir`] through `handle`, an open of the directory with
/// `FILE_LIST_DIRECTORY` access: the directory the open was made on,
/// whatever it is named now — listed though another open removed it, as the
/// host lists such a directory through an open of it.
pub fn list_dir_handle(handle: BorrowedHandle<'_>) -> std::io::Result<Vec<HostDirEntry>> {
    let raw = handle.as_raw_handle();
    let mut entries = Vec::new();
    // 64 KiB of `u64`s: entries are 8-aligned within the buffer.
    let mut buffer = vec![0u64; 8 * 1024];
    let mut class = FileIdBothDirectoryRestartInfo;
    loop {
        // SAFETY: `buffer` is writable for its whole byte length.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                raw,
                class,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 8) as u32,
            )
        };
        if ok == 0 {
            let error = std::io::Error::last_os_error();
            // ERROR_NO_MORE_FILES ends the listing.
            if error.raw_os_error() == Some(18) {
                break;
            }
            return Err(error);
        }
        class = FileIdBothDirectoryInfo;
        let base = buffer.as_ptr().cast::<u8>();
        let mut offset = 0usize;
        loop {
            // SAFETY: the system wrote a chain of 8-aligned
            // `FILE_ID_BOTH_DIR_INFO` records into `buffer`, `offset` is the
            // start of one (0, or the sum of the `NextEntryOffset`s before
            // it), and the record's name lies within the buffer.
            let info = unsafe { &*base.add(offset).cast::<FILE_ID_BOTH_DIR_INFO>() };
            let name_units = info.FileNameLength as usize / 2;
            // SAFETY: `FileName` is `FileNameLength` bytes long.
            let name = unsafe { std::slice::from_raw_parts(info.FileName.as_ptr(), name_units) };
            let name = String::from_utf16_lossy(name);
            if name != "." && name != ".." {
                let attributes = info.FileAttributes;
                entries.push(HostDirEntry {
                    name,
                    attributes,
                    size: info.EndOfFile as u64,
                    allocation_size: info.AllocationSize as u64,
                    creation_time: info.CreationTime as u64,
                    last_access_time: info.LastAccessTime as u64,
                    last_write_time: info.LastWriteTime as u64,
                    change_time: info.ChangeTime as u64,
                    file_index: info.FileId as u64,
                    reparse_tag: if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                        info.EaSize
                    } else {
                        0
                    },
                });
            }
            if info.NextEntryOffset == 0 {
                break;
            }
            offset += info.NextEntryOffset as usize;
        }
    }
    Ok(entries)
}

/// The name of the file system on the volume whose root is `root` (`D:\`)
/// — `NTFS`, `ReFS`, … — as `GetVolumeInformationW` reports it in
/// `lpFileSystemNameBuffer`.
/// <https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getvolumeinformationw>
pub fn file_system_name(root: &Path) -> std::io::Result<String> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let root = wide(root);
    // MAX_PATH + 1 units, the size the documentation asks for.
    let mut name = [0u16; 261];
    // SAFETY: `root` is NUL-terminated; `name` is writable for its length;
    // every other out-pointer is optional and passed null.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Ok(String::from_utf16_lossy(&name[..len]))
}

/// What the `..` entry of a listing of a directory on the volume `path` is
/// on reports ([`DotDotRecord::for_file_system`]: the parent's record on
/// NTFS, the directory's own without a file id on ReFS), asked of each
/// volume once for the process's life. [`DotDotRecord::Parent`] when `path`
/// is on no drive-letter volume or the volume cannot be asked.
pub fn dot_dot_record(path: &Path) -> DotDotRecord {
    static RECORDS: OnceLock<Mutex<HashMap<PathBuf, DotDotRecord>>> = OnceLock::new();
    let Some(root) = crate::reflink::volume_root(path) else {
        return DotDotRecord::Parent;
    };
    let mut records = RECORDS.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner());
    *records.entry(root).or_insert_with_key(|root| {
        file_system_name(root).map_or(DotDotRecord::Parent, |name| {
            DotDotRecord::for_file_system(&name)
        })
    })
}

/// The attributes of the host object at `path` — `GetFileAttributesW`, one
/// query and no handle of the caller's. A link in the middle of `path` is
/// followed by the host, a final one is not: a link reports its own
/// attributes, `FILE_ATTRIBUTE_REPARSE_POINT` among them.
/// <https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getfileattributesw>
pub fn attributes(path: &Path) -> std::io::Result<u32> {
    let name = wide(path);
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let attributes = unsafe { GetFileAttributesW(name.as_ptr()) };
    if attributes == INVALID_FILE_ATTRIBUTES {
        return Err(std::io::Error::last_os_error());
    }
    Ok(attributes)
}

/// The `FILE_ATTRIBUTE_*` bits a program may set
/// (`FILE_ATTRIBUTE_VALID_SET_FLAGS`, `ntifs.h`): read-only, hidden, system,
/// archive, normal, temporary, offline and not-content-indexed. The others
/// (directory, reparse point, sparse, compressed, encrypted, …) describe how
/// an object is stored, and only the file system sets them.
pub const SETTABLE_ATTRIBUTES: u32 = 0x0000_31a7;

/// `FILE_ATTRIBUTE_NORMAL`: no attribute set; valid only alone.
pub const ATTRIBUTE_NORMAL: u32 = 0x80;

/// Give the host object at `path` exactly the settable attributes of
/// `attributes` ([`SETTABLE_ATTRIBUTES`]; none is `FILE_ATTRIBUTE_NORMAL`) —
/// `SetFileAttributesW`, which needs only `FILE_WRITE_ATTRIBUTES` and so
/// works on a read-only file too. A final link is changed itself.
/// <https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-setfileattributesw>
pub fn set_attributes(path: &Path, attributes: u32) -> std::io::Result<()> {
    let settable = attributes & SETTABLE_ATTRIBUTES & !ATTRIBUTE_NORMAL;
    let name = wide(path);
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(
            name.as_ptr(),
            if settable == 0 {
                ATTRIBUTE_NORMAL
            } else {
                settable
            },
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The four times of an object, as `FILE_BASIC_INFORMATION` keeps them
/// (`FILETIME`s): creation, last access, last write, change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Times {
    pub creation: u64,
    pub last_access: u64,
    pub last_write: u64,
    pub change: u64,
}

impl HostObject {
    /// The object's four times.
    pub fn times(&self) -> Times {
        Times {
            creation: self.creation_time,
            last_access: self.last_access_time,
            last_write: self.last_write_time,
            change: self.change_time,
        }
    }
}

/// Give the host object at `path` itself (a final link not followed) the
/// four `times` — one `FILE_BASIC_INFO` on a handle opened for
/// `FILE_WRITE_ATTRIBUTES` only, so a read-only file or a directory takes
/// them too; its attributes are left as they are (0 in the structure).
/// <https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_basic_info>
pub fn set_times(path: &Path, times: Times) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FILE_WRITE_ATTRIBUTES, FileBasicInfo, SetFileInformationByHandle,
    };
    let handle = open(
        path,
        FILE_WRITE_ATTRIBUTES | SYNCHRONIZE,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    )?;
    let basic = FILE_BASIC_INFO {
        CreationTime: times.creation as i64,
        LastAccessTime: times.last_access as i64,
        LastWriteTime: times.last_write as i64,
        ChangeTime: times.change as i64,
        FileAttributes: 0,
    };
    // SAFETY: `basic` is a live FILE_BASIC_INFO for the call; the handle is
    // open for writing attributes.
    let ok = unsafe {
        SetFileInformationByHandle(
            handle.0,
            FileBasicInfo,
            (&basic as *const FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// `MAXIMUM_REPARSE_DATA_BUFFER_SIZE` (16 KiB).
const MAXIMUM_REPARSE_DATA_BUFFER_SIZE: usize = 16 * 1024;
/// `FSCTL_GET_REPARSE_POINT` — `CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 42,
/// METHOD_BUFFERED, FILE_ANY_ACCESS)`.
/// <https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-fsctl_get_reparse_point>
const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
/// `ERROR_NOT_A_REPARSE_POINT`.
const ERROR_NOT_A_REPARSE_POINT: i32 = 4390;

// Declared as `crate::reflink` declares it (the device handle as `usize`):
// one crate may not declare one foreign function two ways.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn DeviceIoControl(
        device: usize,
        code: u32,
        input: *const core::ffi::c_void,
        input_len: u32,
        output: *mut core::ffi::c_void,
        output_len: u32,
        returned: *mut u32,
        overlapped: *mut core::ffi::c_void,
    ) -> i32;
}

/// `NtQueryInformationByName` (`ntifs.h`; Windows 10 1709 and later),
/// looked up at run time so a system without it fails the query, not the
/// load of the module.
type NtQueryInformationByNameFn = unsafe extern "system" fn(
    object_attributes: *const ObjectAttributes,
    io_status_block: *mut IoStatusBlock,
    file_information: *mut core::ffi::c_void,
    length: u32,
    file_information_class: u32,
) -> i32;

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: HANDLE,
    object_name: *const UnicodeString,
    attributes: u32,
    security_descriptor: *const core::ffi::c_void,
    security_quality_of_service: *const core::ffi::c_void,
}

/// `OBJ_CASE_INSENSITIVE`: how the Win32 layer names every file.
const OBJ_CASE_INSENSITIVE: u32 = 0x40;
/// `STATUS_NOT_IMPLEMENTED`: what a query reports when the system has no
/// `NtQueryInformationByName`.
const STATUS_NOT_IMPLEMENTED: i32 = 0xC000_0002_u32 as i32;

fn nt_query_information_by_name() -> Option<NtQueryInformationByNameFn> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    static ENTRY: std::sync::OnceLock<Option<NtQueryInformationByNameFn>> =
        std::sync::OnceLock::new();
    *ENTRY.get_or_init(|| {
        let module: Vec<u16> = "ntdll.dll".encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `module` is NUL-terminated; ntdll is loaded in every process.
        let ntdll = unsafe { GetModuleHandleW(module.as_ptr()) };
        if ntdll.is_null() {
            return None;
        }
        // SAFETY: a NUL-terminated export name of a loaded module.
        let entry = unsafe { GetProcAddress(ntdll, c"NtQueryInformationByName".as_ptr().cast()) }?;
        // SAFETY: the export has this signature (`ntifs.h`).
        Some(unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, NtQueryInformationByNameFn>(
                entry,
            )
        })
    })
}

/// The NT name of the absolute Win32 path `path`: `\??\C:\…` (a `\\?\`
/// prefix respelled, a UNC path as `\??\UNC\server\share\…`).
fn nt_name_of(path: &Path) -> Vec<u16> {
    let text = path.as_os_str().to_string_lossy();
    let nt = if let Some(rest) = text.strip_prefix(r"\\?\") {
        format!(r"\??\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\") {
        format!(r"\??\UNC\{rest}")
    } else {
        format!(r"\??\{text}")
    };
    nt.encode_utf16().collect()
}

/// What `NtQueryInformationByName` reports for the host object at `path`
/// (absolute; a final link is not followed, as by name it never is), in the
/// information class `class` — `FileStatInformation` (68),
/// `FileStatLxInformation` (70), `FileCaseSensitiveInformation` (71),
/// `FileStatBasicInformation` (77) — into a buffer of `length` bytes:
/// `Ok` with the reply, or `Err` with the `NTSTATUS` the host answered.
/// One system call and no handle of the caller's: the object is not opened
/// for anything a sandboxed open would copy it up for.
/// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntqueryinformationbyname>
pub fn query_by_name(path: &Path, class: u32, length: usize) -> Result<Vec<u8>, i32> {
    let Some(query) = nt_query_information_by_name() else {
        return Err(STATUS_NOT_IMPLEMENTED);
    };
    let name = nt_name_of(path);
    let bytes = u16::try_from(name.len() * 2).map_err(|_| STATUS_NAME_TOO_LONG)?;
    let name_us = UnicodeString {
        length: bytes,
        maximum_length: bytes,
        buffer: name.as_ptr(),
    };
    let object = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: std::ptr::null_mut(),
        object_name: &name_us,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: std::ptr::null(),
        security_quality_of_service: std::ptr::null(),
    };
    query_into(length, |iosb, buffer| {
        // SAFETY: every pointer is live for the call; the buffer is
        // writable for `length` bytes.
        unsafe { query(&object, iosb, buffer, length as u32, class) }
    })
    .map(|(reply, _)| reply)
}

/// What `NtQueryInformationFile` reports through `handle` in the information
/// class `class` into a buffer of `length` bytes: `Ok` with the bytes it
/// returned, or `Err` with the `NTSTATUS` the host answered. A handle the
/// caller holds is open on its object whatever has become of the object's
/// name since — a delete pending on it, a delete with POSIX semantics that
/// took the name, a rename — so this answers for that object where
/// [`query_by_name`] can only answer for what is at a name now (the WinFsp
/// adapter asks it of its own handle on an object a program holds open,
/// `agentharborfs_proto::handle_query`).
/// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntqueryinformationfile>
pub fn query_handle_class(
    handle: BorrowedHandle<'_>,
    class: u32,
    length: usize,
) -> Result<Vec<u8>, i32> {
    let handle: HANDLE = handle.as_raw_handle();
    query_into(length, |iosb, buffer| {
        // SAFETY: `handle` is borrowed for the call; the buffer is writable
        // for `length` bytes.
        unsafe { NtQueryInformationFile(handle, iosb, buffer, length as u32, class) }
    })
    .map(|(mut reply, returned)| {
        reply.truncate(returned);
        reply
    })
}

/// Make a query whose reply is `length` bytes: `call` is given the
/// `IO_STATUS_BLOCK` and an 8-aligned buffer of that size (as the kernel
/// requires of a query's buffer) and returns the `NTSTATUS`. `Ok` with the
/// whole buffer and the number of bytes the call returned, or `Err` with the
/// failing status.
fn query_into(
    length: usize,
    call: impl FnOnce(&mut IoStatusBlock, *mut core::ffi::c_void) -> i32,
) -> Result<(Vec<u8>, usize), i32> {
    let mut storage = vec![0u64; length.div_ceil(8).max(1)];
    let mut iosb = IoStatusBlock {
        status: 0,
        information: 0,
    };
    let status = call(&mut iosb, storage.as_mut_ptr().cast());
    if status < 0 {
        return Err(status);
    }
    // SAFETY: plain bytes of the `u64` storage, at least `length` of them.
    let reply: &[u8] = unsafe { std::slice::from_raw_parts(storage.as_ptr().cast(), length) };
    Ok((reply.to_vec(), iosb.information.min(length)))
}

/// `STATUS_NAME_TOO_LONG`.
const STATUS_NAME_TOO_LONG: i32 = 0xC000_0106_u32 as i32;

/// The reparse data (`REPARSE_DATA_BUFFER`) of the host link at `path`, not
/// followed — read with `FSCTL_GET_REPARSE_POINT` — or `Ok(None)` when the
/// object is no link: no reparse point, or one whose tag is not a symbolic
/// link's or a mount point's (`agentharborfs_proto::reparse::is_link_tag`:
/// those the I/O manager follows by itself, every other tag needs a
/// file-system filter).
pub fn link_reparse_data(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let handle = open(
        path,
        FILE_READ_ATTRIBUTES,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    )?;
    let mut buf = vec![0u8; MAXIMUM_REPARSE_DATA_BUFFER_SIZE];
    let mut returned = 0u32;
    // SAFETY: `handle` is open for the call, `buf` is writable for its
    // length, `returned` is a live out-parameter; no OVERLAPPED (the handle
    // is synchronous).
    let ok = unsafe {
        DeviceIoControl(
            handle.0 as usize,
            FSCTL_GET_REPARSE_POINT,
            std::ptr::null(),
            0,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_NOT_A_REPARSE_POINT) {
            return Ok(None);
        }
        return Err(error);
    }
    buf.truncate(returned as usize);
    let tag = agentharborfs_proto::reparse::reparse_tag_of(&buf).unwrap_or(0);
    Ok(agentharborfs_proto::reparse::is_link_tag(tag).then_some(buf))
}

/// The host link at `path`, not followed: its target as stored (the
/// SubstituteName, MS-FSCC 2.1.2.4 / 2.1.2.5 — `\??\C:\dir` for a junction
/// or an absolute symbolic link, the relative text of a relative one) and
/// its kind; `Ok(None)` when the object is no link (see
/// [`link_reparse_data`]). Unlike `std::fs::read_link`, which respells
/// `\??\` as `\?\` and cannot tell a junction from a directory symbolic
/// link, this is exactly what the host would report.
pub fn link(path: &Path) -> std::io::Result<Option<(String, crate::LinkKind)>> {
    let Some(data) = link_reparse_data(path)? else {
        return Ok(None);
    };
    let tag = agentharborfs_proto::reparse::reparse_tag_of(&data).unwrap_or(0);
    let Some(target) = agentharborfs_proto::reparse::reparse_substitute_name(&data) else {
        return Err(std::io::Error::from_raw_os_error(
            4392, // ERROR_INVALID_REPARSE_DATA
        ));
    };
    let is_dir = attributes(path)? & FILE_ATTRIBUTE_DIRECTORY != 0;
    Ok(crate::LinkKind::of_reparse_tag(tag, is_dir).map(|kind| (target, kind)))
}

/// Whether anyone holds the host file at `path` open, as a rename that
/// replaces it judges it ([`open_state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenState {
    /// Not open for its data (or not there).
    Closed,
    /// Open, and every open shares delete (`FILE_SHARE_DELETE`).
    SharesDelete,
    /// Open by one that does not share delete.
    DeniesDelete,
}

/// `ERROR_SHARING_VIOLATION`.
const ERROR_SHARING_VIOLATION: i32 = 32;

/// Whether the host file at `path` is open, told by what an open of it is
/// refused: an open for its data that shares nothing conflicts with every
/// open of its data, and an open for `DELETE` that shares everything with
/// every open that does not share delete
/// (<https://learn.microsoft.com/windows/win32/fileio/creating-and-opening-files>).
/// An open for its attributes only is not seen, as it does not take part in
/// sharing. A file that cannot be opened for another reason (not there, a
/// read-only file refusing `DELETE`) reads as not open, or as sharing delete.
pub fn open_state(path: &Path) -> OpenState {
    use windows_sys::Win32::Storage::FileSystem::FILE_READ_DATA;
    const DELETE: u32 = 0x0001_0000;
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    match open_sharing(path, FILE_READ_DATA | SYNCHRONIZE, 0, flags) {
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => {}
        _ => return OpenState::Closed,
    }
    match open(path, DELETE | SYNCHRONIZE, flags) {
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => OpenState::DeniesDelete,
        _ => OpenState::SharesDelete,
    }
}

/// Where the delete of the host object at a name stands, as an open of the
/// name tells it: NTFS keeps a file or directory whose delete is pending in
/// its directory until the object's last handle is closed, and fails every
/// open of it `STATUS_DELETE_PENDING`; once the last handle is closed the
/// name is gone (`STATUS_OBJECT_NAME_NOT_FOUND`)
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteState {
    /// An ordinary object is at the name (or the name could not be judged).
    Present,
    /// The object at the name has a delete pending: some handle still holds
    /// it.
    Pending,
    /// Nothing is at the name.
    Gone,
}

/// `STATUS_DELETE_PENDING`.
const STATUS_DELETE_PENDING: i32 = 0xC000_0056_u32 as i32;
/// `STATUS_OBJECT_NAME_NOT_FOUND`.
const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034_u32 as i32;
/// `STATUS_OBJECT_PATH_NOT_FOUND`.
const STATUS_OBJECT_PATH_NOT_FOUND: i32 = 0xC000_003A_u32 as i32;

/// The [`DeleteState`] of the host object at `path` (absolute; a final link
/// is not followed): one `NtQueryAttributesFile`, which opens the name the
/// way every open does and so answers `STATUS_DELETE_PENDING` for an object
/// with a delete pending — the status Win32 flattens into
/// `ERROR_ACCESS_DENIED`, which is why this asks the NT call. Any other
/// failure reads as [`DeleteState::Present`]: the object cannot be judged
/// gone.
/// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntqueryattributesfile>
pub fn delete_state(path: &Path) -> DeleteState {
    let name = nt_name_of(path);
    let Ok(bytes) = u16::try_from(name.len() * 2) else {
        return DeleteState::Present;
    };
    let name_us = UnicodeString {
        length: bytes,
        maximum_length: bytes,
        buffer: name.as_ptr(),
    };
    let object = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: std::ptr::null_mut(),
        object_name: &name_us,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: std::ptr::null(),
        security_quality_of_service: std::ptr::null(),
    };
    // FILE_BASIC_INFORMATION is 40 bytes; `u64` storage keeps it aligned.
    let mut basic = [0u64; 5];
    // SAFETY: every pointer is live for the call; `basic` holds the reply.
    let status = unsafe { NtQueryAttributesFile(&object, basic.as_mut_ptr().cast()) };
    match status {
        s if s >= 0 => DeleteState::Present,
        STATUS_DELETE_PENDING => DeleteState::Pending,
        STATUS_OBJECT_NAME_NOT_FOUND | STATUS_OBJECT_PATH_NOT_FOUND => DeleteState::Gone,
        _ => DeleteState::Present,
    }
}

/// Mark the host object at `path` (absolute; a final link is not followed)
/// for deletion as NTFS marks a `FILE_FLAG_DELETE_ON_CLOSE` open's object at
/// that open's last close: delete-pending, gone when the last handle of any
/// open of it is closed — a delete disposition (`FileDispositionInfo`, not
/// POSIX semantics) set through a `DELETE` open made for this and closed at
/// once (<https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_disposition_info>,
/// <https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-createfilew>).
/// Returns the [`DeleteState`] that leaves: [`DeleteState::Gone`] when no
/// other handle held it, [`DeleteState::Pending`] while one does — also
/// when its delete was pending already, which refuses the open. A failure
/// to mark it — a read-only file, a non-empty directory, an open that does
/// not share delete — is returned, and nothing is marked.
pub fn mark_for_delete(path: &Path) -> std::io::Result<DeleteState> {
    const DELETE: u32 = 0x0001_0000;
    let handle = match open(
        path,
        DELETE | SYNCHRONIZE,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    ) {
        Ok(handle) => handle,
        Err(e) => {
            return match delete_state(path) {
                DeleteState::Present => Err(e),
                state => Ok(state),
            };
        }
    };
    set_delete_disposition(handle.borrow(), true).map_err(status_error)?;
    drop(handle);
    Ok(delete_state(path))
}

/// Rename the host object at `from` to `to` (both absolute) in one call that
/// replaces an object at `to` — a read-only file too, and, with `posix`, an
/// open file, which its opens keep reading — and that changes only the case
/// of a name when `to` is another spelling of `from`:
/// `SetFileInformationByHandle(FileRenameInfoEx)` with
/// `FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_IGNORE_READONLY_ATTRIBUTE`
/// (and `FILE_RENAME_POSIX_SEMANTICS`) on a `DELETE` open of `from`
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information>).
/// NTFS refuses POSIX semantics where a directory replaces a file.
pub fn rename_replacing(from: &Path, to: &Path, posix: bool) -> std::io::Result<()> {
    const DELETE: u32 = 0x0001_0000;
    /// `FileRenameInfoEx` (`FILE_INFO_BY_HANDLE_CLASS`).
    const FILE_RENAME_INFO_EX: i32 = 22;
    const FILE_RENAME_REPLACE_IF_EXISTS: u32 = 0x1;
    const FILE_RENAME_POSIX_SEMANTICS: u32 = 0x2;
    const FILE_RENAME_IGNORE_READONLY_ATTRIBUTE: u32 = 0x40;
    let handle = open(
        from,
        DELETE | SYNCHRONIZE,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    )?;
    let mut flags = FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_IGNORE_READONLY_ATTRIBUTE;
    if posix {
        flags |= FILE_RENAME_POSIX_SEMANTICS;
    }
    // FILE_RENAME_INFO (x64): Flags @0, RootDirectory @8 (NULL),
    // FileNameLength @16 (bytes), FileName @20.
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    let mut buf = vec![0u8; (20 + name.len() * 2 + 2).max(24)];
    buf[0..4].copy_from_slice(&flags.to_le_bytes());
    buf[16..20].copy_from_slice(&((name.len() * 2) as u32).to_le_bytes());
    for (i, unit) in name.iter().enumerate() {
        buf[20 + i * 2..22 + i * 2].copy_from_slice(&unit.to_le_bytes());
    }
    // SAFETY: `handle` is live and `buf` is a FILE_RENAME_INFO of its length.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::SetFileInformationByHandle(
            handle.0,
            FILE_RENAME_INFO_EX,
            buf.as_ptr().cast(),
            buf.len() as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Why [`rename_as_host`] failed: the open of the object, or the rename's
/// own `NTSTATUS`, which the caller reports unchanged.
#[derive(Debug)]
pub enum HostRenameError {
    /// `CreateFileW` of the source for `DELETE` failed.
    Open(std::io::Error),
    /// `NtSetInformationFile(FileRenameInformation)` failed with this status.
    Status(i32),
}

/// Rename the host object at `from` to `to` (both absolute) as a program's
/// rename does on the host — with the caller's `FILE_RENAME_*` `flags`
/// (`FILE_RENAME_REPLACE_IF_EXISTS`, `FILE_RENAME_POSIX_SEMANTICS`,
/// `FILE_RENAME_IGNORE_READONLY_ATTRIBUTE`), so an object at `to` is replaced
/// only when asked, and then by the host file system's own rules — on a
/// `DELETE` open of `from` ([`rename_handle_as_host`]). What a passthrough of
/// a writable carve-out does for a sandboxed rename
/// (`Local-Sandboxing-on-Windows.md` § 5.2 row 4): the host decides, and its
/// `NTSTATUS` is the answer.
pub fn rename_as_host(from: &Path, to: &Path, flags: u32) -> Result<(), HostRenameError> {
    const DELETE: u32 = 0x0001_0000;
    let handle = open(
        from,
        DELETE | SYNCHRONIZE,
        FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
    )
    .map_err(HostRenameError::Open)?;
    rename_handle_as_host(handle.borrow(), to, flags).map_err(HostRenameError::Status)
}

/// [`rename_as_host`] through `handle`, a handle with `DELETE` access already
/// open on the object: the rename a program makes through its own handle,
/// judged by the host with what that handle holds — a delete pending on the
/// object refuses it, where an open of the name would fail before the rename
/// is asked. `NtSetInformationFile(FileRenameInformation)` when `flags` asks
/// for no more than replacing, `FileRenameInformationEx` with `flags`
/// otherwise (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information>).
/// The host's `NTSTATUS` on failure.
pub fn rename_handle_as_host(handle: BorrowedHandle<'_>, to: &Path, flags: u32) -> Result<(), i32> {
    /// `FileRenameInformation` / `FileRenameInformationEx`
    /// (`FILE_INFORMATION_CLASS`).
    const FILE_RENAME_INFORMATION: u32 = 10;
    const FILE_RENAME_INFORMATION_EX: u32 = 65;
    /// `FILE_RENAME_REPLACE_IF_EXISTS`.
    const FILE_RENAME_REPLACE_IF_EXISTS: u32 = 0x1;
    // FILE_RENAME_INFORMATION (x64): ReplaceIfExists (a BOOLEAN) or, in the
    // Ex class, Flags (a ULONG) @0, RootDirectory @8 (NULL), FileNameLength
    // @16 (bytes), FileName @20 — an NT path.
    let mut nt_name: Vec<u16> = r"\??\".encode_utf16().collect();
    nt_name.extend(to.as_os_str().encode_wide());
    let mut buf = vec![0u8; (20 + nt_name.len() * 2 + 2).max(24)];
    let class = if flags & !FILE_RENAME_REPLACE_IF_EXISTS == 0 {
        buf[0] = u8::from(flags & FILE_RENAME_REPLACE_IF_EXISTS != 0);
        FILE_RENAME_INFORMATION
    } else {
        buf[0..4].copy_from_slice(&flags.to_le_bytes());
        FILE_RENAME_INFORMATION_EX
    };
    buf[16..20].copy_from_slice(&((nt_name.len() * 2) as u32).to_le_bytes());
    for (i, unit) in nt_name.iter().enumerate() {
        buf[20 + i * 2..22 + i * 2].copy_from_slice(&unit.to_le_bytes());
    }
    set_information(handle, &buf, class)
}

/// `NtSetInformationFile(handle, …, class)` with `info`: the host's
/// `NTSTATUS` when it fails.
fn set_information(handle: BorrowedHandle<'_>, info: &[u8], class: u32) -> Result<(), i32> {
    let mut iosb = IoStatusBlock {
        status: 0,
        information: 0,
    };
    // SAFETY: the borrowed handle is live for the call, and `info` is a
    // structure of `class`, of its length.
    let status = unsafe {
        NtSetInformationFile(
            handle.as_raw_handle(),
            &mut iosb,
            info.as_ptr().cast(),
            info.len() as u32,
            class,
        )
    };
    if status < 0 {
        return Err(status);
    }
    Ok(())
}

/// `FileDispositionInformation` (`FILE_INFORMATION_CLASS`).
const FILE_DISPOSITION_INFORMATION_CLASS: u32 = 13;
/// `FileDispositionInformationEx` (`FILE_INFORMATION_CLASS`).
const FILE_DISPOSITION_INFORMATION_EX_CLASS: u32 = 64;
/// `FILE_DISPOSITION_DELETE` (`ntddk.h`).
const FILE_DISPOSITION_DELETE: u32 = 0x0001;
/// `FILE_DISPOSITION_POSIX_SEMANTICS` (`ntddk.h`).
const FILE_DISPOSITION_POSIX_SEMANTICS: u32 = 0x0002;
/// `FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE` (`ntddk.h`).
const FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE: u32 = 0x0010;

/// Set (`delete`) or cancel the delete of the object `handle` is open on, as
/// a program's `FileDispositionInformation` does on the host
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>);
/// `handle` needs `DELETE` access. The delete belongs to the object, not to
/// the handle: set, the object is delete-pending — every open of its name
/// fails `STATUS_DELETE_PENDING` — until the last handle of any open of it is
/// closed, and a cancel through any handle cancels it. The host judges the
/// call and its `NTSTATUS` is returned on failure: `STATUS_CANNOT_DELETE` for
/// a read-only file or a running image, `STATUS_DIRECTORY_NOT_EMPTY` for a
/// directory with entries.
pub fn set_delete_disposition(handle: BorrowedHandle<'_>, delete: bool) -> Result<(), i32> {
    // FILE_DISPOSITION_INFORMATION: one BOOLEAN.
    set_information(
        handle,
        &[u8::from(delete)],
        FILE_DISPOSITION_INFORMATION_CLASS,
    )
}

/// Delete the object `handle` (a handle with `DELETE` access) is open on: its
/// name goes when `handle` is closed, even while other handles still hold the
/// object — a POSIX-semantics `FileDispositionInformationEx`
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>)
/// that ignores the read-only attribute, as the delete was judged when it was
/// asked for. What a file system does at the last cleanup of an object a
/// program deleted, while handles of its own may still hold the object. A
/// file system without POSIX semantics (`STATUS_INVALID_PARAMETER`, as FAT
/// answers) gets a classic disposition, and the object goes with the last
/// handle. The host's `NTSTATUS` on failure (a directory that is not empty).
pub fn unlink_at_close(handle: BorrowedHandle<'_>) -> Result<(), i32> {
    /// `STATUS_INVALID_PARAMETER`.
    const STATUS_INVALID_PARAMETER: i32 = 0xC000_000D_u32 as i32;
    /// `STATUS_NOT_SUPPORTED`.
    const STATUS_NOT_SUPPORTED: i32 = 0xC000_00BB_u32 as i32;
    let flags = FILE_DISPOSITION_DELETE
        | FILE_DISPOSITION_POSIX_SEMANTICS
        | FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE;
    // NTFS keeps a classic delete already pending on the object as it is:
    // POSIX semantics asked for then do not take the name at this handle's
    // close (measured, `a_handle_carries_the_delete_of_its_object`). The
    // classic delete is cancelled first, so the POSIX one is the object's.
    let _ = set_delete_disposition(handle, false);
    match set_information(
        handle,
        &flags.to_le_bytes(),
        FILE_DISPOSITION_INFORMATION_EX_CLASS,
    ) {
        Err(STATUS_INVALID_PARAMETER | STATUS_NOT_SUPPORTED) => {
            set_delete_disposition(handle, true)
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file index this module reads is the one
    /// `GetFileInformationByHandle` reports, for a file, a directory and a
    /// hard link (two names, one object); and a directory's listing reports
    /// each child's own.
    #[test]
    fn query_and_listing_report_the_hosts_file_index() {
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        let link = dir.path().join("a-link.txt");
        let sub = dir.path().join("sub");
        std::fs::write(&a, b"A").unwrap();
        std::fs::write(&b, b"BB").unwrap();
        std::fs::hard_link(&a, &link).unwrap();
        std::fs::create_dir(&sub).unwrap();

        let by_handle = |path: &Path| -> (u64, u32) {
            let h = open(
                path,
                0,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            )
            .expect("open");
            // SAFETY: plain-data out structure.
            let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: `h` is live, `info` writable.
            assert_ne!(unsafe { GetFileInformationByHandle(h.0, &mut info) }, 0);
            (
                (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
                info.nNumberOfLinks,
            )
        };
        for path in [&a, &b, &link, &sub] {
            let got = query(path).expect("query");
            let (index, links) = by_handle(path);
            assert_eq!(got.file_index, index, "{}", path.display());
            assert_eq!(got.links, links, "{}", path.display());
        }
        let qa = query(&a).unwrap();
        assert_eq!(qa.size, 1);
        assert_eq!(qa.links, 2);
        assert!(!qa.is_dir());
        assert!(query(&sub).unwrap().is_dir());
        assert_eq!(qa.file_index, query(&link).unwrap().file_index);
        assert_ne!(qa.file_index, query(&b).unwrap().file_index);
        assert_ne!(qa.change_time, 0);

        let mut listed = list_dir(dir.path()).expect("list");
        listed.sort_by(|x, y| x.name.cmp(&y.name));
        let names: Vec<&str> = listed.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a-link.txt", "a.txt", "b.txt", "sub"]);
        for entry in &listed {
            let path = dir.path().join(&entry.name);
            assert_eq!(entry.file_index, by_handle(&path).0, "{}", entry.name);
        }
        assert_eq!(listed[3].attributes & 0x10, 0x10);
        assert_eq!(listed[2].size, 2);
    }

    /// A junction is read as itself — its own index and its reparse tag —
    /// by the query and the listing alike.
    #[test]
    fn a_junction_is_reported_as_itself() {
        use ah_process_output::ReliableOutput;
        const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target");
        let junction = dir.path().join("junction");
        std::fs::create_dir(&target).unwrap();
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let status = std::process::Command::new(Path::new(&system_root).join(r"System32\cmd.exe"))
            .args(["/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&target)
            .reliable_output()
            .expect("mklink");
        assert!(status.status.success(), "{status:?}");
        let link = query(&junction).expect("query junction");
        let real = query(&target).expect("query target");
        assert_eq!(link.reparse_tag, IO_REPARSE_TAG_MOUNT_POINT);
        assert_ne!(link.file_index, real.file_index);
        let listed = list_dir(dir.path()).expect("list");
        let entry = listed.iter().find(|e| e.name == "junction").expect("listed");
        assert_eq!(entry.reparse_tag, IO_REPARSE_TAG_MOUNT_POINT);
        assert_eq!(entry.file_index, link.file_index);
        assert_eq!(
            listed.iter().find(|e| e.name == "target").unwrap().reparse_tag,
            0
        );
    }

    /// A host link is read as the host stores it — the SubstituteName with
    /// its `\??\` prefix, a junction as a junction, a relative symbolic
    /// link's target as written — and a plain object is no link.
    #[test]
    fn a_link_reports_its_stored_target_and_kind() {
        use ah_process_output::ReliableOutput;
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let junction = dir.path().join("junction");
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        let status = std::process::Command::new(Path::new(&system_root).join(r"System32\cmd.exe"))
            .args(["/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&target)
            .reliable_output()
            .expect("mklink");
        assert!(status.status.success(), "{status:?}");
        assert_eq!(
            link(&junction).expect("link"),
            Some((
                format!(r"\??\{}", target.display()),
                crate::LinkKind::Junction
            ))
        );
        assert_eq!(attributes(&junction).expect("attributes") & 0x410, 0x410);
        assert_eq!(link(&target).expect("plain directory"), None);
        assert!(link_reparse_data(&target).expect("plain directory").is_none());
        // Relative symbolic links need developer mode or the privilege.
        let dir_link = dir.path().join("dir_link");
        let file_link = dir.path().join("file_link");
        std::fs::write(dir.path().join("f.txt"), "F").unwrap();
        if std::os::windows::fs::symlink_dir("target", &dir_link).is_ok()
            && std::os::windows::fs::symlink_file("f.txt", &file_link).is_ok()
        {
            assert_eq!(
                link(&dir_link).expect("link"),
                Some(("target".to_string(), crate::LinkKind::DirectorySymlink))
            );
            assert_eq!(
                link(&file_link).expect("link"),
                Some(("f.txt".to_string(), crate::LinkKind::Symlink))
            );
        }
        assert_eq!(
            attributes(&dir.path().join("missing")).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }

    #[test]
    fn a_missing_object_is_the_hosts_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = query(&dir.path().join("missing")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        let err = list_dir(&dir.path().join("missing")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }

    /// An ordinary open of `path` sharing everything, with `access`.
    fn hold(path: &Path, access: u32) -> Handle {
        open(path, access | SYNCHRONIZE, FILE_FLAG_BACKUP_SEMANTICS).expect("hold the object")
    }

    /// Mark `path` for deletion through `handle` (`FileDispositionInfo`),
    /// or cancel it.
    fn set_disposition(handle: &Handle, delete: bool) {
        if let Err(status) = set_delete_disposition(handle.borrow(), delete) {
            panic!("FileDispositionInformation: {status:#010x}");
        }
    }

    /// NTFS keeps the delete of the object, not of an open: marked while
    /// another handle holds it — a file or an empty directory — it is
    /// delete-pending until that handle is closed, and then gone; marked
    /// while nothing else holds it, it is gone at once; and a missing name
    /// reads as gone
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information>).
    #[test]
    fn a_marked_object_is_gone_when_its_last_handle_of_any_open_closes() {
        const DELETE: u32 = 0x0001_0000;
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("f.txt");
        let sub = dir.path().join("d");
        let alone = dir.path().join("alone.txt");
        std::fs::write(&file, b"F").unwrap();
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(&alone, b"A").unwrap();
        assert_eq!(delete_state(&dir.path().join("missing")), DeleteState::Gone);
        assert_eq!(
            delete_state(&dir.path().join("missing").join("below")),
            DeleteState::Gone
        );
        assert_eq!(
            mark_for_delete(&dir.path().join("missing")).unwrap(),
            DeleteState::Gone
        );

        assert_eq!(delete_state(&alone), DeleteState::Present);
        assert_eq!(mark_for_delete(&alone).unwrap(), DeleteState::Gone);
        assert!(!alone.exists());

        for path in [&file, &sub] {
            let keeper = hold(path, FILE_READ_ATTRIBUTES);
            assert_eq!(
                mark_for_delete(path).unwrap(),
                DeleteState::Pending,
                "{}",
                path.display()
            );
            assert_eq!(delete_state(path), DeleteState::Pending);
            // Marked again (a disposition already reached it): still pending.
            assert_eq!(mark_for_delete(path).unwrap(), DeleteState::Pending);
            drop(keeper);
            assert_eq!(delete_state(path), DeleteState::Gone, "{}", path.display());
        }

        // A delete a handle set and still holds reads as pending; once that
        // handle is the only one and closes, the object is gone.
        let held = dir.path().join("held.txt");
        std::fs::write(&held, b"H").unwrap();
        let marker = hold(&held, DELETE);
        set_disposition(&marker, true);
        assert_eq!(mark_for_delete(&held).unwrap(), DeleteState::Pending);
        drop(marker);
        assert_eq!(delete_state(&held), DeleteState::Gone);
    }

    /// A delete a handle cancels leaves an ordinary object; one that cannot
    /// be set — a read-only file, a directory that is not empty — is
    /// refused, and marks nothing.
    #[test]
    fn a_cancelled_or_refused_mark_leaves_the_object() {
        const DELETE: u32 = 0x0001_0000;
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("c.txt");
        std::fs::write(&file, b"C").unwrap();
        let keeper = hold(&file, DELETE);
        assert_eq!(mark_for_delete(&file).unwrap(), DeleteState::Pending);
        set_disposition(&keeper, false);
        assert_eq!(delete_state(&file), DeleteState::Present);
        drop(keeper);
        assert!(file.exists(), "a cancelled delete deletes nothing");

        let read_only = dir.path().join("ro.txt");
        std::fs::write(&read_only, b"R").unwrap();
        let mut permissions = std::fs::metadata(&read_only).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&read_only, permissions).unwrap();
        assert!(mark_for_delete(&read_only).is_err());
        assert_eq!(delete_state(&read_only), DeleteState::Present);
        // FILE_ATTRIBUTE_NORMAL: writable again, so the directory can go.
        set_attributes(&read_only, 0x80).unwrap();

        let full = dir.path().join("full");
        std::fs::create_dir(&full).unwrap();
        std::fs::write(full.join("x.txt"), b"X").unwrap();
        assert!(mark_for_delete(&full).is_err());
        assert_eq!(delete_state(&full), DeleteState::Present);
    }

    /// The calls a passthrough makes on its own handle on an object: the
    /// host judges a disposition (`STATUS_CANNOT_DELETE` for a read-only
    /// file, `STATUS_DIRECTORY_NOT_EMPTY`); a delete-pending object is still
    /// read through a handle, and a rename through the handle that holds the
    /// delete is refused; and `unlink_at_close` takes the name when its
    /// handle closes, though another handle still holds the object.
    #[test]
    fn a_handle_carries_the_delete_of_its_object() {
        const DELETE: u32 = 0x0001_0000;
        const STATUS_CANNOT_DELETE: i32 = 0xC000_0121_u32 as i32;
        const STATUS_DIRECTORY_NOT_EMPTY: i32 = 0xC000_0101_u32 as i32;
        let dir = tempfile::tempdir().expect("tempdir");

        let read_only = dir.path().join("ro.txt");
        std::fs::write(&read_only, b"R").unwrap();
        set_attributes(&read_only, 0x1).unwrap();
        let handle = hold(&read_only, DELETE);
        assert_eq!(
            set_delete_disposition(handle.borrow(), true),
            Err(STATUS_CANNOT_DELETE)
        );
        drop(handle);
        set_attributes(&read_only, 0x80).unwrap();
        let full = dir.path().join("full");
        std::fs::create_dir(&full).unwrap();
        std::fs::write(full.join("x.txt"), b"X").unwrap();
        let handle = hold(&full, DELETE);
        assert_eq!(
            set_delete_disposition(handle.borrow(), true),
            Err(STATUS_DIRECTORY_NOT_EMPTY)
        );
        drop(handle);

        let file = dir.path().join("f.txt");
        std::fs::write(&file, b"FILE").unwrap();
        let keeper = hold(&file, FILE_READ_ATTRIBUTES);
        let marker = hold(&file, DELETE);
        set_delete_disposition(marker.borrow(), true).expect("the disposition");
        assert_eq!(delete_state(&file), DeleteState::Pending);
        assert_eq!(
            query_handle(keeper.borrow()).expect("read through a handle").size,
            4
        );
        assert!(
            rename_handle_as_host(marker.borrow(), &dir.path().join("moved.txt"), 0).is_err(),
            "a delete-pending file is not renamed through its handle"
        );
        assert!(!dir.path().join("moved.txt").exists());
        // The last cleanup's delete: the name goes as the handle closes.
        unlink_at_close(marker.borrow()).expect("unlink");
        drop(marker);
        assert_eq!(delete_state(&file), DeleteState::Gone);
        assert_eq!(query_handle(keeper.borrow()).expect("still held").size, 4);
        drop(keeper);

        // An ordinary rename through a handle replaces only as asked.
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, b"A").unwrap();
        std::fs::write(&b, b"B").unwrap();
        let handle = hold(&a, DELETE);
        assert!(rename_handle_as_host(handle.borrow(), &b, 0).is_err());
        rename_handle_as_host(handle.borrow(), &b, 0x1).expect("replace");
        drop(handle);
        assert_eq!(std::fs::read(&b).unwrap(), b"A");
        assert!(!a.exists());
    }
}
