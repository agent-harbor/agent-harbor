// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows file attributes of workspace objects in interpose mode
//! (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2): what
//! [`FsCore::interposed_file_attributes`] and
//! [`FsCore::listing_file_attributes`] report — the host object's own until
//! the session changes them — and where the branch keeps them: on the
//! object's copy in the backstore, which an interposed copy-up gives the
//! host object's attributes and an interposed create the ones the open
//! names. Until 2026-10-06 every path query and listing of a workspace
//! object reported `FILE_ATTRIBUTE_NORMAL` and a copy-up dropped the
//! object's attributes (issue `2026-10-05-sandboxed-files-report-synthetic-attributes`, fixed in `9c0e2bd2d1`).

use super::windows_links::Session;
use crate::platform::{O_CREAT, O_DIRECTORY, O_EXCL, O_RDONLY, O_WRONLY};
use crate::win_host_object;
use std::collections::HashMap;
use std::path::Path;

const READONLY: u32 = 0x1;
const HIDDEN: u32 = 0x2;
const SYSTEM: u32 = 0x4;
const DIRECTORY: u32 = 0x10;
const ARCHIVE: u32 = 0x20;
const NORMAL: u32 = 0x80;
const NOT_CONTENT_INDEXED: u32 = 0x2000;

fn host_attributes(path: &Path) -> u32 {
    win_host_object::attributes(path).expect("host attributes")
}

/// Give the host object at `path` exactly `attributes`.
fn set(path: &Path, attributes: u32) {
    win_host_object::set_attributes(path, attributes).expect("SetFileAttributesW");
}

/// What an interposed listing of `dir` reports for each entry, by name.
fn listed(s: &Session, dir: &Path) -> HashMap<String, Option<u32>> {
    let h = s.core.opendir(&s.pid, dir).expect("opendir");
    let entries = s.core.readdir_all(&s.pid, h).expect("listing");
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    let attributes = s.core.listing_file_attributes(&s.pid, h, &names).expect("attributes");
    s.core.closedir(&s.pid, h).expect("closedir");
    names.iter().map(|n| n.to_string()).zip(attributes).collect()
}

/// The workspace objects the tests look at, with the attributes they have
/// on the host: `(name, attributes)`.
fn seed(s: &Session) -> Vec<(&'static str, u32)> {
    std::fs::create_dir(s.ws("hdir")).unwrap();
    std::fs::write(s.ws("hdir").join("in.txt"), "IN").unwrap();
    let objects = [
        ("plain.txt", ARCHIVE),
        ("ro.txt", READONLY | ARCHIVE),
        ("hidden.txt", HIDDEN | ARCHIVE),
        ("system.txt", SYSTEM | ARCHIVE),
        ("nci.txt", NOT_CONTENT_INDEXED),
        ("bare.txt", NORMAL),
    ];
    for (name, attributes) in objects {
        std::fs::write(s.ws(name), name).unwrap();
        set(&s.ws(name), attributes);
    }
    set(&s.ws("hdir"), HIDDEN);
    let mut all: Vec<(&'static str, u32)> = objects.to_vec();
    all.push(("hdir", HIDDEN | DIRECTORY));
    for (name, attributes) in &all {
        assert_eq!(host_attributes(&s.ws(name)), *attributes, "fixture {name}");
    }
    all
}

/// A workspace object reports the host object's attributes before anything
/// opens it, and after an interposed open has copied it up — the copy has
/// them too, so the forwarded handle reports them as well; the directory a
/// copy-up materializes as a parent keeps its own. The host objects are
/// untouched.
#[test]
fn an_interposed_copy_up_keeps_the_objects_attributes() {
    let s = Session::new();
    let objects = seed(&s);

    let before = listed(&s, s.ws.path());
    for (name, attributes) in &objects {
        assert_eq!(
            s.core.interposed_file_attributes(&s.pid, &s.ws(name)),
            Some(*attributes),
            "path query of {name} before an open"
        );
        assert_eq!(before[*name], Some(*attributes), "listing of {name}");
    }

    // A child's open copies its directory up first, as a parent.
    let inner = s.open(&s.ws("hdir").join("in.txt"), O_RDONLY).expect("open in.txt");
    let parent_copy = inner.path.parent().expect("the copy's directory");
    assert_eq!(
        host_attributes(parent_copy),
        HIDDEN | DIRECTORY,
        "a parent copied up keeps its attributes"
    );
    for (name, attributes) in &objects {
        let target = s.open(&s.ws(name), O_RDONLY).expect("open");
        assert_ne!(target.path, s.ws(name), "{name} is served from the branch");
        assert_eq!(
            host_attributes(&target.path),
            *attributes,
            "the copy of {name} has the object's attributes"
        );
        assert_eq!(
            s.core.interposed_file_attributes(&s.pid, &s.ws(name)),
            Some(*attributes),
            "path query of {name} after the copy-up"
        );
    }
    let after = listed(&s, s.ws.path());
    for (name, attributes) in &objects {
        assert_eq!(after[*name], Some(*attributes), "listing of {name} after");
        assert_eq!(
            host_attributes(&s.ws(name)),
            *attributes,
            "the host object {name}"
        );
    }
}

/// What the session sets on an object — on its copy, where the forwarded
/// handle sets it — is what the object reports from then on, through its
/// path and in listings; the host object keeps its own.
#[test]
fn the_branch_keeps_the_attributes_set_on_an_objects_copy() {
    let s = Session::new();
    seed(&s);
    let copy = s.open(&s.ws("plain.txt"), O_WRONLY).expect("open").path;
    set(&copy, HIDDEN | READONLY);
    let cleared = s.open(&s.ws("ro.txt"), O_RDONLY).expect("open").path;
    set(&cleared, NORMAL);

    for (name, want) in [("plain.txt", HIDDEN | READONLY), ("ro.txt", NORMAL)] {
        assert_eq!(
            s.core.interposed_file_attributes(&s.pid, &s.ws(name)),
            Some(want),
            "{name}"
        );
        assert_eq!(listed(&s, s.ws.path())[name], Some(want), "{name}");
    }
    assert_eq!(host_attributes(&s.ws("plain.txt")), ARCHIVE);
    assert_eq!(host_attributes(&s.ws("ro.txt")), READONLY | ARCHIVE);
    set(&copy, NORMAL); // let the backstore go
}

/// An object an interposed open creates gets the attributes the open names
/// — a file archive too, as a new file has — and none when it names none.
#[test]
fn an_interposed_create_gives_the_new_object_the_attributes_it_names() {
    let s = Session::new();
    let create = |name: &str, flags: u32, attributes: u32| {
        s.core
            .fd_open_windows_resolve_target_with_attributes(
                4242,
                &s.ws(name),
                flags | O_CREAT | O_EXCL,
                attributes,
            )
            .expect("create")
            .path
    };
    let hidden = create("new-hidden.txt", O_WRONLY, HIDDEN | NORMAL);
    assert_eq!(host_attributes(&hidden), HIDDEN | ARCHIVE);
    let plain = create("new-plain.txt", O_WRONLY, NORMAL);
    assert_eq!(host_attributes(&plain), ARCHIVE);
    let dir = create("new-dir", O_RDONLY | O_DIRECTORY, HIDDEN | DIRECTORY);
    assert_eq!(host_attributes(&dir), HIDDEN | DIRECTORY);
    // `FILE_ATTRIBUTE_NOT_CONTENT_INDEXED` is not given at creation, as NTFS
    // does not give it (measured on the host, 2026-10-07): a `CreateFileW`
    // or `CreateFile2` naming it made a workspace file not-content-indexed.
    let nci = create("new-nci.txt", O_WRONLY, NOT_CONTENT_INDEXED | HIDDEN);
    assert_eq!(host_attributes(&nci), HIDDEN | ARCHIVE);
    let nci_only = create("new-nci-only.txt", O_WRONLY, NOT_CONTENT_INDEXED);
    assert_eq!(host_attributes(&nci_only), ARCHIVE);
    let nci_dir = create("new-nci-dir", O_RDONLY | O_DIRECTORY, NOT_CONTENT_INDEXED);
    assert_eq!(host_attributes(&nci_dir), DIRECTORY);
    // A read-only file is made read-only by the caller once its creating
    // open has its copy open (`WindowsOpenTarget::created`): that open may
    // write it, as on the host.
    let target = s
        .core
        .fd_open_windows_resolve_target_with_attributes(
            4242,
            &s.ws("new-ro.txt"),
            O_WRONLY | O_CREAT | O_EXCL,
            READONLY | HIDDEN,
        )
        .expect("create read-only");
    assert_eq!(target.created, Some(true));
    assert_eq!(host_attributes(&target.path), HIDDEN | ARCHIVE);
    assert_eq!(
        s.open(&s.ws("new-hidden.txt"), O_RDONLY).expect("open").created,
        Some(false),
        "an open of an existing object creates nothing"
    );
    for (name, want) in [
        ("new-hidden.txt", HIDDEN | ARCHIVE),
        ("new-plain.txt", ARCHIVE),
        ("new-dir", HIDDEN | DIRECTORY),
    ] {
        assert_eq!(
            s.core.interposed_file_attributes(&s.pid, &s.ws(name)),
            Some(want),
            "{name}"
        );
        assert!(
            !s.ws(name).exists(),
            "{name} is the branch's, not the host's"
        );
    }
}

/// An object outside the workspace is the host's own and reports the
/// host's attributes; a blacklisted one reports none.
#[test]
fn an_object_outside_the_workspace_reports_the_hosts_attributes() {
    let s = Session::new();
    let outside = s.out.path().join("outside.txt");
    set(&outside, HIDDEN | ARCHIVE);
    assert_eq!(
        s.core.interposed_file_attributes(&s.pid, &outside),
        Some(HIDDEN | ARCHIVE)
    );
    set(&outside, NORMAL);
}
