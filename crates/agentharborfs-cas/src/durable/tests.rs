// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable snapshot store tests. Real directories on the real filesystem;
//! no mocks.

use super::*;
use crate::{Snapshot, SnapshotEntry, SnapshotEntryKind};

/// A temporary directory that can hold read-only snapshot trees: restores
/// write permission before removal so nothing is left behind.
struct Tmp(tempfile::TempDir);

impl Tmp {
    fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = make_writable(self.0.path());
    }
}

fn tempdir() -> Tmp {
    Tmp(tempfile::tempdir().unwrap())
}

fn write_tree(root: &Path) {
    fs::create_dir_all(root.join("src/nested")).unwrap();
    fs::write(root.join("README.md"), b"hello").unwrap();
    fs::write(root.join("src/lib.rs"), b"pub fn answer() -> u8 { 42 }").unwrap();
    // Larger than one chunk, not a multiple of it.
    let big: Vec<u8> = (0..(CHUNK_SIZE * 2 + 123)).map(|i| (i % 251) as u8).collect();
    fs::write(root.join("src/nested/big.bin"), &big).unwrap();
    fs::write(root.join("empty"), b"").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::os::unix::fs::symlink("src/lib.rs", root.join("link")).unwrap();
        fs::set_permissions(root.join("README.md"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(root.join("src/lib.rs"), fs::Permissions::from_mode(0o644)).unwrap();
    }
}

/// Build the in-memory [`Snapshot`] the identity is specified against,
/// from the same on-disk metadata.
fn reference_snapshot(root: &Path) -> Snapshot {
    let mut paths = Vec::new();
    collect_paths(root, Vec::new(), &mut paths).unwrap();
    let entries = paths.into_iter().map(|relative| {
        let full = root.join(path_from_bytes(&relative));
        let metadata = fs::symlink_metadata(&full).unwrap();
        let kind = if metadata.is_dir() {
            SnapshotEntryKind::Directory
        } else if metadata.file_type().is_symlink() {
            SnapshotEntryKind::File {
                data: path_bytes(&fs::read_link(&full).unwrap()),
            }
        } else {
            SnapshotEntryKind::File {
                data: fs::read(&full).unwrap(),
            }
        };
        let meta = EntryMetadata::of(&metadata);
        SnapshotEntry {
            path: relative,
            kind,
            mode: meta.mode,
            uid: meta.uid,
            gid: meta.gid,
            mtime_nanos: meta.mtime_nanos,
            xattrs: BTreeMap::new(),
        }
    });
    Snapshot::new(entries)
}

#[test]
fn tree_identity_matches_the_cross_machine_snapshot_identity() {
    let dir = tempdir();
    write_tree(dir.path());
    let (id, size) = tree_snapshot_id(dir.path()).unwrap();
    assert_eq!(id, reference_snapshot(dir.path()).id());
    assert_eq!(size, 5 + 28 + (CHUNK_SIZE * 2 + 123) as u64);

    // Any content change changes the identity.
    fs::write(dir.path().join("README.md"), b"hellO").unwrap();
    let (changed, _) = tree_snapshot_id(dir.path()).unwrap();
    assert_ne!(changed, id);
    assert_eq!(changed, reference_snapshot(dir.path()).id());
}

#[test]
fn a_chunk_sized_file_hashes_like_the_in_memory_blob_root() {
    let dir = tempdir();
    for len in [
        0,
        1,
        CHUNK_SIZE - 1,
        CHUNK_SIZE,
        CHUNK_SIZE + 1,
        3 * CHUNK_SIZE,
    ] {
        let data: Vec<u8> = (0..len).map(|i| (i % 7) as u8).collect();
        let path = dir.path().join(format!("f{len}"));
        fs::write(&path, &data).unwrap();
        let (root, total) = streaming_blob_root(&path).unwrap();
        assert_eq!(root, super::super::blob_merkle_root(&data), "len {len}");
        assert_eq!(total, len as u64);
    }
}

fn frozen(store: &DurableSnapshotStore) -> DurableSnapshot {
    let staging = store.staging_dir().unwrap();
    write_tree(staging.path());
    let mut labels = BTreeMap::new();
    labels.insert("kind".to_string(), "clean-build".to_string());
    store.freeze(staging, labels).unwrap()
}

fn store_entries(store: &DurableSnapshotStore) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(store.root())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn staging_entries(store: &DurableSnapshotStore) -> Vec<String> {
    fs::read_dir(store.root().join(STAGING_DIR))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn freezing_produces_a_content_addressed_snapshot_that_keeps_modes() {
    let dir = tempdir();
    let store = DurableSnapshotStore::open(dir.path().join("store")).unwrap();
    let snapshot = frozen(&store);

    assert_eq!(snapshot.path, store.root().join(snapshot.id.as_str()));
    assert_eq!(snapshot.record.id, snapshot.id.as_str());
    assert_eq!(
        snapshot.record.labels.get("kind").map(String::as_str),
        Some("clean-build")
    );
    assert_eq!(
        fs::read(snapshot.path.join("src/lib.rs")).unwrap(),
        b"pub fn answer() -> u8 { 42 }"
    );
    assert!(
        staging_entries(&store).is_empty(),
        "{:?}",
        staging_entries(&store)
    );

    // Modes are kept: branches of the snapshot inherit them.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&snapshot.path.join("README.md")), 0o755);
        assert_eq!(mode(&snapshot.path.join("src/lib.rs")), 0o644);
    }
    assert!(store.verify(snapshot.id.as_str()).unwrap());

    // Identical content (and metadata: the identity covers modification
    // times) freezes to the same snapshot and leaves no staging.
    let pinned = |store: &DurableSnapshotStore| {
        let staging = store.staging_dir().unwrap();
        fs::create_dir_all(staging.path().join("src")).unwrap();
        fs::write(staging.path().join("src/lib.rs"), b"same").unwrap();
        pin_times(staging.path());
        store.freeze(staging, BTreeMap::new()).unwrap()
    };
    let first = pinned(&store);
    let again = pinned(&store);
    assert_eq!(again.id, first.id);
    assert_ne!(first.id, snapshot.id);
    assert!(
        staging_entries(&store).is_empty(),
        "{:?}",
        staging_entries(&store)
    );
    assert_eq!(store.list().unwrap().len(), 2);
}

/// Give every file and directory under `root` the same fixed modification
/// time, deepest first so a parent's time is not disturbed afterwards.
fn pin_times(root: &Path) {
    let fixed = UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    let mut paths = Vec::new();
    collect_paths(root, Vec::new(), &mut paths).unwrap();
    paths.sort_by_key(|p| std::cmp::Reverse(p.len()));
    for relative in paths {
        let file = File::open(root.join(path_from_bytes(&relative))).unwrap();
        file.set_modified(fixed).unwrap();
    }
}

#[test]
fn a_snapshot_survives_reopening_the_store() {
    let dir = tempdir();
    let id = {
        let store = DurableSnapshotStore::open(dir.path().join("store")).unwrap();
        frozen(&store).id
    };
    // A different store value over the same directory: what a restarted
    // process sees.
    let reopened = DurableSnapshotStore::open(dir.path().join("store")).unwrap();
    let snapshot = reopened.get(id.as_str()).unwrap().expect("present after reopen");
    assert_eq!(snapshot.id, id);
    assert!(reopened.verify(id.as_str()).unwrap());
    assert_eq!(
        reopened.list().unwrap().into_iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![id]
    );
}

#[test]
fn a_held_lease_blocks_deletion_and_deletion_leaves_nothing() {
    let dir = tempdir();
    let store = DurableSnapshotStore::open(dir.path().join("store")).unwrap();
    let snapshot = frozen(&store);
    let id = snapshot.id.as_str().to_string();

    let lease = store.acquire(&id).unwrap();
    assert_eq!(store.delete(&id).unwrap(), DeleteOutcome::InUse);
    assert!(store.verify(&id).unwrap(), "an in-use snapshot was touched");

    drop(lease);
    assert_eq!(store.delete(&id).unwrap(), DeleteOutcome::Deleted);
    assert_eq!(store_entries(&store), vec![STAGING_DIR.to_string()]);
    assert!(store.get(&id).unwrap().is_none());
    assert!(store.acquire(&id).is_err());
    assert_eq!(store.delete(&id).unwrap(), DeleteOutcome::Absent);
}

#[test]
fn a_record_naming_another_snapshot_is_absent() {
    let dir = tempdir();
    let store = DurableSnapshotStore::open(dir.path().join("store")).unwrap();
    let snapshot = frozen(&store);
    let id = snapshot.id.as_str().to_string();

    let record = store.record_path(&id);
    let mut wrong = snapshot.record.clone();
    wrong.id = "ah1s:b3:someoneelse".to_string();
    fs::write(&record, serde_json::to_vec(&wrong).unwrap()).unwrap();
    assert!(store.get(&id).unwrap().is_none());
}

#[test]
fn tampering_is_detected_by_verify() {
    let dir = tempdir();
    let store = DurableSnapshotStore::open(dir.path().join("store")).unwrap();
    let snapshot = frozen(&store);
    make_writable(&snapshot.path).unwrap();
    fs::write(snapshot.path.join("README.md"), b"tampered").unwrap();
    assert!(!store.verify(snapshot.id.as_str()).unwrap());
}

#[test]
fn dropped_staging_is_removed_and_stale_staging_is_swept() {
    let dir = tempdir();
    let store = DurableSnapshotStore::open(dir.path().join("store")).unwrap();

    let staging = store.staging_dir().unwrap();
    write_tree(staging.path());
    drop(staging);
    assert!(
        staging_entries(&store).is_empty(),
        "{:?}",
        staging_entries(&store)
    );

    // A staging directory whose process died: the lock file exists but is
    // not held.
    let stale = store.root().join(STAGING_DIR).join("4242-dead");
    fs::create_dir_all(stale.join("sub")).unwrap();
    fs::write(stale.join("sub/file"), b"x").unwrap();
    #[cfg(unix)]
    {
        // A read-only directory (as Go's module cache leaves them) must not
        // stop the sweep.
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(stale.join("sub"), fs::Permissions::from_mode(0o555)).unwrap();
    }
    fs::write(
        store.root().join(STAGING_DIR).join(format!("4242-dead{STAGING_LOCK_SUFFIX}")),
        b"",
    )
    .unwrap();

    // A live one must survive the sweep.
    let live = store.staging_dir().unwrap();
    assert_eq!(store.sweep_staging().unwrap(), 1);
    assert!(!stale.exists());
    assert!(live.path().is_dir());
    drop(live);
    assert!(
        staging_entries(&store).is_empty(),
        "{:?}",
        staging_entries(&store)
    );
}

#[test]
fn freeze_rejects_a_foreign_staging_directory() {
    let dir = tempdir();
    let a = DurableSnapshotStore::open(dir.path().join("a")).unwrap();
    let b = DurableSnapshotStore::open(dir.path().join("b")).unwrap();
    let staging = a.staging_dir().unwrap();
    write_tree(staging.path());
    let err = b.freeze(staging, BTreeMap::new()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(b.list().unwrap().is_empty());
    assert!(
        staging_entries(&a).is_empty(),
        "the rejected staging was not dropped"
    );
}
