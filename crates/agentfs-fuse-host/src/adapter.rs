// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS FUSE adapter implementation
//!
//! Maps FUSE operations to AgentFS Core calls.

#[cfg(not(all(feature = "fuse", any(target_os = "linux", target_os = "macos"))))]
compile_error!("This module requires the 'fuse' feature on Linux or macOS");

#[cfg(target_os = "linux")]
use agentfs_core::FallocateMode;
use agentfs_core::{
    Attributes, BranchId, FsConfig, FsCore, FsError, HandleId, LockKind, LockRange, OpenOptions,
    SpecialNodeKind, error::FsResult, vfs::PID,
};
use agentfs_proto::messages::{StatData, TimespecData};
use crossbeam_queue::SegQueue;
use fuser::{
    FUSE_ROOT_ID, FileAttr, FileType, Notifier, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory,
    ReplyEmpty, ReplyEntry, ReplyLock, ReplyOpen, ReplyStatfs, ReplyWrite, ReplyXattr, Request,
    TimeOrNow, consts::FOPEN_DIRECT_IO, fuse_forget_one,
};
// Linux-only passthrough support (requires abi-7-40 feature)
use ahash::{AHashMap as HashMap, AHashSet as HashSet};
#[cfg(target_os = "linux")]
use fuser::{BackingId, consts::FUSE_PASSTHROUGH};
use libc::{
    EACCES, EAGAIN, EBADF, EBUSY, EEXIST, EINVAL, EIO, EISDIR, ELOOP, ENAMETOOLONG, ENOENT, ENOSYS,
    ENOTDIR, ENOTEMPTY, ENOTSUP, EPERM, ESTALE, O_ACCMODE, c_int,
};
use ssz::{Decode, Encode};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Condvar, Mutex, Weak,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, error, info, warn};

/// Reserved inode for the root directory "/"
const ROOT_INO: u64 = FUSE_ROOT_ID; // = 1

/// Reserved inode for the /branches container
const BRANCHES_INO: u64 = 2;

/// Reserved inode for the .agentfs directory
const AGENTFS_DIR_INO: u64 = 3;

/// Reserved inode for the .agentfs/control file
const CONTROL_FILE_INO: u64 = 4;

/// Base value for dynamically allocated filesystem inodes mapped from AgentFS node IDs.
const FIRST_DYNAMIC_INO: u64 = CONTROL_FILE_INO + 1;

/// IOCTL command for AgentFS control operations (matches _IOWR('A','F', 4096))
const AGENTFS_IOCTL_CMD: u32 = 0xD000_4146;

/// Macro to handle mode constant type conversions on macOS where some libc constants
/// (like S_IFMT, S_IFDIR, etc.) are u16 instead of u32 as expected by the code.
/// On Linux these constants are already u32, so no cast is needed.
#[cfg(target_os = "macos")]
macro_rules! mode_constant {
    ($expr:expr) => {
        $expr as u32
    };
}

#[cfg(not(target_os = "macos"))]
macro_rules! mode_constant {
    ($expr:expr) => {
        $expr
    };
}

/// Maximum single path component length to guard against overly long names
const NAME_MAX: usize = 255;

/// Default TTL (ms) for shared, clean `target/` paths.
const DEFAULT_SHARED_TTL_MS: u64 = 50;

/// Default TTL (ms) for caching process identities loaded from `/proc/<pid>/status`.
const DEFAULT_IDENTITY_CACHE_TTL_MS: u64 = 10_000;

/// Small writes at or below this size are applied inline when async mode is enabled.
const DEFAULT_ASYNC_INLINE_MAX_WRITE_BYTES: usize = 4 * 1024;
/// Large writes at or above this size are applied inline when async mode is enabled.
const DEFAULT_ASYNC_DIRECT_MIN_WRITE_BYTES: usize = 256 * 1024;

/// File-handle space reserved for lower pass-through handles
const LOWER_HANDLE_BASE: u64 = 1u64 << 60;

/// Base inode number reserved for lower-only entries that have not been materialized
const LOWER_INODE_BASE: u64 = 1u64 << 58;

/// Synthetic PID assignments for requests that arrive without a valid client PID.
const PSEUDO_PID_BASE: u32 = 0x4000_0000;

/// FUSE capability bit for writeback caching (ABI 7.23+).
const FUSE_WRITEBACK_CACHE_FLAG: u64 = 1 << 16;

/// FUSE capability bit for remote POSIX locking.
///
/// When enabled, the kernel forwards fcntl lock requests to userspace via `setlk/getlk` instead of
/// using inode-keyed kernel-local locks. This is required for AgentFS because inode numbers are
/// intentionally path-stable across branches.
const FUSE_POSIX_LOCKS_FLAG: u64 = 1 << 1;

/// FUSE capability bit for remote BSD (`flock`) locking.
///
/// When enabled, the kernel forwards `flock` requests to userspace via `setlk/getlk` instead of
/// using inode-keyed kernel-local locks.
const FUSE_FLOCK_LOCKS_FLAG: u64 = 1 << 10;

/// M4: Classifies FUSE mount paths to support the Branch Directory Architecture.
/// Paths are organized as:
/// - "/" - root directory containing "branches" and ".agentfs"
/// - "/branches" - container for all branches
/// - "/branches/<16-hex>" - root of a specific branch
/// - "/branches/<16-hex>/path/to/file" - files within a branch
/// - "/.agentfs" - control directory
/// - "/.agentfs/control" - control file for management operations
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedPath {
    /// Root directory "/"
    Root,
    /// The /branches container directory
    BranchesContainer,
    /// Root of a specific branch: /branches/<16-hex>
    BranchRoot(BranchId),
    /// Path within a branch: /branches/<16-hex>/path/to/file
    BranchPath(BranchId, PathBuf),
    /// The /.agentfs control directory
    ControlDir,
    /// The /.agentfs/control file
    ControlFile,
    /// Path does not exist or is invalid
    NotFound,
}

/// M4: Resolves a FUSE path to its classification in the branch directory structure.
///
/// # Path Structure
/// - "/" -> Root
/// - "/branches" -> BranchesContainer
/// - "/branches/<16-hex>" -> BranchRoot(BranchId)
/// - "/branches/<16-hex>/..." -> BranchPath(BranchId, PathBuf)
/// - "/.agentfs" -> ControlDir
/// - "/.agentfs/control" -> ControlFile
/// - Anything else -> NotFound
fn resolve_fuse_path(path: &Path) -> ResolvedPath {
    let components: Vec<_> = path.components().collect();

    // Root directory
    if components.is_empty()
        || (components.len() == 1 && components[0] == std::path::Component::RootDir)
    {
        return ResolvedPath::Root;
    }

    // Skip the root component if present
    let start = if matches!(components.first(), Some(std::path::Component::RootDir)) {
        1
    } else {
        0
    };

    if start >= components.len() {
        return ResolvedPath::Root;
    }

    let first = match components[start] {
        std::path::Component::Normal(s) => s,
        _ => return ResolvedPath::NotFound,
    };

    // Check for /branches
    if first == "branches" {
        if components.len() == start + 1 {
            // Exactly "/branches"
            return ResolvedPath::BranchesContainer;
        }

        // Extract branch ID from second component
        let branch_str = match components[start + 1] {
            std::path::Component::Normal(s) => s,
            _ => return ResolvedPath::NotFound,
        };

        let branch_str = match branch_str.to_str() {
            Some(s) => s,
            None => return ResolvedPath::NotFound,
        };

        // Parse as 16-hex BranchId
        let branch_id = match branch_str.parse::<BranchId>() {
            Ok(id) => id,
            Err(_) => return ResolvedPath::NotFound,
        };

        if components.len() == start + 2 {
            // Exactly "/branches/<id>"
            return ResolvedPath::BranchRoot(branch_id);
        }

        // Build path within branch from remaining components
        let mut branch_path = PathBuf::new();
        branch_path.push("/");
        for component in &components[(start + 2)..] {
            if let std::path::Component::Normal(s) = component {
                branch_path.push(s);
            } else {
                return ResolvedPath::NotFound;
            }
        }

        return ResolvedPath::BranchPath(branch_id, branch_path);
    }

    // Check for /.agentfs
    if first == ".agentfs" {
        if components.len() == start + 1 {
            // Exactly "/.agentfs"
            return ResolvedPath::ControlDir;
        }

        let second = match components[start + 1] {
            std::path::Component::Normal(s) => s,
            _ => return ResolvedPath::NotFound,
        };

        if second == "control" && components.len() == start + 2 {
            // Exactly "/.agentfs/control"
            return ResolvedPath::ControlFile;
        }

        return ResolvedPath::NotFound;
    }

    // Unknown path
    ResolvedPath::NotFound
}

/// M4: Generates a unique inode number for a node within a branch.
/// Algorithm: (branch_id.0.rotate_left(32)) ^ path_hash
/// This ensures different branches get different inode ranges.
///
/// Note: We use a hash of the path instead of node_id because the Attributes
/// struct doesn't contain node_id information. This still provides stable
/// and unique inodes across branches.
fn generate_inode(branch_id: BranchId, path: &Path) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    path.as_os_str().as_bytes().hash(&mut hasher);
    let path_hash = hasher.finish();

    branch_id.0.rotate_left(32) ^ path_hash
}

/// Handle that lets the launcher thread install the kernel notifier after the FUSE
/// session has been spawned.
#[derive(Clone)]
pub struct NotifierRegistration {
    slot: Weak<Mutex<Option<Notifier>>>,
}

impl NotifierRegistration {
    fn new(slot: &Arc<Mutex<Option<Notifier>>>) -> Self {
        Self {
            slot: Arc::downgrade(slot),
        }
    }

    /// Installs the notifier if the filesystem is still alive.
    pub fn install(&self, notifier: Notifier) {
        if let Some(slot) = self.slot.upgrade() {
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(notifier);
            } else {
                warn!(
                    target: "agentfs::fuse",
                    "failed to acquire notifier slot lock; cache invalidations disabled"
                );
            }
        } else {
            warn!(
                target: "agentfs::fuse",
                "filesystem dropped before notifier could be installed"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentfs_proto::{Request as ControlRequest, Response as ControlResponse};

    #[test]
    fn cache_ttls_follow_config() {
        let mut config = FsConfig::default();
        config.cache.attr_ttl_ms = 1500;
        config.cache.entry_ttl_ms = 2500;
        config.cache.negative_ttl_ms = 3500;

        let fuse = AgentFsFuse::new(config).expect("fuse init");
        assert_eq!(fuse.attr_ttl, Duration::from_millis(1500));
        assert_eq!(fuse.entry_ttl, Duration::from_millis(2500));
        assert_eq!(fuse.negative_ttl, Duration::from_millis(3500));
    }

    #[test]
    fn control_ioctl_snapshot_roundtrip() {
        let mut fuse = AgentFsFuse::new(FsConfig::default()).expect("fuse init");

        let create_req = ControlRequest::snapshot_create(Some("snap-one".to_string()));
        let create_resp = fuse
            .handle_control_ioctl(&create_req.as_ssz_bytes())
            .expect("snapshot create resp");
        match ControlResponse::from_ssz_bytes(&create_resp).expect("decode response") {
            ControlResponse::SnapshotCreate(info) => {
                assert!(info.snapshot.name.is_some());
            }
            other => panic!("unexpected response: {:?}", other),
        }

        let list_req = ControlRequest::snapshot_list();
        let list_resp =
            fuse.handle_control_ioctl(&list_req.as_ssz_bytes()).expect("snapshot list resp");
        match ControlResponse::from_ssz_bytes(&list_resp).expect("decode list") {
            ControlResponse::SnapshotList(entries) => {
                assert_eq!(entries.snapshots.len(), 1);
            }
            other => panic!("unexpected response: {:?}", other),
        }
    }
}
struct LowerHandle {
    file: File,
}

struct CachedProcessIdentity {
    effective_pid: u32,
    parent_pid: u32,
    uid: u32,
    gid: u32,
    groups: Arc<Vec<u32>>,
    groups_hash: u64,
    refreshed_at: Instant,
    registration_confirmed: bool,
}

struct CachedProcessRegistration {
    uid: u32,
    gid: u32,
    parent_pid: u32,
    groups_hash: u64,
}

// Linux-only passthrough handle (requires abi-7-40 feature for BackingId)
#[cfg(target_os = "linux")]
struct PassthroughHandle {
    backing: BackingId,
    backing_file: Option<File>,
    writable: bool,
}

#[cfg(target_os = "linux")]
struct PassthroughOpenRequest<'a> {
    ino: u64,
    user_path: &'a Path,
    handle_id: HandleId,
    options: &'a OpenOptions,
    open_flags: u32,
}

// Linux-only passthrough metrics (used for abi-7-40 passthrough feature)
#[cfg(target_os = "linux")]
#[derive(Default)]
struct PassthroughMetrics {
    attempts: AtomicU64,
    successes: AtomicU64,
    not_ready: AtomicU64,
    missing_path: AtomicU64,
    open_failed: AtomicU64,
    ioctl_failed: AtomicU64,
}

#[cfg(target_os = "linux")]
impl PassthroughMetrics {
    fn record_attempt(&self) {
        self.attempts.fetch_add(1, Ordering::Relaxed);
    }

    fn record_success(&self) {
        self.successes.fetch_add(1, Ordering::Relaxed);
    }

    fn record_not_ready(&self) {
        self.not_ready.fetch_add(1, Ordering::Relaxed);
    }

    fn record_missing_path(&self) {
        self.missing_path.fetch_add(1, Ordering::Relaxed);
    }

    fn record_open_failed(&self) {
        self.open_failed.fetch_add(1, Ordering::Relaxed);
    }

    fn record_ioctl_failed(&self) {
        self.ioctl_failed.fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> PassthroughMetricsSnapshot {
        PassthroughMetricsSnapshot {
            attempts: self.attempts.load(Ordering::Relaxed),
            successes: self.successes.load(Ordering::Relaxed),
            not_ready: self.not_ready.load(Ordering::Relaxed),
            missing_path: self.missing_path.load(Ordering::Relaxed),
            open_failed: self.open_failed.load(Ordering::Relaxed),
            ioctl_failed: self.ioctl_failed.load(Ordering::Relaxed),
        }
    }
}

#[cfg(target_os = "linux")]
struct PassthroughMetricsSnapshot {
    attempts: u64,
    successes: u64,
    not_ready: u64,
    missing_path: u64,
    open_failed: u64,
    ioctl_failed: u64,
}

struct WriteTrace {
    req_id: u64,
    ino: u64,
    fh: u64,
    offset: i64,
    size: usize,
    start: Instant,
    inflight: Arc<AtomicU64>,
    max_inflight: Arc<AtomicU64>,
}

impl WriteTrace {
    fn new(
        req_id: u64,
        ino: u64,
        fh: u64,
        offset: i64,
        size: usize,
        inflight: Arc<AtomicU64>,
        max_inflight: Arc<AtomicU64>,
    ) -> Self {
        Self {
            req_id,
            ino,
            fh,
            offset,
            size,
            start: Instant::now(),
            inflight,
            max_inflight,
        }
    }

    fn finish(self) {
        let remaining = self.inflight.fetch_sub(1, Ordering::SeqCst).saturating_sub(1);
        debug!(
            target: "agentfs::write",
            event = "finish",
            req_id = self.req_id,
            ino = self.ino,
            fh = self.fh,
            offset = self.offset,
            size = self.size,
            duration_ms = self.start.elapsed().as_secs_f64() * 1000.0,
            inflight = remaining,
            max_inflight = self.max_inflight.load(Ordering::SeqCst)
        );
    }
}

struct WriteJob {
    pid: PID,
    handle_id: HandleId,
    offset: u64,
    data: Vec<u8>,
    completion: Arc<WriteHandleState>,
    trace: Option<WriteTrace>,
}

struct WriteHandleState {
    inflight: AtomicUsize,
    waiter: (Mutex<()>, Condvar),
    error: Mutex<Option<i32>>,
}

impl WriteHandleState {
    fn new() -> Self {
        Self {
            inflight: AtomicUsize::new(0),
            waiter: (Mutex::new(()), Condvar::new()),
            error: Mutex::new(None),
        }
    }

    fn begin_write(&self) {
        self.inflight.fetch_add(1, Ordering::SeqCst);
    }

    fn has_inflight(&self) -> bool {
        self.inflight.load(Ordering::Acquire) > 0
    }

    fn finish_write(&self) {
        if self.inflight.fetch_sub(1, Ordering::SeqCst) == 1 {
            let (lock, cvar) = &self.waiter;
            if let Ok(guard) = lock.lock() {
                cvar.notify_all();
                drop(guard);
            }
        }
    }

    fn wait_for_all(&self) {
        let (lock, cvar) = &self.waiter;
        let mut guard = lock.lock().unwrap();
        while self.inflight.load(Ordering::Acquire) > 0 {
            guard = cvar.wait(guard).unwrap();
        }
    }

    fn record_error(&self, errno: i32) {
        let mut guard = self.error.lock().unwrap();
        *guard = Some(errno);
    }

    fn current_error(&self) -> Option<i32> {
        *self.error.lock().unwrap()
    }
}

struct WriteDispatcher {
    queue: Arc<SegQueue<WriteJob>>,
    signal: Arc<(Mutex<()>, Condvar)>,
    shutdown: Arc<AtomicBool>,
    handles: Vec<JoinHandle<()>>,
}

impl WriteDispatcher {
    fn new(core: Arc<FsCore>, thread_count: usize) -> Self {
        let queue = Arc::new(SegQueue::<WriteJob>::new());
        let signal = Arc::new((Mutex::new(()), Condvar::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut handles = Vec::with_capacity(thread_count);

        for _ in 0..thread_count {
            let queue_clone = Arc::clone(&queue);
            let signal_clone = Arc::clone(&signal);
            let shutdown_clone = Arc::clone(&shutdown);
            let core_clone = Arc::clone(&core);
            handles.push(thread::spawn(move || {
                loop {
                    if shutdown_clone.load(Ordering::Acquire) {
                        break;
                    }

                    match queue_clone.pop() {
                        Some(mut job) => {
                            let result =
                                core_clone.write(&job.pid, job.handle_id, job.offset, &job.data);
                            if let Err(err) = result {
                                let errno = errno_from_fs_error(&err);
                                job.completion.record_error(errno);
                            }
                            job.completion.finish_write();
                            if let Some(trace) = job.trace.take() {
                                trace.finish();
                            }
                        }
                        None => {
                            let (lock, cvar) = &*signal_clone;
                            let mut guard = lock.lock().unwrap();
                            while queue_clone.is_empty() && !shutdown_clone.load(Ordering::Acquire)
                            {
                                guard = cvar.wait(guard).unwrap();
                            }
                        }
                    }
                }
            }));
        }

        Self {
            queue,
            signal,
            shutdown,
            handles,
        }
    }

    fn submit(&self, job: WriteJob) {
        self.queue.push(job);
        let (lock, cvar) = &*self.signal;
        if let Ok(_guard) = lock.lock() {
            cvar.notify_one();
        }
    }
}

impl Drop for WriteDispatcher {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let (lock, cvar) = &*self.signal;
        if let Ok(_guard) = lock.lock() {
            cvar.notify_all();
        }
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

type NotifierTask = Box<dyn FnOnce(Notifier) + Send + 'static>;

/// Reuses a single worker thread for kernel cache invalidations.
///
/// Spawning a thread per invalidation is extremely expensive under metadata-heavy workloads.
/// A persistent worker preserves async invalidation behavior while avoiding `clone3` churn.
struct NotifierDispatcher {
    sender: Option<mpsc::Sender<(Notifier, NotifierTask)>>,
    handle: Option<JoinHandle<()>>,
}

impl NotifierDispatcher {
    fn new() -> Self {
        let (sender, receiver) = mpsc::channel::<(Notifier, NotifierTask)>();
        let handle =
            match thread::Builder::new().name("agentfs-fuse-notify".into()).spawn(move || {
                while let Ok((notifier, task)) = receiver.recv() {
                    task(notifier);
                }
            }) {
                Ok(handle) => Some(handle),
                Err(err) => {
                    warn!(
                        target: "agentfs::fuse",
                        ?err,
                        "failed to spawn notifier worker"
                    );
                    None
                }
            };

        let sender = if handle.is_some() { Some(sender) } else { None };

        Self { sender, handle }
    }

    fn submit(&self, notifier: Notifier, task: NotifierTask) {
        if let Some(sender) = self.sender.as_ref() {
            match sender.send((notifier, task)) {
                Ok(()) => return,
                Err(err) => {
                    warn!(
                        target: "agentfs::fuse",
                        "failed to enqueue notifier task; executing inline"
                    );
                    let (notifier, task) = err.0;
                    task(notifier);
                    return;
                }
            }
        }

        task(notifier);
    }
}

impl Drop for NotifierDispatcher {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct RemovalOutcome {
    node_id: u64,
    has_other_bindings: bool,
}

struct HandleInfo {
    ino: u64,
    pid: u32,
    /// Whether this handle has an entry in FsCore's handle table.
    core_handle: bool,
    /// Canonical `target/` path for this handle (if applicable).
    target_path: Option<Arc<[u8]>>,
    /// `target/` paths only need dirty marking once per handle lifecycle.
    target_marked_dirty: bool,
}

type StrictParentCache = HashMap<(BranchId, u64), (Arc<[u8]>, u64)>;

fn errno_from_fs_error(err: &FsError) -> i32 {
    match err {
        FsError::AccessDenied => EACCES,
        FsError::AlreadyExists => EEXIST,
        FsError::OperationNotPermitted => EPERM,
        FsError::InvalidArgument => EINVAL,
        FsError::IsADirectory => EISDIR,
        FsError::NotADirectory => ENOTDIR,
        FsError::NotFound => ENOENT,
        FsError::Busy => libc::EBUSY,
        FsError::TooManyOpenFiles => libc::EMFILE,
        FsError::NoSpace => libc::ENOSPC,
        FsError::InvalidName => ENAMETOOLONG,
        FsError::Unsupported => ENOTSUP,
        _ => EIO,
    }
}

/// AgentFS FUSE filesystem adapter
pub struct AgentFsFuse {
    /// Core filesystem instance
    core: Arc<FsCore>,
    /// Internal PID used for privileged filesystem operations
    internal_pid: PID,
    /// Configuration
    config: FsConfig,
    /// UID of the FUSE host process (used for control file ownership)
    process_uid: u32,
    /// GID of the FUSE host process (used for control file ownership)
    process_gid: u32,
    /// TTL for attribute cache responses
    attr_ttl: Duration,
    /// TTL for directory entry cache responses
    entry_ttl: Duration,
    /// TTL for shared clean `target/` attribute cache responses
    shared_attr_ttl: Duration,
    /// TTL for shared clean `target/` directory entry cache responses
    shared_entry_ttl: Duration,
    /// TTL for negative lookups (future use)
    #[allow(dead_code)]
    negative_ttl: Duration,
    /// Cache of inode to path mappings for control operations.
    ///
    /// `Arc<[u8]>` avoids duplicating path allocations between `inodes` and `paths`.
    inodes: HashMap<u64, Arc<[u8]>>, // inode -> canonical path
    /// Reverse mapping from path to inode.
    ///
    /// Keys share the same `Arc<[u8]>` allocations as `inodes`.
    paths: HashMap<Arc<[u8]>, u64>, // path -> inode
    /// Branch-scoped inode mappings for dirty Cargo build artifacts under `target/`.
    ///
    /// AgentFS uses per-process branch bindings, but Linux VFS caches are global per inode. If
    /// multiple branches reuse the same inode numbers under `target/`, concurrent builds can
    /// corrupt artifacts. We keep dirty `target/` inodes branch-scoped while sharing clean ones.
    branch_paths: HashMap<(BranchId, Vec<u8>), u64>,
    /// Tracks `target/` paths that have diverged within a branch.
    dirty_target_paths: HashMap<BranchId, HashSet<Vec<u8>>>,
    /// Map handle IDs to owning inode, pid, and write-side metadata.
    handle_index: HashMap<u64, HandleInfo>,
    /// Inodes that may currently have multiple path mappings (hard links).
    ///
    /// Most inodes are single-path; tracking known hardlink inodes avoids expensive
    /// full-map scans during unlink/rmdir canonical-path removal.
    multi_path_inodes: HashSet<u64>,
    /// Per-handle writeback state (used only when async writes are enabled).
    handle_write_states: HashMap<u64, Arc<WriteHandleState>>,
    /// Cache of special node kinds keyed by canonical path
    path_special_kinds: HashMap<Vec<u8>, SpecialNodeKind>,
    /// If true, force DIRECT_IO on opened files to bypass the kernel page cache
    force_direct_io: bool,
    /// Whether to attempt Linux passthrough fast-path (Linux only)
    #[cfg(target_os = "linux")]
    enable_passthrough: bool,
    /// Whether to allow passthrough for write-intent handles.
    ///
    /// This is only safe when the backing stream is already branch-local (not clean/shared),
    /// because the kernel will bypass AgentFS for the data path.
    enable_passthrough_writable: bool,
    /// Whether to allow passthrough setup on `create` requests.
    ///
    /// Metadata-heavy workloads create many tiny files, where create-path passthrough setup
    /// costs more than the data path savings. Keep this disabled by default.
    enable_passthrough_create: bool,
    /// True when kernel accepted the passthrough capability
    passthrough_ready: bool,
    /// Active passthrough handles, keyed by FUSE file handle (Linux only)
    #[cfg(target_os = "linux")]
    passthrough_handles: HashMap<u64, PassthroughHandle>,
    #[cfg(target_os = "linux")]
    passthrough_metrics: PassthroughMetrics,
    /// Lower pass-through handles
    lower_handles: HashMap<u64, LowerHandle>,
    /// Next pass-through handle id
    next_lower_fh: u64,
    /// Tracks inodes representing lower-only entries (not yet materialized in AgentFS)
    lower_only_inodes: HashSet<u64>,
    /// Next synthetic inode id for lower-only entries
    next_lower_inode: u64,
    /// Explicit whiteouts for lower-only entries
    whiteouts: HashSet<Vec<u8>>,
    /// Whether to emit per-write latency tracing
    trace_writes: bool,
    /// Number of in-flight write requests (only tracked when tracing enabled)
    inflight_writes: Arc<AtomicU64>,
    /// Max observed concurrent write depth
    max_write_depth: Arc<AtomicU64>,
    /// Whether async write dispatch is enabled.
    async_writes_enabled: bool,
    /// Small writes at or below this threshold bypass the async queue and execute inline.
    async_inline_max_write_bytes: usize,
    /// Large writes at or above this threshold bypass the async queue and execute inline.
    async_direct_min_write_bytes: usize,
    /// Worker dispatcher for offloading writes
    write_dispatcher: WriteDispatcher,
    /// Worker dispatcher for async kernel cache invalidation notifications.
    notifier_dispatcher: NotifierDispatcher,
    /// Optional kernel notifier for cache invalidation
    notifier_slot: Arc<Mutex<Option<Notifier>>>,
    /// Outstanding lookup refcounts per inode
    lookup_refcounts: HashMap<u64, u64>,
    /// Inodes that have been unlinked but not yet forgotten by the kernel
    tombstoned_inodes: HashSet<u64>,
    /// Global mutex to serialize metadata mutations (chmod/chown/utimens)
    metadata_lock: Arc<Mutex<()>>,
    /// Counter for assigning unique synthetic PIDs when the kernel reports pid=0
    pseudo_pid_counter: u32,
    /// Cached synthetic PID per (uid, gid, groups_hash) tuple for pid=0 requests
    pseudo_pid_map: HashMap<(u32, u32, u64), u32>,
    /// Last seen request identity fast-path (avoids mutex cache lookups on repeated requests).
    last_identity_fuse_pid: u32,
    /// Effective PID corresponding to `last_identity_fuse_pid`.
    last_identity_effective_pid: u32,
    /// UID corresponding to `last_identity_fuse_pid`.
    last_identity_uid: u32,
    /// GID corresponding to `last_identity_fuse_pid`.
    last_identity_gid: u32,
    /// Cached branch binding lookups keyed by effective PID.
    pid_branch_cache: HashMap<u32, BranchId>,
    /// Strict parent-id cache used by mkdir/create slow paths.
    ///
    /// Keyed by `(branch_id, parent_ino)` and validated by cached path bytes to keep lookups
    /// correct even if inode numbers become stale during branch transitions.
    strict_parent_cache: StrictParentCache,
    /// Last branch lookup fast-path keyed by effective PID.
    last_branch_pid: u32,
    /// Cached branch id corresponding to `last_branch_pid`.
    last_branch_id: BranchId,
    /// TTL for cached process identity lookups loaded from `/proc/<pid>/status`.
    process_identity_cache_ttl: Duration,
    /// Cache of `/proc/<pid>/status` parsed identities (FUSE pid -> identity).
    process_identity_cache: HashMap<u32, CachedProcessIdentity>,
    /// Cache of registered process identities (effective pid -> identity hash).
    process_registration_cache: HashMap<u32, CachedProcessRegistration>,
}

impl AgentFsFuse {
    /// Create a new FUSE adapter with the given configuration
    pub fn new(config: FsConfig) -> FsResult<Self> {
        info!(
            target = "agentfs::fuse",
            default_uid = config.security.default_uid,
            default_gid = config.security.default_gid,
            "mount default owner"
        );
        info!(
            target = "agentfs::fuse",
            enforce_posix_permissions = config.security.enforce_posix_permissions,
            root_bypass_permissions = config.security.root_bypass_permissions,
            "security policy"
        );
        let force_direct_io = std::env::var("AGENTFS_FUSE_DIRECT_IO")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let core = Arc::new(FsCore::new(config.clone())?);
        let host_pid = std::process::id();
        let internal_pid = core.register_process_with_groups(host_pid, host_pid, 0, 0, &[0]);
        if let Err(err) = core.set_owner(
            &internal_pid,
            Path::new("/"),
            config.security.default_uid,
            config.security.default_gid,
        ) {
            warn!(
                target: "agentfs::fuse",
                ?err,
                "failed to set root directory owner"
            );
        } else if let Ok(attrs) = core.getattr(&internal_pid, Path::new("/")) {
            info!(
                target = "agentfs::fuse",
                root_uid = attrs.uid,
                root_gid = attrs.gid,
                "root owner after init"
            );
        }
        // Metadata-heavy workloads create tens of thousands of short-lived entries.
        // Pre-sizing the hot inode/path maps avoids repeated rehash churn in that path.
        let mut inodes = HashMap::with_capacity(65_536);
        let mut paths = HashMap::with_capacity(65_536);
        let branch_paths = HashMap::with_capacity(4_096);

        // Pre-populate special inodes.
        inodes.insert(FUSE_ROOT_ID, b"/".to_vec().into());
        paths.insert(b"/".to_vec().into(), FUSE_ROOT_ID);
        inodes.insert(AGENTFS_DIR_INO, b"/.agentfs".to_vec().into());
        paths.insert(b"/.agentfs".to_vec().into(), AGENTFS_DIR_INO);
        inodes.insert(CONTROL_FILE_INO, b"/.agentfs/control".to_vec().into());
        paths.insert(b"/.agentfs/control".to_vec().into(), CONTROL_FILE_INO);

        let shared_ttl_ms = std::env::var("AGENTFS_FUSE_SHARED_TTL_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or_else(|| {
                let max_ms =
                    (config.cache.attr_ttl_ms as u64).max(config.cache.entry_ttl_ms as u64);
                if max_ms == 0 {
                    DEFAULT_SHARED_TTL_MS
                } else {
                    max_ms
                }
            });
        let attr_ttl = Duration::from_millis(config.cache.attr_ttl_ms as u64);
        let entry_ttl = Duration::from_millis(config.cache.entry_ttl_ms as u64);
        let shared_attr_ttl = Duration::from_millis(shared_ttl_ms);
        let shared_entry_ttl = Duration::from_millis(shared_ttl_ms);
        let negative_ttl = Duration::from_millis(config.cache.negative_ttl_ms as u64);
        let process_identity_cache_ttl = std::env::var("AGENTFS_FUSE_IDENTITY_CACHE_TTL_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(Duration::from_millis)
            .unwrap_or_else(|| Duration::from_millis(DEFAULT_IDENTITY_CACHE_TTL_MS));
        let trace_writes = std::env::var("AGENTFS_FUSE_TRACE_WRITES")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let async_writes_enabled = std::env::var("AGENTFS_FUSE_ASYNC_WRITES")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let async_inline_max_write_bytes =
            std::env::var("AGENTFS_FUSE_ASYNC_INLINE_MAX_WRITE_BYTES")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(DEFAULT_ASYNC_INLINE_MAX_WRITE_BYTES);
        let async_direct_min_write_bytes =
            std::env::var("AGENTFS_FUSE_ASYNC_DIRECT_MIN_WRITE_BYTES")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(DEFAULT_ASYNC_DIRECT_MIN_WRITE_BYTES);
        #[cfg(target_os = "linux")]
        let enable_passthrough = std::env::var("AGENTFS_FUSE_PASSTHROUGH")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let enable_passthrough_writable = std::env::var("AGENTFS_FUSE_PASSTHROUGH_WRITABLE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let enable_passthrough_create = std::env::var("AGENTFS_FUSE_PASSTHROUGH_CREATE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        let inflight_writes = Arc::new(AtomicU64::new(0));
        let max_write_depth = Arc::new(AtomicU64::new(0));
        let write_dispatcher = WriteDispatcher::new(
            Arc::clone(&core),
            if async_writes_enabled {
                write_worker_count()
            } else {
                0
            },
        );
        let notifier_dispatcher = NotifierDispatcher::new();
        let notifier_slot = Arc::new(Mutex::new(None));

        // Get the process UID/GID to use for control file ownership.
        // When the FUSE host runs as the user (not root), this ensures the control file
        // is accessible to the user without requiring --allow-other.
        let process_uid = unsafe { libc::getuid() };
        let process_gid = unsafe { libc::getgid() };
        debug!(
            target: "agentfs::fuse",
            process_uid,
            process_gid,
            "FUSE host process identity"
        );

        Ok(Self {
            core,
            internal_pid,
            config,
            process_uid,
            process_gid,
            attr_ttl,
            entry_ttl,
            shared_attr_ttl,
            shared_entry_ttl,
            negative_ttl,
            inodes,
            paths,
            branch_paths,
            dirty_target_paths: HashMap::with_capacity(64),
            handle_index: HashMap::with_capacity(8_192),
            multi_path_inodes: HashSet::with_capacity(1_024),
            handle_write_states: HashMap::with_capacity(4_096),
            path_special_kinds: HashMap::with_capacity(4_096),
            force_direct_io,
            #[cfg(target_os = "linux")]
            enable_passthrough,
            enable_passthrough_writable,
            enable_passthrough_create,
            passthrough_ready: false,
            #[cfg(target_os = "linux")]
            passthrough_handles: HashMap::with_capacity(4_096),
            #[cfg(target_os = "linux")]
            passthrough_metrics: PassthroughMetrics::default(),
            lower_handles: HashMap::with_capacity(1_024),
            next_lower_fh: LOWER_HANDLE_BASE,
            lower_only_inodes: HashSet::with_capacity(256),
            next_lower_inode: LOWER_INODE_BASE,
            whiteouts: HashSet::with_capacity(256),
            trace_writes,
            inflight_writes,
            max_write_depth,
            async_writes_enabled,
            async_inline_max_write_bytes,
            async_direct_min_write_bytes,
            write_dispatcher,
            notifier_dispatcher,
            notifier_slot,
            lookup_refcounts: HashMap::with_capacity(8_192),
            tombstoned_inodes: HashSet::with_capacity(1_024),
            metadata_lock: Arc::new(Mutex::new(())),
            pseudo_pid_counter: 0,
            pseudo_pid_map: HashMap::with_capacity(128),
            last_identity_fuse_pid: 0,
            last_identity_effective_pid: 0,
            last_identity_uid: 0,
            last_identity_gid: 0,
            pid_branch_cache: HashMap::with_capacity(1_024),
            strict_parent_cache: HashMap::with_capacity(4_096),
            last_branch_pid: 0,
            last_branch_id: BranchId::DEFAULT,
            process_identity_cache_ttl,
            process_identity_cache: HashMap::with_capacity(1_024),
            process_registration_cache: HashMap::with_capacity(1_024),
        })
    }

    /// Returns a handle that allows the launcher thread to install the kernel notifier.
    pub fn notifier_registration(&self) -> NotifierRegistration {
        NotifierRegistration::new(&self.notifier_slot)
    }

    fn notifier(&self) -> Option<Notifier> {
        self.notifier_slot.lock().ok().and_then(|slot| slot.clone())
    }

    fn invalidate_inode_metadata(&self, ino: u64) {
        if matches!(ino, FUSE_ROOT_ID | AGENTFS_DIR_INO | CONTROL_FILE_INO) {
            return;
        }
        let path_hint =
            self.inode_to_path(ino).map(|bytes| self.path_from_bytes(bytes).to_path_buf());
        self.spawn_notifier_task(move |notifier| {
            if let Err(err) = notifier.inval_inode(ino, 0, 0) {
                warn!(
                    target: "agentfs::fuse",
                    ino,
                    path = path_hint
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "<unknown>".into()),
                    %err,
                    "failed to invalidate inode after metadata change"
                );
            }
        });
    }

    fn spawn_notifier_task<F>(&self, task: F)
    where
        F: FnOnce(Notifier) + Send + 'static,
    {
        if let Some(notifier) = self.notifier() {
            self.notifier_dispatcher.submit(notifier, Box::new(task));
        }
    }

    /// Get the path for a given inode
    fn inode_to_path(&self, ino: u64) -> Option<&[u8]> {
        self.inodes.get(&ino).map(|p| p.as_ref())
    }

    /// Get a shared owned path for a given inode without cloning path bytes.
    fn inode_to_path_arc(&self, ino: u64) -> Option<Arc<[u8]>> {
        self.inodes.get(&ino).cloned()
    }

    fn inode_is_tombstoned(&self, ino: u64) -> bool {
        if !self.config.overlay.enabled {
            return false;
        }
        self.tombstoned_inodes.contains(&ino)
    }

    fn clear_tombstone(&mut self, ino: u64) {
        if !self.config.overlay.enabled {
            return;
        }
        self.tombstoned_inodes.remove(&ino);
    }

    fn bump_lookup(&mut self, ino: u64, delta: u64) {
        // Non-overlay mode uses stable inode numbering (node_id -> inode) without inode reuse.
        // Skip refcount bookkeeping there to reduce metadata hot-path hashmap churn.
        if delta == 0 || !Self::track_lookups_for(ino) || !self.config.overlay.enabled {
            return;
        }
        let counter = self.lookup_refcounts.entry(ino).or_insert(0);
        *counter = counter.saturating_add(delta);
    }

    /// Returns true if the lookup refcount reaches zero and the inode can be freed.
    fn drop_lookup(&mut self, ino: u64, released: u64) -> bool {
        if released == 0 {
            return false;
        }
        if let Some(counter) = self.lookup_refcounts.get_mut(&ino) {
            if *counter > released {
                *counter -= released;
                return false;
            }
        }
        self.lookup_refcounts.remove(&ino);
        self.clear_tombstone(ino);
        true
    }

    fn track_lookups_for(ino: u64) -> bool {
        // Don't track lookups for reserved/virtual inodes
        ino != ROOT_INO && ino != BRANCHES_INO && ino != AGENTFS_DIR_INO && ino != CONTROL_FILE_INO
    }

    fn resolve_parent_and_name(
        &mut self,
        pid: &PID,
        canonical_path: &[u8],
        parent_hint: Option<u64>,
        name_hint: Option<&[u8]>,
    ) -> Option<(u64, OsString)> {
        let name_bytes = if let Some(name) = name_hint {
            name.to_vec()
        } else {
            let path = self.path_from_bytes(canonical_path);
            path.file_name()?.as_bytes().to_vec()
        };

        let parent_ino = if let Some(parent) = parent_hint {
            Some(parent)
        } else {
            let path = self.path_from_bytes(canonical_path);
            let parent_path = path.parent()?;
            let normalized = if parent_path.as_os_str().is_empty() {
                Path::new("/")
            } else {
                parent_path
            };
            let parent_bytes = normalized.as_os_str().as_bytes().to_vec();
            if self.should_branch_scope_target_path(pid, &parent_bytes, normalized) {
                let branch_id = self.branch_id_for_pid(pid);
                self.branch_paths.get(&(branch_id, parent_bytes)).copied()
            } else {
                self.paths.get(parent_bytes.as_slice()).copied()
            }
        }?;

        Some((parent_ino, OsString::from_vec(name_bytes)))
    }

    fn invalidate_entry(&self, parent_ino: u64, name_bytes: &[u8]) {
        let name_os = OsString::from_vec(name_bytes.to_vec());
        self.spawn_notifier_task(move |notifier| {
            if let Err(err) = notifier.inval_entry(parent_ino, &name_os) {
                warn!(
                    target: "agentfs::fuse",
                    parent = parent_ino,
                    name = %name_os.to_string_lossy(),
                    %err,
                    "failed to invalidate entry"
                );
            }
        });
    }

    fn reply_negative_entry(&self, reply: ReplyEntry) {
        if self.negative_ttl.is_zero() {
            reply.error(ENOENT);
            return;
        }

        let attr = FileAttr {
            ino: 0,
            size: 0,
            blocks: 0,
            atime: UNIX_EPOCH,
            mtime: UNIX_EPOCH,
            ctime: UNIX_EPOCH,
            crtime: UNIX_EPOCH,
            kind: FileType::RegularFile,
            perm: 0,
            nlink: 0,
            uid: 0,
            gid: 0,
            rdev: 0,
            blksize: 512,
            flags: 0,
        };
        reply.entry(&self.negative_ttl, &attr, 0);
    }

    /// Gets the AgentFS PID for the client process making the request.
    /// This registers the process with its correct UID/GID if not seen before.
    fn get_client_pid(&mut self, req: &Request) -> PID {
        let client_pid = req.pid();
        let client_uid = req.uid();
        let client_gid = req.gid();

        if let Some(effective_pid) =
            self.last_identity_cache_hit(client_pid, client_uid, client_gid)
        {
            return PID::new(effective_pid);
        }

        if client_pid != 0 {
            if let Some(effective_pid) =
                self.registered_pid_from_identity_cache(client_pid, client_uid, client_gid)
            {
                self.remember_last_identity(client_pid, client_uid, client_gid, effective_pid);
                return PID::new(effective_pid);
            }
        }

        let (effective_pid, parent_pid, groups, used_pseudo, groups_hash) = if client_pid == 0 {
            let groups = Arc::new(vec![client_gid]);
            let hash = Self::groups_hash(groups.as_slice());
            let pseudo = self.synthetic_pid_for_identity(client_uid, client_gid, hash);
            (pseudo, pseudo, groups, true, hash)
        } else {
            let (effective_pid, parent_pid, groups, hash) =
                self.load_process_identity_cached(client_pid, client_uid, client_gid);
            (effective_pid, parent_pid, groups, false, hash)
        };

        if let Some(entry) = self.process_registration_cache.get(&effective_pid) {
            if entry.uid == client_uid
                && entry.gid == client_gid
                && entry.parent_pid == parent_pid
                && entry.groups_hash == groups_hash
            {
                self.mark_process_identity_registration_confirmed(
                    client_pid,
                    client_uid,
                    client_gid,
                    effective_pid,
                    parent_pid,
                    groups_hash,
                );
                self.remember_last_identity(client_pid, client_uid, client_gid, effective_pid);
                return PID::new(effective_pid);
            }
        }

        debug!(
            target: "agentfs::metadata",
            fuse_pid = client_pid,
            client_uid,
            client_gid,
            effective_pid,
            parent_pid,
            synthetic = used_pseudo,
            groups = ?groups,
            groups_hash = format_args!("{:016x}", groups_hash),
            "registering client process"
        );

        let pid_token = self.core.register_process_with_groups(
            effective_pid,
            parent_pid,
            client_uid,
            client_gid,
            groups.as_slice(),
        );
        self.process_registration_cache.insert(
            effective_pid,
            CachedProcessRegistration {
                uid: client_uid,
                gid: client_gid,
                parent_pid,
                groups_hash,
            },
        );
        self.mark_process_identity_registration_confirmed(
            client_pid,
            client_uid,
            client_gid,
            effective_pid,
            parent_pid,
            groups_hash,
        );
        self.remember_last_identity(client_pid, client_uid, client_gid, effective_pid);
        pid_token
    }

    #[inline]
    fn request_pid_for_non_overlay_fast_path(&mut self, req: &Request) -> PID {
        self.get_client_pid(req)
    }

    #[inline]
    fn last_identity_cache_hit(&self, fuse_pid: u32, uid: u32, gid: u32) -> Option<u32> {
        if self.last_identity_fuse_pid != fuse_pid {
            return None;
        }
        if self.last_identity_uid != uid {
            return None;
        }
        if self.last_identity_gid != gid {
            return None;
        }
        let effective_pid = self.last_identity_effective_pid;
        (effective_pid != 0).then_some(effective_pid)
    }

    #[inline]
    fn remember_last_identity(&mut self, fuse_pid: u32, uid: u32, gid: u32, effective_pid: u32) {
        if effective_pid == 0 {
            return;
        }
        self.last_identity_uid = uid;
        self.last_identity_gid = gid;
        self.last_identity_effective_pid = effective_pid;
        self.last_identity_fuse_pid = fuse_pid;
    }

    fn registered_pid_from_identity_cache(
        &self,
        fuse_pid: u32,
        client_uid: u32,
        client_gid: u32,
    ) -> Option<u32> {
        if self.process_identity_cache_ttl.is_zero() {
            return None;
        }

        let now = Instant::now();
        let entry = self.process_identity_cache.get(&fuse_pid)?;
        if entry.uid != client_uid
            || entry.gid != client_gid
            || !entry.registration_confirmed
            || now.duration_since(entry.refreshed_at) > self.process_identity_cache_ttl
        {
            return None;
        }

        Some(entry.effective_pid)
    }

    fn mark_process_identity_registration_confirmed(
        &mut self,
        fuse_pid: u32,
        client_uid: u32,
        client_gid: u32,
        effective_pid: u32,
        parent_pid: u32,
        groups_hash: u64,
    ) {
        if self.process_identity_cache_ttl.is_zero() {
            return;
        }

        let Some(entry) = self.process_identity_cache.get_mut(&fuse_pid) else {
            return;
        };
        if entry.uid != client_uid
            || entry.gid != client_gid
            || entry.effective_pid != effective_pid
            || entry.parent_pid != parent_pid
            || entry.groups_hash != groups_hash
        {
            return;
        }

        entry.registration_confirmed = true;
    }

    fn synthetic_pid_for_identity(&mut self, uid: u32, gid: u32, groups_hash: u64) -> u32 {
        if let Some(pid) = self.pseudo_pid_map.get(&(uid, gid, groups_hash)) {
            return *pid;
        }
        if let Some(((existing_uid, existing_gid, seen_hash), seen_pid)) = self
            .pseudo_pid_map
            .iter()
            .find(|((seen_uid, seen_gid, _), _)| *seen_uid == uid && *seen_gid == gid)
            .map(|(key, pid)| (*key, *pid))
        {
            debug!(
                target: "agentfs::permissions",
                event = "synthetic_pid_groups_diverge",
                uid = existing_uid,
                gid = existing_gid,
                previous_groups_hash = format_args!("{:016x}", seen_hash),
                new_groups_hash = format_args!("{:016x}", groups_hash),
                previous_pid = seen_pid
            );
        }
        self.pseudo_pid_counter = self.pseudo_pid_counter.saturating_add(1);
        let pid = PSEUDO_PID_BASE.saturating_add(self.pseudo_pid_counter);
        self.pseudo_pid_map.insert((uid, gid, groups_hash), pid);
        pid
    }

    fn groups_hash(groups: &[u32]) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut hasher = DefaultHasher::new();
        groups.hash(&mut hasher);
        hasher.finish()
    }

    fn load_process_identity_cached(
        &mut self,
        fuse_pid: u32,
        client_uid: u32,
        client_gid: u32,
    ) -> (u32, u32, Arc<Vec<u32>>, u64) {
        if self.process_identity_cache_ttl.is_zero() {
            let (effective_pid, parent_pid, groups) =
                Self::load_process_identity_uncached(fuse_pid, client_gid);
            let hash = Self::groups_hash(&groups);
            return (effective_pid, parent_pid, Arc::new(groups), hash);
        }

        let now = Instant::now();
        if let Some(entry) = self.process_identity_cache.get(&fuse_pid) {
            if entry.uid == client_uid
                && entry.gid == client_gid
                && now.duration_since(entry.refreshed_at) <= self.process_identity_cache_ttl
            {
                return (
                    entry.effective_pid,
                    entry.parent_pid,
                    Arc::clone(&entry.groups),
                    entry.groups_hash,
                );
            }
        }

        let (effective_pid, parent_pid, groups) =
            Self::load_process_identity_uncached(fuse_pid, client_gid);
        let hash = Self::groups_hash(&groups);
        let groups = Arc::new(groups);
        let refreshed_at = Instant::now();
        let entry = CachedProcessIdentity {
            effective_pid,
            parent_pid,
            uid: client_uid,
            gid: client_gid,
            groups: Arc::clone(&groups),
            groups_hash: hash,
            refreshed_at,
            registration_confirmed: false,
        };
        self.process_identity_cache.insert(fuse_pid, entry);
        (effective_pid, parent_pid, groups, hash)
    }

    fn load_process_identity_uncached(fuse_pid: u32, primary_gid: u32) -> (u32, u32, Vec<u32>) {
        let status_path = format!("/proc/{fuse_pid}/status");
        let contents = match std::fs::read_to_string(&status_path) {
            Ok(contents) => contents,
            Err(err) => {
                warn!(
                    target: "agentfs::fuse",
                    pid = fuse_pid,
                    %status_path,
                    %err,
                    "failed to read process status; falling back to fuse pid identity"
                );
                return (fuse_pid, fuse_pid, vec![primary_gid]);
            }
        };

        // Important: FUSE request headers use the thread ID (TID) for multithreaded processes.
        // Use `Tgid` so all threads in the same process share a single branch binding.
        let effective_pid = contents
            .lines()
            .find_map(|line| line.strip_prefix("Tgid:").map(|rest| rest.trim().parse::<u32>().ok()))
            .flatten()
            .unwrap_or(fuse_pid);

        let parent_pid = contents
            .lines()
            .find_map(|line| line.strip_prefix("PPid:").map(|rest| rest.trim().parse::<u32>().ok()))
            .flatten()
            .map(|ppid| {
                if ppid == 0 || ppid == effective_pid {
                    effective_pid
                } else {
                    ppid
                }
            })
            .unwrap_or(effective_pid);

        let mut groups = contents
            .lines()
            .find_map(|line| {
                line.strip_prefix("Groups:").map(|rest| {
                    rest.split_whitespace()
                        .filter_map(|g| g.parse::<u32>().ok())
                        .collect::<Vec<_>>()
                })
            })
            .unwrap_or_default();

        if groups.is_empty() || !groups.contains(&primary_gid) {
            groups.push(primary_gid);
        }

        (effective_pid, parent_pid, groups)
    }

    fn fuse_ino_from_node(&self, node_id: u64) -> u64 {
        node_id + FIRST_DYNAMIC_INO
    }

    fn node_id_from_inode(&self, ino: u64) -> Option<u64> {
        // Lower-only inodes are allocated from a reserved high range. Skip the hash-set probe
        // for normal dynamic inodes because this runs on nearly every metadata operation.
        if ino >= LOWER_INODE_BASE && self.lower_only_inodes.contains(&ino) {
            return None;
        }
        if ino >= FIRST_DYNAMIC_INO {
            Some(ino - FIRST_DYNAMIC_INO)
        } else {
            None
        }
    }

    fn branch_id_for_pid(&mut self, pid: &PID) -> BranchId {
        let raw_pid = pid.as_u32();
        if self.last_branch_pid == raw_pid {
            return self.last_branch_id;
        }
        if let Some(branch_id) = self.pid_branch_cache.get(&raw_pid) {
            self.last_branch_id = *branch_id;
            self.last_branch_pid = raw_pid;
            return *branch_id;
        }
        let branch_id = self.core.get_process_branch_binding(raw_pid).unwrap_or(BranchId::DEFAULT);
        self.pid_branch_cache.insert(raw_pid, branch_id);
        self.last_branch_id = branch_id;
        self.last_branch_pid = raw_pid;
        branch_id
    }

    #[inline]
    fn is_branch_scoped_path_bytes(path: &[u8]) -> bool {
        if path.first().copied() != Some(b'/') {
            return false;
        }

        let mut segment_start = 1usize;
        let mut i = 1usize;
        while i <= path.len() {
            if i == path.len() || path[i] == b'/' {
                if path[segment_start..i] == *b"target" {
                    return true;
                }
                segment_start = i.saturating_add(1);
            }
            i += 1;
        }

        false
    }

    #[inline]
    fn is_branch_scoped_path(path: &Path) -> bool {
        Self::is_branch_scoped_path_bytes(path.as_os_str().as_bytes())
    }

    fn target_path_is_dirty(&self, branch_id: BranchId, canonical_path: &[u8]) -> bool {
        self.dirty_target_paths
            .get(&branch_id)
            .is_some_and(|paths| paths.contains(canonical_path))
    }

    fn target_path_is_directory(
        &self,
        pid: &PID,
        canonical_path: &[u8],
        logical_path: &Path,
    ) -> bool {
        if !Self::is_branch_scoped_path_bytes(canonical_path) {
            return false;
        }
        match self.core.getattr(pid, logical_path) {
            Ok(attrs) => attrs.is_dir,
            Err(_) => false,
        }
    }

    fn note_target_path_dirty(
        &mut self,
        pid: &PID,
        canonical_path: &[u8],
        _logical_path: &Path,
    ) -> bool {
        if !self.config.overlay.enabled {
            return false;
        }
        if !Self::is_branch_scoped_path_bytes(canonical_path) {
            return false;
        }
        let branch_id = self.branch_id_for_pid(pid);
        self.dirty_target_paths
            .entry(branch_id)
            .or_default()
            .insert(canonical_path.to_vec())
    }

    fn mark_target_path_dirty(
        &mut self,
        pid: &PID,
        canonical_path: &[u8],
        logical_path: &Path,
    ) -> bool {
        if !self.note_target_path_dirty(pid, canonical_path, logical_path) {
            return false;
        }
        if let Ok((node_id, _)) = self.core.resolve_path_public(pid, logical_path) {
            self.record_path_for_node(pid, canonical_path.to_vec(), node_id);
        }
        true
    }

    fn reset_target_tracking_for_branch(&mut self, branch_id: BranchId) {
        self.dirty_target_paths.remove(&branch_id);
        self.branch_paths.retain(|(bid, _), _| *bid != branch_id);
    }

    fn should_branch_scope_target_path(
        &mut self,
        pid: &PID,
        canonical_path: &[u8],
        logical_path: &Path,
    ) -> bool {
        // Branch-scoped target inode remapping exists to protect shared lower-layer artifacts.
        // Non-overlay mode has no lower-layer sharing, so keep the hot path global.
        if !self.config.overlay.enabled {
            return false;
        }
        // Any non-default bound process must use branch-local inode/path caches.
        // Keeping these entries in the global cache lets branch-specific node IDs
        // leak into the default view, which breaks subsequent by-id operations.
        let branch_id = self.branch_id_for_pid(pid);
        if branch_id != BranchId::DEFAULT {
            return true;
        }
        if !Self::is_branch_scoped_path_bytes(canonical_path) {
            return false;
        }
        if self.target_path_is_dirty(branch_id, canonical_path) {
            return true;
        }
        if self.target_path_is_directory(pid, canonical_path, logical_path) {
            return true;
        }
        match self.core.is_path_clean(pid, logical_path) {
            Ok(true) => false,
            Ok(false) => {
                self.dirty_target_paths
                    .entry(branch_id)
                    .or_default()
                    .insert(canonical_path.to_vec());
                true
            }
            Err(FsError::NotFound) => false,
            Err(_) => true,
        }
    }

    fn handle_target_write_intent(
        &mut self,
        pid: &PID,
        ino: u64,
        canonical_path: &[u8],
        logical_path: &Path,
    ) -> bool {
        if !Self::is_branch_scoped_path_bytes(canonical_path) {
            return false;
        }
        let became_dirty = self.mark_target_path_dirty(pid, canonical_path, logical_path);
        let branch_id = self.branch_id_for_pid(pid);
        let branch_inode = self.branch_paths.get(&(branch_id, canonical_path.to_vec())).copied();
        let inode_is_branch = branch_inode == Some(ino);
        if !inode_is_branch && became_dirty {
            if let Some((parent_ino, name)) =
                self.resolve_parent_and_name(pid, canonical_path, None, None)
            {
                self.invalidate_entry(parent_ino, name.as_os_str().as_bytes());
            }
            self.invalidate_inode_metadata(ino);
        }
        !inode_is_branch
    }

    fn attr_ttl_for_path(
        &mut self,
        pid: &PID,
        canonical_path: &[u8],
        logical_path: &Path,
    ) -> Duration {
        if Self::is_branch_scoped_path(logical_path) {
            if self.should_branch_scope_target_path(pid, canonical_path, logical_path) {
                Duration::from_millis(0)
            } else {
                self.shared_attr_ttl
            }
        } else {
            self.attr_ttl
        }
    }

    fn entry_ttl_for_path(
        &mut self,
        pid: &PID,
        canonical_path: &[u8],
        logical_path: &Path,
    ) -> Duration {
        if Self::is_branch_scoped_path(logical_path) {
            if self.should_branch_scope_target_path(pid, canonical_path, logical_path) {
                Duration::from_millis(0)
            } else {
                self.shared_entry_ttl
            }
        } else {
            self.entry_ttl
        }
    }

    fn ensure_inode_for_path(
        &mut self,
        pid: &PID,
        canonical_path: &[u8],
        logical_path: &Path,
    ) -> FsResult<u64> {
        if self.should_branch_scope_target_path(pid, canonical_path, logical_path) {
            let branch_id = self.branch_id_for_pid(pid);
            let key_path = canonical_path.to_vec();
            if let Some(&inode) = self.branch_paths.get(&(branch_id, key_path.clone())) {
                return Ok(inode);
            }
            return match self.core.resolve_path_public(pid, logical_path) {
                Ok((node_id, _)) => Ok(self.record_path_for_node(pid, key_path, node_id)),
                Err(FsError::NotFound) => {
                    if self.overlay_enabled() && self.lower_entry_exists(logical_path) {
                        Ok(self.record_lower_inode(key_path))
                    } else {
                        Err(FsError::NotFound)
                    }
                }
                Err(err) => Err(err),
            };
        }
        if let Some(&inode) = self.paths.get(canonical_path) {
            self.inodes.entry(inode).or_insert_with(|| Arc::<[u8]>::from(canonical_path));
            return Ok(inode);
        }
        match self.core.resolve_path_public(pid, logical_path) {
            Ok((node_id, _)) => {
                Ok(self.record_path_for_node(pid, canonical_path.to_vec(), node_id))
            }
            Err(FsError::NotFound) => {
                if self.overlay_enabled() && self.lower_entry_exists(logical_path) {
                    Ok(self.record_lower_inode(canonical_path.to_vec()))
                } else {
                    Err(FsError::NotFound)
                }
            }
            Err(err) => Err(err),
        }
    }

    /// Associate a path with a node, preserving canonical mapping.
    fn record_path_for_node(&mut self, pid: &PID, path: Vec<u8>, node_id: u64) -> u64 {
        let inode = self.fuse_ino_from_node(node_id);
        if self.overlay_enabled() {
            self.whiteouts.remove(path.as_slice());
        }
        if self.paths.get(path.as_slice()).copied() == Some(inode)
            && self.inodes.contains_key(&inode)
        {
            if inode >= LOWER_INODE_BASE {
                self.lower_only_inodes.remove(&inode);
            }
            self.clear_tombstone(inode);
            return inode;
        }

        if !self.config.overlay.enabled {
            let path_key: Arc<[u8]> = path.into();
            self.paths.insert(path_key.clone(), inode);
            self.inodes.insert(inode, path_key);
            return inode;
        }
        let path_key: Arc<[u8]> = path.into();

        let branch_id = self.branch_id_for_pid(pid);

        // Fast path: default-branch, non-`target/` entries are always globally shared.
        // Avoid branch-scope probing and extra path reconstruction on metadata hot paths.
        if branch_id == BranchId::DEFAULT && !Self::is_branch_scoped_path_bytes(path_key.as_ref()) {
            if let Some(old) = self.paths.insert(path_key.clone(), inode) {
                if old >= LOWER_INODE_BASE && self.lower_only_inodes.remove(&old) {
                    self.inodes.remove(&old);
                }
            }
            self.inodes.insert(inode, path_key);
            if inode >= LOWER_INODE_BASE {
                self.lower_only_inodes.remove(&inode);
            }
            self.clear_tombstone(inode);
            return inode;
        }

        let branch_scoped = if branch_id != BranchId::DEFAULT {
            true
        } else {
            let logical_path = self.path_from_bytes(path_key.as_ref());
            self.should_branch_scope_target_path(pid, path_key.as_ref(), logical_path)
        };
        if branch_scoped {
            if let Some(old) =
                self.branch_paths.insert((branch_id, path_key.as_ref().to_vec()), inode)
            {
                if old >= LOWER_INODE_BASE && self.lower_only_inodes.remove(&old) {
                    self.inodes.remove(&old);
                }
            }
            self.inodes.insert(inode, path_key);
        } else {
            if let Some(old) = self.paths.insert(path_key.clone(), inode) {
                if old >= LOWER_INODE_BASE && self.lower_only_inodes.remove(&old) {
                    self.inodes.remove(&old);
                }
            }
            self.inodes.insert(inode, path_key);
        }
        if inode >= LOWER_INODE_BASE {
            self.lower_only_inodes.remove(&inode);
        }
        self.clear_tombstone(inode);
        inode
    }

    #[inline]
    fn record_new_path_for_node_non_overlay(&mut self, path: Vec<u8>, node_id: u64) -> u64 {
        let inode = self.fuse_ino_from_node(node_id);
        let path_key: Arc<[u8]> = path.into();
        self.paths.insert(path_key.clone(), inode);
        self.inodes.insert(inode, path_key);
        inode
    }

    /// Fast parent resolution for read/lookup-heavy paths.
    fn resolve_parent_node_id_fast(
        &mut self,
        pid: &PID,
        parent_ino: u64,
        parent_path: &[u8],
    ) -> Option<u64> {
        if !self.config.overlay.enabled {
            return self.node_id_from_inode(parent_ino);
        }
        let inode_node_id = self.node_id_from_inode(parent_ino);
        let branch_id = self.branch_id_for_pid(pid);
        if branch_id != BranchId::DEFAULT || Self::is_branch_scoped_path_bytes(parent_path) {
            if let Ok((node_id, _)) =
                self.core.resolve_path_public(pid, self.path_from_bytes(parent_path))
            {
                return Some(node_id);
            }
            return inode_node_id;
        }

        inode_node_id.or_else(|| {
            self.core
                .resolve_path_public(pid, self.path_from_bytes(parent_path))
                .ok()
                .map(|(node_id, _)| node_id)
        })
    }

    fn resolve_parent_node_id_strict(
        &mut self,
        pid: &PID,
        parent_ino: u64,
        parent_path: &[u8],
    ) -> Option<u64> {
        if !self.config.overlay.enabled {
            return self.node_id_from_inode(parent_ino);
        }
        let branch_id = self.branch_id_for_pid(pid);
        let cache_key = (branch_id, parent_ino);
        if let Some((cached_path, node_id)) = self.strict_parent_cache.get(&cache_key) {
            if cached_path.as_ref() == parent_path {
                return Some(*node_id);
            }
        }

        if let Ok((node_id, _)) =
            self.core.resolve_path_public(pid, self.path_from_bytes(parent_path))
        {
            // Bound growth: keep this cache tiny and focused on hot parent paths.
            if self.strict_parent_cache.len() >= 4096 {
                self.strict_parent_cache.clear();
            }
            self.strict_parent_cache
                .insert(cache_key, (Arc::<[u8]>::from(parent_path), node_id));
            return Some(node_id);
        }

        self.node_id_from_inode(parent_ino)
    }

    /// Record a hard link path without overwriting the inode's canonical path.
    ///
    /// This is used for hard links where both the original and new paths should
    /// remain valid. Unlike `record_path_for_node`, this does NOT update the
    /// `inodes` map (inode → path), preserving the original path as canonical.
    ///
    /// This is critical for macFUSE compatibility: overwriting the inode → path
    /// mapping after creating a hard link can corrupt macFUSE's vnode cache,
    /// causing subsequent operations on the original path to fail with truncated
    /// filenames (see macFUSE issues #409 and #466).
    fn record_hardlink_path(&mut self, path: Vec<u8>, inode: u64) {
        if self.overlay_enabled() {
            self.whiteouts.remove(path.as_slice());
        }
        let path_key: Arc<[u8]> = path.into();
        // Only update paths map, do NOT update inodes map
        if let Some(old) = self.paths.insert(path_key, inode) {
            if old >= LOWER_INODE_BASE && self.lower_only_inodes.remove(&old) {
                self.inodes.remove(&old);
            }
        }
        if inode >= LOWER_INODE_BASE {
            self.lower_only_inodes.remove(&inode);
        }
        self.multi_path_inodes.insert(inode);
        self.clear_tombstone(inode);
    }

    fn record_lower_inode(&mut self, path: Vec<u8>) -> u64 {
        let inode = self.next_lower_inode;
        self.next_lower_inode = self.next_lower_inode.wrapping_add(1);
        self.whiteouts.remove(path.as_slice());
        let path_key: Arc<[u8]> = path.into();
        self.paths.insert(path_key.clone(), inode);
        self.inodes.insert(inode, path_key);
        self.lower_only_inodes.insert(inode);
        inode
    }

    fn cache_special_kind_for_inode(&mut self, inode: u64, special: Option<&SpecialNodeKind>) {
        if let (Some(kind), Some(path_bytes)) = (special, self.inodes.get(&inode)) {
            let path = path_bytes.to_vec();
            debug!(
                target: "agentfs::fuse",
                event = "cache_special_kind",
                ino = inode,
                path = %self.path_from_bytes(&path).display(),
                special = ?kind
            );
            self.path_special_kinds.insert(path, kind.clone());
        }
    }

    fn clear_cached_special_kind(&mut self, path: &[u8]) {
        if self.path_special_kinds.remove(path).is_some() {
            debug!(
                target: "agentfs::fuse",
                event = "drop_special_kind",
                path = %self.path_from_bytes(path).display()
            );
        }
    }

    fn clear_whiteout(&mut self, path: &[u8]) {
        self.whiteouts.remove(path);
    }

    fn is_whiteouted(&self, path: &[u8]) -> bool {
        self.whiteouts.contains(path)
    }

    fn record_whiteout(&mut self, path: Vec<u8>) {
        self.whiteouts.insert(path);
    }

    fn overlay_enabled(&self) -> bool {
        self.config.overlay.enabled && self.config.overlay.lower_root.is_some()
    }

    fn lower_root(&self) -> Option<&Path> {
        self.config.overlay.lower_root.as_deref()
    }

    fn lower_full_path(&self, path: &Path) -> Option<PathBuf> {
        self.lower_root().map(|root| {
            let rel = path.strip_prefix("/").unwrap_or(path);
            root.join(rel)
        })
    }

    fn lower_entry_exists(&self, path: &Path) -> bool {
        self.lower_full_path(path).map(|p| p.exists()).unwrap_or(false)
    }

    fn start_write_trace(
        &self,
        req: &Request,
        ino: u64,
        fh: u64,
        offset: i64,
        size: usize,
    ) -> Option<WriteTrace> {
        if !self.trace_writes {
            return None;
        }

        let inflight = self.inflight_writes.fetch_add(1, Ordering::SeqCst) + 1;
        let mut current = self.max_write_depth.load(Ordering::SeqCst);
        while inflight > current {
            match self.max_write_depth.compare_exchange(
                current,
                inflight,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(old) => current = old,
            }
        }

        debug!(
            target: "agentfs::write",
            event = "start",
            req_id = req.unique(),
            ino,
            fh,
            offset,
            size,
            inflight,
            max_inflight = self.max_write_depth.load(Ordering::SeqCst)
        );

        Some(WriteTrace::new(
            req.unique(),
            ino,
            fh,
            offset,
            size,
            Arc::clone(&self.inflight_writes),
            Arc::clone(&self.max_write_depth),
        ))
    }

    fn alloc_lower_handle(&mut self, file: File) -> u64 {
        let fh = self.next_lower_fh;
        self.next_lower_fh = self.next_lower_fh.saturating_add(1);
        self.lower_handles.insert(fh, LowerHandle { file });
        fh
    }

    #[inline]
    fn alloc_untracked_ephemeral_handle(&mut self) -> u64 {
        let fh = self.next_lower_fh;
        self.next_lower_fh = self.next_lower_fh.saturating_add(1);
        fh
    }

    fn alloc_ephemeral_handle(&mut self, ino: u64, pid: &PID, canonical_path: &[u8]) -> u64 {
        let fh = self.alloc_untracked_ephemeral_handle();
        // Hot metadata path: in non-overlay sync mode we can service writes/fsync by inode and
        // avoid per-file handle-index churn for create+write+close workloads.
        if self.config.overlay.enabled || self.async_writes_enabled {
            self.track_ephemeral_handle(ino, fh, pid, canonical_path);
        }
        fh
    }

    #[inline]
    fn is_untracked_ephemeral_handle(&self, fh: u64) -> bool {
        fh >= LOWER_HANDLE_BASE
            && !self.lower_handles.contains_key(&fh)
            && !self.handle_index.contains_key(&fh)
    }

    fn ensure_upper_parent_dirs(&mut self, pid: &PID, path: &Path) -> FsResult<()> {
        if !self.config.overlay.enabled {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            use std::path::Component;
            let mut current = PathBuf::from("/");
            for component in parent.components() {
                if let Component::Normal(name) = component {
                    current.push(name);
                    let upper_exists = self.core.has_upper_entry(pid, &current)?;
                    if upper_exists {
                        continue;
                    }
                    match self.core.mkdir(pid, &current, 0o755) {
                        Ok(()) => {}
                        Err(FsError::AlreadyExists) => {}
                        Err(err) => return Err(err),
                    }
                }
            }
        }
        Ok(())
    }

    fn copy_lower_to_upper(&mut self, pid: &PID, path: &Path, canonical: &[u8]) -> FsResult<()> {
        let lower_path = self.lower_full_path(path).ok_or(FsError::NotFound)?;
        if !lower_path.exists() {
            return Err(FsError::NotFound);
        }

        self.ensure_upper_parent_dirs(pid, path)?;

        let opts = OpenOptions {
            read: true,
            write: true,
            create: true,
            ..OpenOptions::default()
        };
        let handle = self.core.create(pid, path, &opts)?;

        let mut lower_file = File::open(&lower_path)?;
        let mut buffer = vec![0u8; 8192];
        let mut offset = 0u64;
        loop {
            let read_bytes = lower_file.read(&mut buffer)?;
            if read_bytes == 0 {
                break;
            }
            self.core.write(pid, handle, offset, &buffer[..read_bytes])?;
            offset += read_bytes as u64;
        }
        self.core.close(pid, handle)?;

        let metadata = std::fs::metadata(&lower_path)?;
        #[cfg(unix)]
        {
            let mode = metadata.permissions().mode();
            let _ = self.core.set_mode(pid, path, mode);
            let _ = self.core.set_owner(pid, path, metadata.uid() as u32, metadata.gid() as u32);
        }

        self.clear_whiteout(canonical);
        if let Ok((node_id, _)) = self.core.resolve_path_public(pid, path) {
            self.record_path_for_node(pid, canonical.to_vec(), node_id);
        }
        Ok(())
    }

    /// Remove a single path mapping and update canonical bookkeeping.
    fn remove_path_mapping(&mut self, pid: &PID, path: &[u8]) -> Option<RemovalOutcome> {
        let logical_path = self.path_from_bytes(path);
        let branch_scoped = self.should_branch_scope_target_path(pid, path, logical_path);
        let branch_id = branch_scoped.then(|| self.branch_id_for_pid(pid));

        let inode = if let Some(branch_id) = branch_id {
            self.branch_paths.remove(&(branch_id, path.to_vec()))?
        } else {
            self.paths.remove(path)?
        };
        if self.lower_only_inodes.remove(&inode) {
            self.inodes.remove(&inode);
            self.multi_path_inodes.remove(&inode);
            return None;
        }
        let node_id = match self.node_id_from_inode(inode) {
            Some(id) => id,
            None => {
                // Special entries don't participate in removal bookkeeping.
                return None;
            }
        };
        let removed_was_canonical =
            self.inodes.get(&inode).map(|p| p.as_ref() == path).unwrap_or(false);
        let mut has_other_bindings = false;

        if removed_was_canonical {
            let replacement_path =
                if branch_id.is_none() && !self.multi_path_inodes.contains(&inode) {
                    None
                } else if let Some(branch_id) = branch_id {
                    self.branch_paths
                        .iter()
                        .find(|((bid, _), &ino)| *bid == branch_id && ino == inode)
                        .map(|((_, replacement), _)| Arc::<[u8]>::from(replacement.as_slice()))
                } else {
                    self.paths
                        .iter()
                        .find(|(_, &ino)| ino == inode)
                        .map(|(replacement, _)| replacement.clone())
                };
            if let Some(replacement_path) = replacement_path {
                has_other_bindings = true;
                self.inodes.insert(inode, replacement_path);
            } else {
                self.inodes.remove(&inode);
                if branch_id.is_none() {
                    self.multi_path_inodes.remove(&inode);
                }
            }
        } else if self.inodes.contains_key(&inode) {
            has_other_bindings = true;
        }

        Some(RemovalOutcome {
            node_id,
            has_other_bindings,
        })
    }

    fn rewrite_cached_path_prefix(&mut self, pid: &PID, old_prefix: &[u8], new_prefix: &[u8]) {
        if old_prefix == new_prefix {
            return;
        }

        let branch_scoped =
            self.should_branch_scope_target_path(pid, old_prefix, self.path_from_bytes(old_prefix));
        let branch_id = branch_scoped.then(|| self.branch_id_for_pid(pid));

        let updates = if let Some(branch_id) = branch_id {
            self.branch_paths
                .iter()
                .filter_map(|((bid, path), inode)| {
                    if *bid != branch_id || !path.starts_with(old_prefix) {
                        return None;
                    }
                    let mut new_path = new_prefix.to_vec();
                    new_path.extend_from_slice(&path[old_prefix.len()..]);
                    Some((path.clone(), new_path, *inode))
                })
                .collect::<Vec<_>>()
        } else {
            self.paths
                .iter()
                .filter_map(|(path, inode)| {
                    if !path.starts_with(old_prefix) {
                        return None;
                    }
                    let mut new_path = new_prefix.to_vec();
                    new_path.extend_from_slice(&path[old_prefix.len()..]);
                    Some((path.as_ref().to_vec(), new_path, *inode))
                })
                .collect::<Vec<_>>()
        };

        for (old_path, new_path, inode) in updates {
            // Remove the old mapping if it still points at the inode we discovered.
            if let Some(branch_id) = branch_id {
                let old_key = (branch_id, old_path.clone());
                if self.branch_paths.get(&old_key).copied() == Some(inode) {
                    self.branch_paths.remove(&old_key);
                }
            } else if self.paths.get(old_path.as_slice()).copied() == Some(inode) {
                self.paths.remove(old_path.as_slice());
            }

            // If the new key is currently mapped to a different inode, it's stale.
            if let Some(branch_id) = branch_id {
                let new_key = (branch_id, new_path.clone());
                if let Some(existing) = self.branch_paths.get(&new_key).copied() {
                    if existing != inode {
                        self.branch_paths.remove(&new_key);
                    }
                }
                self.branch_paths.insert(new_key, inode);
            } else {
                if let Some(existing) = self.paths.get(new_path.as_slice()).copied() {
                    if existing != inode {
                        self.paths.remove(new_path.as_slice());
                    }
                }
                let new_key: Arc<[u8]> = new_path.clone().into();
                self.paths.insert(new_key.clone(), inode);
                if self.inodes.get(&inode).is_some_and(|p| p.as_ref() == old_path.as_slice()) {
                    self.inodes.insert(inode, new_key);
                }
            }

            if branch_id.is_some()
                && self.inodes.get(&inode).is_some_and(|p| p.as_ref() == old_path.as_slice())
            {
                self.inodes.insert(inode, new_path.clone().into());
            }

            if let Some(kind) = self.path_special_kinds.remove(old_path.as_slice()) {
                self.path_special_kinds.insert(new_path.clone(), kind);
            }

            if self.whiteouts.remove(old_path.as_slice()) {
                self.whiteouts.insert(new_path);
            }
        }
    }

    fn purge_by_canonical_path(
        &mut self,
        pid: &PID,
        canonical_path: &[u8],
        parent_hint: Option<u64>,
        name_hint: Option<&[u8]>,
    ) -> Option<RemovalOutcome> {
        let removal = self.remove_path_mapping(pid, canonical_path)?;
        self.clear_cached_special_kind(canonical_path);

        if !removal.has_other_bindings && self.overlay_enabled() {
            let inode = self.fuse_ino_from_node(removal.node_id);
            self.tombstoned_inodes.insert(inode);
            debug!(
                target: "agentfs::fuse",
                event = "inode_tombstone",
                ino = inode,
                path = %self.path_from_bytes(canonical_path).display()
            );
        }

        if let Some((parent_ino, name_os)) =
            self.resolve_parent_and_name(pid, canonical_path, parent_hint, name_hint)
        {
            let inode = self.fuse_ino_from_node(removal.node_id);
            let drop_inode = !removal.has_other_bindings;
            self.spawn_notifier_task(move |notifier| {
                if let Err(err) = notifier.inval_entry(parent_ino, &name_os) {
                    warn!(
                        target: "agentfs::fuse",
                        ino = inode,
                        parent = parent_ino,
                        name = %name_os.to_string_lossy(),
                        %err,
                        "failed to invalidate directory entry"
                    );
                }
                if drop_inode {
                    if let Err(err) = notifier.inval_inode(inode, 0, 0) {
                        warn!(
                            target: "agentfs::fuse",
                            ino = inode,
                            %err,
                            "failed to invalidate inode attributes"
                        );
                    }
                }
            });
        }

        Some(removal)
    }

    fn track_handle_with_mode(
        &mut self,
        ino: u64,
        fh: u64,
        pid: &PID,
        canonical_path: &[u8],
        core_handle: bool,
    ) {
        let target_path = (self.config.overlay.enabled
            && Self::is_branch_scoped_path_bytes(canonical_path))
        .then(|| Arc::<[u8]>::from(canonical_path));
        self.handle_index.insert(
            fh,
            HandleInfo {
                ino,
                pid: pid.as_u32(),
                core_handle,
                // Non-`target/` paths never need dirty-path invalidation tracking.
                target_marked_dirty: target_path.is_none(),
                target_path,
            },
        );
    }

    fn track_handle(&mut self, ino: u64, fh: u64, pid: &PID, canonical_path: &[u8]) {
        self.track_handle_with_mode(ino, fh, pid, canonical_path, true);
    }

    fn track_ephemeral_handle(&mut self, ino: u64, fh: u64, pid: &PID, canonical_path: &[u8]) {
        self.track_handle_with_mode(ino, fh, pid, canonical_path, false);
    }

    fn untrack_handle(&mut self, _ino: u64, fh: u64) {
        self.handle_index.remove(&fh);
        self.handle_write_states.remove(&fh);
    }

    fn handle_for_inode(&self, ino: u64) -> Option<(u64, PID)> {
        self.handle_index.iter().find_map(|(fh, info)| {
            if info.ino == ino {
                Some((*fh, PID::new(info.pid)))
            } else {
                None
            }
        })
    }

    fn pid_for_handle_or_request(&mut self, fh: u64, req: &Request) -> PID {
        if let Some(info) = self.handle_index.get(&fh) {
            PID::new(info.pid)
        } else {
            self.get_client_pid(req)
        }
    }

    fn write_context_for_handle_or_request(
        &mut self,
        fh: u64,
        ino: u64,
        req: &Request,
    ) -> (PID, Option<Arc<[u8]>>) {
        if let Some(info) = self.handle_index.get_mut(&fh) {
            let pid = PID::new(info.pid);
            let target_path = if info.target_marked_dirty {
                None
            } else if let Some(path) = info.target_path.as_ref() {
                info.target_marked_dirty = true;
                Some(path.clone())
            } else {
                None
            };
            return (pid, target_path);
        }

        // Fallback for unexpected handle/index divergence.
        let pid = self.get_client_pid(req);
        if !self.async_writes_enabled {
            return (pid, None);
        }
        let target_path = self
            .inode_to_path(ino)
            .filter(|path| Self::is_branch_scoped_path_bytes(path))
            .map(|path| Arc::<[u8]>::from(path.to_vec()));
        (pid, target_path)
    }

    #[inline]
    fn core_write_with_fast_path(
        &self,
        pid: &PID,
        ino: u64,
        fh: u64,
        handle_id: HandleId,
        offset: u64,
        data: &[u8],
    ) -> FsResult<usize> {
        // Preserve event fidelity and fallback semantics for non-default streams.
        // In overlay mode, writes can target lower-origin inodes that are remapped after copy-up;
        // keep handle-based writes there to avoid stale node-id ENOENTs.
        if !self.config.overlay.enabled
            && !self.config.track_events
            && self.handle_index.get(&fh).is_none_or(|info| info.ino == ino)
        {
            if let Some(node_id) = self.node_id_from_inode(ino) {
                return self.core.write_default_stream_by_node_id(pid, node_id, offset, data);
            }
        }
        self.core.write(pid, handle_id, offset, data)
    }

    fn handle_write_state(&self, fh: u64) -> Option<Arc<WriteHandleState>> {
        self.handle_write_states.get(&fh).cloned()
    }

    fn ensure_handle_write_state(&mut self, fh: u64) -> Arc<WriteHandleState> {
        self.handle_write_states
            .entry(fh)
            .or_insert_with(|| Arc::new(WriteHandleState::new()))
            .clone()
    }

    fn wait_for_handle_writes(&self, fh: u64) -> Result<(), i32> {
        if self.handle_write_states.is_empty() {
            return Ok(());
        }
        if let Some(state) = self.handle_write_state(fh) {
            state.wait_for_all();
            if let Some(errno) = state.current_error() {
                return Err(errno);
            }
        }
        Ok(())
    }

    fn forget_inode(&mut self, inode: u64) {
        if inode == FUSE_ROOT_ID || inode == AGENTFS_DIR_INO || inode == CONTROL_FILE_INO {
            return;
        }

        self.lookup_refcounts.remove(&inode);
        self.tombstoned_inodes.remove(&inode);

        if self.lower_only_inodes.remove(&inode) {
            self.inodes.remove(&inode);
            self.paths.retain(|_, &mut ino| ino != inode);
            self.branch_paths.retain(|_, mapped_ino| *mapped_ino != inode);
        }

        // Keep inode/path mappings even after FORGET.
        //
        // The kernel can still issue operations keyed by inode numbers (e.g., as parent inodes)
        // even after directory dentries are dropped. Since this adapter relies on inode→path
        // reconstruction for many operations, dropping these mappings can surface as spurious
        // ENOENT when the kernel continues to reference a valid parent inode.
    }

    /// Convert a path slice to a Path
    fn path_from_bytes<'a>(&self, path: &'a [u8]) -> &'a Path {
        Path::new(OsStr::from_bytes(path))
    }

    #[inline]
    fn build_child_path(parent: &[u8], name: &[u8]) -> Vec<u8> {
        let needs_slash = !parent.ends_with(b"/");
        let mut full_path =
            Vec::with_capacity(parent.len() + usize::from(needs_slash) + name.len());
        full_path.extend_from_slice(parent);
        if needs_slash {
            full_path.push(b'/');
        }
        full_path.extend_from_slice(name);
        full_path
    }

    /// M4: Create synthetic directory attributes for virtual directories
    fn make_virtual_dir_attr(&self, ino: u64) -> FileAttr {
        FileAttr {
            ino,
            size: 0,
            blocks: 0,
            atime: SystemTime::UNIX_EPOCH,
            mtime: SystemTime::UNIX_EPOCH,
            ctime: SystemTime::UNIX_EPOCH,
            crtime: SystemTime::UNIX_EPOCH,
            kind: FileType::Directory,
            perm: 0o755,
            nlink: 2,
            uid: self.process_uid,
            gid: self.process_gid,
            rdev: 0,
            blksize: 512,
            flags: 0,
        }
    }

    /// M4: Create synthetic file attributes for the control file
    fn make_control_file_attr(&self) -> FileAttr {
        FileAttr {
            ino: CONTROL_FILE_INO,
            size: 0,
            blocks: 0,
            atime: SystemTime::UNIX_EPOCH,
            mtime: SystemTime::UNIX_EPOCH,
            ctime: SystemTime::UNIX_EPOCH,
            crtime: SystemTime::UNIX_EPOCH,
            kind: FileType::RegularFile,
            perm: 0o600,
            nlink: 1,
            uid: self.process_uid,
            gid: self.process_gid,
            rdev: 0,
            blksize: 512,
            flags: 0,
        }
    }

    /// Convert FsCore Attributes to FUSE FileAttr
    fn attr_to_fuse(&mut self, attr: &Attributes, ino: u64) -> FileAttr {
        self.cache_special_kind_for_inode(ino, attr.special_kind.as_ref());
        let (kind, rdev) = if attr.is_dir {
            (FileType::Directory, 0)
        } else if attr.is_symlink {
            (FileType::Symlink, 0)
        } else if let Some(special) = &attr.special_kind {
            match special {
                agentfs_core::SpecialNodeKind::Fifo => (FileType::NamedPipe, 0),
                agentfs_core::SpecialNodeKind::CharDevice { dev } => {
                    (FileType::CharDevice, (*dev).try_into().unwrap_or(u32::MAX))
                }
                agentfs_core::SpecialNodeKind::BlockDevice { dev } => {
                    (FileType::BlockDevice, (*dev).try_into().unwrap_or(u32::MAX))
                }
                agentfs_core::SpecialNodeKind::Socket => (FileType::Socket, 0),
            }
        } else {
            (FileType::RegularFile, 0)
        };

        let mut file_attr = FileAttr {
            ino,
            size: attr.len,
            blocks: attr.len.div_ceil(512), // 512-byte blocks
            atime: SystemTime::UNIX_EPOCH
                + Duration::new(attr.times.atime.max(0) as u64, attr.times.atime_nsec),
            mtime: SystemTime::UNIX_EPOCH
                + Duration::new(attr.times.mtime.max(0) as u64, attr.times.mtime_nsec),
            ctime: SystemTime::UNIX_EPOCH
                + Duration::new(attr.times.ctime.max(0) as u64, attr.times.ctime_nsec),
            crtime: SystemTime::UNIX_EPOCH
                + Duration::new(
                    attr.times.birthtime.max(0) as u64,
                    attr.times.birthtime_nsec,
                ),
            kind,
            perm: attr.mode() as u16,
            nlink: attr.nlink.max(1),
            uid: attr.uid,
            gid: attr.gid,
            rdev,
            blksize: 512,
            flags: 0, // macOS specific
        };

        if ino == FUSE_ROOT_ID {
            file_attr.uid = self.config.security.default_uid;
            file_attr.gid = self.config.security.default_gid;
        }

        file_attr
    }

    fn stat_to_file_attr(&self, stat: &StatData, ino: u64) -> FileAttr {
        // Use mode_constant! macro for cross-platform compatibility (libc constants are u16 on
        // macOS but u32 on Linux)
        let kind = match stat.st_mode & mode_constant!(libc::S_IFMT) {
            m if m == mode_constant!(libc::S_IFDIR) => FileType::Directory,
            m if m == mode_constant!(libc::S_IFLNK) => FileType::Symlink,
            m if m == mode_constant!(libc::S_IFCHR) => FileType::CharDevice,
            m if m == mode_constant!(libc::S_IFBLK) => FileType::BlockDevice,
            m if m == mode_constant!(libc::S_IFIFO) => FileType::NamedPipe,
            m if m == mode_constant!(libc::S_IFSOCK) => FileType::Socket,
            _ => FileType::RegularFile,
        };

        let to_system_time = |secs: u64, nanos: u32| {
            SystemTime::UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_nanos(nanos as u64)
        };

        FileAttr {
            ino,
            size: stat.st_size,
            blocks: stat.st_blocks,
            atime: to_system_time(stat.st_atime, stat.st_atime_nsec),
            mtime: to_system_time(stat.st_mtime, stat.st_mtime_nsec),
            ctime: to_system_time(stat.st_ctime, stat.st_ctime_nsec),
            crtime: to_system_time(stat.st_ctime, stat.st_ctime_nsec),
            kind,
            perm: (stat.st_mode & 0o7777) as u16,
            nlink: stat.st_nlink,
            uid: stat.st_uid,
            gid: stat.st_gid,
            rdev: stat.st_rdev as u32,
            blksize: stat.st_blksize,
            flags: 0,
        }
    }

    fn open_flags(&self, direct_io: bool) -> u32 {
        if self.force_direct_io || direct_io {
            FOPEN_DIRECT_IO
        } else {
            0
        }
    }

    // Linux-only passthrough methods (require abi-7-40 feature)
    #[cfg(target_os = "linux")]
    fn passthrough_active(&self) -> bool {
        self.enable_passthrough && self.passthrough_ready
    }

    #[cfg(not(target_os = "linux"))]
    fn passthrough_active(&self) -> bool {
        false // Passthrough not supported on macOS
    }

    #[cfg(target_os = "linux")]
    #[cfg(target_os = "linux")]
    fn log_passthrough_stats(&self) {
        if !self.enable_passthrough {
            return;
        }
        let snapshot = self.passthrough_metrics.snapshot();
        info!(
            target: "agentfs::fuse",
            attempts = snapshot.attempts,
            successes = snapshot.successes,
            not_ready = snapshot.not_ready,
            missing_path = snapshot.missing_path,
            open_failed = snapshot.open_failed,
            ioctl_failed = snapshot.ioctl_failed,
            "passthrough metrics snapshot"
        );
    }

    #[cfg(not(target_os = "linux"))]
    fn log_passthrough_stats(&self) {
        // Passthrough not supported on macOS
    }

    #[cfg(target_os = "linux")]
    fn maybe_refresh_passthrough_metadata(&self, fh: u64) {
        let Some(state) = self.passthrough_handles.get(&fh) else {
            return;
        };
        if !state.writable {
            return;
        }

        let result = if let Some(file) = state.backing_file.as_ref() {
            self.core.refresh_backing_len_from_file(HandleId(fh), file)
        } else {
            self.core.refresh_backing_len(HandleId(fh))
        };

        if let Err(err) = result {
            warn!(
                target: "agentfs::fuse",
                fh,
                ?err,
                "failed to refresh metadata for passthrough handle"
            );
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[allow(dead_code)] // Stub to maintain API parity with Linux
    fn maybe_refresh_passthrough_metadata(&self, _fh: u64) {
        // Passthrough not supported on macOS
    }

    #[cfg(target_os = "linux")]
    fn try_passthrough_open(
        &mut self,
        req: PassthroughOpenRequest<'_>,
        reply: ReplyOpen,
    ) -> Result<(), ReplyOpen> {
        let PassthroughOpenRequest {
            ino,
            user_path,
            handle_id,
            options,
            open_flags,
        } = req;
        self.passthrough_metrics.record_attempt();
        if !self.passthrough_active() {
            debug!(
                target: "agentfs::fuse",
                ino,
                fh = handle_id.0,
                path = %user_path.display(),
                reason = "not_ready",
                "passthrough disabled or unsupported"
            );
            self.passthrough_metrics.record_not_ready();
            return Err(reply);
        }

        let write_intent = options.write || options.append || options.truncate;
        if write_intent && !self.enable_passthrough_writable {
            debug!(
                target: "agentfs::fuse",
                ino,
                fh = handle_id.0,
                path = %user_path.display(),
                reason = "write_intent",
                "passthrough skipped (write intent)"
            );
            return Err(reply);
        }

        match self.core.is_handle_clean(handle_id) {
            Ok(is_clean) => {
                if write_intent {
                    if is_clean {
                        debug!(
                            target: "agentfs::fuse",
                            ino,
                            fh = handle_id.0,
                            path = %user_path.display(),
                            reason = "write_requires_dirty",
                            "passthrough skipped (write intent on clean stream)"
                        );
                        return Err(reply);
                    }
                } else if !is_clean {
                    debug!(
                        target: "agentfs::fuse",
                        ino,
                        fh = handle_id.0,
                        path = %user_path.display(),
                        reason = "dirty",
                        "passthrough skipped (dirty branch-local stream)"
                    );
                    return Err(reply);
                }
            }
            Err(err) => {
                debug!(
                    target: "agentfs::fuse",
                    ino,
                    fh = handle_id.0,
                    path = %user_path.display(),
                    ?err,
                    reason = "clean_check_failed",
                    "passthrough skipped (clean check failed)"
                );
                return Err(reply);
            }
        }

        let requires_data_path = options.read || options.write || options.append;
        if !requires_data_path {
            debug!(
                target: "agentfs::fuse",
                ino,
                fh = handle_id.0,
                path = %user_path.display(),
                reason = "metadata_only",
                "passthrough skipped (metadata access)"
            );
            return Err(reply);
        }

        let file = match self.core.open_passthrough_backing_file(handle_id, options) {
            Ok(file) => file,
            Err(err) => {
                let Some(path) = self.core.handle_backing_path(handle_id) else {
                    debug!(
                        target: "agentfs::fuse",
                        ino,
                        fh = handle_id.0,
                        path = %user_path.display(),
                        reason = "missing_content",
                        "passthrough skipped (no backing file path)"
                    );
                    self.passthrough_metrics.record_missing_path();
                    return Err(reply);
                };

                debug!(
                    target: "agentfs::fuse",
                    ino,
                    fh = handle_id.0,
                    path = %user_path.display(),
                    backing = %path.display(),
                    %err,
                    reason = "open_failed",
                    "passthrough backing open failed"
                );
                self.passthrough_metrics.record_open_failed();
                warn!(
                    target: "agentfs::fuse",
                    fh = handle_id.0,
                    path = %path.display(),
                    %err,
                    "failed to open backing file for passthrough"
                );
                return Err(reply);
            }
        };

        let backing_id = match reply.open_backing(&file) {
            Ok(id) => id,
            Err(err) => {
                let backing = self.core.handle_backing_path(handle_id);
                debug!(
                    target: "agentfs::fuse",
                    ino,
                    fh = handle_id.0,
                    path = %user_path.display(),
                    backing = ?backing,
                    %err,
                    reason = "ioctl_failed",
                    "open_backing ioctl failed"
                );
                self.passthrough_metrics.record_ioctl_failed();
                warn!(
                    target: "agentfs::fuse",
                    fh = handle_id.0,
                    %err,
                    "open_backing ioctl failed"
                );
                if matches!(err.raw_os_error(), Some(libc::EPERM) | Some(libc::EACCES)) {
                    self.passthrough_ready = false;
                    warn!(
                        target: "agentfs::fuse",
                        "Passthrough disabled after permission error (requires CAP_SYS_ADMIN on /dev/fuse connection)"
                    );
                    self.log_passthrough_stats();
                }
                return Err(reply);
            }
        };

        let fh = handle_id.0;
        let writable = options.write || options.append || options.truncate;
        let backing_file = if writable { Some(file) } else { None };
        self.passthrough_handles.insert(
            fh,
            PassthroughHandle {
                backing: backing_id,
                backing_file,
                writable,
            },
        );

        if let Some(state) = self.passthrough_handles.get(&fh) {
            debug!(
                target: "agentfs::fuse",
                ino,
                fh,
                path = %user_path.display(),
                writable,
                "passthrough enabled"
            );
            self.passthrough_metrics.record_success();
            reply.opened_passthrough(fh, open_flags, &state.backing);
            Ok(())
        } else {
            Err(reply)
        }
    }

    #[cfg(target_os = "linux")]
    fn try_passthrough_create(
        &mut self,
        req: PassthroughOpenRequest<'_>,
        reply: ReplyCreate,
        ttl: &Duration,
        attr: &FileAttr,
        generation: u64,
    ) -> Result<(), ReplyCreate> {
        let PassthroughOpenRequest {
            ino,
            user_path,
            handle_id,
            options,
            open_flags,
        } = req;

        self.passthrough_metrics.record_attempt();
        if !self.passthrough_active() {
            self.passthrough_metrics.record_not_ready();
            return Err(reply);
        }

        let write_intent = options.write || options.append || options.truncate;
        if write_intent && !self.enable_passthrough_writable {
            return Err(reply);
        }

        match self.core.is_handle_clean(handle_id) {
            Ok(is_clean) => {
                if write_intent {
                    if is_clean {
                        return Err(reply);
                    }
                } else if !is_clean {
                    return Err(reply);
                }
            }
            Err(_) => return Err(reply),
        }

        let requires_data_path = options.read || options.write || options.append;
        if !requires_data_path {
            return Err(reply);
        }

        let file = match self.core.open_passthrough_backing_file(handle_id, options) {
            Ok(file) => file,
            Err(err) => {
                let Some(path) = self.core.handle_backing_path(handle_id) else {
                    self.passthrough_metrics.record_missing_path();
                    return Err(reply);
                };

                debug!(
                    target: "agentfs::fuse",
                    ino,
                    fh = handle_id.0,
                    path = %user_path.display(),
                    backing = %path.display(),
                    %err,
                    reason = "open_failed",
                    "passthrough backing open failed"
                );
                self.passthrough_metrics.record_open_failed();
                return Err(reply);
            }
        };

        let backing_id = match reply.open_backing(&file) {
            Ok(id) => id,
            Err(err) => {
                let backing = self.core.handle_backing_path(handle_id);
                debug!(
                    target: "agentfs::fuse",
                    ino,
                    fh = handle_id.0,
                    path = %user_path.display(),
                    backing = ?backing,
                    %err,
                    reason = "ioctl_failed",
                    "open_backing ioctl failed"
                );
                self.passthrough_metrics.record_ioctl_failed();
                if matches!(err.raw_os_error(), Some(libc::EPERM) | Some(libc::EACCES)) {
                    self.passthrough_ready = false;
                    warn!(
                        target: "agentfs::fuse",
                        "Passthrough disabled after permission error (requires CAP_SYS_ADMIN on /dev/fuse connection)"
                    );
                    self.log_passthrough_stats();
                }
                return Err(reply);
            }
        };

        let fh = handle_id.0;
        let backing_file = if write_intent { Some(file) } else { None };
        self.passthrough_handles.insert(
            fh,
            PassthroughHandle {
                backing: backing_id,
                backing_file,
                writable: write_intent,
            },
        );

        if let Some(state) = self.passthrough_handles.get(&fh) {
            self.passthrough_metrics.record_success();
            reply.created_passthrough(ttl, attr, generation, fh, open_flags, &state.backing);
            Ok(())
        } else {
            Err(reply)
        }
    }

    /// macOS stub for try_passthrough_open - passthrough not supported on macOS
    #[cfg(not(target_os = "linux"))]
    fn try_passthrough_open(
        &mut self,
        _req: PassthroughOpenRequest<'_>,
        reply: ReplyOpen,
    ) -> Result<(), ReplyOpen> {
        Err(reply) // Passthrough not supported on macOS
    }

    #[cfg(not(target_os = "linux"))]
    fn try_passthrough_create(
        &mut self,
        _req: PassthroughOpenRequest<'_>,
        reply: ReplyCreate,
        _ttl: &Duration,
        _attr: &FileAttr,
        _generation: u64,
    ) -> Result<(), ReplyCreate> {
        Err(reply)
    }

    /// Convert FUSE flags to OpenOptions
    fn fuse_flags_to_options(&self, flags: i32) -> OpenOptions {
        use libc::{O_APPEND, O_CREAT, O_RDWR, O_TRUNC, O_WRONLY};

        let mut options = OpenOptions::default();

        // Linux FUSE does not provide Windows-style share modes; leave the share vector empty
        // so AgentFS core treats the handle as sharing all access types (see share_allows()).

        // Access mode
        if flags & O_RDWR != 0 {
            options.read = true;
            options.write = true;
        } else if flags & O_WRONLY != 0 {
            options.write = true;
        } else {
            options.read = true;
        }

        // Creation flags
        if flags & O_CREAT != 0 {
            options.create = true;
        }
        // Note: O_EXCL (create_new) is not directly supported in agentfs_core::OpenOptions
        // This would need to be handled at a higher level
        if flags & O_TRUNC != 0 {
            options.truncate = true;
        }
        if flags & O_APPEND != 0 {
            options.append = true;
        }

        options
    }

    fn process_owner_uid(pid: u32) -> Option<u32> {
        let proc_path = format!("/proc/{pid}");
        std::fs::metadata(proc_path).ok().map(|meta| meta.uid())
    }

    fn caller_can_target_pid(caller_uid: u32, caller_pid: u32, target_pid: u32) -> bool {
        if caller_uid == 0 || caller_pid == target_pid {
            return true;
        }
        Self::process_owner_uid(target_pid)
            .map(|target_uid| target_uid == caller_uid)
            .unwrap_or(false)
    }

    #[cfg(test)]
    fn handle_control_ioctl(&mut self, data: &[u8]) -> Result<Vec<u8>, c_int> {
        self.handle_control_ioctl_with_caller(data, 0, 0)
    }

    fn handle_control_ioctl_with_caller(
        &mut self,
        data: &[u8],
        caller_uid: u32,
        caller_pid: u32,
    ) -> Result<Vec<u8>, c_int> {
        use agentfs_proto::*;

        let request: Request = <Request as Decode>::from_ssz_bytes(data).map_err(|e| {
            error!("Failed to decode SSZ control request: {:?}", e);
            EINVAL
        })?;

        // Validate request structure
        if let Err(e) = validate_request(&request) {
            error!("Request validation failed: {}", e);
            let response = Response::error(format!("{}", e), Some(EINVAL as u32));
            return Ok(<Response as Encode>::as_ssz_bytes(&response));
        }

        match request {
            Request::SnapshotCreate((_, req)) => {
                let name_str = req.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
                match self.core.snapshot_create(name_str.as_deref()) {
                    Ok(snapshot_id) => {
                        self.reset_target_tracking_for_branch(BranchId::DEFAULT);
                        // Get snapshot name from the list (inefficient but works for now)
                        let snapshots = self.core.snapshot_list();
                        let name = snapshots
                            .iter()
                            .find(|(id, _)| *id == snapshot_id)
                            .and_then(|(_, name)| name.clone());

                        let response = Response::snapshot_create(SnapshotInfo {
                            id: snapshot_id.to_string().into_bytes(),
                            name: name.map(|s| s.into_bytes()),
                        });
                        Ok(<Response as Encode>::as_ssz_bytes(&response))
                    }
                    Err(e) => {
                        let errno = match e {
                            FsError::NotFound => ENOENT,
                            FsError::AlreadyExists => EEXIST,
                            FsError::AccessDenied => EACCES,

                            FsError::OperationNotPermitted => EPERM,
                            FsError::InvalidArgument => EINVAL,
                            _ => EIO,
                        };
                        let response = Response::error(format!("{:?}", e), Some(errno as u32));
                        Ok(<Response as Encode>::as_ssz_bytes(&response))
                    }
                }
            }
            Request::SnapshotList(_) => {
                let snapshots = self.core.snapshot_list();
                let snapshot_infos: Vec<SnapshotInfo> = snapshots
                    .into_iter()
                    .map(|(id, name)| SnapshotInfo {
                        id: id.to_string().into_bytes(),
                        name: name.map(|s| s.into_bytes()),
                    })
                    .collect();

                let response = Response::snapshot_list(snapshot_infos);
                Ok(response.as_ssz_bytes())
            }
            Request::BranchCreate((_, req)) => {
                let from_str = String::from_utf8_lossy(&req.from).to_string();
                let name_str = req.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
                match self.core.branch_create_from_snapshot(
                    from_str.parse().map_err(|_| EINVAL)?,
                    name_str.as_deref(),
                ) {
                    Ok(branch_id) => {
                        self.reset_target_tracking_for_branch(branch_id);
                        // Get branch info from the list
                        let branches = self.core.branch_list();
                        let info = branches.iter().find(|b| b.id == branch_id).ok_or(EIO)?;

                        let response = Response::branch_create(BranchInfo {
                            id: info.id.to_string().into_bytes(),
                            name: info.name.clone().map(|s| s.into_bytes()),
                            parent: info
                                .parent
                                .map(|p| p.to_string())
                                .unwrap_or_default()
                                .into_bytes(),
                        });
                        Ok(<Response as Encode>::as_ssz_bytes(&response))
                    }
                    Err(e) => {
                        let errno = match e {
                            FsError::NotFound => ENOENT,
                            FsError::AlreadyExists => EEXIST,
                            FsError::AccessDenied => EACCES,

                            FsError::OperationNotPermitted => EPERM,
                            FsError::InvalidArgument => EINVAL,
                            _ => EIO,
                        };
                        let response = Response::error(format!("{:?}", e), Some(errno as u32));
                        Ok(<Response as Encode>::as_ssz_bytes(&response))
                    }
                }
            }
            Request::BranchBind((_, req)) => {
                let default_pid = if caller_pid == 0 {
                    std::process::id()
                } else {
                    caller_pid
                };
                let pid = req.pid.unwrap_or(default_pid);
                if !Self::caller_can_target_pid(caller_uid, default_pid, pid) {
                    let response =
                        Response::error("Operation not permitted".to_string(), Some(EPERM as u32));
                    return Ok(<Response as Encode>::as_ssz_bytes(&response));
                }
                let branch_str = String::from_utf8_lossy(&req.branch).to_string();
                let branch_id = branch_str.parse().map_err(|_| EINVAL)?;

                match self.core.bind_process_to_branch_for_interpose_with_pid(branch_id, pid) {
                    Ok(()) => {
                        self.pid_branch_cache.insert(pid, branch_id);
                        self.last_branch_id = branch_id;
                        self.last_branch_pid = pid;
                        let response = Response::branch_bind(req.branch.clone(), pid);
                        Ok(<Response as Encode>::as_ssz_bytes(&response))
                    }
                    Err(e) => {
                        let errno = match e {
                            FsError::NotFound => ENOENT,
                            FsError::AlreadyExists => EEXIST,
                            FsError::AccessDenied => EACCES,

                            FsError::OperationNotPermitted => EPERM,
                            FsError::InvalidArgument => EINVAL,
                            _ => EIO,
                        };
                        let response = Response::error(format!("{:?}", e), Some(errno as u32));
                        Ok(<Response as Encode>::as_ssz_bytes(&response))
                    }
                }
            }
            // F18: BranchDelete - Delete a branch and reclaim its storage.
            // This is used during sandbox cleanup to explicitly free AgentFS resources.
            Request::BranchDelete((_, req)) => {
                let branch_str = String::from_utf8_lossy(&req.branch).to_string();
                let branch_id = branch_str.parse().map_err(|_| EINVAL)?;

                // Use the force flag from the request (default: don't force)
                let force = req.force;
                match self.core.branch_delete(branch_id, force) {
                    Ok(bytes_reclaimed) => {
                        let response = Response::branch_delete(req.branch.clone(), bytes_reclaimed);
                        Ok(<Response as Encode>::as_ssz_bytes(&response))
                    }
                    Err(e) => {
                        let errno = match e {
                            FsError::NotFound => ENOENT,
                            FsError::Busy => EBUSY, // Branch has bound processes
                            FsError::AccessDenied => EACCES,
                            FsError::OperationNotPermitted => EPERM,
                            FsError::InvalidArgument => EINVAL,
                            _ => EIO,
                        };
                        let response = Response::error(format!("{:?}", e), Some(errno as u32));
                        Ok(<Response as Encode>::as_ssz_bytes(&response))
                    }
                }
            }
            // F18: BranchUnbind - Unbind a process from its current branch.
            // Note: The protocol unbinds by PID, returning the previous branch binding.
            Request::BranchUnbind((_, req)) => {
                let default_pid = if caller_pid == 0 {
                    std::process::id()
                } else {
                    caller_pid
                };
                let pid = req.pid.unwrap_or(default_pid);
                if !Self::caller_can_target_pid(caller_uid, default_pid, pid) {
                    let response =
                        Response::error("Operation not permitted".to_string(), Some(EPERM as u32));
                    return Ok(<Response as Encode>::as_ssz_bytes(&response));
                }

                // Get the current branch binding for this PID before unbinding
                let previous_branch = self
                    .core
                    .get_process_branch_binding(pid)
                    .map(|id| id.to_string().into_bytes())
                    .unwrap_or_default();

                match self.core.unbind_process_for_interpose_with_pid(pid) {
                    Ok(()) => {
                        self.pid_branch_cache.remove(&pid);
                        self.last_branch_pid = 0;
                        self.last_branch_id = BranchId::DEFAULT;
                        let response = Response::branch_unbind(pid, previous_branch);
                        Ok(<Response as Encode>::as_ssz_bytes(&response))
                    }
                    Err(e) => {
                        let errno = match e {
                            FsError::NotFound => ENOENT, // Process not bound
                            FsError::AccessDenied => EACCES,
                            FsError::OperationNotPermitted => EPERM,
                            FsError::InvalidArgument => EINVAL,
                            _ => EIO,
                        };
                        let response = Response::error(format!("{:?}", e), Some(errno as u32));
                        Ok(<Response as Encode>::as_ssz_bytes(&response))
                    }
                }
            }
            _ => {
                // For now, only handle the basic control operations mentioned in the milestone
                let response =
                    Response::error("Unsupported operation".to_string(), Some(ENOTSUP as u32));
                Ok(response.as_ssz_bytes())
            }
        }
    }

    fn extract_framed_payload(data: &[u8]) -> Result<&[u8], c_int> {
        if data.len() < 4 {
            return Err(EINVAL);
        }
        let mut len_bytes = [0u8; 4];
        len_bytes.copy_from_slice(&data[..4]);
        let payload_len = u32::from_le_bytes(len_bytes) as usize;
        let end = 4 + payload_len;
        if payload_len == 0 || end > data.len() {
            return Err(EINVAL);
        }
        Ok(&data[4..end])
    }

    fn frame_response_bytes(mut payload: Vec<u8>) -> Vec<u8> {
        let mut framed = Vec::with_capacity(payload.len() + 4);
        framed.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        framed.append(&mut payload);
        framed
    }
}

fn write_worker_count() -> usize {
    if let Ok(value) = std::env::var("AGENTFS_FUSE_WRITE_THREADS") {
        value
            .parse::<usize>()
            .ok()
            .and_then(|n| if n == 0 { None } else { Some(n) })
            .unwrap_or_else(|| thread::available_parallelism().map(|p| p.get()).unwrap_or(1))
    } else {
        thread::available_parallelism().map(|p| p.get()).unwrap_or(1).max(2)
    }
}

const DEFAULT_MAX_WRITE_BYTES: u32 = 4 * 1024 * 1024;
const DEFAULT_MAX_BACKGROUND: u16 = 64;
const MAX_SUPPORTED_WRITE_BYTES: u32 = 16 * 1024 * 1024;

fn desired_max_write_bytes() -> u32 {
    std::env::var("AGENTFS_FUSE_MAX_WRITE")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|value| *value > 0)
        .map(|value| value.min(MAX_SUPPORTED_WRITE_BYTES))
        .unwrap_or(DEFAULT_MAX_WRITE_BYTES)
}

fn desired_max_background() -> u16 {
    std::env::var("AGENTFS_FUSE_MAX_BACKGROUND")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_MAX_BACKGROUND)
}

fn configure_max_write(config: &mut fuser::KernelConfig) -> (u32, bool) {
    let desired = desired_max_write_bytes();
    match config.set_max_write(desired) {
        Ok(_) => (desired, false),
        Err(limit) => {
            let _ = config.set_max_write(limit);
            (limit, true)
        }
    }
}

fn configure_max_background(config: &mut fuser::KernelConfig) -> (u16, bool) {
    let desired = desired_max_background();
    match config.set_max_background(desired) {
        Ok(_) => (desired, false),
        Err(limit) => {
            let _ = config.set_max_background(limit);
            (limit, true)
        }
    }
}

fn desired_congestion_threshold(max_background: u16) -> u16 {
    let numerator = 3u32 * max_background as u32;
    let denominator = 4u32;
    let mut value = (numerator / denominator).max(1) as u16;
    if value == 0 {
        value = 1;
    }
    value
}

fn configure_congestion_threshold(
    config: &mut fuser::KernelConfig,
    max_background: u16,
) -> (u16, bool) {
    let desired = desired_congestion_threshold(max_background);
    match config.set_congestion_threshold(desired) {
        Ok(_) => (desired, false),
        Err(limit) => {
            let _ = config.set_congestion_threshold(limit);
            (limit, true)
        }
    }
}

impl Drop for AgentFsFuse {
    fn drop(&mut self) {
        self.log_passthrough_stats();
    }
}

impl fuser::Filesystem for AgentFsFuse {
    fn init(&mut self, _req: &Request, config: &mut fuser::KernelConfig) -> Result<(), c_int> {
        match config.add_capabilities(FUSE_POSIX_LOCKS_FLAG) {
            Ok(()) => info!("Requested kernel POSIX locking capability (FUSE_POSIX_LOCKS)"),
            Err(missing) => warn!(
                "Kernel rejected POSIX locking capability (missing bits: {:#x})",
                missing
            ),
        }

        match config.add_capabilities(FUSE_FLOCK_LOCKS_FLAG) {
            Ok(()) => info!("Requested kernel BSD flock locking capability (FUSE_FLOCK_LOCKS)"),
            Err(missing) => warn!(
                "Kernel rejected flock locking capability (missing bits: {:#x})",
                missing
            ),
        }

        // Linux-only passthrough capability negotiation
        #[cfg(target_os = "linux")]
        {
            if self.enable_passthrough {
                match config.add_capabilities(FUSE_PASSTHROUGH) {
                    Ok(()) => {
                        self.passthrough_ready = true;
                        info!("Passthrough capability negotiated with kernel");
                        // Passthrough requires max_stack_depth >= 1; default is 0 which disables it.
                        // Use the kernel max (2) to permit backing files that are themselves stacked.
                        if let Err(limit) = config.set_max_stack_depth(2) {
                            let _ = config.set_max_stack_depth(limit);
                            warn!(
                                target: "agentfs::fuse",
                                requested = 2,
                                applied = limit,
                                "Failed to set max_stack_depth to requested value; clamped"
                            );
                        } else {
                            info!(
                                target: "agentfs::fuse",
                                max_stack_depth = 2,
                                "Configured passthrough stack depth"
                            );
                        }
                    }
                    Err(unsupported) => {
                        self.passthrough_ready = false;
                        warn!(
                            "Kernel rejected passthrough capability bits: {:#x}",
                            unsupported
                        );
                    }
                }
            } else {
                self.passthrough_ready = false;
            }
            if self.enable_passthrough && !self.passthrough_ready {
                self.log_passthrough_stats();
            }
        }

        if self.force_direct_io {
            info!("Forcing DIRECT_IO on all regular file handles (kernel page cache bypass)");
        }
        if self.config.cache.writeback_cache {
            match config.add_capabilities(FUSE_WRITEBACK_CACHE_FLAG) {
                Ok(()) => info!("Requested kernel writeback cache capability"),
                Err(missing) => warn!(
                    "Kernel rejected writeback cache capability (missing bits: {:#x})",
                    missing
                ),
            }
        }

        let (max_write, clamped_write) = configure_max_write(config);
        if clamped_write {
            warn!(
                "Kernel limited max_write to {} bytes (desired {}).",
                max_write,
                desired_max_write_bytes()
            );
        } else {
            info!("Configured FUSE max_write={} bytes", max_write);
        }

        let (max_background, clamped_background) = configure_max_background(config);
        if clamped_background {
            warn!(
                "Kernel limited max_background to {} (desired {}).",
                max_background,
                desired_max_background()
            );
        } else {
            info!("Configured FUSE max_background={}", max_background);
        }

        let (congestion, clamped_congestion) =
            configure_congestion_threshold(config, max_background);
        if clamped_congestion {
            warn!(
                "Kernel limited congestion_threshold to {} (derived from max_background={}).",
                congestion, max_background
            );
        } else {
            info!("Configured FUSE congestion_threshold={}", congestion);
        }

        info!(
            "AgentFS FUSE adapter initialized (write_threads={}, trace_writes={})",
            self.write_dispatcher.handles.len(),
            self.trace_writes
        );
        Ok(())
    }

    fn destroy(&mut self) {
        info!("AgentFS FUSE adapter destroyed");
    }

    fn getlk(
        &mut self,
        req: &Request<'_>,
        _ino: u64,
        fh: u64,
        _lock_owner: u64,
        start: u64,
        end: u64,
        _typ: i32,
        _pid: u32,
        reply: ReplyLock,
    ) {
        // AgentFS supports branch-isolated locks through `setlk`, but does not currently expose
        // lock ownership details. Treat the range as unlocked.
        //
        // Note: fuser's default behaviour (ENOSYS) enables kernel-local locks keyed by inode,
        // which breaks branch isolation because AgentFS uses path-stable inode numbers.
        let _ = self.get_client_pid(req);
        let _ = fh;
        reply.locked(start, end, libc::F_UNLCK, 0);
    }

    fn setlk(
        &mut self,
        req: &Request<'_>,
        _ino: u64,
        fh: u64,
        _lock_owner: u64,
        start: u64,
        end: u64,
        typ: i32,
        _pid: u32,
        sleep: bool,
        reply: ReplyEmpty,
    ) {
        // Implement POSIX byte-range locking using AgentFS-core's lock manager.
        //
        // This ensures locks are isolated per-branch because the core tracks locks by NodeId,
        // while the FUSE adapter intentionally uses path-stable inode numbers for caching.
        let _ = self.get_client_pid(req);

        if self.lower_handles.contains_key(&fh) {
            reply.error(ENOTSUP);
            return;
        }

        let handle_id = HandleId(fh);
        let len = end.saturating_sub(start).saturating_add(1);

        match typ {
            libc::F_RDLCK | libc::F_WRLCK => {
                let kind = if typ == libc::F_RDLCK {
                    LockKind::Shared
                } else {
                    LockKind::Exclusive
                };
                let range = LockRange {
                    offset: start,
                    len,
                    kind,
                };
                loop {
                    match self.core.lock(handle_id, range) {
                        Ok(()) => {
                            reply.ok();
                            return;
                        }
                        Err(FsError::Busy) if sleep => {
                            // F_SETLKW-style request: keep waiting in userspace because
                            // remote POSIX locking delegates blocking semantics to the daemon.
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(FsError::Busy) => {
                            reply.error(EAGAIN);
                            return;
                        }
                        Err(err) => {
                            reply.error(errno_from_fs_error(&err));
                            return;
                        }
                    }
                }
            }
            libc::F_UNLCK => {
                // Unlock must clear both shared and exclusive locks for the given range.
                for kind in [LockKind::Shared, LockKind::Exclusive] {
                    if let Err(err) = self.core.unlock(
                        handle_id,
                        LockRange {
                            offset: start,
                            len,
                            kind,
                        },
                    ) {
                        match err {
                            FsError::InvalidArgument => {}
                            other => {
                                reply.error(errno_from_fs_error(&other));
                                return;
                            }
                        }
                    }
                }
                reply.ok();
            }
            _ => reply.error(EINVAL),
        }
    }

    fn forget(&mut self, _req: &Request, ino: u64, nlookup: u64) {
        if !self.overlay_enabled() {
            return;
        }
        if !Self::track_lookups_for(ino) {
            return;
        }
        if self.drop_lookup(ino, nlookup) {
            self.forget_inode(ino);
        }
    }

    fn batch_forget(&mut self, _req: &Request, nodes: &[fuse_forget_one]) {
        if !self.overlay_enabled() {
            return;
        }
        for node in nodes {
            let ino = node.nodeid;
            if !Self::track_lookups_for(ino) {
                continue;
            }
            if self.drop_lookup(ino, node.nlookup) {
                self.forget_inode(ino);
            }
        }
    }

    fn lookup(&mut self, req: &Request, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let name_bytes = name.as_bytes();

        if name_bytes.len() > NAME_MAX {
            reply.error(ENAMETOOLONG);
            return;
        }

        // M4: Handle virtual directory lookups
        // Root directory lookups: "branches" and ".agentfs"
        if parent == ROOT_INO {
            if name == "branches" {
                let attr = self.make_virtual_dir_attr(BRANCHES_INO);
                reply.entry(&self.entry_ttl, &attr, 0);
                return;
            }
            if name == ".agentfs" {
                let attr = self.make_virtual_dir_attr(AGENTFS_DIR_INO);
                reply.entry(&self.entry_ttl, &attr, 0);
                return;
            }
            // Not a virtual directory - fall through to check the core filesystem
            // for actual files that may have been created at the root level
            // (e.g., overlay mode with workspace_roots=["/"])
        }

        // /.agentfs directory lookups: "control"
        if parent == AGENTFS_DIR_INO {
            if name == "control" {
                let attr = self.make_control_file_attr();
                reply.entry(&self.entry_ttl, &attr, 0);
                return;
            }
            // Unknown entry in .agentfs
            reply.error(ENOENT);
            return;
        }

        // /branches directory lookups: validate branch ID format
        if parent == BRANCHES_INO {
            let name_str = match name.to_str() {
                Some(s) => s,
                None => {
                    reply.error(ENOENT);
                    return;
                }
            };

            // Try to parse as 16-hex BranchId
            let branch_id = match name_str.parse::<BranchId>() {
                Ok(id) => id,
                Err(_) => {
                    reply.error(ENOENT);
                    return;
                }
            };

            // Check if branch exists
            let branches = self.core.branch_list();
            if !branches.iter().any(|b| b.id == branch_id) {
                reply.error(ENOENT);
                return;
            }

            // Return synthetic directory for branch root
            // Use "/" as the path for the branch root
            let attr = self.make_virtual_dir_attr(generate_inode(branch_id, Path::new("/")));
            reply.entry(&self.entry_ttl, &attr, 0);
            return;
        }

        // For non-virtual paths we need the caller PID.
        let client_pid = self.request_pid_for_non_overlay_fast_path(req);
        let parent_path = self.inode_to_path_arc(parent);

        let parent_path = match parent_path {
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };
        let parent_path_bytes = parent_path.as_ref();

        if !self.overlay_enabled() {
            if let Some(parent_node_id) =
                self.resolve_parent_node_id_fast(&client_pid, parent, parent_path_bytes)
            {
                match self.core.lookup_child_by_id_name(&client_pid, parent_node_id, name_bytes) {
                    Ok((node_id, attr)) => {
                        let ino = self.fuse_ino_from_node(node_id);
                        if !self.inodes.contains_key(&ino) || self.multi_path_inodes.contains(&ino)
                        {
                            let full_path = Self::build_child_path(parent_path_bytes, name_bytes);
                            self.record_path_for_node(&client_pid, full_path, node_id);
                        }
                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        reply.entry(&self.entry_ttl, &fuse_attr, 0);
                        self.bump_lookup(ino, 1);
                        return;
                    }
                    Err(FsError::NotFound) => {
                        self.reply_negative_entry(reply);
                        return;
                    }
                    Err(err) => {
                        reply.error(errno_from_fs_error(&err));
                        return;
                    }
                }
            }
        }

        // Build full path
        let full_path = Self::build_child_path(parent_path_bytes, name_bytes);
        if self.is_whiteouted(&full_path) {
            self.reply_negative_entry(reply);
            return;
        }

        // Resolve the path
        let path = self.path_from_bytes(&full_path);
        let resolved = resolve_fuse_path(path);

        match resolved {
            ResolvedPath::BranchPath(branch_id, ref branch_path) => {
                // Perform lookup within the branch
                match self.core.getattr_in_branch(branch_id, &client_pid, branch_path) {
                    Ok(attr) => {
                        let ino = generate_inode(branch_id, branch_path);
                        let entry_ttl = self.entry_ttl_for_path(&client_pid, &full_path, path);

                        // Cache the path mapping
                        let path_key: Arc<[u8]> = full_path.into();
                        self.inodes.insert(ino, path_key.clone());
                        self.paths.insert(path_key, ino);

                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        reply.entry(&entry_ttl, &fuse_attr, 0);
                        self.bump_lookup(ino, 1);
                    }
                    Err(FsError::NotFound) => self.reply_negative_entry(reply),
                    Err(err) => reply.error(errno_from_fs_error(&err)),
                }
            }
            ResolvedPath::BranchRoot(_) => {
                // Lookup for branch root was already handled above
                reply.error(ENOENT);
            }
            ResolvedPath::NotFound | ResolvedPath::Root => {
                // Path is not in branch structure - check the core filesystem directly.
                // This handles files created at the root level in overlay mode
                // (e.g., when workspace_roots=["/"] is configured).
                match self.core.getattr(&client_pid, path) {
                    Ok(attr) => match self.ensure_inode_for_path(&client_pid, &full_path, path) {
                        Ok(ino) => {
                            let fuse_attr = self.attr_to_fuse(&attr, ino);
                            let entry_ttl = self.entry_ttl_for_path(&client_pid, &full_path, path);
                            reply.entry(&entry_ttl, &fuse_attr, 0);
                            self.bump_lookup(ino, 1);
                        }
                        Err(err) => reply.error(errno_from_fs_error(&err)),
                    },
                    Err(FsError::NotFound) => self.reply_negative_entry(reply),
                    Err(err) => reply.error(errno_from_fs_error(&err)),
                }
            }
            _ => {
                // Other special paths (control dir, branches container)
                reply.error(ENOENT);
            }
        }
    }

    fn access(&mut self, req: &Request, ino: u64, mask: i32, reply: ReplyEmpty) {
        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p.to_vec(),
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        if self.is_whiteouted(&path_bytes) {
            reply.error(ENOENT);
            return;
        }

        let want_read = (mask & libc::R_OK) != 0;
        let want_write = (mask & libc::W_OK) != 0;
        let want_exec = (mask & libc::X_OK) != 0;

        let client_pid = self.request_pid_for_non_overlay_fast_path(req);
        let path = self.path_from_bytes(&path_bytes);
        match self.core.check_path_access(&client_pid, path, want_read, want_write, want_exec) {
            Ok(()) => reply.ok(),
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(err) => reply.error(errno_from_fs_error(&err)),
        }
    }

    fn getattr(&mut self, req: &Request, ino: u64, fh: Option<u64>, reply: ReplyAttr) {
        if let Some(path_bytes) = self.inode_to_path(ino) {
            if self.is_whiteouted(path_bytes) {
                reply.error(ENOENT);
                return;
            }
        }

        let client_pid = self.request_pid_for_non_overlay_fast_path(req);

        let mut fh_candidate = fh.map(|fh_raw| (fh_raw, client_pid));
        if fh_candidate.is_none() {
            fh_candidate = self.handle_for_inode(ino);
        }

        if let Some((fh_raw, owner_pid)) = fh_candidate {
            debug!("getattr using fh {} for ino {}", fh_raw, ino);
            if let Err(errno) = self.wait_for_handle_writes(fh_raw) {
                reply.error(errno);
                return;
            }
            let handle_id = HandleId(fh_raw);
            match self.core.fstat(&owner_pid, handle_id) {
                Ok(stat) => {
                    let fuse_attr = self.stat_to_file_attr(&stat, ino);
                    reply.attr(&self.attr_ttl, &fuse_attr);
                }
                Err(FsError::BadFileDescriptor) => reply.error(EBADF),
                Err(FsError::NotFound) => reply.error(ENOENT),
                Err(_) => reply.error(EIO),
            }
            return;
        }

        // M4: Handle special/virtual inodes
        if ino == ROOT_INO {
            let mut attr = self.make_virtual_dir_attr(ROOT_INO);
            // Use config's default uid/gid for root directory ownership
            attr.uid = self.config.security.default_uid;
            attr.gid = self.config.security.default_gid;
            reply.attr(&self.attr_ttl, &attr);
            return;
        }

        if ino == BRANCHES_INO {
            let mut attr = self.make_virtual_dir_attr(BRANCHES_INO);
            // Use config's default uid/gid for branches directory ownership
            attr.uid = self.config.security.default_uid;
            attr.gid = self.config.security.default_gid;
            reply.attr(&self.attr_ttl, &attr);
            return;
        }

        if ino == AGENTFS_DIR_INO {
            let mut attr = self.make_virtual_dir_attr(AGENTFS_DIR_INO);
            // Use config's default uid/gid for .agentfs directory ownership
            attr.uid = self.config.security.default_uid;
            attr.gid = self.config.security.default_gid;
            reply.attr(&self.attr_ttl, &attr);
            return;
        }

        if ino == CONTROL_FILE_INO {
            let mut attr = self.make_control_file_attr();
            // Use config's default uid/gid for control file ownership
            attr.uid = self.config.security.default_uid;
            attr.gid = self.config.security.default_gid;
            reply.attr(&self.attr_ttl, &attr);
            return;
        }

        // M4: Regular files/directories (including branch paths)
        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p.to_vec(),
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let path = self.path_from_bytes(&path_bytes);
        let resolved = resolve_fuse_path(path);

        match resolved {
            ResolvedPath::BranchPath(branch_id, ref branch_path) => {
                // Get attributes from the branch
                match self.core.getattr_in_branch(branch_id, &client_pid, branch_path) {
                    Ok(attr) => {
                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        let attr_ttl = self.attr_ttl_for_path(&client_pid, &path_bytes, path);
                        reply.attr(&attr_ttl, &fuse_attr);
                    }
                    Err(FsError::NotFound) => reply.error(ENOENT),
                    Err(_) => reply.error(EIO),
                }
            }
            ResolvedPath::BranchRoot(branch_id) => {
                // Return synthetic directory for branch root
                // Use "/" as the path for the branch root
                let attr = self.make_virtual_dir_attr(generate_inode(branch_id, Path::new("/")));
                reply.attr(&self.attr_ttl, &attr);
            }
            ResolvedPath::NotFound | ResolvedPath::Root => {
                // Path is not in branch structure - check the core filesystem directly.
                // This handles files created at the root level in overlay mode.
                match self.core.getattr(&client_pid, path) {
                    Ok(attr) => {
                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        let attr_ttl = self.attr_ttl_for_path(&client_pid, &path_bytes, path);
                        reply.attr(&attr_ttl, &fuse_attr);
                    }
                    Err(FsError::NotFound) => reply.error(ENOENT),
                    Err(_) => reply.error(EIO),
                }
            }
            _ => {
                // Other special paths (control dir, branches container)
                reply.error(ENOENT);
            }
        }
    }

    fn statfs(&mut self, req: &Request, ino: u64, reply: ReplyStatfs) {
        let path_bytes = if ino == FUSE_ROOT_ID {
            b"/".to_vec()
        } else {
            match self.inode_to_path(ino) {
                Some(bytes) => bytes.to_vec(),
                None => {
                    reply.error(ENOENT);
                    return;
                }
            }
        };

        let client_pid = self.request_pid_for_non_overlay_fast_path(req);
        let path = self.path_from_bytes(&path_bytes);
        match self.core.statfs(&client_pid, path) {
            Ok(stats) => {
                reply.statfs(
                    stats.f_blocks,
                    stats.f_bfree,
                    stats.f_bavail,
                    stats.f_files,
                    stats.f_ffree,
                    stats.f_bsize,
                    stats.f_namemax,
                    stats.f_frsize,
                );
            }
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(_) => reply.error(EIO),
        }
    }

    fn open(&mut self, req: &Request, ino: u64, flags: i32, reply: ReplyOpen) {
        // Special handling for control file
        if ino == CONTROL_FILE_INO {
            reply.opened(0, self.open_flags(false)); // fh=0 for control file
            return;
        }

        if self.inode_is_tombstoned(ino) {
            reply.error(ESTALE);
            return;
        }

        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p,
            None => {
                reply.error(ESTALE);
                return;
            }
        };

        let canonical_path = path_bytes.to_vec();

        if self.is_whiteouted(&canonical_path) {
            reply.error(ENOENT);
            return;
        }

        let path = self.path_from_bytes(&canonical_path);
        let user_path = path;
        let options = self.fuse_flags_to_options(flags);
        let access_mode = flags & O_ACCMODE;
        let requested_read = access_mode == libc::O_RDONLY || access_mode == libc::O_RDWR;
        let requested_write = access_mode == libc::O_WRONLY || access_mode == libc::O_RDWR;
        let write_intent = options.write || options.create || options.truncate || options.append;
        let client_pid = self.request_pid_for_non_overlay_fast_path(req);
        let req_uid = req.uid();
        let req_gid = req.gid();
        let node_id_hint = self.node_id_from_inode(ino);
        let branch_scoped_path = Self::is_branch_scoped_path_bytes(&canonical_path);

        let cached_special = self.path_special_kinds.get(&canonical_path).cloned();
        let mut is_fifo = matches!(cached_special, Some(SpecialNodeKind::Fifo));
        if !is_fifo && node_id_hint.is_none() && cached_special.is_none() {
            match self.core.getattr(&client_pid, path) {
                Ok(attrs) => {
                    if let Some(kind) = attrs.special_kind.as_ref() {
                        self.cache_special_kind_for_inode(ino, Some(kind));
                        is_fifo = matches!(kind, SpecialNodeKind::Fifo);
                    }
                }
                Err(err) => {
                    debug!(
                        target: "agentfs::fuse",
                        event = "open_meta_failed",
                        ino,
                        path = %user_path.display(),
                        uid = req_uid,
                        gid = req_gid,
                        cached_special = ?cached_special,
                        fifo = is_fifo,
                        ?err
                    );
                }
            }
        }

        debug!(
            target: "agentfs::fuse",
            event = "open_request",
            ino,
            path = %user_path.display(),
            raw_flags = format_args!("{:#x}", flags),
            requested_read,
            requested_write,
            options_read = options.read,
            options_write = options.write,
            fifo = is_fifo
        );

        if is_fifo {
            if let Err(err) = self.core.check_path_access(
                &client_pid,
                path,
                requested_read,
                requested_write,
                false,
            ) {
                reply.error(errno_from_fs_error(&err));
                return;
            }
        }

        // inode-resolved opens already passed lookup-time directory traversal checks, so avoid
        // an extra resolve-by-path permission walk on the hot regular-file path.
        let needs_parent_search_check = branch_scoped_path || node_id_hint.is_none();
        if needs_parent_search_check {
            if let Some(parent_path) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                if let Err(err) =
                    self.core.check_path_access(&client_pid, parent_path, false, false, true)
                {
                    reply.error(errno_from_fs_error(&err));
                    return;
                }
            }
        }

        // Enforce O_NOFOLLOW semantics: fail if target is a symlink
        #[allow(non_upper_case_globals)]
        {
            use libc::O_NOFOLLOW;
            if flags & O_NOFOLLOW != 0 {
                if let Ok(stat) = self.core.lstat(&client_pid, path) {
                    let mode = stat.st_mode;
                    if (mode & mode_constant!(libc::S_IFMT)) == mode_constant!(libc::S_IFLNK) {
                        reply.error(ELOOP);
                        return;
                    }
                }
            }
        }

        let open_result = if !branch_scoped_path {
            if let Some(node_id_u64) = node_id_hint {
                self.core.open_by_node_id(&client_pid, node_id_u64, path, &options)
            } else {
                self.core.open(&client_pid, path, &options)
            }
        } else {
            self.core.open(&client_pid, path, &options)
        };

        match open_result {
            Ok(handle_id) => {
                let direct_io_override = if write_intent {
                    self.handle_target_write_intent(&client_pid, ino, &canonical_path, path)
                } else {
                    false
                };
                let open_flags = self.open_flags(direct_io_override);
                debug!(
                    target: "agentfs::fuse",
                    event = "open_allow",
                    ino,
                    path = %user_path.display(),
                    uid = req_uid,
                    gid = req_gid,
                    read = options.read,
                    write = options.write,
                    fifo = is_fifo
                );
                self.track_handle(ino, handle_id.0, &client_pid, &canonical_path);
                let reply = if self.passthrough_active() {
                    match self.try_passthrough_open(
                        PassthroughOpenRequest {
                            ino,
                            user_path: self.path_from_bytes(&canonical_path),
                            handle_id,
                            options: &options,
                            open_flags,
                        },
                        reply,
                    ) {
                        Ok(()) => return,
                        Err(reply) => reply,
                    }
                } else {
                    reply
                };
                reply.opened(handle_id.0, open_flags);
            }
            Err(FsError::AccessDenied) => {
                debug!(
                    target: "agentfs::fuse",
                    event = "open_deny",
                    ino,
                    path = %user_path.display(),
                    uid = req_uid,
                    gid = req_gid,
                    read = options.read,
                    write = options.write,
                    fifo = is_fifo
                );
                reply.error(EACCES);
            }
            Err(FsError::NotFound) | Err(FsError::Unsupported) => {
                if !self.overlay_enabled() || !self.lower_entry_exists(path) {
                    reply.error(ENOENT);
                    return;
                }

                if options.write || options.create || options.truncate || options.append {
                    let internal_pid = self.internal_pid;
                    if let Err(err) = self.copy_lower_to_upper(&internal_pid, path, &canonical_path)
                    {
                        error!("failed to materialize lower entry: {:?}", err);
                        reply.error(EIO);
                        return;
                    }
                    match self.core.open(&client_pid, path, &options) {
                        Ok(handle_id) => {
                            let direct_io_override = if write_intent {
                                self.handle_target_write_intent(
                                    &client_pid,
                                    ino,
                                    &canonical_path,
                                    path,
                                )
                            } else {
                                false
                            };
                            let open_flags = self.open_flags(direct_io_override);
                            self.track_handle(ino, handle_id.0, &client_pid, &canonical_path);
                            reply.opened(handle_id.0, open_flags);
                        }
                        Err(FsError::AccessDenied) => {
                            debug!(
                                target: "agentfs::fuse",
                                event = "open_deny",
                                ino,
                                path = %user_path.display(),
                                uid = req_uid,
                                gid = req_gid,
                                read = options.read,
                                write = options.write,
                                fifo = is_fifo
                            );
                            reply.error(EACCES)
                        }
                        Err(FsError::NotFound) => reply.error(ENOENT),
                        Err(_) => reply.error(EIO),
                    }
                } else if options.read {
                    if let Some(lower_path) = self.lower_full_path(path) {
                        match File::open(&lower_path) {
                            Ok(file) => {
                                let fh = self.alloc_lower_handle(file);
                                reply.opened(fh, 0);
                            }
                            Err(err) => {
                                error!("failed to open lower file {:?}: {:?}", lower_path, err);
                                reply.error(EIO);
                            }
                        }
                    } else {
                        reply.error(ENOENT);
                    }
                } else {
                    reply.error(EACCES);
                }
            }
            Err(err) => {
                error!(
                    target: "agentfs::fuse",
                    path = ?path,
                    ?err,
                    "open failed"
                );
                reply.error(errno_from_fs_error(&err));
            }
        }
    }

    fn opendir(&mut self, req: &Request, ino: u64, _flags: i32, reply: ReplyOpen) {
        // Handle virtual directories that don't have real paths
        // This includes root, branches container, .agentfs, and dynamically-generated
        // branch root/path inodes (which aren't in the static inode map)
        if ino == FUSE_ROOT_ID || ino == BRANCHES_INO || ino == AGENTFS_DIR_INO {
            reply.opened(0, 0);
            return;
        }

        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p.to_vec(),
            None => {
                // Inode not in static map - likely a branch directory inode
                // (generated dynamically by generate_inode). Allow opendir;
                // readdir will properly handle BranchRoot and BranchPath.
                reply.opened(0, 0);
                return;
            }
        };

        if self.is_whiteouted(&path_bytes) {
            reply.error(ENOENT);
            return;
        }

        let client_pid = self.request_pid_for_non_overlay_fast_path(req);
        let path = self.path_from_bytes(&path_bytes);
        if let Err(err) = self.core.check_path_access(&client_pid, path, true, false, false) {
            reply.error(errno_from_fs_error(&err));
            return;
        }

        reply.opened(0, 0);
    }

    fn readlink(&mut self, req: &Request, ino: u64, reply: ReplyData) {
        // Only valid for symlinks
        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p.to_vec(),
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let client_pid = self.get_client_pid(req);
        let path = self.path_from_bytes(&path_bytes);
        match self.core.readlink(&client_pid, path) {
            Ok(target) => reply.data(target.as_bytes()),
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(FsError::InvalidArgument) => reply.error(EINVAL),
            Err(_) => reply.error(EIO),
        }
    }

    fn mknod(
        &mut self,
        req: &Request,
        parent: u64,
        name: &OsStr,
        mode: u32,
        umask: u32,
        rdev: u32,
        reply: ReplyEntry,
    ) {
        if name.as_bytes().len() > NAME_MAX {
            reply.error(ENAMETOOLONG);
            return;
        }

        let parent_path = match self.inode_to_path(parent) {
            Some(p) => p.to_vec(),
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let name_bytes = name.as_bytes();
        let needs_slash = !parent_path.ends_with(b"/");
        let mut full_path =
            Vec::with_capacity(parent_path.len() + usize::from(needs_slash) + name_bytes.len());
        full_path.extend_from_slice(&parent_path);
        if needs_slash {
            full_path.push(b'/');
        }
        full_path.extend_from_slice(name_bytes);

        let path = self.path_from_bytes(&full_path);
        let perm_bits = mode & 0o7777;
        let masked_perm = perm_bits & (!umask & 0o7777);
        let file_type = mode & mode_constant!(libc::S_IFMT);
        let final_mode = file_type | masked_perm;
        debug!(
            target: "agentfs::fuse",
            event = "mknod_request",
            path = %path.display(),
            mode = format_args!("{:#o}", mode),
            file_type = format_args!("{:#o}", file_type),
            rdev
        );

        let client_pid = self.get_client_pid(req);
        match self.core.mknod(&client_pid, path, final_mode, rdev as u64) {
            Ok(()) => {
                self.note_target_path_dirty(&client_pid, &full_path, path);
                match self.core.getattr(&client_pid, path) {
                    Ok(attr) => match self.ensure_inode_for_path(&client_pid, &full_path, path) {
                        Ok(ino) => {
                            let fuse_attr = self.attr_to_fuse(&attr, ino);
                            reply.entry(&self.entry_ttl, &fuse_attr, 0);
                            debug!(
                                target: "agentfs::fuse",
                                event = "mknod_success",
                                ino,
                                path = %self.path_from_bytes(&full_path).display(),
                                special = ?attr.special_kind
                            );
                            self.bump_lookup(ino, 1);
                        }
                        Err(err) => reply.error(errno_from_fs_error(&err)),
                    },
                    Err(_) => reply.error(EIO),
                }
            }
            Err(FsError::AlreadyExists) => reply.error(EEXIST),
            Err(FsError::NotADirectory) => reply.error(ENOTDIR),
            Err(FsError::AccessDenied) => reply.error(EACCES),
            Err(FsError::InvalidArgument) => reply.error(EINVAL),
            Err(FsError::Unsupported) => reply.error(ENOSYS),
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(_) => reply.error(EIO),
        }
    }

    fn read(
        &mut self,
        req: &Request,
        ino: u64,
        fh: u64,
        offset: i64,
        size: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyData,
    ) {
        // Special handling for control file - no data to read
        if ino == CONTROL_FILE_INO {
            reply.data(&[]);
            return;
        }

        if let Some(lower) = self.lower_handles.get(&fh) {
            let mut buf = vec![0u8; size as usize];
            match lower.file.read_at(&mut buf, offset as u64) {
                Ok(bytes_read) => {
                    buf.truncate(bytes_read);
                    reply.data(&buf);
                }
                Err(_) => reply.error(EIO),
            }
            return;
        }

        let handle_id = HandleId(fh);
        let mut buf = vec![0u8; size as usize];
        let client_pid = self.pid_for_handle_or_request(fh, req);

        match self.core.read(&client_pid, handle_id, offset as u64, &mut buf) {
            Ok(bytes_read) => {
                buf.truncate(bytes_read);
                reply.data(&buf);
            }
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(_) => reply.error(EIO),
        }
    }

    fn write(
        &mut self,
        req: &Request,
        ino: u64,
        fh: u64,
        offset: i64,
        data: &[u8],
        _write_flags: u32,
        _flags: i32,
        _lock_owner: Option<u64>,
        reply: ReplyWrite,
    ) {
        // Control file is not writable
        if ino == CONTROL_FILE_INO {
            reply.error(EACCES);
            return;
        }

        if self.lower_handles.contains_key(&fh) {
            reply.error(EACCES);
            return;
        }

        if offset < 0 {
            reply.error(EINVAL);
            return;
        }

        let handle_id = HandleId(fh);
        let trace = self.start_write_trace(req, ino, fh, offset, data.len());

        if !self.async_writes_enabled {
            if !self.config.overlay.enabled
                && !self.config.track_events
                && self.is_untracked_ephemeral_handle(fh)
            {
                let client_pid = self.request_pid_for_non_overlay_fast_path(req);
                let Some(node_id) = self.node_id_from_inode(ino) else {
                    if let Some(trace) = trace {
                        trace.finish();
                    }
                    reply.error(ENOENT);
                    return;
                };
                match self.core.write_default_stream_by_node_id(
                    &client_pid,
                    node_id,
                    offset as u64,
                    data,
                ) {
                    Ok(written) => {
                        if let Some(trace) = trace {
                            trace.finish();
                        }
                        reply.written(written as u32);
                    }
                    Err(err) => {
                        if let Some(trace) = trace {
                            trace.finish();
                        }
                        reply.error(errno_from_fs_error(&err));
                    }
                }
                return;
            }

            let client_pid = self.pid_for_handle_or_request(fh, req);
            if self.config.overlay.enabled {
                if let Some(canonical_path) = self
                    .inode_to_path(ino)
                    .filter(|path| Self::is_branch_scoped_path_bytes(path))
                    .map(|path| path.to_vec())
                {
                    let logical_path = self.path_from_bytes(&canonical_path);
                    self.mark_target_path_dirty(&client_pid, &canonical_path, logical_path);
                }
            }
            // Writes must be applied before we reply to preserve POSIX write ordering semantics.
            // Some toolchains (e.g., linkers/archivers) may read output files before close/fsync,
            // and asynchronous writeback can produce corrupted binaries or missing objects.
            match self.core_write_with_fast_path(
                &client_pid,
                ino,
                fh,
                handle_id,
                offset as u64,
                data,
            ) {
                Ok(written) => {
                    if let Some(trace) = trace {
                        trace.finish();
                    }
                    reply.written(written as u32);
                }
                Err(err) => {
                    if let Some(trace) = trace {
                        trace.finish();
                    }
                    reply.error(errno_from_fs_error(&err));
                }
            }
            return;
        }

        let (client_pid, target_path) = self.write_context_for_handle_or_request(fh, ino, req);
        if let Some(canonical_path) = target_path.as_deref() {
            let logical_path = self.path_from_bytes(canonical_path);
            self.mark_target_path_dirty(&client_pid, canonical_path, logical_path);
        }

        let inline_candidate = data.len() <= self.async_inline_max_write_bytes
            || data.len() >= self.async_direct_min_write_bytes;
        if inline_candidate {
            if self.handle_write_states.is_empty() {
                match self.core.write(&client_pid, handle_id, offset as u64, data) {
                    Ok(written) => {
                        if let Some(trace) = trace {
                            trace.finish();
                        }
                        reply.written(written as u32);
                    }
                    Err(err) => {
                        if let Some(trace) = trace {
                            trace.finish();
                        }
                        reply.error(errno_from_fs_error(&err));
                    }
                }
                return;
            }

            if let Some(state) = self.handle_write_state(fh) {
                if let Some(errno) = state.current_error() {
                    if let Some(trace) = trace {
                        trace.finish();
                    }
                    reply.error(errno);
                    return;
                }
                // Avoid reordering writes relative to queued async jobs.
                if !state.has_inflight() {
                    // Inline writes avoid queue + heap overhead while preserving per-handle ordering.
                    state.begin_write();
                    let write_result = self.core_write_with_fast_path(
                        &client_pid,
                        ino,
                        fh,
                        handle_id,
                        offset as u64,
                        data,
                    );
                    if let Err(err) = &write_result {
                        state.record_error(errno_from_fs_error(err));
                    }
                    state.finish_write();
                    if let Some(trace) = trace {
                        trace.finish();
                    }
                    match write_result {
                        Ok(written) => reply.written(written as u32),
                        Err(err) => reply.error(errno_from_fs_error(&err)),
                    }
                    return;
                }
            } else {
                // No queued async work for this handle: execute inline without allocating state.
                match self.core_write_with_fast_path(
                    &client_pid,
                    ino,
                    fh,
                    handle_id,
                    offset as u64,
                    data,
                ) {
                    Ok(written) => {
                        if let Some(trace) = trace {
                            trace.finish();
                        }
                        reply.written(written as u32);
                    }
                    Err(err) => {
                        if let Some(trace) = trace {
                            trace.finish();
                        }
                        reply.error(errno_from_fs_error(&err));
                    }
                }
                return;
            }
        }

        let state = self.ensure_handle_write_state(fh);

        if let Some(errno) = state.current_error() {
            if let Some(trace) = trace {
                trace.finish();
            }
            reply.error(errno);
            return;
        }

        state.begin_write();
        let mut buffer = Vec::with_capacity(data.len());
        buffer.extend_from_slice(data);
        let job = WriteJob {
            pid: client_pid,
            handle_id,
            offset: offset as u64,
            data: buffer,
            completion: state.clone(),
            trace,
        };
        self.write_dispatcher.submit(job);
        reply.written(data.len() as u32);
    }

    fn release(
        &mut self,
        _req: &Request,
        ino: u64,
        fh: u64,
        _flags: i32,
        _lock_owner: Option<u64>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        // Control file has no handle to release
        if ino == CONTROL_FILE_INO {
            reply.ok();
            return;
        }

        if self.is_untracked_ephemeral_handle(fh) {
            reply.ok();
            return;
        }

        #[cfg(target_os = "linux")]
        let has_aux_release_state = !self.handle_write_states.is_empty()
            || !self.lower_handles.is_empty()
            || !self.passthrough_handles.is_empty()
            || !self.handle_index.is_empty();
        #[cfg(not(target_os = "linux"))]
        let has_aux_release_state = !self.handle_write_states.is_empty()
            || !self.lower_handles.is_empty()
            || !self.handle_index.is_empty();

        if !has_aux_release_state {
            let handle_id = HandleId(fh);
            match self.core.close(&self.internal_pid, handle_id) {
                Ok(()) => reply.ok(),
                Err(_) => reply.error(EIO),
            }
            return;
        }

        if let Err(errno) = self.wait_for_handle_writes(fh) {
            reply.error(errno);
            return;
        }

        #[cfg(target_os = "linux")]
        if self.passthrough_handles.contains_key(&fh) {
            self.maybe_refresh_passthrough_metadata(fh);
        }

        if self.lower_handles.remove(&fh).is_some() {
            reply.ok();
            return;
        }

        let core_handle = self.handle_index.get(&fh).is_none_or(|info| info.core_handle);
        if core_handle {
            let handle_id = HandleId(fh);
            // Core close path does not inspect PID, so avoid per-release identity resolution.
            match self.core.close(&self.internal_pid, handle_id) {
                Ok(()) => reply.ok(),
                Err(_) => reply.error(EIO),
            }
        } else {
            reply.ok();
        }
        #[cfg(target_os = "linux")]
        self.passthrough_handles.remove(&fh);
        self.untrack_handle(ino, fh);
    }

    fn readdir(
        &mut self,
        req: &Request,
        ino: u64,
        _fh: u64,
        offset: i64,
        mut reply: ReplyDirectory,
    ) {
        // M4: Handle virtual directory listings

        // Root directory: list virtual entries plus actual filesystem contents.
        if ino == ROOT_INO {
            let client_pid = self.get_client_pid(req);
            let path = self.path_from_bytes(b"/");
            let virtual_entries = [
                (BRANCHES_INO, FileType::Directory, "branches"),
                (AGENTFS_DIR_INO, FileType::Directory, ".agentfs"),
            ];

            for (i, (entry_ino, file_type, name)) in virtual_entries.iter().enumerate() {
                if i < offset as usize {
                    continue;
                }
                if reply.add(*entry_ino, (i + 1) as i64, *file_type, name) {
                    reply.ok();
                    return;
                }
            }

            match self.core.readdir_plus(&client_pid, path) {
                Ok(entries) => {
                    let base = virtual_entries.len();
                    let root_path_bytes = b"/".to_vec();
                    for (i, (entry, _attr)) in entries.iter().enumerate() {
                        // Skip entries already represented as virtual nodes.
                        if entry.name == "branches" || entry.name == ".agentfs" {
                            continue;
                        }

                        let combined_index = base + i;
                        if combined_index < offset as usize {
                            continue;
                        }

                        let mut entry_path = root_path_bytes.clone();
                        if !entry_path.ends_with(b"/") {
                            entry_path.push(b'/');
                        }
                        entry_path.extend_from_slice(entry.name.as_bytes());

                        if self.is_whiteouted(&entry_path) {
                            continue;
                        }

                        let entry_path_buf = self.path_from_bytes(&entry_path);
                        let entry_ino = match self.ensure_inode_for_path(
                            &client_pid,
                            &entry_path,
                            entry_path_buf,
                        ) {
                            Ok(ino) => ino,
                            Err(err) => {
                                debug!(
                                    target: "agentfs::fuse",
                                    event = "readdir_lookup_failed",
                                    path = %entry_path_buf.display(),
                                    errno = errno_from_fs_error(&err),
                                    ?err
                                );
                                continue;
                            }
                        };

                        let file_type = if entry.is_dir {
                            FileType::Directory
                        } else if entry.is_symlink {
                            FileType::Symlink
                        } else {
                            FileType::RegularFile
                        };

                        if reply.add(
                            entry_ino,
                            (combined_index + 1) as i64,
                            file_type,
                            &entry.name,
                        ) {
                            reply.ok();
                            return;
                        }
                    }
                    reply.ok();
                }
                Err(FsError::NotFound) => reply.error(ENOENT),
                Err(FsError::NotADirectory) => reply.error(ENOTDIR),
                Err(err) => reply.error(errno_from_fs_error(&err)),
            }
            return;
        }

        // /branches directory: list all branch IDs
        if ino == BRANCHES_INO {
            let branches = self.core.branch_list();
            for (i, branch) in branches.iter().enumerate().skip(offset as usize) {
                let branch_name = format!("{}", branch.id);
                // Use "/" as the path for the branch root
                let branch_ino = generate_inode(branch.id, Path::new("/"));
                if reply.add(
                    branch_ino,
                    (i + 1) as i64,
                    FileType::Directory,
                    &branch_name,
                ) {
                    reply.ok();
                    return;
                }
            }
            reply.ok();
            return;
        }

        // /.agentfs directory: list "control" file
        if ino == AGENTFS_DIR_INO {
            if offset == 0 && reply.add(CONTROL_FILE_INO, 1, FileType::RegularFile, "control") {
                reply.ok();
                return;
            }
            reply.ok();
            return;
        }

        // Branch root and branch paths: use readdir_in_branch
        // Clone path_bytes to avoid borrow conflicts when inserting into maps later
        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p.to_vec(),
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let path = self.path_from_bytes(&path_bytes);
        let resolved = resolve_fuse_path(path);

        match resolved {
            ResolvedPath::BranchPath(branch_id, ref branch_path) => {
                let client_pid = self.get_client_pid(req);
                let query_path = branch_path.as_path();

                // Open the directory and list entries
                // Note: We use opendir_in_branch and iterate via readdir
                match self.core.opendir_in_branch(branch_id, &client_pid, query_path) {
                    Ok(handle_id) => {
                        let mut entries = Vec::new();

                        // Read all entries from the directory
                        loop {
                            match self.core.readdir(&client_pid, handle_id) {
                                Ok(Some(entry)) => entries.push(entry),
                                Ok(None) => break,
                                Err(err) => {
                                    error!(
                                        target: "agentfs::fuse",
                                        event = "readdir_failed",
                                        ?err,
                                        "readdir failed"
                                    );
                                    reply.error(EIO);
                                    return;
                                }
                            }
                        }

                        // Close the handle
                        if let Err(err) = self.core.closedir(&client_pid, handle_id) {
                            warn!(
                                target: "agentfs::fuse",
                                event = "closedir_failed",
                                ?err,
                                "closedir failed"
                            );
                        }

                        // Convert entries to FUSE format and add to reply
                        for (i, entry) in entries.iter().enumerate().skip(offset as usize) {
                            // Construct the full path for the entry
                            let mut entry_path = path_bytes.to_vec();
                            if !entry_path.ends_with(b"/") {
                                entry_path.push(b'/');
                            }
                            entry_path.extend_from_slice(entry.name.as_bytes());

                            // Construct the branch path for the entry
                            let mut entry_branch_path = PathBuf::from(query_path);
                            if !entry_branch_path.ends_with("/") {
                                entry_branch_path.push("/");
                            }
                            entry_branch_path.push(&entry.name);

                            // Generate inode for the entry
                            let entry_ino = match self.core.getattr_in_branch(
                                branch_id,
                                &client_pid,
                                &entry_branch_path,
                            ) {
                                Ok(_attr) => {
                                    let ino = generate_inode(branch_id, &entry_branch_path);
                                    // Cache the path mapping
                                    let path_key: Arc<[u8]> = entry_path.into();
                                    self.inodes.insert(ino, path_key.clone());
                                    self.paths.insert(path_key, ino);
                                    ino
                                }
                                Err(err) => {
                                    debug!(
                                        target: "agentfs::fuse",
                                        event = "readdir_lookup_failed",
                                        ?err,
                                        "readdir entry lookup failed"
                                    );
                                    // Use a fallback inode
                                    generate_inode(branch_id, &entry_branch_path)
                                }
                            };

                            let file_type = if entry.is_dir {
                                FileType::Directory
                            } else {
                                FileType::RegularFile
                            };

                            if reply.add(entry_ino, (i + 1) as i64, file_type, &entry.name) {
                                reply.ok();
                                return;
                            }
                        }

                        reply.ok();
                    }
                    Err(FsError::NotFound) => reply.error(ENOENT),
                    Err(FsError::NotADirectory) => reply.error(ENOTDIR),
                    Err(_) => reply.error(EIO),
                }
            }
            ResolvedPath::BranchRoot(branch_id) => {
                let client_pid = self.get_client_pid(req);
                let query_path = Path::new("/");

                // Open the directory and list entries
                // Note: We use opendir_in_branch and iterate via readdir
                match self.core.opendir_in_branch(branch_id, &client_pid, query_path) {
                    Ok(handle_id) => {
                        let mut entries = Vec::new();

                        // Collect all entries from the directory
                        loop {
                            match self.core.readdir(&client_pid, handle_id) {
                                Ok(Some(entry)) => entries.push(entry),
                                Ok(None) => break, // End of directory
                                Err(err) => {
                                    // Close handle and return error
                                    let _ = self.core.closedir(&client_pid, handle_id);
                                    reply.error(errno_from_fs_error(&err));
                                    return;
                                }
                            }
                        }

                        // Close the directory handle
                        let _ = self.core.closedir(&client_pid, handle_id);

                        // Now process entries
                        let path_bytes_vec = path_bytes.to_vec();

                        for (i, entry) in entries.iter().enumerate().skip(offset as usize) {
                            let mut entry_path = path_bytes_vec.clone();
                            if !entry_path.ends_with(b"/") {
                                entry_path.push(b'/');
                            }
                            entry_path.extend_from_slice(entry.name.as_bytes());

                            let entry_path_buf = self.path_from_bytes(&entry_path);

                            // Build the path within the branch for getattr
                            let mut entry_branch_path = PathBuf::from(query_path);
                            if !entry_branch_path.ends_with("/") {
                                entry_branch_path.push("/");
                            }
                            entry_branch_path.push(&entry.name);

                            // Generate inode for the entry
                            let entry_ino = match self.core.getattr_in_branch(
                                branch_id,
                                &client_pid,
                                &entry_branch_path,
                            ) {
                                Ok(_attr) => {
                                    let ino = generate_inode(branch_id, &entry_branch_path);
                                    // Cache the path mapping
                                    let path_key: Arc<[u8]> = entry_path.into();
                                    self.inodes.insert(ino, path_key.clone());
                                    self.paths.insert(path_key, ino);
                                    ino
                                }
                                Err(err) => {
                                    debug!(
                                        target: "agentfs::fuse",
                                        event = "readdir_lookup_failed",
                                        path = %entry_path_buf.display(),
                                        errno = errno_from_fs_error(&err),
                                        ?err
                                    );
                                    continue;
                                }
                            };

                            let file_type = if entry.is_dir {
                                FileType::Directory
                            } else if entry.is_symlink {
                                FileType::Symlink
                            } else {
                                FileType::RegularFile
                            };

                            if reply.add(entry_ino, (i + 1) as i64, file_type, &entry.name) {
                                reply.ok();
                                return;
                            }
                        }
                        reply.ok();
                    }
                    Err(FsError::NotFound) => reply.error(ENOENT),
                    Err(FsError::NotADirectory) => reply.error(ENOTDIR),
                    Err(err) => reply.error(errno_from_fs_error(&err)),
                }
            }
            ResolvedPath::NotFound | ResolvedPath::Root => {
                let client_pid = self.get_client_pid(req);
                let path_bytes_vec = path_bytes.to_vec();

                match self.core.readdir_plus(&client_pid, path) {
                    Ok(entries) => {
                        for (i, (entry, _attr)) in entries.iter().enumerate().skip(offset as usize)
                        {
                            let mut entry_path = path_bytes_vec.clone();
                            if !entry_path.ends_with(b"/") {
                                entry_path.push(b'/');
                            }
                            entry_path.extend_from_slice(entry.name.as_bytes());

                            if self.is_whiteouted(&entry_path) {
                                continue;
                            }

                            let entry_path_buf = self.path_from_bytes(&entry_path);
                            let entry_ino = match self.ensure_inode_for_path(
                                &client_pid,
                                &entry_path,
                                entry_path_buf,
                            ) {
                                Ok(ino) => ino,
                                Err(err) => {
                                    debug!(
                                        target: "agentfs::fuse",
                                        event = "readdir_lookup_failed",
                                        path = %entry_path_buf.display(),
                                        errno = errno_from_fs_error(&err),
                                        ?err
                                    );
                                    continue;
                                }
                            };

                            let file_type = if entry.is_dir {
                                FileType::Directory
                            } else if entry.is_symlink {
                                FileType::Symlink
                            } else {
                                FileType::RegularFile
                            };

                            if reply.add(entry_ino, (i + 1) as i64, file_type, &entry.name) {
                                reply.ok();
                                return;
                            }
                        }
                        reply.ok();
                    }
                    Err(FsError::NotFound) => reply.error(ENOENT),
                    Err(FsError::NotADirectory) => reply.error(ENOTDIR),
                    Err(err) => reply.error(errno_from_fs_error(&err)),
                }
            }
            _ => reply.error(ENOENT),
        }
    }

    fn create(
        &mut self,
        req: &Request,
        parent: u64,
        name: &OsStr,
        mode: u32,
        umask: u32,
        flags: i32,
        reply: ReplyCreate,
    ) {
        // Guard component length
        if name.as_bytes().len() > NAME_MAX {
            reply.error(ENAMETOOLONG);
            return;
        }
        let name_bytes = name.as_bytes();
        let options = self.fuse_flags_to_options(flags);
        let client_pid = self.request_pid_for_non_overlay_fast_path(req);
        let entry_ttl = self.entry_ttl;
        let track_create_handle = self.async_writes_enabled || self.config.overlay.enabled;
        #[cfg(target_os = "linux")]
        let passthrough_create_active = self.enable_passthrough_create && self.passthrough_active();
        #[cfg(not(target_os = "linux"))]
        let passthrough_create_active = false;
        let use_ephemeral_create_handle = !track_create_handle
            && options.write
            && !options.read
            && !self.config.cache.writeback_cache
            && !passthrough_create_active;

        let perm_bits = mode & 0o7777;
        let masked_perm = perm_bits & (!umask & 0o7777);

        // Fast path for non-overlay write-only creates: avoid path assembly and map churn.
        //
        // Metadata-heavy workloads create many short-lived files where a core handle is not
        // required (writes/fsync are serviced by inode). When event tracking is disabled we can
        // use the by-id create path directly with a placeholder path.
        if !self.overlay_enabled() && use_ephemeral_create_handle && !self.config.track_events {
            if let Some(parent_node_id) = self.node_id_from_inode(parent) {
                match self.core.create_file_child_by_id_name_with_owner_no_handle(
                    &client_pid,
                    parent_node_id,
                    name.as_bytes(),
                    masked_perm,
                    Path::new(""),
                    Some((req.uid(), req.gid())),
                ) {
                    Ok((node_id, attr)) => {
                        let ino = self.fuse_ino_from_node(node_id);
                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        if let Some(parent_path) = self.inode_to_path_arc(parent) {
                            let full_path =
                                Self::build_child_path(parent_path.as_ref(), name_bytes);
                            self.record_new_path_for_node_non_overlay(full_path, node_id);
                        }
                        let fh = self.alloc_untracked_ephemeral_handle();
                        let open_flags = self.open_flags(false);
                        reply.created(&entry_ttl, &fuse_attr, 0, fh, open_flags);
                        return;
                    }
                    Err(FsError::AlreadyExists) => {
                        reply.error(EEXIST);
                        return;
                    }
                    Err(FsError::NotFound) => {
                        reply.error(ENOENT);
                        return;
                    }
                    Err(FsError::AccessDenied) => {
                        reply.error(EACCES);
                        return;
                    }
                    Err(FsError::OperationNotPermitted) => {
                        reply.error(EPERM);
                        return;
                    }
                    Err(FsError::NotADirectory) => {
                        reply.error(ENOTDIR);
                        return;
                    }
                    Err(FsError::InvalidArgument) => {
                        reply.error(EINVAL);
                        return;
                    }
                    Err(_) => {
                        reply.error(EIO);
                        return;
                    }
                }
            }
        }

        let parent_path = self.inode_to_path_arc(parent);
        if parent_path.is_none() && !self.overlay_enabled() && !self.config.track_events {
            if let Some(parent_node_id) = self.node_id_from_inode(parent) {
                let create_result = if use_ephemeral_create_handle {
                    self.core
                        .create_file_child_by_id_name_with_owner_no_handle(
                            &client_pid,
                            parent_node_id,
                            name.as_bytes(),
                            masked_perm,
                            Path::new(""),
                            Some((req.uid(), req.gid())),
                        )
                        .map(|(node_id, attr)| (None, node_id, attr))
                } else {
                    self.core
                        .create_file_child_by_id_name_with_owner(
                            &client_pid,
                            parent_node_id,
                            name.as_bytes(),
                            &options,
                            masked_perm,
                            (Path::new(""), Some((req.uid(), req.gid()))),
                        )
                        .map(|(handle_id, node_id, attr)| (Some(handle_id), node_id, attr))
                };

                match create_result {
                    Ok((handle_id, node_id, attr)) => {
                        let ino = self.fuse_ino_from_node(node_id);
                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        let fh = handle_id
                            .map(|handle_id| handle_id.0)
                            .unwrap_or_else(|| self.alloc_untracked_ephemeral_handle());
                        self.bump_lookup(ino, 1);
                        let open_flags = self.open_flags(false);
                        reply.created(&entry_ttl, &fuse_attr, 0, fh, open_flags);
                        return;
                    }
                    Err(FsError::AlreadyExists) => {
                        reply.error(EEXIST);
                        return;
                    }
                    Err(FsError::NotFound) => {
                        reply.error(ENOENT);
                        return;
                    }
                    Err(FsError::AccessDenied) => {
                        reply.error(EACCES);
                        return;
                    }
                    Err(FsError::OperationNotPermitted) => {
                        reply.error(EPERM);
                        return;
                    }
                    Err(FsError::NotADirectory) => {
                        reply.error(ENOTDIR);
                        return;
                    }
                    Err(FsError::InvalidArgument) => {
                        reply.error(EINVAL);
                        return;
                    }
                    Err(_) => {
                        reply.error(EIO);
                        return;
                    }
                }
            }
        }

        let parent_path = match parent_path {
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };
        let parent_path_bytes = parent_path.as_ref();

        let full_path = Self::build_child_path(parent_path_bytes, name_bytes);
        let path = self.path_from_bytes(&full_path);
        let branch_scoped_create_path =
            self.config.overlay.enabled && Self::is_branch_scoped_path_bytes(&full_path);

        if let Err(err) = self.ensure_upper_parent_dirs(&client_pid, path) {
            reply.error(match err {
                FsError::AccessDenied => EACCES,
                FsError::OperationNotPermitted => EPERM,
                FsError::NotFound => ENOENT,
                FsError::InvalidArgument => EINVAL,
                _ => EIO,
            });
            return;
        }

        if !self.overlay_enabled() {
            if let Some(parent_node_id) =
                self.resolve_parent_node_id_fast(&client_pid, parent, parent_path_bytes)
            {
                let create_result = if use_ephemeral_create_handle {
                    self.core
                        .create_file_child_by_id_name_with_owner_no_handle(
                            &client_pid,
                            parent_node_id,
                            name.as_bytes(),
                            masked_perm,
                            path,
                            Some((req.uid(), req.gid())),
                        )
                        .map(|(node_id, attr)| (None, node_id, attr))
                } else {
                    self.core
                        .create_file_child_by_id_name_with_owner(
                            &client_pid,
                            parent_node_id,
                            name.as_bytes(),
                            &options,
                            masked_perm,
                            (path, Some((req.uid(), req.gid()))),
                        )
                        .map(|(handle_id, node_id, attr)| (Some(handle_id), node_id, attr))
                };

                match create_result {
                    Ok((handle_id, node_id, attr)) => {
                        if branch_scoped_create_path {
                            self.note_target_path_dirty(&client_pid, &full_path, path);
                        }
                        let ino = self.fuse_ino_from_node(node_id);
                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        let fh = if let Some(handle_id) = handle_id {
                            if track_create_handle {
                                self.track_handle(ino, handle_id.0, &client_pid, &full_path);
                            }
                            handle_id.0
                        } else {
                            self.alloc_ephemeral_handle(ino, &client_pid, &full_path)
                        };
                        self.bump_lookup(ino, 1);
                        let open_flags = self.open_flags(false);

                        #[cfg(target_os = "linux")]
                        if self.enable_passthrough_create && self.passthrough_active() {
                            if let Some(handle_id) = handle_id {
                                match self.try_passthrough_create(
                                    PassthroughOpenRequest {
                                        ino,
                                        user_path: path,
                                        handle_id,
                                        options: &options,
                                        open_flags,
                                    },
                                    reply,
                                    &entry_ttl,
                                    &fuse_attr,
                                    0,
                                ) {
                                    Ok(()) => {
                                        self.record_new_path_for_node_non_overlay(
                                            full_path, node_id,
                                        );
                                        return;
                                    }
                                    Err(reply) => {
                                        self.record_new_path_for_node_non_overlay(
                                            full_path, node_id,
                                        );
                                        reply.created(&entry_ttl, &fuse_attr, 0, fh, open_flags);
                                        return;
                                    }
                                }
                            }
                        }

                        self.record_new_path_for_node_non_overlay(full_path, node_id);
                        reply.created(&entry_ttl, &fuse_attr, 0, fh, open_flags);
                        return;
                    }
                    Err(FsError::AlreadyExists) => {
                        reply.error(EEXIST);
                        return;
                    }
                    Err(FsError::NotFound) => {
                        reply.error(ENOENT);
                        return;
                    }
                    Err(FsError::AccessDenied) => {
                        reply.error(EACCES);
                        return;
                    }
                    Err(FsError::OperationNotPermitted) => {
                        reply.error(EPERM);
                        return;
                    }
                    Err(FsError::NotADirectory) => {
                        reply.error(ENOTDIR);
                        return;
                    }
                    Err(FsError::InvalidArgument) => {
                        reply.error(EINVAL);
                        return;
                    }
                    Err(_) => {
                        reply.error(EIO);
                        return;
                    }
                }
            }
        }

        match self.core.create(&client_pid, path, &options) {
            Ok(handle_id) => {
                if masked_perm != 0o644 {
                    if let Err(e) = self.core.set_mode(&client_pid, path, masked_perm) {
                        reply.error(match e {
                            FsError::AccessDenied => EACCES,
                            FsError::OperationNotPermitted => EPERM,
                            FsError::InvalidArgument => EINVAL,
                            _ => EIO,
                        });
                        let _ = self.core.close(&client_pid, handle_id);
                        return;
                    }
                }

                if branch_scoped_create_path {
                    self.note_target_path_dirty(&client_pid, &full_path, path);
                }

                if let Some(parent_node_id) =
                    self.resolve_parent_node_id_fast(&client_pid, parent, parent_path_bytes)
                {
                    if let (Ok(attr), Ok(node_id)) = (
                        self.core.getattr_child_by_id_name(parent_node_id, name.as_bytes()),
                        self.core.resolve_child_id_by_id_name(parent_node_id, name.as_bytes()),
                    ) {
                        let ino = self.fuse_ino_from_node(node_id);
                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        if track_create_handle {
                            self.track_handle(ino, handle_id.0, &client_pid, &full_path);
                        }
                        self.bump_lookup(ino, 1);
                        let open_flags = self.open_flags(false);

                        #[cfg(target_os = "linux")]
                        if self.enable_passthrough_create && self.passthrough_active() {
                            match self.try_passthrough_create(
                                PassthroughOpenRequest {
                                    ino,
                                    user_path: path,
                                    handle_id,
                                    options: &options,
                                    open_flags,
                                },
                                reply,
                                &entry_ttl,
                                &fuse_attr,
                                0,
                            ) {
                                Ok(()) => {
                                    self.record_path_for_node(&client_pid, full_path, node_id);
                                    return;
                                }
                                Err(reply) => {
                                    self.record_path_for_node(&client_pid, full_path, node_id);
                                    reply.created(
                                        &entry_ttl,
                                        &fuse_attr,
                                        0,
                                        handle_id.0,
                                        open_flags,
                                    );
                                    return;
                                }
                            }
                        }

                        self.record_path_for_node(&client_pid, full_path, node_id);
                        reply.created(&entry_ttl, &fuse_attr, 0, handle_id.0, open_flags);
                        return;
                    }
                }

                match self.core.getattr(&client_pid, path) {
                    Ok(attr) => match self.ensure_inode_for_path(&client_pid, &full_path, path) {
                        Ok(ino) => {
                            let fuse_attr = self.attr_to_fuse(&attr, ino);
                            if track_create_handle {
                                self.track_handle(ino, handle_id.0, &client_pid, &full_path);
                            }
                            self.bump_lookup(ino, 1);
                            let open_flags = self.open_flags(false);

                            #[cfg(target_os = "linux")]
                            if self.enable_passthrough_create && self.passthrough_active() {
                                match self.try_passthrough_create(
                                    PassthroughOpenRequest {
                                        ino,
                                        user_path: path,
                                        handle_id,
                                        options: &options,
                                        open_flags,
                                    },
                                    reply,
                                    &entry_ttl,
                                    &fuse_attr,
                                    0,
                                ) {
                                    Ok(()) => return,
                                    Err(reply) => {
                                        reply.created(
                                            &entry_ttl,
                                            &fuse_attr,
                                            0,
                                            handle_id.0,
                                            open_flags,
                                        );
                                        return;
                                    }
                                }
                            }

                            reply.created(&entry_ttl, &fuse_attr, 0, handle_id.0, open_flags);
                        }
                        Err(err) => reply.error(errno_from_fs_error(&err)),
                    },
                    Err(_) => reply.error(EIO),
                };
            }
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(FsError::AlreadyExists) => reply.error(EEXIST),
            Err(FsError::AccessDenied) => reply.error(EACCES),
            Err(_) => reply.error(EIO),
        }
    }

    fn mkdir(
        &mut self,
        req: &Request,
        parent: u64,
        name: &OsStr,
        mode: u32,
        umask: u32,
        reply: ReplyEntry,
    ) {
        // Guard component length
        if name.as_bytes().len() > NAME_MAX {
            reply.error(ENAMETOOLONG);
            return;
        }
        let client_pid = self.request_pid_for_non_overlay_fast_path(req);
        let perm_bits = mode & 0o7777;
        let masked_mode = perm_bits & (!umask & 0o7777);

        let parent_path = match self.inode_to_path_arc(parent) {
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };
        let parent_path_bytes = parent_path.as_ref();

        let name_bytes = name.as_bytes();

        if !self.overlay_enabled() {
            if let Some(parent_node_id) =
                self.resolve_parent_node_id_strict(&client_pid, parent, parent_path_bytes)
            {
                let full_path = Self::build_child_path(parent_path_bytes, name_bytes);
                let path = self.path_from_bytes(&full_path);
                match self.core.mkdir_child_by_id_name_with_owner(
                    &client_pid,
                    parent_node_id,
                    name_bytes,
                    masked_mode,
                    path,
                    Some((req.uid(), req.gid())),
                ) {
                    Ok((node_id, attr)) => {
                        let ino = self.record_new_path_for_node_non_overlay(full_path, node_id);
                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        reply.entry(&self.entry_ttl, &fuse_attr, 0);
                        self.bump_lookup(ino, 1);
                        return;
                    }
                    Err(FsError::AlreadyExists) => {
                        reply.error(EEXIST);
                        return;
                    }
                    Err(FsError::NotFound) => {
                        reply.error(ENOENT);
                        return;
                    }
                    Err(FsError::AccessDenied) => {
                        reply.error(EACCES);
                        return;
                    }
                    Err(FsError::OperationNotPermitted) => {
                        reply.error(EPERM);
                        return;
                    }
                    Err(FsError::NotADirectory) => {
                        reply.error(ENOTDIR);
                        return;
                    }
                    Err(FsError::InvalidArgument) => {
                        reply.error(EINVAL);
                        return;
                    }
                    Err(_) => {
                        reply.error(EIO);
                        return;
                    }
                }
            }
        }

        let full_path = Self::build_child_path(parent_path_bytes, name_bytes);
        let path = self.path_from_bytes(&full_path);
        let branch_scoped_mkdir_path = Self::is_branch_scoped_path_bytes(&full_path);

        if let Err(err) = self.ensure_upper_parent_dirs(&client_pid, path) {
            reply.error(match err {
                FsError::AccessDenied => EACCES,

                FsError::OperationNotPermitted => EPERM,
                FsError::NotFound => ENOENT,
                _ => EIO,
            });
            return;
        }

        match self.core.mkdir(&client_pid, path, masked_mode) {
            Ok(()) => {
                if branch_scoped_mkdir_path {
                    self.note_target_path_dirty(&client_pid, &full_path, path);
                }

                if let Some(parent_node_id) =
                    self.resolve_parent_node_id_strict(&client_pid, parent, parent_path_bytes)
                {
                    if let (Ok(attr), Ok(node_id)) = (
                        self.core.getattr_child_by_id_name(parent_node_id, name.as_bytes()),
                        self.core.resolve_child_id_by_id_name(parent_node_id, name.as_bytes()),
                    ) {
                        let ino = self.record_path_for_node(&client_pid, full_path, node_id);
                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        reply.entry(&self.entry_ttl, &fuse_attr, 0);
                        self.bump_lookup(ino, 1);
                        return;
                    }
                }

                match self.core.getattr(&client_pid, path) {
                    Ok(attr) => match self.ensure_inode_for_path(&client_pid, &full_path, path) {
                        Ok(ino) => {
                            let fuse_attr = self.attr_to_fuse(&attr, ino);
                            reply.entry(&self.entry_ttl, &fuse_attr, 0);
                            self.bump_lookup(ino, 1);
                        }
                        Err(err) => reply.error(errno_from_fs_error(&err)),
                    },
                    Err(_) => reply.error(EIO),
                }
            }
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(FsError::AlreadyExists) => reply.error(EEXIST),
            Err(FsError::AccessDenied) => reply.error(EACCES),
            Err(_) => reply.error(EIO),
        }
    }

    fn unlink(&mut self, req: &Request, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        // Guard component length
        if name.as_bytes().len() > NAME_MAX {
            reply.error(ENAMETOOLONG);
            return;
        }
        let parent_path = match self.inode_to_path(parent) {
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let mut full_path = parent_path.to_vec();
        if !full_path.ends_with(b"/") {
            full_path.push(b'/');
        }
        full_path.extend_from_slice(name.as_bytes());

        let path = self.path_from_bytes(&full_path);
        let client_pid = self.get_client_pid(req);

        match self.core.unlink(&client_pid, path) {
            Ok(()) => {
                self.purge_by_canonical_path(
                    &client_pid,
                    &full_path,
                    Some(parent),
                    Some(name.as_bytes()),
                );
                reply.ok();
            }
            Err(FsError::NotFound) => {
                if self.overlay_enabled() && self.lower_entry_exists(path) {
                    self.record_whiteout(full_path.clone());
                    self.purge_by_canonical_path(
                        &client_pid,
                        &full_path,
                        Some(parent),
                        Some(name.as_bytes()),
                    );
                    reply.ok();
                } else {
                    reply.error(ENOENT);
                }
            }
            Err(FsError::AccessDenied) => reply.error(EACCES),
            Err(FsError::IsADirectory) => reply.error(EISDIR),
            Err(_) => reply.error(EIO),
        }
    }

    fn rmdir(&mut self, req: &Request, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        // Guard component length
        if name.as_bytes().len() > NAME_MAX {
            reply.error(ENAMETOOLONG);
            return;
        }
        let parent_path = match self.inode_to_path(parent) {
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let mut full_path = parent_path.to_vec();
        if !full_path.ends_with(b"/") {
            full_path.push(b'/');
        }
        full_path.extend_from_slice(name.as_bytes());

        let path = self.path_from_bytes(&full_path);
        let client_pid = self.get_client_pid(req);

        match self.core.rmdir(&client_pid, path) {
            Ok(()) => {
                self.purge_by_canonical_path(
                    &client_pid,
                    &full_path,
                    Some(parent),
                    Some(name.as_bytes()),
                );
                reply.ok();
            }
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(FsError::Busy) => reply.error(ENOTEMPTY),
            Err(FsError::AccessDenied) => reply.error(EACCES),
            Err(FsError::NotADirectory) => reply.error(ENOTDIR),
            Err(FsError::InvalidArgument) => reply.error(EINVAL),
            Err(_) => reply.error(EIO),
        }
    }

    fn rename(
        &mut self,
        req: &Request,
        parent: u64,
        name: &OsStr,
        newparent: u64,
        newname: &OsStr,
        _flags: u32,
        reply: ReplyEmpty,
    ) {
        // Guard component length
        if name.as_bytes().len() > NAME_MAX || newname.as_bytes().len() > NAME_MAX {
            reply.error(ENAMETOOLONG);
            return;
        }
        let parent_path = match self.inode_to_path(parent) {
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let newparent_path = match self.inode_to_path(newparent) {
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let mut old_path = parent_path.to_vec();
        if !old_path.ends_with(b"/") {
            old_path.push(b'/');
        }
        old_path.extend_from_slice(name.as_bytes());

        let mut new_path = newparent_path.to_vec();
        if !new_path.ends_with(b"/") {
            new_path.push(b'/');
        }
        new_path.extend_from_slice(newname.as_bytes());

        if old_path == new_path {
            reply.ok();
            return;
        }

        let old_path_obj = self.path_from_bytes(&old_path);
        let new_path_obj = self.path_from_bytes(&new_path);
        let client_pid = self.get_client_pid(req);

        let old_name_bytes = name.as_bytes();
        let new_name_bytes = newname.as_bytes();

        match self.core.rename(&client_pid, old_path_obj, new_path_obj) {
            Ok(()) => {
                self.purge_by_canonical_path(
                    &client_pid,
                    &new_path,
                    Some(newparent),
                    Some(new_name_bytes),
                );

                let moved_special = self.path_special_kinds.remove(&old_path);
                self.note_target_path_dirty(&client_pid, &new_path, new_path_obj);
                if let Some(removal) = self.remove_path_mapping(&client_pid, &old_path) {
                    let _inode =
                        self.record_path_for_node(&client_pid, new_path.clone(), removal.node_id);
                    if let Some(kind) = moved_special {
                        self.path_special_kinds.insert(new_path.clone(), kind);
                    }
                } else if let Some(kind) = moved_special {
                    // Restore metadata if the mapping removal failed.
                    self.path_special_kinds.insert(old_path.clone(), kind);
                }

                let mut old_prefix = old_path.clone();
                if !old_prefix.ends_with(b"/") {
                    old_prefix.push(b'/');
                }
                let mut new_prefix = new_path.clone();
                if !new_prefix.ends_with(b"/") {
                    new_prefix.push(b'/');
                }
                self.note_target_path_dirty(
                    &client_pid,
                    &old_prefix,
                    self.path_from_bytes(&old_prefix),
                );
                self.rewrite_cached_path_prefix(&client_pid, &old_prefix, &new_prefix);

                self.invalidate_entry(parent, old_name_bytes);
                self.invalidate_entry(newparent, new_name_bytes);
                reply.ok();
            }
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(FsError::AlreadyExists) => reply.error(EEXIST),
            Err(FsError::AccessDenied) => reply.error(EACCES),
            Err(FsError::NotADirectory) => reply.error(ENOTDIR),
            Err(FsError::IsADirectory) => reply.error(EISDIR),
            Err(FsError::Busy) => reply.error(ENOTEMPTY),
            Err(FsError::InvalidArgument) => reply.error(EINVAL),
            Err(_) => reply.error(EIO),
        }
    }

    fn symlink(
        &mut self,
        req: &Request,
        parent: u64,
        name: &OsStr,
        link: &std::path::Path,
        reply: ReplyEntry,
    ) {
        // Guard component length
        if name.as_bytes().len() > NAME_MAX {
            reply.error(ENAMETOOLONG);
            return;
        }

        let parent_path = match self.inode_to_path(parent) {
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        // Construct link path (where the symlink will live)
        let mut linkpath = parent_path.to_vec();
        if !linkpath.ends_with(b"/") {
            linkpath.push(b'/');
        }
        linkpath.extend_from_slice(name.as_bytes());
        let linkpath_obj = self.path_from_bytes(&linkpath);

        let client_pid = self.get_client_pid(req);
        match self.core.symlink(&client_pid, &link.to_string_lossy(), linkpath_obj) {
            Ok(()) => match self.core.getattr(&client_pid, linkpath_obj) {
                Ok(attr) => {
                    match self.ensure_inode_for_path(&client_pid, &linkpath, linkpath_obj) {
                        Ok(ino) => {
                            let fuse_attr = self.attr_to_fuse(&attr, ino);
                            reply.entry(&self.entry_ttl, &fuse_attr, 0);
                            self.bump_lookup(ino, 1);
                        }
                        Err(err) => reply.error(errno_from_fs_error(&err)),
                    }
                }
                Err(_) => reply.error(EIO),
            },
            Err(FsError::AlreadyExists) => reply.error(EEXIST),
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(FsError::NotADirectory) => reply.error(ENOTDIR),
            Err(FsError::AccessDenied) => reply.error(EACCES),
            Err(FsError::InvalidArgument) => reply.error(EINVAL),
            Err(_) => reply.error(EIO),
        }
    }

    fn link(
        &mut self,
        req: &Request,
        ino: u64,
        newparent: u64,
        newname: &OsStr,
        reply: ReplyEntry,
    ) {
        // Guard component length
        if newname.as_bytes().len() > NAME_MAX {
            reply.error(ENAMETOOLONG);
            return;
        }

        let old_path_bytes = match self.inode_to_path(ino) {
            Some(p) => p.to_vec(),
            None => {
                reply.error(ENOENT);
                return;
            }
        };
        let newparent_path = match self.inode_to_path(newparent) {
            Some(p) => p.to_vec(),
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let mut new_path = newparent_path.to_vec();
        if !new_path.ends_with(b"/") {
            new_path.push(b'/');
        }
        new_path.extend_from_slice(newname.as_bytes());

        let client_pid = self.get_client_pid(req);
        let old_path = self.path_from_bytes(&old_path_bytes);
        let new_path_obj = self.path_from_bytes(&new_path);

        let result = match self.node_id_from_inode(ino) {
            Some(node_id) => self.core.link_node(&client_pid, node_id, new_path_obj),
            None => self.core.link(&client_pid, old_path, new_path_obj),
        };

        match result {
            Ok(()) => match self.core.getattr(&client_pid, new_path_obj) {
                Ok(attr) => {
                    // Use record_hardlink_path instead of record_path_for_node to avoid
                    // overwriting the inode → path mapping. This is critical for macFUSE
                    // compatibility: see macFUSE issues #409 and #466.
                    self.record_hardlink_path(new_path.clone(), ino);
                    let fuse_attr = self.attr_to_fuse(&attr, ino);
                    let entry_ttl = self.entry_ttl_for_path(&client_pid, &new_path, new_path_obj);
                    reply.entry(&entry_ttl, &fuse_attr, 0);
                    self.bump_lookup(ino, 1);
                }
                Err(_) => reply.error(EIO),
            },
            Err(FsError::AlreadyExists) => reply.error(EEXIST),
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(FsError::IsADirectory) => reply.error(EISDIR),
            Err(FsError::AccessDenied) => reply.error(EACCES),
            Err(_) => reply.error(EIO),
        }
    }

    fn ioctl(
        &mut self,
        _req: &Request,
        ino: u64,
        _fh: u64,
        _flags: u32,
        cmd: u32,
        data: &[u8],
        out_size: u32,
        reply: fuser::ReplyIoctl,
    ) {
        // Only handle ioctl on the control file
        if ino != CONTROL_FILE_INO {
            reply.error(libc::ENOTTY);
            return;
        }

        if cmd != AGENTFS_IOCTL_CMD {
            reply.error(libc::ENOTTY);
            return;
        }

        let request_payload = match Self::extract_framed_payload(data) {
            Ok(payload) => payload,
            Err(errno) => {
                reply.error(errno);
                return;
            }
        };

        let caller_pid = self.get_client_pid(_req).as_u32();
        match self.handle_control_ioctl_with_caller(request_payload, _req.uid(), caller_pid) {
            Ok(response_payload) => {
                let response_data = Self::frame_response_bytes(response_payload);
                if response_data.len() > out_size as usize {
                    reply.error(libc::EINVAL);
                } else {
                    reply.ioctl(0, &response_data);
                }
            }
            Err(errno) => reply.error(errno),
        }
    }

    fn fsync(&mut self, req: &Request, ino: u64, fh: u64, datasync: bool, reply: ReplyEmpty) {
        if ino == CONTROL_FILE_INO {
            reply.ok(); // No-op for control file
            return;
        }

        if let Some(lower) = self.lower_handles.get(&fh) {
            let result = if datasync {
                lower.file.sync_data()
            } else {
                lower.file.sync_all()
            };

            match result {
                Ok(()) => reply.ok(),
                Err(err) => {
                    if let Some(errno) = err.raw_os_error() {
                        reply.error(errno);
                    } else {
                        reply.error(EIO);
                    }
                }
            }
            return;
        }

        let handle_id = HandleId(fh);
        let client_pid = self.pid_for_handle_or_request(fh, req);

        if let Err(errno) = self.wait_for_handle_writes(fh) {
            reply.error(errno);
            return;
        }

        if let Some(info) = self.handle_index.get(&fh) {
            if !info.core_handle {
                let Some(node_id) = self.node_id_from_inode(ino) else {
                    reply.error(ENOENT);
                    return;
                };
                match self.core.fsync_default_stream_by_node_id(&client_pid, node_id, datasync) {
                    Ok(()) => reply.ok(),
                    Err(FsError::AccessDenied) => reply.error(EACCES),
                    Err(FsError::InvalidArgument) => reply.error(EINVAL),
                    Err(FsError::NotFound) => reply.error(ENOENT),
                    Err(_) => reply.error(EIO),
                }
                return;
            }
        }

        if self.is_untracked_ephemeral_handle(fh) {
            let Some(node_id) = self.node_id_from_inode(ino) else {
                reply.error(ENOENT);
                return;
            };
            match self.core.fsync_default_stream_by_node_id(&client_pid, node_id, datasync) {
                Ok(()) => reply.ok(),
                Err(FsError::AccessDenied) => reply.error(EACCES),
                Err(FsError::InvalidArgument) => reply.error(EINVAL),
                Err(FsError::NotFound) => reply.error(ENOENT),
                Err(_) => reply.error(EIO),
            }
            return;
        }

        #[cfg(target_os = "linux")]
        if self.passthrough_handles.contains_key(&fh) {
            self.maybe_refresh_passthrough_metadata(fh);
        }

        match self.core.fsync(&client_pid, handle_id, datasync) {
            Ok(()) => reply.ok(),
            Err(FsError::AccessDenied) => reply.error(EACCES),
            Err(FsError::InvalidArgument) => reply.error(EINVAL),
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(_) => reply.error(EIO),
        }
    }

    fn flush(&mut self, _req: &Request, ino: u64, fh: u64, _lock_owner: u64, reply: ReplyEmpty) {
        if ino == CONTROL_FILE_INO {
            reply.ok(); // No-op for control file
            return;
        }

        if let Err(errno) = self.wait_for_handle_writes(fh) {
            reply.error(errno);
        } else {
            reply.ok();
        }
    }

    fn getxattr(&mut self, req: &Request, ino: u64, name: &OsStr, size: u32, reply: ReplyXattr) {
        if ino == CONTROL_FILE_INO {
            reply.error(libc::ENODATA);
            return;
        }

        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p.to_vec(),
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let name_str = name.to_str().unwrap_or("");
        let client_pid = self.get_client_pid(req);
        let path = self.path_from_bytes(&path_bytes);

        match self.core.xattr_get(&client_pid, path, name_str) {
            Ok(value) => {
                if size == 0 {
                    reply.size(value.len() as u32);
                } else if value.len() <= size as usize {
                    reply.data(&value);
                } else {
                    reply.error(libc::ERANGE);
                }
            }
            Err(FsError::NotFound) => reply.error(libc::ENODATA),
            Err(_) => reply.error(EIO),
        }
    }

    fn setxattr(
        &mut self,
        req: &Request,
        ino: u64,
        name: &OsStr,
        value: &[u8],
        flags: i32,
        _position: u32,
        reply: ReplyEmpty,
    ) {
        if ino == CONTROL_FILE_INO {
            reply.error(libc::EPERM);
            return;
        }

        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p.to_vec(),
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let name_str = name.to_str().unwrap_or("");
        let client_pid = self.get_client_pid(req);
        let path = self.path_from_bytes(&path_bytes);

        // Handle flags (XATTR_CREATE, XATTR_REPLACE) with proper check-then-act logic
        let create = flags == libc::XATTR_CREATE;
        let replace = flags == libc::XATTR_REPLACE;

        // Check-then-act logic
        if create || replace {
            let exists = self.core.xattr_get(&client_pid, path, name_str).is_ok();

            if create && exists {
                reply.error(libc::EEXIST); // Fail: XATTR_CREATE and it already exists
                return;
            }
            if replace && !exists {
                reply.error(libc::ENODATA); // Fail: XATTR_REPLACE and it doesn't exist
                return;
            }
        }

        // Proceed with the set operation
        match self.core.xattr_set(&client_pid, path, name_str, value) {
            Ok(()) => reply.ok(),
            Err(FsError::NotFound) => reply.error(ENOENT), // File not found
            Err(_) => reply.error(EIO),
        }
    }

    fn listxattr(&mut self, req: &Request, ino: u64, size: u32, reply: ReplyXattr) {
        if ino == CONTROL_FILE_INO {
            reply.size(0);
            return;
        }

        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p.to_vec(),
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let client_pid = self.get_client_pid(req);
        let path = self.path_from_bytes(&path_bytes);

        match self.core.xattr_list(&client_pid, path) {
            Ok(names) => {
                let mut buffer = Vec::new();
                for name in &names {
                    buffer.extend_from_slice(name.as_bytes());
                    buffer.push(0); // NUL terminator
                }

                if size == 0 {
                    reply.size(buffer.len() as u32);
                } else if buffer.len() <= size as usize {
                    reply.data(&buffer);
                } else {
                    reply.error(libc::ERANGE);
                }
            }
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(_) => reply.error(EIO),
        }
    }

    fn removexattr(&mut self, req: &Request, ino: u64, name: &OsStr, reply: ReplyEmpty) {
        if ino == CONTROL_FILE_INO {
            reply.error(libc::EPERM);
            return;
        }

        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p.to_vec(),
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let name_str = name.to_str().unwrap_or("");
        let client_pid = self.get_client_pid(req);
        let path = self.path_from_bytes(&path_bytes);

        match self.core.xattr_remove(&client_pid, path, name_str) {
            Ok(()) => reply.ok(),
            Err(FsError::NotFound) => reply.error(libc::ENODATA),
            Err(_) => reply.error(EIO),
        }
    }

    fn fallocate(
        &mut self,
        req: &Request,
        ino: u64,
        fh: u64,
        offset: i64,
        length: i64,
        mode: i32,
        reply: ReplyEmpty,
    ) {
        if ino == CONTROL_FILE_INO {
            reply.error(libc::EPERM);
            return;
        }
        if offset < 0 || length < 0 {
            reply.error(libc::EINVAL);
            return;
        }

        // fallocate is Linux-specific; macOS doesn't support it
        #[cfg(target_os = "macos")]
        {
            // Suppress unused variable warnings
            let _ = (req, fh, mode);
            reply.error(libc::ENOTSUP);
        }

        #[cfg(target_os = "linux")]
        {
            let punch = mode & libc::FALLOC_FL_PUNCH_HOLE;
            let zero_range = mode & libc::FALLOC_FL_ZERO_RANGE;
            let unsupported = mode
                & !(libc::FALLOC_FL_PUNCH_HOLE
                    | libc::FALLOC_FL_KEEP_SIZE
                    | libc::FALLOC_FL_ZERO_RANGE);
            if unsupported != 0 {
                reply.error(libc::EOPNOTSUPP);
                return;
            }
            let mut fallocate_mode = FallocateMode::Allocate;
            if punch != 0 {
                if (mode & libc::FALLOC_FL_KEEP_SIZE) == 0 {
                    reply.error(libc::EOPNOTSUPP);
                    return;
                }
                fallocate_mode = FallocateMode::PunchHole;
            } else if zero_range != 0 {
                fallocate_mode = FallocateMode::Allocate;
            }

            let client_pid = self.get_client_pid(req);
            if let Some(path_bytes) = self.inode_to_path(ino) {
                let canonical_path = path_bytes.to_vec();
                let logical_path = self.path_from_bytes(&canonical_path);
                self.mark_target_path_dirty(&client_pid, &canonical_path, logical_path);
            }
            let handle_id = HandleId(fh);
            match self.core.fallocate(
                &client_pid,
                handle_id,
                fallocate_mode,
                offset as u64,
                length as u64,
            ) {
                Ok(()) => reply.ok(),
                Err(FsError::AccessDenied) => reply.error(EACCES),
                Err(FsError::InvalidArgument) => reply.error(EINVAL),
                Err(FsError::Unsupported) => reply.error(libc::ENOTSUP),
                Err(_) => reply.error(EIO),
            }
        }
    }

    fn copy_file_range(
        &mut self,
        req: &Request,
        ino_in: u64,
        fh_in: u64,
        offset_in: i64,
        ino_out: u64,
        fh_out: u64,
        offset_out: i64,
        len: u64,
        flags: u32,
        reply: ReplyWrite,
    ) {
        debug!(
            target: "agentfs::fuse",
            "copy_file_range ino_in={} ino_out={} fh_in={} fh_out={} len={}",
            ino_in,
            ino_out,
            fh_in,
            fh_out,
            len
        );
        if ino_in == CONTROL_FILE_INO || ino_out == CONTROL_FILE_INO {
            reply.error(libc::EPERM);
            return;
        }
        if flags != 0 || offset_in < 0 || offset_out < 0 {
            reply.error(libc::EOPNOTSUPP);
            return;
        }
        let client_pid = self.get_client_pid(req);
        if let Some(path_bytes) = self.inode_to_path(ino_out) {
            let canonical_path = path_bytes.to_vec();
            let logical_path = self.path_from_bytes(&canonical_path);
            self.mark_target_path_dirty(&client_pid, &canonical_path, logical_path);
        }
        let src_handle = HandleId(fh_in);
        let dst_handle = HandleId(fh_out);
        match self.core.copy_file_range(
            &client_pid,
            src_handle,
            dst_handle,
            offset_in as u64,
            offset_out as u64,
            len,
        ) {
            Ok(bytes) => {
                if bytes > u32::MAX as u64 {
                    reply.error(EIO);
                } else {
                    reply.written(bytes as u32);
                }
            }
            Err(FsError::AccessDenied) => reply.error(EACCES),
            Err(FsError::InvalidArgument) => reply.error(EINVAL),
            Err(FsError::Unsupported) => reply.error(libc::ENOSYS),
            Err(_) => reply.error(EIO),
        }
    }

    fn setattr(
        &mut self,
        req: &Request,
        ino: u64,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        fh: Option<u64>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<u32>,
        reply: ReplyAttr,
    ) {
        // Resolve path for inode
        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let canonical_path = path_bytes.to_vec();

        if self.is_whiteouted(&canonical_path) {
            reply.error(ENOENT);
            return;
        }

        let path = self.path_from_bytes(&canonical_path);
        let client_pid = self.get_client_pid(req);
        let metadata_lock = Arc::clone(&self.metadata_lock);
        let _metadata_guard = metadata_lock.lock().unwrap();
        let mut metadata_changed = false;
        if size.is_some() {
            self.mark_target_path_dirty(&client_pid, &canonical_path, path);
        }

        let needs_materialization = mode.is_some()
            || uid.is_some()
            || gid.is_some()
            || size.is_some()
            || atime.is_some()
            || mtime.is_some();

        if self.overlay_enabled() && needs_materialization {
            let upper_exists = match self.core.has_upper_entry(&self.internal_pid, path) {
                Ok(exists) => exists,
                Err(err) => {
                    warn!(
                        target: "agentfs::fuse",
                        path = %path.display(),
                        ?err,
                        "has_upper_entry failed during setattr"
                    );
                    reply.error(errno_from_fs_error(&err));
                    return;
                }
            };
            if !upper_exists {
                if self.lower_entry_exists(path) {
                    let internal_pid = self.internal_pid;
                    if let Err(err) = self.copy_lower_to_upper(&internal_pid, path, &canonical_path)
                    {
                        reply.error(match err {
                            FsError::AccessDenied => EACCES,

                            FsError::OperationNotPermitted => EPERM,
                            FsError::NotFound => ENOENT,
                            _ => EIO,
                        });
                        return;
                    }
                } else {
                    reply.error(ENOENT);
                    return;
                }
            }
        }

        // Apply size (truncate)
        if let Some(new_size) = size {
            if let Some(fh_val) = fh {
                let h = HandleId(fh_val);
                if let Err(e) = self.core.ftruncate(&client_pid, h, new_size) {
                    reply.error(match e {
                        FsError::NotFound => ENOENT,
                        FsError::AccessDenied => EACCES,

                        FsError::OperationNotPermitted => EPERM,
                        FsError::InvalidArgument => EINVAL,
                        FsError::Unsupported => libc::ENOTSUP,
                        _ => EIO,
                    });
                    return;
                }
                metadata_changed = true;
            } else {
                // Path-based truncate: open for write, then ftruncate
                let opts = OpenOptions {
                    write: true,
                    ..OpenOptions::default()
                };
                match self.core.open(&client_pid, path, &opts) {
                    Ok(h) => {
                        if let Err(e) = self.core.ftruncate(&client_pid, h, new_size) {
                            reply.error(match e {
                                FsError::NotFound => ENOENT,
                                FsError::AccessDenied => EACCES,

                                FsError::OperationNotPermitted => EPERM,
                                FsError::InvalidArgument => EINVAL,
                                FsError::Unsupported => libc::ENOTSUP,
                                _ => EIO,
                            });
                            return;
                        }
                        let _ = self.core.close(&client_pid, h);
                        metadata_changed = true;
                    }
                    Err(e) => {
                        reply.error(match e {
                            FsError::NotFound => ENOENT,
                            FsError::AccessDenied => EACCES,

                            FsError::OperationNotPermitted => EPERM,
                            _ => EIO,
                        });
                        return;
                    }
                }
            }
        }

        // Apply mode (chmod)
        if let Some(new_mode) = mode {
            let chmod_target_node = if let Some(fh_val) = fh {
                self.core.describe_handle_node(HandleId(fh_val)).ok()
            } else {
                self.core
                    .resolve_path_public(&client_pid, path)
                    .ok()
                    .map(|(node_id, _)| node_id)
            };
            debug!(
                target: "agentfs::fuse",
                event = "setattr_chmod",
                path = %path.display(),
                mode = format_args!("{:#o}", new_mode),
                fh = fh.unwrap_or(u64::MAX),
                by_handle = fh.is_some(),
                target_node = ?chmod_target_node
            );
            if let Some(fh_val) = fh {
                if let Err(e) = self.core.fchmod(&client_pid, HandleId(fh_val), new_mode) {
                    reply.error(match e {
                        FsError::NotFound => ENOENT,
                        FsError::AccessDenied => EACCES,

                        FsError::OperationNotPermitted => EPERM,
                        _ => EIO,
                    });
                    return;
                }
                metadata_changed = true;
            } else if let Err(e) = self.core.fchmodat(&client_pid, path, new_mode, 0) {
                reply.error(match e {
                    FsError::NotFound => ENOENT,
                    FsError::AccessDenied => EACCES,

                    FsError::OperationNotPermitted => EPERM,
                    _ => EIO,
                });
                return;
            } else {
                metadata_changed = true;
            }
        }

        // Apply ownership (chown)
        if uid.is_some() || gid.is_some() {
            let new_uid = uid.unwrap_or(u32::MAX);
            let new_gid = gid.unwrap_or(u32::MAX);
            debug!(
                target: "agentfs::fuse",
                event = "setattr_chown_start",
                path = %path.display(),
                req_uid = req.uid(),
                req_gid = req.gid(),
                new_uid,
                new_gid,
                fh = fh.unwrap_or(u64::MAX)
            );
            if let Err(err) = self.core.getattr(&client_pid, path) {
                match err {
                    FsError::AccessDenied => {
                        debug!(
                            target: "agentfs::fuse",
                            event = "chown_getattr_denied",
                            path = %path.display()
                        );
                        reply.error(EACCES);
                        return;
                    }
                    FsError::NotFound => {
                        // allow copy-up flow to attempt materialization
                    }
                    _ => {
                        warn!(
                            target: "agentfs::fuse",
                            event = "chown_getattr_failed",
                            path = %path.display(),
                            new_uid,
                            new_gid,
                            errno = errno_from_fs_error(&err),
                            ?err
                        );
                        reply.error(errno_from_fs_error(&err));
                        return;
                    }
                }
            }
            if let Some(parent_path) = path.parent() {
                let client_attr = self.core.getattr(&client_pid, parent_path);
                let internal_attr = self.core.getattr(&self.internal_pid, parent_path);
                let parent_inode = self
                    .core
                    .resolve_path_public(&self.internal_pid, parent_path)
                    .map(|(ino, _)| ino)
                    .ok();
                debug!(
                    target: "agentfs::fuse",
                    event = "chown_parent_exec_check",
                    child = %path.display(),
                    parent = %parent_path.display(),
                    parent_ino = parent_inode.unwrap_or(0),
                    client_mode = client_attr.as_ref().map(|attr| format!("{:#o}", attr.mode_bits)).unwrap_or_else(|_| "ERR".into()),
                    internal_mode = internal_attr
                        .as_ref()
                        .map(|attr| format!("{:#o}", attr.mode_bits))
                        .unwrap_or_else(|_| "ERR".into())
                );
                if let Err(err) =
                    self.core.check_path_access(&client_pid, parent_path, false, false, true)
                {
                    let errno = match err {
                        FsError::AccessDenied => EACCES,
                        FsError::NotFound => ENOENT,
                        _ => errno_from_fs_error(&err),
                    };
                    debug!(
                        target: "agentfs::fuse",
                        event = "chown_parent_exec_check_failed",
                        path = %path.display(),
                        parent = %parent_path.display(),
                        errno,
                        ?err
                    );
                    reply.error(errno);
                    return;
                }
            } else {
                debug!(
                    target: "agentfs::fuse",
                    event = "chown_parent_missing",
                    path = %path.display()
                );
            }
            let core = Arc::clone(&self.core);
            let attempt_chown = |pid: &PID| -> FsResult<()> {
                if let Some(fh_val) = fh {
                    core.fchown(pid, HandleId(fh_val), new_uid, new_gid)
                } else {
                    core.fchownat(pid, path, new_uid, new_gid, 0)
                }
            };

            match attempt_chown(&client_pid) {
                Ok(()) => {}
                Err(FsError::NotFound)
                    if self.overlay_enabled() && self.lower_entry_exists(path) =>
                {
                    let internal_pid = self.internal_pid;
                    if let Err(err) = self.copy_lower_to_upper(&internal_pid, path, &canonical_path)
                    {
                        let errno = match err {
                            FsError::AccessDenied => EACCES,

                            FsError::OperationNotPermitted => EPERM,
                            FsError::NotFound => ENOENT,
                            _ => EIO,
                        };
                        debug!(
                            target: "agentfs::fuse",
                            event = "copy_up_failed_before_chown",
                            path = %path.display(),
                            errno,
                            ?err
                        );
                        reply.error(errno);
                        return;
                    }

                    if let Err(e) = attempt_chown(&client_pid) {
                        warn!(
                            target: "agentfs::fuse",
                            path = %path.display(),
                            requested_uid = new_uid,
                            requested_gid = new_gid,
                            ?e,
                            "fchown retry failed after copy-up"
                        );
                        let errno = match e {
                            FsError::NotFound => ENOENT,
                            FsError::AccessDenied => EACCES,

                            FsError::OperationNotPermitted => EPERM,
                            _ => EIO,
                        };
                        debug!(
                            target: "agentfs::fuse",
                            event = "chown_retry_failed",
                            path = %path.display(),
                            errno,
                            ?e
                        );
                        reply.error(errno);
                        return;
                    }
                }
                Err(e) => {
                    let errno = match e {
                        FsError::NotFound => ENOENT,
                        FsError::AccessDenied => EACCES,

                        FsError::OperationNotPermitted => EPERM,
                        _ => EIO,
                    };
                    warn!(
                        target: "agentfs::fuse",
                        event = "chown_failed",
                        path = %path.display(),
                        requested_uid = new_uid,
                        requested_gid = new_gid,
                        errno,
                        ?e,
                        "fchown operation failed during setattr"
                    );
                    debug!(
                        target: "agentfs::fuse",
                        event = "chown_failed",
                        path = %path.display(),
                        errno,
                        ?e
                    );
                    reply.error(errno);
                    return;
                }
            }
            metadata_changed = true;
        }

        // Apply timestamps (utimens)
        if atime.is_some() || mtime.is_some() {
            let to_ts = |tor: Option<TimeOrNow>| -> TimespecData {
                match tor {
                    Some(TimeOrNow::Now) => TimespecData {
                        tv_sec: 0,
                        tv_nsec: libc::UTIME_NOW as u32,
                    },
                    Some(TimeOrNow::SpecificTime(t)) => {
                        let dur = t.duration_since(UNIX_EPOCH).unwrap_or_default();
                        TimespecData {
                            tv_sec: dur.as_secs(),
                            tv_nsec: dur.subsec_nanos(),
                        }
                    }
                    None => TimespecData {
                        tv_sec: 0,
                        tv_nsec: libc::UTIME_OMIT as u32,
                    },
                }
            };

            let a_ts = to_ts(atime);
            let m_ts = to_ts(mtime);

            if let Some(fh_val) = fh {
                if let Err(e) =
                    self.core.futimens(&client_pid, HandleId(fh_val), Some((a_ts, m_ts)))
                {
                    reply.error(match e {
                        FsError::NotFound => ENOENT,
                        FsError::AccessDenied => EACCES,

                        FsError::OperationNotPermitted => EPERM,
                        _ => EIO,
                    });
                    return;
                }
                metadata_changed = true;
            } else if let Err(e) = self.core.utimensat(&client_pid, path, Some((a_ts, m_ts)), 0) {
                reply.error(match e {
                    FsError::NotFound => ENOENT,
                    FsError::AccessDenied => EACCES,

                    FsError::OperationNotPermitted => EPERM,
                    _ => EIO,
                });
                return;
            } else {
                metadata_changed = true;
            }
        }

        if metadata_changed {
            if let Some((parent_ino, name)) =
                self.resolve_parent_and_name(&client_pid, &canonical_path, None, None)
            {
                self.invalidate_entry(parent_ino, name.as_os_str().as_bytes());
            }
            self.invalidate_inode_metadata(ino);
        }

        // Return updated attributes
        match self.core.getattr(&client_pid, path) {
            Ok(attr) => {
                let fuse_attr = self.attr_to_fuse(&attr, ino);
                reply.attr(&self.attr_ttl, &fuse_attr);
            }
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(_) => reply.error(EIO),
        }
    }
}
