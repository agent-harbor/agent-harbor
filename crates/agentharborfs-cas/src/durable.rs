// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable AgentHarborFS snapshots
//! (`specs/AgentHarborFS/AgentHarborFS-Snapshots-and-Branching.md`
//! § "Durable Snapshots").
//!
//! A durable snapshot is an immutable, content-addressed directory
//! `<store>/<id>/` with a record `<store>/<id>.json` beside it. It is
//! produced by *freezing* a staged directory: its canonical identity
//! `ah1s:b3:<root>` is computed with the same Merkle structure as
//! cross-machine sharing ([`crate::Snapshot`]), and the directory is renamed
//! into place. Its files keep their modes, because branches of the snapshot
//! inherit them; immutability is the store's contract (nothing writes under
//! `<store>/<id>/`), checked by [`DurableSnapshotStore::verify`]. Hosts use it as their read-only
//! overlay lower and hold `<store>/<id>.lease` with a shared advisory lock
//! while they do; [`DurableSnapshotStore::delete`] refuses a snapshot whose
//! lease is held.
//!
//! The store knows nothing about filesystem hosts or their consumers. It is
//! plain directories, so it survives every process that used it.

use super::{
    CHUNK_SIZE, ChunkRef, SnapshotId, blake3_hex, chunked_blob_root, dir_data_root,
    hash_tagged_list, inode_hash_parts, put_bytes, xattr_root,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const STAGING_DIR: &str = "staging";
const RECORD_SUFFIX: &str = ".json";
const LEASE_SUFFIX: &str = ".lease";
const STAGING_LOCK_SUFFIX: &str = ".lock";

/// Compute the canonical snapshot identity of the directory tree under
/// `root`, and the total size of its file contents.
///
/// The result equals [`crate::Snapshot::id`] of a snapshot holding one
/// entry per descendant of `root` (paths relative to `root`, `/`-separated;
/// `root` itself is not an entry) with that entry's on-disk mode, owner,
/// group and modification time. File contents are hashed in
/// [`CHUNK_SIZE`] pieces without being held in memory. A symbolic link is
/// a file entry whose data is its target and whose mode carries the
/// link type bits. Extended attributes are not part of the identity.
/// Device nodes, FIFOs and sockets are rejected.
pub fn tree_snapshot_id(root: &Path) -> io::Result<(SnapshotId, u64)> {
    let mut encoded_entries = Vec::new();
    let mut size = 0u64;
    let mut paths = Vec::new();
    collect_paths(root, Vec::new(), &mut paths)?;
    paths.sort();
    let empty_xattrs = xattr_root(&BTreeMap::new());
    for relative in paths {
        let full = root.join(path_from_bytes(&relative));
        let metadata = fs::symlink_metadata(&full)?;
        let file_type = metadata.file_type();
        let (kind, data_root) = if file_type.is_dir() {
            (b"dir".as_slice(), dir_data_root())
        } else if file_type.is_file() {
            let (data_root, len) = streaming_blob_root(&full)?;
            size = size.saturating_add(len);
            (b"file".as_slice(), data_root)
        } else if file_type.is_symlink() {
            let target = path_bytes(&fs::read_link(&full)?);
            (b"file".as_slice(), super::blob_merkle_root(&target))
        } else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "{} is not a file, directory or symbolic link",
                    full.display()
                ),
            ));
        };
        let meta = EntryMetadata::of(&metadata);
        let inode = inode_hash_parts(
            kind,
            meta.mode,
            meta.uid,
            meta.gid,
            meta.mtime_nanos,
            &empty_xattrs,
            &data_root,
        );
        let mut encoded = Vec::new();
        put_bytes(&mut encoded, &relative);
        put_bytes(&mut encoded, inode.as_bytes());
        encoded_entries.push(encoded);
    }
    let root_hash = hash_tagged_list(b"ah.cas.snapshot.dir.v1", &encoded_entries);
    Ok((SnapshotId::from_root(root_hash), size))
}

fn collect_paths(dir: &Path, prefix: Vec<u8>, out: &mut Vec<Vec<u8>>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let mut relative = prefix.clone();
        if !relative.is_empty() {
            relative.push(b'/');
        }
        relative.extend_from_slice(&path_bytes(Path::new(&entry.file_name())));
        let is_dir = entry.file_type()?.is_dir();
        out.push(relative.clone());
        if is_dir {
            collect_paths(&entry.path(), relative, out)?;
        }
    }
    Ok(())
}

fn streaming_blob_root(path: &Path) -> io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut chunks = Vec::new();
    let mut buffer = vec![0u8; CHUNK_SIZE];
    let mut total = 0u64;
    loop {
        let mut filled = 0;
        while filled < CHUNK_SIZE {
            let read = file.read(&mut buffer[filled..])?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        if filled == 0 {
            break;
        }
        total += filled as u64;
        chunks.push(ChunkRef {
            hash: blake3_hex(&buffer[..filled]),
            size: filled as u64,
        });
        if filled < CHUNK_SIZE {
            break;
        }
    }
    // Same rule as `blob_merkle_root`: content of at most one chunk is
    // hashed directly, anything larger through the chunk manifest.
    let root = match chunks.len() {
        0 => blake3_hex(&[]),
        1 => chunks.remove(0).hash,
        _ => chunked_blob_root(&chunks),
    };
    Ok((root, total))
}

struct EntryMetadata {
    mode: u32,
    uid: u32,
    gid: u32,
    mtime_nanos: i128,
}

impl EntryMetadata {
    #[cfg(unix)]
    fn of(metadata: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            mode: metadata.mode(),
            uid: metadata.uid(),
            gid: metadata.gid(),
            mtime_nanos: i128::from(metadata.mtime()) * 1_000_000_000
                + i128::from(metadata.mtime_nsec()),
        }
    }

    /// Windows has no POSIX mode or owner: the type bits and a read-only
    /// write mask stand in for the mode, and the owner is 0.
    #[cfg(not(unix))]
    fn of(metadata: &fs::Metadata) -> Self {
        let file_type = metadata.file_type();
        let type_bits = if file_type.is_dir() {
            0o040000
        } else if file_type.is_symlink() {
            0o120000
        } else {
            0o100000
        };
        let perm_bits = if metadata.permissions().readonly() {
            0o555
        } else {
            0o755
        };
        let mtime_nanos = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i128)
            .unwrap_or(0);
        Self {
            mode: type_bits | perm_bits,
            uid: 0,
            gid: 0,
            mtime_nanos,
        }
    }
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().replace('\\', "/").into_bytes()
}

#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

/// The record written beside a durable snapshot directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DurableSnapshotRecord {
    /// The snapshot identity; equals the directory name.
    pub id: String,
    /// Total size of the snapshot's file contents, in bytes.
    pub size_bytes: u64,
    /// When the snapshot was frozen.
    pub created_at_unix_ms: u64,
    /// Caller-supplied labels (for example the starting point it backs).
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

/// A durable snapshot present in a store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurableSnapshot {
    pub id: SnapshotId,
    /// The read-only directory to use as an overlay lower.
    pub path: PathBuf,
    pub record: DurableSnapshotRecord,
}

/// A shared hold on a durable snapshot: while it lives, the snapshot
/// cannot be deleted. Dropping it (or the holding process exiting)
/// releases it.
#[derive(Debug)]
pub struct DurableSnapshotLease {
    _lease: File,
    path: PathBuf,
}

impl DurableSnapshotLease {
    /// The lease file; hand it to another process that will use the
    /// snapshot so it can hold its own share.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// What [`DurableSnapshotStore::delete`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// The directory, record and lease are gone.
    Deleted,
    /// A host still holds the snapshot's lease; nothing was touched.
    InUse,
    /// No such snapshot.
    Absent,
}

/// A directory to materialize a snapshot into before
/// [`DurableSnapshotStore::freeze`]. Removed on drop unless frozen; a
/// staging directory whose process died is removed by
/// [`DurableSnapshotStore::sweep_staging`].
#[derive(Debug)]
pub struct StagingDir {
    path: PathBuf,
    lock_path: PathBuf,
    lock: Option<File>,
}

impl StagingDir {
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn release(&mut self) {
        if self.path.exists() {
            let _ = make_writable(&self.path);
            let _ = fs::remove_dir_all(&self.path);
        }
        if let Some(lock) = self.lock.take() {
            drop(lock);
            let _ = fs::remove_file(&self.lock_path);
        }
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        self.release();
    }
}

/// A directory of durable snapshots.
#[derive(Debug, Clone)]
pub struct DurableSnapshotStore {
    root: PathBuf,
}

impl DurableSnapshotStore {
    /// Open (creating if needed) the store at `root`.
    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        fs::create_dir_all(root.join(STAGING_DIR))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn snapshot_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    fn record_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}{RECORD_SUFFIX}"))
    }

    fn lease_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}{LEASE_SUFFIX}"))
    }

    /// A fresh staging directory on the store's filesystem.
    pub fn staging_dir(&self) -> io::Result<StagingDir> {
        let staging = self.root.join(STAGING_DIR);
        fs::create_dir_all(&staging)?;
        let name = format!("{}-{}", std::process::id(), uuid::Uuid::now_v7().simple());
        let lock_path = staging.join(format!("{name}{STAGING_LOCK_SUFFIX}"));
        let lock = OpenOptions::new().read(true).write(true).create_new(true).open(&lock_path)?;
        lock.try_lock()
            .map_err(|err| io::Error::other(format!("locking {}: {err}", lock_path.display())))?;
        let path = staging.join(&name);
        fs::create_dir(&path)?;
        Ok(StagingDir {
            path,
            lock_path,
            lock: Some(lock),
        })
    }

    /// Remove staging directories left by processes that died before
    /// freezing or dropping them. Returns how many were removed.
    pub fn sweep_staging(&self) -> io::Result<usize> {
        let staging = self.root.join(STAGING_DIR);
        let mut removed = 0;
        for entry in fs::read_dir(&staging)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(STAGING_LOCK_SUFFIX)) else {
                continue;
            };
            let lock = match OpenOptions::new().read(true).write(true).open(entry.path()) {
                Ok(lock) => lock,
                Err(_) => continue,
            };
            if lock.try_lock().is_err() {
                continue; // its owner is alive
            }
            let dir = staging.join(stem);
            if dir.exists() {
                make_writable(&dir)?;
                fs::remove_dir_all(&dir)?;
            }
            fs::remove_file(entry.path())?;
            removed += 1;
        }
        Ok(removed)
    }

    /// Freeze `staging` into a durable snapshot (see the module docs).
    ///
    /// Freezing content that is already in the store returns the existing
    /// snapshot and discards the staged copy.
    pub fn freeze(
        &self,
        mut staging: StagingDir,
        labels: BTreeMap<String, String>,
    ) -> io::Result<DurableSnapshot> {
        if staging.path.parent() != Some(self.root.join(STAGING_DIR).as_path()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the staging directory does not belong to this store",
            ));
        }
        let (id, size_bytes) = tree_snapshot_id(&staging.path)?;
        let id_str = id.as_str().to_string();
        if let Some(existing) = self.get(&id_str)? {
            staging.release();
            return Ok(existing);
        }

        let record = DurableSnapshotRecord {
            id: id_str.clone(),
            size_bytes,
            created_at_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
            labels,
        };
        let record_tmp = self.root.join(STAGING_DIR).join(format!(
            "{}{RECORD_SUFFIX}",
            staging.path.file_name().and_then(|n| n.to_str()).unwrap_or("record")
        ));
        fs::write(
            &record_tmp,
            serde_json::to_vec_pretty(&record).map_err(io::Error::other)?,
        )?;
        fs::rename(&record_tmp, self.record_path(&id_str))?;

        let target = self.snapshot_dir(&id_str);
        match fs::rename(&staging.path, &target) {
            Ok(()) => {}
            // A concurrent freeze of the same content won the rename.
            Err(_) if target.is_dir() => {
                staging.release();
                return self.get(&id_str)?.ok_or_else(|| {
                    io::Error::other(format!("durable snapshot {id_str} vanished during freeze"))
                });
            }
            Err(err) => {
                let _ = fs::remove_file(self.record_path(&id_str));
                return Err(err);
            }
        }
        staging.release();
        Ok(DurableSnapshot {
            id,
            path: target,
            record,
        })
    }

    /// The durable snapshot `id`, if present: its directory and record
    /// exist and the record names it.
    pub fn get(&self, id: &str) -> io::Result<Option<DurableSnapshot>> {
        let path = self.snapshot_dir(id);
        if !path.is_dir() {
            return Ok(None);
        }
        let record: DurableSnapshotRecord = match fs::read(self.record_path(id)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        if record.id != id {
            return Ok(None);
        }
        let Some(root) = id.strip_prefix("ah1s:b3:") else {
            return Ok(None);
        };
        Ok(Some(DurableSnapshot {
            id: SnapshotId::from_root(root.to_string()),
            path,
            record,
        }))
    }

    /// Every durable snapshot present in the store.
    pub fn list(&self) -> io::Result<Vec<DurableSnapshot>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !name.starts_with("ah1s:") || !entry.file_type()?.is_dir() {
                continue;
            }
            if let Some(snapshot) = self.get(&name)? {
                out.push(snapshot);
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    /// Recompute the identity of snapshot `id` from its directory.
    pub fn verify(&self, id: &str) -> io::Result<bool> {
        let path = self.snapshot_dir(id);
        if !path.is_dir() {
            return Ok(false);
        }
        let (computed, _) = tree_snapshot_id(&path)?;
        Ok(computed.as_str() == id)
    }

    /// Take a shared hold on snapshot `id` for as long as the returned
    /// lease lives.
    pub fn acquire(&self, id: &str) -> io::Result<DurableSnapshotLease> {
        if self.get(id)?.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no durable snapshot {id}"),
            ));
        }
        let path = self.lease_path(id);
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        lease.try_lock_shared().map_err(|err| {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("durable snapshot {id} is being deleted: {err}"),
            )
        })?;
        // A deletion removes the lease name only while holding it
        // exclusively, which it cannot do while we hold it shared; so if the
        // snapshot is still here now, it stays.
        if !path.exists() || self.get(id)?.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("durable snapshot {id} was deleted"),
            ));
        }
        Ok(DurableSnapshotLease {
            _lease: lease,
            path,
        })
    }

    /// Delete snapshot `id` unless a lease on it is held.
    pub fn delete(&self, id: &str) -> io::Result<DeleteOutcome> {
        let dir = self.snapshot_dir(id);
        let record = self.record_path(id);
        if !dir.exists() && !record.exists() {
            return Ok(DeleteOutcome::Absent);
        }
        let lease_path = self.lease_path(id);
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lease_path)?;
        if lease.try_lock().is_err() {
            return Ok(DeleteOutcome::InUse);
        }
        if dir.exists() {
            make_writable(&dir)?;
            fs::remove_dir_all(&dir)?;
        }
        if record.exists() {
            fs::remove_file(&record)?;
        }
        // Last, while still held exclusively.
        fs::remove_file(&lease_path)?;
        drop(lease);
        Ok(DeleteOutcome::Deleted)
    }
}

/// Restore the owner's write bit on `path` and every directory/file under
/// it, so the tree can be removed.
fn make_writable(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    let mut permissions = metadata.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() | 0o200);
    }
    #[cfg(not(unix))]
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions)?;
    if metadata.is_dir() {
        for child in fs::read_dir(path)? {
            make_writable(&child?.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
