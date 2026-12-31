// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The second pass over the snapshot directories
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.2).
//!
//! `ProcessManager::hide_snapshot_directories` covers them before the writable
//! areas are bound again and the configuration is sealed. A bind of a mount's
//! root made there shows that mount's snapshot directory without its cover,
//! so the directories of the finished mount table are looked at once more.
//! This pass also covers a directory that only the workload can reach, which
//! the first one leaves out.

use std::path::PathBuf;

use nix::sys::statfs::{TMPFS_MAGIC, statfs};

use super::zfs_snapshot_cover::cover_as_setup_or_workload;
use crate::Result;
use crate::error::Error;

/// Cover every snapshot directory in this view that has no cover, for a
/// workload that will run as `uid` and `gid`. Runs after the last bind of the
/// setup.
pub(super) fn cover_snapshot_dirs_shown_again(uid: u32, gid: u32) -> Result<()> {
    let table = std::fs::read_to_string("/proc/self/mountinfo")
        .map_err(|e| Error::Execution(format!("read the sandbox's mount table: {e}")))?;
    let dirs = sandbox_fs::mount_api::snapshot_dirs_of_mounts(&table);
    let covered = cover_uncovered(dirs, uid, gid)?;
    tracing::debug!(covered, "snapshot directories covered again");
    Ok(())
}

/// Put an empty read-only tmpfs on each of `dirs` that shows no tmpfs yet, and
/// return how many got one. The first pass's cover is a tmpfs, and may carry a
/// folder of the launch, so it stays as it is. A directory that does not
/// exist, or that neither this process nor the workload can reach, needs none.
fn cover_uncovered(mut dirs: Vec<PathBuf>, uid: u32, gid: u32) -> Result<usize> {
    dirs.retain(|dir| !statfs(dir).is_ok_and(|fs| fs.filesystem_type() == TMPFS_MAGIC));
    cover_as_setup_or_workload(dirs, uid, gid)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INNER_ENV: &str = "AH_TEST_SNAPSHOT_COVER_AGAIN";

    fn cover(dirs: &[PathBuf]) -> Result<usize> {
        let (uid, gid) = (nix::unistd::geteuid(), nix::unistd::getegid());
        cover_uncovered(dirs.to_vec(), uid.as_raw(), gid.as_raw())
    }

    /// A folder that refuses this process and belongs to the workload's user
    /// is not passed over: the user could open it later.
    #[test]
    fn a_closed_folder_of_the_workloads_user_is_not_passed_over() {
        use std::os::unix::fs::PermissionsExt as _;

        if nix::unistd::geteuid().is_root() {
            ci_skip_tracker::skip_void!("root may search every directory");
        }
        let home = tempfile::tempdir().expect("scratch folder");
        let snapshots = home.path().join(".snapshot");
        std::fs::create_dir(&snapshots).expect("snapshot directory");
        let mode = |mode| {
            std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(mode))
                .expect("change the mode");
        };
        mode(0o000);
        let covered = cover(std::slice::from_ref(&snapshots));
        mode(0o700);
        let said = covered.expect_err("refused").to_string();
        assert!(said.contains(".snapshot"), "{said}");
    }

    /// A single file bound from a dataset is in the mount table too, and has
    /// no snapshot directory. A link in the place of one is refused: it could
    /// lead to a directory this pass did not look at.
    #[test]
    fn a_mounted_file_has_no_snapshot_directory_and_a_link_is_refused() {
        let root = tempfile::tempdir().expect("scratch folder");
        let file = root.path().join("passwd");
        std::fs::write(&file, b"").expect("file");
        assert_eq!(cover(&[file.join(".zfs")]).expect("nothing to cover"), 0);

        let link = root.path().join(".zfs");
        std::os::unix::fs::symlink("/proc", &link).expect("link");
        let said = cover(&[link]).expect_err("refused").to_string();
        assert!(said.contains(".zfs"), "{said}");
    }

    /// In a mount namespace of its own: a covered directory that a later bind
    /// of its mount shows again is covered again, and one that is still
    /// covered keeps its cover. Ordinary directories stand in for the
    /// snapshot directories, and a tmpfs for the first pass's cover.
    #[test]
    fn a_directory_a_later_bind_shows_again_is_covered_again() {
        use nix::mount::{MsFlags, mount};

        if let Some(root) = std::env::var_os(INNER_ENV) {
            let root = PathBuf::from(root);
            let [shown, kept] = ["shown", "kept"].map(|name| root.join(name).join(".snapshot"));
            let dirs = [shown.clone(), kept.clone(), root.join("none/.snapshot")];
            for dir in [&shown, &kept] {
                mount(
                    Some("tmpfs"),
                    dir,
                    Some("tmpfs"),
                    MsFlags::empty(),
                    None::<&str>,
                )
                .expect("first cover");
            }
            std::fs::write(kept.join("carried"), b"carried").expect("a carried folder");
            assert!(!shown.join("marker").exists(), "the first cover hides");
            let mount_root = root.join("shown");
            mount(
                Some(&mount_root),
                &mount_root,
                None::<&str>,
                MsFlags::MS_BIND,
                None::<&str>,
            )
            .expect("a later bind");
            assert!(shown.join("marker").exists(), "the bind shows it again");

            assert_eq!(cover(&dirs).expect("second pass"), 1);
            assert_eq!(std::fs::read_dir(&shown).expect("list").count(), 0);
            let written = std::fs::write(shown.join("new"), b"").expect_err("read-only");
            assert_eq!(written.raw_os_error(), Some(nix::libc::EROFS));
            assert!(kept.join("carried").exists(), "a cover in place stays");
            assert_eq!(cover(&dirs).expect("third pass"), 0);
            return;
        }
        let in_namespace = |program: &std::ffi::OsStr| {
            let mut command = std::process::Command::new("unshare");
            command.args(["--user", "--map-root-user", "--mount", "--"]).arg(program);
            command
        };
        if !in_namespace("true".as_ref()).status().is_ok_and(|status| status.success()) {
            ci_skip_tracker::skip_void!("no `unshare` with user and mount namespaces here");
        }
        let root = tempfile::tempdir().expect("scratch folder");
        for name in ["shown", "kept"] {
            let dir = root.path().join(name).join(".snapshot");
            std::fs::create_dir_all(&dir).expect("snapshot directory");
            std::fs::write(dir.join("marker"), b"marker").expect("marker");
        }
        let test = std::env::current_exe().expect("test binary");
        let status = in_namespace(test.as_os_str())
            .args(["--exact", "--nocapture"])
            .arg(
                "process::snapshot_cover_again::tests::\
                 a_directory_a_later_bind_shows_again_is_covered_again",
            )
            .env(INNER_ENV, root.path())
            .status()
            .expect("run in a namespace");
        assert!(
            status.success(),
            "the test failed in its namespace: {status}"
        );
    }
}
