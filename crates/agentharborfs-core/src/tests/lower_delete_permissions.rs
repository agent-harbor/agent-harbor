// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Removing an object that only the overlay's lower layer has needs what
//! removing one of the branch needs: search permission on the directories
//! above it, write permission on the directory that holds its name, and in
//! a sticky directory, owning the object or the directory.
//!
//! POSIX `unlink(2)` and `rmdir(2)` fail `EACCES` when "search permission
//! is denied for a component of the path prefix, or write permission is
//! denied on the directory containing the directory entry to be removed",
//! and in a directory with `S_ISVTX` set when the process owns neither the
//! object nor the directory (XBD "Directory Protection")
//! (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/unlink.html>,
//! <https://pubs.opengroup.org/onlinepubs/9799919799/functions/rmdir.html>),
//! whichever layer the object lives in. The core judges that directory by
//! the node the branch serves for it, copied up and owned as copy-up owns
//! it (`FsCore::copy_up_lower_object_in_branch`), as a create in it is
//! judged, and the object by the owner `stat` reports for it. `unlink` of a
//! directory fails `EISDIR`, as for a directory of the branch
//! (<https://man7.org/linux/man-pages/man2/unlink.2.html>).
//!
//! Until 2026-12-12 `FsCore::unlink` (the FUSE and FSKit adapters' unlink,
//! and the interpose daemons' `Unlink`, `Unlinkat` and `Remove`),
//! `FsCore::unlink_in_branch` (WinFsp, `/.branches/<id>/`) and
//! `FsCore::rmdir` whited out a lower-only object with no permission check
//! at all, and `FsCore::unlink` a lower-only directory with all it holds.
//! A process could remove, from its view and from what the branch hands
//! back, a workspace file or directory in a directory it may not write: in
//! an interpose session, one another user owns.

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

    /// Give the lower directory `dir` the empty directory `name`, keeping
    /// the mode `dir` has.
    fn add_lower_directory(&self, dir: &str, name: &str) {
        let host = self.host(dir);
        let mode = std::fs::metadata(&host).expect("lower directory").permissions().mode();
        set_mode(&host, 0o755);
        std::fs::create_dir(host.join(name)).expect("lower directory");
        set_mode(&host, mode & 0o7777);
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

#[test]
fn rmdir_of_a_lower_directory_needs_write_permission_on_its_directory() {
    let w = Workspace::new();
    w.add_lower_directory("locked", "empty");
    let path = Path::new("/locked/empty");
    let check = w.core.check_rmdir(&w.pid, path);
    let result = w.core.rmdir(&w.pid, path);
    assert!(
        matches!(result, Err(FsError::AccessDenied)),
        "rmdir in a directory the caller may not write: {result:?}"
    );
    assert!(
        matches!(check, Err(FsError::AccessDenied)),
        "check_rmdir answers as rmdir does: {check:?}"
    );
    // The branch-explicit entry point, which copies the directory up to
    // judge it, gives the same answer.
    let branch = w.branch();
    let result = w.core.rmdir_in_branch(branch, &w.pid, path);
    assert!(
        matches!(result, Err(FsError::AccessDenied)),
        "rmdir_in_branch: {result:?}"
    );
    w.core.set_mode(&w.pid, Path::new("/locked"), 0o755).expect("chmod");
    let found = w.core.getattr(&w.pid, path);
    assert!(found.is_ok(), "{path:?} left the view: {found:?}");
    assert!(
        w.host("locked/empty").is_dir(),
        "the host's directory is gone"
    );
}

/// Where the caller may write the directory, the lower directory is
/// removed from the view, and the host keeps it.
#[test]
fn a_lower_directory_in_a_writable_directory_is_removed_from_the_view_only() {
    let w = Workspace::new();
    w.add_lower_directory("open", "empty");
    let path = Path::new("/open/empty");
    w.core.check_rmdir(&w.pid, path).expect("check_rmdir");
    w.core.rmdir(&w.pid, path).expect("rmdir");
    assert!(matches!(
        w.core.getattr(&w.pid, path),
        Err(FsError::NotFound)
    ));
    assert!(
        w.host("open/empty").is_dir(),
        "the host's directory is gone"
    );
}

// ── The interpose session ────────────────────────────────────────────────
//
// Workspace paths are host paths, and the interposed copy-up of a directory
// keeps the host's owner (`FsCore::copy_up_for_move`,
// `register_lower_copyup_node`), so a directory another user owns stays
// theirs: the case the interpose daemons' `Unlinkat`/`Remove` reach.

/// An interpose session over a workspace holding `shared/victim.txt` and
/// the empty directory `shared/empty`, all owned by the runner and `shared`
/// with the mode `shared_mode`, with POSIX permissions enforced, and a
/// process of user `uid`.
struct Interposed {
    ws: tempfile::TempDir,
    _bs: tempfile::TempDir,
    core: FsCore,
    pid: PID,
}

impl Interposed {
    fn new(uid: u32, shared_mode: u32) -> Self {
        use crate::config::{
            MaterializationMode, OutsideWorkspacePolicy, PathPolicyConfig, SecurityPolicy,
        };
        let ws = tempfile::tempdir().expect("workspace");
        let bs = tempfile::tempdir().expect("backstore");
        std::fs::create_dir_all(ws.path().join("shared/empty")).expect("lower directories");
        std::fs::write(ws.path().join("shared/victim.txt"), b"KEEP").expect("lower file");
        set_mode(&ws.path().join("shared"), shared_mode);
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

    fn path(&self, rel: &str) -> PathBuf {
        self.ws.path().join(rel)
    }

    /// `rel` is still in the session's view, and on the host as it was.
    fn assert_kept(&self, rel: &str) {
        let path = self.path(rel);
        let found = self.core.getattr(&self.pid, &path);
        assert!(found.is_ok(), "{rel} left the view: {found:?}");
        if path.is_dir() {
            return;
        }
        assert_eq!(
            std::fs::read(&path).expect("host file"),
            b"KEEP",
            "{rel} changed"
        );
    }
}

impl Drop for Interposed {
    /// Writable again, so a runner that is not root can remove the
    /// workspace.
    fn drop(&mut self) {
        set_mode(&self.path("shared"), 0o755);
    }
}

#[test]
fn an_interposed_unlink_needs_write_permission_on_a_directory_another_user_owns() {
    let s = Interposed::new(Interposed::other_than_runner(), 0o755);
    let result = s.core.unlink(&s.pid, &s.path("shared/victim.txt"));
    assert!(
        matches!(result, Err(FsError::AccessDenied)),
        "unlink in the runner's 0755 directory by another user: {result:?}"
    );
    s.assert_kept("shared/victim.txt");
}

/// In the runner's sticky directory, which everyone may write, another
/// user may make names but not remove the runner's.
#[test]
fn an_interposed_unlink_in_a_sticky_directory_needs_to_own_the_file_or_the_directory() {
    let s = Interposed::new(Interposed::other_than_runner(), 0o1777);
    let result = s.core.unlink(&s.pid, &s.path("shared/victim.txt"));
    assert!(
        matches!(result, Err(FsError::AccessDenied)),
        "unlink of the runner's file in the runner's sticky directory by another user: {result:?}"
    );
    s.assert_kept("shared/victim.txt");
}

#[test]
fn an_interposed_rmdir_of_a_lower_directory_needs_to_be_allowed_by_its_directory() {
    for mode in [0o755, 0o1777] {
        let s = Interposed::new(Interposed::other_than_runner(), mode);
        let empty = s.path("shared/empty");
        let check = s.core.check_rmdir(&s.pid, &empty);
        let result = s.core.rmdir(&s.pid, &empty);
        assert!(
            matches!(result, Err(FsError::AccessDenied)),
            "rmdir in the runner's {mode:o} directory by another user: {result:?}"
        );
        assert!(
            matches!(check, Err(FsError::AccessDenied)),
            "check_rmdir answers as rmdir does in {mode:o}: {check:?}"
        );
        s.assert_kept("shared/empty");
    }
}

/// `unlink` of a directory only the lower layer has is refused as for a
/// directory of the branch, so the interpose daemons' `remove()` falls back
/// to `rmdir`, which removes only an empty one: not, with the directory,
/// the files of a directory the caller may not remove them from.
///
/// The directory is still the lower layer's alone when it is unlinked:
/// nothing before has copied it up.
#[test]
fn an_interposed_unlink_of_a_lower_directory_is_refused_as_a_directory() {
    let s = Interposed::new(Interposed::runner(), 0o555);
    let shared = s.path("shared");
    let result = s.core.unlink(&s.pid, &shared);
    assert!(
        matches!(result, Err(FsError::IsADirectory)),
        "unlink of a directory: {result:?}"
    );
    let result = s.core.rmdir(&s.pid, &shared);
    assert!(
        matches!(result, Err(FsError::DirectoryNotEmpty)),
        "rmdir of a directory with entries: {result:?}"
    );
    s.assert_kept("shared/victim.txt");
    s.assert_kept("shared/empty");
    // Nor is the file the caller may not remove directly removed.
    let result = s.core.unlink(&s.pid, &s.path("shared/victim.txt"));
    assert!(
        matches!(result, Err(FsError::AccessDenied)),
        "unlink in a directory nobody may write: {result:?}"
    );
    s.assert_kept("shared/victim.txt");
}

/// The owner of the directory, and of what it holds, removes both from the
/// view, in a plain and in a sticky directory, and the host keeps them.
#[test]
fn an_interposed_removal_by_the_owner_removes_the_objects_from_the_view() {
    for mode in [0o755, 0o1777] {
        let s = Interposed::new(Interposed::runner(), mode);
        let (victim, empty) = (s.path("shared/victim.txt"), s.path("shared/empty"));
        s.core.unlink(&s.pid, &victim).expect("the owner may remove a file there");
        s.core.check_rmdir(&s.pid, &empty).expect("check_rmdir");
        s.core.rmdir(&s.pid, &empty).expect("the owner may remove a directory there");
        for gone in [&victim, &empty] {
            let found = s.core.getattr(&s.pid, gone);
            assert!(
                matches!(found, Err(FsError::NotFound)),
                "{gone:?} in {mode:o}: {found:?}"
            );
        }
        assert_eq!(std::fs::read(&victim).expect("host file"), b"KEEP");
        assert!(empty.is_dir(), "the host's directory is gone");
    }
}
