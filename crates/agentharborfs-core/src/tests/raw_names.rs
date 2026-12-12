// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A name given as bytes names one entry, and an entry is listed by its
//! name.
//!
//! The by-id entry points take a name as the bytes FSKit's `FSFileName`
//! holds (`create_child_by_id`, `getattr_child_by_id_name`,
//! `resolve_child_id_by_id_name`; `AgentHarborFS-FsKit-Adapter.md`, "names
//! … the adapter passes those bytes to the core unchanged"), and
//! `readdir_plus_raw` lists names as bytes. A directory keys its entries by
//! `String`: a UTF-8 name is its own key, as the path entry points key it,
//! and any other name has a key that no UTF-8 name has.
//!
//! Until 2026-12-12 a name that is not UTF-8 was keyed by its
//! percent-encoding alone, which is itself a UTF-8 name: `b"\xff"` and
//! `"%FF"` were one entry. Whichever was made first refused the other
//! (`AlreadyExists`), and a lookup of `%FF`, by id or by path, found the
//! `\xff` file. A listing reported the name a `user.agentharborfs.rawname`
//! extended attribute held, which a rename did not change and any process
//! could set. And path resolution dropped a component that is not UTF-8:
//! `/d/\xff/f` was `/d/f`.

use super::*;
use crate::error::FsResult;
use std::path::Path;

/// A core with the directory `/d`, the process that made it, and the
/// branch and node id the by-id entry points name `/d` by.
struct Dir {
    core: FsCore,
    pid: PID,
    branch: BranchId,
    id: u64,
}

impl Dir {
    fn new() -> Self {
        let core = test_core();
        let pid = core.register_process(1000, 1000, 0, 0);
        core.mkdir(&pid, Path::new("/d"), 0o755).expect("mkdir /d");
        let (id, _) = core.resolve_path_public(&pid, Path::new("/d")).expect("resolve /d");
        let branch = core.branch_for_process(&pid);
        Dir {
            core,
            pid,
            branch,
            id,
        }
    }

    fn create(&self, name: &[u8]) -> FsResult<u64> {
        self.core.create_child_by_id(self.branch, self.id, name, 0, 0o644)
    }

    fn resolve(&self, name: &[u8]) -> FsResult<u64> {
        self.core.resolve_child_id_by_id_name(self.branch, self.id, name)
    }

    /// `/d`'s entries as `readdir_plus_raw` names them, sorted.
    fn listed(&self) -> Vec<Vec<u8>> {
        let mut names: Vec<Vec<u8>> = self
            .core
            .readdir_plus_raw(&self.pid, Path::new("/d"))
            .expect("list /d")
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        names.sort();
        names
    }
}

fn sorted(mut names: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    names.sort();
    names
}

/// A name that is not UTF-8, and its percent-encoding spelled as a UTF-8
/// name: one key each until 2026-12-12.
const COLLIDING_PAIRS: [(&[u8], &[u8]); 3] = [
    (b"\xff", b"%FF"),
    (b"a\x80b.txt", b"a%80b.txt"),
    (b"fo\x80o", b"fo%80o"),
];

#[test]
fn a_name_that_is_not_utf8_and_its_percent_spelling_are_two_entries() {
    for (raw, spelled) in COLLIDING_PAIRS {
        for (first, second) in [(raw, spelled), (spelled, raw)] {
            let d = Dir::new();
            let first_id = d.create(first).expect("create the first name");
            let second_id = d.create(second).unwrap_or_else(|e| {
                panic!("create {second:?} beside {first:?}: {e:?}");
            });
            assert_ne!(first_id, second_id, "{first:?} and {second:?}");
            assert_eq!(d.resolve(first).expect("resolve"), first_id);
            assert_eq!(d.resolve(second).expect("resolve"), second_id);
            for name in [first, second] {
                d.core
                    .getattr_child_by_id_name(d.branch, d.id, name)
                    .unwrap_or_else(|e| panic!("getattr {name:?}: {e:?}"));
            }
            assert_eq!(d.listed(), sorted(vec![raw.to_vec(), spelled.to_vec()]));
        }
    }
}

/// Every byte that is not UTF-8 on its own, as a name, beside its `%XX`
/// spelling: 256 names, 256 entries, each listed by its own name.
#[test]
fn every_single_byte_name_that_is_not_utf8_has_its_own_entry() {
    let d = Dir::new();
    let mut names = Vec::new();
    for byte in 0x80u8..=0xFF {
        let raw = vec![byte];
        let spelled = format!("%{byte:02X}").into_bytes();
        for name in [raw, spelled] {
            d.create(&name).unwrap_or_else(|e| panic!("create {name:?}: {e:?}"));
            names.push(name);
        }
    }
    let ids: std::collections::HashSet<u64> =
        names.iter().map(|name| d.resolve(name).expect("resolve")).collect();
    assert_eq!(ids.len(), names.len());
    assert_eq!(d.listed(), sorted(names));
}

/// A lookup of the percent spelling, by id or by path, does not find the
/// name that is not UTF-8, nor the other way round.
#[test]
fn the_percent_spelling_does_not_find_the_name_that_is_not_utf8() {
    let d = Dir::new();
    d.create(b"\xff").expect("create \\xff");
    assert!(matches!(d.resolve(b"%FF"), Err(FsError::NotFound)));
    assert!(matches!(
        d.core.getattr_child_by_id_name(d.branch, d.id, b"%FF"),
        Err(FsError::NotFound)
    ));
    assert!(matches!(
        d.core.getattr(&d.pid, Path::new("/d/%FF")),
        Err(FsError::NotFound)
    ));

    // A file the path entry points made as `%FF` is found by that name
    // through the by-id entry points, and not as `\xff`.
    let d = Dir::new();
    let handle = d.core.create(&d.pid, Path::new("/d/%FF"), &rw_create()).expect("create");
    d.core.close(&d.pid, handle).expect("close");
    let (by_path, _) = d.core.resolve_path_public(&d.pid, Path::new("/d/%FF")).expect("resolve");
    assert_eq!(d.resolve(b"%FF").expect("resolve %FF"), by_path);
    assert!(matches!(d.resolve(b"\xff"), Err(FsError::NotFound)));
    assert!(matches!(d.create(b"%FF"), Err(FsError::AlreadyExists)));
    d.create(b"\xff").expect("\\xff is another name");
}

/// A name no directory entry can have is refused with `InvalidArgument`
/// (`EINVAL`, as the FSKit adapter's spec asks of a value the core refuses),
/// and nothing is made: the empty name, `.` and `..`, and names holding
/// `/` or NUL (POSIX: a filename is made of any bytes but those two).
#[test]
fn a_name_no_entry_can_have_is_refused() {
    let d = Dir::new();
    for name in [
        b"".as_slice(),
        b".",
        b"..",
        b"a/b",
        b"/",
        b"a\0b",
        b"\0",
        b"\xff/x",
        b"\xff\0",
    ] {
        let created = d.create(name);
        assert!(
            matches!(created, Err(FsError::InvalidArgument)),
            "create {name:?}: {created:?}"
        );
        assert!(matches!(d.resolve(name), Err(FsError::InvalidArgument)));
    }
    assert!(d.listed().is_empty());
}

/// A listing names an entry by the name it has: after a rename, by the new
/// one, and whatever its extended attributes say.
#[test]
fn a_listing_names_each_entry_by_its_own_name() {
    let d = Dir::new();
    d.create(b"old").expect("create old");
    d.core.rename(&d.pid, Path::new("/d/old"), Path::new("/d/new")).expect("rename");
    assert_eq!(d.listed(), [b"new".to_vec()]);
    // The old name is free, and the listing has one entry of each name.
    d.create(b"old").expect("create old again");
    assert_eq!(d.listed(), [b"new".to_vec(), b"old".to_vec()]);

    // An attribute a process sets does not rename the entry in a listing.
    d.core
        .xattr_set(
            &d.pid,
            Path::new("/d/new"),
            "user.agentharborfs.rawname",
            b"old",
        )
        .expect("setxattr");
    assert_eq!(d.listed(), [b"new".to_vec(), b"old".to_vec()]);
}

/// A path names an entry by each of its components' bytes: one that is not
/// UTF-8 names the entry with that name, as the by-id entry points key it,
/// and no other.
///
/// Until 2026-12-12 path resolution dropped such a component: `/d/<0xff>`
/// named `/d`, and `/d/<0xff>/f` named `/d/f`, which an unlink of it
/// removed. The FUSE adapter builds the path of a lookup from the name's
/// bytes as the kernel gives them.
#[cfg(unix)]
#[test]
fn a_path_names_an_entry_by_the_bytes_of_each_component() {
    use std::os::unix::ffi::OsStrExt;
    let raw = |bytes: &[u8]| std::path::PathBuf::from(std::ffi::OsStr::from_bytes(bytes));
    let d = Dir::new();
    let opts = OpenOptions {
        read: true,
        write: true,
        create: true,
        ..Default::default()
    };
    let handle = d.core.create(&d.pid, Path::new("/d/f"), &opts).expect("create /d/f");
    d.core.close(&d.pid, handle).expect("close");

    let found = d.core.getattr(&d.pid, &raw(b"/d/\xff"));
    assert!(
        matches!(found, Err(FsError::NotFound)),
        "/d/\\xff: {found:?}"
    );
    let found = d.core.getattr(&d.pid, &raw(b"/d/\xff/f"));
    assert!(
        matches!(found, Err(FsError::NotFound)),
        "/d/\\xff/f: {found:?}"
    );
    let removed = d.core.unlink(&d.pid, &raw(b"/d/\xff/f"));
    assert!(
        matches!(removed, Err(FsError::NotFound)),
        "unlink /d/\\xff/f: {removed:?}"
    );
    assert!(
        d.core.getattr(&d.pid, Path::new("/d/f")).is_ok(),
        "/d/f is gone"
    );

    // The entry of that name, made by id, is the one the path names.
    let id = d.create(b"\xff").expect("create \\xff by id");
    let (by_path, _) = d.core.resolve_path_public(&d.pid, &raw(b"/d/\xff")).expect("resolve");
    assert_eq!(by_path, id);
}
