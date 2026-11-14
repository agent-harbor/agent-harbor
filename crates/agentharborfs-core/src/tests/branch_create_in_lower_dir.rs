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
    overlay_with_security(false, 0, 0)
}

/// An overlay whose core enforces POSIX permissions (as a real branch mount
/// does) and whose process runs as a non-root user, so the permission checks
/// a rename performs actually run. The process is NOT associated with the
/// branch it operates on — exactly as a FUSE client serving `/branches/<id>/`
/// is, since it was registered against the mount's default branch.
fn overlay_with_security(
    enforce_posix: bool,
    uid: u32,
    gid: u32,
) -> (tempfile::TempDir, FsCore, PID, BranchId) {
    let temp = tempfile::TempDir::new().expect("tempdir");
    let lower = temp.path().join("lower");
    std::fs::create_dir_all(lower.join("src/deep")).expect("lower dirs");
    std::fs::write(lower.join("src/lib.rs"), "LOWER").expect("lower file");
    std::fs::create_dir_all(temp.path().join("backstore")).expect("backstore");
    let core = test_core_with_overlay_security(&temp, enforce_posix);
    let pid = core.register_process(1000, 1000, uid, gid);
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

// Regression: `sed -i` (and every atomic-save tool) on a lower-layer file
// writes a temp *in the file's directory* — a lower-only directory on an
// overlay — then renames the temp over the target. Through a FUSE host the
// create succeeded (the fd worked) but the temp was not resolvable by path,
// so the rename-over failed `ENOENT` and left the temp wedged: readdir listed
// it, `stat` saw it, but `unlink` answered `ENOENT`. Reproduced on gpu-server-002
// (issue 2026-11-12-...-undeletable-dirent-after-sed-i-rename). The source
// parent being lower-only is the case the other rename tests miss: they create
// at the branch root (always upper) and rename *into* a lower-only directory.
#[test]
fn rename_a_file_just_created_in_a_lower_only_directory() {
    let (_temp, core, pid, branch) = overlay();
    let p = Path::new;

    // sed's temp, created beside the lower file in the lower-only `/src` dir.
    let h = core
        .create_in_branch(branch, &pid, p("/src/sedTMPxx"), &rw_create())
        .expect("create a temp in a lower-only directory");
    core.write(&pid, h, 0, b"NEW").expect("write");
    core.close(&pid, h).expect("close");

    // The just-created temp must be resolvable by path, or rename/unlink/stat
    // of it all answer `NotFound`/`ENOENT` while readdir still lists it.
    assert!(
        core.getattr_in_branch(branch, &pid, p("/src/sedTMPxx")).is_ok(),
        "a file created in a lower-only directory is not resolvable by path"
    );

    // sed's rename-over: move the temp onto the existing lower file.
    core.rename_in_branch(branch, &pid, p("/src/sedTMPxx"), p("/src/lib.rs"))
        .expect("rename the created temp over a lower file in the same lower-only dir");

    assert!(core.getattr_in_branch(branch, &pid, p("/src/lib.rs")).is_ok());
    // The temp's old name is gone and leaves no wedged entry behind.
    assert!(core.getattr_in_branch(branch, &pid, p("/src/sedTMPxx")).is_err());
}

// The same as above, but through the exact operation sequence a FUSE host runs
// for `sed -i` on a lower-layer file in a lower-only directory: `create`
// (create_in_branch + set_mode, as `adapter::create` does), `write`, the
// `chown`/`chmod` `sed` copies the owner and mode with, then the rename — with
// the create handle still open, as `sed` keeps it. Reproduces the live
// gpu-server-002 failure that the back-to-back create+rename above does not.
#[test]
fn rename_after_the_full_fuse_create_sequence_in_a_lower_only_directory() {
    let (_temp, core, pid, branch) = overlay();
    let p = Path::new;

    // FUSE `create` of /src/sedTMPxx = create_in_branch + set_mode.
    let h = core
        .create_in_branch(branch, &pid, p("/src/sedTMPxx"), &rw_create())
        .expect("create a temp in a lower-only directory");
    core.set_mode_in_branch(branch, &pid, p("/src/sedTMPxx"), 0o600)
        .expect("set_mode after create (as adapter::create does)");
    core.write(&pid, h, 0, b"NEW CONTENT").expect("write");

    // sed copies the target's owner and mode onto the temp. The owner change
    // may be refused (non-root under enforce_posix_permissions); sed tolerates
    // that and proceeds, so the filesystem must too.
    let _ = core.set_owner_in_branch(branch, &pid, p("/src/sedTMPxx"), 1000, 1000);
    core.set_mode_in_branch(branch, &pid, p("/src/sedTMPxx"), 0o644)
        .expect("set_mode (chmod) before rename");

    // The created temp must still be resolvable by path for the rename.
    assert!(
        core.getattr_in_branch(branch, &pid, p("/src/sedTMPxx")).is_ok(),
        "the created temp became unresolvable after the create/chmod sequence"
    );

    // sed renames the temp over the target with the create handle STILL OPEN.
    core.rename_in_branch(branch, &pid, p("/src/sedTMPxx"), p("/src/lib.rs"))
        .expect("rename the created temp over a lower file after the full create sequence");
    core.close(&pid, h).expect("close");

    assert!(core.getattr_in_branch(branch, &pid, p("/src/lib.rs")).is_ok());
    assert!(core.getattr_in_branch(branch, &pid, p("/src/sedTMPxx")).is_err());
}

// Root-cause regression: a branch-explicit rename of a file in a lower-only
// subdirectory, under POSIX-permission enforcement, by a non-root process whose
// own branch is NOT the operated branch (the state of every FUSE client serving
// `/branches/<id>/`). `rename_in_branch_with` checked directory permissions on
// the source/destination parents via `check_dir_permissions`, which resolved
// the parent node in `branch_for_process(pid)` — the process's (default)
// branch — not the operated branch. The subdirectory's node exists only in the
// operated branch, so the lookup answered `NotFound` and the rename failed
// `ENOENT` (the undeletable-sed-temp bug on gpu-server-002). The branch root
// worked because its node id is shared across branches; the default branch
// worked because the process's branch *was* the operated branch.
#[test]
fn rename_in_a_lower_only_subdir_under_posix_enforcement_from_another_branch() {
    let (_temp, core, pid, branch) = overlay_with_security(true, 1000, 1000);
    let p = Path::new;

    // The process's own branch is the default, not `branch`.
    assert_ne!(
        branch,
        BranchId::DEFAULT,
        "the test must operate a non-default branch"
    );

    let h = core
        .create_in_branch(branch, &pid, p("/src/sedTMPxx"), &rw_create())
        .expect("create a temp in a lower-only directory");
    core.write(&pid, h, 0, b"NEW").expect("write");

    // The rename-over must not be refused as `NotFound`: the parent's
    // permissions must be checked in the operated branch, where it exists.
    core.rename_in_branch(branch, &pid, p("/src/sedTMPxx"), p("/src/lib.rs"))
        .expect("rename the created temp over a lower file (permission check must use the operated branch)");
    core.close(&pid, h).expect("close");

    assert!(core.getattr_in_branch(branch, &pid, p("/src/lib.rs")).is_ok());
    assert!(core.getattr_in_branch(branch, &pid, p("/src/sedTMPxx")).is_err());
}

// Regression (dogfood 2026-11-13): a symlink present in the workspace before the
// session — the `.git -> ../.repo/projects/<repo>.git` gitlink every repo in a
// `repro` workspace carries — has no node in the branch. `getattr_in_branch`
// falls through to the lower, so `lstat` correctly reported a symlink of the
// right size, but `readlink_in_branch` resolved only the branch's own nodes and
// answered `NotFound`. Through the FUSE host that surfaced as `readlink(2)`
// returning ENOENT for a link that plainly exists: `ls` printed `cannot read
// symbolic link '.git': No such file or directory`, and every `realpath()` walk
// of the link (git's lockfile probe among them) broke. Two concurrent dogfood
// sessions on gpu-server-002 reported it independently.
#[cfg(unix)]
#[test]
fn readlink_in_branch_reads_a_lower_only_symlink() {
    let (temp, core, pid, branch) = overlay();
    let p = Path::new;

    // A relative, gitlink-style symlink that lives only on the lower layer
    // (added after the core was built — the host lower is read live).
    std::os::unix::fs::symlink("../.repo/projects/x.git", temp.path().join("lower/.git"))
        .expect("create a lower-only symlink");

    // lstat already classifies it as a symlink (the getattr lower fallback).
    let attrs = core
        .getattr_in_branch(branch, &pid, p("/.git"))
        .expect("lstat the lower-only symlink");
    assert!(
        attrs.is_symlink,
        "a lower-only link must lstat as a symlink"
    );

    // readlink must return its target, not ENOENT.
    assert_eq!(
        core.readlink_in_branch(branch, &pid, p("/.git"))
            .expect("readlink a lower-only symlink"),
        "../.repo/projects/x.git"
    );

    // A lower-only regular file is not a symlink: readlink(2) says EINVAL, not
    // ENOENT — the distinction `realpath()` relies on to keep walking.
    assert!(matches!(
        core.readlink_in_branch(branch, &pid, p("/src/lib.rs")),
        Err(FsError::InvalidArgument)
    ));
}

// Regression (dogfood 2026-11-13): `copy_file_range` resolved the source and
// destination handles' nodes in `branch_for_process(pid)` instead of the branch
// each handle was opened in. A copy can arrive on a process whose own branch is
// not the operated one — the shell running `cat README > tmp` opens the `tmp`
// write handle, then forks+execs `cat`, which inherits the fd and issues the
// copy with its own (child) pid. Looking the nodes up in the caller's branch
// answered NotFound → the FUSE host returned ENOENT, which `cat` reports as
// "README.md: No such file or directory" and does not fall back from, so a
// `cmd > tmp && mv tmp file` atomic save silently truncated the file. Here the
// process's branch is the default while the handles live in `branch`.
#[test]
fn copy_file_range_resolves_in_the_handles_branch_not_the_process_branch() {
    let (_temp, core, pid, branch) = overlay();
    let p = Path::new;
    assert_ne!(
        branch,
        BranchId::DEFAULT,
        "handles must live on a non-default branch"
    );

    // src and dst both created IN `branch` (so Handle::branch == branch), while
    // the process itself is bound to the default branch.
    let src = core
        .create_in_branch(branch, &pid, p("/cfr_src.txt"), &rw_create())
        .expect("create src in branch");
    assert_eq!(core.write(&pid, src, 0, b"COPYDATA").expect("write src"), 8);
    let dst = core
        .create_in_branch(branch, &pid, p("/cfr_dst.txt"), &rw_create())
        .expect("create dst in branch");

    // The copy must resolve both nodes via the handles' branch, not the pid's.
    let copied = core
        .copy_file_range(&pid, src, dst, 0, 0, 8)
        .expect("copy_file_range must resolve nodes in the handles' branch");
    assert_eq!(copied, 8, "all 8 bytes copied");

    core.close(&pid, src).ok();
    core.close(&pid, dst).ok();
    // The destination grew to hold the copied bytes.
    let dst_attrs = core.getattr_in_branch(branch, &pid, p("/cfr_dst.txt")).expect("stat dst");
    assert_eq!(dst_attrs.len, 8, "destination holds the copied bytes");
}

// Regression (dogfood 2026-11-13): `listxattr(2)` on a file present only on the
// lower layer answered ENOENT. The file plainly exists, so POSIX requires an
// empty list, never ENOENT. Through the FUSE host the wrong errno made GNU `ls`
// unable to classify the entry, so it printed a `?` after the mode bits of
// every unmodified file in the workspace (`drwxr-xr-x? …`). `getxattr` for a
// missing attribute must likewise be ENODATA (NotFound), the same answer an
// in-branch file with no such attribute gives.
#[test]
fn xattr_queries_on_a_lower_only_file_do_not_answer_enoent() {
    let (_temp, core, pid, _branch) = overlay();
    let p = Path::new;

    // `/src/lib.rs` is written into the lower by the `overlay()` helper and has
    // no overlay node, so it is resolved through the lower fallback. The
    // pid-scoped calls resolve against the process's own (default) branch.
    let names = core
        .xattr_list(&pid, p("/src/lib.rs"))
        .expect("listxattr a lower-only file must not be ENOENT");
    assert!(names.is_empty(), "a lower file with no xattrs lists none");

    assert!(
        matches!(
            core.xattr_get(&pid, p("/src/lib.rs"), "user.absent"),
            Err(FsError::NotFound)
        ),
        "getxattr of a missing attr on a lower-only file is ENODATA (NotFound), not an error"
    );
}

// Root-cause regression: a branch-explicit metadata change (chmod / chown) on
// a file that exists only in the overlay's lower layer must copy the file up
// into the operated branch first, exactly as the non-branch `set_mode` /
// `set_owner` do via `ensure_overlay_copy_up`. They resolved the path (which
// succeeds for a lower-only file) and then looked the node up in the branch's
// node table, where a not-yet-copied-up file has no entry, and returned
// NotFound -> ENOENT. `chmod +x` / a Windows read-only-attribute change on a
// pristine workspace file failed with "No such file or directory". The WinFSP
// adapter serves EVERY op through these branch-explicit entry points, so this
// is the live chmod/chown path on Windows; on Linux FUSE it is reached through
// `/branches/<id>/` paths.
#[test]
fn set_mode_in_branch_copies_up_a_lower_only_file() {
    let (temp, core, pid, branch) = overlay();
    let p = Path::new;
    assert_ne!(
        branch,
        BranchId::DEFAULT,
        "the file must be changed in a branch the process is not bound to"
    );

    // `/src/lib.rs` is lower-only (written by `overlay()`, never copied up).
    core.set_mode_in_branch(branch, &pid, p("/src/lib.rs"), 0o600)
        .expect("chmod a lower-only file through /branches/<id>/ must copy it up, not ENOENT");

    let attrs = core
        .getattr_in_branch(branch, &pid, p("/src/lib.rs"))
        .expect("stat the chmod'd file");
    assert_eq!(attrs.mode_bits & 0o777, 0o600, "the new mode was applied");
    // Copy-up, not in-place: the lower layer is untouched.
    assert_eq!(
        std::fs::read_to_string(temp.path().join("lower/src/lib.rs")).unwrap(),
        "LOWER",
        "the lower file content is preserved"
    );
}

#[test]
fn set_owner_in_branch_copies_up_a_lower_only_file() {
    // Same defect as chmod, in the chown entry point. Root may chown; the
    // overlay() core does not enforce POSIX permissions.
    let (_temp, core, pid, branch) = overlay();
    let p = Path::new;
    assert_ne!(branch, BranchId::DEFAULT);

    core.set_owner_in_branch(branch, &pid, p("/src/lib.rs"), 1234, 5678)
        .expect("chown a lower-only file through /branches/<id>/ must copy it up, not ENOENT");

    let attrs = core
        .getattr_in_branch(branch, &pid, p("/src/lib.rs"))
        .expect("stat the chown'd file");
    assert_eq!(
        (attrs.uid, attrs.gid),
        (1234, 5678),
        "the new owner was applied"
    );
}

// Root-cause regression: a hard link whose SOURCE exists only in the overlay's
// lower layer (never copied up) must copy the source up and link the new name
// to it, as `ln <pristine-workspace-file> <new>` does. `link` / `link_in_branch`
// copied up the new link's PARENT but never the source, then looked the source
// node up in the branch table (where a not-yet-copied-up file has none) and
// returned NotFound -> ENOENT. Unlike the chmod/chown defect this also bites
// the mount-root (process-branch) path, so `ln` of a pristine file failed for a
// normal Linux FUSE session too.
#[test]
fn link_in_branch_hardlinks_a_lower_only_file() {
    let (temp, core, pid, branch) = overlay();
    let p = Path::new;
    assert_ne!(branch, BranchId::DEFAULT);

    // `/src/lib.rs` is lower-only. Hard link it to a new name in the branch.
    core.link_in_branch(branch, &pid, p("/src/lib.rs"), p("/src/lib_link.rs"))
        .expect(
            "hard link a lower-only source through /branches/<id>/ must copy it up, not ENOENT",
        );

    // Both names resolve and the content is the lower file's.
    assert!(core.getattr_in_branch(branch, &pid, p("/src/lib.rs")).is_ok());
    let link_attr = core
        .getattr_in_branch(branch, &pid, p("/src/lib_link.rs"))
        .expect("the new link resolves");
    assert_eq!(link_attr.nlink, 2, "both names share one inode (nlink==2)");
    // The lower layer is untouched.
    assert_eq!(
        std::fs::read_to_string(temp.path().join("lower/src/lib.rs")).unwrap(),
        "LOWER",
    );
}

#[test]
fn link_hardlinks_a_lower_only_file_on_the_process_branch() {
    // The non-branch `link` path (the mount root a real agent uses). The
    // process is bound to DEFAULT; the lower layer is visible there.
    let (_temp, core, pid, _branch) = overlay();
    let p = Path::new;
    core.link(&pid, p("/src/lib.rs"), p("/src/lib_link_root.rs"))
        .expect("hard link a lower-only source at the mount root must copy it up, not ENOENT");
    let link_attr = core.getattr(&pid, p("/src/lib_link_root.rs")).expect("the new link resolves");
    assert_eq!(link_attr.nlink, 2, "both names share one inode (nlink==2)");
}

// Root-cause regression: setting an extended attribute on a file that exists
// only in the overlay's lower layer must copy the file up first, exactly as
// chmod/chown/link do. xattr_set / xattr_remove resolved the node and then
// required it in the branch node table, which a not-yet-copied-up lower file
// has no entry in, so `setfattr <pristine-workspace-file>` failed ENOENT. The
// `ensure_overlay_copy_up` doc comment already lists setxattr/removexattr as
// callers, but the functions never called it.
#[test]
fn xattr_set_copies_up_a_lower_only_file() {
    let (temp, core, pid, _branch) = overlay();
    let p = Path::new;
    core.xattr_set(&pid, p("/src/lib.rs"), "user.test", b"hi")
        .expect("setxattr on a lower-only file must copy it up, not ENOENT");
    assert_eq!(
        core.xattr_get(&pid, p("/src/lib.rs"), "user.test").expect("getxattr"),
        b"hi",
    );
    // Copy-up, not in-place: the lower file content is untouched.
    assert_eq!(
        std::fs::read_to_string(temp.path().join("lower/src/lib.rs")).unwrap(),
        "LOWER",
    );
}

// Root-cause regression: the remaining branch-explicit mutating ops
// (truncate_in_branch, xattr_set_in_branch, xattr_remove_in_branch — the
// FSKit/WinFSP paths) must also copy a lower-only file up before mutating it.
// Each resolved the node and required it in the branch table (NotFound for a
// not-yet-copied-up lower file), so they failed ENOENT on a pristine file,
// exactly as set_mode_in_branch / link_in_branch did before their fixes.
#[test]
fn truncate_in_branch_copies_up_a_lower_only_file() {
    let (temp, core, pid, branch) = overlay();
    let p = Path::new;
    assert_ne!(branch, BranchId::DEFAULT);
    core.truncate_in_branch(branch, &pid, p("/src/lib.rs"), 2)
        .expect("truncate a lower-only file through /branches/<id>/ must copy it up, not ENOENT");
    let attrs = core
        .getattr_in_branch(branch, &pid, p("/src/lib.rs"))
        .expect("stat the truncated file");
    assert_eq!(attrs.len, 2, "the file was truncated to 2 bytes");
    // Copy-up, not in-place: the lower file is untouched.
    assert_eq!(
        std::fs::read_to_string(temp.path().join("lower/src/lib.rs")).unwrap(),
        "LOWER",
    );
}

#[test]
fn xattr_in_branch_set_then_remove_on_a_lower_only_file() {
    let (_temp, core, pid, branch) = overlay();
    let p = Path::new;
    assert_ne!(branch, BranchId::DEFAULT);
    // set must copy up the lower-only file, not ENOENT.
    core.xattr_set_in_branch(branch, &pid, p("/src/lib.rs"), "user.b", b"v")
        .expect("setxattr_in_branch on a lower-only file must copy it up, not ENOENT");
    assert_eq!(
        core.xattr_list_in_branch(branch, &pid, p("/src/lib.rs")).expect("listxattr"),
        vec!["user.b".to_string()],
    );
    // remove the attribute we just set (the file is now upper).
    core.xattr_remove_in_branch(branch, &pid, p("/src/lib.rs"), "user.b")
        .expect("removexattr_in_branch of an existing attr succeeds");
    assert!(
        core.xattr_list_in_branch(branch, &pid, p("/src/lib.rs"))
            .expect("listxattr")
            .is_empty()
    );
}
