// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Removing a directory the overlay's lower layer provides.
//!
//! A directory is removed only when it is empty, and in a branch "empty"
//! means empty **in the session's own view**: the lower layer's entries that
//! the branch has not deleted (whited out), plus the entries the branch has
//! created. POSIX `rmdir(2)` fails `ENOTEMPTY` otherwise
//! (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/rmdir.html>),
//! and Windows' `RemoveDirectoryW` fails `ERROR_DIR_NOT_EMPTY` (145)
//! (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-removedirectoryw>);
//! `Local-Sandboxing-on-Windows.md` § 1.2 asks the sandbox to answer as the
//! host does. Until 2026-10-06 `FsCore::rmdir` whited out a directory that
//! only the lower layer had without looking inside it, so removing a
//! non-empty workspace directory succeeded and its whole subtree vanished
//! from the session; and a branch directory over a lower one was judged by
//! the branch's own children alone.
//!
//! The rule is the core's, so it is pinned here on every platform and on both
//! configurations that reach it: a plain overlay (the FUSE, FSKit and WinFsp
//! adapters' `rmdir` and the branch-explicit `rmdir_in_branch`) and the
//! interpose session (the Windows, Linux and macOS interpose daemons'
//! `Rmdir`/`Remove`/`Unlinkat`, and so `RemoveDirectoryW`).

use super::windows_links::Session;
use super::*;
use crate::error::FsResult;
use crate::platform::{O_CREAT, O_TRUNC, O_WRONLY};
use std::path::{Path, PathBuf};

/// The lower layer every case starts from:
///
/// ```text
/// full/a.txt  full/sub/inner.txt   — a tree
/// two/one.txt two/two.txt          — files only
/// mixed/low.txt                    — gets a branch entry beside it
/// empty/                           — empty on the host already
/// ```
fn lower_tree(lower: &Path) {
    for dir in ["full/sub", "two", "mixed", "empty"] {
        std::fs::create_dir_all(lower.join(dir)).expect("lower directory");
    }
    for (file, content) in [
        ("full/a.txt", "A"),
        ("full/sub/inner.txt", "INNER"),
        ("two/one.txt", "ONE"),
        ("two/two.txt", "TWO"),
        ("mixed/low.txt", "LOW"),
    ] {
        std::fs::write(lower.join(file), content).expect("lower file");
    }
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

// ── A plain overlay: `FsCore::rmdir` ─────────────────────────────────────

struct Overlay {
    _temp: tempfile::TempDir,
    lower: PathBuf,
    core: FsCore,
    pid: PID,
}

impl Overlay {
    fn new() -> Self {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let lower = temp.path().join("lower");
        lower_tree(&lower);
        std::fs::create_dir_all(temp.path().join("backstore")).expect("backstore");
        let core = test_core_with_overlay(&temp);
        let pid = core.register_process(1000, 1000, 0, 0);
        Overlay {
            _temp: temp,
            lower,
            core,
            pid,
        }
    }

    fn list(&self, dir: &str) -> Vec<String> {
        sorted(
            self.core
                .readdir_plus(&self.pid, dir.as_ref())
                .unwrap_or_else(|e| panic!("list {dir}: {e:?}"))
                .into_iter()
                .map(|(entry, _)| entry.name)
                .collect(),
        )
    }

    fn rmdir(&self, dir: &str) -> FsResult<()> {
        self.core.rmdir(&self.pid, dir.as_ref())
    }

    fn unlink(&self, file: &str) {
        self.core
            .unlink(&self.pid, file.as_ref())
            .unwrap_or_else(|e| panic!("unlink {file}: {e:?}"));
    }

    fn create(&self, file: &str) {
        let h = self.core.create(&self.pid, file.as_ref(), &rw_create()).expect("create");
        self.core.write(&self.pid, h, 0, b"NEW").expect("write");
        self.core.close(&self.pid, h).expect("close");
    }

    fn exists(&self, path: &str) -> bool {
        match self.core.getattr(&self.pid, path.as_ref()) {
            Ok(_) => true,
            Err(FsError::NotFound) => false,
            Err(e) => panic!("getattr {path}: {e:?}"),
        }
    }
}

#[test]
fn a_lower_directory_with_entries_is_not_removed() {
    let o = Overlay::new();

    assert!(matches!(o.rmdir("/full"), Err(FsError::DirectoryNotEmpty)));
    assert!(matches!(
        o.rmdir("/full/sub"),
        Err(FsError::DirectoryNotEmpty)
    ));
    assert!(matches!(o.rmdir("/two"), Err(FsError::DirectoryNotEmpty)));

    // Nothing vanished from the session's view.
    assert!(o.exists("/full") && o.exists("/full/sub/inner.txt"));
    assert_eq!(o.list("/full"), ["a.txt", "sub"]);
    assert_eq!(o.list("/full/sub"), ["inner.txt"]);
    assert_eq!(o.list("/two"), ["one.txt", "two.txt"]);
    assert!(o.list("/").contains(&"full".to_string()));
    // And nothing reached the host.
    assert!(o.lower.join("full/sub/inner.txt").exists());
}

#[test]
fn a_lower_directory_whose_entries_were_all_removed_is_removed() {
    let o = Overlay::new();

    o.unlink("/two/one.txt");
    assert!(matches!(o.rmdir("/two"), Err(FsError::DirectoryNotEmpty)));
    o.unlink("/two/two.txt");
    assert!(o.list("/two").is_empty());
    o.rmdir("/two").expect("an emptied lower directory is removed");
    assert!(!o.exists("/two"));
    assert!(!o.list("/").contains(&"two".to_string()));

    // A tree, bottom up, as `rm -r` removes it.
    o.unlink("/full/sub/inner.txt");
    o.rmdir("/full/sub").expect("emptied subdirectory");
    assert!(matches!(o.rmdir("/full"), Err(FsError::DirectoryNotEmpty)));
    o.unlink("/full/a.txt");
    o.rmdir("/full").expect("emptied tree");
    assert!(!o.exists("/full") && !o.exists("/full/a.txt"));

    // An empty lower directory always was removable.
    o.rmdir("/empty").expect("empty lower directory");
    assert!(!o.exists("/empty"));

    // The host keeps all of it.
    assert!(o.lower.join("full/sub/inner.txt").exists());
    assert!(o.lower.join("two/two.txt").exists());
    assert!(o.lower.join("empty").is_dir());
}

#[test]
fn a_directory_with_lower_and_branch_entries_is_removed_only_when_both_are_gone() {
    let o = Overlay::new();
    o.create("/mixed/new.txt");
    assert_eq!(o.list("/mixed"), ["low.txt", "new.txt"]);

    assert!(matches!(o.rmdir("/mixed"), Err(FsError::DirectoryNotEmpty)));
    // The branch's own entry gone, the lower one is still there.
    o.unlink("/mixed/new.txt");
    assert!(matches!(o.rmdir("/mixed"), Err(FsError::DirectoryNotEmpty)));
    assert_eq!(o.list("/mixed"), ["low.txt"]);

    o.unlink("/mixed/low.txt");
    o.rmdir("/mixed").expect("both kinds of entry gone");
    // Removed for good: the lower directory does not come back.
    assert!(!o.exists("/mixed"));
    assert!(!o.list("/").contains(&"mixed".to_string()));

    // Made again, it is a new, empty directory.
    o.core.mkdir(&o.pid, "/mixed".as_ref(), 0o755).expect("mkdir");
    assert!(o.list("/mixed").is_empty());
    o.rmdir("/mixed").expect("the new directory is empty");
}

#[test]
fn a_directory_with_only_a_branch_entry_left_is_not_removed() {
    let o = Overlay::new();
    o.create("/mixed/new.txt");
    o.unlink("/mixed/low.txt");
    assert!(matches!(o.rmdir("/mixed"), Err(FsError::DirectoryNotEmpty)));
    assert_eq!(o.list("/mixed"), ["new.txt"]);
}

// ── The branch-explicit entry point: `FsCore::rmdir_in_branch` ───────────
//
// The FUSE, FSKit (FFI) and WinFsp adapters serve a branch's own directory
// (`/.branches/<id>/…`) through the `*_in_branch` calls.

#[test]
fn rmdir_in_branch_counts_the_lower_entries_of_a_branch_directory() {
    let o = Overlay::new();
    let snapshot = o.core.snapshot_create(None).expect("snapshot");
    let branch = o.core.branch_create_from_snapshot(snapshot, None).expect("branch");
    let p = Path::new;

    // A branch directory node over the lower `mixed` with no children of its
    // own, while `low.txt` is in the branch's view. (The branch-explicit
    // calls do not reach into a lower-only directory — `create_in_branch`
    // under `mixed` is `NotFound` — so the node is made directly.)
    o.core.mkdir_in_branch(branch, &o.pid, p("/mixed"), 0o755).expect("mkdir");
    assert!(o.core.getattr_in_branch(branch, &o.pid, p("/mixed/low.txt")).is_ok());

    assert!(matches!(
        o.core.rmdir_in_branch(branch, &o.pid, p("/mixed")),
        Err(FsError::DirectoryNotEmpty)
    ));
    assert!(o.core.getattr_in_branch(branch, &o.pid, p("/mixed/low.txt")).is_ok());
}

// ── The interpose session: what `RemoveDirectoryW` reaches ───────────────
//
// Workspace paths are host paths; entries written in the session live in
// the HostFs backstore.

/// The workspace tree of [`lower_tree`] under the session's workspace.
fn interpose_session() -> Session {
    let s = Session::new();
    lower_tree(s.ws.path());
    s
}

fn interpose_create(s: &Session, path: &Path) {
    let target = s.open(path, O_WRONLY | O_CREAT | O_TRUNC).expect("create in the branch");
    std::fs::write(&target.path, "NEW").expect("write the served object");
}

fn interpose_list(s: &Session, path: &Path) -> Vec<String> {
    sorted(
        s.core
            .readdir_plus(&s.pid, path)
            .unwrap_or_else(|e| panic!("list {}: {e:?}", path.display()))
            .into_iter()
            .map(|(entry, _)| entry.name)
            .collect(),
    )
}

#[test]
fn interpose_a_lower_directory_with_entries_is_not_removed() {
    let s = interpose_session();

    assert!(matches!(
        s.core.rmdir(&s.pid, &s.ws("full")),
        Err(FsError::DirectoryNotEmpty)
    ));
    assert!(matches!(
        s.core.rmdir(&s.pid, &s.ws("two")),
        Err(FsError::DirectoryNotEmpty)
    ));
    assert_eq!(interpose_list(&s, &s.ws("full")), ["a.txt", "sub"]);
    assert_eq!(interpose_list(&s, &s.ws("full/sub")), ["inner.txt"]);
    assert!(s.core.stat(&s.pid, &s.ws("full/sub/inner.txt")).is_ok());
}

#[test]
fn interpose_a_lower_directory_whose_entries_were_all_removed_is_removed() {
    let s = interpose_session();

    s.core.unlink(&s.pid, &s.ws("two/one.txt")).expect("unlink");
    assert!(matches!(
        s.core.rmdir(&s.pid, &s.ws("two")),
        Err(FsError::DirectoryNotEmpty)
    ));
    s.core.unlink(&s.pid, &s.ws("two/two.txt")).expect("unlink");
    s.core
        .rmdir(&s.pid, &s.ws("two"))
        .expect("an emptied lower directory is removed");
    assert!(matches!(
        s.core.stat(&s.pid, &s.ws("two")),
        Err(FsError::NotFound)
    ));

    s.core.unlink(&s.pid, &s.ws("full/sub/inner.txt")).expect("unlink");
    s.core.rmdir(&s.pid, &s.ws("full/sub")).expect("emptied subdirectory");
    s.core.unlink(&s.pid, &s.ws("full/a.txt")).expect("unlink");
    s.core.rmdir(&s.pid, &s.ws("full")).expect("emptied tree");
    assert!(matches!(
        s.core.stat(&s.pid, &s.ws("full")),
        Err(FsError::NotFound)
    ));
    assert!(
        s.ws("full/sub/inner.txt").exists(),
        "the host keeps its tree"
    );
}

#[test]
fn interpose_a_directory_with_lower_and_branch_entries_is_removed_only_when_both_are_gone() {
    let s = interpose_session();
    interpose_create(&s, &s.ws("mixed/new.txt"));
    assert_eq!(interpose_list(&s, &s.ws("mixed")), ["low.txt", "new.txt"]);

    assert!(matches!(
        s.core.rmdir(&s.pid, &s.ws("mixed")),
        Err(FsError::DirectoryNotEmpty)
    ));
    s.core.unlink(&s.pid, &s.ws("mixed/new.txt")).expect("unlink the branch entry");
    assert!(matches!(
        s.core.rmdir(&s.pid, &s.ws("mixed")),
        Err(FsError::DirectoryNotEmpty)
    ));
    assert_eq!(interpose_list(&s, &s.ws("mixed")), ["low.txt"]);

    s.core.unlink(&s.pid, &s.ws("mixed/low.txt")).expect("unlink the lower entry");
    s.core.rmdir(&s.pid, &s.ws("mixed")).expect("both kinds of entry gone");
    assert!(matches!(
        s.core.stat(&s.pid, &s.ws("mixed")),
        Err(FsError::NotFound)
    ));
    assert!(s.ws("mixed/low.txt").exists(), "the host keeps its file");
}

#[test]
fn interpose_a_directory_with_only_a_branch_entry_left_is_not_removed() {
    let s = interpose_session();
    interpose_create(&s, &s.ws("mixed/new.txt"));
    s.core.unlink(&s.pid, &s.ws("mixed/low.txt")).expect("unlink the lower entry");
    assert!(matches!(
        s.core.rmdir(&s.pid, &s.ws("mixed")),
        Err(FsError::DirectoryNotEmpty)
    ));
    assert_eq!(interpose_list(&s, &s.ws("mixed")), ["new.txt"]);
}

// ── Asking first: `check_rmdir`, `check_rmdir_in_branch`, `check_host_rmdir` ─
//
// A delete disposition on a Windows directory handle
// (`FileDispositionInformation{,Ex}`) is refused at the set call when the
// directory may not be removed — NTFS answers `STATUS_DIRECTORY_NOT_EMPTY`
// there — while the removal itself runs at the last close, which cannot
// fail. The interpose daemon (`Request::RmdirCheck`) and the WinFsp adapter
// (`SetDelete`) ask these at the set call. Until 2026-10-06 nothing asked: the
// disposition of a non-empty workspace directory succeeded and the close then
// kept the directory
// (issue `2026-10-06-a-delete-disposition-on-a-non-empty-workspace-directory-is-accepted`, fixed in `63da55ebab`).
// The check must answer exactly as the removal would, and change nothing.

/// `Ok` or the error's variant, comparable across a check and a removal.
fn outcome(result: FsResult<()>) -> String {
    match result {
        Ok(()) => "Ok".to_string(),
        Err(FsError::Io(e)) => format!("Io({:?})", e.kind()),
        Err(e) => format!("{e:?}"),
    }
}

#[test]
fn check_rmdir_answers_as_rmdir_would_and_changes_nothing() {
    let o = Overlay::new();
    o.create("/mixed/new.txt");
    o.unlink("/two/one.txt");
    o.unlink("/two/two.txt");
    o.unlink("/full/sub/inner.txt");

    // (path, what both must answer): a lower tree, a lower directory emptied
    // in the branch, one whose branch entry is all that is left of what it
    // holds, an empty lower one, a missing name and a file.
    let cases = [
        ("/full", "DirectoryNotEmpty"),
        ("/full/sub", "Ok"),
        ("/two", "Ok"),
        ("/mixed", "DirectoryNotEmpty"),
        ("/empty", "Ok"),
        ("/missing", "NotFound"),
    ];
    let root_before = o.list("/");
    for (dir, want) in cases {
        let check = outcome(o.core.check_rmdir(&o.pid, dir.as_ref()));
        assert_eq!(check, want, "check_rmdir {dir}");
        // The check removed nothing.
        assert_eq!(o.list("/"), root_before, "after check_rmdir {dir}");
        if want == "Ok" {
            assert!(o.exists(dir), "check_rmdir removed {dir}");
        }
    }
    assert_eq!(o.list("/mixed"), ["low.txt", "new.txt"]);
    // And `rmdir` answers the same.
    for (dir, want) in cases {
        assert_eq!(outcome(o.rmdir(dir)), want, "rmdir {dir}");
    }
    assert!(!o.exists("/two") && !o.exists("/empty") && !o.exists("/full/sub"));
}

#[test]
fn check_rmdir_in_branch_answers_as_rmdir_in_branch_would_and_changes_nothing() {
    let o = Overlay::new();
    let snapshot = o.core.snapshot_create(None).expect("snapshot");
    let branch = o.core.branch_create_from_snapshot(snapshot, None).expect("branch");
    let p = Path::new;
    o.core.mkdir_in_branch(branch, &o.pid, p("/mixed"), 0o755).expect("mkdir");
    o.core.mkdir_in_branch(branch, &o.pid, p("/fresh"), 0o755).expect("mkdir");

    // `mixed` shows the lower `low.txt`; `fresh` is a new, empty directory.
    for (dir, want) in [("/mixed", "DirectoryNotEmpty"), ("/fresh", "Ok")] {
        let check = outcome(o.core.check_rmdir_in_branch(branch, &o.pid, p(dir)));
        assert_eq!(check, want, "check_rmdir_in_branch {dir}");
        assert!(
            o.core.getattr_in_branch(branch, &o.pid, p(dir)).is_ok(),
            "check_rmdir_in_branch removed {dir}"
        );
        let removal = outcome(o.core.rmdir_in_branch(branch, &o.pid, p(dir)));
        assert_eq!(removal, want, "rmdir_in_branch {dir}");
    }
}

#[test]
fn interpose_check_rmdir_answers_as_rmdir_would_and_changes_nothing() {
    let s = interpose_session();
    interpose_create(&s, &s.ws("mixed/new.txt"));
    s.core.unlink(&s.pid, &s.ws("two/one.txt")).expect("unlink");
    s.core.unlink(&s.pid, &s.ws("two/two.txt")).expect("unlink");

    let cases = [
        ("full", "DirectoryNotEmpty"),
        ("mixed", "DirectoryNotEmpty"),
        ("two", "Ok"),
        ("empty", "Ok"),
    ];
    for (dir, want) in cases {
        let path = s.ws(dir);
        assert_eq!(
            outcome(s.core.check_rmdir(&s.pid, &path)),
            want,
            "check_rmdir {dir}"
        );
        assert!(
            s.core.stat(&s.pid, &path).is_ok(),
            "check_rmdir removed {dir}"
        );
    }
    assert_eq!(interpose_list(&s, &s.ws("mixed")), ["low.txt", "new.txt"]);
    for (dir, want) in cases {
        assert_eq!(
            outcome(s.core.rmdir(&s.pid, &s.ws(dir))),
            want,
            "rmdir {dir}"
        );
    }
}

#[test]
fn check_host_rmdir_answers_as_remove_dir_would_and_changes_nothing() {
    let temp = tempfile::TempDir::new().expect("tempdir");
    let full = temp.path().join("full");
    let empty = temp.path().join("empty");
    let file = temp.path().join("file.txt");
    std::fs::create_dir_all(&full).expect("full");
    std::fs::write(full.join("a.txt"), "A").expect("a.txt");
    std::fs::create_dir_all(&empty).expect("empty");
    std::fs::write(&file, "F").expect("file");

    assert_eq!(
        outcome(FsCore::check_host_rmdir(&full)),
        "DirectoryNotEmpty"
    );
    assert_eq!(outcome(FsCore::check_host_rmdir(&empty)), "Ok");
    assert_eq!(outcome(FsCore::check_host_rmdir(&file)), "NotADirectory");
    assert_eq!(
        outcome(FsCore::check_host_rmdir(&temp.path().join("missing"))),
        "NotFound"
    );
    assert!(full.join("a.txt").is_file() && empty.is_dir() && file.is_file());
    assert!(std::fs::remove_dir(&full).is_err());
    std::fs::remove_dir(&empty).expect("the empty directory is removable");
}
