// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This module wraps the NT `NtOpenFile` / `NtQueryInformationFile` and Win32
// `GetFileInformationByHandle` / `DeviceIoControl` APIs, all of which require
// `unsafe`. The crate as a whole denies `unsafe_code`; this per-module allow
// keeps the discipline elsewhere while permitting the small, well-commented
// FFI blocks below. Each `unsafe` block still carries a SAFETY comment
// describing the invariant it relies on.
#![allow(unsafe_code)]

//! Handle-relative, reparse-transparent filesystem primitives for Windows.
//!
//! These are the Windows counterparts of the `openat(2)` / `fstatat(2)` /
//! `readlinkat(2)` helpers the Unix arm of this crate uses to walk an untrusted
//! worktree without ever re-resolving a path by name. Every function here is a
//! one-for-one analogue of a Unix primitive in `lib.rs`:
//!
//! | Unix | Windows |
//! |---|---|
//! | `openat(dirfd, name, O_DIRECTORY \| O_NOFOLLOW)` | [`open_directory_at`] |
//! | `openat(dirfd, name, O_RDONLY \| O_NOFOLLOW)` | [`open_regular_at`] |
//! | `fstatat(dirfd, name, AT_SYMLINK_NOFOLLOW)` | [`metadata_at`] |
//! | `readlinkat(dirfd, name)` | [`read_link_at`] |
//! | `open(path, O_DIRECTORY \| O_NOFOLLOW)` | [`open_directory_without_following`] |
//!
//! The reason for reaching for the NT API rather than `CreateFileW` is that
//! `OBJECT_ATTRIBUTES::RootDirectory` is the only Windows mechanism that
//! resolves a name *relative to an already-open directory handle*. Every
//! `CreateFileW` variant re-resolves the complete path by name on each call, so
//! it cannot reproduce the `openat` guarantee that the ancestors traversed are
//! exactly the ancestors previously inspected. `FILE_OPEN_REPARSE_POINT` is the
//! exact analogue of `O_NOFOLLOW`, `FILE_DIRECTORY_FILE` of `O_DIRECTORY`, and
//! `FILE_NON_DIRECTORY_FILE` closes the "the leaf turned into a directory" race.
//!
//! Documentation for the NT entry points used here:
//! - <https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntopenfile>
//! - <https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/wdm/ns-wdm-_object_attributes>
//! - <https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_stat_information>
//! - <https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fscc/c8e77b37-3909-4fe6-a4ea-2b9d423b1ee4>
//!   (`REPARSE_DATA_BUFFER`)

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::ptr;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN_REPARSE_POINT, FILE_STAT_INFORMATION,
    FILE_SYNCHRONOUS_IO_NONALERT, FileStatInformation, NtOpenFile, NtQueryInformationFile,
};
use windows_sys::Win32::Foundation::{
    HANDLE, NTSTATUS, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_TRAVERSE, GetFileInformationByHandle, MAXIMUM_REPARSE_DATA_BUFFER_SIZE, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};
use windows_sys::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;
use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_SYMLINK;

/// Share mode used for every open performed here.
///
/// The snapshot must observe the host worktree without changing how other
/// processes may use it, so nothing is excluded. In particular
/// `FILE_SHARE_DELETE` is deliberately included: excluding it would pin the
/// entire traversed ancestor chain against rename and delete for the duration
/// of the snapshot, which is a visible behavioural change and a source of
/// sharing violations. Rename resistance is not needed for correctness because
/// resolution is handle-relative rather than by name.
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

/// Access rights required to use a directory handle as an
/// `OBJECT_ATTRIBUTES::RootDirectory` and to query its identity.
const DIRECTORY_ACCESS: u32 =
    FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;

/// Access rights required to read a tracked file's bytes and metadata.
const REGULAR_ACCESS: u32 = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;

/// Access rights required only to inspect metadata and reparse data.
const METADATA_ACCESS: u32 = FILE_READ_ATTRIBUTES | SYNCHRONIZE;

/// `SYMLINK_FLAG_RELATIVE` from `ntifs.h`: the substitute name is relative to
/// the directory containing the link rather than a fully qualified NT path.
const SYMLINK_FLAG_RELATIVE: u32 = 0x0000_0001;

/// Raw, no-follow metadata for one filesystem object, gathered from a single
/// open handle.
///
/// Both queries below run against the same handle, so they describe the same
/// file object even if the name is concurrently rebound.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RawFileMetadata {
    /// `FILE_STAT_INFORMATION::FileAttributes`.
    pub(crate) file_attributes: u32,
    /// `FILE_STAT_INFORMATION::ReparseTag`; zero when the object carries no
    /// reparse point.
    pub(crate) reparse_tag: u32,
    /// `FILE_STAT_INFORMATION::NumberOfLinks`, the `st_nlink` analogue.
    pub(crate) number_of_links: u32,
    /// `BY_HANDLE_FILE_INFORMATION::dwVolumeSerialNumber`, the `st_dev`
    /// analogue.
    pub(crate) volume_serial_number: u32,
    /// The 64-bit NTFS file ID, the `st_ino` analogue.
    pub(crate) file_id: i64,
    /// `FILE_STAT_INFORMATION::EndOfFile`.
    pub(crate) end_of_file: i64,
    /// `FILE_STAT_INFORMATION::LastWriteTime`, in 100-nanosecond ticks.
    pub(crate) last_write_time: i64,
    /// `FILE_STAT_INFORMATION::ChangeTime`, the `st_ctime` analogue, in
    /// 100-nanosecond ticks.
    pub(crate) change_time: i64,
}

impl RawFileMetadata {
    /// True when the object carries a reparse point of any tag.
    ///
    /// This is the parent-component rejection predicate. It is deliberately
    /// broader than "is a symbolic link": junctions
    /// (`IO_REPARSE_TAG_MOUNT_POINT`), OneDrive placeholders, AppExecLinks and
    /// every future tag redirect name resolution just as a symlink does, and
    /// none of them is representable in a Git tree.
    pub(crate) fn has_reparse_point(self) -> bool {
        self.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }

    /// True only for `IO_REPARSE_TAG_SYMLINK`. Every other tag is rejected by
    /// the caller as an unsupported filesystem type.
    pub(crate) fn is_symlink(self) -> bool {
        self.has_reparse_point() && self.reparse_tag == IO_REPARSE_TAG_SYMLINK
    }

    /// True when the object is a directory, including a directory symlink.
    pub(crate) fn is_directory_attribute(self) -> bool {
        self.file_attributes & FILE_ATTRIBUTE_DIRECTORY != 0
    }
}

/// Open a directory by full path without following a final reparse point.
///
/// The direct analogue of `open(path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW)`.
/// This is used exactly once per repository, for the already canonicalized
/// repository root; every component below it is opened handle-relative.
pub(crate) fn open_directory_without_following(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .access_mode(DIRECTORY_ACCESS)
        .share_mode(SHARE_ALL)
        // `FILE_FLAG_BACKUP_SEMANTICS` is what permits opening a directory at
        // all; `FILE_FLAG_OPEN_REPARSE_POINT` is the `O_NOFOLLOW` analogue.
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options.open(path)?;
    // Unlike `O_DIRECTORY`, the flags above do not *require* a directory, and
    // unlike `O_NOFOLLOW` they do not fail on a reparse point — they merely
    // return the link itself. Enforce both explicitly so the guarantee matches.
    let metadata = file_metadata(&file)?;
    if metadata.has_reparse_point() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is a reparse point", path.display()),
        ));
    }
    if !metadata.is_directory_attribute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a directory", path.display()),
        ));
    }
    Ok(file)
}

/// Open a subdirectory relative to `parent` without following a reparse point.
///
/// The direct analogue of
/// `openat(parent, name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW)`.
pub(crate) fn open_directory_at(parent: &File, name: &OsStr) -> io::Result<File> {
    open_at(
        parent,
        name,
        DIRECTORY_ACCESS,
        FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
    )
}

/// Open a non-directory relative to `parent` without following a reparse point.
///
/// The direct analogue of `openat(parent, name, O_RDONLY | O_NOFOLLOW)`.
/// `FILE_NON_DIRECTORY_FILE` additionally closes the race where the leaf is
/// replaced by a directory between the metadata query and the open.
pub(crate) fn open_regular_at(parent: &File, name: &OsStr) -> io::Result<File> {
    open_at(
        parent,
        name,
        REGULAR_ACCESS,
        FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
    )
}

/// Read no-follow metadata for `name` relative to `parent`.
///
/// The direct analogue of `fstatat(parent, name, AT_SYMLINK_NOFOLLOW)`.
/// Returns `Ok(None)` when the name does not exist, mirroring the Unix arm's
/// `ErrorKind::NotFound` mapping.
pub(crate) fn metadata_at(parent: &File, name: &OsStr) -> io::Result<Option<RawFileMetadata>> {
    let file = match open_at(
        parent,
        name,
        METADATA_ACCESS,
        FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
    ) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    file_metadata(&file).map(Some)
}

/// Read no-follow metadata from an already open handle.
///
/// The analogue of `fstat(2)`. Both queries run against the same handle, so
/// they cannot straddle a rename of the name that produced it.
pub(crate) fn file_metadata(file: &File) -> io::Result<RawFileMetadata> {
    let handle = file.as_raw_handle() as HANDLE;

    // `FILE_STAT_INFORMATION` is the single query that returns attributes, the
    // reparse tag, the link count, the change time and the size together; the
    // Win32 surface needs three separate calls for the same field set and
    // exposes no change-time analogue at all.
    let mut stat = FILE_STAT_INFORMATION::default();
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: `handle` is a live handle owned by `file` for the duration of the
    // call, and `stat`/`status_block` are correctly sized, writable output
    // buffers of exactly the type the information class names.
    let status = unsafe {
        NtQueryInformationFile(
            handle,
            &mut status_block,
            ptr::from_mut(&mut stat).cast(),
            u32::try_from(size_of::<FILE_STAT_INFORMATION>())
                .expect("FILE_STAT_INFORMATION fits in u32"),
            FileStatInformation,
        )
    };
    if status < 0 {
        return Err(nt_error(status));
    }

    // `FILE_STAT_INFORMATION` carries no volume serial number, which is the
    // `st_dev` half of the identity, so pair it with the one Win32 query that
    // does. Both describe the same handle.
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `handle` is live and `information` is a correctly sized, writable
    // output buffer.
    let queried = unsafe { GetFileInformationByHandle(handle, &mut information) };
    if queried == 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(RawFileMetadata {
        file_attributes: stat.FileAttributes,
        reparse_tag: stat.ReparseTag,
        number_of_links: stat.NumberOfLinks,
        volume_serial_number: information.dwVolumeSerialNumber,
        file_id: stat.FileId,
        end_of_file: stat.EndOfFile,
        last_write_time: stat.LastWriteTime,
        change_time: stat.ChangeTime,
    })
}

/// Read the target of a symbolic link `name` relative to `parent`.
///
/// The direct analogue of `readlinkat(2)`, restricted to
/// `IO_REPARSE_TAG_SYMLINK`. Junctions (`IO_REPARSE_TAG_MOUNT_POINT`) and every
/// other tag are rejected here rather than being mapped to a Git `120000`
/// entry: a junction always names an absolute local volume path, which no Git
/// tree can express, and the remaining tags are not name redirections at all.
///
/// Returns the target and whether the link designates a directory, which is
/// what selects `symlink_dir` over `symlink_file` when the link is recreated.
pub(crate) fn read_link_at(parent: &File, name: &OsStr) -> io::Result<(PathBuf, bool)> {
    let file = open_at(
        parent,
        name,
        METADATA_ACCESS,
        FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
    )?;
    let metadata = file_metadata(&file)?;
    if !metadata.is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "reparse tag {:#010x} is not a symbolic link",
                metadata.reparse_tag
            ),
        ));
    }

    let mut buffer = vec![0_u8; MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize];
    let mut returned = 0_u32;
    // SAFETY: the handle is live, the control code takes no input buffer, and
    // `buffer` is writable for exactly the length passed. `returned` receives
    // the number of bytes actually written.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as HANDLE,
            FSCTL_GET_REPARSE_POINT,
            ptr::null(),
            0,
            buffer.as_mut_ptr().cast(),
            MAXIMUM_REPARSE_DATA_BUFFER_SIZE,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    buffer.truncate(returned as usize);
    let target = parse_symlink_reparse_buffer(&buffer)?;
    Ok((target, metadata.is_directory_attribute()))
}

/// Parse a `REPARSE_DATA_BUFFER` carrying `IO_REPARSE_TAG_SYMLINK`.
///
/// Every offset and length in the buffer is attacker-influenced (a repository
/// under test can create arbitrary reparse points), so each field is validated
/// against the number of bytes the filesystem actually returned before any
/// slicing happens.
///
/// Layout (MS-FSCC 2.1.2.4):
/// ```text
/// u32 ReparseTag
/// u16 ReparseDataLength
/// u16 Reserved
/// u16 SubstituteNameOffset
/// u16 SubstituteNameLength
/// u16 PrintNameOffset
/// u16 PrintNameLength
/// u32 Flags
/// u16 PathBuffer[]
/// ```
fn parse_symlink_reparse_buffer(buffer: &[u8]) -> io::Result<PathBuf> {
    const HEADER_LEN: usize = 8;
    const SYMLINK_HEADER_LEN: usize = 12;
    const PATH_BUFFER_OFFSET: usize = HEADER_LEN + SYMLINK_HEADER_LEN;

    let malformed = |detail: &str| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("malformed symbolic-link reparse buffer: {detail}"),
        )
    };

    if buffer.len() < PATH_BUFFER_OFFSET {
        return Err(malformed("truncated header"));
    }
    let tag = u32::from_le_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]);
    if tag != IO_REPARSE_TAG_SYMLINK {
        return Err(malformed(&format!("unexpected reparse tag {tag:#010x}")));
    }
    let data_length = usize::from(u16::from_le_bytes([buffer[4], buffer[5]]));
    let available = buffer
        .len()
        .checked_sub(HEADER_LEN)
        .ok_or_else(|| malformed("truncated header"))?;
    if data_length > available || data_length < SYMLINK_HEADER_LEN {
        return Err(malformed("declared data length exceeds returned bytes"));
    }
    // Everything after the fixed header, bounded by the length the filesystem
    // declared rather than by the size of the buffer that was handed over.
    let data = &buffer[HEADER_LEN..HEADER_LEN + data_length];

    let read_u16 = |offset: usize| u16::from_le_bytes([data[offset], data[offset + 1]]);
    let substitute_offset = usize::from(read_u16(0));
    let substitute_length = usize::from(read_u16(2));
    let print_offset = usize::from(read_u16(4));
    let print_length = usize::from(read_u16(6));
    let flags = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);

    let names = &data[SYMLINK_HEADER_LEN..];
    let slice_name = |offset: usize, length: usize| -> io::Result<Vec<u16>> {
        if !length.is_multiple_of(2) || !offset.is_multiple_of(2) {
            return Err(malformed("name offset or length is not WCHAR aligned"));
        }
        let end = offset.checked_add(length).ok_or_else(|| malformed("name extent overflows"))?;
        if end > names.len() {
            return Err(malformed("name extent exceeds the reparse data"));
        }
        Ok(names[offset..end]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect())
    };

    // Git-for-Windows reads symbolic links through the substitute name, so use
    // the same field; the print name is a display convenience that a link may
    // legitimately omit. For an absolute link the substitute name is an NT path
    // (`\??\C:\...`), which is stripped back to its Win32 form.
    let substitute = slice_name(substitute_offset, substitute_length)?;
    let name = if substitute.is_empty() {
        slice_name(print_offset, print_length)?
    } else {
        substitute
    };
    if name.is_empty() {
        return Err(malformed("empty target"));
    }
    if name.contains(&0) {
        return Err(malformed("target contains an embedded NUL"));
    }

    let mut target = OsString::from_wide(&name);
    if flags & SYMLINK_FLAG_RELATIVE == 0 {
        let text = target.to_string_lossy().into_owned();
        if let Some(stripped) = text.strip_prefix(r"\??\") {
            target = OsString::from(stripped);
        }
    }
    Ok(PathBuf::from(target))
}

/// Open `name` relative to the directory handle `parent`.
///
/// This is the whole reason the NT API is used: `OBJECT_ATTRIBUTES` is given a
/// `RootDirectory` handle and a *single* path component, so the object manager
/// resolves the name inside the directory that handle already designates. No
/// part of the ancestor chain is re-resolved by name, which is what makes the
/// traversal equivalent to `openat`.
fn open_at(parent: &File, name: &OsStr, access: u32, options: u32) -> io::Result<File> {
    let mut component = nt_path_component(name)?;
    // `UNICODE_STRING` borrows `component`; both live to the end of this
    // function and `component` is never reallocated after this point, so the
    // pointer cannot dangle. (`ah-sandbox-windows` re-seats this pointer on
    // every access because its wrapper outlives the call; here the borrow is
    // strictly scoped to the single `NtOpenFile` below.)
    let byte_length = u16::try_from(component.len() * size_of::<u16>()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "filesystem path component exceeds the NT name length limit",
        )
    })?;
    let object_name = UNICODE_STRING {
        Length: byte_length,
        MaximumLength: byte_length,
        Buffer: component.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: u32::try_from(size_of::<OBJECT_ATTRIBUTES>()).expect("OBJECT_ATTRIBUTES fits u32"),
        RootDirectory: parent.as_raw_handle() as HANDLE,
        ObjectName: &object_name,
        // Win32 — and therefore the Git checkout that produced these names — is
        // case-insensitive, so the traversal must be too or a tracked path
        // would spuriously appear missing.
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: ptr::null(),
        SecurityQualityOfService: ptr::null(),
    };

    let mut handle: HANDLE = ptr::null_mut();
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: `attributes` points at live storage naming a single component
    // relative to `parent`, which stays open across the call; `handle` and
    // `status_block` are writable outputs. A successful call yields a new owned
    // kernel handle.
    let status = unsafe {
        NtOpenFile(
            &mut handle,
            access,
            &attributes,
            &mut status_block,
            SHARE_ALL,
            options,
        )
    };
    if status < 0 {
        return Err(nt_error(status));
    }
    if handle.is_null() {
        return Err(io::Error::other(
            "NtOpenFile reported success without returning a handle",
        ));
    }
    // SAFETY: `NtOpenFile` returned a new owned handle that nothing else holds,
    // so transferring ownership to `File` is sound and closes it exactly once.
    Ok(unsafe { File::from_raw_handle(handle.cast()) })
}

/// Validate and encode a single path component for a handle-relative open.
///
/// The Windows analogue of `c_path_component`. It is deliberately stricter than
/// the Unix version because the NT namespace gives a name more meanings: a
/// separator would re-introduce multi-component resolution, a colon would open
/// an alternate data stream instead of the file, and a wildcard is matched by
/// some NT callers.
fn nt_path_component(name: &OsStr) -> io::Result<Vec<u16>> {
    let invalid = |detail: &str| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("filesystem path component {detail}"),
        )
    };
    let encoded = name.encode_wide().collect::<Vec<u16>>();
    if encoded.is_empty() {
        return Err(invalid("is empty"));
    }
    if encoded.contains(&0) {
        return Err(invalid("contains NUL"));
    }
    for unit in &encoded {
        match u8::try_from(*unit).map(char::from) {
            Ok('\\' | '/') => return Err(invalid("contains a path separator")),
            Ok(':') => return Err(invalid("contains an alternate-data-stream separator")),
            Ok('*' | '?' | '"' | '<' | '>' | '|') => {
                return Err(invalid("contains a wildcard or reserved character"));
            }
            _ => {}
        }
    }
    let text = OsString::from_wide(&encoded);
    if text == OsStr::new(".") || text == OsStr::new("..") {
        return Err(invalid("is a relative directory reference"));
    }
    Ok(encoded)
}

/// Map an `NTSTATUS` failure onto the Win32 error space so that
/// [`io::Error::kind`] keeps working — `metadata_at` depends on
/// `ErrorKind::NotFound` exactly as the Unix arm depends on `ENOENT`.
fn nt_error(status: NTSTATUS) -> io::Error {
    // SAFETY: `RtlNtStatusToDosError` is a pure mapping function over its
    // argument and touches no caller memory.
    let code = unsafe { RtlNtStatusToDosError(status) };
    io::Error::from_raw_os_error(code as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_path_components() {
        for candidate in [
            "",
            ".",
            "..",
            "a/b",
            "a\\b",
            "stream:name",
            "wild*card",
            "quer?y",
        ] {
            assert!(
                nt_path_component(OsStr::new(candidate)).is_err(),
                "component {candidate:?} must be rejected"
            );
        }
        assert!(nt_path_component(OsStr::new("plain-name.txt")).is_ok());
        // Trailing dots and reserved DOS device names are ordinary NT names
        // when resolved relative to a directory handle, so they are accepted
        // here rather than silently rewritten the way Win32 would.
        assert!(nt_path_component(OsStr::new("CON")).is_ok());
    }

    #[test]
    fn rejects_malformed_reparse_buffers() {
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&IO_REPARSE_TAG_SYMLINK.to_le_bytes());
        buffer.extend_from_slice(&12_u16.to_le_bytes()); // ReparseDataLength
        buffer.extend_from_slice(&0_u16.to_le_bytes()); // Reserved
        buffer.extend_from_slice(&0_u16.to_le_bytes()); // SubstituteNameOffset
        buffer.extend_from_slice(&0xfffe_u16.to_le_bytes()); // SubstituteNameLength
        buffer.extend_from_slice(&0_u16.to_le_bytes()); // PrintNameOffset
        buffer.extend_from_slice(&0_u16.to_le_bytes()); // PrintNameLength
        buffer.extend_from_slice(&SYMLINK_FLAG_RELATIVE.to_le_bytes());
        let error = parse_symlink_reparse_buffer(&buffer)
            .expect_err("an out-of-range name extent must be rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);

        let truncated = parse_symlink_reparse_buffer(&buffer[..6])
            .expect_err("a truncated header must be rejected");
        assert_eq!(truncated.kind(), io::ErrorKind::InvalidData);

        let mut wrong_tag = buffer.clone();
        wrong_tag[0..4].copy_from_slice(&0xA000_0003_u32.to_le_bytes());
        let junction = parse_symlink_reparse_buffer(&wrong_tag)
            .expect_err("a junction reparse tag must be rejected");
        assert_eq!(junction.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn parses_a_relative_symbolic_link_target() {
        let target = "..\\outside-target".encode_utf16().collect::<Vec<u16>>();
        let name_bytes = target.iter().flat_map(|unit| unit.to_le_bytes()).collect::<Vec<u8>>();
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&IO_REPARSE_TAG_SYMLINK.to_le_bytes());
        buffer.extend_from_slice(
            &u16::try_from(12 + name_bytes.len()).expect("length fits").to_le_bytes(),
        );
        buffer.extend_from_slice(&0_u16.to_le_bytes());
        buffer.extend_from_slice(&0_u16.to_le_bytes());
        buffer.extend_from_slice(
            &u16::try_from(name_bytes.len()).expect("length fits").to_le_bytes(),
        );
        buffer.extend_from_slice(&0_u16.to_le_bytes());
        buffer.extend_from_slice(&0_u16.to_le_bytes());
        buffer.extend_from_slice(&SYMLINK_FLAG_RELATIVE.to_le_bytes());
        buffer.extend_from_slice(&name_bytes);
        assert_eq!(
            parse_symlink_reparse_buffer(&buffer).expect("parse relative symlink"),
            PathBuf::from("..\\outside-target")
        );
    }

    #[test]
    fn strips_the_nt_prefix_from_absolute_targets() {
        let target = r"\??\C:\absolute\target".encode_utf16().collect::<Vec<u16>>();
        let name_bytes = target.iter().flat_map(|unit| unit.to_le_bytes()).collect::<Vec<u8>>();
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&IO_REPARSE_TAG_SYMLINK.to_le_bytes());
        buffer.extend_from_slice(
            &u16::try_from(12 + name_bytes.len()).expect("length fits").to_le_bytes(),
        );
        buffer.extend_from_slice(&0_u16.to_le_bytes());
        buffer.extend_from_slice(&0_u16.to_le_bytes());
        buffer.extend_from_slice(
            &u16::try_from(name_bytes.len()).expect("length fits").to_le_bytes(),
        );
        buffer.extend_from_slice(&0_u16.to_le_bytes());
        buffer.extend_from_slice(&0_u16.to_le_bytes());
        buffer.extend_from_slice(&0_u32.to_le_bytes());
        buffer.extend_from_slice(&name_bytes);
        assert_eq!(
            parse_symlink_reparse_buffer(&buffer).expect("parse absolute symlink"),
            PathBuf::from(r"C:\absolute\target")
        );
    }

    #[test]
    fn handle_relative_open_resolves_inside_the_parent_only() {
        let fixture = tempfile::Builder::new()
            .prefix("ah-source-snapshot-winat-")
            .tempdir()
            .expect("create winat fixture");
        let nested = fixture.path().join("nested");
        std::fs::create_dir(&nested).expect("create nested directory");
        std::fs::write(nested.join("leaf.txt"), b"leaf bytes").expect("write leaf");

        let root = open_directory_without_following(fixture.path()).expect("open fixture root");
        let child = open_directory_at(&root, OsStr::new("nested")).expect("open nested");
        let leaf = metadata_at(&child, OsStr::new("leaf.txt"))
            .expect("stat leaf")
            .expect("leaf exists");
        assert!(!leaf.is_directory_attribute());
        assert!(!leaf.has_reparse_point());
        assert_eq!(leaf.number_of_links, 1);
        assert_eq!(leaf.end_of_file, 10);

        assert!(
            metadata_at(&child, OsStr::new("absent.txt")).expect("stat absent").is_none(),
            "a missing name must map to Ok(None), matching fstatat's ENOENT"
        );
        // A separator in the component would smuggle multi-component
        // resolution past the per-component checks in `lib.rs`.
        assert!(open_directory_at(&root, OsStr::new("nested/deeper")).is_err());

        let mut file = open_regular_at(&child, OsStr::new("leaf.txt")).expect("open leaf");
        let mut contents = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut contents).expect("read leaf");
        assert_eq!(contents, b"leaf bytes");

        // `FILE_NON_DIRECTORY_FILE` must refuse a directory, and
        // `FILE_DIRECTORY_FILE` must refuse a plain file.
        assert!(open_regular_at(&root, OsStr::new("nested")).is_err());
        assert!(open_directory_at(&child, OsStr::new("leaf.txt")).is_err());

        // Identity comes from the handle, so re-opening the same name yields
        // the same identity while a different file does not.
        let reopened = file_metadata(&open_regular_at(&child, OsStr::new("leaf.txt")).unwrap())
            .expect("re-stat leaf");
        assert_eq!(reopened.file_id, leaf.file_id);
        assert_eq!(reopened.volume_serial_number, leaf.volume_serial_number);
    }
}
