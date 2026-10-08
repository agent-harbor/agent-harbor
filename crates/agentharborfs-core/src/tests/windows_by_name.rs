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
