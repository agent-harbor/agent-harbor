// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Making the setuid `fusermount3` reachable for an unprivileged FUSE mount.
//!
//! An unprivileged mount goes through the setuid `fusermount3` (or the older
//! `fusermount`) helper, which `fuser` runs **by name from `PATH`**
//! (<https://github.com/cberner/fuser/blob/master/src/mnt/fuse_pure.rs>,
//! `detect_fusermount_bin`). A process a supervisor starts may get a `PATH`
//! without it: the snapshots daemon's unit `PATH` carries zfs, btrfs and
//! coreutils only, and NixOS keeps the setuid wrapper in `/run/wrappers/bin`
//! (<https://nixos.org/manual/nixos/stable/options#opt-security.wrappers>).
//! Every unprivileged FUSE mount this crate makes, the host's main mount and
//! the branch view, calls [`ensure_fusermount_on_path`] first
//! (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "How the daemon resolves
//! its helper binaries", `fusermount3`).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The helper names `fuser` looks for, newest first.
const FUSERMOUNT_NAMES: [&str; 2] = ["fusermount3", "fusermount"];

/// Where a setuid `fusermount3` is installed when `PATH` does not say: the
/// NixOS wrapper directory first, then the FHS locations.
pub const STANDARD_FUSERMOUNT_DIRS: [&str; 4] =
    ["/run/wrappers/bin", "/usr/bin", "/bin", "/usr/local/bin"];

fn holds_fusermount(dir: &Path) -> bool {
    FUSERMOUNT_NAMES.iter().any(|name| dir.join(name).is_file())
}

/// The `PATH` an unprivileged mount needs, computed from the current one.
///
/// Returns `None` when `current` already finds a `fusermount3`/`fusermount`
/// (the caller's `PATH` is left untouched), or when none of `standard_dirs`
/// holds one either (nothing would help). Otherwise returns `current` with
/// the standard directories that do hold one prepended, in the given order.
pub fn path_with_fusermount<P: AsRef<Path>>(
    current: &OsStr,
    standard_dirs: &[P],
) -> Option<OsString> {
    if std::env::split_paths(current).any(|dir| holds_fusermount(&dir)) {
        return None;
    }
    let extra: Vec<PathBuf> = standard_dirs
        .iter()
        .map(|dir| dir.as_ref().to_path_buf())
        .filter(|dir| holds_fusermount(dir))
        .collect();
    if extra.is_empty() {
        return None;
    }
    std::env::join_paths(extra.into_iter().chain(std::env::split_paths(current))).ok()
}

/// Ensure this process's `PATH` finds `fusermount3` before an unprivileged
/// FUSE mount, prepending the [`STANDARD_FUSERMOUNT_DIRS`] that hold it when
/// `PATH` does not. Call it before `fuser::spawn_mount2` / `fuser::mount2`,
/// while the process is still single-threaded where possible, since it
/// changes the process environment.
pub fn ensure_fusermount_on_path() {
    let current = std::env::var_os("PATH").unwrap_or_default();
    if let Some(path) = path_with_fusermount(&current, &STANDARD_FUSERMOUNT_DIRS) {
        std::env::set_var("PATH", path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with(names: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for name in names {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        dir
    }

    #[test]
    fn a_path_that_finds_fusermount3_is_left_alone() {
        let on_path = dir_with(&["fusermount3"]);
        let standard = dir_with(&["fusermount3"]);
        let current = std::env::join_paths([on_path.path()]).unwrap();
        assert_eq!(path_with_fusermount(&current, &[standard.path()]), None);
    }

    #[test]
    fn the_legacy_fusermount_on_path_also_counts() {
        let on_path = dir_with(&["fusermount"]);
        let standard = dir_with(&["fusermount3"]);
        let current = std::env::join_paths([on_path.path()]).unwrap();
        assert_eq!(path_with_fusermount(&current, &[standard.path()]), None);
    }

    #[test]
    fn standard_dirs_holding_it_are_prepended_in_order() {
        let unit_path = dir_with(&["zfs"]);
        let empty = dir_with(&[]);
        let wrappers = dir_with(&["fusermount3"]);
        let usr_bin = dir_with(&["fusermount"]);
        let current = std::env::join_paths([unit_path.path()]).unwrap();
        let updated =
            path_with_fusermount(&current, &[empty.path(), wrappers.path(), usr_bin.path()])
                .expect("PATH lacking fusermount3 must be extended");
        let dirs: Vec<PathBuf> = std::env::split_paths(&updated).collect();
        assert_eq!(
            dirs,
            vec![
                wrappers.path().to_path_buf(),
                usr_bin.path().to_path_buf(),
                unit_path.path().to_path_buf()
            ],
            "only dirs holding the helper are added, ahead of the original PATH"
        );
    }

    #[test]
    fn an_empty_path_gains_the_standard_dir() {
        let wrappers = dir_with(&["fusermount3"]);
        let updated = path_with_fusermount(OsStr::new(""), &[wrappers.path()])
            .expect("empty PATH must be extended");
        assert!(
            std::env::split_paths(&updated).any(|dir| dir == wrappers.path()),
            "{updated:?}"
        );
    }

    #[test]
    fn nothing_changes_when_no_standard_dir_holds_it() {
        let unit_path = dir_with(&["zfs"]);
        let empty = dir_with(&[]);
        let current = std::env::join_paths([unit_path.path()]).unwrap();
        assert_eq!(path_with_fusermount(&current, &[empty.path()]), None);
    }
}
