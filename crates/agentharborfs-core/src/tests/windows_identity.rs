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

// ── Interpose mode: the daemon's forwarded opens and listings ──────────────

use super::windows_links::Session;
use crate::platform::{O_CREAT, O_RDONLY, O_TRUNC, O_WRONLY};
use std::collections::HashMap;

/// The file index an interposed open of `path` reports
/// (`WindowsOpenTarget::file_index`, which the shim reports instead of the
/// backstore copy's own).
fn open_index(s: &Session, path: &Path, flags: u32) -> u64 {
    s.open(path, flags).expect("open").file_index
}

/// What an interposed listing of `dir` reports for each entry, by name.
fn listed(s: &Session, dir: &Path) -> HashMap<String, u64> {
    let h = s.core.opendir(&s.pid, dir).expect("opendir");
    let entries = s.core.readdir_all_with_identities(&s.pid, h).expect("listing");
    s.core.closedir(&s.pid, h).expect("closedir");
    entries
        .into_iter()
        .map(|(entry, id)| (entry.name, id.map_or(0, ObjectIdentity::file_index)))
        .collect()
}

fn is_node_index(index: u64) -> bool {
    index >> 48 == 0 && index & ObjectIdentity::NODE_INDEX_TAG != 0
}

/// In interpose mode every open copies the object up into the backstore and
/// the program's handle is on that copy, so the identity it reports is the
/// one the daemon gives with the open, and a listing reports the same one
/// for each entry: a workspace object's host index before and after the
/// open's copy-up and a write, a node's for a file created in the branch and
/// for the copy of a hard-link name, and none (the handle's own) for a
/// passthrough object. Until 2026-10-05 the open's copy-up made a node with
/// its own identity and every listed identity was 0.
#[test]
fn an_interposed_open_and_listing_report_the_objects_identity() {
    let s = Session::new();
    std::fs::write(s.ws("hl-a.txt"), "HL").unwrap();
    std::fs::hard_link(s.ws("hl-a.txt"), s.ws("hl-b.txt")).unwrap();
    let host = |rel: &str| host_index(&s.ws(rel));
    let inner = host_index(&s.ws("tdir").join("inner.txt"));

    // Before any open, a listing names the host objects.
    let before = listed(&s, s.ws.path());
    assert_eq!(before["tfile.txt"], host("tfile.txt"));
    assert_eq!(before["tdir"], host("tdir"));
    assert_eq!(before["hl-a.txt"], host("hl-a.txt"));
    assert_eq!(
        before["hl-b.txt"],
        host("hl-a.txt"),
        "two names of one file"
    );

    // An open copies the object up and reports what the listing did, and a
    // write keeps it.
    assert_eq!(
        open_index(&s, &s.ws("tfile.txt"), O_RDONLY),
        host("tfile.txt")
    );
    assert_eq!(
        open_index(&s, &s.ws("tfile.txt"), O_WRONLY | O_TRUNC),
        host("tfile.txt")
    );
    assert_eq!(open_index(&s, &s.ws("tdir"), O_RDONLY), host("tdir"));
    assert_eq!(
        open_index(&s, &s.ws("tdir").join("inner.txt"), O_RDONLY),
        inner
    );
    assert_eq!(
        open_index(&s, s.ws.path(), O_RDONLY),
        host_index(s.ws.path())
    );

    // The copy of a hard-link name is a new file; a created file is a node.
    let hla = open_index(&s, &s.ws("hl-a.txt"), O_RDONLY);
    assert!(is_node_index(hla), "{hla:#x}");
    let new = open_index(&s, &s.ws("new.txt"), O_WRONLY | O_CREAT | O_TRUNC);
    assert!(is_node_index(new), "{new:#x}");
    assert_ne!(hla, new);
    assert_eq!(open_index(&s, &s.ws("new.txt"), O_RDONLY), new, "stable");

    // A listing now reports what the opens report.
    let after = listed(&s, s.ws.path());
    assert_eq!(after["tfile.txt"], host("tfile.txt"));
    assert_eq!(after["tdir"], host("tdir"));
    assert_eq!(after["hl-a.txt"], hla);
    assert_eq!(after["hl-b.txt"], host("hl-a.txt"));
    assert_eq!(after["new.txt"], new);
    assert_eq!(listed(&s, &s.ws("tdir"))["inner.txt"], inner);

    // A passthrough open is the host object itself: no identity to report
    // over the handle's own.
    assert_eq!(
        open_index(&s, &s.out.path().join("outside.txt"), O_RDONLY),
        0
    );
}
