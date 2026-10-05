// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Object identities (`specs/Sandboxing/Local-Sandboxing-on-Windows.md`
//! § 5.8 "File identity"): what [`FsCore::object_identity_in_branch`]
//! reports, and that it is the object's for its life — a lower-layer object
//! keeps the host's file index through a copy-up and a rename, a node created
//! in the branch has its own in the range no host object has, and two names
//! of one host object stop sharing an identity once the overlay has made
//! them two files.

use super::*;
use crate::win_host_object;
use std::path::Path;

/// A WinFsp-shaped core over `<temp>\lower`, and a branch of it.
fn core_and_branch(temp: &tempfile::TempDir) -> (FsCore, BranchId, PID) {
    let core = test_core_with_overlay(temp);
    let pid = core.register_process(1000, 1000, 0, 0);
    let snapshot = core.snapshot_create(None).expect("snapshot");
    let branch = core.branch_create_from_snapshot(snapshot, None).expect("branch");
    (core, branch, pid)
}

fn host_index(path: &Path) -> u64 {
    win_host_object::query(path).expect("host object").file_index
}

fn identity(core: &FsCore, branch: BranchId, pid: &PID, path: &str) -> ObjectIdentity {
    core.object_identity_in_branch(branch, pid, Path::new(path))
        .expect("identity")
        .expect("an identity")
}

#[test]
fn a_lower_object_keeps_the_hosts_identity_through_copy_up_and_rename() {
    let temp = tempfile::TempDir::new().unwrap();
    let lower = temp.path().join("lower");
    std::fs::create_dir_all(lower.join("d")).unwrap();
    std::fs::write(lower.join("d").join("a.txt"), b"A").unwrap();
    let (core, branch, pid) = core_and_branch(&temp);
    let file = host_index(&lower.join("d").join("a.txt"));
    let dir = host_index(&lower.join("d"));

    assert_eq!(
        identity(&core, branch, &pid, "/d/a.txt"),
        ObjectIdentity::Host(file)
    );
    assert_eq!(
        identity(&core, branch, &pid, "/d"),
        ObjectIdentity::Host(dir)
    );
    assert_eq!(
        identity(&core, branch, &pid, "/"),
        ObjectIdentity::Host(host_index(&lower)),
        "the branch root is the workspace directory"
    );

    // An open copies the file (and its directory) up; a write changes it.
    let h = core.open_in_branch(branch, &pid, Path::new("/d/a.txt"), &rw()).unwrap();
    core.write(&pid, h, 0, b"CHANGED").unwrap();
    core.close(&pid, h).unwrap();
    assert_eq!(
        identity(&core, branch, &pid, "/d/a.txt"),
        ObjectIdentity::Host(file)
    );
    assert_eq!(
        identity(&core, branch, &pid, "/d"),
        ObjectIdentity::Host(dir)
    );

    core.rename_in_branch(branch, &pid, Path::new("/d/a.txt"), Path::new("/d/c.txt"))
        .unwrap();
    assert_eq!(
        identity(&core, branch, &pid, "/d/c.txt"),
        ObjectIdentity::Host(file)
    );
    // The old name has an identity exactly when it still names an object.
    let old = Path::new("/d/a.txt");
    assert_eq!(
        core.object_identity_in_branch(branch, &pid, old).is_ok(),
        core.getattr_in_branch(branch, &pid, old).is_ok()
    );
}

#[test]
fn a_node_created_in_the_branch_has_its_own_identity_outside_every_host_range() {
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join("lower")).unwrap();
    let (core, branch, pid) = core_and_branch(&temp);
    for name in ["/one.txt", "/two.txt"] {
        let h = core.create_in_branch(branch, &pid, Path::new(name), &rw_create()).unwrap();
        core.close(&pid, h).unwrap();
    }
    core.mkdir_in_branch(branch, &pid, Path::new("/dir"), 0o755).unwrap();
    let ids: Vec<ObjectIdentity> = ["/one.txt", "/two.txt", "/dir"]
        .iter()
        .map(|p| identity(&core, branch, &pid, p))
        .collect();
    for id in &ids {
        assert!(matches!(id, ObjectIdentity::Node(_)), "{id:?}");
        let index = id.file_index();
        assert_eq!(
            index >> 48,
            0,
            "an NTFS sequence number is never 0: {index:#x}"
        );
        assert_ne!(index & ObjectIdentity::NODE_INDEX_TAG, 0, "{index:#x}");
    }
    assert_ne!(ids[0], ids[1]);
    assert_ne!(ids[0], ids[2]);
    assert_ne!(ids[0].file_index(), ids[1].file_index());
    // Stable: asked again, and after a write.
    let h = core.open_in_branch(branch, &pid, Path::new("/one.txt"), &rw()).unwrap();
    core.write(&pid, h, 0, b"X").unwrap();
    core.close(&pid, h).unwrap();
    assert_eq!(identity(&core, branch, &pid, "/one.txt"), ids[0]);
}

#[test]
fn hard_link_names_share_the_hosts_identity_until_one_is_copied_up() {
    let temp = tempfile::TempDir::new().unwrap();
    let lower = temp.path().join("lower");
    std::fs::create_dir_all(&lower).unwrap();
    std::fs::write(lower.join("hl-a.txt"), b"HL").unwrap();
    std::fs::hard_link(lower.join("hl-a.txt"), lower.join("hl-b.txt")).unwrap();
    let (core, branch, pid) = core_and_branch(&temp);
    let shared = ObjectIdentity::Host(host_index(&lower.join("hl-a.txt")));
    assert_eq!(identity(&core, branch, &pid, "/hl-a.txt"), shared);
    assert_eq!(identity(&core, branch, &pid, "/hl-b.txt"), shared);

    // The copy of one name is a new file: writing it leaves the other name's
    // content, so the two must not be reported as one file.
    let h = core.open_in_branch(branch, &pid, Path::new("/hl-a.txt"), &rw()).unwrap();
    core.write(&pid, h, 0, b"CHANGED").unwrap();
    core.close(&pid, h).unwrap();
    let copied = identity(&core, branch, &pid, "/hl-a.txt");
    assert!(matches!(copied, ObjectIdentity::Node(_)), "{copied:?}");
    assert_eq!(identity(&core, branch, &pid, "/hl-b.txt"), shared);
}

#[test]
fn a_listing_reports_each_entrys_identity() {
    let temp = tempfile::TempDir::new().unwrap();
    let lower = temp.path().join("lower");
    std::fs::create_dir_all(lower.join("d").join("sub")).unwrap();
    std::fs::write(lower.join("d").join("a.txt"), b"A").unwrap();
    std::fs::write(lower.join("d").join("b.txt"), b"B").unwrap();
    let (core, branch, pid) = core_and_branch(&temp);
    // Opening `b.txt` copies it and `d` up; `new.txt` is created beside it.
    let h = core.open_in_branch(branch, &pid, Path::new("/d/b.txt"), &rw()).unwrap();
    core.close(&pid, h).unwrap();
    let h = core
        .create_in_branch(branch, &pid, Path::new("/d/new.txt"), &rw_create())
        .unwrap();
    core.close(&pid, h).unwrap();

    let names = ["a.txt", "b.txt", "new.txt", "sub", "missing"];
    let listed = core.child_identities_in_branch(branch, &pid, Path::new("/d"), &names);
    for (name, got) in names.iter().zip(&listed) {
        let one = core.object_identity_in_branch(branch, &pid, &Path::new("/d").join(name));
        match one {
            Ok(want) => assert_eq!(*got, want, "{name}"),
            Err(_) => assert_eq!(*got, None, "{name}"),
        }
    }
    assert_eq!(
        listed[0],
        Some(ObjectIdentity::Host(host_index(
            &lower.join("d").join("a.txt")
        )))
    );
    assert_eq!(
        listed[1],
        Some(ObjectIdentity::Host(host_index(
            &lower.join("d").join("b.txt")
        )))
    );
    assert!(matches!(listed[2], Some(ObjectIdentity::Node(_))));
    assert_eq!(
        listed[3],
        Some(ObjectIdentity::Host(host_index(
            &lower.join("d").join("sub")
        )))
    );
    assert_eq!(listed[4], None);
}
