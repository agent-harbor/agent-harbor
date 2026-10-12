// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS content-addressed storage and stable sharing identifiers.
//!
//! This crate is intentionally library-only: callers provide store roots and
//! timestamps, so daemons and tests can use the same code without process-global
//! state.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use uuid::Uuid;

pub mod durable;

/// Fixed chunk size used for Phase 1 chunked blobs.
///
/// The cross-machine sharing spec calls for 1 MiB fixed chunks before any
/// later Rabin-boundary optimization.
pub const CHUNK_SIZE: usize = 1024 * 1024;
const HASH_HEX_LEN: usize = 64;
const IMPORT_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
static ATOMIC_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Errors returned by the CAS and identifier routines.
#[derive(Debug, Error)]
pub enum CasError {
    #[error("invalid BLAKE3 hex hash: {0}")]
    InvalidHash(String),
    #[error("blob {0} is missing")]
    MissingBlob(String),
    #[error("blob {expected} failed verification: computed {actual}")]
    HashMismatch { expected: String, actual: String },
    #[error("invalid branch identifier component: {0}")]
    InvalidIdentifier(String),
    #[error("system time is before the Unix epoch")]
    InvalidTime,
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("metadata error at {path}: {source}")]
    Metadata {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Convenient crate-local result type.
pub type Result<T> = std::result::Result<T, CasError>;

/// Origin policy for a blob write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobOrigin {
    /// Locally produced content. Local blobs are not TTL-GCed by import policy.
    Local,
    /// Imported content. Imported, unpinned blobs expire after the GC TTL.
    Imported { imported_at: SystemTime },
}

/// Result metadata for a blob write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobWrite {
    pub hash: String,
    pub size: u64,
    pub chunked: bool,
    pub deduplicated: bool,
}

/// Garbage-collection result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GcReport {
    pub scanned: usize,
    pub removed: usize,
    pub preserved_pinned: usize,
    pub preserved_recent: usize,
}

/// Minimal blob store API needed by cross-machine branch sharing.
pub trait BlobStore {
    fn write_blob(&self, bytes: &[u8], origin: BlobOrigin) -> Result<BlobWrite>;
    fn read_blob(&self, hash: &str) -> Result<Vec<u8>>;
    fn has_blob(&self, hash: &str) -> Result<bool>;
    fn pin_blob(&self, hash: &str, pin: &str) -> Result<()>;
    fn unpin_blob(&self, hash: &str, pin: &str) -> Result<()>;
    fn gc_imported(&self, now: SystemTime) -> Result<GcReport>;
}

/// Disk-backed CAS rooted at `.../agent-harbor/cas`.
#[derive(Debug, Clone)]
pub struct DiskBlobStore {
    root: PathBuf,
    imported_ttl: Duration,
}

impl DiskBlobStore {
    /// Create a store at the default XDG-ish path:
    /// `~/.local/share/agent-harbor/cas` on Linux-like systems.
    pub fn default_root() -> PathBuf {
        dirs::data_local_dir()
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })
            .unwrap_or_else(|| PathBuf::from("."))
            .join("agent-harbor")
            .join("cas")
    }

    /// Create a store with the default 30-day import TTL.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self> {
        Self::with_imported_ttl(root, IMPORT_TTL)
    }

    /// Create a store with an explicit import TTL.
    pub fn with_imported_ttl(root: impl Into<PathBuf>, imported_ttl: Duration) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root).map_err(|source| CasError::Io {
            path: root.clone(),
            source,
        })?;
        Ok(Self { root, imported_ttl })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Required blob layout: `<root>/<hash-prefix>/<hash>`.
    pub fn blob_path(&self, hash: &str) -> Result<PathBuf> {
        validate_hash(hash)?;
        Ok(self.root.join(&hash[..2]).join(hash))
    }

    fn metadata_path(&self, hash: &str) -> Result<PathBuf> {
        Ok(self.blob_path(hash)?.with_extension("meta.json"))
    }

    fn read_metadata(&self, hash: &str) -> Result<BlobMetadata> {
        let path = self.metadata_path(hash)?;
        let bytes = fs::read(&path).map_err(|source| CasError::Io {
            path: path.clone(),
            source,
        })?;
        serde_json::from_slice(&bytes).map_err(|source| CasError::Metadata { path, source })
    }

    fn write_metadata(&self, metadata: &BlobMetadata) -> Result<()> {
        let path = self.metadata_path(&metadata.hash)?;
        let bytes = serde_json::to_vec_pretty(metadata).map_err(|source| CasError::Metadata {
            path: path.clone(),
            source,
        })?;
        atomic_write(&path, &bytes)
    }

    fn write_blob_file(&self, hash: &str, bytes: &[u8]) -> Result<bool> {
        let path = self.blob_path(hash)?;
        if path.exists() {
            verify_blob_file(&path, hash)?;
            return Ok(true);
        }
        atomic_write(&path, bytes)?;
        verify_blob_file(&path, hash)?;
        Ok(false)
    }

    fn write_chunked_blob(&self, bytes: &[u8]) -> Result<(String, Vec<ChunkRef>, bool)> {
        let mut chunks = Vec::new();
        let mut deduplicated = true;
        for chunk in bytes.chunks(CHUNK_SIZE) {
            let hash = blake3_hex(chunk);
            let existed = self.write_blob_file(&hash, chunk)?;
            self.upsert_chunk_metadata(&hash, chunk.len() as u64)?;
            deduplicated &= existed;
            chunks.push(ChunkRef {
                hash,
                size: chunk.len() as u64,
            });
        }
        let root = chunked_blob_root(&chunks);
        Ok((root, chunks, deduplicated))
    }

    fn upsert_chunk_metadata(&self, hash: &str, size: u64) -> Result<()> {
        let path = self.metadata_path(hash)?;
        if path.exists() {
            return Ok(());
        }
        let metadata = BlobMetadata {
            hash: hash.to_owned(),
            size,
            kind: BlobKind::Chunk,
            imported_at_secs: None,
            pins: BTreeSet::new(),
            local: false,
            writes: 1,
        };
        self.write_metadata(&metadata)
    }

    fn upsert_root_metadata(
        &self,
        hash: &str,
        size: u64,
        kind: BlobKind,
        origin: BlobOrigin,
    ) -> Result<()> {
        let mut metadata = match self.read_metadata(hash) {
            Ok(existing) => existing,
            Err(CasError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
                BlobMetadata {
                    hash: hash.to_owned(),
                    size,
                    kind: kind.clone(),
                    imported_at_secs: None,
                    pins: BTreeSet::new(),
                    local: false,
                    writes: 0,
                }
            }
            Err(err) => return Err(err),
        };
        metadata.size = size;
        metadata.kind = kind;
        metadata.writes = metadata.writes.saturating_add(1);
        match origin {
            BlobOrigin::Local => {
                metadata.local = true;
                metadata.imported_at_secs = None;
            }
            BlobOrigin::Imported { imported_at } if !metadata.local => {
                metadata.imported_at_secs = Some(system_time_secs(imported_at)?);
            }
            BlobOrigin::Imported { .. } => {}
        }
        self.write_metadata(&metadata)
    }
}

impl BlobStore for DiskBlobStore {
    fn write_blob(&self, bytes: &[u8], origin: BlobOrigin) -> Result<BlobWrite> {
        if bytes.len() > CHUNK_SIZE {
            let (hash, chunks, chunks_deduped) = self.write_chunked_blob(bytes)?;
            let manifest = encode_chunked_manifest(&chunks);
            let root_existed = self.write_blob_file(&hash, &manifest)?;
            self.upsert_root_metadata(
                &hash,
                bytes.len() as u64,
                BlobKind::Chunked { chunks },
                origin,
            )?;
            Ok(BlobWrite {
                hash,
                size: bytes.len() as u64,
                chunked: true,
                deduplicated: root_existed && chunks_deduped,
            })
        } else {
            let hash = blake3_hex(bytes);
            let deduplicated = self.write_blob_file(&hash, bytes)?;
            self.upsert_root_metadata(&hash, bytes.len() as u64, BlobKind::Inline, origin)?;
            Ok(BlobWrite {
                hash,
                size: bytes.len() as u64,
                chunked: false,
                deduplicated,
            })
        }
    }

    fn read_blob(&self, hash: &str) -> Result<Vec<u8>> {
        let metadata = self.read_metadata(hash)?;
        let bytes = match &metadata.kind {
            BlobKind::Inline | BlobKind::Chunk => {
                let path = self.blob_path(hash)?;
                fs::read(&path).map_err(|source| CasError::Io { path, source })?
            }
            BlobKind::Chunked { chunks } => {
                let mut out = Vec::with_capacity(metadata.size as usize);
                for chunk in chunks {
                    let path = self.blob_path(&chunk.hash)?;
                    let bytes = fs::read(&path).map_err(|source| CasError::Io { path, source })?;
                    let actual = blake3_hex(&bytes);
                    if actual != chunk.hash {
                        return Err(CasError::HashMismatch {
                            expected: chunk.hash.clone(),
                            actual,
                        });
                    }
                    out.extend_from_slice(&bytes);
                }
                out
            }
        };
        let actual = match &metadata.kind {
            BlobKind::Chunked { chunks } => chunked_blob_root(chunks),
            BlobKind::Inline | BlobKind::Chunk => blake3_hex(&bytes),
        };
        if actual != metadata.hash {
            return Err(CasError::HashMismatch {
                expected: metadata.hash,
                actual,
            });
        }
        Ok(bytes)
    }

    fn has_blob(&self, hash: &str) -> Result<bool> {
        Ok(self.blob_path(hash)?.exists() && self.metadata_path(hash)?.exists())
    }

    fn pin_blob(&self, hash: &str, pin: &str) -> Result<()> {
        let mut metadata = self.read_metadata(hash)?;
        metadata.pins.insert(pin.to_owned());
        self.write_metadata(&metadata)
    }

    fn unpin_blob(&self, hash: &str, pin: &str) -> Result<()> {
        let mut metadata = self.read_metadata(hash)?;
        metadata.pins.remove(pin);
        self.write_metadata(&metadata)
    }

    fn gc_imported(&self, now: SystemTime) -> Result<GcReport> {
        let mut report = GcReport::default();
        let mut removed_roots = Vec::new();
        for prefix in read_dir_paths(&self.root)? {
            if !prefix.is_dir() {
                continue;
            }
            for path in read_dir_paths(&prefix)? {
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                let bytes = fs::read(&path).map_err(|source| CasError::Io {
                    path: path.clone(),
                    source,
                })?;
                let metadata: BlobMetadata =
                    serde_json::from_slice(&bytes).map_err(|source| CasError::Metadata {
                        path: path.clone(),
                        source,
                    })?;
                if !matches!(metadata.kind, BlobKind::Inline | BlobKind::Chunked { .. }) {
                    continue;
                }
                report.scanned += 1;
                if !metadata.pins.is_empty() {
                    report.preserved_pinned += 1;
                    continue;
                }
                if metadata.local {
                    continue;
                }
                let Some(imported_at_secs) = metadata.imported_at_secs else {
                    continue;
                };
                let imported_at = UNIX_EPOCH + Duration::from_secs(imported_at_secs);
                if now.duration_since(imported_at).map_err(|_| CasError::InvalidTime)?
                    < self.imported_ttl
                {
                    report.preserved_recent += 1;
                    continue;
                }
                remove_if_exists(&self.blob_path(&metadata.hash)?)?;
                remove_if_exists(&path)?;
                removed_roots.push(metadata);
                report.removed += 1;
            }
        }
        if !removed_roots.is_empty() {
            let referenced_chunks = self.referenced_chunks()?;
            for metadata in removed_roots {
                if let BlobKind::Chunked { chunks } = metadata.kind {
                    for chunk in chunks {
                        if !referenced_chunks.contains(&chunk.hash) {
                            remove_if_exists(&self.blob_path(&chunk.hash)?)?;
                            remove_if_exists(&self.metadata_path(&chunk.hash)?)?;
                        }
                    }
                }
            }
        }
        Ok(report)
    }
}

impl DiskBlobStore {
    fn referenced_chunks(&self) -> Result<BTreeSet<String>> {
        let mut referenced = BTreeSet::new();
        for prefix in read_dir_paths(&self.root)? {
            if !prefix.is_dir() {
                continue;
            }
            for path in read_dir_paths(&prefix)? {
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                let bytes = fs::read(&path).map_err(|source| CasError::Io {
                    path: path.clone(),
                    source,
                })?;
                let metadata: BlobMetadata =
                    serde_json::from_slice(&bytes).map_err(|source| CasError::Metadata {
                        path: path.clone(),
                        source,
                    })?;
                if let BlobKind::Chunked { chunks } = metadata.kind {
                    referenced.extend(chunks.into_iter().map(|chunk| chunk.hash));
                }
            }
        }
        Ok(referenced)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BlobMetadata {
    hash: String,
    size: u64,
    kind: BlobKind,
    imported_at_secs: Option<u64>,
    pins: BTreeSet<String>,
    #[serde(default)]
    local: bool,
    writes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BlobKind {
    Inline,
    Chunk,
    Chunked { chunks: Vec<ChunkRef> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRef {
    pub hash: String,
    pub size: u64,
}

/// File-system snapshot entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotEntry {
    pub path: Vec<u8>,
    pub kind: SnapshotEntryKind,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub mtime_nanos: i128,
    pub xattrs: BTreeMap<Vec<u8>, Vec<u8>>,
}

impl SnapshotEntry {
    pub fn file(path: impl Into<Vec<u8>>, data: impl AsRef<[u8]>) -> Self {
        Self {
            path: path.into(),
            kind: SnapshotEntryKind::File {
                data: data.as_ref().to_vec(),
            },
            mode: 0o100644,
            uid: 0,
            gid: 0,
            mtime_nanos: 0,
            xattrs: BTreeMap::new(),
        }
    }

    pub fn dir(path: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            kind: SnapshotEntryKind::Directory,
            mode: 0o040755,
            uid: 0,
            gid: 0,
            mtime_nanos: 0,
            xattrs: BTreeMap::new(),
        }
    }

    pub fn deleted(path: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            kind: SnapshotEntryKind::Deleted,
            mode: 0,
            uid: 0,
            gid: 0,
            mtime_nanos: 0,
            xattrs: BTreeMap::new(),
        }
    }
}

/// Snapshot entry state. Deletions are represented for delta-style manifests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotEntryKind {
    File { data: Vec<u8> },
    Directory,
    Deleted,
}

/// Canonical AgentHarborFS snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    entries: Vec<SnapshotEntry>,
}

impl Snapshot {
    pub fn new(entries: impl IntoIterator<Item = SnapshotEntry>) -> Self {
        Self {
            entries: entries.into_iter().collect(),
        }
    }

    /// Return the hex BLAKE3 Merkle root matching the cross-machine sharing
    /// snapshot structure: blob/chunk roots, inode nodes, and a sorted root
    /// directory stream.
    pub fn canonical_merkle_root(&self) -> String {
        let mut encoded_entries = Vec::new();
        for entry in sorted_snapshot_entries(&self.entries) {
            let data_root = match &entry.kind {
                SnapshotEntryKind::File { data } => blob_merkle_root(data),
                SnapshotEntryKind::Directory => dir_data_root(),
                SnapshotEntryKind::Deleted => deleted_data_root(),
            };
            let xattr_root = xattr_root(&entry.xattrs);
            let inode_hash = inode_hash(entry, &xattr_root, &data_root);
            let mut encoded = Vec::new();
            put_bytes(&mut encoded, &entry.path);
            put_bytes(&mut encoded, inode_hash.as_bytes());
            encoded_entries.push(encoded);
        }
        hash_tagged_list(b"ah.cas.snapshot.dir.v1", &encoded_entries)
    }

    pub fn id(&self) -> SnapshotId {
        SnapshotId::from_root(self.canonical_merkle_root())
    }
}

/// Stable snapshot identifier.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SnapshotId(String);

impl SnapshotId {
    pub fn from_root(root: String) -> Self {
        Self(format!("ah1s:b3:{root}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SnapshotId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Branch delta entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchDeltaEntry {
    pub path: Vec<u8>,
    pub kind: BranchDeltaKind,
}

impl BranchDeltaEntry {
    pub fn added(path: impl Into<Vec<u8>>, new_inode_hash: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind: BranchDeltaKind::Added {
                new_inode_hash: new_inode_hash.into(),
            },
        }
    }

    pub fn modified(
        path: impl Into<Vec<u8>>,
        old_inode_hash: impl Into<String>,
        new_inode_hash: impl Into<String>,
    ) -> Self {
        Self {
            path: path.into(),
            kind: BranchDeltaKind::Modified {
                old_inode_hash: old_inode_hash.into(),
                new_inode_hash: new_inode_hash.into(),
            },
        }
    }

    pub fn deleted(path: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            kind: BranchDeltaKind::Deleted,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchDeltaKind {
    Added {
        new_inode_hash: String,
    },
    Modified {
        old_inode_hash: String,
        new_inode_hash: String,
    },
    Deleted,
}

/// Logical AgentHarborFS branch identifier state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    uuid: Uuid,
    base_snapshot: SnapshotId,
    delta: Vec<BranchDeltaEntry>,
}

impl Branch {
    /// Construct a branch with a freshly generated UUIDv7.
    pub fn new(
        base_snapshot: SnapshotId,
        delta: impl IntoIterator<Item = BranchDeltaEntry>,
    ) -> Self {
        Self {
            uuid: Uuid::now_v7(),
            base_snapshot,
            delta: delta.into_iter().collect(),
        }
    }

    /// Deterministic constructor for tests and imported identifiers.
    pub fn with_uuid(
        uuid: Uuid,
        base_snapshot: SnapshotId,
        delta: impl IntoIterator<Item = BranchDeltaEntry>,
    ) -> Self {
        Self {
            uuid,
            base_snapshot,
            delta: delta.into_iter().collect(),
        }
    }

    /// Hash a sorted `(path, kind, h_inode_*)` stream.
    pub fn delta_hash(&self) -> String {
        let mut entries = self.delta.clone();
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        let mut encoded_entries = Vec::new();
        for entry in entries {
            let mut encoded = Vec::new();
            put_bytes(&mut encoded, &entry.path);
            match entry.kind {
                BranchDeltaKind::Added { new_inode_hash } => {
                    put_tag(&mut encoded, b"added");
                    put_str(&mut encoded, &new_inode_hash);
                }
                BranchDeltaKind::Modified {
                    old_inode_hash,
                    new_inode_hash,
                } => {
                    put_tag(&mut encoded, b"modified");
                    put_str(&mut encoded, &old_inode_hash);
                    put_str(&mut encoded, &new_inode_hash);
                }
                BranchDeltaKind::Deleted => {
                    put_tag(&mut encoded, b"deleted");
                }
            }
            encoded_entries.push(encoded);
        }
        hash_tagged_list(b"ah.cas.branch.delta.v1", &encoded_entries)
    }

    pub fn id(&self) -> BranchId {
        BranchId(format!(
            "ah1b:{}:{}:{}",
            self.uuid,
            self.base_snapshot.as_str(),
            self.delta_hash()
        ))
    }
}

/// Stable branch identifier.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BranchId(String);

impl BranchId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for BranchId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn sorted_snapshot_entries(entries: &[SnapshotEntry]) -> Vec<&SnapshotEntry> {
    let mut entries: Vec<_> = entries.iter().collect();
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    entries
}

fn blob_merkle_root(bytes: &[u8]) -> String {
    if bytes.len() <= CHUNK_SIZE {
        blake3_hex(bytes)
    } else {
        let chunks = bytes
            .chunks(CHUNK_SIZE)
            .map(|chunk| ChunkRef {
                hash: blake3_hex(chunk),
                size: chunk.len() as u64,
            })
            .collect::<Vec<_>>();
        chunked_blob_root(&chunks)
    }
}

fn chunked_blob_root(chunks: &[ChunkRef]) -> String {
    let manifest = encode_chunked_manifest(chunks);
    blake3_hex(&manifest)
}

fn encode_chunked_manifest(chunks: &[ChunkRef]) -> Vec<u8> {
    let mut encoded = Vec::new();
    put_tag(&mut encoded, b"ah.cas.chunked-blob.v1");
    put_u64(&mut encoded, chunks.len() as u64);
    for chunk in chunks {
        put_str(&mut encoded, &chunk.hash);
        put_u64(&mut encoded, chunk.size);
    }
    encoded
}

fn inode_hash(entry: &SnapshotEntry, xattr_root: &str, data_root: &str) -> String {
    let kind = match entry.kind {
        SnapshotEntryKind::File { .. } => b"file".as_slice(),
        SnapshotEntryKind::Directory => b"dir".as_slice(),
        SnapshotEntryKind::Deleted => b"deleted".as_slice(),
    };
    inode_hash_parts(
        kind,
        entry.mode,
        entry.uid,
        entry.gid,
        entry.mtime_nanos,
        xattr_root,
        data_root,
    )
}

fn inode_hash_parts(
    kind: &[u8],
    mode: u32,
    uid: u32,
    gid: u32,
    mtime_nanos: i128,
    xattr_root: &str,
    data_root: &str,
) -> String {
    let mut encoded = Vec::new();
    put_tag(&mut encoded, b"ah.cas.inode.v1");
    put_tag(&mut encoded, kind);
    put_u64(&mut encoded, mode as u64);
    put_u64(&mut encoded, uid as u64);
    put_u64(&mut encoded, gid as u64);
    put_i128(&mut encoded, mtime_nanos);
    put_str(&mut encoded, xattr_root);
    put_str(&mut encoded, data_root);
    blake3_hex(&encoded)
}

fn xattr_root(xattrs: &BTreeMap<Vec<u8>, Vec<u8>>) -> String {
    let mut entries = Vec::new();
    for (name, value) in xattrs {
        let mut encoded = Vec::new();
        put_bytes(&mut encoded, name);
        put_bytes(&mut encoded, value);
        entries.push(encoded);
    }
    hash_tagged_list(b"ah.cas.xattrs.v1", &entries)
}

fn dir_data_root() -> String {
    blake3_hex(b"ah.cas.dir-data.v1")
}

fn deleted_data_root() -> String {
    blake3_hex(b"ah.cas.deleted-data.v1")
}

fn hash_tagged_list(tag: &[u8], entries: &[Vec<u8>]) -> String {
    let mut encoded = Vec::new();
    put_tag(&mut encoded, tag);
    put_u64(&mut encoded, entries.len() as u64);
    for entry in entries {
        put_bytes(&mut encoded, entry);
    }
    blake3_hex(&encoded)
}

fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn validate_hash(hash: &str) -> Result<()> {
    if hash.len() == HASH_HEX_LEN && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(CasError::InvalidHash(hash.to_owned()))
    }
}

fn put_tag(out: &mut Vec<u8>, tag: &[u8]) {
    put_bytes(out, tag);
}

fn put_str(out: &mut Vec<u8>, value: &str) {
    put_bytes(out, value.as_bytes());
}

fn put_bytes(out: &mut Vec<u8>, value: &[u8]) {
    put_u64(out, value.len() as u64);
    out.extend_from_slice(value);
}

fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_i128(out: &mut Vec<u8>, value: i128) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn system_time_secs(time: SystemTime) -> Result<u64> {
    Ok(time.duration_since(UNIX_EPOCH).map_err(|_| CasError::InvalidTime)?.as_secs())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| CasError::Io {
        path: parent.to_path_buf(),
        source,
    })?;
    let counter = ATOMIC_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| "blob".into());
    let tmp = parent.join(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        counter
    ));
    fs::write(&tmp, bytes).map_err(|source| CasError::Io {
        path: tmp.clone(),
        source,
    })?;
    fs::rename(&tmp, path).map_err(|source| CasError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn verify_blob_file(path: &Path, expected_hash: &str) -> Result<()> {
    let bytes = fs::read(path).map_err(|source| CasError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let actual = blake3_hex(&bytes);
    if actual == expected_hash {
        Ok(())
    } else {
        Err(CasError::HashMismatch {
            expected: expected_hash.to_owned(),
            actual,
        })
    }
}

fn read_dir_paths(path: &Path) -> Result<Vec<PathBuf>> {
    let entries = fs::read_dir(path).map_err(|source| CasError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    entries
        .map(|entry| {
            entry.map(|entry| entry.path()).map_err(|source| CasError::Io {
                path: path.to_path_buf(),
                source,
            })
        })
        .collect()
}

fn remove_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(()),
        Err(source) => Err(CasError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::{Arc, Barrier};

    fn log_for(test_name: &str) -> tempfile::NamedTempFile {
        let mut log = tempfile::Builder::new()
            .prefix(test_name)
            .suffix(".log")
            .tempfile()
            .expect("create unique test log");
        writeln!(log, "test={test_name}").expect("write test log header");
        log
    }

    #[test]
    fn test_blob_store_round_trip() {
        let mut log = log_for("test_blob_store_round_trip");
        let temp = tempfile::tempdir().expect("temp dir");
        let store = DiskBlobStore::new(temp.path().join("cas")).expect("store");

        let small = b"hello cas";
        let small_write = store.write_blob(small, BlobOrigin::Local).expect("write small blob");
        assert!(!small_write.chunked);
        assert_eq!(
            store.read_blob(&small_write.hash).expect("read small"),
            small
        );
        assert_eq!(
            store.blob_path(&small_write.hash).expect("blob path"),
            temp.path().join("cas").join(&small_write.hash[..2]).join(&small_write.hash)
        );
        let duplicate = store.write_blob(small, BlobOrigin::Local).expect("write duplicate");
        assert_eq!(duplicate.hash, small_write.hash);
        assert!(duplicate.deduplicated);
        let metadata = store.read_metadata(&small_write.hash).expect("small blob metadata");
        assert_eq!(metadata.writes, 2);
        fs::write(
            store.blob_path(&small_write.hash).expect("small blob path"),
            b"tampered",
        )
        .expect("tamper small blob");
        assert!(
            matches!(
                store.write_blob(small, BlobOrigin::Local),
                Err(CasError::HashMismatch { .. })
            ),
            "duplicate writes must verify the existing content before deduping"
        );

        let large = vec![0x5a; CHUNK_SIZE + 17];
        let large_write = store.write_blob(&large, BlobOrigin::Local).expect("write large blob");
        assert!(large_write.chunked);
        let large_metadata = store.read_metadata(&large_write.hash).expect("large blob metadata");
        let chunks = match large_metadata.kind {
            BlobKind::Chunked { chunks } => chunks,
            _ => panic!("large blob should be chunked"),
        };
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].size, CHUNK_SIZE as u64);
        assert_eq!(chunks[1].size, 17);
        assert_eq!(
            store.read_blob(&large_write.hash).expect("read large"),
            large
        );
        writeln!(log, "small={} large={}", small_write.hash, large_write.hash)
            .expect("write test log");
    }

    #[test]
    fn test_blob_store_concurrent_duplicate_writes() {
        let mut log = log_for("test_blob_store_concurrent_duplicate_writes");
        let temp = tempfile::tempdir().expect("temp dir");
        let store = Arc::new(DiskBlobStore::new(temp.path().join("cas")).expect("store"));
        let content = Arc::new(b"concurrent branchfs provider read".repeat(2048));
        let barrier = Arc::new(Barrier::new(16));

        let handles = (0..16)
            .map(|_| {
                let store = Arc::clone(&store);
                let content = Arc::clone(&content);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    store.write_blob(&content, BlobOrigin::Local)
                })
            })
            .collect::<Vec<_>>();

        let mut writes = Vec::new();
        for handle in handles {
            writes.push(handle.join().expect("join writer").expect("write blob"));
        }
        let hash = writes.first().expect("at least one write").hash.clone();
        assert!(writes.iter().all(|write| write.hash == hash));
        assert_eq!(store.read_blob(&hash).expect("read blob"), *content);
        let metadata = store.read_metadata(&hash).expect("metadata");
        assert!(metadata.writes >= 1);
        writeln!(log, "hash={hash}").expect("write test log");
    }

    #[test]
    fn test_snapshot_merkle_deterministic() {
        let mut log = log_for("test_snapshot_merkle_deterministic");
        let first = Snapshot::new([
            SnapshotEntry::file(b"src/lib.rs".to_vec(), b"pub fn answer() -> u8 { 42 }"),
            SnapshotEntry::dir(b"src".to_vec()),
            SnapshotEntry::deleted(b"old.txt".to_vec()),
        ]);
        let second = Snapshot::new([
            SnapshotEntry::deleted(b"old.txt".to_vec()),
            SnapshotEntry::file(b"src/lib.rs".to_vec(), b"pub fn answer() -> u8 { 42 }"),
            SnapshotEntry::dir(b"src".to_vec()),
        ]);
        let changed = Snapshot::new([
            SnapshotEntry::dir(b"src".to_vec()),
            SnapshotEntry::file(b"src/lib.rs".to_vec(), b"pub fn answer() -> u8 { 43 }"),
            SnapshotEntry::deleted(b"old.txt".to_vec()),
        ]);

        let first_root = first.canonical_merkle_root();
        assert_eq!(first_root, second.canonical_merkle_root());
        assert_ne!(first_root, changed.canonical_merkle_root());
        assert!(first.id().as_str().starts_with("ah1s:b3:"));
        writeln!(log, "root={first_root}").expect("write test log");
    }

    #[test]
    fn test_branch_delta_hash_stable() {
        let mut log = log_for("test_branch_delta_hash_stable");
        let base = Snapshot::new([SnapshotEntry::file(b"README.md".to_vec(), b"base")]).id();
        let uuid = Uuid::parse_str("018f06e5-82fa-7d8d-98f1-9f95d7a65421").expect("uuid");
        let first = Branch::with_uuid(
            uuid,
            base.clone(),
            [
                BranchDeltaEntry::deleted(b"z.txt".to_vec()),
                BranchDeltaEntry::added(b"a.txt".to_vec(), "new-a"),
                BranchDeltaEntry::modified(b"m.txt".to_vec(), "old-m", "new-m"),
            ],
        );
        let second = Branch::with_uuid(
            uuid,
            base,
            [
                BranchDeltaEntry::modified(b"m.txt".to_vec(), "old-m", "new-m"),
                BranchDeltaEntry::deleted(b"z.txt".to_vec()),
                BranchDeltaEntry::added(b"a.txt".to_vec(), "new-a"),
            ],
        );
        let first_hash = first.delta_hash();
        assert_eq!(first_hash, second.delta_hash());
        assert_eq!(first.id(), second.id());
        let changed_old_inode = Branch::with_uuid(
            uuid,
            first.base_snapshot.clone(),
            [
                BranchDeltaEntry::deleted(b"z.txt".to_vec()),
                BranchDeltaEntry::added(b"a.txt".to_vec(), "new-a"),
                BranchDeltaEntry::modified(b"m.txt".to_vec(), "different-old", "new-m"),
            ],
        );
        let changed_new_inode = Branch::with_uuid(
            uuid,
            first.base_snapshot.clone(),
            [
                BranchDeltaEntry::deleted(b"z.txt".to_vec()),
                BranchDeltaEntry::added(b"a.txt".to_vec(), "new-a"),
                BranchDeltaEntry::modified(b"m.txt".to_vec(), "old-m", "different-new"),
            ],
        );
        assert_ne!(first_hash, changed_old_inode.delta_hash());
        assert_ne!(first_hash, changed_new_inode.delta_hash());
        assert!(
            first
                .id()
                .as_str()
                .starts_with("ah1b:018f06e5-82fa-7d8d-98f1-9f95d7a65421:ah1s:b3:")
        );
        writeln!(log, "delta={first_hash}").expect("write test log");
    }

    #[test]
    fn test_cas_gc_unpinned() {
        let mut log = log_for("test_cas_gc_unpinned");
        let temp = tempfile::tempdir().expect("temp dir");
        let store = DiskBlobStore::new(temp.path().join("cas")).expect("store");
        let now = UNIX_EPOCH + Duration::from_secs(100 * 24 * 60 * 60);
        let old = now - Duration::from_secs(31 * 24 * 60 * 60);
        let recent = now - Duration::from_secs(24 * 60 * 60);

        let expired = store
            .write_blob(b"expired", BlobOrigin::Imported { imported_at: old })
            .expect("expired blob");
        let local_after_import = store
            .write_blob(
                b"local-after-import",
                BlobOrigin::Imported { imported_at: old },
            )
            .expect("import before local");
        store
            .write_blob(b"local-after-import", BlobOrigin::Local)
            .expect("local rewrite clears import expiry");
        let imported_after_local = store
            .write_blob(b"imported-after-local", BlobOrigin::Local)
            .expect("local before import");
        store
            .write_blob(
                b"imported-after-local",
                BlobOrigin::Imported { imported_at: old },
            )
            .expect("import after local preserves local ownership");
        let expired_large = store
            .write_blob(
                &vec![0x7f; CHUNK_SIZE + 1],
                BlobOrigin::Imported { imported_at: old },
            )
            .expect("expired chunked blob");
        let expired_large_metadata =
            store.read_metadata(&expired_large.hash).expect("expired chunked metadata");
        let expired_large_chunks = match expired_large_metadata.kind {
            BlobKind::Chunked { chunks } => chunks,
            _ => panic!("large blob should be chunked"),
        };
        let pinned = store
            .write_blob(b"pinned", BlobOrigin::Imported { imported_at: old })
            .expect("pinned blob");
        let fresh = store
            .write_blob(
                b"fresh",
                BlobOrigin::Imported {
                    imported_at: recent,
                },
            )
            .expect("fresh blob");
        store.pin_blob(&pinned.hash, "branch:active").expect("pin");

        let report = store.gc_imported(now).expect("gc");
        assert_eq!(report.removed, 2);
        assert!(!store.has_blob(&expired.hash).expect("has expired"));
        assert!(
            store.has_blob(&local_after_import.hash).expect("has local-after-import"),
            "a local rewrite must not remain eligible for import TTL GC"
        );
        assert!(
            store.has_blob(&imported_after_local.hash).expect("has imported-after-local"),
            "a later import of local content must not make the local blob TTL-GC eligible"
        );
        assert!(!store.has_blob(&expired_large.hash).expect("has expired large"));
        for chunk in expired_large_chunks {
            assert!(
                !store.blob_path(&chunk.hash).expect("chunk path").exists(),
                "unreferenced expired chunk should be removed"
            );
        }
        assert!(store.has_blob(&pinned.hash).expect("has pinned"));
        assert!(store.has_blob(&fresh.hash).expect("has fresh"));

        store.unpin_blob(&pinned.hash, "branch:active").expect("unpin");
        let report = store.gc_imported(now).expect("gc after unpin");
        assert_eq!(report.removed, 1);
        assert!(!store.has_blob(&pinned.hash).expect("has pinned after unpin"));
        writeln!(log, "fresh={}", fresh.hash).expect("write test log");
    }
}
