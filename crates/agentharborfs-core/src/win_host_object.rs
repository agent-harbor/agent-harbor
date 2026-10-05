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

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo,
    GetFileInformationByHandleEx, OPEN_EXISTING, SYNCHRONIZE,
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
}

/// One entry of [`list_dir`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostDirEntry {
    pub name: String,
    pub attributes: u32,
    pub size: u64,
    /// The child's `FileId` — its file index.
    pub file_index: u64,
    /// The child's reparse tag when it is a reparse point, else 0.
    pub reparse_tag: u32,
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
    /// So a failed query surfaces as the Win32 error the caller would see
    /// from the kernel32 equivalent.
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

/// A handle closed on drop.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by `open` and is closed exactly once.
        unsafe { CloseHandle(self.0) };
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// Open `path` itself (a link is not followed) for metadata queries, as
/// `std::fs::symlink_metadata` does: no data access, every share mode, so
/// the open never conflicts with the object's other users.
fn open(path: &Path, access: u32, flags: u32) -> std::io::Result<Handle> {
    let name = wide(path);
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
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
    query_handle(handle.0)
}

/// [`query`] on the handle it opened.
fn query_handle(handle: HANDLE) -> std::io::Result<HostObject> {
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
    let mut entries = Vec::new();
    // 64 KiB of `u64`s: entries are 8-aligned within the buffer.
    let mut buffer = vec![0u64; 8 * 1024];
    let mut class = FileIdBothDirectoryRestartInfo;
    loop {
        // SAFETY: `buffer` is writable for its whole byte length.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle.0,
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
            .output()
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

    #[test]
    fn a_missing_object_is_the_hosts_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = query(&dir.path().join("missing")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        let err = list_dir(&dir.path().join("missing")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }
}
