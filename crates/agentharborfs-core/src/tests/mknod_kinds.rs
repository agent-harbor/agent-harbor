// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What `mknod` makes: an object of the file type its mode names, with the
//! permission bits its mode names.
//!
//! `mknod(path, mode, dev)` takes the file type from `mode & S_IFMT` and the
//! permissions from the rest of `mode`
//! (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/mknod.html>);
//! the FUSE adapter forwards its `MKNOD` to `FsCore::mknod`, and under
//! `/branches/<id>/` to `FsCore::mknod_in_branch`
//! (`specs/AgentHarborFS/AgentHarborFS-FUSE-Adapter.md` § "Operation
//! Mapping").

use super::*;
use crate::platform::{S_IFBLK, S_IFCHR, S_IFIFO, S_IFSOCK};
use std::path::Path;

/// `mknod` with `S_IFIFO` makes a FIFO, as `mkfifo` does, with the
/// permission bits the mode names.
///
/// Kills `vfs.rs: replace match guard t == platform::S_IFIFO with false in
/// FsCore::mknod`: a FIFO's mode matched no file type `mknod` makes, and the
/// call failed `Unsupported`.
#[test]
fn mknod_of_a_fifo_makes_a_fifo() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mknod(&pid, Path::new("/pipe"), S_IFIFO | 0o640, 0).expect("mknod S_IFIFO");
    core.mkfifo(&pid, Path::new("/made-by-mkfifo"), 0o640).expect("mkfifo");

    let pipe = core.getattr(&pid, Path::new("/pipe")).expect("getattr");
    assert_eq!(pipe.special_kind, Some(SpecialNodeKind::Fifo));
    assert!(!pipe.is_dir && !pipe.is_symlink);
    assert_eq!(pipe.mode_bits & 0o7777, 0o640);
    let fifo = core.getattr(&pid, Path::new("/made-by-mkfifo")).expect("getattr");
    assert_eq!(pipe.special_kind, fifo.special_kind);
    assert_eq!(pipe.mode_bits, fifo.mode_bits);
}

/// `mknod_in_branch` gives each special file it makes — FIFO, socket,
/// character and block device — the permission bits of its mode, and makes
/// it in the branch it names only.
///
/// Kills `vfs.rs: replace & with ^ in FsCore::mknod_in_branch`: the node's
/// mode was the requested one with every permission bit flipped.
#[test]
fn mknod_in_a_branch_gives_a_special_file_the_permissions_of_its_mode() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let snapshot = core.snapshot_create(None).expect("snapshot");
    let branch = core.branch_create_from_snapshot(snapshot, None).expect("branch");

    let cases = [
        ("/fifo", S_IFIFO | 0o640, 0, SpecialNodeKind::Fifo),
        ("/sock", S_IFSOCK | 0o600, 0, SpecialNodeKind::Socket),
        (
            "/chr",
            S_IFCHR | 0o620,
            0x0103,
            SpecialNodeKind::CharDevice { dev: 0x0103 },
        ),
        (
            "/blk",
            S_IFBLK | 0o660,
            0x0801,
            SpecialNodeKind::BlockDevice { dev: 0x0801 },
        ),
    ];
    for (path, mode, dev, kind) in cases {
        let path = Path::new(path);
        core.mknod_in_branch(branch, &pid, path, mode, dev)
            .unwrap_or_else(|e| panic!("mknod_in_branch {}: {e:?}", path.display()));
        let attrs = core
            .getattr_in_branch(branch, &pid, path)
            .unwrap_or_else(|e| panic!("getattr_in_branch {}: {e:?}", path.display()));
        assert_eq!(attrs.special_kind, Some(kind), "{}", path.display());
        assert_eq!(
            attrs.mode_bits & 0o7777,
            mode & 0o7777,
            "{}: permission bits",
            path.display()
        );
        let user = (
            attrs.mode_user.read,
            attrs.mode_user.write,
            attrs.mode_user.exec,
        );
        assert_eq!(user, (true, true, false), "{}: owner bits", path.display());
        assert!(
            matches!(core.getattr(&pid, path), Err(FsError::NotFound)),
            "{} is made in the branch named, not in the process's",
            path.display()
        );
    }
}
