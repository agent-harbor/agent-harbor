// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An open keeps its object, whatever is done to the object's names.
//!
//! On the host an open is an open of an object, not of a name: when another
//! open takes the name — a delete with POSIX semantics, which `DeleteFileW`
//! and `RemoveDirectoryW` ask for first, a rename, another file renamed onto
//! the name with POSIX semantics — the open goes on reading, writing and
//! querying its object until it is closed
//! (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>;
//! measured with `drive_alias_probe surviving-handle`), as on POSIX file
//! systems (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/unlink.html>).
//! The WinFsp adapter serves a branch object's open through the core handle
//! it opened, and asks the core for that object by the handle
//! (`FsCore::getattr_by_handle`, `set_times_by_handle`,
//! `handle_path_in_branch`, the handle's listing). Until 2026-10-09 it looked
//! the name the open was made by up again, and a directory's node went at its
//! removal while opens held it
//! (agent-harbor-pm `issues/2026-10-09-an-open-of-a-branch-object-on-the-winfsp-volume-fails-once-its-name-is-taken.md`).
//!
//! The branch-explicit entry points the adapter removes and renames with
//! also act on what only the lower layer has, and a removed lower name stays
//! removed (agent-harbor
//! issue `2026-10-06-the-branch-explicit-entry-points-cannot-delete-a-host-only-file-or-directory`, fixed in `51246f6dee`).

use super::*;
use crate::error::FsResult;
use std::path::{Path, PathBuf};

/// A branch over a lower layer holding `low.txt` (`LOW`), `two/one.txt`,
/// `two/two.txt`, `empty/` and `full/inner.txt`.
struct Branch {
    _temp: tempfile::TempDir,
    core: FsCore,
    pid: PID,
    branch: BranchId,
}

impl Branch {
    fn new() -> Self {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let lower = temp.path().join("lower");
        for dir in ["two", "empty", "full"] {
            std::fs::create_dir_all(lower.join(dir)).expect("lower directory");
        }
        for (file, content) in [
            ("low.txt", "LOW"),
            ("two/one.txt", "ONE"),
            ("two/two.txt", "TWO"),
            ("full/inner.txt", "INNER"),
        ] {
            std::fs::write(lower.join(file), content).expect("lower file");
        }
        std::fs::create_dir_all(temp.path().join("backstore")).expect("backstore");
        let core = test_core_with_overlay(&temp);
        let pid = core.register_process(1000, 1000, 0, 0);
        let snapshot = core.snapshot_create(None).expect("snapshot");
        let branch = core.branch_create_from_snapshot(snapshot, None).expect("branch");
        Branch {
            _temp: temp,
            core,
            pid,
            branch,
        }
    }

    /// An open of the file `path` sharing everything (it copies a lower
    /// file up).
    fn open(&self, path: &str) -> HandleId {
        self.core
            .open_in_branch(self.branch, &self.pid, Path::new(path), &shared())
            .unwrap_or_else(|e| panic!("open {path}: {e:?}"))
    }

    fn create(&self, path: &str, content: &[u8]) -> HandleId {
        let handle = self
            .core
            .create_in_branch(self.branch, &self.pid, Path::new(path), &shared())
            .unwrap_or_else(|e| panic!("create {path}: {e:?}"));
        self.core.write(&self.pid, handle, 0, content).expect("write");
        handle
    }

    fn opendir(&self, path: &str) -> HandleId {
        self.core
            .opendir_in_branch(self.branch, &self.pid, Path::new(path))
            .unwrap_or_else(|e| panic!("opendir {path}: {e:?}"))
    }

    fn attrs(&self, handle: HandleId, opened_at: &str) -> FsResult<Attributes> {
        self.core
            .getattr_by_handle(self.branch, &self.pid, handle, Path::new(opened_at))
    }

    fn present(&self, path: &str) -> bool {
        self.core.getattr_in_branch(self.branch, &self.pid, Path::new(path)).is_ok()
    }

    fn now_at(&self, handle: HandleId, opened_at: &str) -> Option<PathBuf> {
        self.core
            .handle_path_in_branch(self.branch, &self.pid, handle, Path::new(opened_at))
            .expect("handle_path_in_branch")
    }

    fn listed(&self, handle: HandleId) -> Vec<String> {
        let mut names: Vec<String> = self
            .core
            .readdir_snapshot(&self.pid, handle)
            .expect("readdir_snapshot")
            .into_iter()
            .map(|e| e.name)
            .collect();
        names.sort();
        names
    }

    fn read(&self, handle: HandleId) -> String {
        let mut buf = [0u8; 64];
        let n = self.core.read(&self.pid, handle, 0, &mut buf).expect("read");
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

/// Read, write and share-delete: what the probe's survivors ask for.
fn shared() -> OpenOptions {
    OpenOptions {
        read: true,
        write: true,
        create: false,
        truncate: false,
        append: false,
        share: vec![ShareMode::Read, ShareMode::Write, ShareMode::Delete],
        stream: None,
    }
}

fn times_at(sec: i64) -> FileTimes {
    FileTimes {
        atime: sec,
        atime_nsec: 0,
        mtime: sec,
        mtime_nsec: 0,
        ctime: sec,
        ctime_nsec: 0,
        birthtime: sec,
        birthtime_nsec: 0,
    }
}

#[test]
fn an_open_of_a_removed_file_queries_writes_and_times_its_object() {
    let b = Branch::new();
    for (path, made_here) in [("/low.txt", false), ("/made.txt", true)] {
        let held = if made_here {
            b.create(path, b"MADE")
        } else {
            b.open(path)
        };
        let content = b.read(held);
        b.core.unlink_in_branch(b.branch, &b.pid, Path::new(path)).expect("unlink");
        assert!(!b.present(path), "{path}: the name is gone, and stays gone");
        assert_eq!(b.now_at(held, path), None, "{path}: the object has no name");
        let attrs = b.attrs(held, path).expect("the open still queries its object");
        assert_eq!(attrs.len, content.len() as u64, "{path}");
        b.core.write(&b.pid, held, attrs.len, b"+w").expect("write");
        assert_eq!(b.read(held), format!("{content}+w"), "{path}");
        b.core
            .set_times_by_handle(
                b.branch,
                &b.pid,
                held,
                Path::new(path),
                times_at(1_600_000_000),
            )
            .expect("the open sets its object's times");
        assert_eq!(
            b.attrs(held, path).expect("attrs").times.mtime,
            1_600_000_000
        );
        b.core.close(&b.pid, held).expect("close");
        assert!(!b.present(path), "{path}: still gone once closed");
    }
}

#[test]
fn an_open_of_a_renamed_or_replaced_file_follows_its_object() {
    let b = Branch::new();
    let moved = b.create("/moved.txt", b"MOVED");
    b.core
        .rename_in_branch(
            b.branch,
            &b.pid,
            Path::new("/moved.txt"),
            Path::new("/elsewhere.txt"),
        )
        .expect("rename through another open");
    assert_eq!(
        b.now_at(moved, "/moved.txt"),
        Some(PathBuf::from("/elsewhere.txt"))
    );
    assert_eq!(b.attrs(moved, "/moved.txt").expect("attrs").len, 5);

    // Another file renamed onto the name: the open keeps the object it had.
    let replaced = b.create("/replaced.txt", b"OLD");
    let other = b.create("/other.txt", b"REPLACEMENT");
    b.core.close(&b.pid, other).expect("close");
    b.core
        .rename_in_branch(
            b.branch,
            &b.pid,
            Path::new("/other.txt"),
            Path::new("/replaced.txt"),
        )
        .expect("replace");
    assert_eq!(
        b.now_at(replaced, "/replaced.txt"),
        None,
        "the open's object has no name"
    );
    assert_eq!(
        b.attrs(replaced, "/replaced.txt").expect("attrs").len,
        3,
        "the open queries its own object, not the file that took its name"
    );
    b.core
        .set_times_by_handle(
            b.branch,
            &b.pid,
            replaced,
            Path::new("/replaced.txt"),
            times_at(7),
        )
        .expect("set times");
    assert_ne!(
        b.core
            .getattr_in_branch(b.branch, &b.pid, Path::new("/replaced.txt"))
            .expect("the replacement")
            .times
            .mtime,
        7,
        "a time set through the open is its object's, not the replacement's"
    );
}

#[test]
fn an_open_of_a_removed_directory_keeps_its_object_and_lists_nothing() {
    let b = Branch::new();
    // `/empty` is the lower layer's alone (the open makes no node for it);
    // `/made` the branch's.
    b.core
        .mkdir_in_branch(b.branch, &b.pid, Path::new("/made"), 0o755)
        .expect("mkdir");
    for dir in ["/empty", "/made"] {
        let held = b.opendir(dir);
        b.core
            .rmdir_in_branch(b.branch, &b.pid, Path::new(dir))
            .unwrap_or_else(|e| panic!("{dir}: rmdir while held: {e:?}"));
        assert!(!b.present(dir), "{dir}: the name is gone");
        assert_eq!(b.now_at(held, dir), None, "{dir}: the object has no name");
        assert!(
            b.attrs(held, dir).expect("the open still queries its directory").is_dir,
            "{dir}"
        );
        b.core
            .set_times_by_handle(b.branch, &b.pid, held, Path::new(dir), times_at(42))
            .expect("set times");
        assert_eq!(b.attrs(held, dir).expect("attrs").times.mtime, 42, "{dir}");
        assert!(
            b.listed(held).is_empty(),
            "{dir}: a removed directory lists nothing"
        );
        b.core.close(&b.pid, held).expect("close");
        assert!(!b.present(dir), "{dir}: still gone once closed");
    }
}

#[test]
fn an_open_of_a_renamed_directory_lists_it_at_its_new_name() {
    let b = Branch::new();
    // `/full` is the lower layer's alone when it is opened.
    let held = b.opendir("/full");
    b.core
        .rename_in_branch(b.branch, &b.pid, Path::new("/full"), Path::new("/moved"))
        .expect("rename a directory only the lower layer has");
    assert_eq!(b.now_at(held, "/full"), Some(PathBuf::from("/moved")));
    assert!(b.attrs(held, "/full").expect("attrs").is_dir);
    assert_eq!(b.listed(held), ["inner.txt"]);
}

#[test]
fn the_branch_explicit_entry_points_remove_what_only_the_lower_layer_has() {
    let b = Branch::new();
    let p = Path::new;
    // A file the branch never opened.
    b.core
        .unlink_in_branch(b.branch, &b.pid, p("/two/one.txt"))
        .expect("unlink a lower file");
    // A file an open copied up.
    let opened = b.open("/two/two.txt");
    b.core.close(&b.pid, opened).expect("close");
    b.core
        .unlink_in_branch(b.branch, &b.pid, p("/two/two.txt"))
        .expect("unlink a copied file");
    // A directory only the lower layer has.
    b.core
        .rmdir_in_branch(b.branch, &b.pid, p("/empty"))
        .expect("rmdir a lower directory");
    for gone in ["/two/one.txt", "/two/two.txt", "/empty"] {
        assert!(!b.present(gone), "{gone} stays removed");
    }
    let two = b.opendir("/two");
    assert!(
        b.listed(two).is_empty(),
        "nothing is listed again from the lower layer"
    );
    let root = b.opendir("/");
    assert_eq!(b.listed(root), ["full", "low.txt", "two"]);
}
