// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mount-table lookup shared by the commands that report which filesystem a
//! path lives on (`ah health` and `ah agent fs status`).
//!
//! Both commands previously carried their own copy of this logic — `ah health`
//! had a working-but-subtly-wrong implementation and `ah agent fs status` had a
//! hardcoded `"unknown"` placeholder. They now share this module.
//!
//! On Linux the mount table is `/proc/self/mounts`, whose format is documented
//! in `proc(5)` (<https://man7.org/linux/man-pages/man5/proc.5.html>) and
//! mirrors `fstab(5)`: whitespace-separated `device mountpoint fstype options
//! dump pass`. Fields are octal-escaped by the kernel, so a mount point
//! containing a space appears as `\040` — see `mangle()` in the kernel's
//! `fs/proc_namespace.c`. Other platforms return `None`; callers already treat
//! the information as optional. The parser functions are therefore compiled only
//! on Linux, where `detect_mount` reads the table, and in test builds, whose
//! unit tests exercise them on every platform.

use std::path::{Path, PathBuf};

/// One entry of the platform mount table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MountEntry {
    /// Absolute path the filesystem is mounted at.
    pub(crate) mount_point: PathBuf,
    /// Filesystem type as the kernel reports it (`zfs`, `ext4`, `tmpfs`, ...).
    pub(crate) fs_type: String,
}

/// Decode the octal escapes the kernel applies to mount-table fields.
///
/// `/proc/self/mounts` is whitespace-separated, so the kernel escapes any byte
/// that would break that framing as `\` followed by three octal digits.
#[cfg(any(target_os = "linux", test))]
fn unescape_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = String::with_capacity(field.len());
    let mut i = 0;
    while i < bytes.len() {
        // An escape is exactly a backslash plus three octal digits; anything
        // else that merely starts with a backslash is a literal backslash.
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let digits = &field[i + 1..i + 4];
            if let Ok(value) = u8::from_str_radix(digits, 8) {
                out.push(value as char);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

/// Parse a Linux-style mount table.
///
/// Split out from the file read so the selection logic can be unit-tested
/// without depending on the host's real mount layout.
#[cfg(any(target_os = "linux", test))]
fn parse_mount_table(contents: &str) -> Vec<MountEntry> {
    contents
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            // Field 0 is the device, which we do not use.
            let _device = fields.next()?;
            let mount_point = fields.next()?;
            let fs_type = fields.next()?;
            Some(MountEntry {
                mount_point: PathBuf::from(unescape_mount_field(mount_point)),
                fs_type: unescape_mount_field(fs_type),
            })
        })
        .collect()
}

/// Pick the entry whose mount point is the closest ancestor of `path`.
///
/// The comparison is per path *component*, not textual. A textual prefix test
/// is wrong: `/home/zaharyother` starts with the string `/home/zahary` but
/// lives on a different filesystem, and because the bogus match is longer than
/// the real `/home` mount it would win the longest-prefix contest and report
/// the wrong filesystem type.
///
/// `path` must already be canonical; symlinked or relative input cannot be
/// attributed to a mount point reliably.
#[cfg(any(target_os = "linux", test))]
fn select_mount<'a>(entries: &'a [MountEntry], path: &Path) -> Option<&'a MountEntry> {
    entries
        .iter()
        .filter(|entry| path.starts_with(&entry.mount_point))
        // Deepest mount point wins: `/home/zahary` is more specific than `/`.
        // On a tie (duplicate mount points, e.g. a bind mount over the same
        // directory) the later entry wins, matching the kernel's own
        // "last mount shadows earlier ones" semantics.
        .max_by_key(|entry| entry.mount_point.components().count())
}

/// Look up the mount entry backing `path`, or `None` when it cannot be
/// determined (unsupported platform, unreadable mount table, or a path that
/// cannot be canonicalized because it does not exist).
pub(crate) fn detect_mount(path: &Path) -> Option<MountEntry> {
    #[cfg(target_os = "linux")]
    {
        // Canonicalize once, not once per mount-table line: the mount table has
        // hundreds of entries on a typical NixOS host.
        let canonical = path.canonicalize().ok()?;
        let contents = std::fs::read_to_string("/proc/self/mounts").ok()?;
        let entries = parse_mount_table(&contents);
        select_mount(&entries, &canonical).cloned()
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        None
    }
}

/// Filesystem type backing `path` (`zfs`, `ext4`, ...), when it can be
/// determined.
pub(crate) fn detect_filesystem_type(path: &Path) -> Option<String> {
    detect_mount(path).map(|entry| entry.fs_type)
}

/// Mount point backing `path`, when it can be determined.
pub(crate) fn detect_mount_point(path: &Path) -> Option<String> {
    detect_mount(path).map(|entry| entry.mount_point.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Vec<MountEntry> {
        parse_mount_table(
            "rpool/root / zfs rw,relatime 0 0\n\
             none /home tmpfs rw 0 0\n\
             rpool/userdata/home/zahary /home/zahary zfs rw 0 0\n",
        )
    }

    /// A path that merely shares a textual prefix with a deeper mount point
    /// must NOT be attributed to it. This is the bug the two former copies of
    /// this logic had: `starts_with` on the rendered string matched
    /// `/home/zaharyother` against the `/home/zahary` mount and reported `zfs`
    /// for a path that is really on the `/home` tmpfs.
    #[test]
    #[serial_test::parallel(env)]
    fn sibling_sharing_a_textual_prefix_is_not_attributed_to_the_deeper_mount() {
        let entries = table();
        let selected =
            select_mount(&entries, Path::new("/home/zaharyother/repo")).expect("a mount matches");
        assert_eq!(
            selected.mount_point,
            PathBuf::from("/home"),
            "expected the /home mount, got {:?}",
            selected.mount_point
        );
        assert_eq!(selected.fs_type, "tmpfs");
    }

    /// The genuinely-nested path still resolves to the deepest mount.
    #[test]
    #[serial_test::parallel(env)]
    fn deepest_matching_mount_point_wins() {
        let entries = table();
        let selected =
            select_mount(&entries, Path::new("/home/zahary/ah/repo")).expect("a mount matches");
        assert_eq!(selected.mount_point, PathBuf::from("/home/zahary"));
        assert_eq!(selected.fs_type, "zfs");
    }

    /// An exact match on the mount point itself resolves to that mount.
    #[test]
    #[serial_test::parallel(env)]
    fn exact_mount_point_resolves_to_its_own_entry() {
        let entries = table();
        let selected = select_mount(&entries, Path::new("/home/zahary")).expect("a mount matches");
        assert_eq!(selected.mount_point, PathBuf::from("/home/zahary"));
    }

    /// Everything falls back to the root mount rather than returning nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn unrelated_path_falls_back_to_the_root_mount() {
        let entries = table();
        let selected =
            select_mount(&entries, Path::new("/var/lib/thing")).expect("a mount matches");
        assert_eq!(selected.mount_point, PathBuf::from("/"));
        assert_eq!(selected.fs_type, "zfs");
    }

    /// The kernel escapes spaces as `\040`; an unescaped table would split the
    /// mount point across two fields and mis-parse the filesystem type.
    #[test]
    #[serial_test::parallel(env)]
    fn octal_escaped_mount_points_are_decoded() {
        let entries = parse_mount_table("none /mnt/my\\040disk ext4 rw 0 0\n");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].mount_point, PathBuf::from("/mnt/my disk"));
        assert_eq!(entries[0].fs_type, "ext4");
        let selected = select_mount(&entries, Path::new("/mnt/my disk/project"))
            .expect("escaped mount point matches");
        assert_eq!(selected.fs_type, "ext4");
    }

    /// Short or truncated lines must be skipped rather than panicking.
    #[test]
    #[serial_test::parallel(env)]
    fn malformed_lines_are_skipped() {
        let entries =
            parse_mount_table("\nbroken\ndevice /only-two-fields\nnone /ok ext4 rw 0 0\n");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].mount_point, PathBuf::from("/ok"));
    }

    /// On Linux the repository path must resolve to a real filesystem type;
    /// the former `ah agent fs status` placeholder always said "unknown".
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn current_directory_resolves_to_a_real_filesystem_type() {
        let cwd = std::env::current_dir().expect("cwd is readable");
        let fs_type = detect_filesystem_type(&cwd).expect("a filesystem type is detectable");
        assert!(
            !fs_type.is_empty() && fs_type != "unknown",
            "expected a concrete filesystem type, got {fs_type:?}"
        );
        let mount_point = detect_mount_point(&cwd).expect("a mount point is detectable");
        assert!(
            cwd.canonicalize().expect("cwd canonicalizes").starts_with(&mount_point),
            "mount point {mount_point:?} is not an ancestor of {cwd:?}"
        );
    }
}
