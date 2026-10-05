// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a drive the sandbox serves through AgentHarborFS reports about its
//! volume.
//!
//! Inside a session with the § 5.8 device map
//! (`specs/Sandboxing/Local-Sandboxing-on-Windows.md`), every drive letter
//! the map redirects leads into the session's AgentHarborFS branch, which on
//! both transports is served by the AgentHarborFS stack — the WinFsp
//! adapter, or the interpose shim and daemon with forwarded handles on the
//! session's backstore. § 1.2 (transparency) asks every API that reports on
//! a drive to answer as it does on the host, so the interpose shim answers
//! the volume-information queries for such a drive from the host volume the
//! letter names: its file-system name, label, serial number, creation time,
//! geometry and sizes. Two parts of that answer are the sandbox's own:
//!
//! * **Feature flags.** A program that reads `FILE_SUPPORTS_OBJECT_IDS` or
//!   `FILE_SUPPORTS_HARD_LINKS` in an answer goes on to use the feature, so
//!   the flags are the host volume's restricted to the features the
//!   AgentHarborFS stack implements on both transports,
//!   [`SUPPORTED_FILE_SYSTEM_ATTRIBUTES`]. The decision for every flag
//!   `GetVolumeInformationW` documents, with its evidence, is the table in
//!   `Local-Sandboxing-on-Windows.md` § 5.8 "What a redirected drive letter
//!   reports".
//! * **Free space.** A write through a redirected letter lands either on
//!   that volume (a writable carve-out) or in the session's overlay store
//!   (everything the branch captures). A program asking how much it can
//!   write cannot say which, so the space it is told is available is the
//!   smaller of the two: [`clamp_available_space`]. It is the host's own
//!   answer whenever the store is on the same volume — the default
//!   placement for a block-cloning volume, and the system volume's
//!   per-user fallback for a workspace there
//!   (`agentharborfs_core::config::backstore_placement_for_workspace`).
//!
//! Everything here is pure byte-level work on the documented structures, so
//! it is unit-tested on every platform:
//! <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/nf-ntifs-zwqueryvolumeinformationfile>
//! and the `FILE_FS_*_INFORMATION` structures it returns,
//! <https://learn.microsoft.com/windows-hardware/drivers/ddi/wdm/ne-wdm-_fsinfoclass>.

// ── File-system attribute flags ─────────────────────────────────────────
//
// `FILE_FS_ATTRIBUTE_INFORMATION::FileSystemAttributes`, the
// `lpFileSystemFlags` of `GetVolumeInformationW`:
// <https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-getvolumeinformationw>.

/// The file system supports case-sensitive file names.
pub const FILE_CASE_SENSITIVE_SEARCH: u32 = 0x0000_0001;
/// The file system preserves the case of file names.
pub const FILE_CASE_PRESERVED_NAMES: u32 = 0x0000_0002;
/// The file system supports Unicode in file names.
pub const FILE_UNICODE_ON_DISK: u32 = 0x0000_0004;
/// The file system preserves and enforces access control lists.
pub const FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;
/// The file system supports file-based compression.
pub const FILE_FILE_COMPRESSION: u32 = 0x0000_0010;
/// The file system supports disk quotas.
pub const FILE_VOLUME_QUOTAS: u32 = 0x0000_0020;
/// The file system supports sparse files.
pub const FILE_SUPPORTS_SPARSE_FILES: u32 = 0x0000_0040;
/// The file system supports reparse points.
pub const FILE_SUPPORTS_REPARSE_POINTS: u32 = 0x0000_0080;
/// The file system supports remote storage (HSM).
pub const FILE_SUPPORTS_REMOTE_STORAGE: u32 = 0x0000_0100;
/// The file system returns `FILE_CLEANUP_RESULT_INFORMATION` on cleanup.
pub const FILE_RETURNS_CLEANUP_RESULT_INFO: u32 = 0x0000_0200;
/// The file system supports POSIX-style unlink and rename.
pub const FILE_SUPPORTS_POSIX_UNLINK_RENAME: u32 = 0x0000_0400;
/// The file system supports BypassIO.
pub const FILE_SUPPORTS_BYPASS_IO: u32 = 0x0000_0800;
/// The file system supports stream snapshots.
pub const FILE_SUPPORTS_STREAM_SNAPSHOTS: u32 = 0x0000_1000;
/// The file system supports per-directory case sensitivity.
pub const FILE_SUPPORTS_CASE_SENSITIVE_DIRS: u32 = 0x0000_2000;
/// The volume is a compressed volume (DoubleSpace).
pub const FILE_VOLUME_IS_COMPRESSED: u32 = 0x0000_8000;
/// The file system supports object identifiers.
pub const FILE_SUPPORTS_OBJECT_IDS: u32 = 0x0001_0000;
/// The file system supports the Encrypted File System (EFS).
pub const FILE_SUPPORTS_ENCRYPTION: u32 = 0x0002_0000;
/// The file system supports named streams.
pub const FILE_NAMED_STREAMS: u32 = 0x0004_0000;
/// The volume is read-only.
pub const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;
/// The volume supports a single sequential write.
pub const FILE_SEQUENTIAL_WRITE_ONCE: u32 = 0x0010_0000;
/// The volume supports transactions (TxF).
pub const FILE_SUPPORTS_TRANSACTIONS: u32 = 0x0020_0000;
/// The volume supports hard links.
pub const FILE_SUPPORTS_HARD_LINKS: u32 = 0x0040_0000;
/// The volume supports extended attributes.
pub const FILE_SUPPORTS_EXTENDED_ATTRIBUTES: u32 = 0x0080_0000;
/// The file system supports open by file ID.
pub const FILE_SUPPORTS_OPEN_BY_FILE_ID: u32 = 0x0100_0000;
/// The volume supports update sequence number (USN) journals.
pub const FILE_SUPPORTS_USN_JOURNAL: u32 = 0x0200_0000;
/// The file system supports integrity streams (ReFS).
pub const FILE_SUPPORTS_INTEGRITY_STREAMS: u32 = 0x0400_0000;
/// The volume supports sharing logical clusters between files (block
/// cloning, `FSCTL_DUPLICATE_EXTENTS_TO_FILE`).
pub const FILE_SUPPORTS_BLOCK_REFCOUNTING: u32 = 0x0800_0000;
/// The file system tracks whether each cluster of a file contains valid
/// data.
pub const FILE_SUPPORTS_SPARSE_VDL: u32 = 0x1000_0000;
/// The volume is a direct access (DAX) volume.
pub const FILE_DAX_VOLUME: u32 = 0x2000_0000;
/// The file system supports ghosting.
pub const FILE_SUPPORTS_GHOSTING: u32 = 0x4000_0000;

/// Every flag `GetVolumeInformationW` documents, with its documented name,
/// in bit order.
pub const DOCUMENTED_FILE_SYSTEM_ATTRIBUTES: &[(u32, &str)] = &[
    (FILE_CASE_SENSITIVE_SEARCH, "FILE_CASE_SENSITIVE_SEARCH"),
    (FILE_CASE_PRESERVED_NAMES, "FILE_CASE_PRESERVED_NAMES"),
    (FILE_UNICODE_ON_DISK, "FILE_UNICODE_ON_DISK"),
    (FILE_PERSISTENT_ACLS, "FILE_PERSISTENT_ACLS"),
    (FILE_FILE_COMPRESSION, "FILE_FILE_COMPRESSION"),
    (FILE_VOLUME_QUOTAS, "FILE_VOLUME_QUOTAS"),
    (FILE_SUPPORTS_SPARSE_FILES, "FILE_SUPPORTS_SPARSE_FILES"),
    (FILE_SUPPORTS_REPARSE_POINTS, "FILE_SUPPORTS_REPARSE_POINTS"),
    (FILE_SUPPORTS_REMOTE_STORAGE, "FILE_SUPPORTS_REMOTE_STORAGE"),
    (
        FILE_RETURNS_CLEANUP_RESULT_INFO,
        "FILE_RETURNS_CLEANUP_RESULT_INFO",
    ),
    (
        FILE_SUPPORTS_POSIX_UNLINK_RENAME,
        "FILE_SUPPORTS_POSIX_UNLINK_RENAME",
    ),
    (FILE_SUPPORTS_BYPASS_IO, "FILE_SUPPORTS_BYPASS_IO"),
    (
        FILE_SUPPORTS_STREAM_SNAPSHOTS,
        "FILE_SUPPORTS_STREAM_SNAPSHOTS",
    ),
    (
        FILE_SUPPORTS_CASE_SENSITIVE_DIRS,
        "FILE_SUPPORTS_CASE_SENSITIVE_DIRS",
    ),
    (FILE_VOLUME_IS_COMPRESSED, "FILE_VOLUME_IS_COMPRESSED"),
    (FILE_SUPPORTS_OBJECT_IDS, "FILE_SUPPORTS_OBJECT_IDS"),
    (FILE_SUPPORTS_ENCRYPTION, "FILE_SUPPORTS_ENCRYPTION"),
    (FILE_NAMED_STREAMS, "FILE_NAMED_STREAMS"),
    (FILE_READ_ONLY_VOLUME, "FILE_READ_ONLY_VOLUME"),
    (FILE_SEQUENTIAL_WRITE_ONCE, "FILE_SEQUENTIAL_WRITE_ONCE"),
    (FILE_SUPPORTS_TRANSACTIONS, "FILE_SUPPORTS_TRANSACTIONS"),
    (FILE_SUPPORTS_HARD_LINKS, "FILE_SUPPORTS_HARD_LINKS"),
    (
        FILE_SUPPORTS_EXTENDED_ATTRIBUTES,
        "FILE_SUPPORTS_EXTENDED_ATTRIBUTES",
    ),
    (
        FILE_SUPPORTS_OPEN_BY_FILE_ID,
        "FILE_SUPPORTS_OPEN_BY_FILE_ID",
    ),
    (FILE_SUPPORTS_USN_JOURNAL, "FILE_SUPPORTS_USN_JOURNAL"),
    (
        FILE_SUPPORTS_INTEGRITY_STREAMS,
        "FILE_SUPPORTS_INTEGRITY_STREAMS",
    ),
    (
        FILE_SUPPORTS_BLOCK_REFCOUNTING,
        "FILE_SUPPORTS_BLOCK_REFCOUNTING",
    ),
    (FILE_SUPPORTS_SPARSE_VDL, "FILE_SUPPORTS_SPARSE_VDL"),
    (FILE_DAX_VOLUME, "FILE_DAX_VOLUME"),
    (FILE_SUPPORTS_GHOSTING, "FILE_SUPPORTS_GHOSTING"),
];

/// The file-system features the AgentHarborFS stack implements on **both**
/// Windows transports, for every path a redirected drive leads to — the
/// branch's own objects and the host objects it passes through.
///
/// A flag is here only when the feature works, end to end, through the
/// WinFsp adapter and through the interpose shim with its forwarded
/// handles; the per-flag evidence is the table in
/// `Local-Sandboxing-on-Windows.md` § 5.8. A host volume that lacks a
/// feature does not gain it: the reported flags are always a subset of the
/// host's ([`sandbox_file_system_attributes`]).
pub const SUPPORTED_FILE_SYSTEM_ATTRIBUTES: u32 =
    FILE_CASE_PRESERVED_NAMES | FILE_UNICODE_ON_DISK | FILE_SUPPORTS_REPARSE_POINTS;

/// The feature flags a redirected drive reports inside the sandbox for a
/// host volume whose own flags are `host`: the host's flags restricted to
/// the features AgentHarborFS implements.
pub const fn sandbox_file_system_attributes(host: u32) -> u32 {
    host & SUPPORTED_FILE_SYSTEM_ATTRIBUTES
}

// ── FS_INFORMATION_CLASS ────────────────────────────────────────────────

/// `FileFsVolumeInformation`: creation time, serial number, label.
pub const FILE_FS_VOLUME_INFORMATION: u32 = 1;
/// `FileFsSizeInformation`: total and available allocation units.
pub const FILE_FS_SIZE_INFORMATION: u32 = 3;
/// `FileFsDeviceInformation`: device type and characteristics.
pub const FILE_FS_DEVICE_INFORMATION: u32 = 4;
/// `FileFsAttributeInformation`: feature flags, maximum component length,
/// file-system name.
pub const FILE_FS_ATTRIBUTE_INFORMATION: u32 = 5;
/// `FileFsFullSizeInformation`: sizes, caller-available and actual.
pub const FILE_FS_FULL_SIZE_INFORMATION: u32 = 7;
/// `FileFsSectorSizeInformation`: logical and physical sector geometry.
pub const FILE_FS_SECTOR_SIZE_INFORMATION: u32 = 11;
/// `FileFsFullSizeInformationEx`: sizes including pool and reserves.
pub const FILE_FS_FULL_SIZE_INFORMATION_EX: u32 = 14;

/// How the sandbox answers one `FS_INFORMATION_CLASS` for a redirected
/// drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeClassAnswer {
    /// The host volume's answer, with the sandbox's feature restrictions
    /// ([`restrict_host_answer`]).
    Host,
    /// The host volume's answer with its available space bounded by the
    /// overlay store's ([`clamp_available_space`]).
    HostWithStoreSpace,
}

/// The classes answered from the host volume for a redirected drive, and
/// how. Every other class keeps the serving volume's own answer: quota
/// control, object IDs, metadata sizes and volume flags describe features the
/// sandbox does not offer, so they fail as the AgentHarborFS volume fails
/// them; and the volume GUID (`FileFsGuidInformation`) needs more access to a
/// volume than the caller's handle may have, which an answer from another
/// handle could not reproduce.
pub const fn volume_class_answer(class: u32) -> Option<VolumeClassAnswer> {
    match class {
        FILE_FS_VOLUME_INFORMATION
        | FILE_FS_DEVICE_INFORMATION
        | FILE_FS_ATTRIBUTE_INFORMATION
        | FILE_FS_SECTOR_SIZE_INFORMATION => Some(VolumeClassAnswer::Host),
        FILE_FS_SIZE_INFORMATION
        | FILE_FS_FULL_SIZE_INFORMATION
        | FILE_FS_FULL_SIZE_INFORMATION_EX => Some(VolumeClassAnswer::HostWithStoreSpace),
        _ => None,
    }
}

fn read_u32(buf: &[u8], at: usize) -> Option<u32> {
    buf.get(at..at + 4)?.try_into().ok().map(u32::from_le_bytes)
}

fn read_u64(buf: &[u8], at: usize) -> Option<u64> {
    buf.get(at..at + 8)?.try_into().ok().map(u64::from_le_bytes)
}

fn write_u64(buf: &mut [u8], at: usize, value: u64) {
    if let Some(slot) = buf.get_mut(at..at + 8) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
}

/// `FILE_FS_VOLUME_INFORMATION::SupportsObjects` (a `BOOLEAN` after
/// `VolumeCreationTime`, `VolumeSerialNumber` and `VolumeLabelLength`).
const VOLUME_SUPPORTS_OBJECTS_OFFSET: usize = 16;
/// `FILE_FS_ATTRIBUTE_INFORMATION::FileSystemAttributes`.
const ATTRIBUTE_FLAGS_OFFSET: usize = 0;

/// Restrict a host volume's answer to `class`, the first `returned` bytes of
/// `buf`, to what the sandbox offers: the feature flags of
/// `FileFsAttributeInformation` ([`sandbox_file_system_attributes`]) and the
/// `SupportsObjects` of `FileFsVolumeInformation` (object IDs are not
/// offered unless [`FILE_SUPPORTS_OBJECT_IDS`] is supported). Fields the
/// answer does not include (a short buffer) are left alone, and every other
/// byte stays the host's.
pub fn restrict_host_answer(class: u32, buf: &mut [u8], returned: usize) {
    let returned = returned.min(buf.len());
    match class {
        FILE_FS_ATTRIBUTE_INFORMATION => {
            if let Some(flags) = read_u32(&buf[..returned], ATTRIBUTE_FLAGS_OFFSET) {
                buf[ATTRIBUTE_FLAGS_OFFSET..ATTRIBUTE_FLAGS_OFFSET + 4]
                    .copy_from_slice(&sandbox_file_system_attributes(flags).to_le_bytes());
            }
        }
        FILE_FS_VOLUME_INFORMATION => {
            if returned > VOLUME_SUPPORTS_OBJECTS_OFFSET
                && SUPPORTED_FILE_SYSTEM_ATTRIBUTES & FILE_SUPPORTS_OBJECT_IDS == 0
            {
                buf[VOLUME_SUPPORTS_OBJECTS_OFFSET] = 0;
            }
        }
        _ => {}
    }
}

/// Space a volume reports as available, in bytes: to the caller (after its
/// quota) and on the volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvailableSpace {
    /// `CallerAvailableAllocationUnits` × the allocation unit.
    pub caller_bytes: u64,
    /// `ActualAvailableAllocationUnits` × the allocation unit.
    pub actual_bytes: u64,
}

/// Where a size class keeps its allocation-unit geometry and its
/// available-unit counts.
struct SizeLayout {
    /// `SectorsPerAllocationUnit`, then `BytesPerSector`.
    geometry: usize,
    /// Caller-available unit counts (bounded by the caller's quota).
    caller: &'static [usize],
    /// Volume-wide available unit counts.
    actual: &'static [usize],
}

fn size_layout(class: u32) -> Option<SizeLayout> {
    match class {
        // TotalAllocationUnits, AvailableAllocationUnits (caller's, per
        // `FileFsFullSizeInformation`'s documentation of the pair),
        // SectorsPerAllocationUnit, BytesPerSector.
        FILE_FS_SIZE_INFORMATION => Some(SizeLayout {
            geometry: 16,
            caller: &[8],
            actual: &[],
        }),
        // TotalAllocationUnits, CallerAvailableAllocationUnits,
        // ActualAvailableAllocationUnits, SectorsPerAllocationUnit,
        // BytesPerSector.
        FILE_FS_FULL_SIZE_INFORMATION => Some(SizeLayout {
            geometry: 24,
            caller: &[8],
            actual: &[16],
        }),
        // ActualTotal, ActualAvailable, ActualPoolUnavailable, CallerTotal,
        // CallerAvailable, CallerPoolUnavailable, Used, TotalReserved,
        // VolumeStorageReserve, AvailableCommitted, PoolAvailable (all
        // ULONGLONG allocation units), SectorsPerAllocationUnit,
        // BytesPerSector:
        // <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_fs_full_size_information_ex>.
        FILE_FS_FULL_SIZE_INFORMATION_EX => Some(SizeLayout {
            geometry: 88,
            caller: &[32],
            actual: &[8, 72, 80],
        }),
        _ => None,
    }
}

fn allocation_unit(buf: &[u8], layout: &SizeLayout) -> Option<u64> {
    let sectors = read_u32(buf, layout.geometry)?;
    let bytes = read_u32(buf, layout.geometry + 4)?;
    let unit = u64::from(sectors) * u64::from(bytes);
    (unit != 0).then_some(unit)
}

/// The available space a complete size-class answer reports, in bytes.
/// `None` for another class or an answer too short to hold it.
pub fn available_space(class: u32, buf: &[u8], returned: usize) -> Option<AvailableSpace> {
    let buf = &buf[..returned.min(buf.len())];
    let layout = size_layout(class)?;
    let unit = allocation_unit(buf, &layout)?;
    let caller = read_u64(buf, *layout.caller.first()?)?;
    // `FileFsSizeInformation` has a single count, the caller's.
    let actual = match layout.actual.first() {
        Some(at) => read_u64(buf, *at)?,
        None => caller,
    };
    Some(AvailableSpace {
        caller_bytes: caller.saturating_mul(unit),
        actual_bytes: actual.saturating_mul(unit),
    })
}

/// Bound the available space of a host volume's complete size-class answer
/// (`buf[..returned]`) by the overlay store's, `store`: each available count
/// becomes the smaller of the host's and the store's bytes in the host's
/// allocation units (rounded down, so the answer never promises space the
/// store does not have). Totals and geometry stay the host's. An answer that
/// is not a complete size class is left alone.
pub fn clamp_available_space(class: u32, buf: &mut [u8], returned: usize, store: AvailableSpace) {
    let returned = returned.min(buf.len());
    let Some(layout) = size_layout(class) else {
        return;
    };
    let Some(unit) = allocation_unit(&buf[..returned], &layout) else {
        return;
    };
    for (offsets, store_bytes) in [
        (layout.caller, store.caller_bytes),
        (layout.actual, store.actual_bytes),
    ] {
        for &at in offsets {
            if let Some(host_units) = read_u64(&buf[..returned], at) {
                write_u64(buf, at, host_units.min(store_bytes / unit));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_documented_flags_are_distinct_single_bits() {
        let mut seen = 0u32;
        for (flag, name) in DOCUMENTED_FILE_SYSTEM_ATTRIBUTES {
            assert_eq!(flag.count_ones(), 1, "{name}");
            assert_eq!(seen & flag, 0, "{name} repeats a bit");
            seen |= flag;
        }
    }

    #[test]
    fn the_supported_set_is_documented_flags_only() {
        let documented =
            DOCUMENTED_FILE_SYSTEM_ATTRIBUTES.iter().fold(0, |acc, (flag, _)| acc | flag);
        assert_eq!(SUPPORTED_FILE_SYSTEM_ATTRIBUTES & !documented, 0);
    }

    /// The flags the 2026-10-04 issue measured on the host: `C:` (NTFS) and
    /// `D:` (ReFS Dev Drive).
    #[test]
    fn a_host_volume_keeps_only_the_supported_flags_it_has() {
        for host in [0x03e7_2effu32, 0x5fc6_36cf] {
            let reported = sandbox_file_system_attributes(host);
            assert_eq!(reported & !host, 0, "never a feature the host lacks");
            assert_eq!(reported & !SUPPORTED_FILE_SYSTEM_ATTRIBUTES, 0);
            assert_eq!(reported, host & SUPPORTED_FILE_SYSTEM_ATTRIBUTES);
        }
        // A volume without reparse points (FAT) does not gain them.
        assert_eq!(
            sandbox_file_system_attributes(FILE_CASE_PRESERVED_NAMES | FILE_UNICODE_ON_DISK)
                & FILE_SUPPORTS_REPARSE_POINTS,
            0
        );
    }

    fn attribute_answer(flags: u32, name: &str) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&flags.to_le_bytes());
        buf.extend_from_slice(&255u32.to_le_bytes());
        let name: Vec<u16> = name.encode_utf16().collect();
        buf.extend_from_slice(&((name.len() * 2) as u32).to_le_bytes());
        for unit in name {
            buf.extend_from_slice(&unit.to_le_bytes());
        }
        buf
    }

    #[test]
    fn an_attribute_answer_keeps_the_hosts_name_and_restricts_its_flags() {
        let mut buf = attribute_answer(0x03e7_2eff, "NTFS");
        let original = buf.clone();
        let len = buf.len();
        restrict_host_answer(FILE_FS_ATTRIBUTE_INFORMATION, &mut buf, len);
        assert_eq!(
            read_u32(&buf, 0),
            Some(sandbox_file_system_attributes(0x03e7_2eff))
        );
        assert_eq!(buf[4..], original[4..], "length and name are the host's");
    }

    #[test]
    fn a_short_attribute_answer_is_restricted_as_far_as_it_goes() {
        let mut buf = attribute_answer(0x03e7_2eff, "NTFS");
        // Nothing returned: nothing to restrict.
        let untouched = buf.clone();
        restrict_host_answer(FILE_FS_ATTRIBUTE_INFORMATION, &mut buf, 0);
        assert_eq!(buf, untouched);
        // The fixed part only: the flags are still restricted.
        restrict_host_answer(FILE_FS_ATTRIBUTE_INFORMATION, &mut buf, 12);
        assert_eq!(
            read_u32(&buf, 0),
            Some(sandbox_file_system_attributes(0x03e7_2eff))
        );
    }

    #[test]
    fn a_volume_answer_does_not_offer_object_ids() {
        // VolumeCreationTime, VolumeSerialNumber, VolumeLabelLength,
        // SupportsObjects = TRUE, a pad byte, then the label.
        let mut buf = vec![0u8; 18];
        buf[8..12].copy_from_slice(&0x8411_eda7u32.to_le_bytes());
        buf[16] = 1;
        let original = buf.clone();
        restrict_host_answer(FILE_FS_VOLUME_INFORMATION, &mut buf, 18);
        assert_eq!(buf[16], 0);
        assert_eq!(buf[..16], original[..16], "time and serial are the host's");
        // An answer that stops before the member leaves it alone.
        let mut short = original.clone();
        restrict_host_answer(FILE_FS_VOLUME_INFORMATION, &mut short, 16);
        assert_eq!(short, original);
    }

    #[test]
    fn other_classes_are_not_restricted() {
        let mut buf = vec![0xffu8; 28];
        restrict_host_answer(FILE_FS_SECTOR_SIZE_INFORMATION, &mut buf, 28);
        assert_eq!(buf, vec![0xffu8; 28]);
    }

    fn full_size(total: u64, caller: u64, actual: u64, spu: u32, bps: u32) -> Vec<u8> {
        let mut buf = Vec::new();
        for v in [total, caller, actual] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf.extend_from_slice(&spu.to_le_bytes());
        buf.extend_from_slice(&bps.to_le_bytes());
        buf
    }

    #[test]
    fn available_space_is_read_in_bytes() {
        let buf = full_size(1000, 300, 400, 8, 512);
        assert_eq!(
            available_space(FILE_FS_FULL_SIZE_INFORMATION, &buf, buf.len()),
            Some(AvailableSpace {
                caller_bytes: 300 * 4096,
                actual_bytes: 400 * 4096,
            })
        );
        // `FileFsSizeInformation`: one count, both readings.
        let mut size = Vec::new();
        for v in [1000u64, 250] {
            size.extend_from_slice(&v.to_le_bytes());
        }
        size.extend_from_slice(&1u32.to_le_bytes());
        size.extend_from_slice(&4096u32.to_le_bytes());
        assert_eq!(
            available_space(FILE_FS_SIZE_INFORMATION, &size, size.len()),
            Some(AvailableSpace {
                caller_bytes: 250 * 4096,
                actual_bytes: 250 * 4096,
            })
        );
        // Incomplete, zero-geometry and other answers have none.
        assert_eq!(
            available_space(FILE_FS_FULL_SIZE_INFORMATION, &buf, 24),
            None
        );
        let zero = full_size(1000, 300, 400, 0, 512);
        assert_eq!(
            available_space(FILE_FS_FULL_SIZE_INFORMATION, &zero, zero.len()),
            None
        );
        assert_eq!(
            available_space(FILE_FS_VOLUME_INFORMATION, &buf, buf.len()),
            None
        );
    }

    #[test]
    fn the_store_bounds_the_hosts_available_space_in_its_units() {
        // Host: 4 KiB units, 300 caller-available, 400 available.
        let mut buf = full_size(1000, 300, 400, 8, 512);
        let len = buf.len();
        // The store has 1 MiB + 1 byte for the caller, 10 GiB on the volume.
        let store = AvailableSpace {
            caller_bytes: (1 << 20) + 1,
            actual_bytes: 10 << 30,
        };
        clamp_available_space(FILE_FS_FULL_SIZE_INFORMATION, &mut buf, len, store);
        assert_eq!(read_u64(&buf, 0), Some(1000), "the total is the host's");
        assert_eq!(read_u64(&buf, 8), Some(256), "rounded down to whole units");
        assert_eq!(read_u64(&buf, 16), Some(400), "the host's when smaller");
        assert_eq!(read_u32(&buf, 24), Some(8));
        assert_eq!(read_u32(&buf, 28), Some(512));
    }

    #[test]
    fn a_store_with_more_space_changes_nothing() {
        let mut buf = full_size(1000, 300, 400, 8, 512);
        let original = buf.clone();
        let len = buf.len();
        let store = AvailableSpace {
            caller_bytes: u64::MAX,
            actual_bytes: u64::MAX,
        };
        clamp_available_space(FILE_FS_FULL_SIZE_INFORMATION, &mut buf, len, store);
        assert_eq!(buf, original);
    }

    #[test]
    fn every_available_count_of_the_extended_answer_is_bounded() {
        let mut buf = vec![0u8; 96];
        for i in 0..11 {
            write_u64(&mut buf, i * 8, 1_000_000 + i as u64);
        }
        buf[88..92].copy_from_slice(&1u32.to_le_bytes());
        buf[92..96].copy_from_slice(&4096u32.to_le_bytes());
        let store = AvailableSpace {
            caller_bytes: 10 * 4096,
            actual_bytes: 20 * 4096,
        };
        clamp_available_space(FILE_FS_FULL_SIZE_INFORMATION_EX, &mut buf, 96, store);
        // ActualAvailable, AvailableCommitted, PoolAvailable; CallerAvailable.
        for at in [8, 72, 80] {
            assert_eq!(read_u64(&buf, at), Some(20), "offset {at}");
        }
        assert_eq!(read_u64(&buf, 32), Some(10));
        // Totals, pool-unavailable, used and reserves stay the host's.
        for at in [0, 16, 24, 40, 48, 56, 64] {
            assert_eq!(
                read_u64(&buf, at),
                Some(1_000_000 + at as u64 / 8),
                "offset {at}"
            );
        }
        assert_eq!(
            available_space(FILE_FS_FULL_SIZE_INFORMATION_EX, &buf, 96),
            Some(AvailableSpace {
                caller_bytes: 10 * 4096,
                actual_bytes: 20 * 4096,
            })
        );
    }

    #[test]
    fn an_incomplete_size_answer_is_left_alone() {
        let mut buf = full_size(1000, 300, 400, 8, 512);
        let original = buf.clone();
        let store = AvailableSpace {
            caller_bytes: 0,
            actual_bytes: 0,
        };
        clamp_available_space(FILE_FS_FULL_SIZE_INFORMATION, &mut buf, 24, store);
        assert_eq!(buf, original);
    }

    #[test]
    fn the_classes_answered_from_the_host() {
        for class in [1, 4, 5, 11] {
            assert_eq!(volume_class_answer(class), Some(VolumeClassAnswer::Host));
        }
        for class in [3, 7, 14] {
            assert_eq!(
                volume_class_answer(class),
                Some(VolumeClassAnswer::HostWithStoreSpace)
            );
        }
        // Label (set only), control, object ID, driver path, volume flags,
        // data copy, metadata size, GUID: the serving volume's own answer.
        for class in [2, 6, 8, 9, 10, 12, 13, 15] {
            assert_eq!(volume_class_answer(class), None);
        }
    }
}
