// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Removing an object only the branch has takes nothing from the lower
//! layer.
//!
//! A branch hides a lower-layer name only where it took the name from the
//! lower layer: a delete whites out the lower entry it hides, and "a
//! directory made where the branch took nothing is not opaque, and merges
//! with what the lower layer has or gains there"
//! (`specs/AgentHarborFS/AgentHarborFS.md` § "Copy-up Triggers & Whiteouts";
//! `FsCore::branch_object_left`, `FsCore::branch_made_object_at`). The lower
//! layer is the live host workspace, so what the host adds later under a
//! name the branch made and removed on its own shows in the branch, as it
//! does through overlayfs.
//!
//! Pinned on a plain overlay with a HostFs backstore — the core of the FUSE,
//! FSKit and WinFsp adapters. Only an interpose session records a removal
//! as a tombstone of its own (`FsCore::record_interpose_backstore_tombstone`).

use super::*;
use std::path::{Path, PathBuf};

/// A plain overlay over an empty lower layer, and a process in its default
/// branch.
struct Overlay {
    _temp: tempfile::TempDir,
    lower: PathBuf,
    core: FsCore,
    pid: PID,
}

impl Overlay {
    fn new() -> Self {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let lower = temp.path().join("lower");
        std::fs::create_dir_all(&lower).expect("lower layer");
        std::fs::create_dir_all(temp.path().join("backstore")).expect("backstore");
        let core = test_core_with_overlay(&temp);
        let pid = core.register_process(1000, 1000, 0, 0);
        Overlay {
            _temp: temp,
            lower,
            core,
            pid,
        }
    }

    /// The names a listing of `dir` in the branch shows, sorted.
    fn names(&self, dir: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .core
            .readdir_plus(&self.pid, Path::new(dir))
            .unwrap_or_else(|e| panic!("list {dir}: {e:?}"))
            .into_iter()
            .map(|(entry, _)| entry.name)
            .collect();
        names.sort();
        names
    }

    /// The content an open of `path` in the branch reads.
    fn read(&self, path: &str) -> Vec<u8> {
        let handle = self.core.open(&self.pid, Path::new(path), &ro()).expect("open");
        let mut buf = [0u8; 64];
        let n = self.core.read(&self.pid, handle, 0, &mut buf).expect("read");
        self.core.close(&self.pid, handle).expect("close");
        buf[..n].to_vec()
    }
}

/// The branch creates and deletes `late.txt`, which the lower layer does
/// not have; the host then writes a `late.txt` of its own, and the branch
/// shows it — by name, in the listing and by content.
///
/// Kills `vfs.rs: replace && with || in
/// FsCore::record_interpose_backstore_tombstone`: outside an interpose
/// session the delete recorded a whiteout of the name, which hid the host's
/// new file.
#[test]
fn a_file_the_host_adds_where_the_branch_deleted_its_own_shows() {
    let o = Overlay::new();
    let path = Path::new("/late.txt");
    let handle = o.core.create(&o.pid, path, &rw_create()).expect("create");
    o.core.write(&o.pid, handle, 0, b"BRANCH").expect("write");
    o.core.close(&o.pid, handle).expect("close");
    o.core.unlink(&o.pid, path).expect("delete the branch's own file");
    assert!(
        matches!(o.core.getattr(&o.pid, path), Err(FsError::NotFound)),
        "the deleted file is gone"
    );

    std::fs::write(o.lower.join("late.txt"), "HOST").expect("the host adds a file");

    let attrs = o.core.getattr(&o.pid, path).expect("the host's new file shows in the branch");
    assert_eq!(attrs.len, 4);
    assert_eq!(o.names("/"), ["late.txt"]);
    assert_eq!(o.read("/late.txt"), b"HOST");
}

/// The branch makes, removes and makes again the directory `made`, which
/// the lower layer does not have; the host then adds `made/host.txt`, and
/// the branch's directory lists it: it is not opaque, because the branch
/// took nothing from the lower layer at that name.
///
/// Kills `vfs.rs: replace && with || in
/// FsCore::record_interpose_backstore_tombstone`: the removal recorded a
/// whiteout of the name, so the directory made again over it was opaque and
/// hid the host's entry.
#[test]
fn a_directory_made_again_where_the_branch_removed_its_own_merges_with_the_host() {
    let o = Overlay::new();
    let dir = Path::new("/made");
    o.core.mkdir(&o.pid, dir, 0o755).expect("mkdir");
    o.core.rmdir(&o.pid, dir).expect("rmdir the branch's own directory");
    o.core.mkdir(&o.pid, dir, 0o755).expect("mkdir again");

    std::fs::create_dir_all(o.lower.join("made")).expect("the host adds the directory");
    std::fs::write(o.lower.join("made").join("host.txt"), "HOST").expect("and a file in it");

    assert_eq!(o.names("/made"), ["host.txt"]);
    assert_eq!(o.read("/made/host.txt"), b"HOST");
}
