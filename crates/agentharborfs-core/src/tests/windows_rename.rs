// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Windows rename replaces an existing name only when the caller asks, and
//! then by NTFS's rules ([`RenameReplace`]; `Local-Sandboxing-on-Windows.md`
//! § 1.2; the `FILE_RENAME_INFORMATION_EX` flags,
//! <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information>).
//!
//! Every expectation below is what the host answered for the same rename
//! (`rename_probe`, 2026-10-07, NTFS on Windows 11 26200). Until 2026-10-07
//! the session renamed as POSIX `rename(2)` does whatever the caller asked:
//! `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` replaced an existing
//! workspace file, a directory replaced an empty directory, a replacing
//! rename replaced a read-only or an open file, and a case-only rename of a
//! file removed its backstore copy, so it could no longer be read
//! (issue `2026-10-07-a-rename-that-may-not-replace-replaces-an-existing-workspace-object`, fixed in `aab5cb9cc3`).

use super::windows_links::Session;
use super::*;
use crate::platform::{O_RDONLY, O_RDWR};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

/// `MoveFileExW(…, 0)`, `FileRenameInformation` without `ReplaceIfExists`.
const NO_REPLACE: RenameReplace = RenameReplace::Windows {
    replace_if_exists: false,
    posix_semantics: false,
    ignore_readonly_attribute: false,
};
/// `MOVEFILE_REPLACE_EXISTING`, `ReplaceIfExists`.
const REPLACE: RenameReplace = RenameReplace::Windows {
    replace_if_exists: true,
    posix_semantics: false,
    ignore_readonly_attribute: false,
};
/// `FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS`.
const REPLACE_POSIX: RenameReplace = RenameReplace::Windows {
    replace_if_exists: true,
    posix_semantics: true,
    ignore_readonly_attribute: false,
};
/// `FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_IGNORE_READONLY_ATTRIBUTE`.
const REPLACE_READ_ONLY: RenameReplace = RenameReplace::Windows {
    replace_if_exists: true,
    posix_semantics: false,
    ignore_readonly_attribute: true,
};

const FILE_SHARE_READ: u32 = 0x1;
const FILE_SHARE_WRITE: u32 = 0x2;
const FILE_SHARE_DELETE: u32 = 0x4;
const FILE_ATTRIBUTE_READONLY: u32 = 0x1;

/// A host workspace (lower-layer) file `rel` holding `content`.
fn lower_file(s: &Session, rel: &str, content: &str) {
    std::fs::write(s.ws(rel), content).expect("lower file");
}

/// A host workspace directory `rel`, holding `c.txt` when `content` is
/// given.
fn lower_dir(s: &Session, rel: &str, content: Option<&str>) {
    std::fs::create_dir(s.ws(rel)).expect("lower directory");
    if let Some(content) = content {
        std::fs::write(s.ws(rel).join("c.txt"), content).expect("lower directory file");
    }
}

/// What the name `rel` holds in the session: a file's content, `dir[…]`
/// for a directory and its entries, or the error's variant.
fn holds(s: &Session, rel: &str) -> String {
    let path = s.ws(rel);
    match s.core.lstat(&s.pid, &path) {
        Err(e) => format!("{e:?}"),
        Ok(stat) if stat.st_mode & crate::platform::S_IFMT == crate::platform::S_IFDIR => {
            let mut names: Vec<String> = s
                .core
                .readdir_plus(&s.pid, &path)
                .expect("list")
                .into_iter()
                .map(|(entry, _)| entry.name)
                .collect();
            names.sort();
            format!("dir[{}]", names.join(","))
        }
        Ok(_) => match s.open(&path, O_RDONLY) {
            Ok(target) => std::fs::read_to_string(&target.path).expect("read the served copy"),
            Err(e) => format!("open:{e:?}"),
        },
    }
}

fn rename(s: &Session, from: &str, to: &str, how: RenameReplace) -> Result<(), String> {
    s.core
        .rename_with(&s.pid, &s.ws(from), &s.ws(to), how)
        .map_err(|e| format!("{e:?}"))
}

/// Without `replace_if_exists` any existing name is a collision — a host
/// file, a branch file, a directory, a read-only file — and both objects
/// stay; a rename onto a free name is made.
#[test]
fn a_rename_that_may_not_replace_collides_with_every_existing_name() {
    let s = Session::new();
    lower_file(&s, "src.txt", "SRC");
    lower_file(&s, "host.txt", "HOST");
    lower_dir(&s, "edir", None);
    lower_dir(&s, "fdir", Some("C"));
    lower_file(&s, "ro.txt", "RO");
    crate::win_host_object::set_attributes(&s.ws("ro.txt"), FILE_ATTRIBUTE_READONLY)
        .expect("read-only");
    // A file the session made.
    std::fs::write(
        s.open(&s.ws("branch.txt"), O_RDWR | crate::platform::O_CREAT)
            .expect("create")
            .path,
        "BRANCH",
    )
    .expect("write");

    for target in ["host.txt", "branch.txt", "edir", "fdir", "ro.txt"] {
        assert_eq!(
            rename(&s, "src.txt", target, NO_REPLACE),
            Err("AlreadyExists".to_string()),
            "onto {target}"
        );
    }
    assert_eq!(holds(&s, "src.txt"), "SRC");
    assert_eq!(holds(&s, "host.txt"), "HOST");
    assert_eq!(holds(&s, "branch.txt"), "BRANCH");
    assert_eq!(holds(&s, "fdir"), "dir[c.txt]");
    // A directory may not replace either.
    lower_dir(&s, "sdir", Some("S"));
    assert_eq!(
        rename(&s, "sdir", "edir", NO_REPLACE),
        Err("AlreadyExists".to_string())
    );
    assert_eq!(holds(&s, "sdir"), "dir[c.txt]");

    assert_eq!(rename(&s, "src.txt", "free.txt", NO_REPLACE), Ok(()));
    assert_eq!(holds(&s, "free.txt"), "SRC");
    assert_eq!(holds(&s, "src.txt"), "NotFound");
    // The host workspace keeps what the session renamed.
    assert_eq!(std::fs::read_to_string(s.ws("src.txt")).unwrap(), "SRC");
    assert_eq!(std::fs::read_to_string(s.ws("host.txt")).unwrap(), "HOST");
}

/// A POSIX rename (`rename(2)`, the FUSE and Unix routes) still replaces.
#[test]
fn a_posix_rename_still_replaces_a_file() {
    let s = Session::new();
    lower_file(&s, "src.txt", "SRC");
    lower_file(&s, "dst.txt", "DST");
    assert_eq!(
        rename(&s, "src.txt", "dst.txt", RenameReplace::Posix),
        Ok(())
    );
    assert_eq!(holds(&s, "dst.txt"), "SRC");
}

/// With `replace_if_exists` (and no POSIX semantics) a file or a directory
/// replaces a file; a directory and a read-only file are not replaced
/// (`STATUS_ACCESS_DENIED`) — a read-only one is with
/// `FILE_RENAME_IGNORE_READONLY_ATTRIBUTE`.
#[test]
fn a_replacing_rename_replaces_a_file_and_nothing_else() {
    let s = Session::new();
    lower_file(&s, "a.txt", "A");
    lower_file(&s, "b.txt", "B");
    assert_eq!(rename(&s, "a.txt", "b.txt", REPLACE), Ok(()));
    assert_eq!(holds(&s, "b.txt"), "A");
    assert_eq!(holds(&s, "a.txt"), "NotFound");

    // A directory replaces a file.
    lower_dir(&s, "d", Some("D"));
    lower_file(&s, "f.txt", "F");
    assert_eq!(rename(&s, "d", "f.txt", REPLACE), Ok(()));
    assert_eq!(holds(&s, "f.txt"), "dir[c.txt]");

    // Nothing replaces a directory, empty or not.
    lower_file(&s, "x.txt", "X");
    lower_dir(&s, "edir", None);
    lower_dir(&s, "fdir", Some("C"));
    lower_dir(&s, "d2", Some("D2"));
    for (from, to) in [
        ("x.txt", "edir"),
        ("x.txt", "fdir"),
        ("d2", "edir"),
        ("d2", "fdir"),
    ] {
        assert_eq!(
            rename(&s, from, to, REPLACE),
            Err("AccessDenied".to_string()),
            "{from} onto {to}"
        );
    }
    assert_eq!(holds(&s, "edir"), "dir[]");

    // A read-only file is replaced only when the caller says so.
    lower_file(&s, "ro.txt", "RO");
    crate::win_host_object::set_attributes(&s.ws("ro.txt"), FILE_ATTRIBUTE_READONLY)
        .expect("read-only");
    assert_eq!(
        rename(&s, "x.txt", "ro.txt", REPLACE),
        Err("AccessDenied".to_string())
    );
    assert_eq!(holds(&s, "ro.txt"), "RO");
    assert_eq!(rename(&s, "x.txt", "ro.txt", REPLACE_READ_ONLY), Ok(()));
    assert_eq!(holds(&s, "ro.txt"), "X");
}

/// With POSIX semantics a directory replaces only an empty directory, and a
/// file only a file.
#[test]
fn a_posix_semantics_rename_replaces_like_kind_only() {
    let s = Session::new();
    lower_dir(&s, "d", Some("D"));
    lower_dir(&s, "edir", None);
    assert_eq!(rename(&s, "d", "edir", REPLACE_POSIX), Ok(()));
    assert_eq!(holds(&s, "edir"), "dir[c.txt]");

    lower_dir(&s, "d2", Some("D2"));
    lower_dir(&s, "fdir", Some("C"));
    lower_file(&s, "f.txt", "F");
    assert_eq!(
        rename(&s, "d2", "fdir", REPLACE_POSIX),
        Err("DirectoryNotEmpty".to_string())
    );
    assert_eq!(
        rename(&s, "d2", "f.txt", REPLACE_POSIX),
        Err("NotADirectory".to_string())
    );
    assert_eq!(
        rename(&s, "f.txt", "fdir", REPLACE_POSIX),
        Err("IsADirectory".to_string())
    );
    lower_file(&s, "g.txt", "G");
    assert_eq!(rename(&s, "f.txt", "g.txt", REPLACE_POSIX), Ok(()));
    assert_eq!(holds(&s, "g.txt"), "F");
}

/// Hold `path` open for reading, sharing read and write, and delete when
/// `share_delete`.
fn hold(path: &Path, share_delete: bool) -> std::fs::File {
    let mut share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    if share_delete {
        share |= FILE_SHARE_DELETE;
    }
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(share)
        .open(path)
        .expect("hold the copy open")
}

/// An open file is not replaced (`STATUS_ACCESS_DENIED`) unless the rename
/// has POSIX semantics; then its opens keep reading the replaced file, and
/// an open that does not share delete refuses it
/// (`STATUS_SHARING_VIOLATION`, [`FsError::Busy`]). A sandboxed process's
/// open of a workspace file is an open of its copy in the backstore.
#[test]
fn an_open_file_is_replaced_only_with_posix_semantics() {
    use std::io::Read;
    let s = Session::new();
    lower_file(&s, "src.txt", "SRC");
    lower_file(&s, "open.txt", "OPEN");
    let held = s.open(&s.ws("open.txt"), O_RDONLY).expect("open").path;
    let mut file = hold(&held, true);
    assert_eq!(
        rename(&s, "src.txt", "open.txt", REPLACE),
        Err("AccessDenied".to_string())
    );
    assert_eq!(holds(&s, "open.txt"), "OPEN");
    assert_eq!(rename(&s, "src.txt", "open.txt", REPLACE_POSIX), Ok(()));
    assert_eq!(holds(&s, "open.txt"), "SRC");
    let mut kept = String::new();
    file.read_to_string(&mut kept).expect("read the held file");
    assert_eq!(kept, "OPEN", "the open keeps the replaced file");
    drop(file);

    lower_file(&s, "src2.txt", "SRC2");
    lower_file(&s, "openx.txt", "OPENX");
    let held = s.open(&s.ws("openx.txt"), O_RDONLY).expect("open").path;
    let file = hold(&held, false);
    assert_eq!(
        rename(&s, "src2.txt", "openx.txt", REPLACE),
        Err("AccessDenied".to_string())
    );
    assert_eq!(
        rename(&s, "src2.txt", "openx.txt", REPLACE_POSIX),
        Err("Busy".to_string())
    );
    drop(file);
    assert_eq!(holds(&s, "openx.txt"), "OPENX");
    // Closed, it is an ordinary file again.
    assert_eq!(rename(&s, "src2.txt", "openx.txt", REPLACE), Ok(()));
    assert_eq!(holds(&s, "openx.txt"), "SRC2");
}

/// A case-only rename replaces nothing, whatever the flags, and the object
/// keeps its content under the new spelling. Until 2026-10-07 the backstore
/// copy at the "new" name — the source itself, on a case-insensitive
/// backstore — was removed before the copy was renamed, so a renamed file
/// could no longer be read.
#[test]
fn a_case_only_rename_keeps_the_object() {
    let s = Session::new();
    for (i, how) in [NO_REPLACE, REPLACE, REPLACE_POSIX, RenameReplace::Posix]
        .into_iter()
        .enumerate()
    {
        let lower = format!("case{i}.txt");
        lower_file(&s, &lower, "CASE");
        let upper = lower.to_ascii_uppercase();
        assert_eq!(rename(&s, &lower, &upper, how), Ok(()), "{how:?}");
        assert_eq!(holds(&s, &upper), "CASE", "{how:?}");
        let listed: Vec<String> = s
            .core
            .readdir_plus(&s.pid, s.ws.path())
            .expect("list")
            .into_iter()
            .map(|(entry, _)| entry.name)
            .filter(|name| name.eq_ignore_ascii_case(&lower))
            .collect();
        assert_eq!(listed, std::slice::from_ref(&upper), "{how:?}");
    }
}

/// A case-only rename with POSIX semantics and without replace collides
/// with the object itself on NTFS (`STATUS_OBJECT_NAME_COLLISION`) and is
/// made on ReFS — as the workspace's own file system answers it (measured
/// with `rename_probe` on both, 2026-10-08).
#[test]
fn a_case_only_posix_rename_without_replace_is_judged_by_the_workspace_file_system() {
    const POSIX_ONLY: RenameReplace = RenameReplace::Windows {
        replace_if_exists: false,
        posix_semantics: true,
        ignore_readonly_attribute: false,
    };
    let s = Session::new();
    lower_file(&s, "case.txt", "CASE");
    let result = rename(&s, "case.txt", "CASE.TXT", POSIX_ONLY);
    if s.core.lower_volume_is_refs() {
        assert_eq!(result, Ok(()));
        assert_eq!(holds(&s, "CASE.TXT"), "CASE");
    } else {
        assert_eq!(result, Err("AlreadyExists".to_string()));
        assert_eq!(holds(&s, "case.txt"), "CASE");
    }
}

/// The branch-explicit rename the WinFsp adapter serves its volume through
/// judges a Windows rename the same way.
#[test]
fn branch_explicit_a_rename_that_may_not_replace_collides() {
    let temp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir_all(temp.path().join("lower")).expect("lower");
    std::fs::create_dir_all(temp.path().join("backstore")).expect("backstore");
    let core = test_core_with_overlay(&temp);
    let pid = core.register_process(1000, 1000, 0, 0);
    let snapshot = core.snapshot_create(None).expect("snapshot");
    let branch = core.branch_create_from_snapshot(snapshot, None).expect("branch");
    let p = Path::new;
    // The objects, made through the adapter's own calls.
    for (name, content) in [("/a.txt", b"A"), ("/b.txt", b"B")] {
        let h = core.create_in_branch(branch, &pid, p(name), &rw_create()).expect("create");
        core.write(&pid, h, 0, content).expect("write");
        core.close(&pid, h).expect("close");
    }
    core.mkdir_in_branch(branch, &pid, p("/edir"), 0o755).expect("mkdir");
    let result = |from: &str, to: &str, how| {
        core.rename_in_branch_with(branch, &pid, p(from), p(to), how)
            .map_err(|e| format!("{e:?}"))
    };
    assert_eq!(
        result("/a.txt", "/b.txt", NO_REPLACE),
        Err("AlreadyExists".into())
    );
    assert_eq!(
        result("/a.txt", "/edir", NO_REPLACE),
        Err("AlreadyExists".into())
    );
    assert_eq!(
        result("/a.txt", "/edir", REPLACE),
        Err("AccessDenied".into())
    );
    assert!(core.getattr_in_branch(branch, &pid, p("/a.txt")).is_ok());
    // A case-only rename is no collision.
    assert_eq!(result("/a.txt", "/A.TXT", NO_REPLACE), Ok(()));
    assert_eq!(result("/A.TXT", "/b.txt", REPLACE), Ok(()));
    assert!(matches!(
        core.getattr_in_branch(branch, &pid, p("/A.TXT")),
        Err(FsError::NotFound)
    ));
    // The POSIX route still replaces a directory with a directory.
    core.mkdir_in_branch(branch, &pid, p("/d"), 0o755).expect("mkdir");
    assert_eq!(result("/d", "/edir", RenameReplace::Posix), Ok(()));
}
