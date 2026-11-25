// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Windows interpose open of an overlay-backed cache object
//! (`Local-Sandboxing-on-Windows.md` § 5.2 row 2: "Read existing host data at
//! same path; writes copy-up into session upper; discarded at teardown").
//!
//! The cache is an overlay of two layers — the host cache and the session's
//! copies in the backstore — and an open is honoured as on the host (§ 1.2):
//! an open that does not truncate keeps the host content, an exclusive create
//! collides with an object either layer has and makes a missing one, an open
//! of a missing object without `O_CREAT` finds nothing, and nothing an open
//! does reaches the host cache. These tests pin that on
//! [`FsCore::fd_open_windows_resolve_target`], the entry point the Windows
//! interpose daemon calls; the daemon then opens the returned path with a
//! disposition that never creates (`agentharborfs-daemon`'s
//! `windows_fd_open`).
//!
//! Until 2026-10-06 a write-capable open was served on a session path that
//! did not exist yet: the daemon's `OPEN_ALWAYS` made it empty, its
//! `OPEN_EXISTING` failed, and an exclusive create was opened
//! `OPEN_EXISTING` on that missing path
//! (issue `2026-10-06-a-write-open-of-an-overlay-cache-file-loses-its-host-content`, fixed in `5ccc30eed1`,
//! issue `2026-10-06-an-exclusive-create-in-an-overlay-cache-is-opened-as-open-existing`, fixed in `5ccc30eed1`).

use super::*;
use crate::WindowsOpenTarget;
use crate::config::{
    BackstoreMode, CopyUpMode, FsConfig, InterposeConfig, MaterializationMode,
    OutsideWorkspacePolicy, OverlayConfig, PathPolicyConfig,
};
use crate::error::FsError;
use crate::platform::{O_APPEND, O_CREAT, O_EXCL, O_RDONLY, O_RDWR, O_TRUNC, O_WRONLY};
use std::path::{Path, PathBuf};

const PID: u32 = 4343;

/// A session with an overlay-backed cache `cache` holding `host.txt` =
/// `HOST` and `sub\deep.txt` = `DEEP`, a workspace `ws` and a HostFs
/// backstore `bs`.
struct Session {
    _ws: tempfile::TempDir,
    bs: tempfile::TempDir,
    cache: tempfile::TempDir,
    core: FsCore,
}

impl Session {
    /// `max_copy_bytes` bounds a workspace copy-up; an overlay-cache one is
    /// made whatever it says.
    fn new(max_copy_bytes: u64) -> Self {
        let ws = tempfile::tempdir().expect("workspace");
        let bs = tempfile::tempdir().expect("backstore");
        let cache = tempfile::tempdir().expect("overlay cache");
        std::fs::write(cache.path().join("host.txt"), "HOST").unwrap();
        std::fs::create_dir_all(cache.path().join("sub")).unwrap();
        std::fs::write(cache.path().join("sub").join("deep.txt"), "DEEP").unwrap();
        let core = FsCore::new(FsConfig {
            interpose: InterposeConfig {
                enabled: true,
                max_copy_bytes,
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
                    overlay_paths: vec![cache.path().to_path_buf()],
                    blacklisted_paths: vec![],
                    default_outside_policy: OutsideWorkspacePolicy::ReadOnly,
                },
            },
            backstore: BackstoreMode::HostFs {
                root: bs.path().to_path_buf(),
                prefer_native_snapshots: false,
            },
            case_sensitivity: crate::config::default_case_sensitivity_for_host(),
            ..Default::default()
        })
        .expect("create FsCore");
        core.register_process(PID, 0, 0, 0);
        Session {
            _ws: ws,
            bs,
            cache,
            core,
        }
    }

    fn cache(&self, rel: &str) -> PathBuf {
        self.cache.path().join(rel)
    }

    fn open(&self, path: &Path, flags: u32) -> Result<WindowsOpenTarget, FsError> {
        self.core.fd_open_windows_resolve_target(PID, path, flags)
    }

    /// What the object an open is served on holds.
    fn served(&self, path: &Path, flags: u32) -> String {
        let target = self.open(path, flags).expect("open");
        std::fs::read_to_string(&target.path).expect("read the served object")
    }

    /// The host cache, unchanged: `host.txt` and `sub\deep.txt` as seeded,
    /// nothing else.
    fn assert_host_cache_untouched(&self) {
        assert_eq!(
            std::fs::read_to_string(self.cache("host.txt")).unwrap(),
            "HOST"
        );
        assert_eq!(
            std::fs::read_to_string(self.cache("sub/deep.txt")).unwrap(),
            "DEEP"
        );
        let mut names: Vec<String> = std::fs::read_dir(self.cache.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["host.txt", "sub"]);
    }
}

/// Every open that may change a file only the host cache has is served on a
/// session copy holding the host content, under the backstore — never on
/// the host file and never on an empty copy. Truncation is the daemon's
/// open's to do, and only when the open asks for it.
#[test]
fn a_write_open_of_a_host_cache_file_keeps_its_content() {
    for flags in [
        O_WRONLY,
        O_RDWR,
        O_RDWR | O_CREAT,
        O_WRONLY | O_APPEND,
        O_RDWR | O_TRUNC,
        O_RDWR | O_CREAT | O_TRUNC,
        // `O_CREAT` alone may make a file, so it is served in the session
        // too.
        O_RDONLY | O_CREAT,
    ] {
        let s = Session::new(1024 * 1024);
        let target = s.open(&s.cache("host.txt"), flags).expect("open");
        assert!(
            target.path.starts_with(s.bs.path()),
            "{flags:#x}: served on {} — not a session copy",
            target.path.display()
        );
        assert_eq!(
            std::fs::read_to_string(&target.path).unwrap(),
            "HOST",
            "{flags:#x}: the session copy lost the host content"
        );
        assert_eq!(target.created, Some(false), "{flags:#x}: the file existed");
        // Written through the copy, the session sees its write and the host
        // cache does not.
        std::fs::write(&target.path, "SESSION").unwrap();
        assert_eq!(s.served(&s.cache("host.txt"), O_RDONLY), "SESSION");
        s.assert_host_cache_untouched();
    }
}

/// A file the host cache has that is larger than the workspace copy-up bound
/// is still copied when the backstore cannot clone it: there is no fallback
/// for an overlay-cache write (the mounted volume denies it), so declining
/// with `FORWARDING_UNAVAILABLE` would fail an open the host serves.
#[test]
fn a_large_host_cache_file_is_copied_whatever_the_copy_up_bound() {
    let s = Session::new(1);
    // Declare the condition rather than depend on the volume: the harness's
    // TMPDIR may be a ReFS Dev Drive, where a clone would bypass the bound.
    crate::reflink::clear_cache_for_tests();
    crate::reflink::set_capability_for_tests(
        &crate::storage::path_mirrored_upper(s.bs.path()),
        false,
    );
    assert!(!s.core.backstore_supports_native_reflink_for_tests());
    let target = s.open(&s.cache("host.txt"), O_RDWR).expect("open");
    assert_eq!(std::fs::read_to_string(&target.path).unwrap(), "HOST");
    s.assert_host_cache_untouched();
}

/// A read is served from the layer that has the file, and makes nothing.
#[test]
fn a_read_is_served_from_the_layer_that_has_the_file() {
    let s = Session::new(1024 * 1024);
    let target = s.open(&s.cache("host.txt"), O_RDONLY).expect("read the host file");
    assert_eq!(target.path, s.cache("host.txt"));
    assert_eq!(target.created, Some(false));
    std::fs::write(
        s.open(&s.cache("host.txt"), O_WRONLY).unwrap().path,
        "SESSION",
    )
    .unwrap();
    assert_eq!(s.served(&s.cache("host.txt"), O_RDONLY), "SESSION");
    s.assert_host_cache_untouched();
}

/// An exclusive create collides with a file either layer has and leaves it
/// as it was; of a missing file it makes it, once, in the session.
#[test]
fn an_exclusive_create_collides_with_either_layer_and_makes_a_missing_file() {
    let s = Session::new(1024 * 1024);
    let excl = O_RDWR | O_CREAT | O_EXCL;
    assert!(matches!(
        s.open(&s.cache("host.txt"), excl),
        Err(FsError::AlreadyExists)
    ));
    assert_eq!(s.served(&s.cache("host.txt"), O_RDONLY), "HOST");

    let target = s.open(&s.cache("new.txt"), excl).expect("create new");
    assert!(target.path.starts_with(s.bs.path()));
    assert!(
        target.path.exists(),
        "the daemon opens it without creating it"
    );
    assert_eq!(target.created, Some(true));
    std::fs::write(&target.path, "NEW").unwrap();
    assert!(matches!(
        s.open(&s.cache("new.txt"), excl),
        Err(FsError::AlreadyExists)
    ));
    assert_eq!(s.served(&s.cache("new.txt"), O_RDONLY), "NEW");

    // In a directory only the host cache has.
    let target = s.open(&s.cache("sub/made.txt"), excl).expect("create in a host directory");
    assert_eq!(target.created, Some(true));
    s.assert_host_cache_untouched();
}

/// A missing file is not found without `O_CREAT`, whatever the access, and
/// is made in the session with it.
#[test]
fn a_missing_file_is_not_found_unless_the_open_creates_it() {
    let s = Session::new(1024 * 1024);
    for flags in [O_RDONLY, O_WRONLY, O_RDWR, O_RDWR | O_TRUNC] {
        assert!(
            matches!(
                s.open(&s.cache("missing.txt"), flags),
                Err(FsError::NotFound)
            ),
            "{flags:#x}"
        );
    }
    for (i, flags) in [O_RDWR | O_CREAT, O_WRONLY | O_CREAT | O_TRUNC].into_iter().enumerate() {
        let name = format!("made-{i}.txt");
        let target = s.open(&s.cache(&name), flags).expect("create");
        assert!(target.path.starts_with(s.bs.path()));
        assert_eq!(target.created, Some(true), "{name}: the first open made it");
        assert_eq!(s.open(&s.cache(&name), flags).unwrap().created, Some(false));
    }
    s.assert_host_cache_untouched();
}
