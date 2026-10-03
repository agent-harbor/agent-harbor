// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows reparse-point buffers for the links AgentHarborFS stores.
//!
//! Two parties speak for a link node of the branch (`FsCore`'s
//! `NodeKind::Symlink`, Windows-Sandbox-Transparency M2): the interpose shim
//! answers `FSCTL_GET_REPARSE_POINT` / `FSCTL_SET_REPARSE_POINT` /
//! `FSCTL_DELETE_REPARSE_POINT` for the workspace paths it routes to the
//! daemon, and the WinFsp adapter (`agentharborfs-winfsp-host`) answers
//! WinFsp's `GetReparsePoint` / `SetReparsePoint` / `DeleteReparsePoint`
//! callbacks for the paths its volume serves (M4).  Both must produce and
//! accept exactly what NTFS does, so the buffer layouts and the request
//! checks live here, once, and are pure (unit-tested without a file system).
//!
//! Layouts: MS-FSCC 2.1.2.4 (symbolic link) and 2.1.2.5 (mount point),
//! <https://learn.microsoft.com/openspecs/windows_protocols/ms-fscc/b41f1cbf-10df-4a47-98d4-1c52a833d913>;
//! the request rules: <https://learn.microsoft.com/windows-hardware/drivers/ifs/fsctl-set-reparse-point>
//! and <https://learn.microsoft.com/windows-hardware/drivers/ifs/fsctl-delete-reparse-point>.

use crate::messages::{
    IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK, LINK_KIND_DIRECTORY_SYMLINK,
    LINK_KIND_JUNCTION, LINK_KIND_SYMLINK,
};

/// `SYMLINK_FLAG_RELATIVE` in a symbolic-link reparse buffer's `Flags`.
pub const SYMLINK_FLAG_RELATIVE: u32 = 0x1;
/// Bit 29 of a reparse tag: the reparse point names another object (a
/// "name surrogate") — the kernel follows it.  Microsoft's documented tag
/// layout: <https://learn.microsoft.com/windows/win32/fileio/reparse-point-tags>.
pub const REPARSE_TAG_NAME_SURROGATE_BIT: u32 = 0x2000_0000;
/// Bit 31 of a reparse tag: a Microsoft tag (no GUID in its buffers).
const REPARSE_TAG_MICROSOFT_BIT: u32 = 0x8000_0000;

/// `REPARSE_DATA_BUFFER_HEADER_SIZE`: tag, data length, reserved.
pub const REPARSE_DATA_BUFFER_HEADER_SIZE: usize = 8;
/// `REPARSE_GUID_DATA_BUFFER_HEADER_SIZE`: the header plus the 16-byte GUID
/// a non-Microsoft tag carries.
const REPARSE_GUID_DATA_BUFFER_HEADER_SIZE: usize = 24;

/// `STATUS_IO_REPARSE_TAG_INVALID`: the caller named a reserved tag.
pub const STATUS_IO_REPARSE_TAG_INVALID: i32 = 0xC000_0276_u32 as i32;
/// `STATUS_IO_REPARSE_TAG_MISMATCH`: the tag is not the link's own.
pub const STATUS_IO_REPARSE_TAG_MISMATCH: i32 = 0xC000_0277_u32 as i32;
/// `STATUS_IO_REPARSE_DATA_INVALID`: a malformed request buffer.
pub const STATUS_IO_REPARSE_DATA_INVALID: i32 = 0xC000_0278_u32 as i32;
/// `STATUS_NOT_A_REPARSE_POINT`: the object carries no reparse data.
pub const STATUS_NOT_A_REPARSE_POINT: i32 = 0xC000_0275_u32 as i32;

/// Is `target` (as given to `CreateSymbolicLinkW`) relative?  Anything that
/// names a drive, a UNC share, a `\\?\` / `\??\` object or the root of the
/// current drive is not.
pub fn is_relative_target(target: &str) -> bool {
    let b = target.as_bytes();
    let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    !(drive || target.starts_with('\\') || target.starts_with('/'))
}

/// The SubstituteName NTFS stores for a `CreateSymbolicLinkW` target: a
/// relative target as given (with `/` turned into `\`); an absolute one as
/// the NT path `CreateSymbolicLinkW` converts it to — `C:\dir` →
/// `\??\C:\dir`, `\\srv\share` → `\??\UNC\srv\share`, `\\?\…` → `\??\…`.
pub fn symlink_substitute_name(target: &str) -> String {
    let target = target.replace('/', "\\");
    if target.starts_with(r"\??\") {
        return target;
    }
    if let Some(rest) = target.strip_prefix(r"\\?\") {
        return format!(r"\??\{rest}");
    }
    if let Some(rest) = target.strip_prefix(r"\\") {
        return format!(r"\??\UNC\{rest}");
    }
    let b = target.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return format!(r"\??\{target}");
    }
    target
}

/// The PrintName shown for a stored SubstituteName: the Win32 spelling of an
/// NT path (`\??\C:\dir` → `C:\dir`, `\??\UNC\srv\share` → `\\srv\share`),
/// a relative target as is.
pub fn print_name_for(substitute: &str) -> String {
    match substitute.strip_prefix(r"\??\") {
        Some(rest) => match rest.get(..4) {
            Some(unc) if unc.eq_ignore_ascii_case(r"UNC\") => format!(r"\\{}", &rest[4..]),
            _ => rest.to_string(),
        },
        None => substitute.to_string(),
    }
}

fn utf16le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
}

/// The `REPARSE_DATA_BUFFER` `FSCTL_GET_REPARSE_POINT` returns for a link of
/// wire kind `kind` (`LINK_KIND_*`) whose stored target (SubstituteName) is
/// `target`.
///
/// A symbolic link (MS-FSCC 2.1.2.4) carries `Flags` and stores PrintName
/// then SubstituteName, unterminated, as `CreateSymbolicLinkW` does; a mount
/// point (2.1.2.5) stores SubstituteName then PrintName, each followed by a
/// NUL, as `mklink /J` does.  `None` for a kind that is no link, or a target
/// too long for the 16-bit length fields.
pub fn reparse_data_buffer(kind: u8, target: &str) -> Option<Vec<u8>> {
    let substitute = utf16le(target);
    let print = utf16le(&print_name_for(target));
    let u16_of = |n: usize| u16::try_from(n).ok();
    let mut out = Vec::new();
    match kind {
        LINK_KIND_SYMLINK | LINK_KIND_DIRECTORY_SYMLINK => {
            let path_len = print.len() + substitute.len();
            let data_len = u16_of(12 + path_len)?;
            out.extend_from_slice(&IO_REPARSE_TAG_SYMLINK.to_le_bytes());
            out.extend_from_slice(&data_len.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // Reserved
            out.extend_from_slice(&u16_of(print.len())?.to_le_bytes()); // SubstituteNameOffset
            out.extend_from_slice(&u16_of(substitute.len())?.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // PrintNameOffset
            out.extend_from_slice(&u16_of(print.len())?.to_le_bytes());
            let flags = if is_relative_target(target) {
                SYMLINK_FLAG_RELATIVE
            } else {
                0
            };
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&print);
            out.extend_from_slice(&substitute);
        }
        LINK_KIND_JUNCTION => {
            let path_len = substitute.len() + 2 + print.len() + 2;
            let data_len = u16_of(8 + path_len)?;
            out.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
            out.extend_from_slice(&data_len.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // Reserved
            out.extend_from_slice(&0u16.to_le_bytes()); // SubstituteNameOffset
            out.extend_from_slice(&u16_of(substitute.len())?.to_le_bytes());
            out.extend_from_slice(&u16_of(substitute.len() + 2)?.to_le_bytes()); // PrintNameOffset
            out.extend_from_slice(&u16_of(print.len())?.to_le_bytes());
            out.extend_from_slice(&substitute);
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&print);
            out.extend_from_slice(&[0, 0]);
        }
        _ => return None,
    }
    Some(out)
}

/// The reparse tag at the head of a `REPARSE_DATA_BUFFER`.
pub fn reparse_tag_of(buf: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(buf.get(..4)?.try_into().ok()?))
}

/// Extract the SubstituteName (the reparse target, an NT `\??\…` path or a
/// relative one) from a `REPARSE_DATA_BUFFER` as passed to
/// `FSCTL_SET_REPARSE_POINT`, for the two name-surrogate tags a link node can
/// hold — mount point (junction) and symbolic link.  Returns `None` for any
/// other tag or a buffer too short to be well-formed.
pub fn reparse_substitute_name(buf: &[u8]) -> Option<String> {
    if buf.len() < REPARSE_DATA_BUFFER_HEADER_SIZE {
        return None;
    }
    let tag = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    // Offset of the variable-length `PathBuffer` within the reparse buffer:
    // both layouts share SubstituteNameOffset/Length + PrintNameOffset/Length
    // (8 bytes) after the 8-byte header; the symlink layout has an extra
    // 4-byte `Flags` field before `PathBuffer`.
    let path_buffer_offset = match tag {
        IO_REPARSE_TAG_MOUNT_POINT => 16usize,
        IO_REPARSE_TAG_SYMLINK => 20usize,
        _ => return None,
    };
    if buf.len() < path_buffer_offset {
        return None;
    }
    let subst_off = u16::from_le_bytes([buf[8], buf[9]]) as usize;
    let subst_len = u16::from_le_bytes([buf[10], buf[11]]) as usize;
    let start = path_buffer_offset.checked_add(subst_off)?;
    let end = start.checked_add(subst_len)?;
    if subst_len == 0 || !subst_len.is_multiple_of(2) || end > buf.len() {
        return None;
    }
    let units: Vec<u16> = buf[start..end]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

/// What a `FSCTL_SET_REPARSE_POINT` with `tag` on an object AgentHarborFS
/// stores in the branch becomes.
#[derive(Debug, PartialEq, Eq)]
pub enum SetReparseRoute {
    /// A link node of this wire kind in the branch (a symbolic link set on a
    /// directory becomes a directory symbolic link).
    LinkNode(u8),
    /// Refused: a name surrogate the branch cannot store, which the kernel
    /// would follow if it were set on a backing object.
    Refuse,
    /// A tag that names no other object, so it cannot redirect an open
    /// anywhere: the shim passes it to the file system.
    PassThrough,
}

/// Route a `FSCTL_SET_REPARSE_POINT` by its tag.
pub fn route_set_reparse(tag: u32) -> SetReparseRoute {
    match tag {
        IO_REPARSE_TAG_MOUNT_POINT => SetReparseRoute::LinkNode(LINK_KIND_JUNCTION),
        IO_REPARSE_TAG_SYMLINK => SetReparseRoute::LinkNode(LINK_KIND_SYMLINK),
        t if t & REPARSE_TAG_NAME_SURROGATE_BIT != 0 => SetReparseRoute::Refuse,
        _ => SetReparseRoute::PassThrough,
    }
}

/// Check a `FSCTL_DELETE_REPARSE_POINT` request against the link it is
/// issued on (`link_tag`, the tag the link reports), as NTFS does: the input
/// is exactly a `REPARSE_DATA_BUFFER` header (a `REPARSE_GUID_DATA_BUFFER`
/// header for a non-Microsoft tag) whose `ReparseDataLength` is zero and
/// whose tag is the link's own.  `Err` carries the NTSTATUS the file system
/// returns for the first rule broken.
pub fn check_delete_reparse(buf: &[u8], link_tag: u32) -> Result<(), i32> {
    if buf.len() < REPARSE_DATA_BUFFER_HEADER_SIZE {
        return Err(STATUS_IO_REPARSE_DATA_INVALID);
    }
    let Some(tag) = reparse_tag_of(buf) else {
        return Err(STATUS_IO_REPARSE_DATA_INVALID);
    };
    // IO_REPARSE_TAG_RESERVED_ZERO / _ONE name no reparse point.
    if tag <= 1 {
        return Err(STATUS_IO_REPARSE_TAG_INVALID);
    }
    let data_length = buf
        .get(4..6)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or(STATUS_IO_REPARSE_DATA_INVALID)?;
    let header_size = if tag & REPARSE_TAG_MICROSOFT_BIT != 0 {
        REPARSE_DATA_BUFFER_HEADER_SIZE
    } else {
        REPARSE_GUID_DATA_BUFFER_HEADER_SIZE
    };
    if data_length != 0 || buf.len() != header_size {
        return Err(STATUS_IO_REPARSE_DATA_INVALID);
    }
    if tag != link_tag {
        return Err(STATUS_IO_REPARSE_TAG_MISMATCH);
    }
    Ok(())
}

/// Is `tag` one of the two link tags (symbolic link, mount point) a link
/// node can hold and that the kernel's I/O manager follows by itself?
/// Every other tag — cloud files, WOF compression, dedup, app-exec links —
/// needs a file-system filter to interpret it.
pub fn is_link_tag(tag: u32) -> bool {
    tag == IO_REPARSE_TAG_SYMLINK || tag == IO_REPARSE_TAG_MOUNT_POINT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_buffer_round_trips_its_target_for_every_kind() {
        for (kind, tag) in [
            (LINK_KIND_SYMLINK, IO_REPARSE_TAG_SYMLINK),
            (LINK_KIND_DIRECTORY_SYMLINK, IO_REPARSE_TAG_SYMLINK),
            (LINK_KIND_JUNCTION, IO_REPARSE_TAG_MOUNT_POINT),
        ] {
            let buf = reparse_data_buffer(kind, r"\??\C:\ws\tdir").expect("buffer");
            assert_eq!(reparse_tag_of(&buf), Some(tag));
            assert_eq!(
                u16::from_le_bytes([buf[4], buf[5]]) as usize,
                buf.len() - REPARSE_DATA_BUFFER_HEADER_SIZE,
                "ReparseDataLength counts everything after the header"
            );
            assert_eq!(
                reparse_substitute_name(&buf).as_deref(),
                Some(r"\??\C:\ws\tdir")
            );
        }
    }

    #[test]
    fn a_relative_symlink_carries_the_relative_flag_and_an_absolute_one_does_not() {
        let flags = |buf: &[u8]| u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
        let relative = reparse_data_buffer(LINK_KIND_DIRECTORY_SYMLINK, "ctarget").unwrap();
        assert_eq!(flags(&relative), SYMLINK_FLAG_RELATIVE);
        let absolute = reparse_data_buffer(LINK_KIND_SYMLINK, r"\??\C:\x").unwrap();
        assert_eq!(flags(&absolute), 0);
    }

    #[test]
    fn set_requests_route_links_to_nodes_and_refuse_other_name_surrogates() {
        assert_eq!(
            route_set_reparse(IO_REPARSE_TAG_MOUNT_POINT),
            SetReparseRoute::LinkNode(LINK_KIND_JUNCTION)
        );
        assert_eq!(
            route_set_reparse(IO_REPARSE_TAG_SYMLINK),
            SetReparseRoute::LinkNode(LINK_KIND_SYMLINK)
        );
        // IO_REPARSE_TAG_WCI_LINK_1 (0xA0001027): a name surrogate.
        assert_eq!(route_set_reparse(0xA000_1027), SetReparseRoute::Refuse);
        // IO_REPARSE_TAG_WOF (0x80000017): names nothing.
        assert_eq!(route_set_reparse(0x8000_0017), SetReparseRoute::PassThrough);
    }

    #[test]
    fn delete_requests_are_checked_as_ntfs_checks_them() {
        let header = |tag: u32, len: u16| {
            let mut b = tag.to_le_bytes().to_vec();
            b.extend_from_slice(&len.to_le_bytes());
            b.extend_from_slice(&[0, 0]);
            b
        };
        let junction = IO_REPARSE_TAG_MOUNT_POINT;
        assert_eq!(check_delete_reparse(&header(junction, 0), junction), Ok(()));
        assert_eq!(
            check_delete_reparse(&header(IO_REPARSE_TAG_SYMLINK, 0), junction),
            Err(STATUS_IO_REPARSE_TAG_MISMATCH)
        );
        assert_eq!(
            check_delete_reparse(&header(junction, 4), junction),
            Err(STATUS_IO_REPARSE_DATA_INVALID)
        );
        assert_eq!(
            check_delete_reparse(&header(1, 0), junction),
            Err(STATUS_IO_REPARSE_TAG_INVALID)
        );
        assert_eq!(
            check_delete_reparse(&[0u8; 4], junction),
            Err(STATUS_IO_REPARSE_DATA_INVALID)
        );
    }

    #[test]
    fn only_symlinks_and_mount_points_are_link_tags() {
        assert!(is_link_tag(IO_REPARSE_TAG_SYMLINK));
        assert!(is_link_tag(IO_REPARSE_TAG_MOUNT_POINT));
        assert!(!is_link_tag(0x8000_0017)); // WOF
        assert!(!is_link_tag(0x9000_601A)); // cloud files
        assert!(!is_link_tag(0x8000_001B)); // app-exec link
    }

    #[test]
    fn substitute_and_print_names_follow_create_symbolic_link() {
        assert_eq!(symlink_substitute_name(r"C:\d"), r"\??\C:\d");
        assert_eq!(symlink_substitute_name(r"\\s\sh"), r"\??\UNC\s\sh");
        assert_eq!(symlink_substitute_name("a/b"), r"a\b");
        assert_eq!(print_name_for(r"\??\UNC\s\sh"), r"\\s\sh");
        assert_eq!(print_name_for(r"\??\C:\d"), r"C:\d");
        assert!(is_relative_target("ctarget"));
        assert!(!is_relative_target(r"C:\x"));
    }
}
