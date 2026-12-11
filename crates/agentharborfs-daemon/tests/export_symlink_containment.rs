// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A snapshot export never follows the symlinks it holds (audit-mgr #361).
//!
//! The interpose daemon runs as root when the snapshots daemon spawns it,
//! and an export recreates the snapshot's symlinks verbatim. It used to hand
//! the export to its requester with a path walk — `is_dir()`, `chown(2)`,
//! `set_permissions` — that followed them, so an export holding a link to
//! `/etc` chowned and chmodded `/etc` recursively to the requester. These
//! tests use a temporary tree standing in for `/etc`, never the real one.

#![cfg(unix)]

use agentharborfs_core::SnapshotId;
use agentharborfs_daemon::AgentHarborFsDaemon;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// A stand-in for a root-owned system tree: a directory and a file whose
/// owner, group and mode the export must leave alone.
struct Victim {
    dir: PathBuf,
    file: PathBuf,
}

fn identity(path: &Path) -> (u32, u32, u32) {
    let meta = std::fs::metadata(path).expect("stat the stand-in");
    (meta.uid(), meta.gid(), meta.mode() & 0o7777)
}

fn victim(temp: &Path) -> Victim {
    let dir = temp.join("etc");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("passwd"), b"root:x:0:0::/root:/bin/sh\n").unwrap();
    std::fs::set_permissions(dir.join("passwd"), std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750)).unwrap();
    let file = temp.join("shadow");
    std::fs::write(&file, b"root:*:\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    Victim { dir, file }
}

/// The requester the export is handed to: another uid when the test runs as
/// root (a followed link would then change the stand-in's owner), else the
/// test's own uid (a followed link would still change its mode).
fn requester() -> (u32, u32) {
    // SAFETY: geteuid and getegid have no preconditions.
    let (euid, egid) = unsafe { (libc::geteuid(), libc::getegid()) };
    if euid == 0 {
        (4343, 4343)
    } else {
        (euid, egid)
    }
}

fn test_log(name: &str) -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent).unwrap();
    let dir = workspace.join("target/test-logs/agentharborfs-daemon");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(format!("{name}-{}.log", std::process::id()))
}

/// Make a daemon over a workspace that holds a regular file, a link to the
/// stand-in directory and a link to the stand-in file, snapshot it, and
/// export that snapshot for a process of `requester()`.
fn export_with_links(temp: &Path, victim: &Victim) -> (AgentHarborFsDaemon, PathBuf, String) {
    let workspace = temp.join("workspace");
    std::fs::create_dir_all(workspace.join("sub")).unwrap();
    std::fs::write(workspace.join("sub/regular"), b"data\n").unwrap();
    std::os::unix::fs::symlink(&victim.dir, workspace.join("etc-link")).unwrap();
    std::os::unix::fs::symlink(&victim.file, workspace.join("sub/shadow-link")).unwrap();

    let mut daemon =
        AgentHarborFsDaemon::new_with_overlay(Some(workspace), None, None).expect("create daemon");
    // SAFETY: getpid has no preconditions.
    let pid = unsafe { libc::getpid() } as u32;
    let (uid, gid) = requester();
    let requester_pid = pid.wrapping_add(1_000_000);
    daemon
        .register_process(requester_pid, pid, uid, gid)
        .expect("register requester");

    let snapshot: SnapshotId =
        daemon.core().lock().unwrap().snapshot_create(None).expect("snapshot");
    let (path, token) = daemon
        .handle_snapshot_export(snapshot, Some(requester_pid), None)
        .expect("a normal export works");
    (daemon, path, token)
}

#[test]
fn contain_export_leaves_symlinked_root_dir_and_file_untouched() {
    let log = test_log("contain-export-symlinks");
    let temp = tempfile::tempdir().unwrap();
    let victim = victim(temp.path());
    let before = (
        identity(&victim.dir),
        identity(&victim.dir.join("passwd")),
        identity(&victim.file),
    );

    let (_daemon, export, _token) = export_with_links(temp.path(), &victim);

    let after = (
        identity(&victim.dir),
        identity(&victim.dir.join("passwd")),
        identity(&victim.file),
    );
    std::fs::write(
        &log,
        format!(
            "export={}\nbefore={before:?}\nafter={after:?}\n",
            export.display()
        ),
    )
    .unwrap();
    assert_eq!(
        before,
        after,
        "exporting a snapshot that links to a directory and a file changed their owner or \
         mode; log={}",
        log.display()
    );
    // The links themselves were exported, as links, beside the content.
    assert_eq!(
        std::fs::read(export.join("sub/regular")).unwrap(),
        b"data\n"
    );
    assert!(
        std::fs::symlink_metadata(export.join("etc-link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        std::fs::symlink_metadata(export.join("sub/shadow-link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn contain_export_lands_in_a_private_directory_of_its_requester() {
    let temp = tempfile::tempdir().unwrap();
    let victim = victim(temp.path());
    let (daemon, export, _token) = export_with_links(temp.path(), &victim);
    let (uid, _) = requester();

    // The control: the export is there, and it is the requester's.
    let root = std::fs::symlink_metadata(&export).unwrap();
    assert_eq!((root.uid(), root.mode() & 0o777), (uid, 0o755));
    let sub = std::fs::symlink_metadata(export.join("sub")).unwrap();
    assert_eq!(sub.uid(), uid);
    // ... in a 0700 directory of the requester, not in the shared `/tmp`.
    let parent = export.parent().unwrap();
    let parent_meta = std::fs::symlink_metadata(parent).unwrap();
    assert_eq!(
        (parent_meta.uid(), parent_meta.mode() & 0o777),
        (uid, 0o700),
        "the export's directory {} must be its requester's, mode 0700",
        parent.display()
    );
    assert_ne!(
        parent,
        Path::new("/tmp"),
        "the export must not sit in the shared /tmp"
    );

    // The export goes with its record.
    drop(daemon);
    assert!(!export.exists(), "a dropped export is removed");
}
