// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `.` and `..` entries of a Windows directory listing: one rule for
//! every listing the AgentHarborFS stack serves on Windows — the WinFsp
//! adapter's `ReadDirectory` and the listings the interpose daemon serves the
//! interpose shim (`DirReadRequest::with_dot_entries`).
//!
//! `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2 asks a listing to
//! read as the host's. NTFS and ReFS list `.` and `..` first in every
//! directory but a volume's root, so a wildcard find of an empty directory
//! succeeds — which is how programs tell an empty directory from a missing
//! one (Git for Windows' "is the clone destination empty" check)
//! (<https://learn.microsoft.com/windows/win32/api/fileapi/nf-fileapi-findfirstfilew>).
//! Measured on this repository's Windows 11 host (2026-10-09), NTFS (`C:`)
//! and ReFS (`D:`, a Dev Drive) alike, with `NtQueryDirectoryFile` and
//! `FindFirstFileW`:
//!
//! * a directory that is not a volume root lists `.` and then `..` before
//!   every other entry (an entry named `!b.txt`, which sorts before `.`,
//!   included), on a scan that fills the buffer and one entry per call
//!   alike; a volume root lists neither ([`lists_dot_entries`]);
//! * `.` reports what an open of the directory reports — attributes, times,
//!   size 0 and its file id; NTFS reports the parent directory's for `..`,
//!   ReFS the directory's own again with file id 0 ([`DotDotRecord`]);
//! * a scan whose search pattern matches `.` lists both entries — `?` lists
//!   `..` too — and one that does not lists neither
//!   ([`pattern_lists_dot_entries`]); a pattern that is exactly `.` or `..`
//!   is refused `STATUS_OBJECT_NAME_INVALID`;
//! * the listing through the open of a removed directory still holds them.
//!
//! WinFsp's own sample file system lists them the same way, `.` with the
//! directory's file information and `..` with its parent's, the marker
//! after `.` resuming at `..` and the one after `..` at the first other
//! entry ([`resume_after`];
//! <https://github.com/winfsp/winfsp/blob/master/tst/memfs/memfs.cpp>,
//! `ReadDirectory`).

/// The entry naming the directory itself.
pub const DOT: &str = ".";
/// The entry naming the directory's parent.
pub const DOT_DOT: &str = "..";

/// Whether `name` is `.` or `..`.
pub fn is_dot_entry(name: &str) -> bool {
    name == DOT || name == DOT_DOT
}

/// Whether a listing of a directory holds `.` and `..`: every directory's
/// does but a volume root's.
pub fn lists_dot_entries(is_volume_root: bool) -> bool {
    !is_volume_root
}

/// What the `..` entry of a listing reports, by the host file system the
/// directory is on (measured; see the module documentation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DotDotRecord {
    /// The parent directory's record, as an open of the parent reports it
    /// (NTFS, and every other file system).
    Parent,
    /// The directory's own record — the `.` entry's — with file id 0
    /// (ReFS).
    DirectoryWithoutId,
}

impl DotDotRecord {
    /// The record `..` reports on a volume whose file system is named
    /// `file_system_name` (`GetVolumeInformationW`'s
    /// `lpFileSystemNameBuffer`).
    pub fn for_file_system(file_system_name: &str) -> Self {
        if file_system_name.eq_ignore_ascii_case("ReFS") {
            Self::DirectoryWithoutId
        } else {
            Self::Parent
        }
    }
}

/// Which part of a listing a reply that resumes after a marker carries: the
/// listing restarts (`marker == None`), resumes after `.` or `..`, or after
/// another entry ([`resume_after`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resume<'a> {
    /// The reply starts with `.`.
    pub dot: bool,
    /// The reply carries `..` (after `.` when that is carried too).
    pub dot_dot: bool,
    /// The other entries the reply carries next: those after this name in
    /// the listing's order, or all of them (`None`).
    pub after: Option<&'a str>,
}

/// Where a reply resumes a listing after `marker` — the name of the last
/// entry the previous reply carried, `None` from the start — when the
/// listing holds the dot entries (`with_dots`) ahead of its other entries.
pub fn resume_after(marker: Option<&str>, with_dots: bool) -> Resume<'_> {
    match marker {
        None => Resume {
            dot: with_dots,
            dot_dot: with_dots,
            after: None,
        },
        Some(DOT) if with_dots => Resume {
            dot: false,
            dot_dot: true,
            after: None,
        },
        Some(DOT_DOT) if with_dots => Resume {
            dot: false,
            dot_dot: false,
            after: None,
        },
        Some(name) => Resume {
            dot: false,
            dot_dot: false,
            after: Some(name),
        },
    }
}

/// Whether a scan with a search pattern lists `.` and `..`, given whether
/// the pattern matches the name `.` (`matches_dot`): both are listed exactly
/// when it does.
pub fn pattern_lists_dot_entries(matches_dot: bool) -> bool {
    matches_dot
}

/// Whether a search pattern is refused as a name: `.` and `..` spelled
/// exactly are, `STATUS_OBJECT_NAME_INVALID`.
pub fn pattern_is_invalid(pattern: &str) -> bool {
    is_dot_entry(pattern)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_volume_root_lists_no_dot_entries() {
        assert!(lists_dot_entries(false));
        assert!(!lists_dot_entries(true));
    }

    #[test]
    fn refs_reports_the_directory_itself_for_dot_dot() {
        assert_eq!(
            DotDotRecord::for_file_system("ReFS"),
            DotDotRecord::DirectoryWithoutId
        );
        assert_eq!(
            DotDotRecord::for_file_system("refs"),
            DotDotRecord::DirectoryWithoutId
        );
        assert_eq!(DotDotRecord::for_file_system("NTFS"), DotDotRecord::Parent);
        assert_eq!(DotDotRecord::for_file_system("FAT32"), DotDotRecord::Parent);
        assert_eq!(DotDotRecord::for_file_system(""), DotDotRecord::Parent);
    }

    #[test]
    fn a_listing_resumes_past_the_dot_entries_at_its_first_other_entry() {
        let all = Resume {
            dot: true,
            dot_dot: true,
            after: None,
        };
        assert_eq!(resume_after(None, true), all);
        assert_eq!(
            resume_after(Some("."), true),
            Resume {
                dot: false,
                dot_dot: true,
                after: None
            }
        );
        // `..` sorts after names such as `!b.txt`: resuming "after" it by
        // name would skip them.
        assert_eq!(
            resume_after(Some(".."), true),
            Resume {
                dot: false,
                dot_dot: false,
                after: None
            }
        );
        assert_eq!(
            resume_after(Some("a.txt"), true),
            Resume {
                dot: false,
                dot_dot: false,
                after: Some("a.txt")
            }
        );
    }

    #[test]
    fn a_listing_without_dot_entries_resumes_by_name_only() {
        assert_eq!(
            resume_after(None, false),
            Resume {
                dot: false,
                dot_dot: false,
                after: None
            }
        );
        // A root holds no `.` entry; a marker spelled so is an ordinary name.
        assert_eq!(
            resume_after(Some("."), false),
            Resume {
                dot: false,
                dot_dot: false,
                after: Some(".")
            }
        );
    }

    #[test]
    fn the_dot_entries_follow_whether_a_pattern_matches_dot() {
        assert!(pattern_lists_dot_entries(true));
        assert!(!pattern_lists_dot_entries(false));
        assert!(pattern_is_invalid("."));
        assert!(pattern_is_invalid(".."));
        assert!(!pattern_is_invalid("*"));
        assert!(!pattern_is_invalid(".*"));
        assert!(!pattern_is_invalid("..."));
    }

    #[test]
    fn only_dot_and_dot_dot_are_dot_entries() {
        assert!(is_dot_entry("."));
        assert!(is_dot_entry(".."));
        assert!(!is_dot_entry("..."));
        assert!(!is_dot_entry(".git"));
        assert!(!is_dot_entry(""));
    }
}
