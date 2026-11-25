// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Snapshots and branches survive the process that holds them
//! (`specs/AgentHarborFS/AgentHarborFS-Persistence.md` § Testing).
//!
//! The real core over a real store directory (SQLite metadata, blob files);
//! no mocks. A process that is killed is a real child process — this test
//! binary re-executed — killed with SIGKILL.

use super::*;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CHILD_ENV: &str = "AGENTHARBORFS_PERSISTENCE_TEST_CHILD";
const STORE_ENV: &str = "AGENTHARBORFS_PERSISTENCE_TEST_STORE";

fn store_config(store: &Path) -> FsConfig {
    FsConfig {
        case_sensitivity: CaseSensitivity::Sensitive,
        backstore: BackstoreMode::HostFs {
            root: store.to_path_buf(),
            prefer_native_snapshots: false,
        },
        overlay: OverlayConfig::default(),
        interpose: InterposeConfig::default(),
        ..Default::default()
    }
}

fn open(store: &Path) -> FsCore {
    FsCore::open_persistent(store_config(store)).expect("open the store")
}

fn write_file(core: &FsCore, pid: &PID, path: &str, data: &[u8]) {
    let h = match core.create(pid, path.as_ref(), &rw_create()) {
        Ok(h) => h,
        Err(FsError::AlreadyExists) => {
            let mut opts = rw();
            opts.truncate = true;
            core.open(pid, path.as_ref(), &opts).unwrap()
        }
        Err(e) => panic!("create {path}: {e:?}"),
    };
    core.write(pid, h, 0, data).unwrap();
    core.close(pid, h).unwrap();
}

fn read_file(core: &FsCore, pid: &PID, path: &str) -> Vec<u8> {
    let h = core.open(pid, path.as_ref(), &ro()).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let n = core.read(pid, h, 0, &mut buf).unwrap();
    core.close(pid, h).unwrap();
    buf.truncate(n);
    buf
}

fn exists(core: &FsCore, pid: &PID, path: &str) -> bool {
    core.getattr(pid, path.as_ref()).is_ok()
}

fn in_branch<T>(core: &FsCore, pid: &PID, branch: BranchId, f: impl FnOnce() -> T) -> T {
    core.bind_process_to_branch_for_interpose_with_pid(branch, pid.0).unwrap();
    let out = f();
    core.unbind_process_for_interpose_with_pid(pid.0).unwrap();
    out
}

/// A snapshot's tree, read through a fresh branch of it.
fn snapshot_view<T>(core: &FsCore, pid: &PID, snap: SnapshotId, f: impl FnOnce() -> T) -> T {
    let view = core.branch_create_from_snapshot(snap, None).unwrap();
    let out = in_branch(core, pid, view, f);
    core.branch_delete(view, true).unwrap();
    out
}

fn sorted_branches(core: &FsCore) -> Vec<(BranchId, Option<String>)> {
    let mut v: Vec<_> = core.branch_list().into_iter().map(|b| (b.id, b.name)).collect();
    v.sort_by_key(|(id, _)| id.0);
    v
}

fn sorted_snapshots(core: &FsCore) -> Vec<(SnapshotId, Option<String>)> {
    let mut v = core.snapshot_list();
    v.sort_by_key(|(id, _)| id.0);
    v
}

/// Everything a clean shutdown leaves is there again after reopening:
/// files, directories, a hard link, a symlink, extended attributes, modes,
/// every snapshot and branch with the same ids, and each one's own view.
#[test]
fn snapshots_and_branches_survive_reopening_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let (snap, feature, from_current, branches_before, snapshots_before) = {
        let core = open(&store);
        let pid = core.register_process(1000, 1000, 0, 0);
        core.mkdir(&pid, "/src".as_ref(), 0o755).unwrap();
        write_file(&core, &pid, "/src/lib.rs", b"v1");
        write_file(&core, &pid, "/README", b"readme");
        core.link(&pid, "/README".as_ref(), "/README.link".as_ref()).unwrap();
        core.symlink(&pid, "src/lib.rs", "/lib-link".as_ref()).unwrap();
        core.set_mode(&pid, "/README".as_ref(), 0o600).unwrap();
        core.xattr_set(&pid, "/README".as_ref(), "user.k", b"v").unwrap();

        let snap = core.snapshot_create(Some("base")).unwrap();
        write_file(&core, &pid, "/src/lib.rs", b"v2 on default");
        core.unlink(&pid, "/README.link".as_ref()).unwrap();

        let feature = core.branch_create_from_snapshot(snap, Some("feature")).unwrap();
        in_branch(&core, &pid, feature, || {
            write_file(&core, &pid, "/src/feature.rs", b"feature");
            core.mkdir(&pid, "/docs".as_ref(), 0o755).unwrap();
        });
        let from_current = core.branch_create_from_current(Some("copy")).unwrap();
        write_file(&core, &pid, "/after-copy", b"default only");
        (
            snap,
            feature,
            from_current,
            sorted_branches(&core),
            sorted_snapshots(&core),
        )
    };

    let core = open(&store);
    let pid = core.register_process(1000, 1000, 0, 0);
    assert_eq!(sorted_branches(&core), branches_before);
    assert_eq!(sorted_snapshots(&core), snapshots_before);

    // The default branch.
    assert_eq!(read_file(&core, &pid, "/src/lib.rs"), b"v2 on default");
    assert!(!exists(&core, &pid, "/README.link"));
    assert_eq!(read_file(&core, &pid, "/after-copy"), b"default only");
    let attrs = core.getattr(&pid, "/README".as_ref()).unwrap();
    assert_eq!(attrs.mode() & 0o777, 0o600);
    assert_eq!(
        core.xattr_get(&pid, "/README".as_ref(), "user.k").unwrap(),
        b"v"
    );
    assert_eq!(
        core.readlink(&pid, "/lib-link".as_ref()).unwrap(),
        "src/lib.rs"
    );

    // The snapshot, unchanged by what followed it.
    snapshot_view(&core, &pid, snap, || {
        assert_eq!(read_file(&core, &pid, "/src/lib.rs"), b"v1");
        assert!(exists(&core, &pid, "/README.link"));
        assert_eq!(core.getattr(&pid, "/README".as_ref()).unwrap().nlink, 2);
        assert!(!exists(&core, &pid, "/after-copy"));
    });

    // The branch made from the snapshot.
    in_branch(&core, &pid, feature, || {
        assert_eq!(read_file(&core, &pid, "/src/feature.rs"), b"feature");
        assert!(exists(&core, &pid, "/docs"));
        assert_eq!(read_file(&core, &pid, "/src/lib.rs"), b"v1");
    });

    // The branch made from the default branch's state at that time.
    in_branch(&core, &pid, from_current, || {
        assert_eq!(read_file(&core, &pid, "/src/lib.rs"), b"v2 on default");
        assert!(!exists(&core, &pid, "/after-copy"));
    });

    // New objects never reuse an earlier number: create and read back.
    write_file(&core, &pid, "/new", b"new");
    assert_eq!(read_file(&core, &pid, "/src/lib.rs"), b"v2 on default");
    assert_eq!(read_file(&core, &pid, "/new"), b"new");
}

/// The body of the child the kill test re-executes. Inert unless the
/// parent set [`CHILD_ENV`].
#[test]
fn persistence_child_entry_point() {
    let Ok(mode) = std::env::var(CHILD_ENV) else {
        return;
    };
    let store = PathBuf::from(std::env::var_os(STORE_ENV).unwrap());
    let core = open(&store);
    let pid = core.register_process(1000, 1000, 0, 0);
    match mode.as_str() {
        "committed-then-killed" => {
            write_file(&core, &pid, "/kept", b"committed");
            let snap = core.snapshot_create(Some("before-kill")).unwrap();
            let branch = core.branch_create_from_snapshot(snap, Some("b")).unwrap();
            in_branch(&core, &pid, branch, || {
                write_file(&core, &pid, "/in-branch", b"b")
            });
            // An fsync commits the metadata too.
            let h = core.create(&pid, "/synced".as_ref(), &rw_create()).unwrap();
            core.write(&pid, h, 0, b"synced").unwrap();
            core.fsync(&pid, h, false).unwrap();
            core.close(&pid, h).unwrap();
            std::fs::write(store.join("child.ready"), b"").unwrap();
        }
        "churn" => {
            // Write, snapshot and branch as fast as possible until killed.
            let mut i = 0u64;
            loop {
                let body = format!("version {i}");
                write_file(&core, &pid, &format!("/f{}", i % 7), body.as_bytes());
                if i.is_multiple_of(5) {
                    let snap = core.snapshot_create(None).unwrap();
                    if i.is_multiple_of(10) {
                        let b = core.branch_create_from_snapshot(snap, None).unwrap();
                        in_branch(&core, &pid, b, || {
                            write_file(&core, &pid, "/branch-file", body.as_bytes())
                        });
                    }
                }
                if i == 20 {
                    std::fs::write(store.join("child.ready"), b"").unwrap();
                }
                i += 1;
            }
        }
        other => panic!("unknown child mode {other}"),
    }
    std::thread::sleep(Duration::from_secs(300));
}

fn spawn_child(store: &Path, mode: &str) -> std::process::Child {
    Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "tests::persistence::persistence_child_entry_point",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ENV, mode)
        .env(STORE_ENV, store)
        .stdin(Stdio::null())
        .spawn()
        .unwrap()
}

fn wait_ready(store: &Path, child: &mut std::process::Child) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while !store.join("child.ready").exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("the child exited early: {status}");
        }
        assert!(Instant::now() < deadline, "the child never got ready");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What a killed process committed — through a snapshot, a branch
/// creation or an fsync — is there after a restart.
#[test]
fn committed_state_survives_sigkill() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let mut child = spawn_child(&store, "committed-then-killed");
    wait_ready(&store, &mut child);
    child.kill().unwrap();
    child.wait().unwrap();

    let core = open(&store);
    let pid = core.register_process(1000, 1000, 0, 0);
    assert_eq!(read_file(&core, &pid, "/kept"), b"committed");
    assert_eq!(read_file(&core, &pid, "/synced"), b"synced");
    let snapshots = core.snapshot_list();
    let (snap, _) = snapshots
        .iter()
        .find(|(_, n)| n.as_deref() == Some("before-kill"))
        .expect("the snapshot is there");
    snapshot_view(&core, &pid, *snap, || {
        assert_eq!(read_file(&core, &pid, "/kept"), b"committed");
    });
    let branch = core
        .branch_list()
        .into_iter()
        .find(|b| b.name.as_deref() == Some("b"))
        .expect("the branch is there");
    in_branch(&core, &pid, branch.id, || {
        assert_eq!(read_file(&core, &pid, "/in-branch"), b"b");
    });
}

/// Killed at an arbitrary point of sustained writes, snapshots and branch
/// creations, the store reopens, and every file in every branch and
/// snapshot holds a complete version (no torn or missing content).
#[test]
fn a_store_killed_mid_churn_reopens_consistent() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let mut child = spawn_child(&store, "churn");
    wait_ready(&store, &mut child);
    std::thread::sleep(Duration::from_millis(700));
    child.kill().unwrap();
    child.wait().unwrap();

    let core = open(&store);
    let pid = core.register_process(1000, 1000, 0, 0);
    let check = |core: &FsCore| {
        for i in 0..7 {
            let path = format!("/f{i}");
            if exists(core, &pid, &path) {
                let body = String::from_utf8(read_file(core, &pid, &path)).unwrap();
                assert!(body.starts_with("version "), "{path} holds {body:?}");
                body["version ".len()..].parse::<u64>().expect("a whole version");
            }
        }
    };
    check(&core);
    assert!(
        !core.snapshot_list().is_empty(),
        "no snapshot was committed"
    );
    for (snap, _) in core.snapshot_list() {
        snapshot_view(&core, &pid, snap, || check(&core));
    }
    for branch in core.branch_list() {
        in_branch(&core, &pid, branch.id, || check(&core));
    }
}

/// One process owns a store at a time.
#[test]
fn a_store_has_one_owner() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let first = open(&store);
    assert!(FsCore::open_persistent(store_config(&store)).is_err());
    drop(first);
    let _second = open(&store);
}

/// Content of deleted branches and of writes that were never committed is
/// reclaimed when the store is reopened; content still referenced is not.
#[test]
fn unreferenced_content_is_reclaimed_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let blobs = |store: &Path| -> usize { walk_files(&store.join("blobs")) };
    {
        let core = open(&store);
        let pid = core.register_process(1000, 1000, 0, 0);
        write_file(&core, &pid, "/kept", &vec![b'k'; 4096]);
        let snap = core.snapshot_create(None).unwrap();
        let doomed = core.branch_create_from_snapshot(snap, None).unwrap();
        in_branch(&core, &pid, doomed, || {
            for i in 0..20 {
                write_file(&core, &pid, &format!("/tmp{i}"), &vec![b't'; 4096]);
            }
        });
        core.commit().unwrap();
        assert!(blobs(&store) >= 21);
        core.branch_delete(doomed, true).unwrap();
    }
    let core = open(&store);
    let pid = core.register_process(1000, 1000, 0, 0);
    assert_eq!(blobs(&store), 1, "only /kept's content is still referenced");
    assert_eq!(read_file(&core, &pid, "/kept"), vec![b'k'; 4096]);
}

fn walk_files(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                walk_files(&e.path())
            } else {
                1
            }
        })
        .sum()
}

/// Deleting a snapshot that a branch was rebased on (the branch was
/// snapshotted) keeps the branch's view, across a reopen.
#[test]
fn deleting_a_snapshot_keeps_the_branches_built_on_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    {
        let core = open(&store);
        let pid = core.register_process(1000, 1000, 0, 0);
        write_file(&core, &pid, "/a", b"a1");
        let s1 = core.snapshot_create(None).unwrap();
        write_file(&core, &pid, "/b", b"b1");
        let s2 = core.snapshot_create(None).unwrap();
        write_file(&core, &pid, "/a", b"a2");
        core.snapshot_delete(s1).unwrap();
        core.snapshot_delete(s2).unwrap();
    }
    let core = open(&store);
    let pid = core.register_process(1000, 1000, 0, 0);
    assert_eq!(read_file(&core, &pid, "/a"), b"a2");
    assert_eq!(read_file(&core, &pid, "/b"), b"b1");
    assert!(core.snapshot_list().is_empty());
}

/// A configuration that names a persistent store opens it through the
/// ordinary constructor, so every host that builds its core from a
/// configuration gets persistence from the configuration alone.
#[test]
fn fs_core_new_opens_a_persistent_backstore() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let config = || FsConfig {
        backstore: BackstoreMode::Persistent {
            root: store.clone(),
        },
        ..store_config(&store)
    };
    {
        let core = FsCore::new(config()).unwrap();
        let pid = core.register_process(1000, 1000, 0, 0);
        write_file(&core, &pid, "/f", b"kept");
        core.snapshot_create(Some("s")).unwrap();
    }
    let core = FsCore::new(config()).unwrap();
    let pid = core.register_process(1000, 1000, 0, 0);
    assert_eq!(read_file(&core, &pid, "/f"), b"kept");
    assert_eq!(core.snapshot_list().len(), 1);
}

/// `branch_create_from_current` shares an unlisted snapshot with the source
/// branch; deleting the new branch deletes it, so repeated short-lived
/// branches (the REST capture path) leave nothing behind, also after a
/// reopen.
#[test]
fn branches_from_current_leave_no_snapshot_behind() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    {
        let core = open(&store);
        let pid = core.register_process(1000, 1000, 0, 0);
        write_file(&core, &pid, "/f", b"v1");
        for i in 0..5 {
            let b = core.branch_create_from_current(None).unwrap();
            in_branch(&core, &pid, b, || write_file(&core, &pid, "/g", b"g"));
            core.branch_delete(b, true).unwrap();
            write_file(&core, &pid, "/f", format!("v{}", i + 2).as_bytes());
        }
        assert!(core.snapshots.lock().unwrap().is_empty());
    }
    let core = open(&store);
    let pid = core.register_process(1000, 1000, 0, 0);
    assert!(core.snapshots.lock().unwrap().is_empty());
    assert_eq!(core.branch_list().len(), 1);
    assert_eq!(read_file(&core, &pid, "/f"), b"v6");
    assert!(!exists(&core, &pid, "/g"));
}

/// The blob files a store holds.
fn blob_names(store: &Path) -> std::collections::BTreeSet<String> {
    fn walk(dir: &Path, out: &mut std::collections::BTreeSet<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                walk(&e.path(), out);
            } else {
                out.insert(e.file_name().to_string_lossy().into_owned());
            }
        }
    }
    let mut out = std::collections::BTreeSet::new();
    walk(&store.join("blobs"), &mut out);
    out
}

/// Deleting branches and snapshots returns the store to what the remaining
/// ones need, without a reopen: content only the deleted branch wrote
/// (including content it replaced or unlinked), content a deleted snapshot
/// held that every branch built on it had replaced, and nothing that is
/// still referenced. A reopen finds nothing more to sweep
/// (`AgentHarborFS-Persistence.md` § Testing, 5).
#[test]
fn deleting_branches_and_snapshots_reclaims_their_content() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let kept;
    {
        let core = open(&store);
        let pid = core.register_process(1000, 1000, 0, 0);
        write_file(&core, &pid, "/base", &vec![b'b'; 4096]);
        let snap = core.snapshot_create(None).unwrap();
        core.commit().unwrap();
        let before = blob_names(&store);

        // A branch that writes, rewrites, replaces and unlinks content.
        let scratch = core.branch_create_from_snapshot(snap, None).unwrap();
        in_branch(&core, &pid, scratch, || {
            for i in 0..10 {
                write_file(&core, &pid, &format!("/tmp{i}"), &vec![b't'; 8192]);
            }
            for _ in 0..3 {
                write_file(&core, &pid, "/tmp0", &vec![b'r'; 8192]);
            }
            write_file(&core, &pid, "/base", b"replaced in the branch");
            core.unlink(&pid, "/tmp1".as_ref()).unwrap();
        });
        // A branch that only changes metadata: it shares /base's content.
        let meta_only = core.branch_create_from_snapshot(snap, None).unwrap();
        in_branch(&core, &pid, meta_only, || {
            core.set_mode(&pid, "/base".as_ref(), 0o600).unwrap();
        });
        core.commit().unwrap();
        assert!(blob_names(&store).len() >= before.len() + 10);

        let freed = core.branch_delete(scratch, true).unwrap();
        assert!(freed >= 10 * 8192, "reclaimed only {freed} bytes");
        core.branch_delete(meta_only, true).unwrap();
        assert_eq!(
            blob_names(&store),
            before,
            "the branches' content is gone, /base's is not"
        );
        assert_eq!(read_file(&core, &pid, "/base"), vec![b'b'; 4096]);

        // A snapshot whose version of /d every branch built on it replaced.
        write_file(&core, &pid, "/d", b"d1");
        let s2 = core.snapshot_create(None).unwrap();
        write_file(&core, &pid, "/d", b"d2");
        core.commit().unwrap();
        let with_old = blob_names(&store);
        core.snapshot_delete(s2).unwrap();
        core.snapshot_delete(snap).unwrap();
        kept = blob_names(&store);
        assert_eq!(kept.len(), 2, "/base and /d: {kept:?}");
        assert_eq!(with_old.len(), 3);
        assert_eq!(read_file(&core, &pid, "/d"), b"d2");
    }
    let core = open(&store);
    let pid = core.register_process(1000, 1000, 0, 0);
    assert_eq!(blob_names(&store), kept, "a reopen found more to sweep");
    assert_eq!(read_file(&core, &pid, "/base"), vec![b'b'; 4096]);
    assert_eq!(read_file(&core, &pid, "/d"), b"d2");
}

/// A store written by the first format (no blob index) is upgraded when it
/// is opened, and deleting a branch then reclaims its content at once.
#[test]
fn a_format_1_store_is_upgraded_and_reclaims() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let branch;
    {
        let core = open(&store);
        let pid = core.register_process(1000, 1000, 0, 0);
        write_file(&core, &pid, "/kept", b"kept");
        let snap = core.snapshot_create(None).unwrap();
        branch = core.branch_create_from_snapshot(snap, None).unwrap();
        in_branch(&core, &pid, branch, || {
            for i in 0..5 {
                write_file(&core, &pid, &format!("/f{i}"), b"branch content");
            }
        });
    }
    {
        let db = rusqlite::Connection::open(store.join("meta.sqlite")).unwrap();
        db.execute_batch(
            "DROP TABLE blob_refs; DROP TABLE garbage;
             UPDATE meta SET value = '1' WHERE key = 'format_version';",
        )
        .unwrap();
    }
    let core = open(&store);
    let pid = core.register_process(1000, 1000, 0, 0);
    assert_eq!(blob_names(&store).len(), 6);
    core.branch_delete(branch, true).unwrap();
    assert_eq!(blob_names(&store).len(), 1);
    assert_eq!(read_file(&core, &pid, "/kept"), b"kept");
}

fn parent_of(core: &FsCore, branch: BranchId) -> Option<BranchId> {
    core.branch_list()
        .into_iter()
        .find(|b| b.id == branch)
        .unwrap_or_else(|| panic!("branch {branch} is not listed"))
        .parent_branch
}

fn snapshot_record(core: &FsCore, snapshot: SnapshotId) -> Option<crate::types::SnapshotRecord> {
    core.snapshot_records().into_iter().find(|s| s.id == snapshot)
}

/// WA3b D1 (`tree_parent_is_genesis`, and the AgentHarborFS shape of
/// `tree_deleting_a_parent_keeps_its_children_agentharborfs` at the core):
/// a branch records the branch its snapshot was taken of as its parent, once;
/// deleting the parent deletes it only, its children keep their content and
/// their recorded parent, also across a reopen; the snapshot a child was made
/// from survives as an orphan (`EBUSY` to delete) until its last dependent is
/// deleted, and then everything the tree held is reclaimed.
#[test]
fn a_branch_keeps_its_genesis_parent_and_its_orphan_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let (b, c, d, sb, sc, before);
    {
        let core = open(&store);
        let pid = core.register_process(1000, 1000, 0, 0);
        write_file(&core, &pid, "/base", &vec![b'b'; 4096]);
        let base = core.snapshot_create(None).unwrap();
        core.commit().unwrap();
        before = blob_names(&store);

        b = core.branch_create_from_snapshot(base, Some("b")).unwrap();
        assert_eq!(
            parent_of(&core, b),
            None,
            "a snapshot of the lower layer has no source branch"
        );
        in_branch(&core, &pid, b, || {
            write_file(&core, &pid, "/in-b", &vec![b'B'; 8192])
        });
        sb = core.snapshot_create_for_branch(b, None).unwrap();
        c = core.branch_create_from_snapshot(sb, Some("c")).unwrap();
        in_branch(&core, &pid, c, || {
            write_file(&core, &pid, "/in-c", &vec![b'C'; 8192])
        });
        sc = core.snapshot_create_for_branch(c, None).unwrap();
        d = core.branch_create_from_snapshot(sc, Some("d")).unwrap();
        assert_eq!(parent_of(&core, c), Some(b));
        assert_eq!(parent_of(&core, d), Some(c));
        assert_eq!(snapshot_record(&core, sb).unwrap().source_branch, Some(b));

        core.branch_delete(b, true).unwrap();
        assert_eq!(
            parent_of(&core, c),
            Some(b),
            "the parent is genesis: kept after B is deleted"
        );
        in_branch(&core, &pid, c, || {
            assert_eq!(read_file(&core, &pid, "/in-b"), vec![b'B'; 8192]);
            write_file(&core, &pid, "/still-writable", b"yes");
        });
        assert!(
            snapshot_record(&core, sb).unwrap().orphaned,
            "B's snapshot C was made from is an orphan"
        );
        assert!(
            matches!(core.snapshot_delete(sb), Err(FsError::Busy)),
            "an orphan with a dependent is busy"
        );
        core.commit().unwrap();
    }
    let core = open(&store);
    let pid = core.register_process(1000, 1000, 0, 0);
    assert_eq!(parent_of(&core, c), Some(b), "the parent survives a reopen");
    assert_eq!(parent_of(&core, d), Some(c));
    assert!(snapshot_record(&core, sb).unwrap().orphaned);

    core.branch_delete(c, true).unwrap();
    assert!(
        snapshot_record(&core, sb).is_none(),
        "the orphan goes with its last dependent"
    );
    assert!(
        snapshot_record(&core, sc).unwrap().orphaned,
        "C's snapshot D depends on is now an orphan"
    );
    in_branch(&core, &pid, d, || {
        assert_eq!(read_file(&core, &pid, "/in-c"), vec![b'C'; 8192])
    });
    core.branch_delete(d, true).unwrap();
    assert!(snapshot_record(&core, sc).is_none());
    assert_eq!(
        blob_names(&store),
        before,
        "everything the tree held is reclaimed"
    );
}

/// A snapshot of a deleted branch that nothing was made from is not an
/// orphan kept for anyone: it stays, as an explicit snapshot, until it is
/// deleted (only snapshots with dependents are released with their last
/// dependent).
#[test]
fn a_snapshot_without_dependents_outlives_its_deleted_branch() {
    let dir = tempfile::tempdir().unwrap();
    let core = open(&dir.path().join("store"));
    let pid = core.register_process(1000, 1000, 0, 0);
    write_file(&core, &pid, "/base", b"base");
    let base = core.snapshot_create(None).unwrap();
    let b = core.branch_create_from_snapshot(base, None).unwrap();
    let sb = core.snapshot_create_for_branch(b, Some("kept")).unwrap();
    core.branch_delete(b, true).unwrap();
    let record = snapshot_record(&core, sb).expect("the snapshot stays");
    assert!(record.orphaned);
    let later = core.branch_create_from_snapshot(sb, None).expect("and can still be branched");
    assert_eq!(parent_of(&core, later), Some(b));
}

/// WA3b A2: the scopes a branch or snapshot was created within
/// (`created_within`, `AgentHarborFS-Control-Messages.md` § Bound control
/// channels) are part of its persistent record (`AgentHarborFS-Persistence.md`),
/// so a daemon that reopens its store still confines a bound channel to what
/// it created. The whole chain is recorded, so it still answers after a
/// branch in it is deleted. Objects created outside any bound channel record
/// none.
#[test]
fn created_within_survives_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let (b, c, d, s);
    {
        let core = open(&store);
        let base = core.snapshot_create(None).unwrap();
        b = core.branch_create_from_snapshot(base, Some("b")).unwrap();
        s = core.snapshot_create_for_branch_within(b, Some("s"), Some(b)).unwrap();
        c = core
            .branch_create_from_snapshot_within(s, Some("c"), None, None, Some(b))
            .unwrap();
        let sc = core.snapshot_create_for_branch_within(c, None, Some(c)).unwrap();
        d = core
            .branch_create_from_snapshot_within(sc, Some("d"), None, None, Some(c))
            .unwrap();
        assert_eq!(core.branch_created_within(c), vec![b]);
        assert_eq!(core.snapshot_created_within(s), vec![b]);
        assert_eq!(core.branch_created_within(d), vec![c, b], "the whole chain");
        assert!(
            core.branch_created_within(b).is_empty(),
            "B was created unbound"
        );
        assert!(core.snapshot_created_within(base).is_empty());
        core.branch_delete(c, true).unwrap();
        assert_eq!(
            core.branch_created_within(d),
            vec![c, b],
            "kept after C is deleted"
        );
        core.commit().unwrap();
    }
    let core = open(&store);
    assert_eq!(
        core.snapshot_created_within(s),
        vec![b],
        "survives a reopen"
    );
    assert_eq!(core.branch_created_within(d), vec![c, b]);
    assert!(core.branch_created_within(b).is_empty());
}
