// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Making a new name in a directory only the overlay's lower layer has,
//! through the branch-explicit entry points (`*_in_branch`).
//!
//! The FUSE host serves `/branches/<id>/…` through these calls. A FUSE host
//! started without `--config` overlays the workspace, so almost every
//! directory a program writes into is lower-only until something copies it
//! up. The plain entry points (`create`, `mkdir`, …) copy the parent up
//! first (`ensure_overlay_copy_up`); the branch-explicit ones resolved the
//! parent in the branch's own nodes only and answered `NotFound`, so
//! `touch /branches/<id>/src/new.rs` failed `ENOENT` while the same create
//! through the mount root worked (AH9.1-BUG).

use super::*;
use std::path::Path;

fn overlay() -> (tempfile::TempDir, FsCore, PID, BranchId) {
    let temp = tempfile::TempDir::new().expect("tempdir");
    let lower = temp.path().join("lower");
    std::fs::create_dir_all(lower.join("src/deep")).expect("lower dirs");
    std::fs::write(lower.join("src/lib.rs"), "LOWER").expect("lower file");
    std::fs::create_dir_all(temp.path().join("backstore")).expect("backstore");
    let core = test_core_with_overlay(&temp);
    let pid = core.register_process(1000, 1000, 0, 0);
    let snapshot = core.snapshot_create(None).expect("snapshot");
    let branch = core.branch_create_from_snapshot(snapshot, None).expect("branch");
    (temp, core, pid, branch)
}

#[test]
fn create_in_branch_makes_a_file_in_a_lower_only_directory() {
    let (temp, core, pid, branch) = overlay();
    let p = Path::new;

    let h = core
        .create_in_branch(branch, &pid, p("/src/deep/new.rs"), &rw_create())
        .expect("create in a lower-only directory");
    core.write(&pid, h, 0, b"NEW").expect("write");
    core.close(&pid, h).expect("close");

    assert!(core.getattr_in_branch(branch, &pid, p("/src/deep/new.rs")).is_ok());
    // The lower entries beside it are still in the branch's view.
    assert!(core.getattr_in_branch(branch, &pid, p("/src/lib.rs")).is_ok());
    // And nothing reached the host.
    assert!(!temp.path().join("lower/src/deep/new.rs").exists());
}

#[test]
fn mkdir_and_symlink_in_branch_work_in_a_lower_only_directory() {
    let (temp, core, pid, branch) = overlay();
    let p = Path::new;

    core.mkdir_in_branch(branch, &pid, p("/src/made"), 0o755)
        .expect("mkdir in a lower-only directory");
    core.symlink_in_branch(branch, &pid, p("lib.rs"), p("/src/link.rs"))
        .expect("symlink in a lower-only directory");

    assert!(core.getattr_in_branch(branch, &pid, p("/src/made")).is_ok());
    assert_eq!(
        core.readlink_in_branch(branch, &pid, p("/src/link.rs")).expect("readlink"),
        "lib.rs"
    );
    assert!(core.getattr_in_branch(branch, &pid, p("/src/lib.rs")).is_ok());
    assert!(!temp.path().join("lower/src/made").exists());
}

#[test]
fn rename_in_branch_into_a_lower_only_directory() {
    let (_temp, core, pid, branch) = overlay();
    let p = Path::new;

    let h = core
        .create_in_branch(branch, &pid, p("/top.txt"), &rw_create())
        .expect("create at the branch root");
    core.close(&pid, h).expect("close");
    core.rename_in_branch(branch, &pid, p("/top.txt"), p("/src/deep/moved.txt"))
        .expect("rename into a lower-only directory");

    assert!(core.getattr_in_branch(branch, &pid, p("/src/deep/moved.txt")).is_ok());
    assert!(core.getattr_in_branch(branch, &pid, p("/top.txt")).is_err());
}
