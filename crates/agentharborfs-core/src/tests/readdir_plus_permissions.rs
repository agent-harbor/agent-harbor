// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A listing with attributes ([`FsCore::readdir_plus`], what a FUSE
//! `READDIRPLUS` reply carries) reports each entry's permission bits as a
//! lookup of the entry ([`FsCore::getattr`]) does. The kernel caches the
//! attributes of a `READDIRPLUS` reply and answers later `stat(2)` calls and
//! access checks from them (<https://man7.org/linux/man-pages/man4/fuse.4.html>),
//! so a listing that reported other bits than a lookup would show `ls -l`
//! one mode and `stat` another, and could grant an access the mode denies.

use super::*;
use std::path::Path;

/// What the permission bits of `mode` grant its owner, its group and
/// everyone else, as POSIX defines them
/// (<https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sys_stat.h.html>).
fn granted(mode: u32) -> [FileMode; 3] {
    [6, 3, 0].map(|shift| FileMode {
        read: (mode >> shift) & 0o4 != 0,
        write: (mode >> shift) & 0o2 != 0,
        exec: (mode >> shift) & 0o1 != 0,
    })
}

/// What `attrs` reports the owner, the group and everyone else may do.
fn reported(attrs: &Attributes) -> [FileMode; 3] {
    [
        attrs.mode_user.clone(),
        attrs.mode_group.clone(),
        attrs.mode_other.clone(),
    ]
}

/// Every entry of a branch directory is listed with the permissions its
/// mode grants — the same `getattr` reports — and in particular a file
/// that others may not write is not listed as writable by them.
///
/// Kills `vfs.rs: replace & with | in FsCore::readdir_plus_upper_only`
/// (every entry listed as writable by others).
#[test]
fn readdir_plus_lists_the_permissions_each_entrys_mode_grants() {
    let core = super::test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let files = [
        ("private", 0o600),
        ("shared", 0o644),
        ("everyone", 0o666),
        ("tool", 0o751),
        ("open", 0o777),
    ];
    for (name, mode) in files {
        let path = format!("/{name}");
        let handle = core
            .create(&pid, Path::new(&path), &super::rw_create())
            .expect("create the file");
        core.close(&pid, handle).expect("close the file");
        core.set_mode(&pid, Path::new(&path), mode).expect("chmod the file");
    }
    core.mkdir(&pid, Path::new("/dir"), 0o755).expect("mkdir");

    let listed = core.readdir_plus(&pid, Path::new("/")).expect("readdir_plus /");
    for (name, mode) in files.into_iter().chain([("dir", 0o755)]) {
        let (_, attrs) = listed
            .iter()
            .find(|(entry, _)| entry.name == name)
            .unwrap_or_else(|| panic!("{name} is listed"));
        assert_eq!(
            reported(attrs),
            granted(mode),
            "the listing reports what mode {mode:o} of {name} grants"
        );
        let looked_up = core.getattr(&pid, Path::new(&format!("/{name}"))).expect("getattr");
        assert_eq!(
            reported(attrs),
            reported(&looked_up),
            "the listing and a lookup of {name} agree"
        );
    }
}
