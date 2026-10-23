// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the branch removed stays removed on every route.
//!
//! A deletion in the workspace is a change in the branch: a file deleted or
//! a directory removed there is gone for every call the session makes,
//! while the host workspace — the branch's lower layer — keeps it
//! (`specs/AgentHarborFS/AgentHarborFS.md` § "Copy-up Triggers & Whiteouts";
//! `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2). The branch
//! records the removal of a lower object as a whiteout, and every route that
//! looks for the lower object must honour it.
//!
//! Until 2026-10-07 the Windows interpose open
//! (`FsCore::fd_open_windows_resolve_target`, which serves `CreateFileW`,
//! `NtCreateFile`, `NtOpenFile` and `NtQueryAttributesFile` on both Windows
//! transports) asked the lower layer for a name the branch has no node for
//! without looking at the whiteouts. A removed lower directory or deleted
//! lower file was found there and copied up again, so the open succeeded, a
//! second `RemoveDirectoryW` / `DeleteFileW` succeeded, and an exclusive
//! create (`CREATE_NEW`, `FILE_CREATE`) failed `ERROR_FILE_EXISTS` /
//! `STATUS_OBJECT_NAME_COLLISION`, though stat and listings said the name was
//! gone (issue `2026-10-06-opening-a-removed-workspace-directory-brings-it-back`, fixed in `edbb6283a3`).
//! On the host each of those calls fails with "not found", and the exclusive
//! create makes a new object.

use super::windows_links::Session;
use super::*;
use crate::MissingComponent;
use crate::platform::{O_CREAT, O_DIRECTORY, O_EXCL, O_RDONLY, O_TRUNC, O_WRONLY};
use std::path::Path;

/// The lower layer: `rd/two/{one,two}.txt` (a directory to remove),
/// `rd/lf.txt` (a file to delete) and `rd/spare.txt`.
fn session() -> Session {
    let s = Session::new();
    std::fs::create_dir_all(s.ws("rd/two")).expect("lower directory");
    for (file, content) in [
        ("rd/two/one.txt", "ONE"),
        ("rd/two/two.txt", "TWO"),
        ("rd/lf.txt", "LOWER"),
        ("rd/spare.txt", "SPARE"),
    ] {
        std::fs::write(s.ws(file), content).expect("lower file");
    }
    s
}

/// What an open answers: `created`/`existing`, or the error's variant.
fn open_outcome(s: &Session, path: &Path, flags: u32) -> String {
    match s.open(path, flags) {
        Ok(target) if target.created == Some(true) => "created".to_string(),
        Ok(_) => "existing".to_string(),
        Err(e) => format!("{e:?}"),
    }
}

fn names(s: &Session, dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = s
        .core
        .readdir_plus(&s.pid, dir)
        .unwrap_or_else(|e| panic!("list {}: {e:?}", dir.display()))
        .into_iter()
        .map(|(entry, _)| entry.name)
        .collect();
    names.sort();
    names
}

/// Every open of a removed name that does not create says it is not there,
/// and leaves nothing behind for a later call to find.
fn assert_opens_find_nothing(s: &Session, path: &Path, what: &str) {
    for (flags, label) in [
        (O_RDONLY, "read"),
        (O_RDONLY | O_DIRECTORY, "directory"),
        (O_WRONLY, "write"),
    ] {
        assert_eq!(
            open_outcome(s, path, flags),
            "NotFound",
            "{what}: a {label} open of the removed name"
        );
    }
    assert!(
        matches!(s.core.stat(&s.pid, path), Err(FsError::NotFound)),
        "{what}: stat after the opens"
    );
}

#[test]
fn a_removed_lower_directory_is_not_opened_again() {
    // Opened before its removal (the open copies a lower directory up as an
    // empty directory in the backstore and registers a node) and not.
    for opened_before in [false, true] {
        let s = session();
        let what = format!("opened before the removal: {opened_before}");
        let two = s.ws("rd/two");
        s.core.unlink(&s.pid, &s.ws("rd/two/one.txt")).expect("unlink");
        s.core.unlink(&s.pid, &s.ws("rd/two/two.txt")).expect("unlink");
        if opened_before {
            assert_eq!(open_outcome(&s, &two, O_RDONLY | O_DIRECTORY), "existing");
        }
        s.core.rmdir(&s.pid, &two).expect("the emptied directory is removed");

        assert_opens_find_nothing(&s, &two, &what);
        assert!(
            !names(&s, &s.ws("rd")).contains(&"two".to_string()),
            "{what}"
        );
        // A second removal finds nothing to remove.
        assert!(
            matches!(s.core.rmdir(&s.pid, &two), Err(FsError::NotFound)),
            "{what}: second rmdir"
        );
        // Nothing can be made below it: the directory on the way is missing.
        let child = s.ws("rd/two/new.txt");
        assert_eq!(
            open_outcome(&s, &child, O_WRONLY | O_CREAT | O_TRUNC),
            "NotFound",
            "{what}: a create below the removed directory"
        );
        assert_eq!(
            s.core.missing_component(&s.pid, &child),
            MissingComponent::Directory,
            "{what}"
        );
        assert!(
            !s.bs("rd/two").exists(),
            "{what}: the backstore copy is back"
        );

        // An exclusive create makes the name again: a new, empty directory.
        assert_eq!(
            open_outcome(&s, &two, O_RDONLY | O_CREAT | O_EXCL | O_DIRECTORY),
            "created",
            "{what}: an exclusive create of the removed name"
        );
        assert!(
            names(&s, &two).is_empty(),
            "{what}: the new directory is empty"
        );
        assert!(
            names(&s, &s.ws("rd")).contains(&"two".to_string()),
            "{what}"
        );
        assert_eq!(open_outcome(&s, &two, O_RDONLY | O_DIRECTORY), "existing");
        // The host keeps its directory.
        assert!(s.ws("rd/two/one.txt").is_file(), "{what}");
    }
}

#[test]
fn a_removed_lower_directory_can_be_made_a_file() {
    let s = session();
    let two = s.ws("rd/two");
    s.core.unlink(&s.pid, &s.ws("rd/two/one.txt")).expect("unlink");
    s.core.unlink(&s.pid, &s.ws("rd/two/two.txt")).expect("unlink");
    s.core.rmdir(&s.pid, &two).expect("rmdir");

    let target = s
        .open(&two, O_WRONLY | O_CREAT | O_EXCL)
        .expect("CREATE_NEW of the removed name");
    assert_eq!(target.created, Some(true));
    std::fs::write(&target.path, "NEW").expect("write the new file");
    let stat = s.core.stat(&s.pid, &two).expect("stat the new file");
    assert_ne!(
        stat.st_mode & crate::platform::S_IFMT,
        crate::platform::S_IFDIR,
        "the name is a file now"
    );
    assert!(names(&s, &s.ws("rd")).contains(&"two".to_string()));
}

#[test]
fn a_deleted_lower_file_is_not_opened_again() {
    let s = session();
    let lf = s.ws("rd/lf.txt");
    s.core.unlink(&s.pid, &lf).expect("unlink the lower file");

    assert_opens_find_nothing(&s, &lf, "deleted lower file");
    assert!(!names(&s, &s.ws("rd")).contains(&"lf.txt".to_string()));
    assert!(matches!(s.core.unlink(&s.pid, &lf), Err(FsError::NotFound)));

    // Made again it is a new, empty file — never the host's content.
    let target = s
        .open(&lf, O_WRONLY | O_CREAT | O_EXCL)
        .expect("CREATE_NEW of the deleted name");
    assert_eq!(target.created, Some(true));
    assert_eq!(std::fs::read_to_string(&target.path).expect("read"), "");
    assert_eq!(open_outcome(&s, &lf, O_RDONLY), "existing");
    assert!(names(&s, &s.ws("rd")).contains(&"lf.txt".to_string()));
    assert_eq!(
        std::fs::read_to_string(s.ws("rd/lf.txt")).expect("host"),
        "LOWER"
    );
}

#[test]
fn a_removed_session_directory_is_not_opened_again() {
    let s = session();
    let made = s.ws("rd/made");
    assert_eq!(
        open_outcome(&s, &made, O_RDONLY | O_CREAT | O_EXCL | O_DIRECTORY),
        "created"
    );
    s.core.rmdir(&s.pid, &made).expect("rmdir the session's directory");

    assert_opens_find_nothing(&s, &made, "removed session directory");
    assert!(!names(&s, &s.ws("rd")).contains(&"made".to_string()));
    assert!(matches!(
        s.core.rmdir(&s.pid, &made),
        Err(FsError::NotFound)
    ));
    assert_eq!(
        open_outcome(&s, &made, O_RDONLY | O_CREAT | O_EXCL | O_DIRECTORY),
        "created"
    );
    assert!(!s.ws("rd/made").exists(), "nothing reached the host");
}
