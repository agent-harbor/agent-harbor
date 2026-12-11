// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Windows rename through the branch-explicit entry point the WinFsp
//! adapter serves its volume through ([`FsCore::rename_in_branch_with`])
//! replaces an object already at the new name only as NTFS would
//! ([`RenameReplace`]; `Local-Sandboxing-on-Windows.md` § 1.2): without
//! `replace_if_exists` any existing object is a collision, and with it,
//! without POSIX semantics, a file replaces a file but not a directory. A
//! rename within one directory is judged like one between two; only a
//! case-only rename of an object (`a.txt` → `A.TXT`) is not asked about.
//! None of this is Windows code, so it is pinned on every platform
//! (the Windows-only `windows_rename` tests pin it against the host's
//! answers).

use super::*;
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

/// What `path` holds in `branch`: a file's bytes, or the error's variant.
fn holds(core: &FsCore, branch: BranchId, pid: &PID, path: &str) -> String {
    let handle = match core.open_in_branch(branch, pid, Path::new(path), &super::ro()) {
        Ok(handle) => handle,
        Err(e) => return format!("{e:?}"),
    };
    let mut buf = vec![0u8; 64];
    let read = core.read(pid, handle, 0, &mut buf).expect("read");
    core.close(pid, handle).expect("close");
    String::from_utf8_lossy(&buf[..read]).into_owned()
}

/// Renames of `dir/a.txt` to other names in `dir`: a collision with a file
/// or a directory there unless replacing, a file replaced when replacing,
/// a directory never; a free name is taken.
///
/// Kills `vfs.rs: replace && with || in FsCore::rename_in_branch_with`
/// (every rename within one directory taken as case-only, so it replaced
/// whatever was at the new name).
#[test]
fn a_windows_rename_within_one_directory_replaces_only_as_ntfs_would() {
    let core = super::test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let snapshot = core.snapshot_create(None).expect("snapshot");
    let branch = core.branch_create_from_snapshot(snapshot, None).expect("branch");
    core.mkdir_in_branch(branch, &pid, Path::new("/dir"), 0o755).expect("mkdir dir");
    core.mkdir_in_branch(branch, &pid, Path::new("/dir/sub"), 0o755)
        .expect("mkdir dir/sub");
    for (path, content) in [("/dir/a.txt", b"A"), ("/dir/b.txt", b"B")] {
        let handle = core
            .create_in_branch(branch, &pid, Path::new(path), &super::rw_create())
            .expect("create");
        core.write(&pid, handle, 0, content).expect("write");
        core.close(&pid, handle).expect("close");
    }
    let rename = |from: &str, to: &str, how| {
        core.rename_in_branch_with(branch, &pid, Path::new(from), Path::new(to), how)
            .map_err(|e| format!("{e:?}"))
    };

    assert_eq!(
        rename("/dir/a.txt", "/dir/b.txt", NO_REPLACE),
        Err("AlreadyExists".to_string()),
        "a file at the new name collides"
    );
    assert_eq!(
        rename("/dir/a.txt", "/dir/sub", NO_REPLACE),
        Err("AlreadyExists".to_string()),
        "a directory at the new name collides"
    );
    assert_eq!(
        rename("/dir/a.txt", "/dir/sub", REPLACE),
        Err("AccessDenied".to_string()),
        "a replacing rename does not replace a directory"
    );
    assert_eq!(holds(&core, branch, &pid, "/dir/a.txt"), "A");
    assert_eq!(holds(&core, branch, &pid, "/dir/b.txt"), "B");
    assert!(
        core.getattr_in_branch(branch, &pid, Path::new("/dir/sub"))
            .expect("dir/sub stays")
            .is_dir
    );

    assert_eq!(rename("/dir/a.txt", "/dir/c.txt", NO_REPLACE), Ok(()));
    assert_eq!(holds(&core, branch, &pid, "/dir/c.txt"), "A");
    assert_eq!(holds(&core, branch, &pid, "/dir/a.txt"), "NotFound");

    assert_eq!(rename("/dir/c.txt", "/dir/b.txt", REPLACE), Ok(()));
    assert_eq!(holds(&core, branch, &pid, "/dir/b.txt"), "A");
    assert_eq!(holds(&core, branch, &pid, "/dir/c.txt"), "NotFound");
}
