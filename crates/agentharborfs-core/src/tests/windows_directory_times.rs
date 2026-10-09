// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The times of workspace directories the session has not changed, in
//! interpose mode (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2,
//! § 5.8 "File size and times"): an unchanged directory reports the host
//! directory's times — by name, and through the handle an open serves on its
//! copy in the backstore — and the session's own changes move them from
//! there, as on the host.
//!
//! Each test gives the host directory times of 2020, which nothing the
//! session does at the time of the test can produce, so a copy made with
//! the time of its making, or a time the session's work moved, is told from
//! the host's whatever the clock and the volume.

use super::windows_links::Session;
use crate::platform::{O_CREAT, O_DIRECTORY, O_EXCL, O_RDONLY, O_WRONLY};
use crate::win_host_object::{self, Times};
use std::path::Path;

/// 2020-01-01T00:00:00Z as a `FILETIME`, and three later instants: four
/// distinct times no step of a test can give an object.
const OLD: Times = Times {
    creation: 132_223_104_000_000_000,
    last_access: 132_223_104_010_000_000,
    last_write: 132_223_104_020_000_000,
    change: 132_223_104_030_000_000,
};

/// Give the host object at `path` the times [`OLD`].
fn age(path: &Path) {
    win_host_object::set_times(path, OLD).expect("give the host object old times");
}

/// The times an open of the host object at `path` reports.
fn times(path: &Path) -> Times {
    win_host_object::query(path).expect("host object").times()
}

/// `times` without the last-access time, which a reader of the host object
/// may move.
fn written(times: Times) -> [u64; 3] {
    [times.creation, times.last_write, times.change]
}

/// The times the session reports for `path` by name: the record a listing
/// and `GetFileAttributesExW` report, and the host object
/// `NtQueryInformationByName` is answered from.
fn by_name(s: &Session, path: &Path) -> (Times, Times) {
    let record = s.core.interposed_object_metadata(&s.pid, path).expect("record");
    let queried = s
        .core
        .queried_by_name(&s.pid, path)
        .expect("query by name")
        .host_object
        .expect("an object to answer from");
    (
        Times {
            creation: record.creation_time,
            last_access: record.last_access_time,
            last_write: record.last_write_time,
            change: record.change_time,
        },
        times(&queried),
    )
}

/// The workspace root is opened on its copy in the backstore — the
/// backstore root, made with the session — and that copy has the host
/// root's times, as every directory's copy has its host directory's; a
/// query of the root by name reports them too, and once the session makes
/// something in the root, the times that made move, by name as by handle.
/// Until 2026-10-09 an open of the root reported the times the backstore
/// root was made with, while a query of it by name reported the host
/// root's, and a create in the root moved only the former.
#[test]
fn the_workspace_root_reports_the_host_roots_times_until_the_session_changes_it() {
    let s = Session::new_prepared(None, age);
    let root = s.ws.path();
    let served = s.open(root, O_RDONLY).expect("open the root").path;
    assert_ne!(served, root, "the root is opened on its copy");
    assert_eq!(
        times(&served),
        OLD,
        "an open of the root reports the host root's times"
    );
    assert_eq!(
        by_name(&s, root),
        (OLD, OLD),
        "and so does a query of it by name"
    );

    s.open(&s.ws("made.txt"), O_WRONLY | O_CREAT).expect("create in the root");
    let changed = times(&served);
    assert_eq!(changed.creation, OLD.creation);
    assert_ne!(
        changed.last_write, OLD.last_write,
        "a create in the root moved its write time"
    );
    assert_ne!(changed.change, OLD.change, "and its change time");
    assert_eq!(
        by_name(&s, root),
        (changed, changed),
        "a query by name reports what the open does"
    );
    assert_eq!(
        written(times(root)),
        written(OLD),
        "the host root is untouched"
    );
}

/// A file or directory made in a directory the session has not opened
/// moves that directory's times from the host directory's, as on the host,
/// where making an entry in a directory sets its write and change times:
/// the directory's copy is made with the host directory's times before the
/// new object is made in it. Copying the directory up leaves the times of
/// the directory above it — the root's copy here — as they were. Until
/// 2026-10-09 the copy was made anew for the create and given the host
/// directory's times only after the new object was in it, when its node was
/// registered, so the directory reported the host's times as if nothing had
/// been made in it.
#[test]
fn a_create_in_a_directory_the_session_has_not_opened_moves_its_times_from_the_hosts() {
    for (what, name, flags) in [
        ("a file", "new.txt", O_WRONLY | O_CREAT),
        ("a directory", "newdir", O_CREAT | O_EXCL | O_DIRECTORY),
    ] {
        let s = Session::new_prepared(None, |ws| age(&ws.join("tdir")));
        let root_copy = s.open(s.ws.path(), O_RDONLY).expect("open the root").path;
        let root_before = times(&root_copy);
        let made = s.open(&s.ws("tdir").join(name), flags).expect("create").path;
        let copy = made.parent().expect("the directory's copy");
        let changed = times(copy);
        assert_eq!(
            changed.creation, OLD.creation,
            "{what}: the copy is the host directory's"
        );
        assert_ne!(
            changed.last_write, OLD.last_write,
            "{what}: making it moved the directory's write time"
        );
        assert_ne!(changed.change, OLD.change, "{what}: and its change time");
        assert_eq!(
            by_name(&s, &s.ws("tdir")),
            (changed, changed),
            "{what}: a query by name reports what an open of the directory does"
        );
        assert_eq!(
            times(&root_copy),
            root_before,
            "{what}: copying the directory up left the root's times"
        );
        assert_eq!(
            written(times(&s.ws("tdir"))),
            written(OLD),
            "{what}: the host directory is untouched"
        );
    }
}

/// Opening a directory again, and opening and making things in a directory
/// inside it, leave its times as the copy-up gave them — the host
/// directory's — as they leave the host directory's on the host: none of
/// them is a change to it, nor a listing of it. Until 2026-10-09 every open
/// of a directory, and every create in one, asked the file system to create
/// its copy and the copies above it again (`std::fs::create_dir_all`), and
/// on NTFS with last-access updates on an attempt to create a name a
/// directory already holds moves that directory's last-access time, so the
/// directories above the one the session worked in reported a last access
/// the host never recorded. Only such a volume can tell (the suite's temp
/// root on NTFS, `fsutil behavior query disablelastaccess` 0 or 2); on ReFS
/// this passes either way.
#[test]
fn opens_and_creates_below_a_directory_leave_its_times() {
    let s = Session::new_prepared(None, |ws| {
        std::fs::create_dir(ws.join("tdir").join("sub")).expect("tdir/sub");
        age(&ws.join("tdir"));
    });
    let sub = s.ws("tdir").join("sub");
    let sub_copy = s.open(&sub, O_RDONLY).expect("open tdir/sub").path;
    let copy = sub_copy.parent().expect("tdir's copy").to_path_buf();
    assert_eq!(
        times(&copy),
        OLD,
        "the copy-up gave tdir's copy the host's times"
    );

    s.open(&sub, O_RDONLY).expect("open tdir/sub again");
    s.open(&s.ws("tdir"), O_RDONLY).expect("open tdir");
    s.open(&s.ws("tdir"), O_RDONLY).expect("open tdir again");
    s.open(&sub.join("late.txt"), O_WRONLY | O_CREAT)
        .expect("create tdir/sub/late.txt");
    s.open(&sub.join("later"), O_CREAT | O_EXCL | O_DIRECTORY)
        .expect("mkdir tdir/sub/later");
    s.open(&sub.join("later").join("x.txt"), O_WRONLY | O_CREAT)
        .expect("create below that");
    assert_eq!(
        times(&copy),
        OLD,
        "nothing the session did changed or listed tdir"
    );
    assert_eq!(by_name(&s, &s.ws("tdir")), (OLD, OLD));
}
