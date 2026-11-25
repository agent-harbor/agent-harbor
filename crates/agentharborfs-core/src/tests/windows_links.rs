// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Links in the branch (Windows-Sandbox-Transparency M2).
//!
//! `Local-Sandboxing-on-Windows.md` § 1.2: a symbolic link, junction or
//! mount point created in the workspace is "a link stored in the branch.
//! Following it resolves through the session's own view, and the resolved
//! target is classified (§ 5.2) like any other path."  These tests pin that
//! on `FsCore` directly, through the same entry points the Windows interpose
//! daemon calls (`fd_open_windows_resolve_target`, `create_link`,
//! `link_query`, `stat`, `lstat`, `mkdir`, `rmdir`):
//!
//! * a link is a node in the branch — never a reparse point in the
//!   backstore, which the kernel would follow to the HOST target
//!   (measured in milestone M1, closed by M2);
//! * it is followed anywhere in a path, relative and absolute targets
//!   alike (also measured in M1);
//! * what it leads to is classified: the workspace is served from the
//!   branch, a blacklisted target is denied, a read-only passthrough target
//!   is read from the host and never written;
//! * opened with `O_NOFOLLOW` (`FILE_FLAG_OPEN_REPARSE_POINT`) it is the
//!   link itself, which reports its reparse tag.
//!
//! The tests that need nothing Windows-specific (relative targets) run on
//! every platform, since the interpose daemons on Linux and macOS resolve
//! paths through the same code.

use super::*;
use crate::config::{
    BackstoreMode, CopyUpMode, FsConfig, InterposeConfig, MaterializationMode,
    OutsideWorkspacePolicy, OverlayConfig, PathPolicyConfig,
};
use crate::error::FsError;
use crate::platform::{O_CREAT, O_NOFOLLOW, O_RDONLY, O_TRUNC, O_WRONLY};
use crate::{LinkKind, WindowsOpenTarget};
use std::path::{Path, PathBuf};

const PID: u32 = 4242;

/// A Windows-interpose-shaped session: workspace `ws` (the lower layer, with
/// `tdir\inner.txt` = `INNER` and `tfile.txt` = `TFILE`), a HostFs backstore
/// `bs`, an out-of-workspace read-only passthrough directory `out` (with
/// `outside.txt`), and a blacklisted directory `secret` (with `key`).
/// Also the session of the interpose tests in `windows_identity`.
pub(super) struct Session {
    pub(super) ws: tempfile::TempDir,
    bs: tempfile::TempDir,
    pub(super) out: tempfile::TempDir,
    secret: tempfile::TempDir,
    pub(super) core: FsCore,
    pub(super) pid: PID,
}

impl Session {
    pub(super) fn new() -> Self {
        Self::new_in(None)
    }

    /// [`Self::new`] with every directory under `base` when given (a volume
    /// that generates 8.3 names, for the short-name tests).
    fn new_in(base: Option<&Path>) -> Self {
        Self::new_prepared(base, |_| {})
    }

    /// [`Self::new_in`], with `prepare` given the host workspace once it is
    /// seeded and before the session starts — to give it what the session
    /// must find there when it does.
    pub(super) fn new_prepared(base: Option<&Path>, prepare: impl FnOnce(&Path)) -> Self {
        let tempdir = |what: &str| match base {
            Some(base) => tempfile::tempdir_in(base).expect(what),
            None => tempfile::tempdir().expect(what),
        };
        let ws = tempdir("workspace");
        let bs = tempdir("backstore");
        let out = tempdir("outside");
        let secret = tempdir("secret");
        std::fs::create_dir_all(ws.path().join("tdir")).unwrap();
        std::fs::write(ws.path().join("tdir").join("inner.txt"), "INNER").unwrap();
        std::fs::write(ws.path().join("tfile.txt"), "TFILE").unwrap();
        std::fs::write(out.path().join("outside.txt"), "OUTSIDE").unwrap();
        std::fs::write(secret.path().join("key"), "SECRET").unwrap();
        prepare(ws.path());
        let core = FsCore::new(FsConfig {
            interpose: InterposeConfig {
                enabled: true,
                max_copy_bytes: 1024 * 1024,
                require_reflink: false,
                allow_windows_reparse: false,
                safety_net_subst: true,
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
                    blacklisted_paths: vec![secret.path().to_path_buf()],
                    default_outside_policy: OutsideWorkspacePolicy::ReadOnly,
                },
            },
            backstore: BackstoreMode::HostFs {
                root: bs.path().to_path_buf(),
                prefer_native_snapshots: false,
            },
            // As the interpose daemon configures it: case-insensitive on
            // Windows, sensitive elsewhere.
            case_sensitivity: crate::config::default_case_sensitivity_for_host(),
            ..Default::default()
        })
        .expect("create FsCore");
        let pid = core.register_process(PID, 0, 0, 0);
        Session {
            ws,
            bs,
            out,
            secret,
            core,
            pid,
        }
    }

    pub(super) fn ws(&self, rel: &str) -> PathBuf {
        self.ws.path().join(rel)
    }

    /// `rel` in the path-mirrored upper, under the backstore root.
    pub(super) fn bs(&self, rel: &str) -> PathBuf {
        crate::storage::path_mirrored_upper(self.bs.path()).join(rel)
    }

    pub(super) fn open(&self, path: &Path, flags: u32) -> Result<WindowsOpenTarget, FsError> {
        self.core.fd_open_windows_resolve_target(PID, path, flags)
    }

    /// Open `path` for reading and return the content of the object served.
    fn read(&self, path: &Path) -> Result<String, FsError> {
        let target = self.open(path, O_RDONLY)?;
        Ok(std::fs::read_to_string(&target.path).expect("read the served object"))
    }

    /// Create (truncate) `path` for writing; return where the bytes land.
    fn create(&self, path: &Path) -> Result<PathBuf, FsError> {
        Ok(self.open(path, O_WRONLY | O_CREAT | O_TRUNC)?.path)
    }

    /// Is the backstore entry at `rel` a reparse point (or symlink)?  It must
    /// never be: the kernel would follow it.
    fn backstore_has_link_at(&self, rel: &str) -> bool {
        std::fs::symlink_metadata(self.bs(rel))
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    }
}

// ── Relative targets: every platform ───────────────────────────────────────

#[test]
fn a_relative_directory_symlink_is_followed_in_the_middle_of_a_path() {
    let s = Session::new();
    s.core.symlink(&s.pid, "tdir", &s.ws("l_symdir")).expect("create link");

    assert_eq!(
        s.read(&s.ws("l_symdir").join("inner.txt")).unwrap(),
        "INNER"
    );
    let stat = s.core.stat(&s.pid, &s.ws("l_symdir").join("inner.txt")).expect("stat");
    assert_eq!(stat.st_size, 5);
}

#[test]
fn a_write_through_a_directory_symlink_lands_in_the_branch_copy_of_its_target() {
    let s = Session::new();
    s.core.symlink(&s.pid, "tdir", &s.ws("l_symdir")).expect("create link");

    let landed = s.create(&s.ws("l_symdir").join("new.txt")).expect("create through link");
    assert_eq!(landed, s.bs("tdir").join("new.txt"));
    assert!(
        !s.ws("tdir").join("new.txt").exists(),
        "the write must stay in the branch, not reach the host workspace"
    );
    // The branch sees the file under the target's own name.
    assert!(s.core.stat(&s.pid, &s.ws("tdir").join("new.txt")).is_ok());
}

#[test]
fn a_file_symlink_is_followed_at_the_final_component() {
    let s = Session::new();
    s.core.symlink(&s.pid, "tfile.txt", &s.ws("l_symfile")).expect("create link");

    assert_eq!(s.read(&s.ws("l_symfile")).unwrap(), "TFILE");
    // `..` in a relative target resolves against the link's directory.
    s.core.mkdir(&s.pid, &s.ws("sub"), 0o755).expect("mkdir");
    s.core
        .symlink(&s.pid, "../tfile.txt", &s.ws("sub").join("up"))
        .expect("create link");
    assert_eq!(s.read(&s.ws("sub").join("up")).unwrap(), "TFILE");
}

#[test]
fn stat_follows_a_link_and_lstat_reports_it() {
    let s = Session::new();
    s.core.symlink(&s.pid, "tdir", &s.ws("l_symdir")).expect("create link");

    let followed = s.core.stat(&s.pid, &s.ws("l_symdir")).expect("stat");
    assert_eq!(
        followed.st_mode & crate::platform::S_IFMT,
        crate::platform::S_IFDIR
    );
    let link = s.core.lstat(&s.pid, &s.ws("l_symdir")).expect("lstat");
    assert_eq!(
        link.st_mode & crate::platform::S_IFMT,
        crate::platform::S_IFLNK
    );
}

#[test]
fn mkdir_through_a_link_creates_the_directory_in_its_target() {
    let s = Session::new();
    s.core.symlink(&s.pid, "tdir", &s.ws("l_symdir")).expect("create link");

    s.core
        .mkdir(&s.pid, &s.ws("l_symdir").join("made"), 0o755)
        .expect("mkdir through link");
    let made = s.core.stat(&s.pid, &s.ws("tdir").join("made")).expect("stat target");
    assert_eq!(
        made.st_mode & crate::platform::S_IFMT,
        crate::platform::S_IFDIR
    );
}

#[test]
fn a_link_cycle_ends_in_too_many_symlinks() {
    let s = Session::new();
    s.core.symlink(&s.pid, "b", &s.ws("a")).unwrap();
    s.core.symlink(&s.pid, "a", &s.ws("b")).unwrap();

    match s.open(&s.ws("a").join("x"), O_RDONLY) {
        Err(FsError::TooManySymlinks) => {}
        other => panic!("expected TooManySymlinks for a link cycle, got {other:?}"),
    }
}

#[test]
fn opening_a_link_itself_serves_a_placeholder_that_is_not_a_reparse_point() {
    let s = Session::new();
    s.core.symlink(&s.pid, "tfile.txt", &s.ws("l_symfile")).expect("create link");

    let target = s.open(&s.ws("l_symfile"), O_RDONLY | O_NOFOLLOW).expect("open the link");
    assert_eq!(target.path, s.bs("l_symfile"));
    assert_eq!(
        target.reparse_tag,
        agentharborfs_proto::messages::IO_REPARSE_TAG_SYMLINK
    );
    let meta = std::fs::symlink_metadata(&target.path).expect("placeholder exists");
    assert!(
        meta.is_file() && meta.len() == 0,
        "an empty placeholder file"
    );
    assert!(!s.backstore_has_link_at("l_symfile"));

    // Following it is an ordinary open with no reparse tag.
    let followed = s.open(&s.ws("l_symfile"), O_RDONLY).expect("open through the link");
    assert_eq!(followed.reparse_tag, 0);
    assert_eq!(followed.path, s.bs("tfile.txt"));
}

// ── Windows link objects ─────────────────────────────────────────────────

#[test]
fn a_junction_is_a_link_node_and_never_a_reparse_point_in_the_backstore() {
    let s = Session::new();
    // `mklink /J`: an empty directory, then a mount point on it.
    s.core.mkdir(&s.pid, &s.ws("l_junc"), 0o755).expect("mkdir");
    // The directory is opened (materialising its backstore copy) before the
    // reparse point is set, exactly as `mklink /J` does.
    s.open(&s.ws("l_junc"), O_WRONLY).expect("open the directory");
    let target = format!(r"\??\{}", s.ws("tdir").display());
    s.core
        .create_link(&s.pid, &s.ws("l_junc"), &target, LinkKind::Junction, true)
        .expect("set the mount point");

    assert_eq!(
        s.core.link_query(&s.pid, &s.ws("l_junc")).expect("query"),
        (target.clone(), LinkKind::Junction)
    );
    assert!(
        !s.backstore_has_link_at("l_junc"),
        "never a reparse point in the backstore"
    );

    // Through it: reads see the target, writes land in the branch copy.
    assert_eq!(s.read(&s.ws("l_junc").join("inner.txt")).unwrap(), "INNER");
    let landed = s.create(&s.ws("l_junc").join("via.txt")).expect("write through junction");
    assert_eq!(landed, s.bs("tdir").join("via.txt"));
    assert!(
        !s.ws("tdir").join("via.txt").exists(),
        "the host workspace is untouched"
    );

    // The link itself is a directory-shaped placeholder with the mount-point tag.
    let link = s.open(&s.ws("l_junc"), O_RDONLY | O_NOFOLLOW).expect("open the junction");
    assert_eq!(
        link.reparse_tag,
        agentharborfs_proto::messages::IO_REPARSE_TAG_MOUNT_POINT
    );
    assert!(link.path.is_dir());
}

#[test]
fn a_reparse_point_follows_ntfs_rules_on_the_object_it_is_set_on() {
    let s = Session::new();
    let target = format!(r"\??\{}", s.ws("tdir").display());

    // A directory must be empty.
    s.core.mkdir(&s.pid, &s.ws("full"), 0o755).unwrap();
    s.create(&s.ws("full").join("child.txt")).unwrap();
    match s.core.create_link(&s.pid, &s.ws("full"), &target, LinkKind::Junction, true) {
        Err(FsError::DirectoryNotEmpty) => {}
        other => panic!("expected DirectoryNotEmpty, got {other:?}"),
    }
    // A junction cannot be set on a file.
    match s.core.create_link(
        &s.pid,
        &s.ws("tfile.txt"),
        &target,
        LinkKind::Junction,
        true,
    ) {
        Err(FsError::NotADirectory) => {}
        other => panic!("expected NotADirectory, got {other:?}"),
    }
    // A symbolic link set on a directory is a directory symbolic link.
    s.core.mkdir(&s.pid, &s.ws("empty"), 0o755).unwrap();
    s.core
        .create_link(&s.pid, &s.ws("empty"), "tdir", LinkKind::Symlink, true)
        .expect("symlink on an empty directory");
    assert_eq!(
        s.core.link_query(&s.pid, &s.ws("empty")).unwrap().1,
        LinkKind::DirectorySymlink
    );
    // Not a link: InvalidArgument (what `FSCTL_GET_REPARSE_POINT` reports
    // as "not a reparse point").
    match s.core.link_query(&s.pid, &s.ws("tdir")) {
        Err(FsError::InvalidArgument) => {}
        other => panic!("expected InvalidArgument for a plain directory, got {other:?}"),
    }
}

#[test]
fn absolute_windows_targets_are_accepted_and_followed() {
    let s = Session::new();
    let abs = s.ws("tdir").display().to_string();
    s.core
        .create_link(
            &s.pid,
            &s.ws("l_abs"),
            &abs,
            LinkKind::DirectorySymlink,
            false,
        )
        .expect("an absolute target is accepted");
    assert_eq!(s.read(&s.ws("l_abs").join("inner.txt")).unwrap(), "INNER");

    // The NT spelling `CreateSymbolicLinkW` stores, and the POSIX-API route.
    let nt = format!(r"\??\{abs}");
    s.core
        .create_link(
            &s.pid,
            &s.ws("l_nt"),
            &nt,
            LinkKind::DirectorySymlink,
            false,
        )
        .unwrap();
    assert_eq!(
        s.create(&s.ws("l_nt").join("w.txt")).unwrap(),
        s.bs("tdir").join("w.txt")
    );
    s.core
        .symlink(&s.pid, &abs, &s.ws("l_posix"))
        .expect("symlink(2) with a drive path");
    assert_eq!(s.read(&s.ws("l_posix").join("inner.txt")).unwrap(), "INNER");
}

#[cfg(windows)]
#[test]
fn a_target_spelled_in_another_case_still_reaches_the_workspace() {
    let s = Session::new();
    // NTFS compares names without case: `c:\USERS\…\TDIR` is the workspace's
    // `tdir`, and the write must land in the branch, not on the host.
    let shouted = s.ws("tdir").display().to_string().to_uppercase();
    s.core
        .create_link(
            &s.pid,
            &s.ws("l_case"),
            &shouted,
            LinkKind::DirectorySymlink,
            false,
        )
        .unwrap();
    // The backstore is NTFS too, so the served path may keep the link's
    // spelling of the remaining components: compare without case.
    let landed = s.create(&s.ws("l_case").join("w.txt")).unwrap();
    assert_eq!(
        landed.display().to_string().to_lowercase(),
        s.bs("tdir").join("w.txt").display().to_string().to_lowercase()
    );
    assert!(!s.ws("tdir").join("w.txt").exists());
    assert!(s.bs("tdir").join("w.txt").exists());
}

#[test]
fn a_link_out_of_the_workspace_is_classified_by_its_target() {
    let s = Session::new();
    let target = format!(r"\??\{}", s.out.path().display());
    s.core.mkdir(&s.pid, &s.ws("l_out"), 0o755).unwrap();
    s.core
        .create_link(&s.pid, &s.ws("l_out"), &target, LinkKind::Junction, true)
        .unwrap();

    // Read-only passthrough: read from the host...
    let read = s.open(&s.ws("l_out").join("outside.txt"), O_RDONLY).unwrap();
    assert_eq!(read.path, s.out.path().join("outside.txt"));
    // ...never written, with the error a direct write to it gets.
    match s.create(&s.ws("l_out").join("via.txt")) {
        Err(FsError::AccessDenied) => {}
        other => {
            panic!("a write through a link to a read-only directory must be denied, got {other:?}")
        }
    }
    assert!(!s.out.path().join("via.txt").exists());
}

#[test]
fn a_link_into_the_blacklist_stays_denied() {
    let s = Session::new();
    let abs = s.secret.path().display().to_string();
    s.core
        .create_link(
            &s.pid,
            &s.ws("l_secret"),
            &abs,
            LinkKind::DirectorySymlink,
            false,
        )
        .unwrap();

    match s.open(&s.ws("l_secret").join("key"), O_RDONLY) {
        Err(FsError::AccessDenied) => {}
        other => panic!("a blacklisted target must stay denied through a link, got {other:?}"),
    }
    match s.core.stat(&s.pid, &s.ws("l_secret").join("key")) {
        Err(FsError::AccessDenied) => {}
        other => panic!("stat through a link into the blacklist must be denied, got {other:?}"),
    }
}

#[test]
fn rmdir_removes_a_directory_link_and_not_its_target() {
    let s = Session::new();
    s.core
        .create_link(
            &s.pid,
            &s.ws("l_dir"),
            "tdir",
            LinkKind::DirectorySymlink,
            false,
        )
        .unwrap();

    s.core
        .rmdir(&s.pid, &s.ws("l_dir"))
        .expect("RemoveDirectoryW on a directory link");
    assert!(matches!(
        s.core.lstat(&s.pid, &s.ws("l_dir")),
        Err(FsError::NotFound)
    ));
    assert_eq!(s.read(&s.ws("tdir").join("inner.txt")).unwrap(), "INNER");
}

#[test]
fn an_empty_target_is_refused_for_a_windows_link() {
    let s = Session::new();
    match s.core.create_link(&s.pid, &s.ws("l_empty"), "", LinkKind::Symlink, false) {
        Err(FsError::InvalidArgument) => {}
        other => panic!("expected InvalidArgument, got {other:?}"),
    }
}

// ── The target spelling rules ────────────────────────────────────────────

#[cfg(windows)]
#[test]
fn reparse_target_spellings_become_host_paths() {
    assert_eq!(
        FsCore::link_target_host_spelling(r"\??\C:\ws\tdir"),
        r"C:\ws\tdir"
    );
    assert_eq!(
        FsCore::link_target_host_spelling(r"\\?\C:\ws\tdir"),
        r"C:\ws\tdir"
    );
    assert_eq!(
        FsCore::link_target_host_spelling(r"\??\UNC\srv\share\d"),
        r"\\srv\share\d"
    );
    assert_eq!(
        FsCore::link_target_host_spelling(r"\??\unc\srv\share"),
        r"\\srv\share"
    );
    assert_eq!(
        FsCore::link_target_host_spelling(r"\??\Volume{0000}\d"),
        r"\\?\Volume{0000}\d"
    );
    assert_eq!(FsCore::link_target_host_spelling("a/b"), r"a\b");

    let link = Path::new(r"C:\ws\sub\link");
    assert_eq!(
        FsCore::link_target_path(link, "tdir"),
        PathBuf::from(r"C:\ws\sub\tdir")
    );
    assert_eq!(
        FsCore::link_target_path(link, r"..\x"),
        PathBuf::from(r"C:\ws\x")
    );
    assert_eq!(
        FsCore::link_target_path(link, r"\top"),
        PathBuf::from(r"C:\top")
    );
    assert_eq!(
        FsCore::link_target_path(link, r"\??\D:\d"),
        PathBuf::from(r"D:\d")
    );
}

// ── Directory listings (Windows-Sandbox-Transparency M3) ──────────────────

#[test]
fn a_listing_reports_each_link_with_its_kind() {
    let s = Session::new();
    s.core.symlink(&s.pid, "tfile.txt", &s.ws("l_symfile")).unwrap();
    s.core
        .create_link(
            &s.pid,
            &s.ws("l_symdir"),
            "tdir",
            LinkKind::DirectorySymlink,
            false,
        )
        .unwrap();
    s.core.mkdir(&s.pid, &s.ws("l_junc"), 0o755).unwrap();
    let target = format!(r"\??\{}", s.ws("tdir").display());
    s.core
        .create_link(&s.pid, &s.ws("l_junc"), &target, LinkKind::Junction, true)
        .unwrap();

    let entries = s.core.readdir_plus(&s.pid, s.ws.path()).expect("list the workspace");
    let kind_of = |name: &str| {
        entries
            .iter()
            .find(|(entry, _)| entry.name == name)
            .unwrap_or_else(|| panic!("{name} is listed"))
            .0
            .link_kind
    };
    assert_eq!(kind_of("l_symfile"), Some(LinkKind::Symlink));
    assert_eq!(kind_of("l_symdir"), Some(LinkKind::DirectorySymlink));
    assert_eq!(kind_of("l_junc"), Some(LinkKind::Junction));
    // Not links: from the branch and from the lower layer alike.
    assert_eq!(kind_of("tdir"), None);
    assert_eq!(kind_of("tfile.txt"), None);
}

// ── FSCTL_DELETE_REPARSE_POINT (Windows-Sandbox-Transparency M3) ──────────

#[test]
fn deleting_the_reparse_data_of_a_junction_leaves_an_empty_directory() {
    let s = Session::new();
    s.core.mkdir(&s.pid, &s.ws("l_junc"), 0o755).unwrap();
    let target = format!(r"\??\{}", s.ws("tdir").display());
    s.core
        .create_link(&s.pid, &s.ws("l_junc"), &target, LinkKind::Junction, true)
        .unwrap();
    // The caller's handle: the link itself, served on a placeholder.
    s.open(&s.ws("l_junc"), O_WRONLY | O_NOFOLLOW).expect("open the junction");

    assert_eq!(
        s.core.delete_link(&s.pid, &s.ws("l_junc")).ok(),
        Some(LinkKind::Junction)
    );
    match s.core.link_query(&s.pid, &s.ws("l_junc")) {
        Err(FsError::InvalidArgument) => {}
        other => panic!("no longer a link: {other:?}"),
    }
    let stat = s.core.lstat(&s.pid, &s.ws("l_junc")).expect("still there");
    assert_eq!(
        stat.st_mode & crate::platform::S_IFMT,
        crate::platform::S_IFDIR
    );
    assert!(
        s.core.readdir_plus(&s.pid, &s.ws("l_junc")).unwrap().is_empty(),
        "an empty directory, not a view of the old target"
    );
    // The target is untouched, and a second delete finds no link.
    assert_eq!(s.read(&s.ws("tdir").join("inner.txt")).unwrap(), "INNER");
    assert!(matches!(
        s.core.delete_link(&s.pid, &s.ws("l_junc")),
        Err(FsError::InvalidArgument)
    ));
    assert!(s.bs("l_junc").is_dir() && !s.backstore_has_link_at("l_junc"));
}

#[test]
fn deleting_the_reparse_data_of_a_file_symlink_leaves_an_empty_file() {
    let s = Session::new();
    s.core.symlink(&s.pid, "tfile.txt", &s.ws("l_symfile")).unwrap();
    assert_eq!(
        s.core.delete_link(&s.pid, &s.ws("l_symfile")).ok(),
        Some(LinkKind::Symlink)
    );
    let stat = s.core.lstat(&s.pid, &s.ws("l_symfile")).expect("still there");
    assert_eq!(
        stat.st_mode & crate::platform::S_IFMT,
        crate::platform::S_IFREG
    );
    assert_eq!(stat.st_size, 0);
    assert_eq!(s.read(&s.ws("l_symfile")).unwrap(), "", "an empty file");
    assert_eq!(s.read(&s.ws("tfile.txt")).unwrap(), "TFILE");
}

#[test]
fn deleting_reparse_data_from_a_plain_object_is_refused() {
    let s = Session::new();
    assert!(matches!(
        s.core.delete_link(&s.pid, &s.ws("tdir")),
        Err(FsError::InvalidArgument)
    ));
    assert!(matches!(
        s.core.delete_link(&s.pid, &s.ws("tfile.txt")),
        Err(FsError::InvalidArgument)
    ));
}

// ── 8.3 short spellings of a target (Windows-Sandbox-Transparency M3) ─────

/// The DOS (8.3) alias of the last component of `path`, when its volume
/// made one.
#[cfg(windows)]
fn short_alias_of(path: &Path) -> Option<String> {
    use ah_win_short_names::{Lookup, win32};
    match win32::find_entry(&win32::verbatim(&path.to_string_lossy())) {
        Lookup::Found {
            short: Some(short), ..
        } => Some(short),
        _ => None,
    }
}

/// A scratch directory on a volume that generates 8.3 names (this host's
/// NTFS system drive; a ReFS Dev Drive makes none), or `None`.
#[cfg(windows)]
fn base_with_short_names() -> Option<tempfile::TempDir> {
    let mut candidates = vec![std::env::temp_dir()];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join("Temp"));
    }
    candidates.into_iter().find_map(|base| {
        let dir = tempfile::tempdir_in(base).ok()?;
        let probe = tempfile::tempdir_in(dir.path()).ok()?;
        short_alias_of(probe.path()).map(|_| dir)
    })
}

/// `path` with its last component spelled by its 8.3 alias.
#[cfg(windows)]
fn short_spelling(path: &Path) -> PathBuf {
    path.with_file_name(short_alias_of(path).expect("an 8.3 alias"))
}

#[cfg(windows)]
#[test]
fn a_target_spelled_with_short_names_reaches_the_workspace() {
    let Some(base) = base_with_short_names() else {
        tracing::warn!("skipped: no volume here generates 8.3 names");
        return;
    };
    let s = Session::new_in(Some(base.path()));
    let ws_short = short_spelling(s.ws.path());
    assert_ne!(ws_short, s.ws.path(), "the workspace has a short spelling");

    // An existing directory, through the short spelling.
    let target = format!(r"\??\{}", ws_short.join("tdir").display());
    s.core
        .create_link(
            &s.pid,
            &s.ws("l_short"),
            &target,
            LinkKind::DirectorySymlink,
            false,
        )
        .unwrap();
    assert_eq!(s.read(&s.ws("l_short").join("inner.txt")).unwrap(), "INNER");
    let landed = s.create(&s.ws("l_short").join("via.txt")).expect("write through it");
    assert_eq!(landed, s.bs("tdir").join("via.txt"), "lands in the branch");
    assert!(!s.ws("tdir").join("via.txt").exists(), "never on the host");

    // A directory that exists only in the branch.
    s.core.mkdir(&s.pid, &s.ws("newdir"), 0o755).unwrap();
    let target = format!(r"\??\{}", ws_short.join("newdir").display());
    s.core
        .create_link(
            &s.pid,
            &s.ws("l_new"),
            &target,
            LinkKind::DirectorySymlink,
            false,
        )
        .unwrap();
    let landed = s.create(&s.ws("l_new").join("n.txt")).expect("create through it");
    assert_eq!(landed, s.bs("newdir").join("n.txt"));
}

#[cfg(windows)]
#[test]
fn a_target_spelled_with_short_names_into_the_blacklist_stays_denied() {
    let Some(base) = base_with_short_names() else {
        tracing::warn!("skipped: no volume here generates 8.3 names");
        return;
    };
    let s = Session::new_in(Some(base.path()));
    let secret_short = short_spelling(s.secret.path());
    assert_ne!(secret_short, s.secret.path());
    let target = format!(r"\??\{}", secret_short.join("key").display());
    s.core
        .create_link(&s.pid, &s.ws("l_key"), &target, LinkKind::Symlink, false)
        .unwrap();
    match s.open(&s.ws("l_key"), O_RDONLY) {
        Err(FsError::AccessDenied) => {}
        other => panic!("a blacklisted target spelled short must stay denied, got {other:?}"),
    }
}

// ── Links in a branch served by the WinFsp adapter (Windows-Sandbox-Transparency M4) ──
//
// WinFsp resolves the links it is told about itself (`ResolveReparsePoints`)
// and hands its file system already-resolved paths, so the adapter drives the
// branch-explicit entry points below, with no `expand_branch_links`.

/// A plain (non-interpose) core with one branch, case-insensitive as the
/// WinFsp host's Windows configuration is.
fn winfsp_branch() -> (FsCore, BranchId, PID) {
    let core = FsCore::new(FsConfig {
        case_sensitivity: crate::config::CaseSensitivity::InsensitivePreserving,
        ..FsConfig::default()
    })
    .expect("FsCore::new");
    let pid = core.register_process_identity_simple(PID, 0, 0);
    let snapshot = core.snapshot_create(None).expect("snapshot");
    let branch = core.branch_create_from_snapshot(snapshot, None).expect("branch");
    (core, branch, pid)
}

fn create_empty_file_in_branch(core: &FsCore, branch: BranchId, pid: &PID, path: &str) {
    let opts = crate::OpenOptions {
        read: true,
        write: true,
        create: true,
        truncate: false,
        append: false,
        share: Vec::new(),
        stream: None,
    };
    let handle = core.create_in_branch(branch, pid, Path::new(path), &opts).expect("create");
    core.close(pid, handle).expect("close");
}

#[test]
fn a_reparse_point_set_in_a_branch_is_a_link_node_with_ntfs_rules() {
    let (core, branch, pid) = winfsp_branch();
    let p = Path::new;
    // `mklink /J`: an empty directory, then a mount point on it.
    core.mkdir_in_branch(branch, &pid, p("/junc"), 0o755).unwrap();
    core.set_link_in_branch(branch, &pid, p("/junc"), r"\??\C:\t", LinkKind::Junction)
        .unwrap();
    assert_eq!(
        core.link_query_in_branch(branch, &pid, p("/junc")).unwrap(),
        (r"\??\C:\t".to_string(), LinkKind::Junction)
    );
    // A symbolic link set on a directory is a directory symbolic link; on a
    // file, a file symbolic link.
    core.mkdir_in_branch(branch, &pid, p("/symdir"), 0o755).unwrap();
    core.set_link_in_branch(branch, &pid, p("/symdir"), "t", LinkKind::Symlink)
        .unwrap();
    assert_eq!(
        core.link_query_in_branch(branch, &pid, p("/symdir")).unwrap().1,
        LinkKind::DirectorySymlink
    );
    create_empty_file_in_branch(&core, branch, &pid, "/symfile");
    core.set_link_in_branch(branch, &pid, p("/symfile"), "f", LinkKind::Symlink)
        .unwrap();
    assert_eq!(
        core.link_query_in_branch(branch, &pid, p("/symfile")).unwrap().1,
        LinkKind::Symlink
    );
    // NTFS's rules: no junction on a file, no link on a non-empty directory,
    // no replacing a link with one of another tag, never an empty target.
    create_empty_file_in_branch(&core, branch, &pid, "/file");
    assert!(matches!(
        core.set_link_in_branch(branch, &pid, p("/file"), "x", LinkKind::Junction),
        Err(FsError::NotADirectory)
    ));
    core.mkdir_in_branch(branch, &pid, p("/full"), 0o755).unwrap();
    core.mkdir_in_branch(branch, &pid, p("/full/child"), 0o755).unwrap();
    assert!(matches!(
        core.set_link_in_branch(branch, &pid, p("/full"), "x", LinkKind::Junction),
        Err(FsError::DirectoryNotEmpty)
    ));
    assert!(matches!(
        core.set_link_in_branch(branch, &pid, p("/junc"), "x", LinkKind::Symlink),
        Err(FsError::InvalidArgument)
    ));
    assert!(matches!(
        core.set_link_in_branch(branch, &pid, p("/symdir"), "", LinkKind::Symlink),
        Err(FsError::InvalidArgument)
    ));
    // A plain object is no link.
    assert!(matches!(
        core.link_query_in_branch(branch, &pid, p("/file")),
        Err(FsError::InvalidArgument)
    ));
}

#[test]
fn deleting_a_branch_links_reparse_data_leaves_the_plain_object() {
    let (core, branch, pid) = winfsp_branch();
    let p = Path::new;
    core.mkdir_in_branch(branch, &pid, p("/junc"), 0o755).unwrap();
    core.set_link_in_branch(branch, &pid, p("/junc"), r"\??\C:\t", LinkKind::Junction)
        .unwrap();
    assert_eq!(
        core.delete_link_in_branch(branch, &pid, p("/junc")).ok(),
        Some(LinkKind::Junction)
    );
    let attrs = core.getattr_in_branch(branch, &pid, p("/junc")).unwrap();
    assert!(
        attrs.is_dir && !attrs.is_symlink,
        "an empty directory stays behind"
    );
    assert!(matches!(
        core.delete_link_in_branch(branch, &pid, p("/junc")),
        Err(FsError::InvalidArgument)
    ));
}

#[test]
fn a_branch_path_crosses_a_link_only_through_a_component_before_the_last() {
    let (core, branch, pid) = winfsp_branch();
    let p = Path::new;
    core.mkdir_in_branch(branch, &pid, p("/a"), 0o755).unwrap();
    core.mkdir_in_branch(branch, &pid, p("/a/l"), 0o755).unwrap();
    // No link node anywhere yet: free, and false.
    assert!(!core.branch_path_crosses_link(branch, p("/a/l/x")));
    core.set_link_in_branch(branch, &pid, p("/a/l"), "t", LinkKind::Symlink)
        .unwrap();
    assert!(core.branch_path_crosses_link(branch, p("/a/l/x")));
    assert!(
        core.branch_path_crosses_link(branch, p("/A/L/x/y")),
        "case-insensitive"
    );
    assert!(
        !core.branch_path_crosses_link(branch, p("/a/l")),
        "the link itself"
    );
    assert!(!core.branch_path_crosses_link(branch, p("/a/other/x")));
    assert!(!core.branch_path_crosses_link(branch, p("/")));
}

// ── Links already in the workspace: the branch's lower layer ─────────────
//
// A junction or symbolic link that is in the host workspace before the
// session is in the overlay's lower layer, not a node of the branch.  § 1.2
// asks the same of it as of a link the session creates: a path through it
// is followed through the session's own view and classified where it
// leads, so the link's path and its target's path name one branch object.
// Until 2026-10-05 the host kernel followed it to the HOST target, and a
// write through it copied the file up a second time under the link's path.
#[cfg(windows)]
mod lower_layer_links {
    use super::*;
    use crate::config::CopyUpMode;
    use agentharborfs_proto::messages::{IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK};

    /// `mklink /J link target` on the host — no privilege needed.
    fn host_junction(link: &Path, target: &Path) {
        use ah_process_output::ReliableOutput;
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let output = std::process::Command::new(Path::new(&system_root).join(r"System32\cmd.exe"))
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .reliable_output()
            .expect("run mklink");
        assert!(output.status.success(), "mklink /J: {output:?}");
    }

    /// Relative host symbolic links — `dir_link` to the directory
    /// `dir_target`, `file_link` to the file `file_target` — when the host
    /// lets this user create them (developer mode or the privilege);
    /// `false` when it does not.
    fn host_symlinks(
        dir_link: &Path,
        dir_target: &str,
        file_link: &Path,
        file_target: &str,
    ) -> bool {
        std::os::windows::fs::symlink_dir(dir_target, dir_link).is_ok()
            && std::os::windows::fs::symlink_file(file_target, file_link).is_ok()
    }

    fn write(path: &Path, content: &str) {
        std::fs::write(path, content).expect("write the served object");
    }

    #[test]
    fn a_path_through_a_lower_junction_and_its_targets_path_are_one_file() {
        let s = Session::new();
        host_junction(&s.ws("l_hostjunc"), &s.ws("tdir"));

        // Written through the target's path, read through the link's.
        write(
            &s.create(&s.ws("tdir").join("inner.txt")).unwrap(),
            "CHANGED",
        );
        let through = s.open(&s.ws("l_hostjunc").join("inner.txt"), O_RDONLY).unwrap();
        assert_eq!(through.path, s.bs("tdir").join("inner.txt"));
        assert_eq!(
            s.read(&s.ws("l_hostjunc").join("inner.txt")).unwrap(),
            "CHANGED"
        );

        // Created through the link, seen under the target's name.
        let landed = s.create(&s.ws("l_hostjunc").join("new.txt")).expect("create through link");
        assert_eq!(landed, s.bs("tdir").join("new.txt"));
        write(&landed, "NEW");
        assert_eq!(s.read(&s.ws("tdir").join("new.txt")).unwrap(), "NEW");
        let stat = s.core.stat(&s.pid, &s.ws("l_hostjunc").join("new.txt")).expect("stat");
        assert_eq!(stat.st_size, 3);

        // Nothing under the link's own name, nothing on the host.
        assert!(
            !s.bs("l_hostjunc").exists(),
            "no second copy under the link's path"
        );
        assert_eq!(
            std::fs::read_to_string(s.ws("tdir").join("inner.txt")).unwrap(),
            "INNER"
        );
        assert!(!s.ws("tdir").join("new.txt").exists());
    }

    #[test]
    fn a_lower_junction_opened_itself_is_reported_as_the_host_reports_it() {
        let s = Session::new();
        host_junction(&s.ws("l_hostjunc"), &s.ws("tdir"));
        let stored = format!(r"\??\{}", s.ws("tdir").display());

        // The answer to FSCTL_GET_REPARSE_POINT: the SubstituteName as the
        // host stores it, and a junction (not a directory symbolic link).
        assert_eq!(
            s.core.link_query(&s.pid, &s.ws("l_hostjunc")).expect("query"),
            (stored.clone(), LinkKind::Junction)
        );
        let link = s.open(&s.ws("l_hostjunc"), O_RDONLY | O_NOFOLLOW).expect("open the junction");
        assert_eq!(link.reparse_tag, IO_REPARSE_TAG_MOUNT_POINT);
        assert!(link.path.is_dir(), "a directory-shaped placeholder");
        assert!(
            !s.backstore_has_link_at("l_hostjunc"),
            "never a reparse point in the backstore"
        );
        // Still the link after being opened itself, and still followed.
        assert_eq!(
            s.core.link_query(&s.pid, &s.ws("l_hostjunc")).unwrap(),
            (stored, LinkKind::Junction)
        );
        assert_eq!(
            s.read(&s.ws("l_hostjunc").join("inner.txt")).unwrap(),
            "INNER"
        );

        let lstat = s.core.lstat(&s.pid, &s.ws("l_hostjunc")).expect("lstat");
        assert_eq!(
            lstat.st_mode & crate::platform::S_IFMT,
            crate::platform::S_IFLNK
        );
        let stat = s.core.stat(&s.pid, &s.ws("l_hostjunc")).expect("stat");
        assert_eq!(
            stat.st_mode & crate::platform::S_IFMT,
            crate::platform::S_IFDIR
        );
    }

    #[test]
    fn a_lower_junction_is_listed_as_a_junction() {
        let s = Session::new();
        host_junction(&s.ws("l_hostjunc"), &s.ws("tdir"));
        let entries = s.core.readdir_plus(&s.pid, s.ws.path()).expect("list the workspace");
        let entry = entries.iter().find(|(entry, _)| entry.name == "l_hostjunc").expect("listed");
        assert_eq!(entry.0.link_kind, Some(LinkKind::Junction));
    }

    #[test]
    fn lower_symbolic_links_are_followed_relative_to_their_directory() {
        let s = Session::new();
        if !host_symlinks(&s.ws("l_symdir"), "tdir", &s.ws("l_symfile"), "tfile.txt") {
            tracing::warn!("skipped: this user cannot create host symbolic links");
            return;
        }
        write(
            &s.create(&s.ws("tdir").join("inner.txt")).unwrap(),
            "CHANGED",
        );
        assert_eq!(
            s.read(&s.ws("l_symdir").join("inner.txt")).unwrap(),
            "CHANGED"
        );
        assert_eq!(s.read(&s.ws("l_symfile")).unwrap(), "TFILE");
        // A write through the file link lands in the branch copy of its target.
        let landed = s.create(&s.ws("l_symfile")).expect("write through the file link");
        assert_eq!(landed, s.bs("tfile.txt"));
        assert_eq!(
            s.core.link_query(&s.pid, &s.ws("l_symdir")).unwrap(),
            ("tdir".to_string(), LinkKind::DirectorySymlink)
        );
        let link = s.open(&s.ws("l_symfile"), O_RDONLY | O_NOFOLLOW).unwrap();
        assert_eq!(link.reparse_tag, IO_REPARSE_TAG_SYMLINK);
        assert_eq!(std::fs::read_to_string(s.ws("tfile.txt")).unwrap(), "TFILE");
    }

    #[test]
    fn a_lower_link_out_of_the_workspace_is_classified_by_its_target() {
        let s = Session::new();
        host_junction(&s.ws("l_out"), s.out.path());
        host_junction(&s.ws("l_secret"), s.secret.path());

        let read = s.open(&s.ws("l_out").join("outside.txt"), O_RDONLY).unwrap();
        assert_eq!(read.path, s.out.path().join("outside.txt"));
        match s.create(&s.ws("l_out").join("via.txt")) {
            Err(FsError::AccessDenied) => {}
            other => panic!("a write to a read-only directory through a link, got {other:?}"),
        }
        assert!(!s.out.path().join("via.txt").exists());
        match s.open(&s.ws("l_secret").join("key"), O_RDONLY) {
            Err(FsError::AccessDenied) => {}
            other => panic!("a blacklisted target must stay denied through a link, got {other:?}"),
        }
    }

    #[test]
    fn a_removed_lower_junction_is_gone_and_its_target_stays() {
        let s = Session::new();
        host_junction(&s.ws("l_hostjunc"), &s.ws("tdir"));
        assert_eq!(
            s.read(&s.ws("l_hostjunc").join("inner.txt")).unwrap(),
            "INNER"
        );

        s.core
            .rmdir(&s.pid, &s.ws("l_hostjunc"))
            .expect("rmdir removes the link itself");
        assert!(matches!(
            s.open(&s.ws("l_hostjunc").join("inner.txt"), O_RDONLY),
            Err(FsError::NotFound)
        ));
        assert_eq!(s.read(&s.ws("tdir").join("inner.txt")).unwrap(), "INNER");
        assert!(
            s.ws("l_hostjunc").join("inner.txt").exists(),
            "the host keeps its link"
        );

        // A directory made in its place is a plain directory of the branch.
        s.core.mkdir(&s.pid, &s.ws("l_hostjunc"), 0o755).expect("mkdir");
        let made = s.create(&s.ws("l_hostjunc").join("x.txt")).expect("create");
        assert_eq!(made, s.bs("l_hostjunc").join("x.txt"));
    }

    /// The WinFsp adapter's entry points (branch-explicit, VFS paths) report
    /// a lower-layer link as a link and see a path through it as crossing
    /// one — Windows-Sandbox-Transparency M4 left it reported as a plain
    /// object.
    #[test]
    fn the_branch_explicit_entry_points_report_and_cross_a_lower_link() {
        let ws = tempfile::tempdir().expect("workspace");
        std::fs::create_dir_all(ws.path().join("tdir")).unwrap();
        std::fs::write(ws.path().join("tdir").join("inner.txt"), "INNER").unwrap();
        std::fs::create_dir_all(ws.path().join("plain")).unwrap();
        host_junction(&ws.path().join("l_hostjunc"), &ws.path().join("tdir"));
        let core = FsCore::new(FsConfig {
            case_sensitivity: crate::config::CaseSensitivity::InsensitivePreserving,
            overlay: OverlayConfig {
                enabled: true,
                lower_root: Some(ws.path().to_path_buf()),
                copyup_mode: CopyUpMode::Lazy,
                ..OverlayConfig::default()
            },
            ..FsConfig::default()
        })
        .expect("FsCore::new");
        let pid = core.register_process_identity_simple(PID, 0, 0);
        let snapshot = core.snapshot_create(None).expect("snapshot");
        let branch = core.branch_create_from_snapshot(snapshot, None).expect("branch");
        let p = Path::new;

        assert_eq!(
            core.link_query_in_branch(branch, &pid, p("/l_hostjunc")).expect("a link"),
            (
                format!(r"\??\{}", ws.path().join("tdir").display()),
                LinkKind::Junction
            )
        );
        assert!(matches!(
            core.link_query_in_branch(branch, &pid, p("/plain")),
            Err(FsError::InvalidArgument)
        ));
        assert!(matches!(
            core.link_query_in_branch(branch, &pid, p("/missing")),
            Err(FsError::NotFound)
        ));
        assert!(core.branch_path_crosses_link(branch, p("/l_hostjunc/inner.txt")));
        assert!(
            core.branch_path_crosses_link(branch, p("/L_HOSTJUNC/inner.txt")),
            "case-insensitive"
        );
        assert!(
            !core.branch_path_crosses_link(branch, p("/l_hostjunc")),
            "the link itself"
        );
        assert!(!core.branch_path_crosses_link(branch, p("/plain/x")));
        assert!(!core.branch_path_crosses_link(branch, p("/tdir/inner.txt")));
    }
}

#[test]
fn nt_prefixed_unicode_absolute_directory_target_is_followed() {
    let s = Session::new();
    let target = s.ws("é€-target");
    s.core.mkdir(&s.pid, &target, 0o755).unwrap();
    let file = s.create(&target.join("inner.txt")).unwrap();
    std::fs::write(file, "UNICODE").unwrap();
    let nt = format!(r"\??\{}", target.display());
    s.core
        .create_link(
            &s.pid,
            &s.ws("l_unicode"),
            &nt,
            LinkKind::DirectorySymlink,
            false,
        )
        .unwrap();
    assert_eq!(
        s.read(&s.ws("l_unicode").join("inner.txt")).unwrap(),
        "UNICODE"
    );
}

#[test]
fn an_unknown_unicode_nt_namespace_is_preserved_without_slicing_utf8() {
    for prefix in [r"\??\", r"\\?\"] {
        assert_eq!(
            FsCore::link_target_host_spelling(&format!("{prefix}é€")),
            String::from(r"\\?\é€")
        );
    }
}
