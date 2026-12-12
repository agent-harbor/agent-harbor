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
//! whichever layer the object lives in. The core judges each directory by
//! what `stat` reports for it — the branch's node, or for a directory only
//! the lower layer has, the lower layer's owner, group and mode — and the
//! object by the owner `stat` reports for it, and copies nothing up to
//! judge them (`FsCore::check_lower_object_removal`). `unlink` of a
//! directory fails `EISDIR`, as for a directory of the branch
//! (<https://man7.org/linux/man-pages/man2/unlink.2.html>).
//!
//! Until 2026-12-12 `FsCore::unlink` (the FUSE and FSKit adapters' unlink,
//! and the interpose daemons' `Unlink`, `Unlinkat` and `Remove`),
//! `FsCore::unlink_in_branch` (a FUSE host's `/branches/<id>/`, WinFsp) and
//! `FsCore::rmdir` whited out a lower-only object with no permission check
//! at all, and `FsCore::unlink` a lower-only directory with all it holds.
//! A process could remove, from its view and from what the branch hands
//! back, a workspace file or directory in a directory it may not write: in
//! an interpose session, one another user owns. The first fix copied the
//! directory up and judged the copy, as `FsCore::rmdir_in_branch` judged
//! the copy it makes of the directory it removes; outside an interpose
//! session a copy-up hands the copy to the caller, so another user's
//! directory, sticky or not, still let the caller remove what it held, and
//! a refusal left the caller's copy behind.

use super::*;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The uid running the tests, which owns the lower layer.
fn runner() -> u32 {
    // SAFETY: `getuid(2)` takes no arguments and cannot fail.
    unsafe { libc::getuid() }
}

/// A uid that is not the runner's, nor in its group: a user that owns
/// nothing in the lower layer.
fn other_than_runner() -> u32 {
    if runner() == 4242 { 4243 } else { 4242 }
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

/// Directories of the lower layer, each holding the file `victim.txt` and
/// the empty directory `empty`, all the runner's, with the mode each is
/// given once they are in it:
///
/// - `locked` (0555): nobody may write it, its owner included;
/// - `unsearchable` (0776): another user may write it but not search it;
/// - `open` (0755): its owner may write it, nobody else;
/// - `sticky` (1777): everybody may write it, and only the owner of an
///   entry or of the directory may remove the entry.
///
/// `unsearchable` also holds the directory `inner` (0777), with a
/// `victim.txt` and an `empty` of its own: a directory another user may
/// write but not reach.
const LOWER_DIRECTORIES: [(&str, u32); 5] = [
    ("unsearchable/inner", 0o777),
    ("locked", 0o555),
    ("unsearchable", 0o776),
    ("open", 0o755),
    ("sticky", 0o1777),
];

/// An overlay over [`LOWER_DIRECTORIES`] with POSIX permissions enforced,
/// as a branch mount runs (`ah-fs-snapshots-daemon::build_fs_config`), and
/// two processes: `pid`, of the user the test names, and `owner`, of the
/// runner, which looks at what is left.
struct Workspace {
    temp: tempfile::TempDir,
    core: FsCore,
    pid: PID,
    owner: PID,
}

impl Workspace {
    fn as_user(uid: u32) -> Self {
        let temp = tempfile::TempDir::new().expect("tempdir");
        for (dir, mode) in LOWER_DIRECTORIES {
            let dir = temp.path().join("lower").join(dir);
            std::fs::create_dir_all(dir.join("empty")).expect("lower directories");
            std::fs::write(dir.join("victim.txt"), b"KEEP").expect("lower file");
            set_mode(&dir, mode);
        }
        std::fs::create_dir_all(temp.path().join("backstore")).expect("backstore");
        let core = test_core_with_overlay_security(&temp, true);
        let pid = core.register_process(1000, 1000, uid, uid);
        let owner = core.register_process(1001, 1001, runner(), runner());
        Workspace {
            temp,
            core,
            pid,
            owner,
        }
    }

    fn host(&self, rel: &str) -> PathBuf {
        self.temp.path().join("lower").join(rel)
    }

    /// A branch of the workspace, for the branch-explicit entry points.
    fn branch(&self) -> BranchId {
        let snapshot = self.core.snapshot_create(None).expect("snapshot");
        self.core.branch_create_from_snapshot(snapshot, None).expect("branch")
    }

    /// The process removes neither `victim.txt` nor `empty` from `dir`
    /// through any entry point, each refusing it `EACCES`, and nothing is
    /// left changed ([`Self::assert_kept`]).
    fn assert_removals_refused(&self, dir: &str) {
        let branch = self.branch();
        let file = PathBuf::from(format!("/{dir}/victim.txt"));
        let empty = PathBuf::from(format!("/{dir}/empty"));
        let refusals = [
            ("unlink", self.core.unlink(&self.pid, &file)),
            ("check_rmdir", self.core.check_rmdir(&self.pid, &empty)),
            ("rmdir", self.core.rmdir(&self.pid, &empty)),
            (
                "unlink_in_branch",
                self.core.unlink_in_branch(branch, &self.pid, &file),
            ),
            (
                "check_rmdir_in_branch",
                self.core.check_rmdir_in_branch(branch, &self.pid, &empty),
            ),
            (
                "rmdir_in_branch",
                self.core.rmdir_in_branch(branch, &self.pid, &empty),
            ),
        ];
        for (entry_point, result) in refusals {
            assert!(
                matches!(result, Err(FsError::AccessDenied)),
                "{entry_point} in /{dir} by uid {}: {result:?}",
                self.core.user_for_process(&self.pid).expect("registered").uid
            );
        }
        self.assert_kept(None, dir);
        self.assert_kept(Some(branch), dir);
    }

    /// `victim.txt` and `empty` are still in `dir` in the view of `branch`
    /// (the processes' own when `None`) and on the host as they were, and
    /// `dir` is still the lower layer's, the runner's with its mode: a
    /// refusal copies nothing up, so it leaves no copy of the directory
    /// that is the caller's.
    fn assert_kept(&self, branch: Option<BranchId>, dir: &str) {
        let getattr = |path: &str| match branch {
            None => self.core.getattr(&self.owner, Path::new(path)),
            Some(branch) => self.core.getattr_in_branch(branch, &self.owner, Path::new(path)),
        };
        for name in ["victim.txt", "empty"] {
            let path = format!("/{dir}/{name}");
            let found = getattr(&path);
            assert!(found.is_ok(), "{path} left the view: {found:?}");
        }
        let attrs = getattr(&format!("/{dir}")).expect("directory");
        let (_, mode) = LOWER_DIRECTORIES
            .into_iter()
            .find(|(name, _)| *name == dir)
            .expect("a lower directory");
        assert_eq!(
            (attrs.uid, attrs.mode() & 0o7777),
            (runner(), mode),
            "/{dir} is no longer the lower layer's"
        );
        if branch.is_none() {
            // Nor did a refusal leave a whiteout behind: the directory
            // lists both.
            let mut names: Vec<String> = self
                .core
                .readdir_plus(&self.owner, Path::new(&format!("/{dir}")))
                .expect("list")
                .into_iter()
                .map(|(entry, _)| entry.name)
                .filter(|name| name != "inner")
                .collect();
            names.sort();
            assert_eq!(names, ["empty", "victim.txt"], "/{dir} lists");
        }
        let host = std::fs::read(self.host(&format!("{dir}/victim.txt"))).expect("host file");
        assert_eq!(host, b"KEEP", "the host's /{dir}/victim.txt changed");
        assert!(
            self.host(&format!("{dir}/empty")).is_dir(),
            "the host's /{dir}/empty is gone"
        );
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

#[test]
fn removal_of_a_lower_object_needs_write_permission_on_its_directory() {
    Workspace::as_user(other_than_runner()).assert_removals_refused("locked");
}

#[test]
fn removal_of_a_lower_object_needs_search_permission_on_its_directory() {
    Workspace::as_user(other_than_runner()).assert_removals_refused("unsearchable");
}

/// The directory holding the object may be written, but one above it, which
/// only the lower layer has too, may not be searched.
#[test]
fn removal_of_a_lower_object_needs_search_permission_on_the_directories_above_it() {
    Workspace::as_user(other_than_runner()).assert_removals_refused("unsearchable/inner");
}

/// Another user's directory that its owner alone may write: a copy-up would
/// hand it to the caller, so the caller would pass as its owner.
#[test]
fn removal_from_a_directory_another_user_owns_needs_its_write_permission() {
    Workspace::as_user(other_than_runner()).assert_removals_refused("open");
}

#[test]
fn removal_from_a_sticky_directory_needs_to_own_the_object_or_the_directory() {
    Workspace::as_user(other_than_runner()).assert_removals_refused("sticky");
}

/// The lower file gets the answer it gets once it is the branch's own: a
/// copy made by an open for writing is refused in the same directory.
#[test]
fn a_lower_file_and_its_copy_get_the_same_answer() {
    let w = Workspace::as_user(runner());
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

/// Where the caller owns the directory, the lower file is removed from the
/// view (both entry points), in a plain and in a sticky directory, and the
/// host keeps it.
#[test]
fn a_lower_file_in_a_writable_directory_is_removed_from_the_view_only() {
    for dir in ["open", "sticky"] {
        let path = PathBuf::from(format!("/{dir}/victim.txt"));
        let w = Workspace::as_user(runner());
        w.core.unlink(&w.pid, &path).expect("unlink");
        assert!(matches!(
            w.core.getattr(&w.pid, &path),
            Err(FsError::NotFound)
        ));

        let w = Workspace::as_user(runner());
        let branch = w.branch();
        w.core.unlink_in_branch(branch, &w.pid, &path).expect("unlink_in_branch");
        assert!(matches!(
            w.core.getattr_in_branch(branch, &w.pid, &path),
            Err(FsError::NotFound)
        ));
        assert_eq!(
            std::fs::read(w.host(&format!("{dir}/victim.txt"))).expect("host"),
            b"KEEP"
        );
    }
}

/// Where the caller owns the directory, the lower directory is removed from
/// the view (both entry points), in a plain and in a sticky directory, and
/// the host keeps it.
#[test]
fn a_lower_directory_in_a_writable_directory_is_removed_from_the_view_only() {
    for dir in ["open", "sticky"] {
        let path = PathBuf::from(format!("/{dir}/empty"));
        let w = Workspace::as_user(runner());
        w.core.check_rmdir(&w.pid, &path).expect("check_rmdir");
        w.core.rmdir(&w.pid, &path).expect("rmdir");
        assert!(matches!(
            w.core.getattr(&w.pid, &path),
            Err(FsError::NotFound)
        ));

        let w = Workspace::as_user(runner());
        let branch = w.branch();
        w.core
            .check_rmdir_in_branch(branch, &w.pid, &path)
            .expect("check_rmdir_in_branch");
        w.core.rmdir_in_branch(branch, &w.pid, &path).expect("rmdir_in_branch");
        assert!(matches!(
            w.core.getattr_in_branch(branch, &w.pid, &path),
            Err(FsError::NotFound)
        ));
        assert!(
            w.host(&format!("{dir}/empty")).is_dir(),
            "the host's directory is gone"
        );
    }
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
    let s = Interposed::new(other_than_runner(), 0o755);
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
    let s = Interposed::new(other_than_runner(), 0o1777);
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
        let s = Interposed::new(other_than_runner(), mode);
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
    let s = Interposed::new(runner(), 0o555);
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
        let s = Interposed::new(runner(), mode);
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
