// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reparse points on the AgentHarborFS WinFsp volume
//! (Windows-Sandbox-Transparency M4, `Local-Sandboxing-on-Windows.md`
//! § 1.2 and § 5.11).
//!
//! The volume is mounted with `FSP_FSCTL_VOLUME_PARAMS::ReparsePoints`, so
//! WinFsp's user-mode dispatcher resolves links itself
//! (<https://winfsp.dev/doc/>, `FSP_FILE_SYSTEM_INTERFACE::ResolveReparsePoints`
//! and `FspFileSystemResolveReparsePoints` in
//! <https://github.com/winfsp/winfsp/blob/master/inc/winfsp/winfsp.h>): a
//! symbolic link with a relative target is followed inside the volume, one
//! with an absolute target and every junction is handed back to the I/O
//! manager as `STATUS_REPARSE`, which re-parses the target **through the
//! caller's device map** — for a sandboxed process the § 5.8 map, so a target
//! on a redirected drive comes back into this volume under its own name and
//! is classified (§ 5.2) like any other path.  That is how every access
//! through a link stays classified by its resolved target.
//!
//! The adapter only has to say which objects are links and what they hold.
//! Two kinds of object can be one:
//!
//! * a **host** object reached as read-only passthrough or through a
//!   writable carve-out (`BranchPassthrough`).  § 1.2: "Create a link inside
//!   a writable host carve-out — created on the host".  Its reparse data is
//!   the host's own, read and written here with the `FSCTL_*_REPARSE_POINT`
//!   codes on the host object (this module);
//! * a **link node** of the branch (`BranchPath`), the M2 representation —
//!   formatted with `agentharborfs_proto::reparse`, the same code the shim
//!   uses.
//!
//! Only `IO_REPARSE_TAG_SYMLINK` and `IO_REPARSE_TAG_MOUNT_POINT` are ever
//! reported as reparse points ([`agentharborfs_proto::reparse::is_link_tag`]):
//! the I/O manager follows those by itself.  Every other host tag (WOF
//! compression, cloud files, dedup, app-exec links) needs a file-system
//! filter attached to the host volume to interpret it; reported here it would
//! come back from the I/O manager as `STATUS_IO_REPARSE_TAG_NOT_HANDLED`.  Such
//! objects keep being served as plain files and directories, read through the
//! host, which is where those filters are.

use std::ffi::OsStr;
use std::fs::Metadata;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};

use agentharborfs_proto::reparse::is_link_tag;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FileAttributeTagInfo,
    GetFileInformationByHandleEx, MAXIMUM_REPARSE_DATA_BUFFER_SIZE,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    FSCTL_DELETE_REPARSE_POINT, FSCTL_GET_REPARSE_POINT, FSCTL_SET_REPARSE_POINT,
};

/// `ERROR_NOT_A_REPARSE_POINT`.
const ERROR_NOT_A_REPARSE_POINT: i32 = 4390;

/// Open the host object at `path` itself — a link is not followed — for
/// reading its attributes (`write == false`) or for setting / deleting its
/// reparse data.  NTFS requires `FILE_WRITE_DATA` or `FILE_WRITE_ATTRIBUTES`
/// for the latter
/// (<https://learn.microsoft.com/windows-hardware/drivers/ifs/fsctl-set-reparse-point>);
/// `FILE_FLAG_BACKUP_SEMANTICS` lets the same open name a directory.
fn open_link_itself(path: &Path, write: bool) -> std::io::Result<std::fs::File> {
    let access = if write {
        FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | FILE_WRITE_DATA
    } else {
        FILE_READ_ATTRIBUTES
    };
    std::fs::OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// `DeviceIoControl(code)` on `file` with `input`, into `output`; the number
/// of bytes returned.
fn fsctl(file: &std::fs::File, code: u32, input: &[u8], output: &mut [u8]) -> std::io::Result<u32> {
    let mut returned = 0u32;
    let (in_ptr, in_len) = if input.is_empty() {
        (std::ptr::null(), 0)
    } else {
        (input.as_ptr().cast(), input.len() as u32)
    };
    let (out_ptr, out_len) = if output.is_empty() {
        (std::ptr::null_mut(), 0)
    } else {
        (output.as_mut_ptr().cast(), output.len() as u32)
    };
    // SAFETY: `file` is an open handle for the duration of the call; the
    // buffers are live slices of exactly the lengths passed (or null with a
    // zero length); `returned` is a live out-parameter; no OVERLAPPED — the
    // handle was opened for synchronous I/O.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            code,
            in_ptr,
            in_len,
            out_ptr,
            out_len,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(returned)
}

/// The reparse tag of the host object at `path` (not followed), `None` when
/// it carries none.
pub(crate) fn host_reparse_tag(path: &Path) -> std::io::Result<Option<u32>> {
    let file = open_link_itself(path, false)?;
    let mut info = FILE_ATTRIBUTE_TAG_INFO {
        FileAttributes: 0,
        ReparseTag: 0,
    };
    // SAFETY: `info` is a live `FILE_ATTRIBUTE_TAG_INFO` of the size passed,
    // the class that names it.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileAttributeTagInfo,
            (&mut info as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0).then_some(info.ReparseTag))
}

/// The link tag of the host object `meta` describes (its unfollowed
/// metadata, at `path`): `Some` only for a symbolic link or a mount point
/// (see the module docs for why every other tag is not reported).  Free for
/// an object without `FILE_ATTRIBUTE_REPARSE_POINT` — the common case — which
/// costs no further host query.
pub(crate) fn host_link_tag(meta: &Metadata, path: &Path) -> Option<u32> {
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return None;
    }
    host_reparse_tag(path).ok().flatten().filter(|tag| is_link_tag(*tag))
}

/// [`host_link_tag`] for an object whose attributes and reparse tag are
/// already in hand (a [`agentharborfs_core::win_host_object`] query or
/// listing): the tag when it is a link's, else 0.
pub(crate) fn link_tag_of(attributes: u32, reparse_tag: u32) -> u32 {
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && is_link_tag(reparse_tag) {
        reparse_tag
    } else {
        0
    }
}

/// The reparse data (`REPARSE_DATA_BUFFER`) of the host link at `path`, not
/// followed; `Ok(None)` when the object is not a link (no reparse point, or
/// one with a tag [`host_link_tag`] does not report).
pub(crate) fn host_link_reparse_data(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let file = open_link_itself(path, false)?;
    let mut buf = vec![0u8; MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize];
    match fsctl(&file, FSCTL_GET_REPARSE_POINT, &[], &mut buf) {
        Ok(n) => {
            buf.truncate(n as usize);
            let tag = agentharborfs_proto::reparse::reparse_tag_of(&buf).unwrap_or(0);
            Ok(is_link_tag(tag).then_some(buf))
        }
        Err(e) if e.raw_os_error() == Some(ERROR_NOT_A_REPARSE_POINT) => Ok(None),
        Err(e) => Err(e),
    }
}

/// `FSCTL_SET_REPARSE_POINT` with `data` on the host object at `path` — NTFS
/// applies its own rules (an empty directory, matching tags on replace).
pub(crate) fn host_set_reparse(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let file = open_link_itself(path, true)?;
    fsctl(&file, FSCTL_SET_REPARSE_POINT, data, &mut []).map(|_| ())
}

/// `FSCTL_DELETE_REPARSE_POINT` with `data` (a header naming the tag) on the
/// host object at `path`.
pub(crate) fn host_delete_reparse(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let file = open_link_itself(path, true)?;
    fsctl(&file, FSCTL_DELETE_REPARSE_POINT, data, &mut []).map(|_| ())
}

/// `path` with a `\\?\` / `\\?\UNC\` verbatim prefix removed, for comparing
/// a `std::fs::canonicalize` result with a plainly spelled path.
fn strip_verbatim(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// Do two absolute host paths name the same spelling, ignoring case (NTFS
/// names are case-insensitive) and a trailing separator?
fn same_spelling(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
    norm(a) == norm(b)
}

/// Does the host path `drive_root` + `rel` pass THROUGH a host link — a
/// symbolic link or mount point at any component but the last?
///
/// `FSP_FILE_SYSTEM_INTERFACE::GetSecurityByName` must answer `STATUS_REPARSE`
/// for such a path (winfsp.h: "when they encounter a FileName that contains
/// reparse points anywhere but the final path component"), so WinFsp resolves
/// the link and the access is classified by where it leads.  This runs on
/// every passthrough lookup, so it is built to be cheap in the common case:
/// one `canonicalize` of the parent — a single open and name query
/// regardless of depth — which, when it reproduces the lexical spelling,
/// proves no component is a link.  Only a mismatch (a link, but also a case
/// difference beyond ASCII, an 8.3 spelling, or a parent that does not exist
/// on the host) pays for the walk, one attribute query per component, which
/// stops at the first component that does not exist: nothing below a missing
/// component can be a link.
pub(crate) fn path_crosses_host_link(drive_root: &Path, rel: &Path) -> bool {
    let names: Vec<&OsStr> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect();
    let Some((_, intermediate)) = names.split_last() else {
        return false;
    };
    if intermediate.is_empty() {
        return false;
    }
    let mut parent = drive_root.to_path_buf();
    parent.extend(intermediate);
    if let Ok(canonical) = std::fs::canonicalize(&parent) {
        if same_spelling(&strip_verbatim(&canonical), &parent) {
            return false;
        }
    }
    let mut walked = drive_root.to_path_buf();
    for name in intermediate {
        walked.push(name);
        match std::fs::symlink_metadata(&walked) {
            Ok(meta) => {
                if host_link_tag(&meta, &walked).is_some() {
                    return true;
                }
            }
            Err(_) => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentharborfs_proto::messages::{IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK};
    use agentharborfs_proto::reparse::{reparse_data_buffer, reparse_substitute_name};

    /// `mklink /J` — a junction needs no privilege, unlike a symbolic link.
    fn mklink_junction(link: &Path, target: &Path) -> bool {
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn nt_target(path: &Path) -> String {
        format!(r"\??\{}", path.display())
    }

    #[test]
    fn a_host_junction_is_reported_with_its_tag_and_reparse_data() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target");
        std::fs::create_dir(&target).expect("target");
        let link = dir.path().join("junc");
        if !mklink_junction(&link, &target) {
            return; // no junctions on this volume (FAT): nothing to test
        }
        let meta = std::fs::symlink_metadata(&link).expect("lstat");
        assert_eq!(
            host_link_tag(&meta, &link),
            Some(IO_REPARSE_TAG_MOUNT_POINT)
        );
        let data = host_link_reparse_data(&link).expect("get").expect("a link");
        assert_eq!(
            reparse_substitute_name(&data),
            Some(nt_target(&target)),
            "the junction's SubstituteName is read back unchanged"
        );
        // A plain directory is no link, and costs no reparse query.
        let plain = std::fs::symlink_metadata(&target).expect("lstat");
        assert_eq!(host_link_tag(&plain, &target), None);
        assert_eq!(host_link_reparse_data(&target).expect("get"), None);
    }

    #[test]
    fn reparse_data_set_on_a_host_directory_makes_it_a_junction_and_deleting_it_reverts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target");
        std::fs::create_dir(&target).expect("target");
        std::fs::write(target.join("f.txt"), "F").expect("seed");
        let link = dir.path().join("made");
        std::fs::create_dir(&link).expect("empty dir");
        let data = reparse_data_buffer(
            agentharborfs_proto::messages::LINK_KIND_JUNCTION,
            &nt_target(&target),
        )
        .expect("buffer");
        if let Err(e) = host_set_reparse(&link, &data) {
            // A volume without reparse points (FAT) answers this; NTFS does not.
            assert_eq!(e.raw_os_error(), Some(1), "unexpected failure: {e}");
            return;
        }
        assert_eq!(
            std::fs::read_to_string(link.join("f.txt")).expect("read through"),
            "F"
        );
        // NTFS's own rule, passed through: the tag must match.
        let mut wrong = IO_REPARSE_TAG_SYMLINK.to_le_bytes().to_vec();
        wrong.extend_from_slice(&[0, 0, 0, 0]);
        let err = host_delete_reparse(&link, &wrong).expect_err("tag mismatch");
        assert_eq!(err.raw_os_error(), Some(4394), "ERROR_REPARSE_TAG_MISMATCH");
        let mut header = IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes().to_vec();
        header.extend_from_slice(&[0, 0, 0, 0]);
        host_delete_reparse(&link, &header).expect("delete");
        let meta = std::fs::symlink_metadata(&link).expect("lstat");
        assert!(meta.is_dir(), "an empty directory stays behind");
        assert_eq!(host_link_tag(&meta, &link), None);
    }

    #[test]
    fn a_path_through_a_host_junction_crosses_a_link_and_one_ending_at_it_does_not() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("real").join("sub")).expect("dirs");
        if !mklink_junction(&root.join("junc"), &root.join("real")) {
            return;
        }
        let rel = |s: &str| PathBuf::from(s);
        assert!(path_crosses_host_link(root, &rel(r"junc\sub\x.txt")));
        assert!(path_crosses_host_link(root, &rel(r"junc\x.txt")));
        // The link as the final component is the link itself, not a crossing.
        assert!(!path_crosses_host_link(root, &rel("junc")));
        assert!(!path_crosses_host_link(root, &rel(r"real\sub\x.txt")));
        // Different ASCII case is the same spelling on NTFS.
        assert!(!path_crosses_host_link(root, &rel(r"REAL\SUB\x.txt")));
        // A missing parent cannot hide a link.
        assert!(!path_crosses_host_link(root, &rel(r"missing\deeper\x.txt")));
    }
}
