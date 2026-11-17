// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The record of resolution snapshots a preparer has resolved.
//!
//! `resolve` fetches; `plan` is pure. A pure preview of an execution profile
//! (`specs/Execution-Profiles.md` § "API and WebUI") needs a dependency
//! closure without fetching, so it plans from the latest snapshot the preparer
//! already resolved for the workspace source, and reports the snapshot's
//! source commit with the closure. The preparer records every snapshot it
//! resolves here ([`crate::ProjectMaterializerPreparer::resolve`]).
//!
//! Layout under the preparer's state directory:
//!
//! - `snapshots/<hex>.json` — a snapshot, named by its content address;
//! - `snapshots/by-source/<hex>` — the content address of the latest snapshot
//!   for one `(materializer, repository, revision)`, named by the SHA-256 of
//!   the canonical JSON of that triple;
//! - `snapshots/by-commit/<hex>` — the same for one `(materializer, commit)`:
//!   the commit the workspace source resolved to.
//!
//! Both are written to a temporary file and renamed into place, so a reader
//! sees a whole file or none. A snapshot is verified against its content
//! address when it is read: a changed file is refused, never planned from.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::canonical::{canonical_json, sha256_address, snapshot_id_matches};
use crate::error::{ProjectMaterializerError as Error, Result};
use crate::protocol::ResolutionSnapshot;

/// The snapshot record of one preparer state directory.
#[derive(Clone, Debug)]
pub struct SnapshotStore {
    root: PathBuf,
}

/// The hex part of a `sha256:<hex>` address.
fn hex_of(address: &str) -> Option<&str> {
    address
        .strip_prefix("sha256:")
        .filter(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl SnapshotStore {
    /// The record under `state_dir`.
    pub fn new(state_dir: &Path) -> Self {
        Self {
            root: state_dir.join("snapshots"),
        }
    }

    fn commit_index_path(&self, materializer: &str, commit: &str) -> PathBuf {
        let key = canonical_json(&json!({ "materializer": materializer, "commit": commit }));
        let address = sha256_address(key.as_bytes());
        let hex = hex_of(&address).unwrap_or_default().to_string();
        self.root.join("by-commit").join(hex)
    }

    fn index_path(&self, materializer: &str, repository: &str, revision: &str) -> PathBuf {
        let key = canonical_json(&json!({
            "materializer": materializer,
            "repository": repository,
            "revision": revision,
        }));
        let address = sha256_address(key.as_bytes());
        let hex = hex_of(&address).unwrap_or_default().to_string();
        self.root.join("by-source").join(hex)
    }

    fn write_atomically(path: &Path, contents: &[u8]) -> Result<()> {
        let parent =
            path.parent().ok_or_else(|| Error::io("has no parent directory", path, "-"))?;
        std::fs::create_dir_all(parent).map_err(|e| Error::io("cannot create", parent, e))?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)
            .map_err(|e| Error::io("cannot create a temporary file in", parent, e))?;
        std::io::Write::write_all(&mut temporary, contents)
            .map_err(|e| Error::io("cannot write", temporary.path(), e))?;
        temporary
            .persist(path)
            .map_err(|e| Error::io("cannot rename into place", path, e.error))?;
        Ok(())
    }

    /// Record `snapshot`, resolved by the registered materializer
    /// `materializer_id`, as the latest for its source.
    pub fn record(&self, materializer_id: &str, snapshot: &ResolutionSnapshot) -> Result<()> {
        let hex = hex_of(&snapshot.id).ok_or_else(|| Error::SnapshotAddressMismatch {
            claimed: snapshot.id.clone(),
            computed: "a sha256 address".to_string(),
        })?;
        let body = serde_json::to_vec_pretty(snapshot)
            .map_err(|e| Error::io("cannot serialize the snapshot for", &self.root, e))?;
        Self::write_atomically(&self.root.join(format!("{hex}.json")), &body)?;
        Self::write_atomically(
            &self.index_path(
                materializer_id,
                &snapshot.source.repository,
                &snapshot.source.revision,
            ),
            snapshot.id.as_bytes(),
        )?;
        Self::write_atomically(
            &self.commit_index_path(materializer_id, &snapshot.source.commit),
            snapshot.id.as_bytes(),
        )
    }

    /// The latest snapshot the registered materializer `materializer` resolved for `repository` at
    /// `revision`, if any. Reads only.
    pub fn latest(
        &self,
        materializer: &str,
        repository: &str,
        revision: &str,
    ) -> Result<Option<ResolutionSnapshot>> {
        self.read_index(&self.index_path(materializer, repository, revision))
    }

    /// The latest snapshot the registered materializer `materializer`
    /// resolved whose workspace source resolved to `commit`, whichever
    /// repository spelling resolved it: what a server, which knows an enrolled
    /// workspace by its accepted commit rather than by a path, plans from.
    /// Reads only.
    pub fn latest_for_commit(
        &self,
        materializer: &str,
        commit: &str,
    ) -> Result<Option<ResolutionSnapshot>> {
        self.read_index(&self.commit_index_path(materializer, commit))
    }

    /// The recorded snapshot whose content address is `id`, if it is
    /// recorded: what a server preparing an admitted contract materializes
    /// (the contract names the snapshot it was planned from). A record whose
    /// content does not match `id` is refused. Reads only.
    pub fn get(&self, id: &str) -> Result<Option<ResolutionSnapshot>> {
        let Some(hex) = hex_of(id) else {
            return Err(Error::SnapshotAddressMismatch {
                claimed: id.to_string(),
                computed: "a sha256 address".to_string(),
            });
        };
        let path = self.root.join(format!("{hex}.json"));
        match std::fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Error::io("cannot read", &path, error)),
        }
        self.read_snapshot(&path, id).map(Some)
    }

    fn read_index(&self, index: &Path) -> Result<Option<ResolutionSnapshot>> {
        let id = match std::fs::read_to_string(index) {
            Ok(id) => id,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Error::io("cannot read", index, error)),
        };
        let Some(hex) = hex_of(id.trim()) else {
            return Err(Error::io("does not hold a snapshot address", index, "-"));
        };
        let path = self.root.join(format!("{hex}.json"));
        self.read_snapshot(&path, id.trim()).map(Some)
    }

    /// The snapshot at `path`, which must be the one addressed by `id`.
    fn read_snapshot(&self, path: &Path, id: &str) -> Result<ResolutionSnapshot> {
        let text = std::fs::read_to_string(path).map_err(|e| Error::io("cannot read", path, e))?;
        let snapshot: ResolutionSnapshot = serde_json::from_str(&text)
            .map_err(|e| Error::io("does not hold a resolution snapshot", path, e))?;
        if snapshot.id != id || !snapshot_id_matches(&snapshot) {
            return Err(Error::SnapshotAddressMismatch {
                claimed: snapshot.id.clone(),
                computed: format!("the content of {}", path.display()),
            });
        }
        Ok(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canonical::snapshot_id;
    use crate::protocol::ResolvedSource;

    fn snapshot(commit: &str) -> ResolutionSnapshot {
        let source = ResolvedSource {
            repository: "/repo".to_string(),
            revision: "HEAD".to_string(),
            commit: commit.to_string(),
        };
        let data = json!({ "pins": { "a": commit } });
        ResolutionSnapshot {
            id: snapshot_id("plain-git", &source, &data),
            materializer: "plain-git".to_string(),
            source,
            data,
        }
    }

    #[test]
    fn records_the_latest_snapshot_per_source_and_refuses_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(dir.path());
        assert_eq!(store.latest("plain-git", "/repo", "HEAD").unwrap(), None);
        let first = snapshot("1111");
        store.record("plain-git", &first).unwrap();
        assert_eq!(
            store.latest("plain-git", "/repo", "HEAD").unwrap(),
            Some(first.clone())
        );
        let second = snapshot("2222");
        store.record("plain-git", &second).unwrap();
        assert_eq!(
            store.latest("plain-git", "/repo", "HEAD").unwrap(),
            Some(second.clone())
        );
        assert_eq!(store.latest("other", "/repo", "HEAD").unwrap(), None);
        assert_eq!(
            store.latest_for_commit("plain-git", "2222").unwrap(),
            Some(second.clone())
        );
        assert_eq!(
            store.latest_for_commit("plain-git", "1111").unwrap(),
            Some(first.clone())
        );
        assert_eq!(store.latest_for_commit("plain-git", "3333").unwrap(), None);
        // By content address: both recorded snapshots stay readable after a
        // later one became the latest; an unrecorded address is `None`.
        assert_eq!(store.get(&first.id).unwrap(), Some(first.clone()));
        assert_eq!(store.get(&second.id).unwrap(), Some(second.clone()));
        assert_eq!(
            store.get(&format!("sha256:{}", "0".repeat(64))).unwrap(),
            None
        );
        assert!(matches!(
            store.get("not-an-address"),
            Err(Error::SnapshotAddressMismatch { .. })
        ));

        // A changed file is refused rather than planned from.
        let path = dir
            .path()
            .join("snapshots")
            .join(format!("{}.json", hex_of(&second.id).unwrap()));
        let mut tampered = second.clone();
        tampered.data = json!({ "pins": { "a": "evil" } });
        std::fs::write(&path, serde_json::to_vec(&tampered).unwrap()).unwrap();
        assert!(matches!(
            store.latest("plain-git", "/repo", "HEAD"),
            Err(Error::SnapshotAddressMismatch { .. })
        ));
        assert!(matches!(
            store.get(&second.id),
            Err(Error::SnapshotAddressMismatch { .. })
        ));
    }
}
