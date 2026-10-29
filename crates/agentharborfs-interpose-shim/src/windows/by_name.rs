// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A query of a workspace object **by name** reports what the same query
//! reports for it outside the sandbox (`specs/Sandboxing/Local-Sandboxing-on-Windows.md`
//! § 1.2, "A query by name").
//!
//! `NtQueryInformationByName`
//! (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntqueryinformationbyname>)
//! answers a metadata query of a path without the caller opening it. It is
//! the layer under `kernelbase!GetFileInformationByName` (Windows 11 24H2 /
//! Server 2025;
//! <https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-getfileinformationbyname>),
//! whose `FILE_INFO_BY_NAME_CLASS` values `FileStatByNameInfo`,
//! `FileStatLxByNameInfo`, `FileCaseSensitiveByNameInfo` and
//! `FileStatBasicByNameInfo` it maps to the `FILE_INFORMATION_CLASS` values
//! `FileStatInformation` (68), `FileStatLxInformation` (70),
//! `FileCaseSensitiveInformation` (71) and `FileStatBasicInformation` (77)
//! and passes on with nothing else done (disassembled on Windows 11 26200: it
//! builds the `OBJECT_ATTRIBUTES` of the converted name and makes one call).
//! CPython ≥ 3.12 tries it first in `os.stat` / `os.lstat`, so it is what
//! `pathlib`, `os.path.exists`, `shutil` and every Python build tool ask.
//! The shim hooks the ntdll entry point, so a program that calls it directly
//! is covered by the same hook, once.
//!
//! The daemon looks the name up as a path query does and asks the host the
//! same query of the host object that holds the object's metadata — the
//! lower layer's object for an object the session has not changed, which
//! is then the host's own answer, field for field; its copy in the
//! backstore for one it has, which is what an open of it is served on
//! (`Request::StatByName`). [`fill_reply`] puts into that reply what the
//! overlay decides: the object's identity (§ 5.8 "File identity"), its
//! attributes (those of a path query, `LstatResponse::file_attributes`) and,
//! for a link, the link's attributes and reparse tag; and reports a
//! directory as case-insensitive, as every lookup in the session is.
//!
//! The same answer serves a **handle** whose volume declines these classes
//! — one the AgentHarborFS volume serves for a carve-out's or another host
//! object on a redirected drive, whose WinFsp driver implements none of them
//! ([`handle_class_by_name`], `nt_hooks::answer_declined_class`; § 1.2
//! "The same classes on a handle"): on the host a handle's reply and the
//! query by name's are the same bytes.
//!
//! Layouts (`winnt.h`, SDK 10.0.26100): `FILE_STAT_INFORMATION`,
//! `FILE_STAT_LX_INFORMATION`, `FILE_CASE_SENSITIVE_INFORMATION`,
//! `FILE_STAT_BASIC_INFORMATION`.

use agentharborfs_proto::messages::StatData;

/// The `FILE_INFORMATION_CLASS` values of the stat classes.
pub(crate) use agentharborfs_proto::handle_query::{
    FILE_CASE_SENSITIVE_INFORMATION, FILE_STAT_BASIC_INFORMATION, FILE_STAT_INFORMATION,
    FILE_STAT_LX_INFORMATION,
};

/// The size of the reply of each class `NtQueryInformationByName` takes;
/// `None` for any other class, which the host refuses
/// `STATUS_INVALID_PARAMETER` (measured on Windows 11 26200 for
/// `FileBasicInformation`).
pub(crate) fn reply_size(class: u32) -> Option<usize> {
    match class {
        FILE_STAT_INFORMATION => Some(72),
        FILE_STAT_LX_INFORMATION => Some(96),
        FILE_CASE_SENSITIVE_INFORMATION => Some(4),
        FILE_STAT_BASIC_INFORMATION => Some(104),
        _ => None,
    }
}

/// `FILE_INFORMATION_CLASS::FileIdInformation`: `FILE_ID_INFORMATION
/// { ULONGLONG VolumeSerialNumber; FILE_ID_128 FileId; }`
/// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_id_information>).
pub(crate) const FILE_ID_INFORMATION: u32 = 59;
/// The size of a `FILE_ID_INFORMATION`.
const FILE_ID_INFORMATION_SIZE: usize = 24;

/// For a query of `class` on a handle whose volume declines it — a handle the
/// AgentHarborFS volume serves for a redirected drive: a carve-out's object, a
/// host object beside the workspace; the WinFsp driver implements none of
/// these classes — the class of the query **by name** of the handle's object
/// that holds its answer, and the size of the handle's reply. On the host the
/// two queries answer with the same bytes (measured on Windows 11 26200:
/// `EffectiveAccess` is the caller's access to the object, not the handle's
/// granted access), so a stat class is its own; `FileIdInformation` is the
/// volume serial number and `FileId128` that `FileStatBasicInformation`
/// carries. `None` for every other class.
pub(crate) fn handle_class_by_name(class: u32) -> Option<(u32, usize)> {
    match class {
        FILE_ID_INFORMATION => Some((FILE_STAT_BASIC_INFORMATION, FILE_ID_INFORMATION_SIZE)),
        _ => reply_size(class).map(|size| (class, size)),
    }
}

/// Fill `out` — the reply of the stat class `class`, exactly [`reply_size`]
/// bytes — from `host_reply`, the host's reply to the same query of the
/// object a handle is open on (the WinFsp adapter asks it of its own host
/// handle on that object, `agentharborfs_proto::handle_query`), as
/// [`fill_reply`] fills a query by name's from the host object behind the
/// name: every field the host's, the attributes and reparse tag what the
/// volume reports for the handle (`attributes`, `reparse_tag`), and no
/// directory case-sensitive. The identity is the host object's, which is a
/// passed-through object's own (§ 5.8 "File identity").
pub(crate) fn fill_handle_reply(
    class: u32,
    host_reply: &[u8],
    attributes: u32,
    reparse_tag: u32,
    out: &mut [u8],
) {
    let no_stat = StatData {
        st_dev: 0,
        st_ino: 0,
        st_mode: 0,
        st_nlink: 0,
        st_uid: 0,
        st_gid: 0,
        st_rdev: 0,
        st_size: 0,
        st_blksize: 0,
        st_blocks: 0,
        st_atime: 0,
        st_atime_nsec: 0,
        st_mtime: 0,
        st_mtime_nsec: 0,
        st_ctime: 0,
        st_ctime_nsec: 0,
    };
    fill_reply(
        class,
        &ByNameAnswer {
            stat: &no_stat,
            attributes,
            reparse_tag,
            file_index: 0,
            host_reply,
            host_reply_is_object: true,
        },
        out,
    );
}

/// The reply of a handle query of `class` from `by_name`, the reply of the
/// query by name [`handle_class_by_name`] names for it.
pub(crate) fn handle_reply_from_by_name(class: u32, by_name: &[u8]) -> Vec<u8> {
    match class {
        FILE_ID_INFORMATION => {
            let mut out = vec![0u8; FILE_ID_INFORMATION_SIZE];
            if let (Some(serial), Some(id)) = (
                by_name.get(VOLUME_SERIAL..VOLUME_SERIAL_END),
                by_name.get(FILE_ID_128..FILE_ID_128 + 16),
            ) {
                out[..8].copy_from_slice(serial);
                out[8..].copy_from_slice(id);
            }
            out
        }
        _ => by_name.to_vec(),
    }
}

// Offsets shared by the three stat layouts: they agree through
// `NumberOfLinks`.
const FILE_ID: usize = 0;
const CREATION_TIME: usize = 8;
const LAST_ACCESS_TIME: usize = 16;
const LAST_WRITE_TIME: usize = 24;
const CHANGE_TIME: usize = 32;
const ALLOCATION_SIZE: usize = 40;
const END_OF_FILE: usize = 48;
const FILE_ATTRIBUTES: usize = 56;
const REPARSE_TAG: usize = 60;
const NUMBER_OF_LINKS: usize = 64;
/// `FILE_STAT_INFORMATION` / `FILE_STAT_LX_INFORMATION`: `EffectiveAccess`.
const EFFECTIVE_ACCESS: usize = 68;
/// `FILE_STAT_LX_INFORMATION::LxFlags`.
const LX_FLAGS: usize = 72;
/// `FILE_STAT_BASIC_INFORMATION`: `DeviceType`, `DeviceCharacteristics`,
/// `Reserved`, `VolumeSerialNumber` (a `LARGE_INTEGER`) — what describes
/// the volume, not the object.
const DEVICE_TYPE: usize = 68;
/// `FILE_STAT_BASIC_INFORMATION::VolumeSerialNumber`.
const VOLUME_SERIAL: usize = 80;
const VOLUME_SERIAL_END: usize = 88;
/// `FILE_STAT_BASIC_INFORMATION::FileId128`.
const FILE_ID_128: usize = 88;

/// `LX_FILE_CASE_SENSITIVE_DIR` (`winnt.h`).
const LX_FILE_CASE_SENSITIVE_DIR: u32 = 0x10;
/// `FILE_ALL_ACCESS`: what the session's own user may do with an object it
/// owns, reported when the host gave no `EffectiveAccess` to report.
const FILE_ALL_ACCESS: u32 = 0x001f_01ff;
/// `FILE_DEVICE_DISK`, likewise for `DeviceType`.
const FILE_DEVICE_DISK: u32 = 7;

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;

/// What the daemon and the shim know about the object a query names.
#[derive(Debug)]
pub(crate) struct ByNameAnswer<'a> {
    /// The object as a path query reports it.
    pub stat: &'a StatData,
    /// Its `FILE_ATTRIBUTE_*` set as every query reports it
    /// (`links::file_attributes_for`'s rule).
    pub attributes: u32,
    /// Its reparse tag: a link's, else 0.
    pub reparse_tag: u32,
    /// Its identity as the overlay gives it; 0 for none.
    pub file_index: u64,
    /// The host's reply to the same query of the host object behind it
    /// (`StatByNameResponse::host_reply`).
    pub host_reply: &'a [u8],
    /// Whether `host_reply` is about the object (else only about its volume).
    pub host_reply_is_object: bool,
}

fn put_u32(out: &mut [u8], at: usize, value: u32) {
    if let Some(field) = out.get_mut(at..at + 4) {
        field.copy_from_slice(&value.to_le_bytes());
    }
}

fn put_u64(out: &mut [u8], at: usize, value: u64) {
    if let Some(field) = out.get_mut(at..at + 8) {
        field.copy_from_slice(&value.to_le_bytes());
    }
}

fn get_u32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |f| u32::from_le_bytes([f[0], f[1], f[2], f[3]]))
}

/// Fill `out` — the reply of `class`, exactly [`reply_size`] bytes — with
/// what a query of the object `answer` describes reports.
///
/// From the host's reply when it is about the object: every field is the
/// host object's, but for the identity (`FileId`, and `FileId128` in the
/// form § 5.8 "File identity" gives a 128-bit identity: the 64-bit index
/// zero-extended, as `FileIdInfo` on a handle of the object reports it), the
/// attributes and the reparse tag, which are the overlay's. Without one —
/// an object of the branch with no host object of its own, a link the
/// session made — the object's fields come from `stat`, as
/// `NtQueryFullAttributesFile` reports them, and what describes the volume
/// (`EffectiveAccess`, `DeviceType`, `DeviceCharacteristics`,
/// `VolumeSerialNumber`) from the host's reply about the volume the branch
/// is stored on, when there is one.
pub(crate) fn fill_reply(class: u32, answer: &ByNameAnswer<'_>, out: &mut [u8]) {
    out.fill(0);
    if class == FILE_CASE_SENSITIVE_INFORMATION {
        // Flags: no directory is case-sensitive in the session — every
        // lookup in the workspace is case-insensitive (§ 5.8, the volume
        // reports no `FILE_CASE_SENSITIVE_SEARCH`).
        return;
    }
    let host = (answer.host_reply.len() == out.len()).then_some(answer.host_reply);
    match host {
        Some(reply) if answer.host_reply_is_object => out.copy_from_slice(reply),
        _ => {
            let stat = answer.stat;
            let is_dir = stat.st_mode & S_IFMT == S_IFDIR;
            let is_link = answer.reparse_tag != 0;
            let creation = super::nt_hooks::unix_to_filetime_64(stat.st_ctime, stat.st_ctime_nsec);
            put_u64(out, CREATION_TIME, creation as u64);
            put_u64(
                out,
                LAST_ACCESS_TIME,
                super::nt_hooks::unix_to_filetime_64(stat.st_atime, stat.st_atime_nsec) as u64,
            );
            put_u64(
                out,
                LAST_WRITE_TIME,
                super::nt_hooks::unix_to_filetime_64(stat.st_mtime, stat.st_mtime_nsec) as u64,
            );
            put_u64(out, CHANGE_TIME, creation as u64);
            // A directory and a link have no data of their own.
            let size = if is_dir || is_link { 0 } else { stat.st_size };
            let block = if stat.st_blksize == 0 {
                4096
            } else {
                u64::from(stat.st_blksize)
            };
            put_u64(out, ALLOCATION_SIZE, size.div_ceil(block) * block);
            put_u64(out, END_OF_FILE, size);
            // NTFS reports one link for a directory, whatever POSIX counts.
            let links = if is_dir { 1 } else { stat.st_nlink.max(1) };
            put_u32(out, NUMBER_OF_LINKS, links);
            let volume = host.filter(|_| !answer.host_reply_is_object);
            match class {
                FILE_STAT_INFORMATION | FILE_STAT_LX_INFORMATION => {
                    let access = volume.map_or(FILE_ALL_ACCESS, |v| get_u32(v, EFFECTIVE_ACCESS));
                    put_u32(out, EFFECTIVE_ACCESS, access);
                }
                FILE_STAT_BASIC_INFORMATION => match volume {
                    Some(v) => out[DEVICE_TYPE..VOLUME_SERIAL_END]
                        .copy_from_slice(&v[DEVICE_TYPE..VOLUME_SERIAL_END]),
                    None => put_u32(out, DEVICE_TYPE, FILE_DEVICE_DISK),
                },
                _ => {}
            }
        }
    }
    if answer.file_index != 0 {
        put_u64(out, FILE_ID, answer.file_index);
        if class == FILE_STAT_BASIC_INFORMATION {
            if let Some(field) = out.get_mut(FILE_ID_128..FILE_ID_128 + 16) {
                field.copy_from_slice(&super::file_identity::file_id_128(answer.file_index));
            }
        }
    }
    put_u32(out, FILE_ATTRIBUTES, answer.attributes);
    put_u32(out, REPARSE_TAG, answer.reparse_tag);
    if class == FILE_STAT_LX_INFORMATION {
        let flags = get_u32(out, LX_FLAGS) & !LX_FILE_CASE_SENSITIVE_DIR;
        put_u32(out, LX_FLAGS, flags);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u64_at(b: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
    }

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    fn stat(mode: u32, size: u64) -> StatData {
        StatData {
            st_dev: 1,
            st_ino: 9,
            st_mode: mode,
            st_nlink: 1,
            st_uid: 0,
            st_gid: 0,
            st_rdev: 0,
            st_size: size,
            st_blksize: 4096,
            st_blocks: 0,
            st_atime: 1_700_000_002,
            st_atime_nsec: 300,
            st_mtime: 1_700_000_001,
            st_mtime_nsec: 200,
            st_ctime: 1_700_000_000,
            st_ctime_nsec: 100,
        }
    }

    /// A host `FILE_STAT_BASIC_INFORMATION` reply for an object whose
    /// fields are all distinct, so a field taken from the wrong place shows.
    fn host_basic() -> Vec<u8> {
        let mut b = vec![0u8; 104];
        for (i, at) in [0usize, 8, 16, 24, 32, 40, 48].into_iter().enumerate() {
            put_u64(&mut b, at, 0x1111_0000 + i as u64);
        }
        put_u32(&mut b, 56, 0x21); // read-only, archive
        put_u32(&mut b, 60, 0);
        put_u32(&mut b, 64, 2);
        put_u32(&mut b, 68, 7);
        put_u32(&mut b, 72, 0x100);
        put_u64(&mut b, 80, 0x108e_1fd6_8e1f_b368);
        put_u64(&mut b, 88, 0xAAAA);
        put_u64(&mut b, 96, 0xBBBB);
        b
    }

    #[test]
    fn every_class_the_query_takes_has_its_layouts_size_and_no_other_class_is_taken() {
        assert_eq!(reply_size(68), Some(72));
        assert_eq!(reply_size(70), Some(96));
        assert_eq!(reply_size(71), Some(4));
        assert_eq!(reply_size(77), Some(104));
        // FileBasicInformation, FileAllInformation, FileIdInformation, …
        for class in [0u32, 4, 5, 18, 34, 35, 59, 69, 72, 76, 78] {
            assert_eq!(reply_size(class), None, "class {class}");
        }
    }

    /// A handle's stat class is answered by the same class by name; its
    /// `FileIdInformation` by the basic class's serial and 128-bit id; no
    /// other class is answered by name.
    #[test]
    fn a_declined_handle_class_is_read_from_the_query_by_name_that_holds_it() {
        assert_eq!(handle_class_by_name(68), Some((68, 72)));
        assert_eq!(handle_class_by_name(70), Some((70, 96)));
        assert_eq!(handle_class_by_name(71), Some((71, 4)));
        assert_eq!(handle_class_by_name(77), Some((77, 104)));
        assert_eq!(handle_class_by_name(59), Some((77, 24)));
        // Basic, Standard, Internal, All, AttributeTag, NetworkOpen,
        // Normalized name: the WinFsp volume answers them itself.
        for class in [4u32, 5, 6, 18, 34, 35, 48] {
            assert_eq!(handle_class_by_name(class), None, "class {class}");
        }
    }

    #[test]
    fn file_id_information_is_the_basic_classs_serial_and_128_bit_id() {
        let basic = host_basic();
        let id = handle_reply_from_by_name(FILE_ID_INFORMATION, &basic);
        assert_eq!(id.len(), 24);
        assert_eq!(u64_at(&id, 0), 0x108e_1fd6_8e1f_b368, "VolumeSerialNumber");
        assert_eq!(u64_at(&id, 8), 0xAAAA, "FileId low");
        assert_eq!(u64_at(&id, 16), 0xBBBB, "FileId high");
        // A stat class is the reply by name itself.
        assert_eq!(handle_reply_from_by_name(77, &basic), basic);
        // A reply too short to hold the fields gives no identity rather than
        // a partial one.
        assert_eq!(
            handle_reply_from_by_name(FILE_ID_INFORMATION, &basic[..90]),
            vec![0u8; 24]
        );
    }

    /// An object with a host object behind it reports the host's every field
    /// but the identity, the attributes and the tag, which are the overlay's.
    #[test]
    fn a_host_object_reply_keeps_the_hosts_fields_and_takes_the_overlays_identity() {
        let host = host_basic();
        let stat = stat(0o100644, 3);
        let answer = ByNameAnswer {
            stat: &stat,
            attributes: 0x20,
            reparse_tag: 0,
            file_index: 0x6000_0000_02bb_1ba5,
            host_reply: &host,
            host_reply_is_object: true,
        };
        let mut out = vec![0xCDu8; 104];
        fill_reply(FILE_STAT_BASIC_INFORMATION, &answer, &mut out);
        assert_eq!(u64_at(&out, 0), 0x6000_0000_02bb_1ba5, "FileId");
        for (i, at) in [8usize, 16, 24, 32, 40, 48].into_iter().enumerate() {
            assert_eq!(u64_at(&out, at), 0x1111_0001 + i as u64, "field at {at}");
        }
        assert_eq!(u32_at(&out, 56), 0x20, "the overlay's attributes");
        assert_eq!(u32_at(&out, 64), 2, "NumberOfLinks");
        assert_eq!(&out[68..88], &host[68..88], "device and volume serial");
        assert_eq!(u64_at(&out, 88), 0x6000_0000_02bb_1ba5, "FileId128 low");
        assert_eq!(u64_at(&out, 96), 0, "FileId128 high: zero-extended");
    }

    /// A handle's reply is the host's about its object — identity, times,
    /// sizes, links, the volume's fields — with the attributes and tag the
    /// volume reports for the handle; no directory is case-sensitive.
    #[test]
    fn a_handle_reply_is_the_hosts_with_the_volumes_attributes() {
        let host = host_basic();
        let mut out = vec![0xCDu8; 104];
        fill_handle_reply(FILE_STAT_BASIC_INFORMATION, &host, 0x20, 0, &mut out);
        assert_eq!(&out[..56], &host[..56], "identity, times and sizes");
        assert_eq!(u32_at(&out, 56), 0x20, "the volume's attributes");
        assert_eq!(
            &out[60..],
            &host[60..],
            "tag, links, device, serial, FileId128"
        );

        let mut lx = vec![0u8; 96];
        put_u32(&mut lx, 64, 0);
        put_u32(&mut lx, 72, LX_FILE_CASE_SENSITIVE_DIR | 0x1);
        let mut out = vec![0xCDu8; 96];
        fill_handle_reply(FILE_STAT_LX_INFORMATION, &lx, 0x10, 0, &mut out);
        assert_eq!(u32_at(&out, 64), 0, "no link left: the host's");
        assert_eq!(
            u32_at(&out, 72),
            0x1,
            "case-sensitivity is not the session's"
        );

        let mut flags = [0xCDu8; 4];
        fill_handle_reply(
            FILE_CASE_SENSITIVE_INFORMATION,
            &[1, 0, 0, 0],
            0x10,
            0,
            &mut flags,
        );
        assert_eq!(flags, [0; 4]);
    }

    #[test]
    fn without_an_identity_the_hosts_own_is_kept() {
        let host = host_basic();
        let stat = stat(0o100644, 3);
        let answer = ByNameAnswer {
            stat: &stat,
            attributes: 0x21,
            reparse_tag: 0,
            file_index: 0,
            host_reply: &host,
            host_reply_is_object: true,
        };
        let mut out = vec![0u8; 104];
        fill_reply(FILE_STAT_BASIC_INFORMATION, &answer, &mut out);
        assert_eq!(out, host);
    }

    /// A link the session made has no host object: it is described by the
    /// link — its attributes and tag, no data — with the volume's fields from
    /// the host's reply about the branch's volume.
    #[test]
    fn a_link_with_no_host_object_reports_the_link_and_the_volumes_fields() {
        let volume = host_basic();
        let stat = stat(0o120777, 40);
        let answer = ByNameAnswer {
            stat: &stat,
            attributes: 0x410,
            reparse_tag: 0xA000_0003,
            file_index: (1 << 47) | 12,
            host_reply: &volume,
            host_reply_is_object: false,
        };
        let mut out = vec![0xCDu8; 104];
        fill_reply(FILE_STAT_BASIC_INFORMATION, &answer, &mut out);
        assert_eq!(u64_at(&out, 0), (1 << 47) | 12);
        assert_eq!(
            u64_at(&out, 8) as i64,
            super::super::nt_hooks::unix_to_filetime_64(1_700_000_000, 100),
            "CreationTime"
        );
        assert_eq!(
            u64_at(&out, 24) as i64,
            super::super::nt_hooks::unix_to_filetime_64(1_700_000_001, 200),
            "LastWriteTime"
        );
        assert_eq!(u64_at(&out, 40), 0, "AllocationSize");
        assert_eq!(u64_at(&out, 48), 0, "EndOfFile: a link has no data");
        assert_eq!(u32_at(&out, 56), 0x410);
        assert_eq!(u32_at(&out, 60), 0xA000_0003);
        assert_eq!(u32_at(&out, 64), 1);
        assert_eq!(&out[68..88], &volume[68..88], "device and volume serial");
        assert_eq!(u64_at(&out, 88), (1 << 47) | 12);
        assert_eq!(u64_at(&out, 96), 0);
    }

    #[test]
    fn a_file_with_no_host_reply_reports_its_stat_and_full_access() {
        let stat = stat(0o100644, 5000);
        let answer = ByNameAnswer {
            stat: &stat,
            attributes: 0x20,
            reparse_tag: 0,
            file_index: 77,
            host_reply: &[],
            host_reply_is_object: false,
        };
        let mut out = vec![0xCDu8; 72];
        fill_reply(FILE_STAT_INFORMATION, &answer, &mut out);
        assert_eq!(u64_at(&out, 0), 77);
        assert_eq!(u64_at(&out, 40), 8192, "AllocationSize: whole blocks");
        assert_eq!(u64_at(&out, 48), 5000);
        assert_eq!(u32_at(&out, 64), 1);
        assert_eq!(u32_at(&out, 68), FILE_ALL_ACCESS);
    }

    /// A directory with no host reply has one link, as NTFS reports it,
    /// whatever POSIX counts, and no data.
    #[test]
    fn a_directory_without_a_host_reply_has_one_link_and_no_data() {
        let mut dir = stat(0o040755, 4096);
        dir.st_nlink = 2;
        let answer = ByNameAnswer {
            stat: &dir,
            attributes: 0x10,
            reparse_tag: 0,
            file_index: 9,
            host_reply: &[],
            host_reply_is_object: false,
        };
        let mut out = vec![0xCDu8; 72];
        fill_reply(FILE_STAT_INFORMATION, &answer, &mut out);
        assert_eq!(u32_at(&out, 64), 1, "NumberOfLinks");
        assert_eq!(u64_at(&out, 48), 0, "EndOfFile");
        assert_eq!(u64_at(&out, 40), 0, "AllocationSize");
        assert_eq!(u32_at(&out, 56), 0x10);
    }

    /// `FileStatInformation` and `FileStatLxInformation` carry
    /// `EffectiveAccess` where the basic class has `DeviceType`; a
    /// case-sensitive directory flag never shows: no lookup in the session
    /// is case-sensitive.
    #[test]
    fn the_lx_class_keeps_the_hosts_fields_but_case_sensitivity_and_the_case_class_is_zero() {
        let mut host = vec![0u8; 96];
        put_u32(&mut host, 56, 0x10);
        put_u32(&mut host, 68, 0x1f01ff);
        put_u32(&mut host, 72, 0x10 | 0x1 | 0x4); // case-sensitive dir, uid, mode
        put_u32(&mut host, 76, 1000);
        put_u32(&mut host, 84, 0o40755);
        let stat = stat(0o040755, 0);
        let answer = ByNameAnswer {
            stat: &stat,
            attributes: 0x10,
            reparse_tag: 0,
            file_index: 5,
            host_reply: &host,
            host_reply_is_object: true,
        };
        let mut out = vec![0u8; 96];
        fill_reply(FILE_STAT_LX_INFORMATION, &answer, &mut out);
        assert_eq!(u32_at(&out, 68), 0x1f01ff, "EffectiveAccess");
        assert_eq!(
            u32_at(&out, 72),
            0x1 | 0x4,
            "LxFlags without the case-sensitive bit"
        );
        assert_eq!(u32_at(&out, 76), 1000);
        assert_eq!(u32_at(&out, 84), 0o40755);

        let mut case = vec![0xCDu8; 4];
        fill_reply(FILE_CASE_SENSITIVE_INFORMATION, &answer, &mut case);
        assert_eq!(case, [0u8; 4]);
    }

    /// A reply the host gave for another size (it cannot happen — the
    /// daemon asks with the class's size — but a short one must not be
    /// copied) is not used.
    #[test]
    fn a_host_reply_of_the_wrong_size_is_not_used() {
        let stat = stat(0o100644, 1);
        let short = vec![0xEEu8; 50];
        let answer = ByNameAnswer {
            stat: &stat,
            attributes: 0x20,
            reparse_tag: 0,
            file_index: 3,
            host_reply: &short,
            host_reply_is_object: true,
        };
        let mut out = vec![0u8; 72];
        fill_reply(FILE_STAT_INFORMATION, &answer, &mut out);
        assert_eq!(u64_at(&out, 48), 1, "EndOfFile from the stat");
        assert!(out.iter().all(|b| *b != 0xEE));
    }
}
