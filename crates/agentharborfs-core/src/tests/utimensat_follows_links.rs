// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `utimensat(2)` sets the times of the object a path names: through a
//! symbolic link, its target's, unless `AT_SYMLINK_NOFOLLOW` asks for the
//! link's own
//! (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/futimens.html>).
//! `touch file-through-link` changes the file, `touch -h link` the link.

use super::*;
use agentharborfs_proto::messages::TimespecData;
use std::path::Path;

/// `(atime, mtime)` as a `utimensat` call names them, in whole seconds.
fn times(atime: u64, mtime: u64) -> Option<(TimespecData, TimespecData)> {
    let spec = |tv_sec| TimespecData { tv_sec, tv_nsec: 0 };
    Some((spec(atime), spec(mtime)))
}

/// The `(atime, mtime)` seconds `path` reports itself (a link: the link's).
fn reported(core: &FsCore, pid: &PID, path: &str) -> (i64, i64) {
    let attrs = core.getattr(pid, Path::new(path)).expect("getattr");
    (attrs.times.atime, attrs.times.mtime)
}

/// Without flags the times reach the link's target and leave the link as it
/// was; with `AT_SYMLINK_NOFOLLOW` they reach the link and leave the target.
///
/// Kills `vfs.rs: replace & with | in FsCore::utimensat` (every call taken
/// as `AT_SYMLINK_NOFOLLOW`).
#[test]
fn utimensat_sets_the_targets_times_through_a_link_unless_told_not_to_follow() {
    let core = super::test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let handle = core
        .create(&pid, Path::new("/target.txt"), &super::rw_create())
        .expect("create the target");
    core.close(&pid, handle).expect("close the target");
    core.symlink(&pid, "target.txt", Path::new("/link")).expect("symlink");
    assert!(core.getattr(&pid, Path::new("/link")).expect("getattr link").is_symlink);
    let link_before = reported(&core, &pid, "/link");

    core.utimensat(
        &pid,
        Path::new("/link"),
        times(1_000_000_000, 1_000_000_100),
        0,
    )
    .expect("utimensat through the link");
    assert_eq!(
        reported(&core, &pid, "/target.txt"),
        (1_000_000_000, 1_000_000_100),
        "the target takes the times"
    );
    assert_eq!(
        reported(&core, &pid, "/link"),
        link_before,
        "the link keeps its times"
    );

    core.utimensat(
        &pid,
        Path::new("/link"),
        times(1_100_000_000, 1_100_000_100),
        crate::platform::AT_SYMLINK_NOFOLLOW,
    )
    .expect("utimensat on the link itself");
    assert_eq!(
        reported(&core, &pid, "/link"),
        (1_100_000_000, 1_100_000_100),
        "the link takes the times"
    );
    assert_eq!(
        reported(&core, &pid, "/target.txt"),
        (1_000_000_000, 1_000_000_100),
        "the target keeps its times"
    );
}
