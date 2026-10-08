// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A directory is listed when a handle on it is read, not when it is opened
//! ([`DirListing`]).
//!
//! On the host an open of a directory lists nothing: the file system
//! enumerates it when the program asks (`NtQueryDirectoryFile`,
//! `FindFirstFileW`, `readdir`), so an entry made between the open and the
//! first read is listed, and an open only to read the directory's
//! attributes — what every `stat` makes — reads none of its entries. An
//! enumeration is an access: NTFS, with last-access updates on (the default
//! on a system volume), moves the directory's last-access time at each one
//! (<https://learn.microsoft.com/windows/win32/sysinfo/file-times>). Until
//! this test's commit every open of a directory — both Windows transports
//! open one through [`FsCore::opendir`] / [`FsCore::opendir_in_branch`] —
//! listed it whole, so a directory reported a later last-access time by
//! handle than by name (`Local-Sandboxing-on-Windows.md` § 1.2 "A query by
//! name"), and a listing missed what was made after the open.

use super::windows_links::Session;
use super::*;
use crate::platform::{O_CREAT, O_WRONLY};

/// The names of a listing.
fn names(entries: &[DirEntry]) -> Vec<&str> {
    entries.iter().map(|e| e.name.as_str()).collect()
}

#[test]
fn a_workspace_directory_is_listed_at_its_first_read_not_at_its_open() {
    let s = Session::new();
    s.core.mkdir(&s.pid, &s.ws("made"), 0o755).expect("mkdir made");
    // `tdir` is the host's (the lower layer's), `made` the session's.
    for rel in ["tdir", "made"] {
        let handle = s.core.opendir(&s.pid, &s.ws(rel)).expect("opendir");
        let late = s
            .open(&s.ws(&format!("{rel}/late.txt")), O_WRONLY | O_CREAT)
            .unwrap_or_else(|e| panic!("create {rel}/late.txt: {e:?}"));
        std::fs::write(&late.path, "LATE").expect("write late.txt");

        let listed = s.core.readdir_snapshot(&s.pid, handle).expect("readdir_snapshot");
        assert!(
            names(&listed).contains(&"late.txt"),
            "{rel}: an entry made after the open and before the first read \
             is listed, as on the host; got {:?}",
            names(&listed)
        );
        // The cursor reads the same listing.
        let mut read = Vec::new();
        while let Some(entry) = s.core.readdir(&s.pid, handle).expect("readdir") {
            read.push(entry.name);
        }
        assert_eq!(read, names(&listed), "{rel}");
        s.core.closedir(&s.pid, handle).expect("closedir");
    }
}

#[test]
fn a_host_directory_is_listed_at_its_first_read_not_at_its_open() {
    let s = Session::new();
    let dir = s.out.path().to_path_buf();
    let handle = s.core.opendir(&s.pid, &dir).expect("opendir outside the workspace");
    std::fs::write(dir.join("late.txt"), "LATE").expect("host write");
    let listed = s.core.readdir_all(&s.pid, handle).expect("readdir_all");
    assert!(
        names(&listed).contains(&"late.txt"),
        "got {:?}",
        names(&listed)
    );
    s.core.closedir(&s.pid, handle).expect("closedir");
}

#[test]
fn a_branch_directory_is_listed_at_its_first_read_not_at_its_open() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(lower_dir.join("lib")).unwrap();
    std::fs::write(lower_dir.join("lib").join("stdlib.nimble"), b"package").unwrap();
    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);
    let branch = core.branch_for_pid(&pid);
    core.mkdir(&pid, Path::new("/made"), 0o755).expect("mkdir /made");

    // `/lib` only the lower layer has; `/made` the branch made.
    for dir in ["/lib", "/made"] {
        let handle = core.opendir_in_branch(branch, &pid, Path::new(dir)).expect("opendir");
        let late = core
            .create(&pid, &Path::new(dir).join("late.txt"), &rw_create())
            .unwrap_or_else(|e| panic!("create {dir}/late.txt: {e:?}"));
        core.close(&pid, late).expect("close");

        let listed = core.readdir_snapshot(&pid, handle).expect("readdir_snapshot");
        assert!(
            names(&listed).contains(&"late.txt"),
            "{dir}: got {:?}",
            names(&listed)
        );
        if dir == "/lib" {
            assert!(
                names(&listed).contains(&"stdlib.nimble"),
                "{:?}",
                names(&listed)
            );
        }
        core.closedir(&pid, handle).expect("closedir");
    }
}

/// The open still refuses what a listing would, without listing: a name
/// that is not there, an object that is not a directory.
#[test]
fn an_open_of_what_is_not_a_directory_fails_at_the_open() {
    let s = Session::new();
    for (path, what) in [
        (s.ws("tfile.txt"), "a workspace file"),
        (s.out.path().join("outside.txt"), "a host file"),
    ] {
        let opened = s.core.opendir(&s.pid, &path);
        assert!(
            matches!(opened, Err(FsError::NotADirectory)),
            "{what}: {opened:?}"
        );
    }
    for (path, what) in [
        (s.ws("never"), "a missing workspace name"),
        (s.out.path().join("never"), "a missing host name"),
    ] {
        let opened = s.core.opendir(&s.pid, &path);
        assert!(
            matches!(opened, Err(FsError::NotFound)),
            "{what}: {opened:?}"
        );
    }

    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::write(lower_dir.join("file.txt"), b"FILE").unwrap();
    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);
    let branch = core.branch_for_pid(&pid);
    let opened = core.opendir_in_branch(branch, &pid, Path::new("/file.txt"));
    assert!(
        matches!(opened, Err(FsError::NotADirectory)),
        "a lower file in the branch: {opened:?}"
    );
    let opened = core.opendir_in_branch(branch, &pid, Path::new("/never"));
    assert!(matches!(opened, Err(FsError::NotFound)), "{opened:?}");
}

/// On Windows, an open of a directory reads nothing of the host directory
/// a listing of it reads — for a directory the session made, its backstore
/// directory, which holds its times and which a query of it by name or by
/// handle reports — so it moves none of its times. Only a volume that
/// updates last-access times on an enumeration (NTFS with
/// `disablelastaccess` 0 or 2, the default on a system volume) can tell;
/// elsewhere (ReFS, updates disabled) this passes either way, and the
/// listing tests above are the ones that fail.
#[cfg(windows)]
#[test]
fn an_open_of_a_directory_does_not_touch_the_directory_it_lists() {
    use crate::platform::O_RDONLY;
    let s = Session::new();
    s.core.mkdir(&s.pid, &s.ws("made"), 0o755).expect("mkdir made");
    s.core.mkdir(&s.pid, &s.ws("made/sub"), 0o755).expect("mkdir made/sub");
    // The directory an open of `made` is served on.
    let copy = s.open(&s.ws("made"), O_RDONLY).expect("open made").path;
    let accessed = || std::fs::metadata(&copy).expect("backstore copy").accessed().unwrap();

    let before = accessed();
    std::thread::sleep(std::time::Duration::from_millis(30));
    let handle = s.core.opendir(&s.pid, &s.ws("made")).expect("opendir");
    std::thread::sleep(std::time::Duration::from_millis(30));
    assert_eq!(
        accessed(),
        before,
        "the open listed {}: its last-access time moved",
        copy.display()
    );
    let listed = s.core.readdir_all(&s.pid, handle).expect("readdir_all");
    assert_eq!(names(&listed), ["sub"]);
    s.core.closedir(&s.pid, handle).expect("closedir");
}
