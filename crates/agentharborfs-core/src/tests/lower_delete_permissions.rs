// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deleting a file that only the overlay's lower layer has needs what
//! deleting a file of the branch needs: write and search permission on the
//! directory that holds its name.
//!
//! POSIX `unlink(2)` fails `EACCES` when "search permission is denied for a
//! component of the path prefix, or write permission is denied on the
//! directory containing the directory entry to be removed"
//! (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/unlink.html>),
//! whichever layer the file lives in. The core judges that directory by the
//! node the branch serves for it, copied up and owned as copy-up owns it
//! (`FsCore::copy_up_from_lower_in_branch`), as a create in it is judged.
//!
//! Until 2026-12-12 `FsCore::unlink` (the FUSE and FSKit adapters' unlink,
//! and the interpose daemons' `Unlinkat`/`Remove`) and
//! `FsCore::unlink_in_branch` (WinFsp, `/.branches/<id>/`) whited out a
//! lower-only file with no permission check at all. A process could remove,
//! from its view and from what the branch hands back, a workspace file in a
//! directory it may not write: in an interpose session, one another user
//! owns.

use super::*;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Directories of the lower layer, each holding `victim.txt`, with the mode
/// it is given once the file is in it:
///
/// - `locked` (0555): nobody may write it, its owner included;
/// - `unsearchable` (0600): nobody may search it;
/// - `open` (0755): its owner may write it.
const LOWER_DIRECTORIES: [(&str, u32); 3] =
    [("locked", 0o555), ("unsearchable", 0o600), ("open", 0o755)];

/// An overlay over [`LOWER_DIRECTORIES`] with POSIX permissions enforced,
/// as a branch mount runs (`ah-fs-snapshots-daemon::build_fs_config`), and
/// a process that is neither root nor, when the runner is root, the lower
/// tree's owner.
struct Workspace {
    temp: tempfile::TempDir,
    core: FsCore,
    pid: PID,
}

impl Workspace {
    fn new() -> Self {
        let temp = tempfile::TempDir::new().expect("tempdir");
        for (dir, mode) in LOWER_DIRECTORIES {
            let dir = temp.path().join("lower").join(dir);
            std::fs::create_dir_all(&dir).expect("lower directory");
            std::fs::write(dir.join("victim.txt"), b"KEEP").expect("lower file");
            set_mode(&dir, mode);
        }
        std::fs::create_dir_all(temp.path().join("backstore")).expect("backstore");
        let core = test_core_with_overlay_security(&temp, true);
        let pid = core.register_process(1000, 1000, 1000, 1000);
        Workspace { temp, core, pid }
    }

    fn host(&self, rel: &str) -> PathBuf {
        self.temp.path().join("lower").join(rel)
    }

    /// A branch of the workspace, for the branch-explicit entry points.
    fn branch(&self) -> BranchId {
        let snapshot = self.core.snapshot_create(None).expect("snapshot");
        self.core.branch_create_from_snapshot(snapshot, None).expect("branch")
    }

    /// The file is still in the view of `branch` (the process's own when
    /// `None`), and on the host as it was.
    ///
    /// Seen once its directory is searchable again: a refused removal may
    /// have copied the directory up, and the copy is the caller's, so the
    /// caller may change its mode (and cannot look inside it before, when
    /// it is the `unsearchable` one).
    fn assert_kept(&self, branch: Option<BranchId>, dir: &str) {
        let dir_path = format!("/{dir}");
        let path = format!("/{dir}/victim.txt");
        let found = match branch {
            None => {
                self.core.set_mode(&self.pid, Path::new(&dir_path), 0o755).expect("chmod");
                self.core.getattr(&self.pid, Path::new(&path))
            }
            Some(branch) => {
                self.core
                    .set_mode_in_branch(branch, &self.pid, Path::new(&dir_path), 0o755)
                    .expect("chmod");
                self.core.getattr_in_branch(branch, &self.pid, Path::new(&path))
            }
        };
        assert!(found.is_ok(), "{path} left the view: {found:?}");
        let host = std::fs::read(self.host(&format!("{dir}/victim.txt"))).expect("host file");
        assert_eq!(host, b"KEEP", "the host's {path} changed");
    }
}

impl Drop for Workspace {
    /// Writable and searchable again, so a runner that is not root can
    /// remove the temporary directory.
    fn drop(&mut self) {
        for (dir, _) in LOWER_DIRECTORIES {
            set_mode(&self.host(dir), 0o755);
        }
    }
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

#[test]
fn unlink_of_a_lower_file_needs_write_permission_on_its_directory() {
    let w = Workspace::new();
    let result = w.core.unlink(&w.pid, Path::new("/locked/victim.txt"));
    assert!(
        matches!(result, Err(FsError::AccessDenied)),
        "unlink in a directory the caller may not write: {result:?}"
    );
    w.assert_kept(None, "locked");
    // Nor did the refusal leave a whiteout behind: the directory lists it.
    let names: Vec<String> = w
        .core
        .readdir_plus(&w.pid, Path::new("/locked"))
        .expect("list")
        .into_iter()
        .map(|(entry, _)| entry.name)
        .collect();
    assert_eq!(names, ["victim.txt"]);
}

#[test]
fn unlink_of_a_lower_file_needs_search_permission_on_its_directory() {
    let w = Workspace::new();
    let result = w.core.unlink(&w.pid, Path::new("/unsearchable/victim.txt"));
    assert!(
        matches!(result, Err(FsError::AccessDenied)),
        "unlink in a directory the caller may not search: {result:?}"
    );
    w.assert_kept(None, "unsearchable");
}

#[test]
fn unlink_in_branch_of_a_lower_file_needs_write_permission_on_its_directory() {
    let w = Workspace::new();
    let branch = w.branch();
    for dir in ["locked", "unsearchable"] {
        let path = format!("/{dir}/victim.txt");
        let result = w.core.unlink_in_branch(branch, &w.pid, Path::new(&path));
        assert!(
            matches!(result, Err(FsError::AccessDenied)),
            "unlink_in_branch {path}: {result:?}"
        );
        w.assert_kept(Some(branch), dir);
    }
}

/// The lower file gets the answer it gets once it is the branch's own: a
/// copy made by an open for writing is refused in the same directory.
#[test]
fn a_lower_file_and_its_copy_get_the_same_answer() {
    let w = Workspace::new();
    let path = Path::new("/locked/victim.txt");
    let opts = OpenOptions {
        read: true,
        write: true,
        ..Default::default()
    };
    let handle = w.core.open(&w.pid, path, &opts).expect("open copies the file up");
    w.core.close(&w.pid, handle).expect("close");
    assert!(matches!(
        w.core.unlink(&w.pid, path),
        Err(FsError::AccessDenied)
    ));
    w.assert_kept(None, "locked");
}

/// Where the caller may write the directory, the lower file is removed from
/// the view (both entry points), and the host keeps it.
#[test]
fn a_lower_file_in_a_writable_directory_is_removed_from_the_view_only() {
    let w = Workspace::new();
    let path = Path::new("/open/victim.txt");
    w.core.unlink(&w.pid, path).expect("unlink");
    assert!(matches!(
        w.core.getattr(&w.pid, path),
        Err(FsError::NotFound)
    ));

    let w = Workspace::new();
    let branch = w.branch();
    w.core.unlink_in_branch(branch, &w.pid, path).expect("unlink_in_branch");
    assert!(matches!(
        w.core.getattr_in_branch(branch, &w.pid, path),
        Err(FsError::NotFound)
    ));
    assert_eq!(
        std::fs::read(w.host("open/victim.txt")).expect("host"),
        b"KEEP"
    );
}

// ── The interpose session ────────────────────────────────────────────────
//
// Workspace paths are host paths, and the interposed copy-up of a directory
// keeps the host's owner (`FsCore::copy_up_for_move`,
// `register_lower_copyup_node`), so a directory another user owns stays
// theirs: the case the interpose daemons' `Unlinkat`/`Remove` reach.

/// An interpose session over a workspace holding `shared/victim.txt`
/// (`shared` 0755, owned by the runner), with POSIX permissions enforced,
/// and a process of user `uid`.
struct Interposed {
    ws: tempfile::TempDir,
    _bs: tempfile::TempDir,
    core: FsCore,
    pid: PID,
}

impl Interposed {
    fn new(uid: u32) -> Self {
        use crate::config::{
            MaterializationMode, OutsideWorkspacePolicy, PathPolicyConfig, SecurityPolicy,
        };
        let ws = tempfile::tempdir().expect("workspace");
        let bs = tempfile::tempdir().expect("backstore");
        std::fs::create_dir_all(ws.path().join("shared")).expect("lower directory");
        std::fs::write(ws.path().join("shared/victim.txt"), b"KEEP").expect("lower file");
        set_mode(&ws.path().join("shared"), 0o755);
        // A temporary directory is 0700: searchable by every user here.
        set_mode(ws.path(), 0o755);
        let runner = std::fs::metadata(ws.path()).expect("workspace").uid();
        let core = FsCore::new(FsConfig {
            interpose: InterposeConfig {
                enabled: true,
                ..Default::default()
            },
            overlay: OverlayConfig {
                enabled: true,
                lower_root: Some(ws.path().to_path_buf()),
                copyup_mode: CopyUpMode::Lazy,
                visible_subdir: None,
                materialization: MaterializationMode::Lazy,
                require_reflink: false,
                path_policy: PathPolicyConfig {
                    workspace_roots: vec![ws.path().to_path_buf()],
                    writable_carveouts: vec![],
                    overlay_paths: vec![],
                    blacklisted_paths: vec![],
                    default_outside_policy: OutsideWorkspacePolicy::ReadOnly,
                },
            },
            backstore: BackstoreMode::HostFs {
                root: bs.path().to_path_buf(),
                prefer_native_snapshots: false,
            },
            security: SecurityPolicy {
                enforce_posix_permissions: true,
                default_uid: runner,
                default_gid: runner,
                ..Default::default()
            },
            case_sensitivity: CaseSensitivity::Sensitive,
            ..Default::default()
        })
        .expect("interpose core");
        let pid = core.register_process(4242, 0, uid, uid);
        Interposed {
            ws,
            _bs: bs,
            core,
            pid,
        }
    }

    /// The uid running the tests, which owns the workspace.
    fn runner() -> u32 {
        // SAFETY: `getuid(2)` takes no arguments and cannot fail.
        unsafe { libc::getuid() }
    }

    /// A uid that is not the runner's.
    fn other_than_runner() -> u32 {
        if Self::runner() == 4242 { 4243 } else { 4242 }
    }

    fn victim(&self) -> PathBuf {
        self.ws.path().join("shared/victim.txt")
    }
}

#[test]
fn an_interposed_unlink_needs_write_permission_on_a_directory_another_user_owns() {
    let s = Interposed::new(Interposed::other_than_runner());
    let result = s.core.unlink(&s.pid, &s.victim());
    assert!(
        matches!(result, Err(FsError::AccessDenied)),
        "unlink in the runner's 0755 directory by another user: {result:?}"
    );
    assert!(s.core.getattr(&s.pid, &s.victim()).is_ok(), "left the view");
    assert_eq!(std::fs::read(s.victim()).expect("host file"), b"KEEP");
}

#[test]
fn an_interposed_unlink_by_the_directory_owner_removes_the_file_from_the_view() {
    let s = Interposed::new(Interposed::runner());
    s.core.unlink(&s.pid, &s.victim()).expect("the owner may remove names there");
    assert!(matches!(
        s.core.getattr(&s.pid, &s.victim()),
        Err(FsError::NotFound)
    ));
    assert_eq!(std::fs::read(s.victim()).expect("host file"), b"KEEP");
}
