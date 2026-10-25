// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Leadership-Migration **M2** — content-addressed working-tree
//! materialization on the target executor, then session continuation.
//!
//! M1 ([`crate::switch_os`]) provisioned the target-OS executor, retired the
//! source, and left [`crate::switch_os::SwitchOsOutcome::target_executor`] as
//! the handle to continue on. **M2 continues from that seam**: it captures the
//! leader's fenced filesystem state as a content-addressed snapshot, reconstructs
//! the version-controlled working tree on the target, and resumes the session
//! there. Per `specs/Session-Leadership-Migration.md`, every step **reuses
//! an existing primitive** — no new digest, no second sync mechanism:
//!
//! 1. **Capture/publish the fenced snapshot** — the leader's VCS-tracked state is
//!    encoded as an [`agentharborfs_cas::Snapshot`] whose identity is the EXISTING
//!    BLAKE3 canonical Merkle [`agentharborfs_cas::SnapshotId`] (`ah1s:b3:<root>`). This
//!    is the same content-addressed identity used for cross-machine snapshot
//!    sharing; `switch-os` derives it, it does not invent one.
//! 2. **Materialize the working tree (content-addressed import)** —
//!    [`WorkingTreeMaterializer::materialize`] clean-clones the base commit, then
//!    for every VCS-tracked file it checks [`agentharborfs_cas::BlobStore::has_blob`]:
//!    content already present is a **local hit** and is NOT re-fetched; only
//!    missing content is fetched across the mocked transport and **verified
//!    against its BLAKE3 hash** before use. This is the literal presence-skip the
//!    AgentHarborFS import service (`agentharborfs_snapshots::fetch_verified_blob`) already
//!    implements, applied to the migration.
//! 3. **Delta layers via `ah-workspace-delta`** — the committed / staged /
//!    unstaged / untracked layers are carried by
//!    [`ah_workspace_delta::apply_delta`] (the same code path behind
//!    `POST /api/v1/delta/apply`). VCS-tracked state only; there is no parallel
//!    file-copy mechanism.
//! 4. **Continue the session** — the resumed leader is materialized through the
//!    Session resume path ([`crate::resume_machinery::ProductionResumeMachinery`]),
//!    so the new agent process is adopted under the SAME session id and history is
//!    continuous across the OS boundary.
//!
//! # The one mocked boundary
//!
//! Everything above runs for real against a real [`agentharborfs_cas::DiskBlobStore`]
//! and the real `ah-workspace-delta` apply logic in-process. The single seam that
//! varies between production and test is the **cross-host blob transport** — how a
//! blob the target is missing is fetched from the host that holds the fenced
//! snapshot. That is the [`BlobTransport`] trait: production wires it to the
//! AgentHarborFS blob-fetch HTTP surface (`/api/v1/agentharborfs/blobs/b3/{hash}`); tests
//! supply an in-memory transport backed by the source CAS. The clean-clone, the
//! `has_blob` presence-skip, the hash verification, and the delta apply are
//! identical on both paths, so the tests exercise the production materialization
//! logic (real VM/cloud is not required).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agentharborfs_cas::{BlobOrigin, BlobStore, Snapshot, SnapshotEntry, SnapshotId};
use ah_repo::VcsRepo;
use ah_workspace_delta::{DeltaApplicationResult, WorkspaceDelta, apply_delta};

/// A single VCS-tracked file captured at the migration fence.
///
/// The materializer reconstructs exactly these paths on the target; files outside
/// version control are never captured here, which is what makes the migration
/// carry VCS-tracked state ONLY.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FencedFile {
    /// Repo-relative path of the tracked file (POSIX separators).
    pub path: String,
    /// File content at the fence.
    pub content: Vec<u8>,
    /// Whether the executable bit is set (preserved across the OS boundary).
    pub executable: bool,
}

impl FencedFile {
    /// Build a fenced file from a path and content (non-executable).
    pub fn new(path: impl Into<String>, content: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            content: content.into(),
            executable: false,
        }
    }

    /// The BLAKE3 content hash used as the content-addressed blob key. This is the
    /// SAME hex BLAKE3 the CAS uses for blob identity — no new digest.
    pub fn blob_hash(&self) -> String {
        blake3::hash(&self.content).to_hex().to_string()
    }

    fn snapshot_entry(&self) -> SnapshotEntry {
        let mut entry = SnapshotEntry::file(self.path.clone().into_bytes(), &self.content);
        if self.executable {
            entry.mode = 0o100755;
        }
        entry
    }
}

/// The leader's fenced filesystem state, captured as a content-addressed snapshot.
///
/// Deliverable 1: the identity is the EXISTING BLAKE3 canonical Merkle
/// [`SnapshotId`] over the VCS-tracked entries — the migration does not introduce
/// a new digest. Any host can recognize whether it already holds this snapshot by
/// comparing the identity, and any blob it fetches is verified against its hash.
#[derive(Debug, Clone)]
pub struct FencedSnapshot {
    /// The base commit the working tree is materialized on top of.
    pub base_commit: String,
    /// The VCS-tracked files present at the fence.
    pub files: Vec<FencedFile>,
    /// The layered VCS delta (committed/staged/unstaged/untracked) relative to the
    /// base commit, carried via `ah-workspace-delta`.
    pub delta: WorkspaceDelta,
}

impl FencedSnapshot {
    /// Encode the fenced VCS-tracked state as an [`agentharborfs_cas::Snapshot`] and
    /// return its stable content-addressed identity. Two fences with identical
    /// tracked content produce the identical [`SnapshotId`] by construction.
    pub fn snapshot(&self) -> Snapshot {
        let mut entries: Vec<SnapshotEntry> =
            self.files.iter().map(FencedFile::snapshot_entry).collect();
        // Include the directory entries so the canonical Merkle root reflects the
        // full tree shape, matching how the CAS snapshot store canonicalizes.
        let mut dirs: std::collections::BTreeSet<Vec<u8>> = std::collections::BTreeSet::new();
        for file in &self.files {
            let mut prefix = PathBuf::new();
            let components: Vec<&str> = file.path.split('/').collect();
            for dir in &components[..components.len().saturating_sub(1)] {
                prefix.push(dir);
                dirs.insert(prefix.to_string_lossy().replace('\\', "/").into_bytes());
            }
        }
        for dir in dirs {
            entries.push(SnapshotEntry::dir(dir));
        }
        Snapshot::new(entries)
    }

    /// The EXISTING content-addressed [`SnapshotId`] (`ah1s:b3:<root>`) that
    /// identifies this fence. Deliverable 1.
    pub fn snapshot_id(&self) -> SnapshotId {
        self.snapshot().id()
    }
}

/// The cross-host blob transport — the **only** mocked seam (see module docs).
///
/// Production wires this to the AgentHarborFS blob-fetch HTTP surface on the host that
/// holds the fenced snapshot; tests supply an in-memory transport backed by the
/// source CAS. The materializer only ever calls this for content the target does
/// NOT already hold (a `has_blob` miss), and always verifies what it returns.
pub trait BlobTransport: Send + Sync {
    /// Fetch the raw bytes of the blob identified by `hash` from the host that
    /// holds the fenced snapshot. The materializer verifies the returned bytes
    /// against `hash` before use.
    fn fetch_blob(&self, hash: &str) -> Result<Vec<u8>, String>;
}

/// Errors from materializing the working tree on the target.
#[derive(Debug, thiserror::Error)]
pub enum MaterializeError {
    /// Preparing the clean-cloned base checkout failed.
    #[error("failed to prepare clean base clone: {0}")]
    CleanClone(String),
    /// The content-addressed store rejected an operation.
    #[error("content-addressed store error: {0}")]
    Cas(String),
    /// Fetching a missing blob across the transport failed.
    #[error("failed to fetch blob {hash}: {reason}")]
    Fetch { hash: String, reason: String },
    /// A fetched blob failed BLAKE3 verification against its content-addressed id.
    #[error("blob {expected} failed verification: computed {actual}")]
    HashMismatch { expected: String, actual: String },
    /// Writing a materialized file to the target working tree failed.
    #[error("failed to write '{path}': {reason}")]
    Write { path: String, reason: String },
    /// Applying the VCS workspace-delta layers failed.
    #[error("failed to apply workspace delta: {0}")]
    Delta(String),
}

/// Evidence of a completed content-addressed materialization, so callers and
/// tests can assert the presence-skip actually happened.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaterializeEvidence {
    /// The content-addressed identity that was materialized.
    pub snapshot_id: String,
    /// VCS-tracked file blobs that were already present locally (`has_blob` hit)
    /// and therefore NOT re-fetched.
    pub local_hit_blobs: usize,
    /// Blobs fetched across the transport because they were missing locally.
    pub fetched_blobs: usize,
    /// Blobs whose fetched bytes were verified against their BLAKE3 hash.
    pub verified_blobs: usize,
    /// The tracked files materialized into the target working tree.
    pub files_materialized: usize,
    /// The result of applying the VCS workspace-delta layers.
    pub delta_layers_applied: usize,
    /// Untracked files written by the delta apply.
    pub delta_untracked_written: usize,
}

/// Materializes a fenced snapshot's VCS-tracked working tree on the target,
/// reusing the content-addressed import (clean-clone + `has_blob` presence-skip +
/// verified fetch) and the `ah-workspace-delta` apply path.
pub struct WorkingTreeMaterializer {
    /// The target host's content-addressed store. `has_blob` against this store is
    /// the local-presence check that skips already-present content.
    cas: Arc<dyn BlobStore>,
    /// The cross-host blob transport (the one mocked boundary).
    transport: Arc<dyn BlobTransport>,
}

impl WorkingTreeMaterializer {
    /// Build a materializer over the target's CAS and the cross-host transport.
    pub fn new(cas: Arc<dyn BlobStore>, transport: Arc<dyn BlobTransport>) -> Self {
        Self { cas, transport }
    }

    /// Materialize the fenced snapshot's VCS-tracked working tree at `target_root`.
    ///
    /// Deliverable 2/3. The base commit is clean-cloned (via `clean_clone`, the
    /// caller-supplied reuse of `ah-starting-point`'s `create_clean_clone` seam),
    /// each tracked file's content is resolved content-addressed (local hit vs
    /// verified fetch), the files are written, and the VCS workspace-delta layers
    /// are applied through `ah_workspace_delta::apply_delta`.
    pub fn materialize<F>(
        &self,
        fence: &FencedSnapshot,
        target_root: &Path,
        clean_clone: F,
    ) -> Result<MaterializeEvidence, MaterializeError>
    where
        F: FnOnce(&str, &Path) -> Result<(), String>,
    {
        let mut evidence = MaterializeEvidence {
            snapshot_id: fence.snapshot_id().to_string(),
            ..MaterializeEvidence::default()
        };

        // (a) Clean-clone the base commit — a pristine, VCS-tracked-only checkout.
        //     This reuses the existing clean-clone materialization seam; non-VCS
        //     files never enter the target because the checkout is pristine and
        //     only fenced (tracked) content is written on top.
        clean_clone(&fence.base_commit, target_root).map_err(MaterializeError::CleanClone)?;

        // (b) Materialize each VCS-tracked file content-addressed: local hit skips
        //     the fetch; a miss fetches across the transport and verifies the hash.
        for file in &fence.files {
            let hash = file.blob_hash();
            let bytes = self.resolve_blob(&hash, file, &mut evidence)?;
            write_tracked_file(target_root, file, &bytes)?;
            evidence.files_materialized += 1;
        }

        // (c) Apply the VCS workspace-delta layers via ah-workspace-delta — the
        //     SAME apply path behind POST /api/v1/delta/apply. No second sync path.
        let result = self.apply_workspace_delta(target_root, &fence.delta)?;
        evidence.delta_layers_applied = result.layers.len();
        evidence.delta_untracked_written = result.untracked_files_written;

        Ok(evidence)
    }

    /// Resolve a tracked file's content by hash: a `has_blob` local hit reads from
    /// the CAS (no transfer); a miss fetches across the transport, verifies the
    /// BLAKE3 hash, and stores the verified blob before returning it.
    fn resolve_blob(
        &self,
        hash: &str,
        file: &FencedFile,
        evidence: &mut MaterializeEvidence,
    ) -> Result<Vec<u8>, MaterializeError> {
        // Presence-skip: content already present is a local hit and is NOT fetched.
        if self.cas.has_blob(hash).map_err(|e| MaterializeError::Cas(e.to_string()))? {
            evidence.local_hit_blobs += 1;
            return self.cas.read_blob(hash).map_err(|e| MaterializeError::Cas(e.to_string()));
        }

        // Miss: fetch across the (mocked) transport and verify against the hash.
        let bytes = self.transport.fetch_blob(hash).map_err(|reason| MaterializeError::Fetch {
            hash: hash.to_string(),
            reason,
        })?;
        let actual = blake3::hash(&bytes).to_hex().to_string();
        if actual != hash {
            return Err(MaterializeError::HashMismatch {
                expected: hash.to_string(),
                actual,
            });
        }
        evidence.fetched_blobs += 1;
        evidence.verified_blobs += 1;

        // Store the verified blob so a later reference is a local hit and the
        // target genuinely holds the content-addressed snapshot afterwards.
        self.cas
            .write_blob(
                &bytes,
                BlobOrigin::Imported {
                    imported_at: std::time::SystemTime::now(),
                },
            )
            .map_err(|e| MaterializeError::Cas(e.to_string()))?;
        let _ = file; // path is used by the writer, not the CAS key.
        Ok(bytes)
    }

    /// Apply the VCS workspace-delta layers at `target_root` via
    /// [`ah_workspace_delta::apply_delta`] — the single delta path shared with
    /// `POST /api/v1/delta/apply`.
    fn apply_workspace_delta(
        &self,
        target_root: &Path,
        delta: &WorkspaceDelta,
    ) -> Result<DeltaApplicationResult, MaterializeError> {
        // A no-op delta (base commit already equals the fenced working state) has
        // no layers to apply; the clean-cloned base is already the full tree, so
        // there is nothing to do and we don't require an initialized repo here.
        if delta_is_empty(delta) {
            return Ok(DeltaApplicationResult {
                success: true,
                layers: Vec::new(),
                untracked_files_written: 0,
                binary_files_written: 0,
            });
        }
        let repo = VcsRepo::new(target_root)
            .map_err(|e| MaterializeError::Delta(format!("open target repo: {e}")))?;
        apply_delta(&repo, delta).map_err(|e| MaterializeError::Delta(e.to_string()))
    }
}

/// Whether a workspace delta carries no layers to apply (no committed / staged /
/// unstaged patch, and no untracked or binary files). Such a delta means the
/// clean-cloned base already equals the fenced working state.
fn delta_is_empty(delta: &WorkspaceDelta) -> bool {
    delta.committed_patch.is_none()
        && delta.staged_patch.is_none()
        && delta.unstaged_patch.is_none()
        && delta.untracked_files.is_empty()
        && delta.binary_files.is_empty()
}

/// Reject a fenced file path that could escape the target working tree.
///
/// The canonical lexical rule, applied at BOTH ends: the REST handler calls it
/// while decoding the request so a hostile fence is a pre-confirmation `400`,
/// and [`write_tracked_file`] calls it again immediately before the write, so
/// the containment does not depend on which caller reached the materializer
/// ([`WorkingTreeMaterializer::materialize`] is a public seam a deployment may
/// drive from elsewhere).
///
/// A fenced path is only ever a repo-relative path inside a version-controlled
/// tree, so anything that is absolute, carries a Windows drive prefix, or steps
/// through `..` is refused. Separators are checked in both spellings because the
/// fence crosses an OS boundary: a `C:\...` or `..\...` path must be refused on
/// Unix too, where `Path::components` would see it as one opaque file name.
pub fn validate_fence_path(path: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("switch-os fence carries a file with an empty path".to_string());
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return Err(format!(
            "switch-os fence path '{path}' must be repo-relative"
        ));
    }
    // A Windows drive prefix (`C:\...`) is absolute on the target even though it
    // does not start with a separator.
    if path.as_bytes().get(1) == Some(&b':') {
        return Err(format!(
            "switch-os fence path '{path}' must be repo-relative"
        ));
    }
    for component in path.split(['/', '\\']) {
        if component == ".." {
            return Err(format!(
                "switch-os fence path '{path}' must not traverse outside the workspace"
            ));
        }
    }
    Ok(())
}

/// Resolve where a fenced file may be written, refusing every way the write
/// could land outside `target_root`.
///
/// The lexical rule above is necessary but not sufficient: the clean clone is a
/// checkout of a base commit, and a version-controlled tree may legitimately
/// contain symlinks. A fence file named `link/owned.txt`, where `link` is a
/// checked-out symlink to somewhere else on the host, contains no `..` and is
/// perfectly repo-relative, yet `create_dir_all` + `write` would follow the link
/// and write outside the workspace with the server's privileges. So each parent
/// component is walked under the canonicalized root and refused if it is a
/// symlink or a non-directory, missing directories are created one level at a
/// time rather than through an unresolved path, and the file itself is refused
/// if it already exists as a symlink.
///
/// This is the same discipline `ah_workspace_delta::apply` applies to the delta
/// layers written onto the same tree moments later; the fenced files were the
/// one writer on this path that did not have it.
fn tracked_file_target(target_root: &Path, path: &str) -> Result<PathBuf, MaterializeError> {
    let reject = |reason: String| MaterializeError::Write {
        path: path.to_string(),
        reason,
    };
    validate_fence_path(path).map_err(reject)?;

    let root = target_root.canonicalize().map_err(|e| MaterializeError::Write {
        path: path.to_string(),
        reason: format!("resolving the workspace root: {e}"),
    })?;
    let segments: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let Some((file_name, parents)) = segments.split_last() else {
        return Err(reject("path names no file".to_string()));
    };

    let mut current = root;
    for segment in parents {
        current.push(segment);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(reject(format!(
                    "parent component '{segment}' is a symlink, which would write outside the \
                     workspace"
                )));
            }
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(reject(format!(
                    "parent component '{segment}' exists and is not a directory"
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&current)
                    .map_err(|e| reject(format!("creating parent directory '{segment}': {e}")))?;
            }
            Err(error) => {
                return Err(reject(format!(
                    "inspecting parent component '{segment}': {error}"
                )));
            }
        }
    }

    current.push(file_name);
    if std::fs::symlink_metadata(&current)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(reject(
            "target is a symlink, which would write outside the workspace".to_string(),
        ));
    }
    Ok(current)
}

/// Write a materialized tracked file into the target working tree, creating parent
/// directories and preserving the executable bit.
///
/// The destination is resolved by [`tracked_file_target`], which refuses any path
/// that could leave the workspace.
fn write_tracked_file(
    target_root: &Path,
    file: &FencedFile,
    bytes: &[u8],
) -> Result<(), MaterializeError> {
    let path = tracked_file_target(target_root, &file.path)?;
    std::fs::write(&path, bytes).map_err(|e| MaterializeError::Write {
        path: file.path.clone(),
        reason: e.to_string(),
    })?;
    #[cfg(unix)]
    if file.executable {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&path)
            .map_err(|e| MaterializeError::Write {
                path: file.path.clone(),
                reason: e.to_string(),
            })?
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).map_err(|e| MaterializeError::Write {
            path: file.path.clone(),
            reason: e.to_string(),
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentharborfs_cas::DiskBlobStore;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// In-memory blob transport backed by a source CAS map — the mocked cross-host
    /// boundary. Records every fetch so tests can assert what was (and was not)
    /// transferred.
    struct InMemoryTransport {
        blobs: HashMap<String, Vec<u8>>,
        fetched: Mutex<Vec<String>>,
    }

    impl InMemoryTransport {
        fn new(blobs: HashMap<String, Vec<u8>>) -> Self {
            Self {
                blobs,
                fetched: Mutex::new(Vec::new()),
            }
        }
    }

    impl BlobTransport for InMemoryTransport {
        fn fetch_blob(&self, hash: &str) -> Result<Vec<u8>, String> {
            self.fetched.lock().unwrap().push(hash.to_string());
            self.blobs.get(hash).cloned().ok_or_else(|| format!("no such blob {hash}"))
        }
    }

    fn empty_delta(base: &str) -> WorkspaceDelta {
        WorkspaceDelta {
            ancestor_commit: base.to_string(),
            head_commit: base.to_string(),
            committed_patch: None,
            staged_patch: None,
            unstaged_patch: None,
            untracked_files: Vec::new(),
            binary_files: Vec::new(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn fenced_snapshot_id_is_deterministic_blake3_identity() {
        let a = FencedSnapshot {
            base_commit: "abc".into(),
            files: vec![
                FencedFile::new("src/lib.rs", b"fn a() {}".to_vec()),
                FencedFile::new("README.md", b"hi".to_vec()),
            ],
            delta: empty_delta("abc"),
        };
        // Same content in a different order yields the same content-addressed id.
        let b = FencedSnapshot {
            base_commit: "abc".into(),
            files: vec![
                FencedFile::new("README.md", b"hi".to_vec()),
                FencedFile::new("src/lib.rs", b"fn a() {}".to_vec()),
            ],
            delta: empty_delta("abc"),
        };
        assert_eq!(a.snapshot_id(), b.snapshot_id());
        assert!(a.snapshot_id().as_str().starts_with("ah1s:b3:"));

        // Changed content yields a different identity.
        let c = FencedSnapshot {
            base_commit: "abc".into(),
            files: vec![FencedFile::new("src/lib.rs", b"fn b() {}".to_vec())],
            delta: empty_delta("abc"),
        };
        assert_ne!(a.snapshot_id(), c.snapshot_id());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn present_blob_is_not_refetched_missing_is_fetched_and_verified() {
        let tmp = tempfile::tempdir().unwrap();
        let cas = Arc::new(DiskBlobStore::new(tmp.path().join("cas")).unwrap());

        let present = FencedFile::new("present.txt", b"already here".to_vec());
        let missing = FencedFile::new("missing.txt", b"needs fetch".to_vec());

        // Seed the target CAS with the "present" blob so it is a local hit.
        cas.write_blob(&present.content, BlobOrigin::Local).unwrap();

        // The source transport holds both blobs, but only the missing one should
        // ever be fetched.
        let mut src = HashMap::new();
        src.insert(present.blob_hash(), present.content.clone());
        src.insert(missing.blob_hash(), missing.content.clone());
        let transport = Arc::new(InMemoryTransport::new(src));

        let fence = FencedSnapshot {
            base_commit: "base".into(),
            files: vec![present.clone(), missing.clone()],
            delta: empty_delta("base"),
        };
        let materializer = WorkingTreeMaterializer::new(cas.clone(), transport.clone());
        let target = tmp.path().join("target");
        let ev = materializer
            .materialize(&fence, &target, |_base, root| {
                std::fs::create_dir_all(root).map_err(|e| e.to_string())
            })
            .expect("materialize with a no-op clean clone");

        assert_eq!(ev.local_hit_blobs, 1, "present blob is a local hit");
        assert_eq!(ev.fetched_blobs, 1, "only the missing blob is fetched");
        assert_eq!(ev.verified_blobs, 1, "the fetched blob is hash-verified");
        assert_eq!(
            transport.fetched.lock().unwrap().as_slice(),
            &[missing.blob_hash()],
            "the present blob is NOT re-fetched across the transport"
        );
        assert_eq!(
            std::fs::read(target.join("present.txt")).unwrap(),
            present.content
        );
        assert_eq!(
            std::fs::read(target.join("missing.txt")).unwrap(),
            missing.content
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn tampered_fetched_blob_fails_verification() {
        let tmp = tempfile::tempdir().unwrap();
        let cas = Arc::new(DiskBlobStore::new(tmp.path().join("cas")).unwrap());
        let file = FencedFile::new("f.txt", b"authentic".to_vec());

        // The transport returns tampered bytes for the requested hash.
        let mut src = HashMap::new();
        src.insert(file.blob_hash(), b"TAMPERED".to_vec());
        let transport = Arc::new(InMemoryTransport::new(src));

        let fence = FencedSnapshot {
            base_commit: "base".into(),
            files: vec![file],
            delta: empty_delta("base"),
        };
        let materializer = WorkingTreeMaterializer::new(cas, transport);
        let err = materializer
            .materialize(&fence, &tmp.path().join("t"), |_b, root| {
                std::fs::create_dir_all(root).map_err(|e| e.to_string())
            })
            .expect_err("tampered content must fail verification");
        assert!(matches!(err, MaterializeError::HashMismatch { .. }));
    }

    /// **The escape this writer had to be told about.** A fenced file whose
    /// parent is a symlink checked out by the clean clone is repo-relative and
    /// contains no `..`, so the lexical rule alone lets it through — and the
    /// write then follows the link and lands OUTSIDE the workspace, with the
    /// server's privileges, silently reporting success.
    ///
    /// The clean-clone closure plants the symlink exactly as a checkout of a
    /// base commit whose tree contains one would. `ah_workspace_delta::apply`
    /// already refuses this for the delta layers written onto the same tree
    /// moments later; the fenced files must refuse it too.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_fenced_file_cannot_be_written_through_a_symlinked_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let cas = Arc::new(DiskBlobStore::new(tmp.path().join("cas")).unwrap());
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("owned.txt"), b"host content").unwrap();

        let attack = FencedFile::new("escape-link/owned.txt", b"PWNED".to_vec());
        let mut src = HashMap::new();
        src.insert(attack.blob_hash(), attack.content.clone());
        let transport = Arc::new(InMemoryTransport::new(src));

        let fence = FencedSnapshot {
            base_commit: "base".into(),
            files: vec![attack],
            delta: empty_delta("base"),
        };
        let target = tmp.path().join("target");
        let outside_for_clone = outside.clone();
        let err = WorkingTreeMaterializer::new(cas, transport)
            .materialize(&fence, &target, move |_base, root| {
                // A checkout of a base commit whose tree carries a symlink.
                std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
                std::os::unix::fs::symlink(&outside_for_clone, root.join("escape-link"))
                    .map_err(|e| e.to_string())
            })
            .expect_err("a write through a symlinked parent must be refused");

        assert!(
            matches!(&err, MaterializeError::Write { reason, .. } if reason.contains("symlink")),
            "unexpected refusal: {err}"
        );
        assert_eq!(
            std::fs::read(outside.join("owned.txt")).unwrap(),
            b"host content",
            "the file outside the workspace was overwritten"
        );
    }

    /// The same escape aimed at the file itself rather than a parent: the fence
    /// names a path the checkout left as a symlink pointing outside.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_fenced_file_cannot_be_written_onto_a_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let cas = Arc::new(DiskBlobStore::new(tmp.path().join("cas")).unwrap());
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let victim = outside.join("authorized_keys");
        std::fs::write(&victim, b"host content").unwrap();

        let attack = FencedFile::new("config", b"PWNED".to_vec());
        let mut src = HashMap::new();
        src.insert(attack.blob_hash(), attack.content.clone());
        let transport = Arc::new(InMemoryTransport::new(src));

        let fence = FencedSnapshot {
            base_commit: "base".into(),
            files: vec![attack],
            delta: empty_delta("base"),
        };
        let target = tmp.path().join("target");
        let victim_for_clone = victim.clone();
        let err = WorkingTreeMaterializer::new(cas, transport)
            .materialize(&fence, &target, move |_base, root| {
                std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
                std::os::unix::fs::symlink(&victim_for_clone, root.join("config"))
                    .map_err(|e| e.to_string())
            })
            .expect_err("a write onto a symlink must be refused");

        assert!(
            matches!(&err, MaterializeError::Write { reason, .. } if reason.contains("symlink")),
            "unexpected refusal: {err}"
        );
        assert_eq!(
            std::fs::read(&victim).unwrap(),
            b"host content",
            "the symlink target outside the workspace was overwritten"
        );
    }

    /// Traversal is refused at the writer, not only at the REST handler:
    /// [`WorkingTreeMaterializer::materialize`] is a public seam, so the
    /// containment cannot depend on which caller reached it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_traversing_fenced_path_is_refused_by_the_writer_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("owned.txt"), b"host content").unwrap();

        for path in [
            "../outside/owned.txt",
            "nested/../../outside/owned.txt",
            "/etc/owned.txt",
            "..\\outside\\owned.txt",
            "C:\\Windows\\owned.txt",
        ] {
            let cas = Arc::new(DiskBlobStore::new(tmp.path().join("cas")).unwrap());
            let attack = FencedFile::new(path, b"PWNED".to_vec());
            let mut src = HashMap::new();
            src.insert(attack.blob_hash(), attack.content.clone());
            let fence = FencedSnapshot {
                base_commit: "base".into(),
                files: vec![attack],
                delta: empty_delta("base"),
            };
            let target = tmp.path().join("target");
            let result = WorkingTreeMaterializer::new(cas, Arc::new(InMemoryTransport::new(src)))
                .materialize(&fence, &target, |_base, root| {
                    std::fs::create_dir_all(root).map_err(|e| e.to_string())
                });
            assert!(
                result.is_err(),
                "{path:?} escaped the workspace instead of being refused"
            );
        }
        assert_eq!(
            std::fs::read(outside.join("owned.txt")).unwrap(),
            b"host content",
            "a traversing fenced path reached outside the workspace"
        );
    }
}
