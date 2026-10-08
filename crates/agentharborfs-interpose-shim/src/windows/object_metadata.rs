// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a workspace object's listings and by-name queries report of its
//! size, allocation size and four times: what an open of it reports
//! (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2, § 5.8 "File
//! size and times").
//!
//! A workspace object is opened on a forwarded handle on its copy in the
//! session backstore, so an open reports the copy's `FileStandardInformation`
//! and `FileBasicInformation` — and a write, truncation or time change made
//! through that handle never reaches the overlay's node. The daemon
//! therefore answers a by-name query (`LstatResponse::windows`) and each
//! listed entry (`DirEntry::windows`) with what the file system keeps for
//! the object — its copy's, or the host object's while nothing has copied it
//! up (`FsCore::interposed_object_metadata`, `FsCore::listing_object_metadata`)
//! — and every reply the shim fills takes its numbers from here:
//! `WIN32_FIND_DATAW`, the `FILE_*_DIR_INFORMATION` classes,
//! `WIN32_FILE_ATTRIBUTE_DATA`, `FILE_BASIC_INFORMATION` and
//! `FILE_NETWORK_OPEN_INFORMATION`. One record, one rule, so a listing
//! cannot disagree with a query of the same object.
//!
//! Where the daemon has no record (outside Windows, or an object with no
//! copy of its own) the numbers come from its POSIX answer as before: the
//! size it reports, times from `stat`'s (no creation time there; its change
//! time stands in), and an allocation rounded up to its block size.
//!
//! References:
//! - `FILE_NETWORK_OPEN_INFORMATION`:
//!   <https://learn.microsoft.com/windows-hardware/drivers/ddi/wdm/ns-wdm-_file_network_open_information>
//! - `WIN32_FIND_DATAW`:
//!   <https://learn.microsoft.com/windows/win32/api/minwinbase/ns-minwinbase-win32_find_dataw>

use agentharborfs_proto::messages::{StatData, WindowsMetadata};

/// What a by-name query of the object the daemon answered `stat` (and,
/// where it has one, `windows`) for reports. A link has no data of its own:
/// size and allocation 0, as NTFS reports a link.
pub(crate) fn queried(stat: &StatData, windows: Option<WindowsMetadata>) -> WindowsMetadata {
    let mut reported = windows.unwrap_or_else(|| from_stat(stat));
    if super::links::stat_is_link(stat) {
        reported.size = 0;
        reported.allocation_size = 0;
    }
    reported
}

/// What a listing reports for an entry the daemon listed with `len` (and,
/// where it has one, `windows`): a directory and a link list no size, as
/// NTFS lists them. With no record, the times are 0 — a listing never had
/// them before the daemon sent them.
pub(crate) fn listed(
    is_dir: bool,
    link_kind: u8,
    len: u64,
    windows: Option<WindowsMetadata>,
) -> WindowsMetadata {
    let mut reported = windows.unwrap_or(WindowsMetadata {
        size: len,
        allocation_size: len,
        ..WindowsMetadata::default()
    });
    if is_dir || link_kind != 0 {
        reported.size = 0;
        reported.allocation_size = 0;
    }
    reported
}

/// The record a POSIX `stat` answer implies (see the module docs).
fn from_stat(stat: &StatData) -> WindowsMetadata {
    let blksize = if stat.st_blksize == 0 {
        4096
    } else {
        u64::from(stat.st_blksize)
    };
    let change = filetime(stat.st_ctime, stat.st_ctime_nsec);
    WindowsMetadata {
        size: stat.st_size,
        allocation_size: stat.st_size.div_ceil(blksize) * blksize,
        creation_time: change,
        last_access_time: filetime(stat.st_atime, stat.st_atime_nsec),
        last_write_time: filetime(stat.st_mtime, stat.st_mtime_nsec),
        change_time: change,
    }
}

/// POSIX seconds + nanoseconds as a `FILETIME` (100 ns since 1601-01-01).
fn filetime(secs: u64, nsec: u32) -> u64 {
    super::nt_hooks::unix_to_filetime_64(secs, nsec) as u64
}

/// A `FILETIME` as the `(dwLowDateTime, dwHighDateTime)` halves the Win32
/// structures keep it in.
pub(crate) fn filetime_halves(time: u64) -> (u32, u32) {
    (time as u32, (time >> 32) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(mode: u32, size: u64) -> StatData {
        StatData {
            st_dev: 1,
            st_ino: 2,
            st_mode: mode,
            st_nlink: 1,
            st_uid: 0,
            st_gid: 0,
            st_rdev: 0,
            st_size: size,
            st_blksize: 4096,
            st_blocks: 1,
            st_atime: 1,
            st_atime_nsec: 0,
            st_mtime: 2,
            st_mtime_nsec: 0,
            st_ctime: 3,
            st_ctime_nsec: 0,
        }
    }

    const RECORD: WindowsMetadata = WindowsMetadata {
        size: 9,
        allocation_size: 16,
        creation_time: 0x01dc_3700_0000_0001,
        last_access_time: 0x01dc_3700_0000_0002,
        last_write_time: 0x01dc_3700_0000_0003,
        change_time: 0x01dc_3700_0000_0004,
    };

    /// The regression this module exists for: a file the session wrote
    /// through its forwarded handle has a stale `stat` (the overlay's node
    /// never saw the write), and a query reports the file system's record.
    #[test]
    fn a_query_reports_the_daemons_record_over_its_stat() {
        assert_eq!(queried(&stat(0o100644, 0), Some(RECORD)), RECORD);
    }

    #[test]
    fn a_query_without_a_record_reports_what_stat_implies() {
        let reported = queried(&stat(0o100644, 5000), None);
        assert_eq!(reported.size, 5000);
        assert_eq!(
            reported.allocation_size, 8192,
            "rounded up to the block size"
        );
        assert_eq!(reported.last_write_time, filetime(2, 0));
        assert_eq!(reported.last_access_time, filetime(1, 0));
        assert_eq!(reported.change_time, filetime(3, 0));
    }

    #[test]
    fn a_link_reports_no_size() {
        let reported = queried(&stat(0o120777, 12), Some(RECORD));
        assert_eq!((reported.size, reported.allocation_size), (0, 0));
        assert_eq!(reported.last_write_time, RECORD.last_write_time);
    }

    /// The listing half of the regression: the entry's record wins over the
    /// overlay's `len`, times included (a listing used to report 0 for
    /// every time).
    #[test]
    fn a_listing_reports_the_daemons_record_over_its_len() {
        assert_eq!(listed(false, 0, 0, Some(RECORD)), RECORD);
        let without = listed(false, 0, 7, None);
        assert_eq!((without.size, without.allocation_size), (7, 7));
        assert_eq!(without.last_write_time, 0);
    }

    #[test]
    fn a_listed_directory_or_link_reports_no_size() {
        for (is_dir, link_kind) in [(true, 0), (false, 1), (true, 3)] {
            let reported = listed(is_dir, link_kind, 4096, Some(RECORD));
            assert_eq!((reported.size, reported.allocation_size), (0, 0));
            assert_eq!(reported.creation_time, RECORD.creation_time);
        }
    }

    #[test]
    fn filetime_halves_split_low_then_high() {
        assert_eq!(
            filetime_halves(0x0123_4567_89ab_cdef),
            (0x89ab_cdef, 0x0123_4567)
        );
    }
}
