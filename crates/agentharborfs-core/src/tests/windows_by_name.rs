// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Queries by name (`NtQueryInformationByName`, under
//! `GetFileInformationByName` and CPython ≥ 3.12's `os.stat`;
//! `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2 "A query by
//! name"): which host object [`FsCore::queried_by_name`] names for a path —
//! the lower layer's object until the session changes it, its copy in the
//! backstore after, the host's own outside the workspace — with the
//! overlay's identity, and that nothing is copied up by asking; and that
//! [`win_host_object::query_by_name`] is the host's answer.

use super::windows_links::Session;
use crate::error::FsError;
use crate::platform::{O_CREAT, O_TRUNC, O_WRONLY};
use crate::win_host_object;
use std::path::Path;

/// `FileStatInformation` and its reply's size.
const FILE_STAT_INFORMATION: u32 = 68;
const FILE_STAT_SIZE: usize = 72;

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn host_index(path: &Path) -> u64 {
    win_host_object::query(path).expect("host object").file_index
}

/// The host's by-name answer is the object's: its file index, size and
/// attributes, as a handle query of it reports them; a missing name is
/// `STATUS_OBJECT_NAME_NOT_FOUND` and a missing directory on the way
/// `STATUS_OBJECT_PATH_NOT_FOUND`.
#[test]
fn the_hosts_query_by_name_reports_the_object() {
    let s = Session::new();
    let file = s.ws("tfile.txt");
    let host = win_host_object::query(&file).expect("host object");
    let reply = win_host_object::query_by_name(&file, FILE_STAT_INFORMATION, FILE_STAT_SIZE)
        .expect("query by name");
    assert_eq!(reply.len(), FILE_STAT_SIZE);
    assert_eq!(u64_at(&reply, 0), host.file_index, "FileId");
    assert_eq!(u64_at(&reply, 48), host.size, "EndOfFile");
    assert_eq!(u64_at(&reply, 24), host.last_write_time, "LastWriteTime");
    assert_eq!(
        u32::from_le_bytes(reply[56..60].try_into().unwrap()),
        host.attributes
    );
    assert_eq!(
        win_host_object::query_by_name(&s.ws("nope.txt"), FILE_STAT_INFORMATION, FILE_STAT_SIZE),
        Err(0xC000_0034_u32 as i32)
    );
    assert_eq!(
        win_host_object::query_by_name(
            &s.ws(r"nodir\x.txt"),
            FILE_STAT_INFORMATION,
            FILE_STAT_SIZE
        ),
        Err(0xC000_003A_u32 as i32)
    );
}

/// An object the session has not changed is read from the lower layer —
/// the host's object, so every field of the answer is the host's — and
/// asking copies nothing up; once an open has copied it, from its copy,
/// with the identity it kept.
#[test]
fn an_unchanged_object_is_the_hosts_and_a_changed_one_its_copy() {
    let s = Session::new();
    for name in ["tfile.txt", "tdir", r"tdir\inner.txt"] {
        let path = s.ws(name);
        let queried = s.core.queried_by_name(&s.pid, &path).expect("by name");
        assert_eq!(
            queried.host_object.as_deref(),
            Some(path.as_path()),
            "{name}"
        );
        assert_eq!(queried.file_index, host_index(&path), "{name}");
        assert!(
            std::fs::symlink_metadata(s.bs(name)).is_err(),
            "asking about {name} copied it up"
        );
    }

    let copy = s.open(&s.ws("tfile.txt"), O_WRONLY).expect("open").path;
    std::fs::write(&copy, "CHANGED BY THE SESSION").expect("write the copy");
    let queried = s.core.queried_by_name(&s.pid, &s.ws("tfile.txt")).expect("by name");
    assert_eq!(queried.host_object.as_deref(), Some(copy.as_path()));
    assert_eq!(
        queried.file_index,
        host_index(&s.ws("tfile.txt")),
        "a copied-up object keeps the host object's identity"
    );
    let reply = win_host_object::query_by_name(&copy, FILE_STAT_INFORMATION, FILE_STAT_SIZE)
        .expect("query of the copy");
    assert_eq!(u64_at(&reply, 48), "CHANGED BY THE SESSION".len() as u64);
}

/// A file the session created is its backstore file, with an identity of
/// the branch's own; a file it deleted is not found, as by a path query;
/// the volume object is the backstore root.
#[test]
fn a_created_object_is_its_backstore_file_and_a_deleted_one_is_not_found() {
    let s = Session::new();
    let new = s.open(&s.ws("new.txt"), O_WRONLY | O_CREAT | O_TRUNC).expect("create").path;
    let queried = s.core.queried_by_name(&s.pid, &s.ws("new.txt")).expect("by name");
    assert_eq!(queried.host_object.as_deref(), Some(new.as_path()));
    assert_ne!(
        queried.file_index & crate::ObjectIdentity::NODE_INDEX_TAG,
        0
    );
    assert_eq!(queried.volume_object.as_deref(), s.bs("x").parent());

    s.core.unlink(&s.pid, &s.ws("tfile.txt")).expect("delete");
    assert!(matches!(
        s.core.queried_by_name(&s.pid, &s.ws("tfile.txt")),
        Err(FsError::NotFound)
    ));
    assert!(s.ws("tfile.txt").exists(), "the host file stays");
    assert!(matches!(
        s.core.queried_by_name(&s.pid, &s.ws("nope.txt")),
        Err(FsError::NotFound)
    ));
}

/// A directory made in the branch is read from its backstore directory,
/// which the query makes if nothing has yet — as an open of it does — so
/// the answer by name and a handle's are about one object.
#[test]
fn a_directory_made_in_the_branch_is_its_backstore_directory() {
    let s = Session::new();
    s.core.mkdir(&s.pid, &s.ws("made"), 0o755).expect("mkdir");
    let copy = s.bs("made");
    let _ = std::fs::remove_dir(&copy);
    let queried = s.core.queried_by_name(&s.pid, &s.ws("made")).expect("by name");
    assert_eq!(queried.host_object.as_deref(), Some(copy.as_path()));
    assert!(copy.is_dir(), "the backstore directory is made");
    let opened = s.open(
        &s.ws("made"),
        crate::platform::O_RDONLY | crate::platform::O_DIRECTORY,
    );
    assert_eq!(opened.expect("open").path, copy, "a handle is served on it");
    assert!(!s.ws("made").exists(), "nothing reaches the host");
}

/// Outside the workspace the object is the host's own, with no overlay
/// identity: the host's is reported.
#[test]
fn an_object_outside_the_workspace_is_the_hosts_own() {
    let s = Session::new();
    let outside = s.out.path().join("outside.txt");
    let queried = s.core.queried_by_name(&s.pid, &outside).expect("by name");
    assert_eq!(queried.host_object.as_deref(), Some(outside.as_path()));
    assert_eq!(queried.file_index, 0);
}

/// A query through a handle answers for the handle's object whatever becomes
/// of its name — the WinFsp adapter asks it of its own handle on an object a
/// program holds open (`agentharborfs_proto::handle_query`): its answer is
/// the query by name's while the object has its name; after a rename it is
/// still the object's, with only its change time moved (ReFS) — the name is
/// someone else's, and another object made there answers by name — and
/// after a delete with POSIX semantics took the name, the object's with no
/// link left, where by name nothing is found.
#[test]
fn a_query_through_a_handle_answers_for_its_object_once_its_name_is_gone() {
    use std::os::windows::io::AsHandle;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("held.txt");
    let moved = dir.path().join("held.moved");
    std::fs::write(&path, b"HELD").expect("seed");
    // `std` shares read, write and delete, as the adapter's handles do.
    let held = std::fs::File::open(&path).expect("open");
    let ask = || {
        win_host_object::query_handle_class(held.as_handle(), FILE_STAT_INFORMATION, FILE_STAT_SIZE)
            .expect("query through the handle")
    };
    let named = ask();
    assert_eq!(named.len(), FILE_STAT_SIZE);
    let by_name = win_host_object::query_by_name(&path, FILE_STAT_INFORMATION, FILE_STAT_SIZE)
        .expect("query by name");
    assert_eq!(named, by_name, "while it has its name, the query by name's");
    let links = |reply: &[u8]| u32::from_le_bytes(reply[64..68].try_into().unwrap());
    assert_eq!(links(&named), 1);

    // Renamed, and another object made at the name.
    std::fs::rename(&path, &moved).expect("rename");
    std::fs::write(&path, b"ANOTHER OBJECT").expect("replace");
    let renamed = ask();
    // A rename leaves every field but `ChangeTime` (bytes 32..40), which
    // ReFS moves.
    assert_eq!(renamed[..32], named[..32], "identity and times");
    assert_eq!(renamed[40..], named[40..], "sizes, attributes, links");
    let other = win_host_object::query_by_name(&path, FILE_STAT_INFORMATION, FILE_STAT_SIZE)
        .expect("the other object");
    assert_ne!(
        u64_at(&other, 0),
        u64_at(&named, 0),
        "by name: another object"
    );

    // Its name taken by a delete with POSIX semantics (`DeleteFileW`'s
    // first try on Windows 10 1709 and later).
    std::fs::remove_file(&moved).expect("delete");
    assert!(
        win_host_object::query_by_name(&moved, FILE_STAT_INFORMATION, FILE_STAT_SIZE).is_err(),
        "by name, nothing"
    );
    let deleted = ask();
    assert_eq!(u64_at(&deleted, 0), u64_at(&named, 0), "the same object");
    assert_eq!(u64_at(&deleted, 48), 4, "its data");
    assert_eq!(links(&deleted), 0, "no link left, as the host reports");

    // A class the host refuses is its status.
    assert_eq!(
        win_host_object::query_handle_class(held.as_handle(), FILE_STAT_INFORMATION, 8),
        Err(0xC000_0004_u32 as i32),
        "STATUS_INFO_LENGTH_MISMATCH"
    );
}
