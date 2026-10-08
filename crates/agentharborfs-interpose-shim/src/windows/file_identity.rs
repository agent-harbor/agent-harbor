// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A workspace object reports the identity the overlay gives it, not its
//! backstore copy's (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.8
//! "File identity").
//!
//! A handle the daemon forwards is a real handle on the object's copy in the
//! session's backstore, so every identity class the kernel answers on it
//! names that copy: a file that did not exist until the open copied the
//! workspace file up. The overlay's identity of the object
//! (`agentharborfs_core::FsCore::object_identity_in_branch`) is the host
//! object's file index for an object the branch has not made a new file of —
//! an unmodified workspace file, and one copied up (which keeps it) — and the
//! node's own index (bit 47 set) for one created in the branch or copied from
//! a hard-linked host object. The daemon reports it with the open
//! (`FdOpenWindowsResponse::file_index`) and with every entry of a workspace
//! listing (`DirEntry::file_index`), and this module puts it into each reply
//! that carries a file identity, so a listing entry, an open handle and the
//! object reached through another name all report one identity.
//!
//! A 128-bit identity (`FILE_ID_128`) is reported in the form NTFS gives its
//! 64-bit index — zero-extended — so a program comparing
//! `GetFileInformationByHandleEx(FileIdInfo)` with a
//! `FileIdExtdDirectoryInformation` listing, or with the 64-bit index, sees
//! one object. (ReFS's own 128-bit identifiers are not reproduced: the
//! overlay keeps the host's 64-bit index only.)
//!
//! Layouts: `FILE_*_INFORMATION` in `ntifs.h`
//! (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/>),
//! `BY_HANDLE_FILE_INFORMATION` and `FILE_ID_INFO` in `fileapi.h` / `winbase.h`
//! (<https://learn.microsoft.com/windows/win32/api/fileapi/ns-fileapi-by_handle_file_information>,
//! <https://learn.microsoft.com/windows/win32/api/winbase/ns-winbase-file_id_info>).

/// Where a reply carries a file identity: the byte offset of a 64-bit file
/// index and/or of a 128-bit `FILE_ID_128`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IdentityFields {
    index_at: Option<usize>,
    id128_at: Option<usize>,
}

const fn index_at(at: usize) -> IdentityFields {
    IdentityFields {
        index_at: Some(at),
        id128_at: None,
    }
}

/// `NtQueryInformationFile` classes (`FILE_INFORMATION_CLASS`) whose reply
/// carries the file's identity.
fn query_information_fields(class: u32) -> Option<IdentityFields> {
    Some(match class {
        // FILE_INTERNAL_INFORMATION { IndexNumber }
        6 => index_at(0),
        // FILE_ALL_INFORMATION: Basic (40 bytes) + Standard (24) precede
        // InternalInformation.
        18 => index_at(64),
        // FILE_ID_INFORMATION { ULONGLONG VolumeSerialNumber; FILE_ID_128 FileId }
        59 => IdentityFields {
            index_at: None,
            id128_at: Some(8),
        },
        // FILE_STAT_INFORMATION / FILE_STAT_LX_INFORMATION { LARGE_INTEGER FileId; … }
        68 | 70 => index_at(0),
        // FILE_STAT_BASIC_INFORMATION { LARGE_INTEGER FileId; …;
        // FILE_ID_128 FileId128 } — the same identity in both widths
        // (Windows 11 24H2; `winnt.h`).
        77 => IdentityFields {
            index_at: Some(0),
            id128_at: Some(88),
        },
        _ => return None,
    })
}

/// `GetFileInformationByHandleEx` classes (`FILE_INFO_BY_HANDLE_CLASS`)
/// whose reply carries the file's identity: `FileIdInfo` (18), a `FILE_ID_INFO`.
fn file_information_ex_fields(class: u32) -> Option<IdentityFields> {
    match class {
        18 => Some(IdentityFields {
            index_at: None,
            id128_at: Some(8),
        }),
        _ => None,
    }
}

/// Whether an `NtQueryInformationFile` reply of `class` carries a file
/// identity — the classes a HANDLE another process passed to this one must
/// be resolved for before the reply is patched (`super::passed_handles`).
pub(crate) fn query_information_carries_identity(class: u32) -> bool {
    query_information_fields(class).is_some()
}

/// [`query_information_carries_identity`] for `GetFileInformationByHandleEx`.
pub(crate) fn file_information_ex_carries_identity(class: u32) -> bool {
    file_information_ex_fields(class).is_some()
}

/// The 16 bytes of the `FILE_ID_128` that names the object whose 64-bit file
/// index is `index`: the index, little-endian, zero-extended (NTFS's form).
pub(crate) fn file_id_128(index: u64) -> [u8; 16] {
    let mut id = [0u8; 16];
    id[..8].copy_from_slice(&index.to_le_bytes());
    id
}

fn patch(reply: &mut [u8], fields: IdentityFields, index: u64) {
    if let Some(at) = fields.index_at {
        if let Some(field) = reply.get_mut(at..at + 8) {
            field.copy_from_slice(&index.to_le_bytes());
        }
    }
    if let Some(at) = fields.id128_at {
        if let Some(field) = reply.get_mut(at..at + 16) {
            field.copy_from_slice(&file_id_128(index));
        }
    }
}

/// Make a successful `NtQueryInformationFile` reply of `class` report the
/// object whose file index is `index`. `reply` is the part of the caller's
/// buffer the call filled; a field that does not fit in it is left alone (the
/// kernel answered `STATUS_BUFFER_OVERFLOW` with a partial reply). Other
/// classes are left alone.
pub(crate) fn patch_query_information_reply(class: u32, reply: &mut [u8], index: u64) {
    if let Some(fields) = query_information_fields(class) {
        patch(reply, fields, index);
    }
}

/// [`patch_query_information_reply`] for `GetFileInformationByHandleEx`.
pub(crate) fn patch_file_information_ex_reply(class: u32, reply: &mut [u8], index: u64) {
    if let Some(fields) = file_information_ex_fields(class) {
        patch(reply, fields, index);
    }
}

/// [`patch_query_information_reply`] for `GetFileInformationByHandle`:
/// `BY_HANDLE_FILE_INFORMATION.nFileIndexHigh` (offset 44) and
/// `nFileIndexLow` (48).
pub(crate) fn patch_by_handle_file_information(reply: &mut [u8], index: u64) {
    let high = ((index >> 32) as u32).to_le_bytes();
    let low = (index as u32).to_le_bytes();
    if let Some(field) = reply.get_mut(44..48) {
        field.copy_from_slice(&high);
    }
    if let Some(field) = reply.get_mut(48..52) {
        field.copy_from_slice(&low);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: u64 = 0x6000_0000_565b_b6f1;

    fn u64_at(buf: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(buf[at..at + 8].try_into().unwrap())
    }

    #[test]
    fn every_identity_class_reports_the_index_where_its_layout_has_it() {
        // (class, reply size, offset of the 64-bit index or of the FILE_ID_128)
        for (class, size, at, is_128) in [
            (6u32, 8usize, 0usize, false), // FileInternalInformation
            (18, 104, 64, false),          // FileAllInformation (fixed part)
            (59, 24, 8, true),             // FileIdInformation
            (68, 72, 0, false),            // FileStatInformation
            (70, 80, 0, false),            // FileStatLxInformation
            (77, 104, 0, false),           // FileStatBasicInformation: FileId
            (77, 104, 88, true),           // … and FileId128
        ] {
            let mut reply = vec![0xAAu8; size];
            patch_query_information_reply(class, &mut reply, INDEX);
            assert_eq!(u64_at(&reply, at), INDEX, "class {class}");
            if is_128 {
                assert_eq!(u64_at(&reply, at + 8), 0, "class {class}: zero-extended");
                if class == 59 {
                    assert_eq!(u64_at(&reply, 0), 0xAAAA_AAAA_AAAA_AAAA, "serial untouched");
                }
            }
            // Nothing outside the identity changes.
            let width = if is_128 { 16 } else { 8 };
            let other_field = |i: usize| class == 77 && (i < 8 || (88..104).contains(&i));
            for (i, b) in reply.iter().enumerate() {
                if (i < at || i >= at + width) && !other_field(i) {
                    assert_eq!(*b, 0xAA, "class {class}: byte {i} changed");
                }
            }
        }
    }

    #[test]
    fn a_class_without_an_identity_and_a_short_reply_are_left_alone() {
        let mut reply = vec![0xAAu8; 64];
        patch_query_information_reply(4, &mut reply, INDEX); // FileBasicInformation
        patch_query_information_reply(5, &mut reply, INDEX); // FileStandardInformation
        patch_file_information_ex_reply(0, &mut reply, INDEX); // FileBasicInfo
        assert!(reply.iter().all(|b| *b == 0xAA));
        // FileAllInformation cut short before InternalInformation.
        let mut short = vec![0xAAu8; 64];
        patch_query_information_reply(18, &mut short, INDEX);
        assert!(short.iter().all(|b| *b == 0xAA));
    }

    #[test]
    fn file_id_info_and_by_handle_information_report_the_index() {
        let mut info = vec![0xAAu8; 24];
        patch_file_information_ex_reply(18, &mut info, INDEX);
        assert_eq!(u64_at(&info, 0), 0xAAAA_AAAA_AAAA_AAAA, "serial untouched");
        assert_eq!(&info[8..24], &file_id_128(INDEX));

        let mut by_handle = vec![0xAAu8; 52];
        patch_by_handle_file_information(&mut by_handle, INDEX);
        let high = u32::from_le_bytes(by_handle[44..48].try_into().unwrap());
        let low = u32::from_le_bytes(by_handle[48..52].try_into().unwrap());
        assert_eq!((u64::from(high) << 32) | u64::from(low), INDEX);
        assert!(by_handle[..44].iter().all(|b| *b == 0xAA));
    }

    #[test]
    fn the_128_bit_form_is_the_index_zero_extended() {
        let id = file_id_128(INDEX);
        assert_eq!(u64::from_le_bytes(id[..8].try_into().unwrap()), INDEX);
        assert_eq!(&id[8..], &[0u8; 8]);
    }

    #[test]
    fn only_the_identity_classes_resolve_a_passed_handle() {
        // Internal, All, Id, Stat, StatLx, StatBasic carry an identity.
        for class in [6u32, 18, 59, 68, 70, 77] {
            assert!(query_information_carries_identity(class), "class {class}");
        }
        // Basic, Standard, Name, NetworkOpen, AttributeTag do not.
        for class in [4u32, 5, 9, 34, 35] {
            assert!(!query_information_carries_identity(class), "class {class}");
        }
        // FileIdInfo does; FileBasicInfo and FileStandardInfo do not.
        assert!(file_information_ex_carries_identity(18));
        assert!(!file_information_ex_carries_identity(0));
        assert!(!file_information_ex_carries_identity(1));
    }
}
