// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which component of a path that names nothing a lookup stopped at.
//!
//! Windows tells a missing *name* — the last component is not there:
//! `STATUS_OBJECT_NAME_NOT_FOUND`, `ERROR_FILE_NOT_FOUND` — from a missing
//! *path* — a component before it is not there, or is not a directory:
//! `STATUS_OBJECT_PATH_NOT_FOUND`, `ERROR_PATH_NOT_FOUND`
//! (<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile>),
//! and `mkdir -p`, build scripts and runtimes branch on the difference.
//! POSIX answers `ENOENT` (or `ENOTDIR`) for both, which is what FsCore's
//! operations report; [`FsCore::missing_component`] is how the Windows
//! interpose daemon and the WinFsp adapter recover the distinction
//! (`Local-Sandboxing-on-Windows.md` § 1.2). Until 2026-10-06 they did not,
//! and every workspace name below a missing directory was reported as a
//! missing name
//! (issue `2026-10-06-listing-a-missing-workspace-directory-reports-file-not-found-not-path-not-found`, fixed in `9d939c3f7f`).
//!
//! The rule is judged in the session's own view: a directory the session
//! removed is missing even though the host still has it, one it made is
//! there although the host never had it.

use super::windows_links::Session;
use super::*;
use std::path::Path;

/// An interpose session over a workspace holding `rd/file.txt`,
/// `rd/two/one.txt` and `rd/kept/`, in which `rd/two` has been removed
/// (its file, then itself) and `rd/made/` and `rd/made.txt` created.
fn session() -> Session {
    let s = Session::new();
    std::fs::create_dir_all(s.ws.path().join("rd/two")).expect("rd/two");
    std::fs::create_dir_all(s.ws.path().join("rd/kept")).expect("rd/kept");
    std::fs::write(s.ws.path().join("rd/file.txt"), "FILE").expect("rd/file.txt");
    std::fs::write(s.ws.path().join("rd/two/one.txt"), "ONE").expect("rd/two/one.txt");

    s.core.unlink(&s.pid, &s.ws("rd/two/one.txt")).expect("unlink rd/two/one.txt");
    s.core.rmdir(&s.pid, &s.ws("rd/two")).expect("rmdir rd/two");
    s.core.mkdir(&s.pid, &s.ws("rd/made"), 0o755).expect("mkdir rd/made");
    let made = s
        .open(
            &s.ws("rd/made.txt"),
            crate::platform::O_WRONLY | crate::platform::O_CREAT,
        )
        .expect("create rd/made.txt");
    std::fs::write(&made.path, "MADE").expect("write rd/made.txt");
    s
}

/// `missing_component` of `rel` under the workspace, after checking that
/// `rel` really names nothing in the session.
fn missing(s: &Session, rel: &str) -> MissingComponent {
    let path = s.ws(rel);
    assert!(
        matches!(
            s.core.lstat(&s.pid, &path),
            Err(FsError::NotFound | FsError::NotADirectory)
        ),
        "{rel} must name nothing in the session"
    );
    s.core.missing_component(&s.pid, &path)
}

#[test]
fn a_missing_last_component_is_a_missing_name() {
    let s = session();
    for rel in [
        "never",              // at the workspace root
        "rd/never",           // in a directory of the host's
        "rd/kept/never.txt",  // in an empty directory of the host's
        "rd/two",             // a directory the session removed
        "rd/made/never.txt",  // in a directory the session made
        "rd/never/../absent", // `..` is resolved before the rule applies
    ] {
        assert_eq!(missing(&s, rel), MissingComponent::Name, "{rel}");
    }
}

#[test]
fn a_missing_directory_on_the_way_is_a_missing_path() {
    let s = session();
    for rel in [
        "never/x.txt",
        "rd/never/x.txt",
        "rd/never/deeper/x.txt",
        // The host still has `rd/two/one.txt`; the session removed both.
        "rd/two/one.txt",
        "rd/two/x/y",
        "rd/made/gone/x.txt",
    ] {
        assert_eq!(missing(&s, rel), MissingComponent::Directory, "{rel}");
    }
}

#[test]
fn a_file_on_the_way_is_a_missing_path() {
    let s = session();
    for rel in [
        "rd/file.txt/x",   // a file of the host's
        "rd/file.txt/x/y", // and below it
        "rd/made.txt/x",   // a file the session made
    ] {
        assert_eq!(missing(&s, rel), MissingComponent::Directory, "{rel}");
    }
}

#[test]
fn outside_the_workspace_the_host_decides() {
    let s = session();
    let out = s.out.path();
    assert_eq!(
        s.core.missing_component(&s.pid, &out.join("never.txt")),
        MissingComponent::Name
    );
    assert_eq!(
        s.core.missing_component(&s.pid, &out.join("never/x.txt")),
        MissingComponent::Directory
    );
    assert_eq!(
        s.core.missing_component(&s.pid, &out.join("outside.txt/x")),
        MissingComponent::Directory
    );
}

#[test]
fn a_branch_path_is_judged_in_that_branch() {
    // The WinFsp adapter's `\branches\<id>\…` names, over a plain overlay.
    let temp = tempfile::TempDir::new().expect("tempdir");
    let lower = temp.path().join("lower");
    std::fs::create_dir_all(lower.join("rd/two")).expect("lower rd/two");
    std::fs::write(lower.join("rd/file.txt"), "FILE").expect("lower rd/file.txt");
    std::fs::create_dir_all(temp.path().join("backstore")).expect("backstore");
    let core = test_core_with_overlay(&temp);
    let pid = core.register_process(1000, 1000, 0, 0);
    let snapshot = core.snapshot_create(None).expect("snapshot");
    let branch = core.branch_create_from_snapshot(snapshot, None).expect("branch");
    core.mkdir_in_branch(branch, &pid, Path::new("/made"), 0o755)
        .expect("mkdir /made");

    let at = |p: &str| core.missing_component_in_branch(branch, &pid, Path::new(p));
    assert_eq!(at("/rd/never"), MissingComponent::Name);
    assert_eq!(at("/made/never.txt"), MissingComponent::Name);
    assert_eq!(at("/never"), MissingComponent::Name);
    assert_eq!(at("/rd/never/x.txt"), MissingComponent::Directory);
    assert_eq!(at("/made/gone/x.txt"), MissingComponent::Directory);
    assert_eq!(at("/rd/file.txt/x"), MissingComponent::Directory);
}

#[test]
fn a_create_below_a_missing_directory_makes_nothing() {
    use crate::platform::{O_CREAT, O_WRONLY};
    let s = session();
    // Until 2026-10-06 a create in a directory of the session's own made
    // the missing directories in the backstore and succeeded.
    for rel in [
        "rd/made/gone/x.txt",
        "rd/never/x.txt",
        "rd/two/again.txt",
        "rd/file.txt/x",
    ] {
        let created = s.open(&s.ws(rel), O_WRONLY | O_CREAT);
        assert!(
            matches!(created, Err(FsError::NotFound | FsError::NotADirectory)),
            "{rel}: {created:?}"
        );
        assert_eq!(
            s.core.missing_component(&s.pid, &s.ws(rel)),
            MissingComponent::Directory,
            "{rel}"
        );
    }
    for dir in ["rd/made/gone", "rd/never", "rd/two"] {
        assert!(
            matches!(s.core.lstat(&s.pid, &s.ws(dir)), Err(FsError::NotFound)),
            "{dir} was made by a create below it"
        );
    }
    // Where the directory is there, a create still makes the name.
    s.open(&s.ws("rd/made/new.txt"), O_WRONLY | O_CREAT).expect("create in rd/made");
    s.open(&s.ws("rd/kept/new.txt"), O_WRONLY | O_CREAT).expect("create in rd/kept");
}

#[test]
fn listing_a_file_is_not_a_directory() {
    // `FindFirstFileW("<file>\*")` answers `ERROR_DIRECTORY` on the host; the
    // daemon's answer comes from here. A file of the lower layer used to fail
    // as an I/O error (`ERROR_IO_DEVICE`).
    let s = session();
    for rel in ["rd/file.txt", "rd/made.txt"] {
        let listed = s.core.opendir(&s.pid, &s.ws(rel));
        assert!(
            matches!(listed, Err(FsError::NotADirectory)),
            "{rel}: {listed:?}"
        );
    }
}
