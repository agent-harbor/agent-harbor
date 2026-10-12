// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Snapshots and branches as copy-on-write object tables
//! (`specs/AgentHarborFS/AgentHarborFS-Persistence.md` § "Copy-on-write
//! model"). The real core and in-memory storage; no mocks.
//!
//! A snapshot is read here through a branch created from it after the source
//! branch changed, which is the only way the API exposes a snapshot's tree.

use super::*;

fn read_file(core: &FsCore, pid: &PID, path: &str) -> Vec<u8> {
    let h = core.open(pid, path.as_ref(), &ro()).unwrap();
    let mut buf = vec![0u8; 4096];
    let n = core.read(pid, h, 0, &mut buf).unwrap();
    core.close(pid, h).unwrap();
    buf.truncate(n);
    buf
}

/// Write `data` as the whole content of `path`, creating it if needed.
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

fn exists(core: &FsCore, pid: &PID, path: &str) -> bool {
    core.getattr(pid, path.as_ref()).is_ok()
}

/// Read `path` in `branch` through `pid`, then unbind.
fn in_branch<T>(core: &FsCore, pid: &PID, branch: BranchId, f: impl FnOnce() -> T) -> T {
    core.bind_process_to_branch_for_interpose_with_pid(branch, pid.0).unwrap();
    let out = f();
    core.unbind_process_for_interpose_with_pid(pid.0).unwrap();
    out
}

/// Every kind of change made in a branch after a snapshot — file content,
/// a new file, a deleted file, a renamed file, a new directory, a mode
/// change — stays out of the snapshot. Before object tables a snapshot
/// shared the branch's live directories, so all but the content change
/// leaked into it.
#[test]
fn changes_after_a_snapshot_never_reach_it() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/d".as_ref(), 0o755).unwrap();
    write_file(&core, &pid, "/d/kept", b"original");
    write_file(&core, &pid, "/d/deleted", b"gone later");
    write_file(&core, &pid, "/d/renamed", b"moved later");
    write_file(&core, &pid, "/d/chmod", b"x");
    core.set_mode(&pid, "/d/chmod".as_ref(), 0o644).unwrap();

    let snap = core.snapshot_create(Some("base")).unwrap();

    write_file(&core, &pid, "/d/kept", b"modified");
    write_file(&core, &pid, "/d/added", b"new");
    core.unlink(&pid, "/d/deleted".as_ref()).unwrap();
    core.rename(&pid, "/d/renamed".as_ref(), "/d/moved".as_ref()).unwrap();
    core.mkdir(&pid, "/d/subdir".as_ref(), 0o755).unwrap();
    core.set_mode(&pid, "/d/chmod".as_ref(), 0o600).unwrap();

    // The default branch sees its own changes...
    assert_eq!(read_file(&core, &pid, "/d/kept"), b"modified");
    assert!(exists(&core, &pid, "/d/added"));

    // ...and the snapshot does not.
    let view = core.branch_create_from_snapshot(snap, Some("view")).unwrap();
    in_branch(&core, &pid, view, || {
        assert_eq!(read_file(&core, &pid, "/d/kept"), b"original");
        assert!(
            !exists(&core, &pid, "/d/added"),
            "a new file leaked into the snapshot"
        );
        assert_eq!(read_file(&core, &pid, "/d/deleted"), b"gone later");
        assert_eq!(read_file(&core, &pid, "/d/renamed"), b"moved later");
        assert!(
            !exists(&core, &pid, "/d/moved"),
            "a rename leaked into the snapshot"
        );
        assert!(
            !exists(&core, &pid, "/d/subdir"),
            "a new directory leaked into the snapshot"
        );
        let mode = core.getattr(&pid, "/d/chmod".as_ref()).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o644, "a mode change leaked into the snapshot");
    });
}

/// Two branches of one snapshot diverge independently, in both directions.
#[test]
fn branches_of_one_snapshot_are_isolated_from_each_other() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    write_file(&core, &pid, "/f", b"base");
    let snap = core.snapshot_create(None).unwrap();
    let a = core.branch_create_from_snapshot(snap, Some("a")).unwrap();
    let b = core.branch_create_from_snapshot(snap, Some("b")).unwrap();

    in_branch(&core, &pid, a, || {
        write_file(&core, &pid, "/f", b"from a");
        write_file(&core, &pid, "/only-a", b"a");
    });
    in_branch(&core, &pid, b, || {
        assert_eq!(read_file(&core, &pid, "/f"), b"base");
        assert!(!exists(&core, &pid, "/only-a"));
        write_file(&core, &pid, "/f", b"from b");
    });
    in_branch(&core, &pid, a, || {
        assert_eq!(read_file(&core, &pid, "/f"), b"from a");
    });
    assert_eq!(read_file(&core, &pid, "/f"), b"base");
}

/// Creating a snapshot or a branch copies no objects: the new table is the
/// old one, shared, until something changes.
#[test]
fn snapshot_and_branch_creation_share_the_whole_table() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    for i in 0..200 {
        write_file(&core, &pid, &format!("/f{i}"), b"x");
    }
    let snap = core.snapshot_create(None).unwrap();
    let branch = core.branch_create_from_snapshot(snap, None).unwrap();
    let nodes = core.nodes().lock().unwrap();
    let default_table = nodes.table(BranchId::DEFAULT).unwrap();
    let snap_table = nodes.table(snap).unwrap();
    let branch_table = nodes.table(branch).unwrap();
    assert!(
        default_table.ptr_eq(snap_table),
        "snapshot creation copied the table"
    );
    assert!(
        snap_table.ptr_eq(branch_table),
        "branch creation copied the table"
    );
}

/// A hard link is one object in a branch created from a snapshot: a write
/// through one name is seen through the other, and not in the snapshot.
#[test]
fn hard_links_stay_one_object_in_a_branch() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    write_file(&core, &pid, "/a", b"shared");
    core.link(&pid, "/a".as_ref(), "/b".as_ref()).unwrap();
    let snap = core.snapshot_create(None).unwrap();
    let branch = core.branch_create_from_snapshot(snap, None).unwrap();

    in_branch(&core, &pid, branch, || {
        let h = core.open(&pid, "/a".as_ref(), &rw()).unwrap();
        core.write(&pid, h, 0, b"SHARED").unwrap();
        core.close(&pid, h).unwrap();
        assert_eq!(read_file(&core, &pid, "/b"), b"SHARED");
        assert_eq!(core.getattr(&pid, "/a".as_ref()).unwrap().nlink, 2);
    });
    let view = core.branch_create_from_snapshot(snap, None).unwrap();
    in_branch(&core, &pid, view, || {
        assert_eq!(read_file(&core, &pid, "/b"), b"shared");
    });
}

/// A handle open across a snapshot keeps naming the same object: later
/// writes through it land in the branch, never in the snapshot.
#[test]
fn a_handle_open_across_a_snapshot_keeps_writing_its_branch() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let h = core.create(&pid, "/log".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"before").unwrap();
    let snap = core.snapshot_create(None).unwrap();
    core.write(&pid, h, 6, b"-after").unwrap();
    core.close(&pid, h).unwrap();

    assert_eq!(read_file(&core, &pid, "/log"), b"before-after");
    let view = core.branch_create_from_snapshot(snap, None).unwrap();
    in_branch(&core, &pid, view, || {
        assert_eq!(read_file(&core, &pid, "/log"), b"before");
    });
}

/// Deleting a branch drops its table and leaves the snapshot it came from,
/// and branches still created from it, intact.
#[test]
fn deleting_a_branch_leaves_its_snapshot_intact() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    write_file(&core, &pid, "/f", b"base");
    let snap = core.snapshot_create(None).unwrap();
    let doomed = core.branch_create_from_snapshot(snap, None).unwrap();
    in_branch(&core, &pid, doomed, || {
        write_file(&core, &pid, "/f", b"doomed")
    });
    core.branch_delete(doomed, false).unwrap();
    assert!(core.nodes().lock().unwrap().table(doomed).is_none());

    let view = core.branch_create_from_snapshot(snap, None).unwrap();
    in_branch(&core, &pid, view, || {
        assert_eq!(read_file(&core, &pid, "/f"), b"base");
    });
}
