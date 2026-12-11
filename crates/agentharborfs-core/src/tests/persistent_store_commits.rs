// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a persistent store commits, and when
//! (`specs/AgentHarborFS/AgentHarborFS-Persistence.md` § Transactions and
//! durability):
//!
//! * a link keeps its kind — file symbolic link, directory symbolic link,
//!   junction — across a reopen of the store;
//! * the changes of a commit that failed are not lost: the next commit
//!   writes them ("Not lost: the next commit retries them",
//!   `Persistence::commit_locked`);
//!
//! The real core over a real store directory. The one fault injected is a
//! store whose `blobs/` directory cannot be opened, which fails every
//! commit until it is repaired.

use super::*;
#[cfg(unix)]
use std::path::PathBuf;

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

/// A link node of every kind comes back from a reopened store as the kind
/// it was created as, with its target: a directory symbolic link and a
/// junction are not turned into file symbolic links (the WinFsp adapter
/// reports the kind as the reparse tag, `link_query_in_branch`).
///
/// Kills `persist.rs: replace link_kind_code -> u8 with 0`,
/// `persist.rs: delete match arm 1 in link_kind_from` and
/// `persist.rs: replace link_kind_from -> LinkKind with Default::default()`.
#[test]
fn every_link_kind_survives_reopening_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    let links = [
        ("/file-link", "target.txt", LinkKind::Symlink),
        ("/dir-link", "target-dir", LinkKind::DirectorySymlink),
        ("/junction", r"\??\C:\target-dir", LinkKind::Junction),
    ];
    {
        let core = open(&store);
        let pid = core.register_process(1000, 1000, 0, 0);
        for (path, target, kind) in links {
            core.create_link_in_branch(BranchId::DEFAULT, &pid, target, Path::new(path), kind)
                .unwrap_or_else(|e| panic!("create the link {path}: {e:?}"));
        }
    }
    let core = open(&store);
    let pid = core.register_process(1000, 1000, 0, 0);
    for (path, target, kind) in links {
        assert_eq!(
            core.link_query_in_branch(BranchId::DEFAULT, &pid, Path::new(path))
                .unwrap_or_else(|e| panic!("query the link {path}: {e:?}")),
            (target.to_string(), kind),
            "{path} after reopening the store"
        );
    }
}

/// Make every commit of the store at `store` fail: its `blobs/` directory,
/// which a commit opens to make new blob names durable, becomes a symbolic
/// link to itself (`ELOOP`). Returns where a `blobs/` directory that already
/// existed was parked, for [`repair_blobs`].
#[cfg(unix)]
fn break_blobs(store: &Path) -> Option<PathBuf> {
    let blobs = store.join("blobs");
    let parked = std::fs::symlink_metadata(&blobs).is_ok().then(|| {
        let parked = store.join("blobs.parked");
        std::fs::rename(&blobs, &parked).expect("park the blobs directory");
        parked
    });
    std::os::unix::fs::symlink("blobs", &blobs).expect("make blobs a link to itself");
    parked
}

/// Undo [`break_blobs`].
#[cfg(unix)]
fn repair_blobs(store: &Path, parked: Option<PathBuf>) {
    let blobs = store.join("blobs");
    std::fs::remove_file(&blobs).expect("remove the looping link");
    if let Some(parked) = parked {
        std::fs::rename(parked, &blobs).expect("restore the blobs directory");
    }
}

/// A commit that fails gives its changes back: the next commit writes them,
/// so a change made while the store could not commit is there after a
/// reopen. The store is broken before the change, so no commit can take
/// the change before one has failed.
///
/// Kills `persistence.rs: replace Persistence::restore with ()`.
#[cfg(unix)]
#[test]
fn the_changes_of_a_failed_commit_are_committed_by_the_next_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    {
        let core = open(&store);
        let pid = core.register_process(1000, 1000, 0, 0);
        let parked = break_blobs(&store);
        core.mkdir(&pid, Path::new("/made-while-broken"), 0o755).unwrap();
        assert!(
            core.commit().is_err(),
            "a commit that cannot open the blobs directory fails"
        );
        repair_blobs(&store, parked);
        core.commit().expect("the next commit succeeds");
    }
    let core = open(&store);
    let pid = core.register_process(1000, 1000, 0, 0);
    let attrs = core
        .getattr(&pid, Path::new("/made-while-broken"))
        .expect("the change of the failed commit was committed by the next one");
    assert!(attrs.is_dir);
}
