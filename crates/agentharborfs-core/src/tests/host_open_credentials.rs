// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A host path outside the workspace is opened with the calling process's
//! credentials, never with the daemon's.
//!
//! The per-session `agentharborfs-daemon` opens `ReadOnlyPassthrough` and
//! `WritableCarveout` paths for the interposed process and hands it the
//! descriptor. A daemon running as root therefore let any session user read
//! `/etc/shadow` or create files in a root-owned carve-out
//! (`issues/2026-12-10-the-per-session-agentharborfs-daemon-runs-as-root-so-an-interposed-process-opens-host-files-with-roots-rights.org`).
//! The snapshots daemon now starts the session daemon as the session user;
//! `fd_open` also switches its thread's filesystem identity to the caller's
//! around each such open, so a daemon left with root's rights still cannot
//! open what the caller could not.
//!
//! The denial tests, and the test that the thread's identity is restored
//! after a switch, need a root test process (the daemon's identity before
//! the fix). They are `#[ignore]`d in the ordinary suite and run as root by
//! `just test-session-daemon-privilege-drop-root`; run without root they
//! fail, so they never pass without checking. The control runs as any user.

use super::*;
use crate::config::{
    BackstoreMode, CopyUpMode, InterposeConfig, OverlayConfig, PathPolicyConfig, SecurityPolicy,
};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The uid and gid of `nobody` on Linux distributions; a root test process
/// calls `fd_open` on behalf of this identity.
const UNPRIVILEGED: u32 = 65_534;

/// The process id the tests register their caller under.
const CALLER_PID: u32 = 4_242;

struct Fixture {
    /// Holds the directories for the duration of the test.
    _dir: tempfile::TempDir,
    core: FsCore,
    caller_uid: u32,
    caller_gid: u32,
    workspace: PathBuf,
    /// A host directory outside the workspace, readable by everyone.
    host: PathBuf,
    /// A writable carve-out owned by root, mode 0755.
    root_carveout: PathBuf,
    /// A writable carve-out owned by the caller, mode 0755.
    caller_carveout: PathBuf,
}

fn is_root() -> bool {
    // SAFETY: geteuid(2) has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// Fails a test that needs a root test process when it runs as another
/// user, instead of letting it pass unchecked.
fn require_root(test: &str) {
    assert!(
        is_root(),
        "{test} needs root: run `just test-session-daemon-privilege-drop-root`"
    );
}

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .unwrap_or_else(|e| panic!("chmod {mode:o} {}: {e}", path.display()));
}

fn fixture() -> Fixture {
    let (caller_uid, caller_gid) = if is_root() {
        (UNPRIVILEGED, UNPRIVILEGED)
    } else {
        // SAFETY: getegid(2) has no preconditions and cannot fail.
        (unsafe { libc::geteuid() }, unsafe { libc::getegid() })
    };
    let dir = tempfile::Builder::new()
        .prefix("host-open-credentials-")
        .tempdir_in("/tmp")
        .unwrap();
    // The caller must be able to reach the host paths: open(2) checks
    // search permission on every ancestor with the caller's identity.
    chmod(dir.path(), 0o755);
    let workspace = dir.path().join("workspace");
    let backstore = dir.path().join("backstore");
    let host = dir.path().join("host");
    let root_carveout = dir.path().join("root-carveout");
    let caller_carveout = dir.path().join("caller-carveout");
    for path in [
        &workspace,
        &backstore,
        &host,
        &root_carveout,
        &caller_carveout,
    ] {
        std::fs::create_dir_all(path).unwrap();
        chmod(path, 0o755);
    }
    std::os::unix::fs::chown(&caller_carveout, Some(caller_uid), Some(caller_gid)).unwrap();
    std::os::unix::fs::chown(&workspace, Some(caller_uid), Some(caller_gid)).unwrap();

    let config = FsConfig {
        case_sensitivity: CaseSensitivity::Sensitive,
        memory: MemoryPolicy {
            max_bytes_in_memory: Some(1024 * 1024),
            spill_directory: None,
        },
        limits: FsLimits {
            max_open_handles: 1000,
            max_branches: 100,
            max_snapshots: 1000,
        },
        cache: CachePolicy::default(),
        enable_xattrs: true,
        enable_ads: false,
        track_events: false,
        security: SecurityPolicy::default(),
        backstore: BackstoreMode::HostFs {
            root: backstore,
            prefer_native_snapshots: false,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(workspace.clone()),
            copyup_mode: CopyUpMode::Lazy,
            visible_subdir: None,
            path_policy: PathPolicyConfig {
                workspace_roots: vec![workspace.clone()],
                writable_carveouts: vec![root_carveout.clone(), caller_carveout.clone()],
                ..Default::default()
            },
            ..Default::default()
        },
        interpose: InterposeConfig {
            enabled: true,
            max_copy_bytes: 64 * 1024 * 1024,
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        },
    };
    let core = FsCore::new(config).unwrap();
    core.register_process(CALLER_PID, 1, caller_uid, caller_gid);
    Fixture {
        _dir: dir,
        core,
        caller_uid,
        caller_gid,
        workspace,
        host,
        root_carveout,
        caller_carveout,
    }
}

/// Opens `path` through `fd_open` for the fixture's caller and reads it.
fn open_and_read(fixture: &Fixture, path: &Path, flags: i32) -> Result<Vec<u8>, String> {
    let fd = fixture.core.fd_open(CALLER_PID, path, flags as u32, 0o644)?;
    let mut contents = Vec::new();
    if flags & libc::O_ACCMODE != libc::O_WRONLY {
        let mut buf = [0u8; 4096];
        loop {
            // SAFETY: fd is the descriptor fd_open just returned and buf is a
            // live buffer of the length passed.
            let n = unsafe { libc::read(fd as libc::c_int, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            contents.extend_from_slice(&buf[..n as usize]);
        }
    }
    // SAFETY: fd is owned here and closed once.
    unsafe { libc::close(fd as libc::c_int) };
    Ok(contents)
}

/// One `/proc/thread-self/status` line, as numbers.
fn thread_ids(field: &str) -> Vec<u32> {
    let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
    let mut ids: Vec<u32> = status
        .lines()
        .find_map(|line| line.strip_prefix(field))
        .unwrap_or_else(|| panic!("no {field} in /proc/thread-self/status"))
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    if field == "Groups:" {
        ids.sort_unstable();
    }
    ids
}

/// A host file only root may read is denied to an unprivileged caller with
/// `EACCES`, and so is `/etc/shadow`. Before the fix both opened, with the
/// daemon's root rights.
#[test]
#[ignore = "needs root: just test-session-daemon-privilege-drop-root"]
fn a_host_file_the_caller_cannot_read_is_denied_with_eacces() {
    require_root("a_host_file_the_caller_cannot_read_is_denied_with_eacces");
    let fixture = fixture();
    let root_only = fixture.host.join("root-only.txt");
    std::fs::write(&root_only, b"root only\n").unwrap();
    chmod(&root_only, 0o600);
    let mut denied = vec![root_only];
    let shadow = PathBuf::from("/etc/shadow");
    if std::fs::metadata(&shadow).is_ok_and(|meta| meta.uid() == 0 && meta.mode() & 0o004 == 0) {
        denied.push(shadow);
    }
    for path in &denied {
        let outcome = open_and_read(&fixture, path, libc::O_RDONLY);
        match outcome {
            Err(message) => assert!(
                message.contains("Permission denied"),
                "fd_open of {} for uid {} failed, but not with EACCES: {message}",
                path.display(),
                fixture.caller_uid
            ),
            Ok(contents) => panic!(
                "fd_open opened {} for uid {} and read {} bytes",
                path.display(),
                fixture.caller_uid,
                contents.len()
            ),
        }
    }
}

/// Creating a file in a root-owned writable carve-out is denied to an
/// unprivileged caller, and no file is left behind. Before the fix the file
/// was created (and then chowned to the caller).
#[test]
#[ignore = "needs root: just test-session-daemon-privilege-drop-root"]
fn a_create_in_a_carveout_the_caller_cannot_write_is_denied() {
    require_root("a_create_in_a_carveout_the_caller_cannot_write_is_denied");
    let fixture = fixture();
    let target = fixture.root_carveout.join("planted.txt");
    let outcome = open_and_read(&fixture, &target, libc::O_WRONLY | libc::O_CREAT);
    assert!(
        matches!(&outcome, Err(message) if message.contains("Permission denied")),
        "fd_open O_CREAT in a root-owned carve-out for uid {}: {outcome:?}",
        fixture.caller_uid
    );
    assert!(
        !target.exists(),
        "the denied create left {}",
        target.display()
    );
}

/// The switch is undone: after a denied and an allowed open, the calling
/// thread is back on its own filesystem identity and groups.
#[test]
#[ignore = "needs root: just test-session-daemon-privilege-drop-root"]
fn the_calling_thread_gets_its_own_identity_back() {
    // Without root no switch happens, so there would be nothing to restore.
    require_root("the_calling_thread_gets_its_own_identity_back");
    let fixture = fixture();
    let (uids, gids, groups) = (
        thread_ids("Uid:"),
        thread_ids("Gid:"),
        thread_ids("Groups:"),
    );
    let root_only = fixture.host.join("root-only.txt");
    std::fs::write(&root_only, b"root only\n").unwrap();
    chmod(&root_only, 0o600);
    let _ = open_and_read(&fixture, &root_only, libc::O_RDONLY);
    let readable = fixture.host.join("readable.txt");
    std::fs::write(&readable, b"readable\n").unwrap();
    chmod(&readable, 0o644);
    open_and_read(&fixture, &readable, libc::O_RDONLY).expect("a world-readable host file opens");
    assert_eq!(thread_ids("Uid:"), uids, "thread uids after fd_open");
    assert_eq!(thread_ids("Gid:"), gids, "thread gids after fd_open");
    assert_eq!(thread_ids("Groups:"), groups, "thread groups after fd_open");
}

/// Control: what the caller may open still opens: a world-readable host
/// file, the caller's own private file in the workspace, and a new file in
/// a carve-out the caller owns (which then belongs to the caller).
#[test]
fn what_the_caller_may_open_still_opens() {
    let fixture = fixture();
    let readable = fixture.host.join("readable.txt");
    std::fs::write(&readable, b"anyone may read this\n").unwrap();
    chmod(&readable, 0o644);
    assert_eq!(
        open_and_read(&fixture, &readable, libc::O_RDONLY)
            .expect("a world-readable host file opens"),
        b"anyone may read this\n"
    );

    let own = fixture.workspace.join("own.txt");
    std::fs::write(&own, b"the caller's own file\n").unwrap();
    chmod(&own, 0o600);
    std::os::unix::fs::chown(&own, Some(fixture.caller_uid), Some(fixture.caller_gid)).unwrap();
    assert_eq!(
        open_and_read(&fixture, &own, libc::O_RDONLY).expect("the caller's workspace file opens"),
        b"the caller's own file\n"
    );

    let created = fixture.caller_carveout.join("created.txt");
    open_and_read(&fixture, &created, libc::O_WRONLY | libc::O_CREAT)
        .expect("a create in the caller's own carve-out succeeds");
    let meta = std::fs::metadata(&created).expect("the created carve-out file exists");
    assert_eq!(
        (meta.uid(), meta.gid()),
        (fixture.caller_uid, fixture.caller_gid),
        "the created carve-out file belongs to the caller"
    );
}
