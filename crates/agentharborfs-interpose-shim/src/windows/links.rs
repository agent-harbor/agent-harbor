// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Links created in the workspace: how the shim speaks for them.
//!
//! `Local-Sandboxing-on-Windows.md` § 1.2 virtualizes "create a symbolic
//! link, junction or mount point in the workspace" as "a link stored in the
//! branch", and requires the APIs that report on a link to "answer as they
//! would" outside the sandbox (Windows-Sandbox-Transparency M2).  The daemon
//! stores every such link as an `FsCore` link node — `Request::LinkCreate`,
//! sent for `CreateSymbolicLinkW` and for `FSCTL_SET_REPARSE_POINT` on a
//! workspace handle — and nothing is ever set as a reparse point in the
//! backstore.  A handle on a link itself (`FILE_FLAG_OPEN_REPARSE_POINT`)
//! names an empty placeholder there, which the kernel describes as a plain
//! file or directory, so the shim reports it as the link it stands for:
//!
//! * attribute queries add `FILE_ATTRIBUTE_REPARSE_POINT` (and the reparse
//!   tag where the reply has one) — [`link_file_attributes`],
//!   [`patch_query_information_reply`], [`patch_file_information_ex_reply`];
//! * `FSCTL_GET_REPARSE_POINT` is answered from the link node —
//!   [`reparse_data_buffer`].
//!
//! The buffer layouts are MS-FSCC 2.1.2.4 (symbolic link) and 2.1.2.5
//! (mount point),
//! <https://learn.microsoft.com/openspecs/windows_protocols/ms-fscc/b41f1cbf-10df-4a47-98d4-1c52a833d913>.
//! Everything here except [`query_link`] is pure, so it is unit-tested
//! without a daemon.

use agentharborfs_proto::messages::{
    LINK_KIND_DIRECTORY_SYMLINK, LINK_KIND_JUNCTION, Request, Response, StatData,
};
// The reparse-buffer layouts and request checks are shared with the WinFsp
// adapter, which answers the same requests for the links its volume serves
// (Windows-Sandbox-Transparency M4): one implementation, so the two cannot
// drift apart.
pub(crate) use agentharborfs_proto::reparse::{
    SetReparseRoute, check_delete_reparse, reparse_data_buffer, reparse_tag_of, route_set_reparse,
    symlink_substitute_name,
};
#[cfg(test)]
use agentharborfs_proto::{
    messages::{IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK, LINK_KIND_SYMLINK},
    reparse::{
        STATUS_IO_REPARSE_DATA_INVALID, STATUS_IO_REPARSE_TAG_INVALID,
        STATUS_IO_REPARSE_TAG_MISMATCH, SYMLINK_FLAG_RELATIVE, is_relative_target, print_name_for,
    },
};

pub(crate) const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
pub(crate) const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;
pub(crate) const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
pub(crate) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFLNK: u32 = 0o120000;

/// Is a link of wire kind `kind` a directory to the Win32 layer?
pub(crate) fn is_directory_kind(kind: u8) -> bool {
    kind == LINK_KIND_DIRECTORY_SYMLINK || kind == LINK_KIND_JUNCTION
}

/// The `FILE_ATTRIBUTE_*` set a link of wire kind `kind` reports, as NTFS
/// reports a fresh one: `0x410` for a directory link, `0x420` for a file
/// symbolic link.
pub(crate) fn link_file_attributes(kind: u8) -> u32 {
    FILE_ATTRIBUTE_REPARSE_POINT
        | if is_directory_kind(kind) {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_ARCHIVE
        }
}

/// The `FILE_ATTRIBUTE_*` set an object that is no link reports, from the
/// attributes the daemon gave for it (`LstatResponse::file_attributes`,
/// `DirEntry::attributes`): the object's own — a read-only, hidden, system,
/// not-content-indexed … file is that in the sandbox, as on the host
/// (`Local-Sandboxing-on-Windows.md` § 1.2) — with the kind bits the
/// daemon's answer decides: `FILE_ATTRIBUTE_DIRECTORY` exactly for a
/// directory, never `FILE_ATTRIBUTE_REPARSE_POINT` (a link is reported by
/// [`link_file_attributes`]). `reported == 0` — the daemon does not know
/// them — is a directory or a normal file, as before attributes were
/// reported. `FILE_ATTRIBUTE_NORMAL` is valid only alone.
pub(crate) fn object_attributes(is_dir: bool, reported: u32) -> u32 {
    let own = reported & !(FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT);
    if is_dir {
        return (own & !FILE_ATTRIBUTE_NORMAL) | FILE_ATTRIBUTE_DIRECTORY;
    }
    match own & !FILE_ATTRIBUTE_NORMAL {
        0 => FILE_ATTRIBUTE_NORMAL,
        set => set,
    }
}

/// How a directory listing describes an entry the daemon reported
/// (Windows-Sandbox-Transparency M3): `(FileAttributes, reparse tag)`.
///
/// A link (`link_kind`, a `LINK_KIND_*` wire code, non-zero) is listed as
/// NTFS lists it: [`link_file_attributes`] and its reparse tag, which
/// `FindFirstFileW` reports in `WIN32_FIND_DATAW::dwReserved0` and
/// `NtQueryDirectoryFile` in the `EaSize` member of every class that has one
/// — both hold the tag exactly when `FILE_ATTRIBUTE_REPARSE_POINT` is set
/// (<https://learn.microsoft.com/windows/win32/api/minwinbase/ns-minwinbase-win32_find_dataw>,
/// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_full_dir_information>).
/// Anything else is listed with its own attributes ([`object_attributes`]
/// of `attributes`, `DirEntry::attributes`) and no tag.
pub(crate) fn listing_attributes(is_dir: bool, link_kind: u8, attributes: u32) -> (u32, u32) {
    let tag = agentharborfs_proto::messages::reparse_tag_for_link_kind(link_kind);
    if tag != 0 {
        return (link_file_attributes(link_kind), tag);
    }
    (object_attributes(is_dir, attributes), 0)
}

/// Does a daemon `lstat` answer describe a link (`S_IFLNK`)?
pub(crate) fn stat_is_link(stat: &StatData) -> bool {
    stat.st_mode & S_IFMT == S_IFLNK
}

/// The `FILE_ATTRIBUTE_*` set for a daemon `lstat` answer about `abs_path`
/// (`stat`, with the object's attributes `reported`,
/// `LstatResponse::file_attributes`): a link is asked about once more
/// ([`query_link`]) for its kind; anything else reports its own attributes
/// ([`object_attributes`]).
pub(crate) fn file_attributes_for(stat: &StatData, abs_path: &str, reported: u32) -> u32 {
    if stat_is_link(stat) {
        return match query_link(abs_path) {
            LinkAnswer::Link { kind, .. } => link_file_attributes(kind),
            // The daemon said "link" a moment ago; report one even if the
            // follow-up failed.
            _ => FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_ARCHIVE,
        };
    }
    object_attributes(stat.st_mode & S_IFMT == S_IFDIR, reported)
}

/// `NtQueryInformationFile` information classes whose reply carries the
/// file attributes, and where: `(attributes offset, reparse-tag offset)`.
/// Layouts from `ntifs.h` / the `FILE_*_INFORMATION` reference
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/>).
fn query_information_attribute_offsets(class: u32) -> Option<(usize, Option<usize>)> {
    match class {
        4 => Some((32, None)),      // FileBasicInformation
        18 => Some((32, None)),     // FileAllInformation (BasicInformation first)
        34 => Some((48, None)),     // FileNetworkOpenInformation
        35 => Some((0, Some(4))),   // FileAttributeTagInformation
        68 => Some((56, Some(60))), // FileStatInformation
        70 => Some((56, Some(60))), // FileStatLxInformation
        77 => Some((56, Some(60))), // FileStatBasicInformation
        _ => None,
    }
}

/// Whether an `NtQueryInformationFile` reply of `class` carries the
/// attributes (and maybe the reparse tag) a handle on a link itself reports
/// as the link's ([`patch_query_information_reply`]).
pub(crate) fn query_information_carries_attributes(class: u32) -> bool {
    query_information_attribute_offsets(class).is_some()
}

/// [`query_information_carries_attributes`] for `GetFileInformationByHandleEx`.
pub(crate) fn file_information_ex_carries_attributes(class: u32) -> bool {
    file_information_ex_attribute_offsets(class).is_some()
}

/// `GetFileInformationByHandleEx` classes (`FILE_INFO_BY_HANDLE_CLASS`)
/// with attributes in the reply: `FileBasicInfo` (0) and
/// `FileAttributeTagInfo` (9).
fn file_information_ex_attribute_offsets(class: u32) -> Option<(usize, Option<usize>)> {
    match class {
        0 => Some((32, None)),
        9 => Some((0, Some(4))),
        _ => None,
    }
}

fn patch_attributes(reply: &mut [u8], offsets: (usize, Option<usize>), reparse_tag: u32) {
    let (attributes_at, tag_at) = offsets;
    if let Some(field) = reply.get_mut(attributes_at..attributes_at + 4) {
        let attributes = u32::from_le_bytes([field[0], field[1], field[2], field[3]])
            | FILE_ATTRIBUTE_REPARSE_POINT;
        field.copy_from_slice(&attributes.to_le_bytes());
    }
    if let Some(at) = tag_at {
        if let Some(field) = reply.get_mut(at..at + 4) {
            field.copy_from_slice(&reparse_tag.to_le_bytes());
        }
    }
}

/// Make a successful `NtQueryInformationFile` reply about a link's
/// placeholder describe the link: `FILE_ATTRIBUTE_REPARSE_POINT` and the
/// reparse tag.  Other classes are left alone.
pub(crate) fn patch_query_information_reply(class: u32, reply: &mut [u8], reparse_tag: u32) {
    if let Some(offsets) = query_information_attribute_offsets(class) {
        patch_attributes(reply, offsets, reparse_tag);
    }
}

/// [`patch_query_information_reply`] for `GetFileInformationByHandleEx`.
pub(crate) fn patch_file_information_ex_reply(class: u32, reply: &mut [u8], reparse_tag: u32) {
    if let Some(offsets) = file_information_ex_attribute_offsets(class) {
        patch_attributes(reply, offsets, reparse_tag);
    }
}

/// [`patch_query_information_reply`] for `GetFileInformationByHandle`
/// (`BY_HANDLE_FILE_INFORMATION.dwFileAttributes` leads the struct).
pub(crate) fn patch_by_handle_file_information(reply: &mut [u8]) {
    patch_attributes(reply, (0, None), 0);
}

/// The daemon's answer about one path.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LinkAnswer {
    /// A link: its stored target (SubstituteName) and wire kind.
    Link { target: String, kind: u8 },
    /// Exists, but is not a link (`EINVAL`).
    NotALink,
    /// Any other failure, as a POSIX errno.
    Error(u32),
    /// No daemon to ask.
    Unreachable,
}

/// Ask the daemon whether `abs_path` (not followed) is a link
/// (`Request::LinkQuery`).
pub(crate) fn query_link(abs_path: &str) -> LinkAnswer {
    const EINVAL: u32 = 22;
    if !super::ensure_connected() {
        return LinkAnswer::Unreachable;
    }
    let Some(conn) = super::connection() else {
        return LinkAnswer::Unreachable;
    };
    let reply = conn.lock().unwrap().send_request(Request::link_query(abs_path.to_string()));
    match reply {
        Ok(Response::LinkQuery(answer)) => LinkAnswer::Link {
            target: String::from_utf8_lossy(&answer.target).into_owned(),
            kind: answer.kind,
        },
        Ok(Response::Error(err)) if err.code == Some(EINVAL) => LinkAnswer::NotALink,
        Ok(Response::Error(err)) => LinkAnswer::Error(err.code.unwrap_or(5)),
        Ok(_) => LinkAnswer::Error(5),
        Err(_) => LinkAnswer::Unreachable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn substitute_of(buf: &[u8]) -> String {
        // Same parser the M1 probe and the shim's escape check use.
        crate::windows::reparse_substitute_name(buf).expect("well-formed buffer")
    }

    fn print_of(buf: &[u8], path_buffer_offset: usize) -> String {
        let off = u16::from_le_bytes([buf[12], buf[13]]) as usize;
        let len = u16::from_le_bytes([buf[14], buf[15]]) as usize;
        let units: Vec<u16> = buf[path_buffer_offset + off..path_buffer_offset + off + len]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    }

    #[test]
    fn symlink_buffer_round_trips_through_the_documented_layout() {
        let buf = reparse_data_buffer(LINK_KIND_DIRECTORY_SYMLINK, r"\??\C:\ws\tdir").unwrap();
        assert_eq!(reparse_tag_of(&buf), Some(IO_REPARSE_TAG_SYMLINK));
        let data_len = u16::from_le_bytes([buf[4], buf[5]]) as usize;
        assert_eq!(buf.len(), 8 + data_len, "ReparseDataLength covers the rest");
        assert_eq!(substitute_of(&buf), r"\??\C:\ws\tdir");
        assert_eq!(print_of(&buf, 20), r"C:\ws\tdir");
        let flags = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
        assert_eq!(flags, 0, "an absolute target is not SYMLINK_FLAG_RELATIVE");

        let rel = reparse_data_buffer(LINK_KIND_SYMLINK, "tdir").unwrap();
        assert_eq!(substitute_of(&rel), "tdir");
        let flags = u32::from_le_bytes([rel[16], rel[17], rel[18], rel[19]]);
        assert_eq!(flags, SYMLINK_FLAG_RELATIVE);
    }

    #[test]
    fn mount_point_buffer_matches_what_mklink_j_writes() {
        let buf = reparse_data_buffer(LINK_KIND_JUNCTION, r"\??\C:\out").unwrap();
        assert_eq!(reparse_tag_of(&buf), Some(IO_REPARSE_TAG_MOUNT_POINT));
        let data_len = u16::from_le_bytes([buf[4], buf[5]]) as usize;
        assert_eq!(buf.len(), 8 + data_len);
        assert_eq!(substitute_of(&buf), r"\??\C:\out");
        assert_eq!(print_of(&buf, 16), r"C:\out");
        // Both names NUL-terminated, as `mklink /J` writes them.
        let subst_len = u16::from_le_bytes([buf[10], buf[11]]) as usize;
        assert_eq!(&buf[16 + subst_len..16 + subst_len + 2], &[0, 0]);
        assert_eq!(&buf[buf.len() - 2..], &[0, 0]);
    }

    #[test]
    fn a_kind_that_is_no_link_builds_no_buffer() {
        assert!(reparse_data_buffer(0, "x").is_none());
        assert!(reparse_data_buffer(9, "x").is_none());
    }

    #[test]
    fn symlink_targets_are_stored_as_ntfs_stores_them() {
        assert_eq!(symlink_substitute_name("tdir"), "tdir");
        assert_eq!(symlink_substitute_name("../a/b"), r"..\a\b");
        assert_eq!(symlink_substitute_name(r"C:\ws\tdir"), r"\??\C:\ws\tdir");
        assert_eq!(
            symlink_substitute_name(r"\\srv\share\x"),
            r"\??\UNC\srv\share\x"
        );
        assert_eq!(symlink_substitute_name(r"\\?\C:\x"), r"\??\C:\x");
        assert_eq!(symlink_substitute_name(r"\??\C:\x"), r"\??\C:\x");
        assert_eq!(print_name_for(r"\??\UNC\srv\share\x"), r"\\srv\share\x");
        assert_eq!(print_name_for("tdir"), "tdir");
        assert!(is_relative_target(r"..\x"));
        assert!(!is_relative_target(r"\x"));
        assert!(!is_relative_target(r"C:\x"));
    }

    /// A handle on a link itself reports the link in every stat class —
    /// `FileStatBasicInformation` too, which a query by name of the link
    /// reports (`super::super::by_name`) — at the offsets the layouts share.
    #[test]
    fn every_stat_class_of_a_link_handle_reports_the_link() {
        for (class, size) in [(68u32, 72usize), (70, 96), (77, 104)] {
            let mut reply = vec![0u8; size];
            reply[56] = 0x10; // the placeholder: a plain directory
            patch_query_information_reply(class, &mut reply, IO_REPARSE_TAG_MOUNT_POINT);
            assert_eq!(
                u32::from_le_bytes(reply[56..60].try_into().unwrap()),
                0x410,
                "class {class}"
            );
            assert_eq!(
                u32::from_le_bytes(reply[60..64].try_into().unwrap()),
                IO_REPARSE_TAG_MOUNT_POINT,
                "class {class}"
            );
            assert!(reply[64..].iter().all(|b| *b == 0), "class {class}");
        }
    }

    #[test]
    fn links_report_the_attributes_ntfs_reports() {
        assert_eq!(link_file_attributes(LINK_KIND_DIRECTORY_SYMLINK), 0x410);
        assert_eq!(link_file_attributes(LINK_KIND_JUNCTION), 0x410);
        assert_eq!(link_file_attributes(LINK_KIND_SYMLINK), 0x420);
    }

    #[test]
    fn set_reparse_routes_links_to_the_branch_and_refuses_other_surrogates() {
        assert_eq!(
            route_set_reparse(IO_REPARSE_TAG_MOUNT_POINT),
            SetReparseRoute::LinkNode(LINK_KIND_JUNCTION)
        );
        assert_eq!(
            route_set_reparse(IO_REPARSE_TAG_SYMLINK),
            SetReparseRoute::LinkNode(LINK_KIND_SYMLINK)
        );
        // IO_REPARSE_TAG_LX_SYMLINK (0xA000001D) is a name surrogate the
        // branch does not store.
        assert_eq!(route_set_reparse(0xA000_001D), SetReparseRoute::Refuse);
        // IO_REPARSE_TAG_DEDUP (0x80000013) names no other object.
        assert_eq!(route_set_reparse(0x8000_0013), SetReparseRoute::PassThrough);
    }

    #[test]
    fn listings_report_links_as_ntfs_does() {
        assert_eq!(
            listing_attributes(false, LINK_KIND_JUNCTION, 0),
            (0x410, IO_REPARSE_TAG_MOUNT_POINT)
        );
        assert_eq!(
            listing_attributes(false, LINK_KIND_DIRECTORY_SYMLINK, 0),
            (0x410, IO_REPARSE_TAG_SYMLINK)
        );
        assert_eq!(
            listing_attributes(false, LINK_KIND_SYMLINK, 0),
            (0x420, IO_REPARSE_TAG_SYMLINK)
        );
        // A link is the link whatever attributes come with it.
        assert_eq!(
            listing_attributes(false, LINK_KIND_SYMLINK, 0x2),
            (0x420, IO_REPARSE_TAG_SYMLINK)
        );
        // Not a link, attributes unknown: as before, and no tag.
        assert_eq!(
            listing_attributes(true, 0, 0),
            (FILE_ATTRIBUTE_DIRECTORY, 0)
        );
        assert_eq!(listing_attributes(false, 0, 0), (FILE_ATTRIBUTE_NORMAL, 0));
        // Not a link: its own attributes.
        assert_eq!(listing_attributes(false, 0, 0x2021), (0x2021, 0));
        assert_eq!(listing_attributes(true, 0, 0x12), (0x12, 0));
    }

    /// An object reports its own attributes, the daemon's answer deciding
    /// only its kind (`Local-Sandboxing-on-Windows.md` § 1.2).
    #[test]
    fn an_object_reports_its_own_attributes_with_the_kind_the_daemon_decides() {
        // Read-only | archive, hidden | archive, not-content-indexed alone.
        for reported in [0x21, 0x22, 0x24, 0x2000, 0x120] {
            assert_eq!(object_attributes(false, reported), reported);
        }
        // `FILE_ATTRIBUTE_NORMAL` only alone; nothing is normal.
        assert_eq!(object_attributes(false, FILE_ATTRIBUTE_NORMAL), 0x80);
        assert_eq!(object_attributes(false, 0x20 | FILE_ATTRIBUTE_NORMAL), 0x20);
        assert_eq!(object_attributes(false, 0), FILE_ATTRIBUTE_NORMAL);
        // A directory is one, and a file is none, whatever came with them.
        assert_eq!(object_attributes(true, 0x2), 0x12);
        assert_eq!(object_attributes(true, 0), FILE_ATTRIBUTE_DIRECTORY);
        assert_eq!(object_attributes(true, FILE_ATTRIBUTE_NORMAL), 0x10);
        assert_eq!(object_attributes(false, 0x12), 0x2);
        // A reparse point is reported only for a link (`link_file_attributes`).
        assert_eq!(object_attributes(false, 0x420), 0x20);
    }

    fn delete_request(tag: u32, data_length: u16, total: usize) -> Vec<u8> {
        let mut buf = vec![0u8; total];
        buf[..4].copy_from_slice(&tag.to_le_bytes());
        buf[4..6].copy_from_slice(&data_length.to_le_bytes());
        buf
    }

    #[test]
    fn delete_reparse_requests_are_checked_as_ntfs_checks_them() {
        let junction = IO_REPARSE_TAG_MOUNT_POINT;
        assert_eq!(
            check_delete_reparse(&delete_request(junction, 0, 8), junction),
            Ok(())
        );
        assert_eq!(
            check_delete_reparse(&delete_request(IO_REPARSE_TAG_SYMLINK, 0, 8), junction),
            Err(STATUS_IO_REPARSE_TAG_MISMATCH)
        );
        assert_eq!(
            check_delete_reparse(&delete_request(junction, 4, 8), junction),
            Err(STATUS_IO_REPARSE_DATA_INVALID)
        );
        // A Microsoft tag takes exactly the 8-byte header.
        assert_eq!(
            check_delete_reparse(&delete_request(junction, 0, 12), junction),
            Err(STATUS_IO_REPARSE_DATA_INVALID)
        );
        assert_eq!(
            check_delete_reparse(&[0u8; 4], junction),
            Err(STATUS_IO_REPARSE_DATA_INVALID)
        );
        assert_eq!(
            check_delete_reparse(&delete_request(0, 0, 8), junction),
            Err(STATUS_IO_REPARSE_TAG_INVALID)
        );
        // A non-Microsoft tag carries a GUID: a 24-byte header.
        assert_eq!(
            check_delete_reparse(&delete_request(0x0000_1234, 0, 24), junction),
            Err(STATUS_IO_REPARSE_TAG_MISMATCH)
        );
    }

    #[test]
    fn handle_query_replies_gain_the_reparse_attribute_and_tag() {
        // FileAttributeTagInformation: attributes, then the tag.
        let mut reply = [0u8; 8];
        reply[..4].copy_from_slice(&0x10u32.to_le_bytes());
        patch_query_information_reply(35, &mut reply, IO_REPARSE_TAG_MOUNT_POINT);
        assert_eq!(u32::from_le_bytes(reply[..4].try_into().unwrap()), 0x410);
        assert_eq!(
            u32::from_le_bytes(reply[4..].try_into().unwrap()),
            IO_REPARSE_TAG_MOUNT_POINT
        );
        // FileBasicInformation: attributes after the four timestamps.
        let mut basic = [0u8; 40];
        basic[32..36].copy_from_slice(&0x20u32.to_le_bytes());
        patch_query_information_reply(4, &mut basic, IO_REPARSE_TAG_SYMLINK);
        assert_eq!(u32::from_le_bytes(basic[32..36].try_into().unwrap()), 0x420);
        // A class without attributes, or a short reply, is left alone.
        let mut other = [7u8; 8];
        patch_query_information_reply(5, &mut other, IO_REPARSE_TAG_SYMLINK);
        assert_eq!(other, [7u8; 8]);
        let mut short = [0u8; 20];
        patch_query_information_reply(4, &mut short, IO_REPARSE_TAG_SYMLINK);
        assert_eq!(short, [0u8; 20]);
        // GetFileInformationByHandleEx(FileAttributeTagInfo).
        let mut ex = [0u8; 8];
        patch_file_information_ex_reply(9, &mut ex, IO_REPARSE_TAG_SYMLINK);
        assert_eq!(u32::from_le_bytes(ex[..4].try_into().unwrap()), 0x400);
        assert_eq!(
            u32::from_le_bytes(ex[4..].try_into().unwrap()),
            IO_REPARSE_TAG_SYMLINK
        );
    }
}
