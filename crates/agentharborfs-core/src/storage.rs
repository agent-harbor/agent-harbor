// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Storage backend implementations for AgentHarborFS Core

#[cfg(unix)]
use libc;
use lru::LruCache;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::num::NonZeroUsize;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing::error;

use crate::config::BackstoreMode;
use crate::error::FsResult;
use crate::{Backstore, ContentId, FsError, types::FallocateMode, types::SnapshotId};

/// A backing-file handle suitable for FUSE passthrough (FUSE_DEV_IOC_BACKING_OPEN).
///
/// Two variants so backends can opt to share an already-cached fd
/// for read-only consumers (avoiding a per-OPEN `open(2)` syscall),
/// while still handing out a fresh `Owned` fd for write-intent
/// consumers that need exclusive access to the open-file description.
pub enum PassthroughBackingHandle {
    /// A fresh `File` owned by the caller.  Released on drop.
    Owned(File),
    /// A shared handle from the backend's handle cache.  The
    /// underlying fd is reused across concurrent passthrough opens
    /// of the same content (with the kernel internally dup'ing it
    /// at `FUSE_DEV_IOC_BACKING_OPEN` time, so subsequent file
    /// operations don't share the open-file description).
    Shared(Arc<Mutex<File>>),
}

impl PassthroughBackingHandle {
    /// Invoke a closure with a `&File` regardless of the variant.
    /// For `Shared`, takes the mutex briefly; for `Owned`, is a
    /// straight borrow.
    pub fn with_file<T>(&self, f: impl FnOnce(&File) -> T) -> T {
        match self {
            Self::Owned(file) => f(file),
            Self::Shared(handle) => {
                let file = handle.lock().unwrap();
                f(&file)
            }
        }
    }
}

pub trait StorageBackend: Send + Sync + std::any::Any {
    /// Downcast support for runtime type checks (e.g., DeviceAllocatorBackend).
    fn as_any(&self) -> &dyn std::any::Any;

    fn read(&self, id: ContentId, offset: u64, buf: &mut [u8]) -> FsResult<usize>;
    fn write(&self, id: ContentId, offset: u64, data: &[u8]) -> FsResult<usize>;
    fn truncate(&self, id: ContentId, new_len: u64) -> FsResult<()>;
    fn allocate(&self, initial: &[u8]) -> FsResult<ContentId>;
    fn clone_cow(&self, base: ContentId) -> FsResult<ContentId>;

    /// Return currently allocated content bytes when the backend maintains
    /// exact accounting. Backends without inexpensive accounting may return
    /// `None`.
    fn usage_bytes(&self) -> Option<u64> {
        None
    }

    /// Return the backend's aggregate capacity in bytes, when it enforces one.
    ///
    /// `statfs` reports this as the volume size, so a backend that returns
    /// `Some(n)` here MUST fail allocations past `n` and vice versa. Keeping
    /// both answers behind one method is what stops the advertised size and
    /// the enforced limit from drifting apart — a divergence that previously
    /// let an FSKit volume advertise 20 GB of free space while the core
    /// refused writes past 64 MiB, so `df` looked healthy while every write
    /// returned ENOSPC.
    fn capacity_bytes(&self) -> Option<u64> {
        None
    }

    /// Change the backend's aggregate capacity at runtime.
    ///
    /// Needed because a mount's real capacity is not known when the core is
    /// constructed: the FSKit adapter creates the core in `loadResource` and
    /// only then learns the block device's geometry. Backends that do not
    /// enforce a capacity return `Unsupported`.
    fn set_capacity_bytes(&self, _max_bytes: Option<u64>) -> FsResult<()> {
        Err(FsError::Unsupported)
    }

    /// Allocate a new content slot whose initial bytes are reflinked
    /// (block-cloned) from `src_path` on the host filesystem.  This is
    /// the fast path for overlay copy-up from the lower layer: when
    /// the lower layer and the backstore live on the same
    /// reflink-capable filesystem (APFS / Btrfs / XFS-with-reflink /
    /// ReFS), this is metadata-only — no byte copies.
    ///
    /// Default impl returns `Unsupported` so callers know to fall
    /// back to `allocate(read_to_end(src))`.  Backends with a
    /// path-based on-disk layout (notably `HostFsBackend`) override
    /// this to use `crate::reflink::try_reflink`.  Backends that
    /// store content in memory or in formats that can't be reflinked
    /// (in-memory, bump-allocator) inherit the default.
    fn allocate_from_reflink(&self, _src_path: &std::path::Path) -> FsResult<ContentId> {
        Err(FsError::Unsupported)
    }
    /// Make every blob written since the last call durable, so a metadata
    /// commit that follows never references content that is not on disk
    /// (`AgentHarborFS-Persistence.md` § Transactions). Backends without
    /// durable storage have nothing to do.
    fn sync_written(&self) -> FsResult<()> {
        Ok(())
    }

    fn sync(&self, _id: ContentId, _data_only: bool) -> FsResult<()> {
        Ok(())
    }
    fn fallocate(
        &self,
        _id: ContentId,
        _mode: FallocateMode,
        _offset: u64,
        _len: u64,
    ) -> FsResult<()> {
        Err(FsError::Unsupported)
    }

    fn copy_range(
        &self,
        _src: ContentId,
        _src_offset: u64,
        _dst: ContentId,
        _dst_offset: u64,
        _len: u64,
    ) -> FsResult<u64> {
        Err(FsError::Unsupported)
    }

    /// Mark content immutable so further writes are prevented.
    fn seal(&self, id: ContentId) -> FsResult<()>; // for snapshot immutability

    /// Get the physical extent for a content ID on the backing device.
    /// Returns None if the backend doesn't support physical extent mapping
    /// (e.g., in-memory backends).
    fn get_physical_extent(&self, _id: ContentId) -> Option<(u64, u64)> {
        None
    }

    /// Get the filesystem path for a content ID (if the backend stores content as files).
    /// Default returns None. Backends with file-based storage override this.
    fn get_content_path(&self, _id: ContentId) -> Option<std::path::PathBuf> {
        None
    }

    /// Open a backing fd suitable for FUSE passthrough.  Default impl
    /// opens a fresh `Owned` fd against `get_content_path`; backends
    /// with a handle cache override this to return `Shared` for the
    /// read-only case (avoiding a syscall per passthrough OPEN).
    fn open_backing_file_for_passthrough(
        &self,
        id: ContentId,
        write_intent: bool,
        append: bool,
    ) -> FsResult<PassthroughBackingHandle> {
        let path = self.get_content_path(id).ok_or(FsError::Unsupported)?;
        let mut options = OpenOptions::new();
        options.read(true);
        if write_intent {
            options.write(true);
        }
        if append {
            options.append(true);
        }
        options.open(&path).map(PassthroughBackingHandle::Owned).map_err(io_to_fs_error)
    }

    /// Seal an entire content tree (recursive sealing for snapshots). Default no-op.
    fn seal_content_tree(&self, _root_content_id: ContentId) -> FsResult<()> {
        Ok(())
    }
}

/// In-memory storage backend implementation
pub struct InMemoryBackend {
    next_id: Mutex<u64>,
    data: Mutex<HashMap<ContentId, Vec<u8>>>,
    used_bytes: Mutex<u64>,
    /// Aggregate byte ceiling, or `None` for unlimited.
    ///
    /// Behind a `Mutex` rather than a plain field because the FSKit adapter
    /// only learns the mount's real capacity after the core exists (see
    /// `StorageBackend::set_capacity_bytes`).
    max_bytes: Mutex<Option<u64>>,
    refcounts: Mutex<HashMap<ContentId, usize>>,
    sealed: Mutex<HashMap<ContentId, bool>>,
}

impl InMemoryBackend {
    const MAX_FILE_BYTES: u64 = 1 << 34; // 16 GiB safeguard for test environments

    pub fn new() -> Self {
        Self::with_capacity(None)
    }

    /// Construct an in-memory backend with an optional aggregate byte limit.
    /// The limit covers every retained content version, including COW clones.
    pub fn with_capacity(max_bytes: Option<u64>) -> Self {
        Self {
            next_id: Mutex::new(1),
            data: Mutex::new(HashMap::new()),
            used_bytes: Mutex::new(0),
            max_bytes: Mutex::new(max_bytes),
            refcounts: Mutex::new(HashMap::new()),
            sealed: Mutex::new(HashMap::new()),
        }
    }

    fn ensure_len_within_limit(len: u64) -> FsResult<()> {
        if len > Self::MAX_FILE_BYTES || len > usize::MAX as u64 {
            return Err(FsError::InvalidArgument);
        }
        Ok(())
    }

    fn get_next_id(&self) -> ContentId {
        let mut next_id = self.next_id.lock().unwrap();
        let id = ContentId::new(*next_id);
        *next_id += 1;
        id
    }

    fn reserve_growth(&self, used_bytes: &mut u64, growth: u64) -> FsResult<()> {
        let next = used_bytes.checked_add(growth).ok_or(FsError::NoSpace)?;
        if self.max_bytes.lock().unwrap().is_some_and(|limit| next > limit) {
            return Err(FsError::NoSpace);
        }
        *used_bytes = next;
        Ok(())
    }

    fn increment_refcount(&self, id: ContentId) {
        let mut refcounts = self.refcounts.lock().unwrap();
        *refcounts.entry(id).or_insert(0) += 1;
    }

    /// Drop one reference, freeing the content when the last one goes.
    ///
    /// UNCALLED — and this is NOT the reclamation path. Do not wire it into
    /// `unlink` to "fix" growing memory use.
    ///
    /// AgentHarborFS's storage layer is deliberately log-structured and GC-free,
    /// modelled on NILFS2 with the segment cleaner, the DAT and the segment
    /// usage file all removed (see specs/AgentHarborFS/
    /// AgentHarborFS-Backing-Storage-Lifecycle.md §2). Content surviving an unlink is
    /// the intended behaviour: snapshots and branches retain history, and a
    /// bump allocator is only sound because individual objects are never
    /// freed. Reclamation happens in BULK, when a whole branch is discarded —
    /// which is also why omitting per-block liveness tracking buys AgentHarborFS one
    /// fewer indirection per read than NILFS2 needs.
    ///
    /// Two independent reasons this function is not that mechanism:
    ///
    ///   * Per-file frees would reintroduce exactly the per-block liveness
    ///     tracking the design deletes.
    ///   * It would be unsound today regardless. `allocate` and `clone_cow` are
    ///     the only callers of `increment_refcount`, while
    ///     `FsCore::clone_node_cow_recursive` — how branch and snapshot
    ///     creation duplicate a file — builds a fresh
    ///     `StreamState::shared(content_id, ..)` without telling the backend.
    ///     Two branches then share one `ContentId` at refcount 1, so deleting
    ///     in either would free content the other is still reading.
    ///
    /// Bulk discard exists for persistent stores: `FsCore::branch_delete`
    /// and `snapshot_delete` remove the blobs no remaining branch or
    /// snapshot references (specs/AgentHarborFS/AgentHarborFS-Persistence.md
    /// § Reclaiming space). Scratch cores, this backend included, still
    /// reclaim nothing; tracked as M7 in
    /// milestones/AgentHarborFS/Adapter-Thinning.milestones.org.
    #[allow(dead_code)]
    fn decrement_refcount(&self, id: ContentId) {
        let mut refcounts = self.refcounts.lock().unwrap();
        if let Some(count) = refcounts.get_mut(&id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                refcounts.remove(&id);
                let mut data = self.data.lock().unwrap();
                if let Some(content) = data.remove(&id) {
                    let mut used_bytes = self.used_bytes.lock().unwrap();
                    *used_bytes = used_bytes.saturating_sub(content.len() as u64);
                }
                let mut sealed = self.sealed.lock().unwrap();
                sealed.remove(&id);
            }
        }
    }
}

impl StorageBackend for InMemoryBackend {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn capacity_bytes(&self) -> Option<u64> {
        *self.max_bytes.lock().unwrap()
    }

    /// Lowering the ceiling below current usage is accepted: it stops further
    /// growth without invalidating content that is already allocated and
    /// referenced. Rejecting it would leave the caller no way to shrink a
    /// volume at all, and discarding live content to fit would be data loss.
    fn set_capacity_bytes(&self, max_bytes: Option<u64>) -> FsResult<()> {
        *self.max_bytes.lock().unwrap() = max_bytes;
        Ok(())
    }

    fn read(&self, id: ContentId, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let data = self.data.lock().unwrap();
        let content = data.get(&id).ok_or(FsError::NotFound)?;

        let start = offset as usize;
        if start >= content.len() {
            return Ok(0);
        }

        let end = std::cmp::min(start + buf.len(), content.len());
        let bytes_to_copy = end - start;
        buf[..bytes_to_copy].copy_from_slice(&content[start..end]);
        Ok(bytes_to_copy)
    }

    fn write(&self, id: ContentId, offset: u64, data: &[u8]) -> FsResult<usize> {
        let mut storage_data = self.data.lock().unwrap();
        let content = storage_data.get_mut(&id).ok_or(FsError::NotFound)?;

        Self::ensure_len_within_limit(offset)?;
        let start = offset as usize;
        let end_u64 = offset.saturating_add(data.len() as u64);
        Self::ensure_len_within_limit(end_u64)?;
        let end = end_u64 as usize;

        // Extend the content if necessary
        if end > content.len() {
            let growth = (end - content.len()) as u64;
            let mut used_bytes = self.used_bytes.lock().unwrap();
            self.reserve_growth(&mut used_bytes, growth)?;
            content.resize(end, 0);
        }

        content[start..end].copy_from_slice(data);
        Ok(data.len())
    }

    fn truncate(&self, id: ContentId, new_len: u64) -> FsResult<()> {
        Self::ensure_len_within_limit(new_len)?;
        let mut data = self.data.lock().unwrap();
        let content = data.get_mut(&id).ok_or(FsError::NotFound)?;
        let old_len = content.len() as u64;
        let mut used_bytes = self.used_bytes.lock().unwrap();
        if new_len > old_len {
            self.reserve_growth(&mut used_bytes, new_len - old_len)?;
        } else {
            *used_bytes = used_bytes.saturating_sub(old_len - new_len);
        }
        content.resize(new_len as usize, 0);
        Ok(())
    }

    fn allocate(&self, initial: &[u8]) -> FsResult<ContentId> {
        Self::ensure_len_within_limit(initial.len() as u64)?;
        let id = self.get_next_id();
        let mut data = self.data.lock().unwrap();
        let mut used_bytes = self.used_bytes.lock().unwrap();
        self.reserve_growth(&mut used_bytes, initial.len() as u64)?;
        data.insert(id, initial.to_vec());
        drop(used_bytes);
        drop(data);
        self.increment_refcount(id);
        Ok(id)
    }

    fn clone_cow(&self, base: ContentId) -> FsResult<ContentId> {
        let base_content = {
            let data = self.data.lock().unwrap();
            data.get(&base).ok_or(FsError::NotFound)?.clone()
        };
        let id = self.get_next_id();
        let mut data_mut = self.data.lock().unwrap();
        let mut used_bytes = self.used_bytes.lock().unwrap();
        self.reserve_growth(&mut used_bytes, base_content.len() as u64)?;
        data_mut.insert(id, base_content);
        drop(used_bytes);
        drop(data_mut);
        self.increment_refcount(id);
        Ok(id)
    }

    fn usage_bytes(&self) -> Option<u64> {
        Some(*self.used_bytes.lock().unwrap())
    }

    fn fallocate(&self, id: ContentId, mode: FallocateMode, offset: u64, len: u64) -> FsResult<()> {
        let mut data = self.data.lock().unwrap();
        let content = data.get_mut(&id).ok_or(FsError::NotFound)?;
        match mode {
            FallocateMode::Allocate => {
                let end = offset.checked_add(len).ok_or(FsError::InvalidArgument)? as usize;
                if end > content.len() {
                    Self::ensure_len_within_limit(end as u64)?;
                    let growth = (end - content.len()) as u64;
                    let mut used_bytes = self.used_bytes.lock().unwrap();
                    self.reserve_growth(&mut used_bytes, growth)?;
                    content.resize(end, 0);
                }
            }
            FallocateMode::PunchHole => {
                if len == 0 {
                    return Ok(());
                }
                let start = std::cmp::min(offset, content.len() as u64) as usize;
                let end = std::cmp::min(offset.saturating_add(len), content.len() as u64) as usize;
                if start < end {
                    content[start..end].fill(0);
                }
            }
        }
        Ok(())
    }

    fn copy_range(
        &self,
        src: ContentId,
        src_offset: u64,
        dst: ContentId,
        dst_offset: u64,
        len: u64,
    ) -> FsResult<u64> {
        if len == 0 {
            return Ok(0);
        }
        let mut data = self.data.lock().unwrap();
        let src_content = data.get(&src).ok_or(FsError::NotFound)?;
        let start = std::cmp::min(src_offset, src_content.len() as u64) as usize;
        if start >= src_content.len() {
            return Ok(0);
        }
        let available = src_content.len() - start;
        let to_copy = std::cmp::min(len as usize, available);
        let buffer = src_content[start..start + to_copy].to_vec();
        let dest_content = data.get_mut(&dst).ok_or(FsError::NotFound)?;
        let end_offset = dst_offset.checked_add(to_copy as u64).ok_or(FsError::InvalidArgument)?;
        Self::ensure_len_within_limit(end_offset)?;
        if end_offset as usize > dest_content.len() {
            let growth = end_offset - dest_content.len() as u64;
            let mut used_bytes = self.used_bytes.lock().unwrap();
            self.reserve_growth(&mut used_bytes, growth)?;
            dest_content.resize(end_offset as usize, 0);
        }
        let start_dst = dst_offset as usize;
        dest_content[start_dst..start_dst + to_copy].copy_from_slice(&buffer);
        Ok(to_copy as u64)
    }

    fn seal(&self, id: ContentId) -> FsResult<()> {
        let data = self.data.lock().unwrap();
        if !data.contains_key(&id) {
            return Err(FsError::NotFound);
        }

        let mut sealed = self.sealed.lock().unwrap();
        sealed.insert(id, true);
        Ok(())
    }
}

impl Default for InMemoryBackend {
    fn default() -> Self {
        Self::new()
    }
}

// FaultInjectingBackend has been removed.
// For fault injection in tests, use crate::testing::mock_storage::MockStorageBackend instead.

/// In-memory backstore implementation
pub struct InMemoryBackstore;

impl InMemoryBackstore {
    pub fn new() -> Self {
        Self
    }
}

impl Backstore for InMemoryBackstore {
    fn supports_native_snapshots(&self) -> bool {
        false
    }

    fn snapshot_native(&self, _snapshot_name: &str) -> FsResult<()> {
        Err(FsError::Unsupported)
    }

    fn supports_native_reflink(&self) -> bool {
        false
    }

    fn reflink(&self, _from_path: &Path, _to_path: &Path) -> FsResult<()> {
        Err(FsError::Unsupported)
    }

    fn root_path(&self) -> std::path::PathBuf {
        std::path::PathBuf::new() // No physical path for in-memory
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn snapshot_clonefile_materialize(
        &self,
        _snapshot_id: SnapshotId,
        _upper_files: &[(std::path::PathBuf, std::path::PathBuf)],
    ) -> FsResult<()> {
        // In-memory backstore has no filesystem to clonefile on
        Err(FsError::Unsupported)
    }

    fn create_dir(&self, _relative_path: &Path) -> FsResult<()> {
        // In-memory backstore doesn't support directory operations
        Err(FsError::Unsupported)
    }

    fn create_symlink(&self, _relative_path: &Path, _target: &Path) -> FsResult<()> {
        // In-memory backstore doesn't support symlink operations
        Err(FsError::Unsupported)
    }

    fn write_file(&self, _relative_path: &Path, _content: &[u8]) -> FsResult<()> {
        // In-memory backstore doesn't support file operations
        Err(FsError::Unsupported)
    }

    fn set_mode(&self, _relative_path: &Path, _mode: u32) -> FsResult<()> {
        // In-memory backstore doesn't support mode operations
        Err(FsError::Unsupported)
    }
}

impl Default for InMemoryBackstore {
    fn default() -> Self {
        Self::new()
    }
}

/// Host filesystem storage backend implementation
/// Default capacity of the per-backend open-file LRU.  Kept well below the
/// typical 1024 soft NOFILE so the backstore leaves headroom for the rest
/// of the daemon (Unix socket, FUSE channel, logging, etc).  Configurable
/// via `HostFsBackend::with_handle_cache_capacity` and at runtime through
/// `AGENTHARBORFS_HOSTFS_HANDLE_CACHE` for diagnostic overrides.
const DEFAULT_HOSTFS_HANDLE_CACHE_CAP: usize = 256;

/// Read the env-var override for the open-file cache capacity.  Returns
/// `None` for an unset/invalid value so callers fall back to their built-in
/// default.  An explicit "0" disables caching entirely (every I/O reopens).
fn handle_cache_cap_from_env() -> Option<usize> {
    std::env::var("AGENTHARBORFS_HOSTFS_HANDLE_CACHE")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
}

pub struct HostFsBackend {
    root: std::path::PathBuf,
    /// Blobs written since the last `sync_written`.
    written: Mutex<std::collections::HashSet<ContentId>>,
    /// Blobs handed out for writing through a passthrough descriptor since
    /// the last `sync_written`: the kernel writes them without the core
    /// seeing it.
    passthrough_written: Mutex<std::collections::HashSet<ContentId>>,
    /// Blob directories that gained an entry since the last `sync_written`.
    new_dirs: Mutex<std::collections::HashSet<std::path::PathBuf>>,
    refcounts: Mutex<HashMap<ContentId, usize>>,
    sealed: Mutex<HashMap<ContentId, bool>>,
    /// Bounded LRU of recently-touched open file handles.  Replaces the
    /// previous unbounded `HashMap<ContentId, Arc<Mutex<File>>>` whose
    /// growth was unbounded — once cargo had created ~500 k content blobs,
    /// the daemon hit EMFILE because every handle stayed open forever.
    /// `None` means caching is disabled and every I/O reopens the blob.
    file_handles: Mutex<Option<LruCache<ContentId, Arc<Mutex<File>>>>>,
}

/// Open a blob only to flush it to stable storage.
///
/// On Windows `sync_data` is `FlushFileBuffers`, which requires a handle with
/// write access: on the read-only handle `File::open` returns it fails with
/// `ERROR_ACCESS_DENIED` ("Access is denied"), which failed every commit of a
/// persistent store there, and so every snapshot of the REST server's
/// AgentHarborFS snapshot service
/// (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-flushfilebuffers>).
/// Elsewhere a read-only handle can be flushed, and a sealed blob may not be
/// writable at all, so it is opened read-only.
fn open_blob_for_flush(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        OpenOptions::new().read(true).write(true).open(path)
    }
    #[cfg(not(windows))]
    {
        File::open(path)
    }
}

impl HostFsBackend {
    /// Construct a new backend with the default handle-cache capacity
    /// (overridable via `AGENTHARBORFS_HOSTFS_HANDLE_CACHE`).
    pub fn new(root: std::path::PathBuf) -> FsResult<Self> {
        let cap = handle_cache_cap_from_env().unwrap_or(DEFAULT_HOSTFS_HANDLE_CACHE_CAP);
        Self::with_handle_cache_capacity(root, cap)
    }

    /// Construct a backend with an explicit handle-cache capacity.  `cap == 0`
    /// disables the cache; otherwise the cap is enforced by LRU eviction.
    pub fn with_handle_cache_capacity(root: std::path::PathBuf, cap: usize) -> FsResult<Self> {
        fs::create_dir_all(&root)?;
        let cache = NonZeroUsize::new(cap).map(LruCache::new);
        Ok(Self {
            root,
            written: Mutex::new(std::collections::HashSet::new()),
            passthrough_written: Mutex::new(std::collections::HashSet::new()),
            new_dirs: Mutex::new(std::collections::HashSet::new()),
            refcounts: Mutex::new(HashMap::new()),
            sealed: Mutex::new(HashMap::new()),
            file_handles: Mutex::new(cache),
        })
    }

    /// Number of cached file handles currently held open.  Test-only.
    #[cfg(test)]
    pub fn cached_handle_count(&self) -> usize {
        self.file_handles.lock().unwrap().as_ref().map(|c| c.len()).unwrap_or(0)
    }

    /// Reserve a new blob: a name no blob has ever had in this backstore,
    /// in any process (AgentHarborFS-Persistence.md § The store). The file
    /// is created with `create_new`, so an existing blob — one a previous
    /// process wrote, which a restarted host must keep reading — is never
    /// opened, truncated or overwritten; a name collision just draws again.
    fn reserve_blob(&self) -> FsResult<(ContentId, std::path::PathBuf, File)> {
        loop {
            let id = ContentId::new(crate::types::unique_random_u64());
            if id.0 == 0 {
                continue;
            }
            let path = self.content_path(id);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            match OpenOptions::new().read(true).write(true).create_new(true).open(&path) {
                Ok(file) => {
                    if let Some(parent) = path.parent() {
                        self.new_dirs.lock().unwrap().insert(parent.to_path_buf());
                    }
                    self.mark_written(id);
                    return Ok((id, path, file));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(io_to_fs_error(e)),
            }
        }
    }

    fn mark_written(&self, id: ContentId) {
        self.written.lock().unwrap().insert(id);
    }

    /// Every blob in the backstore, by id.
    pub(crate) fn blob_ids(&self) -> FsResult<Vec<ContentId>> {
        let mut ids = Vec::new();
        let blobs = self.root.join("blobs");
        let shards = match fs::read_dir(&blobs) {
            Ok(shards) => shards,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ids),
            Err(e) => return Err(e.into()),
        };
        for shard in shards {
            let shard = shard?;
            if !shard.file_type()?.is_dir() {
                continue;
            }
            for entry in fs::read_dir(shard.path())? {
                let name = entry?.file_name();
                if let Some(id) = name.to_str().and_then(|n| u64::from_str_radix(n, 16).ok()) {
                    ids.push(ContentId::new(id));
                }
            }
        }
        Ok(ids)
    }

    /// Remove a blob nothing references any more.
    pub(crate) fn remove_blob(&self, id: ContentId) -> FsResult<()> {
        if let Some(cache) = self.file_handles.lock().unwrap().as_mut() {
            cache.pop(&id);
        }
        match fs::remove_file(self.content_path(id)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// The length of a blob on disk.
    pub(crate) fn blob_len(&self, id: ContentId) -> Option<u64> {
        fs::metadata(self.content_path(id)).ok().map(|m| m.len())
    }

    /// Blobs live under `blobs/`, apart from everything else a backstore
    /// root may hold (the path-mirrored upper, [`path_mirrored_upper`];
    /// a store's metadata), and are fanned out by their first byte.
    fn content_path(&self, id: ContentId) -> std::path::PathBuf {
        let name = format!("{:016x}", id.0);
        self.root.join("blobs").join(&name[..2]).join(name)
    }

    fn insert_handle(&self, id: ContentId, file: File) -> Arc<Mutex<File>> {
        let arc = Arc::new(Mutex::new(file));
        let mut guard = self.file_handles.lock().unwrap();
        if let Some(cache) = guard.as_mut() {
            // `put` returns the evicted Arc (if any); dropping it here
            // closes the displaced file once the last external reference
            // (held by a concurrent I/O) is also released.
            let _evicted = cache.put(id, arc.clone());
        }
        arc
    }

    fn get_or_open_handle(&self, id: ContentId) -> FsResult<Arc<Mutex<File>>> {
        // Hot path: look up an existing cached handle and bump it to MRU.
        {
            let mut guard = self.file_handles.lock().unwrap();
            if let Some(cache) = guard.as_mut() {
                if let Some(handle) = cache.get(&id) {
                    return Ok(handle.clone());
                }
            }
        }

        // Cold path: open the file outside the cache lock so concurrent
        // openers of different blobs aren't serialized on syscalls.
        let path = self.content_path(id);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(false)
            .open(&path)
            .map_err(io_to_fs_error)?;
        let arc = Arc::new(Mutex::new(file));

        let mut guard = self.file_handles.lock().unwrap();
        if let Some(cache) = guard.as_mut() {
            // A concurrent opener may have populated this entry while we
            // were syscall-ing.  Prefer the existing one and let our local
            // file drop (its destructor closes the fd).
            if let Some(existing) = cache.get(&id) {
                return Ok(existing.clone());
            }
            let _evicted = cache.put(id, arc.clone());
        }
        Ok(arc)
    }

    fn punch_hole(&self, file: &mut File, offset: u64, len: u64) -> FsResult<()> {
        if len == 0 {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        {
            let res = unsafe {
                libc::fallocate64(
                    file.as_raw_fd(),
                    libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
                    offset as libc::off64_t,
                    len as libc::off64_t,
                )
            };
            if res == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EOPNOTSUPP)
                && err.raw_os_error() != Some(libc::ENOSYS)
            {
                return Err(err.into());
            }
        }
        self.zero_fill_range(file, offset, len)
    }

    fn zero_fill_range(&self, file: &mut File, offset: u64, len: u64) -> FsResult<()> {
        if len == 0 {
            return Ok(());
        }
        let file_len = file.metadata()?.len();
        if offset >= file_len {
            return Ok(());
        }
        let end = std::cmp::min(offset.saturating_add(len), file_len);
        file.seek(SeekFrom::Start(offset))?;
        let mut remaining = end - offset;
        let buffer = vec![0u8; 1 << 16];
        while remaining > 0 {
            let chunk = std::cmp::min(remaining, buffer.len() as u64);
            file.write_all(&buffer[..chunk as usize])?;
            remaining -= chunk;
        }
        Ok(())
    }

    fn copy_between_files(
        &self,
        src: &mut File,
        src_offset: u64,
        dst: &mut File,
        dst_offset: u64,
        len: u64,
    ) -> FsResult<u64> {
        #[cfg(target_os = "linux")]
        {
            let mut total = 0u64;
            let mut remaining = len;
            let mut src_off = src_offset as libc::off64_t;
            let mut dst_off = dst_offset as libc::off64_t;
            while remaining > 0 {
                let chunk = std::cmp::min(remaining, usize::MAX as u64);
                let copied = unsafe {
                    libc::copy_file_range(
                        src.as_raw_fd(),
                        &mut src_off,
                        dst.as_raw_fd(),
                        &mut dst_off,
                        chunk as libc::size_t,
                        0,
                    )
                };
                if copied == -1 {
                    let err = io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::ENOSYS)
                        || err.raw_os_error() == Some(libc::EOPNOTSUPP)
                        || err.raw_os_error() == Some(libc::EINVAL)
                        || err.raw_os_error() == Some(libc::EXDEV)
                    {
                        total = 0;
                        break;
                    }
                    return Err(err.into());
                }
                if copied == 0 {
                    break;
                }
                remaining -= copied as u64;
                total += copied as u64;
            }
            if total > 0 || remaining == 0 {
                return Ok(total);
            }
        }
        self.copy_via_buffer(src, src_offset, dst, dst_offset, len)
    }

    fn copy_via_buffer(
        &self,
        src: &mut File,
        src_offset: u64,
        dst: &mut File,
        dst_offset: u64,
        len: u64,
    ) -> FsResult<u64> {
        let mut remaining = len;
        let mut total = 0u64;
        let mut buffer = vec![0u8; 1 << 16];
        let mut current_src = src_offset;
        let mut current_dst = dst_offset;
        while remaining > 0 {
            src.seek(SeekFrom::Start(current_src))?;
            let chunk = std::cmp::min(remaining, buffer.len() as u64);
            let read = src.read(&mut buffer[..chunk as usize])?;
            if read == 0 {
                break;
            }
            dst.seek(SeekFrom::Start(current_dst))?;
            dst.write_all(&buffer[..read])?;
            remaining -= read as u64;
            total += read as u64;
            current_src += read as u64;
            current_dst += read as u64;
        }
        Ok(total)
    }

    fn copy_within_file(
        &self,
        file: &mut File,
        src_offset: u64,
        dst_offset: u64,
        len: u64,
    ) -> FsResult<u64> {
        if len == 0 {
            return Ok(0);
        }
        let mut buffer = vec![0u8; 1 << 16];
        let mut remaining = len;
        let mut total = 0u64;
        let mut current_src = src_offset;
        let mut current_dst = dst_offset;
        while remaining > 0 {
            file.seek(SeekFrom::Start(current_src))?;
            let chunk = std::cmp::min(remaining, buffer.len() as u64);
            let read = file.read(&mut buffer[..chunk as usize])?;
            if read == 0 {
                break;
            }
            file.seek(SeekFrom::Start(current_dst))?;
            file.write_all(&buffer[..read])?;
            remaining -= read as u64;
            total += read as u64;
            current_src += read as u64;
            current_dst += read as u64;
        }
        Ok(total)
    }
}

impl StorageBackend for HostFsBackend {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn get_content_path(&self, id: ContentId) -> Option<std::path::PathBuf> {
        Some(self.content_path(id))
    }

    fn open_backing_file_for_passthrough(
        &self,
        id: ContentId,
        write_intent: bool,
        append: bool,
    ) -> FsResult<PassthroughBackingHandle> {
        // Writers and append-mode openers always get a fresh fd: each
        // FUSE passthrough OPEN expects an open-file description with
        // its own seek pointer, and `append` semantics in particular
        // require an O_APPEND fd the LRU cache (opened R+W without
        // O_APPEND) can't represent.
        if write_intent || append {
            self.passthrough_written.lock().unwrap().insert(id);
            let path = self.content_path(id);
            let mut options = OpenOptions::new();
            options.read(true);
            options.write(true);
            if append {
                options.append(true);
            }
            return options
                .open(&path)
                .map(PassthroughBackingHandle::Owned)
                .map_err(io_to_fs_error);
        }
        // Read-only path can ride the LRU handle cache.  The kernel
        // dup's the fd internally at FUSE_DEV_IOC_BACKING_OPEN time
        // so sharing the cached fd across concurrent passthrough
        // opens is safe.
        self.get_or_open_handle(id).map(PassthroughBackingHandle::Shared)
    }

    fn read(&self, id: ContentId, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let handle = self.get_or_open_handle(id)?;
        let mut file = handle.lock().unwrap();
        file.seek(SeekFrom::Start(offset))?;
        let n = file.read(buf)?;
        Ok(n)
    }

    fn write(&self, id: ContentId, offset: u64, data: &[u8]) -> FsResult<usize> {
        self.mark_written(id);
        let handle = self.get_or_open_handle(id)?;
        let mut file = handle.lock().unwrap();
        file.seek(SeekFrom::Start(offset))?;
        if let Err(err) = file.write_all(data) {
            error!(
                target: "agentharborfs::storage",
                ?id,
                offset,
                size = data.len(),
                %err,
                "HostFsBackend write failed"
            );
            return Err(err.into());
        }
        Ok(data.len())
    }

    fn sync(&self, id: ContentId, data_only: bool) -> FsResult<()> {
        let handle = self.get_or_open_handle(id)?;
        let file = handle.lock().unwrap();
        if data_only {
            file.sync_data()?;
        } else {
            file.sync_all()?;
        }
        Ok(())
    }

    fn truncate(&self, id: ContentId, new_len: u64) -> FsResult<()> {
        self.mark_written(id);
        let handle = self.get_or_open_handle(id)?;
        let file = handle.lock().unwrap();
        file.set_len(new_len)?;
        Ok(())
    }

    fn sync_written(&self) -> FsResult<()> {
        let written: Vec<ContentId> = {
            let mut set = self.written.lock().unwrap();
            set.drain().collect()
        };
        // Drained like `written`: a passthrough blob is flushed by the first
        // commit after it was handed out. Later kernel writes through a
        // descriptor that stays open are flushed by an `fsync` on it; their
        // size is taken from the blob on recovery either way.
        let passthrough: Vec<ContentId> =
            self.passthrough_written.lock().unwrap().drain().collect();
        for id in written.iter().chain(passthrough.iter()) {
            match open_blob_for_flush(&self.content_path(*id)) {
                Ok(file) => file.sync_data()?,
                // Removed since (a clone replaced it): nothing to flush.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        let dirs: Vec<std::path::PathBuf> = self.new_dirs.lock().unwrap().drain().collect();
        for dir in dirs {
            // A new file is durable only once its directory entry is.
            #[cfg(unix)]
            File::open(&dir)?.sync_all()?;
            #[cfg(not(unix))]
            let _ = dir;
        }
        #[cfg(unix)]
        File::open(self.root.join("blobs")).and_then(|f| f.sync_all()).or_else(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(e)
            }
        })?;
        Ok(())
    }

    fn allocate(&self, initial: &[u8]) -> FsResult<ContentId> {
        let (id, _path, file) = self.reserve_blob()?;
        let handle = self.insert_handle(id, file);
        {
            let mut guard = handle.lock().unwrap();
            guard.write_all(initial)?;
            guard.flush()?;
        }

        // Initialize refcount
        let mut refcounts = self.refcounts.lock().unwrap();
        refcounts.insert(id, 1);

        Ok(id)
    }

    fn allocate_from_reflink(&self, src_path: &std::path::Path) -> FsResult<ContentId> {
        // Allocate the content id and compute the target path inside
        // the backstore.  `crate::reflink::try_reflink` either creates
        // the destination via FSCTL_DUPLICATE_EXTENTS_TO_FILE (ReFS),
        // `clonefile(2)` (APFS), or FICLONE ioctl (Btrfs/XFS).  All
        // three are metadata-only — no byte copy from src to dst.
        let (id, dst_path, placeholder) = self.reserve_blob()?;
        drop(placeholder);
        match crate::reflink::try_reflink(src_path, &dst_path) {
            Ok(()) => {
                // Refcount setup is the same as the byte-copy path.
                let mut refcounts = self.refcounts.lock().unwrap();
                refcounts.insert(id, 1);
                Ok(id)
            }
            Err(error) => {
                // The caller falls back to read_to_end + allocate, under a
                // name of its own, so release the reserved one whatever the
                // failure. An I/O error (the source not opening, say) used to
                // keep it: an empty blob nothing referenced, which outlived
                // the branch that copied the file up and stayed until the
                // store was next opened and swept.
                let _ = fs::remove_file(&dst_path);
                match error {
                    crate::reflink::ReflinkError::Io(e) => Err(FsError::Io(e)),
                    _ => Err(FsError::Unsupported),
                }
            }
        }
    }

    fn clone_cow(&self, base: ContentId) -> FsResult<ContentId> {
        // For copy-on-write, we can use reflink if available, otherwise copy
        let base_path = self.content_path(base);
        let (new_id, new_path, placeholder) = self.reserve_blob()?;
        drop(placeholder);

        // Try reflink first, fall back to copy
        if self.reflink(&base_path, &new_path).is_err() {
            fs::copy(&base_path, &new_path)?;
        }

        // Initialize refcount
        let mut refcounts = self.refcounts.lock().unwrap();
        refcounts.insert(new_id, 1);

        Ok(new_id)
    }

    fn fallocate(&self, id: ContentId, mode: FallocateMode, offset: u64, len: u64) -> FsResult<()> {
        self.mark_written(id);
        let handle = self.get_or_open_handle(id)?;
        let mut file = handle.lock().unwrap();
        match mode {
            FallocateMode::Allocate => {
                let target = offset.checked_add(len).ok_or(FsError::InvalidArgument)?;
                let current = file.metadata()?.len();
                if target > current {
                    file.set_len(target)?;
                }
            }
            FallocateMode::PunchHole => {
                self.punch_hole(&mut file, offset, len)?;
            }
        }
        Ok(())
    }

    fn copy_range(
        &self,
        src: ContentId,
        src_offset: u64,
        dst: ContentId,
        dst_offset: u64,
        len: u64,
    ) -> FsResult<u64> {
        if len == 0 {
            return Ok(0);
        }
        self.mark_written(dst);
        if src == dst {
            let handle = self.get_or_open_handle(src)?;
            let mut file = handle.lock().unwrap();
            return self.copy_within_file(&mut file, src_offset, dst_offset, len);
        }
        let src_handle = self.get_or_open_handle(src)?;
        let dst_handle = self.get_or_open_handle(dst)?;
        let mut src_file = src_handle.lock().unwrap();
        let mut dst_file = dst_handle.lock().unwrap();
        self.copy_between_files(&mut src_file, src_offset, &mut dst_file, dst_offset, len)
    }

    fn seal(&self, id: ContentId) -> FsResult<()> {
        let mut sealed = self.sealed.lock().unwrap();
        sealed.insert(id, true);
        Ok(())
    }
}

impl HostFsBackend {
    fn reflink(&self, from_path: &Path, to_path: &Path) -> FsResult<()> {
        // Simple copy for now - in real implementation would use platform-specific reflink
        fs::copy(from_path, to_path)?;
        Ok(())
    }
}

fn io_to_fs_error(err: io::Error) -> FsError {
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        match code {
            libc::EMFILE | libc::ENFILE => return FsError::TooManyOpenFiles,
            libc::ENOSPC => return FsError::NoSpace,
            libc::EACCES => return FsError::AccessDenied,
            _ => {}
        }
    }
    match err.kind() {
        io::ErrorKind::PermissionDenied => FsError::AccessDenied,
        _ => err.into(),
    }
}

/// Host filesystem backstore implementation
pub struct HostFsBackstore {
    /// The path-mirrored upper: copied-up files at their workspace paths.
    root: std::path::PathBuf,
    /// The directory that holds the upper, the content blobs (`blobs/`) and
    /// materialized snapshots (`snapshots/`) side by side. Equal to `root`
    /// for a backstore made with [`Self::new`], which keeps everything in
    /// one directory.
    store_root: std::path::PathBuf,
    prefer_native_snapshots: bool,
}

impl HostFsBackstore {
    /// A backstore whose upper, snapshots and (when a [`HostFsBackend`]
    /// shares the directory) content blobs are all under `root`. A core's
    /// backstore is made with [`Self::in_store`] instead, which keeps the
    /// upper apart from the rest.
    pub fn new(root: std::path::PathBuf, prefer_native_snapshots: bool) -> FsResult<Self> {
        // Create the root directory if it doesn't exist
        std::fs::create_dir_all(&root)?;
        Ok(Self {
            store_root: root.clone(),
            root,
            prefer_native_snapshots,
        })
    }

    /// The backstore of a core whose storage root is `store_root`: its
    /// upper is [`path_mirrored_upper`]`(store_root)`, its materialized
    /// snapshots are under `store_root/snapshots`, beside the content blobs
    /// a [`HostFsBackend`] keeps under `store_root/blobs`, so neither ever
    /// appears in the upper, which a branch lists.
    pub fn in_store(
        store_root: std::path::PathBuf,
        prefer_native_snapshots: bool,
    ) -> FsResult<Self> {
        let root = path_mirrored_upper(&store_root);
        std::fs::create_dir_all(&root)?;
        Ok(Self {
            root,
            store_root,
            prefer_native_snapshots,
        })
    }

    /// Detect if the underlying filesystem supports atomic, per-directory
    /// native snapshots that `snapshot_native` could materialize.
    ///
    /// HostFs has no real `snapshot_native` implementation (see below), so
    /// regardless of how the host process configures `prefer_native_snapshots`
    /// this MUST report false.  Returning true here would route
    /// `FsCore::snapshot_create_for_branch` to the stub `snapshot_native`
    /// call below, which returns `FsError::Unsupported` and aborts the
    /// snapshot.  That regression is what broke every WinFsp/FUSE host
    /// `prepare_writable_workspace` round-trip — the host defaults set
    /// `prefer_native_snapshots: true` to OPT IN to native delegation when
    /// it lands, not to lie about whether the filesystem can do it today.
    ///
    /// When a future change adds real per-platform detection (APFS, ZFS,
    /// Btrfs, ReFS block-clone-of-tree) plus a working `snapshot_native`,
    /// both gates can flip together.
    fn detect_native_snapshots(&self) -> bool {
        false
    }
}

impl Backstore for HostFsBackstore {
    fn supports_native_snapshots(&self) -> bool {
        self.prefer_native_snapshots && self.detect_native_snapshots()
    }

    fn snapshot_native(&self, _snapshot_name: &str) -> FsResult<()> {
        // No native-snapshot path is wired up yet — see `detect_native_snapshots`
        // above.  `FsCore::snapshot_create_for_branch` is gated by
        // `supports_native_snapshots()` (false here), so this branch is
        // unreachable in production; it stays as a deliberate fail-fast in
        // case the gate is ever bypassed.
        Err(FsError::Unsupported)
    }

    fn supports_native_reflink(&self) -> bool {
        // Delegate to the shared, cached capability probe in
        // `crate::reflink`.  The first call per backstore root runs
        // a one-shot probe (and on Windows, a cheap
        // GetVolumeInformationW check); subsequent calls hit the
        // process-lifetime cache.  Spec: `MaterializationMode::Eager`
        // in `specs/AgentHarborFS/AgentHarborFS-Core.md`.
        crate::reflink::supports_reflink_cached(&self.root)
    }

    fn reflink(&self, from_path: &Path, to_path: &Path) -> FsResult<()> {
        // Ensure parent directory exists — `try_reflink` requires
        // the destination's parent to be present on every platform.
        if let Some(parent) = to_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        match crate::reflink::try_reflink(from_path, to_path) {
            Ok(()) => Ok(()),
            // Fall back to a plain byte-copy for both "filesystem
            // doesn't support reflink at all" and "this specific
            // file is ineligible".  Matches prior behavior where
            // non-macOS platforms unconditionally fell back.
            Err(crate::reflink::ReflinkError::Unsupported)
            | Err(crate::reflink::ReflinkError::NotEligible(_)) => {
                std::fs::copy(from_path, to_path)?;
                Ok(())
            }
            Err(crate::reflink::ReflinkError::Io(e)) => {
                if let Some(code) = e.raw_os_error() {
                    #[cfg(unix)]
                    {
                        match code {
                            libc::ENOENT => return Err(FsError::NotFound),
                            libc::EEXIST => return Err(FsError::AlreadyExists),
                            _ => {}
                        }
                    }
                    let _ = code;
                }
                Err(FsError::Io(e))
            }
        }
    }

    fn root_path(&self) -> std::path::PathBuf {
        self.root.clone()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn snapshot_clonefile_materialize(
        &self,
        snapshot_id: SnapshotId,
        upper_files: &[(std::path::PathBuf, std::path::PathBuf)],
    ) -> FsResult<()> {
        // Keyed by the snapshot ID, never the caller-supplied name: see the
        // `Backstore::snapshot_clonefile_materialize` doc comment for why.
        let snapshot_dir = self.store_root.join("snapshots").join(snapshot_id.to_string());
        std::fs::create_dir_all(&snapshot_dir)?;

        // For each upper file, create a clonefile copy
        for (upper_path, _overlay_path) in upper_files {
            if upper_path.exists() {
                // Calculate relative path from the store root: the files are
                // the core's content blobs (`<store root>/blobs/...`), beside
                // the upper rather than in it.
                let relative_path = upper_path
                    .strip_prefix(&self.store_root)
                    .map_err(|_| FsError::InvalidArgument)?;

                // Create destination path in snapshot directory
                let snapshot_path = snapshot_dir.join(relative_path);

                // Ensure parent directories exist
                if let Some(parent) = snapshot_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }

                // Use reflink if supported, otherwise copy
                if self.supports_native_reflink() {
                    self.reflink(upper_path, &snapshot_path)?;
                } else {
                    fs::copy(upper_path, &snapshot_path)?;
                }
            }
        }

        Ok(())
    }

    fn create_dir(&self, relative_path: &Path) -> FsResult<()> {
        let abs_path = self.root.join(relative_path);
        std::fs::create_dir_all(&abs_path)?;
        Ok(())
    }

    fn create_symlink(&self, relative_path: &Path, target: &Path) -> FsResult<()> {
        let abs_path = self.root.join(relative_path);

        // Ensure parent directories exist
        if let Some(parent) = abs_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, &abs_path)?;
        }

        #[cfg(windows)]
        {
            // On Windows, determine if target is a directory for the appropriate symlink type
            if target.is_dir() {
                std::os::windows::fs::symlink_dir(target, &abs_path)?;
            } else {
                std::os::windows::fs::symlink_file(target, &abs_path)?;
            }
        }

        Ok(())
    }

    fn write_file(&self, relative_path: &Path, content: &[u8]) -> FsResult<()> {
        let abs_path = self.root.join(relative_path);

        // Ensure parent directories exist
        if let Some(parent) = abs_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        std::fs::write(&abs_path, content)?;
        Ok(())
    }

    fn set_mode(&self, relative_path: &Path, mode: u32) -> FsResult<()> {
        #[cfg(unix)]
        {
            let abs_path = self.root.join(relative_path);
            use std::os::unix::fs::PermissionsExt;
            let permissions = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&abs_path, permissions)?;
        }

        #[cfg(not(unix))]
        {
            // On non-Unix systems, we can only set readonly status
            let _ = (relative_path, mode);
            // No-op for now; Windows ACL handling would go here
        }

        Ok(())
    }
}

/// The path-mirrored upper of a core whose backstore root is `root`
/// (`BackstoreMode::HostFs` and `BackstoreMode::Persistent`): the directory
/// that holds copied-up files at their workspace paths, and that a process
/// outside the core names as the upper (the interpose shim's
/// `AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT`, the Linux sandbox's bind).
///
/// It is a subdirectory, beside the content blobs (`<root>/blobs`,
/// [`HostFsBackend`]), never `root` itself: a workspace path is arbitrary,
/// so an upper at `root` would list the blobs as a workspace entry and
/// mirror a workspace directory named `blobs` into the blob store
/// (`AgentHarborFS-Backing-Storage-Lifecycle.md` § 7, "Layout").
pub fn path_mirrored_upper(root: &Path) -> std::path::PathBuf {
    root.join("upper")
}

/// Create a backstore instance from configuration
pub fn create_backstore(config: &BackstoreMode) -> FsResult<Box<dyn Backstore>> {
    match config {
        BackstoreMode::InMemory => Ok(Box::new(InMemoryBackstore::new())),
        // A HostFs core and a persistent store keep file content in blobs
        // under the root; the overlay backstore (path-mirrored copy-ups)
        // lives beside them.
        BackstoreMode::Persistent { root } => {
            Ok(Box::new(HostFsBackstore::in_store(root.clone(), false)?))
        }
        BackstoreMode::HostFs {
            root,
            prefer_native_snapshots,
        } => Ok(Box::new(HostFsBackstore::in_store(
            root.clone(),
            *prefer_native_snapshots,
        )?)),
        BackstoreMode::BumpAllocator {
            device_path,
            block_size,
        } => {
            // BumpAllocator is a StorageBackend, not a Backstore.
            // It cannot be used as a Backstore directly. Return an error
            // directing the caller to use BumpAllocatorBackend via the
            // storage backend API instead.
            let _ = (device_path, block_size);
            Err(FsError::Io(std::io::Error::other(
                "BumpAllocator is a StorageBackend, not a Backstore; \
                 use BumpAllocatorBackend::new() or ::from_size() directly",
            )))
        }
        BackstoreMode::RamDisk { size_mb } => {
            // RamDisk backstore requires platform-specific provisioning that cannot
            // be performed inside agentharborfs-core:
            //   - Linux: tmpfs via `mount -t tmpfs` (requires root)
            //   - macOS: APFS ramdisk via hdiutil/diskutil (see agentharborfs-backstore-macos)
            //
            // The daemon (ah-fs-snapshots-daemon) provisions the backing storage at a
            // higher level, then passes a HostFs backstore pointing to the mount.
            // If this code path is reached, it means the caller bypassed the daemon's
            // provisioning layer.
            #[cfg(target_os = "macos")]
            {
                let _ = size_mb;
                Err(FsError::Io(std::io::Error::other(
                    "RamDisk backstore requires agentharborfs-backstore-macos; \
                     provision an APFS ramdisk at a higher level and use HostFs instead",
                )))
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = size_mb;
                Err(FsError::Io(std::io::Error::other(
                    "RamDisk backstore is not supported in agentharborfs-core directly; \
                     provision tmpfs at a higher level and use HostFs instead",
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests InMemoryBackend allocate, read, write, and truncate operations.
    #[test]
    fn test_in_memory_backend_basic() {
        let backend = InMemoryBackend::new();

        // Allocate some content
        let id = backend.allocate(b"hello world").unwrap();
        assert_eq!(
            backend.data.lock().unwrap().get(&id).unwrap().as_slice(),
            b"hello world"
        );

        // Read it back
        let mut buf = [0u8; 5];
        let n = backend.read(id, 0, &mut buf).unwrap();
        assert_eq!(n, 5);
        assert_eq!(&buf, b"hello");

        // Write to it
        let n = backend.write(id, 6, b"AgentHarborFS").unwrap();
        assert_eq!(n, 13);

        // Read the modified content
        let mut buf = [0u8; 19];
        let n = backend.read(id, 0, &mut buf).unwrap();
        assert_eq!(n, 19);
        assert_eq!(&buf, b"hello AgentHarborFS");

        // Truncate
        backend.truncate(id, 5).unwrap();
        let mut buf = [0u8; 10];
        let n = backend.read(id, 0, &mut buf).unwrap();
        assert_eq!(n, 5);
        assert_eq!(&buf[..5], b"hello");
    }

    /// Verifies copy-on-write cloning produces independent content copies.
    #[test]
    fn test_clone_cow() {
        let backend = InMemoryBackend::new();

        let id1 = backend.allocate(b"original").unwrap();
        let id2 = backend.clone_cow(id1).unwrap();

        // They should have the same content
        let mut buf1 = [0u8; 8];
        let mut buf2 = [0u8; 8];
        backend.read(id1, 0, &mut buf1).unwrap();
        backend.read(id2, 0, &mut buf2).unwrap();
        assert_eq!(&buf1, &buf2);
        assert_eq!(&buf1, b"original");

        // Modifying one shouldn't affect the other
        backend.write(id2, 0, b"modified").unwrap();

        let mut buf1 = [0u8; 8];
        let mut buf2 = [0u8; 8];
        backend.read(id1, 0, &mut buf1).unwrap();
        backend.read(id2, 0, &mut buf2).unwrap();
        assert_eq!(&buf1, b"original");
        assert_eq!(&buf2, b"modified");
    }

    /// Tests that seal marks content as immutable.
    #[test]
    fn test_seal() {
        let backend = InMemoryBackend::new();
        let id = backend.allocate(b"test").unwrap();

        // Should be able to write before sealing
        backend.write(id, 0, b"modified").unwrap();

        // Seal it
        backend.seal(id).unwrap();

        // Verify it's marked as sealed
        assert!(*backend.sealed.lock().unwrap().get(&id).unwrap());
    }

    /// Verifies reading beyond EOF returns zero bytes.
    #[test]
    fn test_read_beyond_eof() {
        let backend = InMemoryBackend::new();
        let id = backend.allocate(b"short").unwrap();

        let mut buf = [0u8; 10];
        let n = backend.read(id, 10, &mut buf).unwrap();
        assert_eq!(n, 0); // Should return 0 bytes when reading beyond EOF
    }

    // ──────────────────────────────────────────────────────────────────────
    // HostFsBackend open-fd accounting — regression tests for the unbounded
    // file-handle cache that EMFILE'd the daemon during a self-hosting
    // `just test-rust` over the FUSE adapter (~500 k content blobs, each
    // holding its own fd open in memory forever).
    // ──────────────────────────────────────────────────────────────────────

    fn temp_root() -> tempfile::TempDir {
        tempfile::Builder::new().prefix("agentharborfs-hostfs-test-").tempdir().unwrap()
    }

    #[test]
    fn hostfs_handle_cache_obeys_capacity() {
        let dir = temp_root();
        let backend =
            HostFsBackend::with_handle_cache_capacity(dir.path().to_path_buf(), 4).unwrap();

        // Allocate many more blobs than the cache can hold.  Before the
        // fix this would have left a `File` (and thus an fd) live for every
        // single content id.
        let mut ids = Vec::new();
        for i in 0..32 {
            let id = backend.allocate(format!("content-{i}").as_bytes()).unwrap();
            ids.push(id);
        }
        assert_eq!(
            backend.cached_handle_count(),
            4,
            "handle cache must be bounded; saw {} open handles",
            backend.cached_handle_count()
        );

        // Touching old blobs reopens them and evicts the oldest currently
        // cached entries; the cache stays at the configured cap.
        let mut buf = [0u8; 16];
        for id in &ids[..16] {
            let _ = backend.read(*id, 0, &mut buf).unwrap();
        }
        assert_eq!(backend.cached_handle_count(), 4);
    }

    /// A reflink that fails leaves no blob behind, whatever the failure.
    /// An I/O error (here: a source that does not exist) used to keep the
    /// name the backend had reserved for the clone, an empty blob that
    /// nothing referenced; a copy-up through an interposed session left one
    /// per file until the store was next opened and swept.
    #[test]
    fn hostfs_a_failed_reflink_leaves_no_blob() {
        let dir = temp_root();
        let backend = HostFsBackend::new(dir.path().to_path_buf()).unwrap();
        let missing = dir.path().join("no-such-source");
        assert!(backend.allocate_from_reflink(&missing).is_err());
        assert!(
            backend.blob_ids().unwrap().is_empty(),
            "a failed reflink left a blob behind"
        );
    }

    /// A HostFs core's backstore keeps the path-mirrored upper apart from the
    /// content blobs and the materialized snapshots under one root
    /// (`AgentHarborFS-Backing-Storage-Lifecycle.md` § 7, "Layout"): the
    /// upper is what a branch lists, so a blob or a snapshot under it would
    /// appear as a workspace entry (issue 2026-11-21 "a HostFs interpose
    /// branch lists the backstore's blobs directory after a hard link"). A
    /// snapshot of a blob still materializes, keyed by the blob's path
    /// under the root. Real directories; no mocks.
    #[test]
    fn hostfs_core_backstore_keeps_the_upper_apart_from_blobs_and_snapshots() {
        let dir = temp_root();
        let root = dir.path().to_path_buf();
        let backend = HostFsBackend::new(root.clone()).unwrap();
        let backstore = create_backstore(&BackstoreMode::HostFs {
            root: root.clone(),
            prefer_native_snapshots: false,
        })
        .unwrap();
        let upper = backstore.root_path();
        assert_eq!(upper, path_mirrored_upper(&root));
        assert!(upper.is_dir(), "the upper is made with the backstore");

        let id = backend.allocate(b"content").unwrap();
        let blob = backend.get_content_path(id).unwrap();
        let snapshot = SnapshotId::new();
        backstore
            .snapshot_clonefile_materialize(snapshot, &[(blob.clone(), "/f.txt".into())])
            .expect("a snapshot of a blob beside the upper materializes");

        let snapshot_dir = root.join("snapshots").join(snapshot.to_string());
        let relative = blob.strip_prefix(&root).unwrap();
        assert_eq!(
            fs::read_to_string(snapshot_dir.join(relative)).unwrap(),
            "content"
        );
        assert!(!blob.starts_with(&upper), "a blob is in the upper");
        assert!(
            !snapshot_dir.starts_with(&upper),
            "a snapshot is in the upper"
        );
        let mut top: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        top.sort();
        assert_eq!(top, ["blobs", "snapshots", "upper"]);
        assert_eq!(
            fs::read_dir(&upper).unwrap().count(),
            0,
            "the upper is empty"
        );
    }

    /// A host restarted on the same backstore root gets a fresh backend.
    /// Its new blobs must never land on an earlier process's blobs: before
    /// stable naming every backend counted from 1 and opened with
    /// `truncate`, so the restarted host overwrote the first blobs it found.
    #[test]
    fn hostfs_a_new_backend_never_overwrites_an_earlier_ones_blobs() {
        let dir = temp_root();
        let first = HostFsBackend::new(dir.path().to_path_buf()).unwrap();
        let mut earlier = Vec::new();
        for i in 0..64 {
            let content = format!("earlier-{i}");
            let id = first.allocate(content.as_bytes()).unwrap();
            let clone = first.clone_cow(id).unwrap();
            earlier.push((first.get_content_path(id).unwrap(), content.clone()));
            earlier.push((first.get_content_path(clone).unwrap(), content));
        }
        drop(first);

        let restarted = HostFsBackend::new(dir.path().to_path_buf()).unwrap();
        for i in 0..64 {
            let id = restarted.allocate(format!("later-{i}").as_bytes()).unwrap();
            restarted.clone_cow(id).unwrap();
        }
        for (path, content) in &earlier {
            assert_eq!(
                fs::read_to_string(path).unwrap(),
                *content,
                "{} was overwritten",
                path.display()
            );
        }
        // Blobs are kept apart from anything else under the root.
        let top: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(top, vec!["blobs".to_string()]);
    }

    #[test]
    fn hostfs_handle_cache_zero_disables_cache() {
        let dir = temp_root();
        let backend =
            HostFsBackend::with_handle_cache_capacity(dir.path().to_path_buf(), 0).unwrap();

        for i in 0..8 {
            let id = backend.allocate(format!("c-{i}").as_bytes()).unwrap();
            let mut buf = [0u8; 8];
            backend.read(id, 0, &mut buf).unwrap();
        }
        assert_eq!(
            backend.cached_handle_count(),
            0,
            "cap=0 means no caching; every I/O reopens"
        );
    }

    #[test]
    fn hostfs_concurrent_writers_do_not_break_cache_invariant() {
        use std::sync::Arc;
        use std::thread;

        let dir = temp_root();
        let backend = Arc::new(
            HostFsBackend::with_handle_cache_capacity(dir.path().to_path_buf(), 8).unwrap(),
        );

        // Each thread allocates many blobs and writes to them; the cache
        // must stay at or below capacity throughout.
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let backend = backend.clone();
                thread::spawn(move || {
                    for i in 0..64 {
                        let payload = format!("t{t}-i{i}").into_bytes();
                        let id = backend.allocate(&payload).unwrap();
                        let mut buf = vec![0u8; payload.len()];
                        backend.read(id, 0, &mut buf).unwrap();
                        assert_eq!(buf, payload);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }

        let final_count = backend.cached_handle_count();
        assert!(
            final_count <= 8,
            "concurrent allocators must respect cache cap (saw {final_count})"
        );
    }

    /// Verifies that file descriptors are actually released back to the
    /// kernel after eviction (this is what was leaking before — the
    /// previous HashMap held the `Arc<Mutex<File>>` forever).  We measure
    /// the process's open-fd count via /proc/self/fd, which is Linux-only.
    #[cfg(target_os = "linux")]
    #[test]
    fn hostfs_evicted_handles_release_kernel_fds() {
        let dir = temp_root();
        let backend =
            HostFsBackend::with_handle_cache_capacity(dir.path().to_path_buf(), 16).unwrap();

        fn open_fd_count() -> usize {
            std::fs::read_dir("/proc/self/fd").map(|it| it.count()).unwrap_or(0)
        }

        let baseline = open_fd_count();

        // Create far more blobs than the cache can hold.
        for i in 0..512 {
            let id = backend.allocate(format!("blob-{i}").as_bytes()).unwrap();
            // Touch read+write paths so any inadvertent reopen is observed.
            let mut buf = [0u8; 4];
            backend.read(id, 0, &mut buf).unwrap();
        }

        let after = open_fd_count();
        // Cache may hold up to 16 entries, plus a few for /proc itself.
        // Pre-fix this delta scaled with the number of allocations (~512).
        let delta = after.saturating_sub(baseline);
        assert!(
            delta <= 32,
            "fd delta after 512 allocations must stay bounded; baseline={baseline} after={after} delta={delta}"
        );
        assert_eq!(backend.cached_handle_count(), 16);
    }

    /// Snapshot *names* are caller-supplied display metadata and must never
    /// reach the filesystem as a path component.
    ///
    /// Satisfies the `snapshot_name_sanitization()` deliverable in
    /// `milestones/AgentHarborFS/macOS-backstore-milestones.md` and is the
    /// regression test for a hard 500 from `POST /snapshots`: the WebUI E2E
    /// suite passes moment IDs that embed an ISO-8601 timestamp
    /// (`moment-file_edit-2026-05-13T10:00:01.000Z-<hash>`), and the old code
    /// built `<root>/snapshots/<name>`. On Windows `:` is the NTFS
    /// alternate-data-stream separator, so `create_dir_all` failed with
    /// `ERROR_INVALID_NAME` (os error 123). It only bit on a backstore whose
    /// volume reports reflink support (ReFS / APFS), which is why NTFS and
    /// Linux CI never saw it.
    ///
    /// The fix keys the directory off `SnapshotId`, so this test asserts the
    /// *structural* property: whatever the name, the directory is the 32-char
    /// lowercase hex ID, and nothing is created outside the backstore root.
    #[test]
    fn snapshot_name_sanitization() {
        // Names that previously produced an invalid path, escaped the
        // backstore, or tripped a platform filename rule. `SnapshotId` makes
        // every one of them unrepresentable rather than merely rejected.
        let hostile_names = [
            "moment-file_edit-2026-05-13T10:00:01.000Z-m43rfh", // os error 123 on Windows
            "../../escape",                                     // path traversal
            "..\\..\\escape",                                   // Windows traversal
            "nested/child",                                     // separator injection
            "with spaces",                                      // spec: spaces
            "unicode-\u{00e9}\u{4e2d}\u{6587}",                 // spec: unicode
            &"x".repeat(300),                                   // spec: max 255 chars
            "CON",                                              // Windows reserved device name
            "trailing.dot.",                                    // Windows strips trailing dots
            "",                                                 // empty label
        ];

        for name in hostile_names {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().to_path_buf();
            let backstore = HostFsBackstore::new(root.clone(), false).unwrap();

            let snapshot_id = SnapshotId::new();
            // `upper_files` is empty: the original failure was in the
            // `create_dir_all` of the snapshot directory itself, before any
            // file was cloned, so an empty set reproduces it exactly.
            match backstore.snapshot_clonefile_materialize(snapshot_id, &[]) {
                Ok(()) => {}
                // A backstore on a volume without reflink support legitimately
                // declines; the path must still never be name-derived.
                Err(FsError::Unsupported) => continue,
                Err(err) => panic!("snapshot name {name:?} must not fail materialization: {err}"),
            }

            let expected = root.join("snapshots").join(snapshot_id.to_string());
            assert!(
                expected.is_dir(),
                "snapshot dir must be keyed by ID, not name {name:?}; expected {}",
                expected.display()
            );

            // The ID is 32 lowercase hex characters, so it cannot carry path
            // syntax. Assert that rather than trusting the name was scrubbed.
            let rendered = snapshot_id.to_string();
            assert_eq!(
                rendered.len(),
                32,
                "snapshot ID must render as 32 hex chars"
            );
            assert!(
                rendered.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                "snapshot ID must be lowercase hex, got {rendered}"
            );

            // Exactly one snapshot directory, and it is the ID: proves the
            // hostile name contributed nothing, including no traversal.
            let entries = std::fs::read_dir(root.join("snapshots"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            assert_eq!(
                entries,
                vec![rendered],
                "snapshot root must contain only the ID-keyed dir for name {name:?}"
            );
        }
    }
}
