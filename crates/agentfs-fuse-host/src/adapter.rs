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
    Attributes, BranchId, FsConfig, FsCore, FsError, HandleId, OpenOptions, SpecialNodeKind,
    error::FsResult,
    path_classify::{self, ResolvedPath},
    storage::PassthroughBackingHandle,
    vfs::PID,
};
use agentfs_proto::messages::{StatData, TimespecData};
use ahash::{AHashMap as HashMap, AHashSet as HashSet};
use crossbeam_queue::SegQueue;

use fuser::{
    FUSE_ROOT_ID, FileAttr, FileType, Notifier, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory,
    ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, ReplyXattr, Request, TimeOrNow,
    consts::FOPEN_DIRECT_IO, fuse_forget_one,
};
// Linux-only passthrough support (requires abi-7-40 feature)
#[cfg(target_os = "linux")]
use fuser::{BackingId, consts::FUSE_PASSTHROUGH};
use libc::{
    EACCES, EBADF, EBUSY, EEXIST, EINVAL, EIO, EISDIR, ELOOP, ENAMETOOLONG, ENOENT, ENOSYS,
    ENOTDIR, ENOTEMPTY, ENOTSUP, EPERM, ESTALE, O_ACCMODE, c_int,
};
use serde_json::json;
use ssz::{Decode, Encode};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Condvar, Mutex, Weak,
    atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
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

/// fuser exposes `FOPEN_DIRECT_IO` but not `FOPEN_NOFLUSH`; the Linux FUSE ABI defines the
/// flag at bit 5 in `fuse_file_info.open_flags` / `fuse_open_out.open_flags`.
const FOPEN_NOFLUSH_FLAG: u32 = 1 << 5;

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

/// Synthetic PID assignments for requests that arrive without a valid client PID.
const PSEUDO_PID_BASE: u32 = 0x4000_0000;
const EPHEMERAL_HANDLE_BASE: u64 = 1 << 63;
const PATH_CACHE_CAPACITY_MULTIPLIER: usize = 16;
const MIN_PATH_CACHE_CAPACITY: usize = 64;
const MAX_PATH_CACHE_CAPACITY: usize = 262_144;
const CLIENT_IDENTITY_CACHE_CAPACITY: usize = 64;
const DEFAULT_ASYNC_INLINE_MAX_WRITE_BYTES: usize = 4 * 1024;
const DEFAULT_ASYNC_DIRECT_MIN_WRITE_BYTES: usize = 256 * 1024;

/// FUSE capability bit for writeback caching (ABI 7.23+).
const FUSE_WRITEBACK_CACHE_FLAG: u64 = 1 << 16;

/// M4: Classifies FUSE mount paths to support the Branch Directory Architecture.
// Path classification and inode generation are shared with FSKit via agentfs_core::path_classify.
// Local aliases for convenience:
fn resolve_fuse_path(path: &Path) -> ResolvedPath {
    path_classify::resolve_branch_path(path)
}

fn generate_inode(branch_id: BranchId, path: &Path) -> u64 {
    path_classify::generate_inode(branch_id, path)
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
                                job.completion.record_error(errno_from_fs_error(&err));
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

struct NotifierDispatcher {
    sender: Option<mpsc::Sender<(Notifier, NotifierTask)>>,
    handle: Option<JoinHandle<()>>,
}

impl NotifierDispatcher {
    fn new() -> Self {
        let (sender, receiver) = mpsc::channel::<(Notifier, NotifierTask)>();
        let handle =
            match thread::Builder::new().name("agentfs-fuse-inval".into()).spawn(move || {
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

// Linux-only passthrough handle (requires abi-7-40 feature for BackingId)
#[cfg(target_os = "linux")]
struct PassthroughHandle {
    backing: BackingId,
    writable: bool,
    node_id: u64,
    stream_name: String,
    backing_handle: Option<PassthroughBackingHandle>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CachedClientIdentity {
    pid: PID,
    uid: u32,
    gid: u32,
}

struct PassthroughOpenRequest<'a> {
    ino: u64,
    user_path: &'a Path,
    handle_id: HandleId,
    options: &'a OpenOptions,
}

struct NoHandleCreateReplyRequest<'a> {
    entry_ttl: &'a Duration,
    attr: Attributes,
    node_id: u64,
    options: &'a OpenOptions,
    canonical_path: Option<Vec<u8>>,
    #[cfg(target_os = "linux")]
    backing_handle: Option<PassthroughBackingHandle>,
}

#[cfg(target_os = "linux")]
struct NoHandleCreatePassthroughRequest<'a> {
    ino: u64,
    fh: u64,
    node_id: u64,
    options: &'a OpenOptions,
    ttl: &'a Duration,
    attr: &'a FileAttr,
    generation: u64,
    backing_handle: PassthroughBackingHandle,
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

#[derive(Default)]
struct OpProfileCounter {
    count: AtomicU64,
    total_nanos: AtomicU64,
}

impl OpProfileCounter {
    fn record(&self, elapsed: Duration) {
        let nanos = elapsed.as_nanos().min(u64::MAX as u128) as u64;
        self.count.fetch_add(1, Ordering::Relaxed);
        self.total_nanos.fetch_add(nanos, Ordering::Relaxed);
    }

    fn snapshot(&self) -> serde_json::Value {
        let count = self.count.load(Ordering::Relaxed);
        let total_nanos = self.total_nanos.load(Ordering::Relaxed);
        let avg_micros = if count == 0 {
            0.0
        } else {
            total_nanos as f64 / count as f64 / 1_000.0
        };
        json!({
            "count": count,
            "total_ms": total_nanos as f64 / 1_000_000.0,
            "avg_us": avg_micros,
        })
    }
}

struct OpProfileGuard {
    counter: Arc<OpProfileCounter>,
    start: Instant,
}

impl OpProfileGuard {
    fn new(counter: Arc<OpProfileCounter>) -> Self {
        Self {
            counter,
            start: Instant::now(),
        }
    }
}

impl Drop for OpProfileGuard {
    fn drop(&mut self) {
        self.counter.record(self.start.elapsed());
    }
}

struct OpProfiler {
    output_path: Option<PathBuf>,
    mkdir: Arc<OpProfileCounter>,
    lookup: Arc<OpProfileCounter>,
    getattr: Arc<OpProfileCounter>,
    open: Arc<OpProfileCounter>,
    create: Arc<OpProfileCounter>,
    write: Arc<OpProfileCounter>,
    flush: Arc<OpProfileCounter>,
    fsync: Arc<OpProfileCounter>,
    release: Arc<OpProfileCounter>,
}

impl OpProfiler {
    fn from_env() -> Self {
        Self {
            output_path: std::env::var_os("AGENTFS_FUSE_PROFILE_OPS_FILE").map(PathBuf::from),
            mkdir: Arc::new(OpProfileCounter::default()),
            lookup: Arc::new(OpProfileCounter::default()),
            getattr: Arc::new(OpProfileCounter::default()),
            open: Arc::new(OpProfileCounter::default()),
            create: Arc::new(OpProfileCounter::default()),
            write: Arc::new(OpProfileCounter::default()),
            flush: Arc::new(OpProfileCounter::default()),
            fsync: Arc::new(OpProfileCounter::default()),
            release: Arc::new(OpProfileCounter::default()),
        }
    }

    fn start(counter: &Arc<OpProfileCounter>, enabled: bool) -> Option<OpProfileGuard> {
        enabled.then(|| OpProfileGuard::new(Arc::clone(counter)))
    }

    fn enabled(&self) -> bool {
        self.output_path.is_some()
    }

    fn mkdir(&self) -> Option<OpProfileGuard> {
        Self::start(&self.mkdir, self.enabled())
    }

    fn lookup(&self) -> Option<OpProfileGuard> {
        Self::start(&self.lookup, self.enabled())
    }

    fn getattr(&self) -> Option<OpProfileGuard> {
        Self::start(&self.getattr, self.enabled())
    }

    fn open(&self) -> Option<OpProfileGuard> {
        Self::start(&self.open, self.enabled())
    }

    fn create(&self) -> Option<OpProfileGuard> {
        Self::start(&self.create, self.enabled())
    }

    fn write(&self) -> Option<OpProfileGuard> {
        Self::start(&self.write, self.enabled())
    }

    fn flush(&self) -> Option<OpProfileGuard> {
        Self::start(&self.flush, self.enabled())
    }

    fn fsync(&self) -> Option<OpProfileGuard> {
        Self::start(&self.fsync, self.enabled())
    }

    fn release(&self) -> Option<OpProfileGuard> {
        Self::start(&self.release, self.enabled())
    }

    fn write_snapshot(&self) {
        let Some(path) = self.output_path.as_ref() else {
            return;
        };

        let value = json!({
            "mkdir": self.mkdir.snapshot(),
            "lookup": self.lookup.snapshot(),
            "getattr": self.getattr.snapshot(),
            "open": self.open.snapshot(),
            "create": self.create.snapshot(),
            "write": self.write.snapshot(),
            "flush": self.flush.snapshot(),
            "fsync": self.fsync.snapshot(),
            "release": self.release.snapshot(),
        });

        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&value) {
            let _ = std::fs::write(path, bytes);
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

struct RemovalOutcome {
    node_id: u64,
    has_other_bindings: bool,
}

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
        FsError::DirectoryNotEmpty => libc::ENOTEMPTY,
        FsError::TooManyOpenFiles => libc::EMFILE,
        FsError::NoSpace => libc::ENOSPC,
        FsError::InvalidName => ENAMETOOLONG,
        FsError::Unsupported => ENOTSUP,
        FsError::BadFileDescriptor => libc::EBADF,
        FsError::ReadOnlyFilesystem => libc::EROFS,
        FsError::TooManySymlinks => libc::ELOOP,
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
    /// TTL for negative lookups (future use)
    #[allow(dead_code)]
    negative_ttl: Duration,
    /// Cache of inode to path mappings for control operations
    inodes: HashMap<u64, Arc<[u8]>>, // inode -> canonical path
    /// Reverse mapping from path to inode
    paths: HashMap<Arc<[u8]>, u64>, // path -> inode
    /// Best-effort inode attribute cache for hot lookup/getattr paths.
    inode_attr_cache: HashMap<u64, fuser::KernelFileAttr>,
    /// Open handles tracked per inode for fh-less operations
    inode_handles: HashMap<u64, HashSet<u64>>,
    /// Map handle IDs to (inode, owning pid)
    handle_index: HashMap<u64, (u64, u32)>,
    /// Per-handle async writeback state when background writes are enabled.
    handle_write_states: HashMap<u64, Arc<WriteHandleState>>,
    /// Synthetic create handles that received at least one write before release.
    ephemeral_handles_with_writes: HashSet<u64>,
    /// Synthetic handles for write-only metadata fast paths that do not allocate core handles.
    next_ephemeral_fh: u64,
    /// If true, force DIRECT_IO on opened files to bypass the kernel page cache
    force_direct_io: bool,
    /// True when the kernel is already enforcing POSIX permissions via the
    /// `default_permissions` mount option, allowing the adapter to skip
    /// duplicate userspace permission checks on inode-based fast paths.
    kernel_default_permissions: bool,
    /// Whether to attempt Linux passthrough fast-path (Linux only)
    #[cfg(target_os = "linux")]
    enable_passthrough: bool,
    /// Whether writable handles may use kernel passthrough on dirty branch-local streams.
    #[cfg(target_os = "linux")]
    enable_passthrough_writable: bool,
    /// Whether create replies may return a passthrough-backed handle.
    #[cfg(target_os = "linux")]
    enable_passthrough_create: bool,
    /// True when kernel accepted the passthrough capability (Linux only)
    #[cfg(target_os = "linux")]
    passthrough_ready: bool,
    /// Active passthrough handles, keyed by FUSE file handle (Linux only)
    #[cfg(target_os = "linux")]
    passthrough_handles: HashMap<u64, PassthroughHandle>,
    #[cfg(target_os = "linux")]
    retained_backings: HashMap<u64, BackingId>,
    #[cfg(target_os = "linux")]
    stale_passthrough_metadata: HashMap<u64, (u64, String)>,
    #[cfg(target_os = "linux")]
    passthrough_metrics: PassthroughMetrics,
    /// Optional operation profiler for targeted benchmark runs.
    op_profiler: OpProfiler,
    /// Whether to emit per-write latency tracing
    trace_writes: bool,
    /// Number of in-flight write requests (only tracked when tracing enabled)
    inflight_writes: Arc<AtomicU64>,
    /// Max observed concurrent write depth
    max_write_depth: Arc<AtomicU64>,
    /// Whether async write dispatch is enabled.
    async_writes_enabled: bool,
    /// Small writes at or below this threshold execute inline even in async mode.
    async_inline_max_write_bytes: usize,
    /// Large writes at or above this threshold execute inline even in async mode.
    async_direct_min_write_bytes: usize,
    /// Worker dispatcher for offloading blocking writes.
    write_dispatcher: WriteDispatcher,
    /// Worker dispatcher for kernel cache invalidations.
    notifier_dispatcher: NotifierDispatcher,
    /// Optional kernel notifier for cache invalidation
    notifier_slot: Arc<Mutex<Option<Notifier>>>,
    /// Outstanding lookup refcounts per inode
    lookup_refcounts: HashMap<u64, u64>,
    /// Inodes that have been unlinked but not yet forgotten by the kernel
    tombstoned_inodes: HashSet<u64>,
    /// Counter for assigning unique synthetic PIDs when the kernel reports pid=0
    pseudo_pid_counter: AtomicU32,
    /// Cached synthetic PID per (uid, gid, groups_hash) tuple for pid=0 requests
    pseudo_pid_map: Mutex<HashMap<(u32, u32, u64), u32>>,
    /// Cached real client PID registrations to avoid reopening `/proc/<pid>/status` on every request.
    client_identity_cache: Mutex<HashMap<u32, CachedClientIdentity>>,
    /// Single-entry hot cache for the common case where one client issues many
    /// consecutive requests with the same pid/uid/gid tuple.
    last_client_pid: AtomicU32,
    last_client_uid: AtomicU32,
    last_client_gid: AtomicU32,
    last_client_effective_pid: AtomicU32,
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
        let kernel_default_permissions = std::env::var("AGENTFS_FUSE_DEFAULT_PERMISSIONS")
            .ok()
            .map(|value| {
                matches!(
                    value.as_str(),
                    "1" | "true" | "TRUE" | "yes" | "YES" | "on" | "ON"
                )
            })
            .unwrap_or(
                config.security.root_bypass_permissions
                    || !config.security.enforce_posix_permissions,
            );
        let core = Arc::new(FsCore::new(config.clone())?);
        let host_pid = std::process::id();
        let internal_pid = core.register_process_identity(host_pid, 0, 0, &[0]);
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
        let handle_capacity = (config.limits.max_open_handles as usize).max(1);
        let path_cache_capacity = handle_capacity
            .saturating_mul(PATH_CACHE_CAPACITY_MULTIPLIER)
            .clamp(MIN_PATH_CACHE_CAPACITY, MAX_PATH_CACHE_CAPACITY);

        let mut inodes = HashMap::with_capacity(path_cache_capacity);
        let mut paths = HashMap::with_capacity(path_cache_capacity);

        // Pre-populate special inodes
        let root_path = Arc::<[u8]>::from(b"/".to_vec());
        inodes.insert(FUSE_ROOT_ID, Arc::clone(&root_path));
        paths.insert(root_path, FUSE_ROOT_ID);
        let agentfs_dir_path = Arc::<[u8]>::from(b"/.agentfs".to_vec());
        inodes.insert(AGENTFS_DIR_INO, Arc::clone(&agentfs_dir_path));
        paths.insert(agentfs_dir_path, AGENTFS_DIR_INO);
        let control_path = Arc::<[u8]>::from(b"/.agentfs/control".to_vec());
        inodes.insert(CONTROL_FILE_INO, Arc::clone(&control_path));
        paths.insert(control_path, CONTROL_FILE_INO);

        let attr_ttl = Duration::from_millis(config.cache.attr_ttl_ms as u64);
        let entry_ttl = Duration::from_millis(config.cache.entry_ttl_ms as u64);
        let negative_ttl = Duration::from_millis(config.cache.negative_ttl_ms as u64);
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
        #[cfg(target_os = "linux")]
        let enable_passthrough_writable = std::env::var("AGENTFS_FUSE_PASSTHROUGH_WRITABLE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        #[cfg(target_os = "linux")]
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
        let op_profiler = OpProfiler::from_env();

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
            negative_ttl,
            inodes,
            paths,
            inode_attr_cache: HashMap::with_capacity(path_cache_capacity),
            inode_handles: HashMap::with_capacity(handle_capacity),
            handle_index: HashMap::with_capacity(handle_capacity),
            handle_write_states: HashMap::with_capacity(handle_capacity),
            ephemeral_handles_with_writes: HashSet::with_capacity(handle_capacity),
            next_ephemeral_fh: EPHEMERAL_HANDLE_BASE,
            force_direct_io,
            kernel_default_permissions,
            #[cfg(target_os = "linux")]
            enable_passthrough,
            #[cfg(target_os = "linux")]
            enable_passthrough_writable,
            #[cfg(target_os = "linux")]
            enable_passthrough_create,
            #[cfg(target_os = "linux")]
            passthrough_ready: false,
            #[cfg(target_os = "linux")]
            passthrough_handles: HashMap::with_capacity(handle_capacity),
            #[cfg(target_os = "linux")]
            retained_backings: HashMap::with_capacity(path_cache_capacity),
            #[cfg(target_os = "linux")]
            stale_passthrough_metadata: HashMap::with_capacity(path_cache_capacity),
            #[cfg(target_os = "linux")]
            passthrough_metrics: PassthroughMetrics::default(),
            op_profiler,
            trace_writes,
            inflight_writes,
            max_write_depth,
            async_writes_enabled,
            async_inline_max_write_bytes,
            async_direct_min_write_bytes,
            write_dispatcher,
            notifier_dispatcher,
            notifier_slot,
            lookup_refcounts: HashMap::with_capacity(path_cache_capacity),
            tombstoned_inodes: HashSet::with_capacity(handle_capacity),
            pseudo_pid_counter: AtomicU32::new(0),
            pseudo_pid_map: Mutex::new(HashMap::with_capacity(CLIENT_IDENTITY_CACHE_CAPACITY)),
            client_identity_cache: Mutex::new(HashMap::with_capacity(
                CLIENT_IDENTITY_CACHE_CAPACITY,
            )),
            last_client_pid: AtomicU32::new(0),
            last_client_uid: AtomicU32::new(0),
            last_client_gid: AtomicU32::new(0),
            last_client_effective_pid: AtomicU32::new(0),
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
        if ino == ROOT_INO {
            return Some(b"/");
        }
        self.inodes.get(&ino).map(|p| p.as_ref())
    }

    fn cache_inode_path(&mut self, ino: u64, path: Vec<u8>) {
        let shared = Arc::<[u8]>::from(path);
        self.paths.insert(Arc::clone(&shared), ino);
        self.inodes.insert(ino, shared);
        self.clear_tombstone(ino);
    }

    fn cache_inode_attr(&mut self, ino: u64, attr: &Attributes) -> fuser::KernelFileAttr {
        let kernel_attr = self.attr_to_kernel_fuse(attr, ino);
        self.inode_attr_cache.insert(ino, kernel_attr);
        kernel_attr
    }

    fn cached_inode_attr(&self, ino: u64) -> Option<fuser::KernelFileAttr> {
        self.inode_attr_cache.get(&ino).copied()
    }

    fn refresh_cached_inode_attr_after_write(&mut self, ino: u64, offset: u64, written: usize) {
        let Some(attr) = self.inode_attr_cache.get_mut(&ino) else {
            return;
        };
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return;
        };

        let new_size = offset.saturating_add(written as u64).max(attr.size);
        attr.size = new_size;
        attr.blocks = new_size.div_ceil(512);
        attr.mtime_sec = now.as_secs() as i64;
        attr.mtime_nsec = now.subsec_nanos();
        attr.ctime_sec = attr.mtime_sec;
        attr.ctime_nsec = attr.mtime_nsec;
    }

    fn invalidate_inode_attr(&mut self, ino: u64) {
        self.inode_attr_cache.remove(&ino);
    }

    /// Resolve a FUSE path to its branch context, if any.
    ///
    /// Returns `Some((branch_id, branch_path))` when the path is inside a branch
    /// directory (e.g., `/branches/<16-hex>/path/to/file`), or `None` for paths
    /// outside the branch namespace (root, `.agentfs`, or non-branch paths).
    ///
    /// This is used by write operations (mkdir, create, unlink, etc.) to route
    /// operations to the correct `*_in_branch` VFS method.
    fn resolve_branch_context(path: &Path) -> Option<(BranchId, PathBuf)> {
        match resolve_fuse_path(path) {
            ResolvedPath::BranchRoot(branch_id) => Some((branch_id, PathBuf::from("/"))),
            ResolvedPath::BranchPath(branch_id, branch_path) => Some((branch_id, branch_path)),
            _ => None,
        }
    }

    /// Branch-aware getattr: routes to `getattr_in_branch` for paths inside
    /// `/branches/<id>/...`, falls back to regular `getattr` otherwise.
    fn branch_getattr(&self, pid: &PID, path: &Path) -> FsResult<Attributes> {
        if let Some((branch_id, ref branch_path)) = Self::resolve_branch_context(path) {
            self.core.getattr_in_branch(branch_id, pid, branch_path)
        } else {
            self.core.getattr(pid, path)
        }
    }

    /// Branch-aware check_path_access: routes to `check_path_access_in_branch`
    /// for paths inside `/branches/<id>/...`.
    fn branch_check_path_access(
        &self,
        pid: &PID,
        path: &Path,
        read: bool,
        write: bool,
        execute: bool,
    ) -> FsResult<()> {
        if let Some((branch_id, ref branch_path)) = Self::resolve_branch_context(path) {
            self.core
                .check_path_access_in_branch(branch_id, pid, branch_path, read, write, execute)
        } else {
            self.core.check_path_access(pid, path, read, write, execute)
        }
    }

    /// Branch-aware readlink: routes to `readlink_in_branch` for paths inside
    /// `/branches/<id>/...`.
    fn branch_readlink(&self, pid: &PID, path: &Path) -> FsResult<String> {
        if let Some((branch_id, ref branch_path)) = Self::resolve_branch_context(path) {
            self.core.readlink_in_branch(branch_id, pid, branch_path)
        } else {
            self.core.readlink(pid, path)
        }
    }

    /// Branch-aware rename: routes to `rename_in_branch` when both old and new
    /// paths are within the same branch, falls back to regular `rename` otherwise.
    fn branch_rename(&self, pid: &PID, old_path: &Path, new_path: &Path) -> FsResult<()> {
        let old_ctx = Self::resolve_branch_context(old_path);
        let new_ctx = Self::resolve_branch_context(new_path);
        match (old_ctx, new_ctx) {
            (Some((old_bid, ref old_bp)), Some((new_bid, ref new_bp))) if old_bid == new_bid => {
                self.core.rename_in_branch(old_bid, pid, old_bp, new_bp)
            }
            _ => self.core.rename(pid, old_path, new_path),
        }
    }

    /// Branch-aware symlink: routes to `symlink_in_branch` for link paths inside
    /// `/branches/<id>/...`.
    fn branch_symlink(&self, pid: &PID, target: &str, linkpath: &Path) -> FsResult<()> {
        if let Some((branch_id, ref branch_path)) = Self::resolve_branch_context(linkpath) {
            self.core.symlink_in_branch(branch_id, pid, Path::new(target), branch_path)
        } else {
            self.core.symlink(pid, target, linkpath)
        }
    }

    /// Branch-aware link: routes to `link_in_branch` for paths inside
    /// `/branches/<id>/...`.
    fn branch_link(&self, pid: &PID, old_path: &Path, new_path: &Path) -> FsResult<()> {
        if let Some((branch_id, ref branch_path)) = Self::resolve_branch_context(new_path) {
            let old_branch_path = Self::resolve_branch_context(old_path)
                .map(|(_, p)| p)
                .unwrap_or_else(|| old_path.to_path_buf());
            self.core.link_in_branch(branch_id, pid, &old_branch_path, branch_path)
        } else {
            self.core.link(pid, old_path, new_path)
        }
    }

    /// Branch-aware open: routes to `open_in_branch` for paths inside
    /// `/branches/<id>/...`.
    fn branch_open(&self, pid: &PID, path: &Path, options: &OpenOptions) -> FsResult<HandleId> {
        if let Some((branch_id, ref branch_path)) = Self::resolve_branch_context(path) {
            self.core.open_in_branch(branch_id, pid, branch_path, options)
        } else {
            self.core.open(pid, path, options)
        }
    }

    fn inode_is_tombstoned(&self, ino: u64) -> bool {
        self.tombstoned_inodes.contains(&ino)
    }

    fn clear_tombstone(&mut self, ino: u64) {
        self.tombstoned_inodes.remove(&ino);
    }

    fn bump_lookup(&mut self, ino: u64, delta: u64) {
        if delta == 0 || !self.should_track_lookups_for(ino) {
            return;
        }
        let counter = self.lookup_refcounts.entry(ino).or_insert(0);
        *counter = counter.saturating_add(delta);
    }

    /// Returns true if the lookup refcount reaches zero and the inode can be freed.
    fn drop_lookup(&mut self, ino: u64, released: u64) -> bool {
        if released == 0 || !self.should_track_lookups_for(ino) {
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

    fn should_track_lookups_for(&self, ino: u64) -> bool {
        if !self.config.overlay.enabled && !self.config.track_events {
            return false;
        }
        // Don't track lookups for reserved/virtual inodes
        ino != ROOT_INO && ino != BRANCHES_INO && ino != AGENTFS_DIR_INO && ino != CONTROL_FILE_INO
    }

    fn resolve_parent_and_name(
        &self,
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
            self.paths.get(parent_bytes.as_slice()).copied()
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

    /// Gets the AgentFS PID for the client process making the request.
    /// This registers the process with its correct UID/GID if not seen before.
    fn get_client_pid(&self, req: &Request) -> PID {
        let client_pid = req.pid();
        let client_uid = req.uid();
        let client_gid = req.gid();
        let metadata_debug_enabled =
            tracing::enabled!(target: "agentfs::metadata", tracing::Level::DEBUG);
        if client_pid != 0 {
            if let Some(cached_pid) =
                self.cached_client_identity(client_pid, client_uid, client_gid)
            {
                if metadata_debug_enabled {
                    debug!(
                        target: "agentfs::metadata",
                        fuse_pid = client_pid,
                        client_uid,
                        client_gid,
                        effective_pid = cached_pid.as_u32(),
                        synthetic = false,
                        "reusing cached client process identity"
                    );
                }
                return cached_pid;
            }
        }

        let (effective_pid, groups, used_pseudo, groups_hash, cacheable_identity) = if client_pid
            == 0
        {
            let groups = vec![client_gid];
            let hash = Self::groups_hash(&groups);
            let pseudo = self.synthetic_pid_for_identity(client_uid, client_gid, hash);
            (pseudo, groups, true, hash, false)
        } else {
            let (groups, resolved_from_proc) = Self::load_process_groups(client_pid, client_gid);
            let hash = Self::groups_hash(&groups);
            (client_pid, groups, false, hash, resolved_from_proc)
        };
        if metadata_debug_enabled {
            debug!(
                target: "agentfs::metadata",
                fuse_pid = client_pid,
                client_uid,
                client_gid,
                effective_pid,
                synthetic = used_pseudo,
                groups = ?groups,
                groups_hash = format_args!("{:016x}", groups_hash),
                "registering client process"
            );
        }

        let registered = self.core.register_process_identity(
            effective_pid,
            client_uid,
            client_gid,
            groups.as_slice(),
        );
        if cacheable_identity {
            self.cache_client_identity(client_pid, client_uid, client_gid, registered);
        }
        registered
    }

    fn cached_client_identity(&self, pid: u32, uid: u32, gid: u32) -> Option<PID> {
        if pid != 0
            && self.last_client_pid.load(Ordering::Acquire) == pid
            && self.last_client_uid.load(Ordering::Acquire) == uid
            && self.last_client_gid.load(Ordering::Acquire) == gid
        {
            let effective_pid = self.last_client_effective_pid.load(Ordering::Acquire);
            if effective_pid != 0 {
                return Some(PID::new(effective_pid));
            }
        }

        let cache = self.client_identity_cache.lock().unwrap();
        cache
            .get(&pid)
            .filter(|entry| entry.uid == uid && entry.gid == gid)
            .map(|entry| entry.pid)
    }

    fn cache_client_identity(&self, pid: u32, uid: u32, gid: u32, registered: PID) {
        let mut cache = self.client_identity_cache.lock().unwrap();
        cache.insert(
            pid,
            CachedClientIdentity {
                pid: registered,
                uid,
                gid,
            },
        );
        drop(cache);

        // Publish pid last so matching pid reads only observe a fully-written tuple.
        self.last_client_pid.store(0, Ordering::Release);
        self.last_client_uid.store(uid, Ordering::Release);
        self.last_client_gid.store(gid, Ordering::Release);
        self.last_client_effective_pid.store(registered.as_u32(), Ordering::Release);
        self.last_client_pid.store(pid, Ordering::Release);
    }

    fn synthetic_pid_for_identity(&self, uid: u32, gid: u32, groups_hash: u64) -> u32 {
        let mut map = self.pseudo_pid_map.lock().unwrap();
        if let Some(pid) = map.get(&(uid, gid, groups_hash)) {
            return *pid;
        }
        if let Some(((existing_uid, existing_gid, seen_hash), seen_pid)) = map
            .iter()
            .find(|((seen_uid, seen_gid, _), _)| *seen_uid == uid && *seen_gid == gid)
            .map(|(key, pid)| (*key, *pid))
        {
            if tracing::enabled!(target: "agentfs::permissions", tracing::Level::DEBUG) {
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
        }
        let next = self.pseudo_pid_counter.fetch_add(1, Ordering::Relaxed) + 1;
        let pid = PSEUDO_PID_BASE.saturating_add(next);
        map.insert((uid, gid, groups_hash), pid);
        pid
    }

    fn groups_hash(groups: &[u32]) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut hasher = DefaultHasher::new();
        groups.hash(&mut hasher);
        hasher.finish()
    }

    fn load_process_groups(pid: u32, primary_gid: u32) -> (Vec<u32>, bool) {
        let status_path = format!("/proc/{pid}/status");
        let (mut groups, resolved_from_proc) = match std::fs::read_to_string(&status_path) {
            Ok(contents) => contents
                .lines()
                .find_map(|line| {
                    line.strip_prefix("Groups:").map(|rest| {
                        rest.split_whitespace()
                            .filter_map(|g| g.parse::<u32>().ok())
                            .collect::<Vec<_>>()
                    })
                })
                .map(|groups| (groups, true))
                .unwrap_or_else(|| (Vec::new(), false)),
            Err(err) => {
                warn!(
                    target: "agentfs::fuse",
                    pid,
                    %status_path,
                    %err,
                    "failed to read supplementary groups; falling back to primary gid"
                );
                (Vec::new(), false)
            }
        };
        if tracing::enabled!(target: "agentfs::metadata", tracing::Level::DEBUG) {
            debug!(
                target: "agentfs::metadata",
                pid,
                primary_gid = primary_gid,
                groups = ?groups,
                resolved_from_proc,
                "resolved process groups"
            );
        }

        if groups.is_empty() || !groups.contains(&primary_gid) {
            groups.push(primary_gid);
        }

        (groups, resolved_from_proc)
    }

    fn fuse_ino_from_node(&self, node_id: u64) -> u64 {
        node_id + FIRST_DYNAMIC_INO
    }

    fn node_id_from_inode(&self, ino: u64) -> Option<u64> {
        if ino >= FIRST_DYNAMIC_INO {
            Some(ino - FIRST_DYNAMIC_INO)
        } else {
            None
        }
    }

    fn resolve_parent_node_id(
        &self,
        pid: &PID,
        parent_ino: u64,
        parent_path: &[u8],
    ) -> Option<u64> {
        self.node_id_from_inode(parent_ino).or_else(|| {
            self.core
                .resolve_path_public(pid, self.path_from_bytes(parent_path))
                .ok()
                .map(|(node_id, _)| node_id)
        })
    }

    fn child_path_bytes(parent_path: &[u8], name_bytes: &[u8]) -> Vec<u8> {
        let needs_slash = !parent_path.ends_with(b"/");
        let mut full_path =
            Vec::with_capacity(parent_path.len() + usize::from(needs_slash) + name_bytes.len());
        full_path.extend_from_slice(parent_path);
        if needs_slash {
            full_path.push(b'/');
        }
        full_path.extend_from_slice(name_bytes);
        full_path
    }

    fn should_cache_path_for_attr(&self, attr: &Attributes) -> bool {
        self.config.overlay.enabled
            || self.config.track_events
            || attr.is_dir
            || attr.is_symlink
            || attr.special_kind.is_some()
    }

    fn should_cache_created_regular_file_path(&self) -> bool {
        self.config.overlay.enabled || self.config.track_events
    }

    fn open_regular_file_by_inode_without_path(
        &self,
        client_pid: &PID,
        ino: u64,
        options: &OpenOptions,
    ) -> FsResult<HandleId> {
        if self.config.overlay.enabled
            || self.config.track_events
            || !self.kernel_default_permissions
        {
            return Err(FsError::NotFound);
        }

        let Some(node_id) = self.node_id_from_inode(ino) else {
            return Err(FsError::NotFound);
        };

        let attr = self.core.getattr_by_id(node_id)?;
        if attr.is_dir || attr.is_symlink || attr.special_kind.is_some() {
            return Err(FsError::InvalidArgument);
        }

        self.core.open_by_id(client_pid, node_id, options)
    }

    fn ensure_inode_for_path(
        &mut self,
        pid: &PID,
        canonical_path: &[u8],
        logical_path: &Path,
    ) -> FsResult<u64> {
        if let Some(&inode) = self.paths.get(canonical_path) {
            return Ok(inode);
        }
        match self.core.resolve_path_public(pid, logical_path) {
            Ok((node_id, _)) => Ok(self.record_path_for_node(canonical_path.to_vec(), node_id)),
            Err(err) => Err(err),
        }
    }

    /// Associate a path with a node, preserving canonical mapping.
    fn record_path_for_node(&mut self, path: Vec<u8>, node_id: u64) -> u64 {
        let inode = self.fuse_ino_from_node(node_id);
        self.cache_inode_path(inode, path);
        inode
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
        // Only update paths map, do NOT update inodes map
        self.paths.insert(Arc::<[u8]>::from(path), inode);
        self.clear_tombstone(inode);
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

    #[inline]
    fn alloc_untracked_ephemeral_handle(&mut self) -> u64 {
        let fh = self.next_ephemeral_fh;
        self.next_ephemeral_fh = self.next_ephemeral_fh.saturating_add(1);
        fh
    }

    #[inline]
    fn is_untracked_ephemeral_handle(&self, fh: u64) -> bool {
        #[cfg(target_os = "linux")]
        let has_passthrough_state = self.passthrough_handles.contains_key(&fh);
        #[cfg(not(target_os = "linux"))]
        let has_passthrough_state = false;

        fh >= EPHEMERAL_HANDLE_BASE
            && !self.handle_index.contains_key(&fh)
            && !has_passthrough_state
    }

    /// Remove a single path mapping and update canonical bookkeeping.
    fn remove_path_mapping(&mut self, path: &[u8]) -> Option<RemovalOutcome> {
        let inode = self.paths.remove(path)?;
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
            if let Some((replacement, _)) = self.paths.iter().find(|(_, &ino)| ino == inode) {
                has_other_bindings = true;
                self.inodes.insert(inode, replacement.clone());
            } else {
                self.inodes.remove(&inode);
            }
        } else if self.inodes.contains_key(&inode) {
            has_other_bindings = true;
        }

        Some(RemovalOutcome {
            node_id,
            has_other_bindings,
        })
    }

    fn purge_by_canonical_path(
        &mut self,
        canonical_path: &[u8],
        parent_hint: Option<u64>,
        name_hint: Option<&[u8]>,
    ) -> Option<RemovalOutcome> {
        let removal = self.remove_path_mapping(canonical_path)?;

        if !removal.has_other_bindings {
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
            self.resolve_parent_and_name(canonical_path, parent_hint, name_hint)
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

    fn track_handle(&mut self, ino: u64, fh: u64, pid: &PID) {
        self.inode_handles.entry(ino).or_default().insert(fh);
        self.handle_index.insert(fh, (ino, pid.as_u32()));
    }

    fn untrack_handle(&mut self, ino: u64, fh: u64) {
        if let Some(handles) = self.inode_handles.get_mut(&ino) {
            handles.remove(&fh);
            if handles.is_empty() {
                self.inode_handles.remove(&ino);
            }
        }
        self.handle_index.remove(&fh);
        self.handle_write_states.remove(&fh);
    }

    fn handle_for_inode(&self, ino: u64) -> Option<(u64, PID)> {
        self.inode_handles
            .get(&ino)
            .and_then(|handles| handles.iter().next())
            .and_then(|fh| self.handle_index.get(fh).map(|(_, pid)| (*fh, PID::new(*pid))))
    }

    #[inline]
    fn pid_for_handle_or_request(&self, fh: u64, req: &Request) -> PID {
        self.handle_index
            .get(&fh)
            .map(|(_, pid)| PID::new(*pid))
            .unwrap_or_else(|| self.get_client_pid(req))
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
        if !self.config.overlay.enabled
            && !self.config.track_events
            && self.handle_index.get(&fh).is_none_or(|(tracked_ino, _)| *tracked_ino == ino)
        {
            if let Some(node_id) = self.node_id_from_inode(ino) {
                return if self.kernel_default_permissions {
                    self.core.write_default_stream_by_node_id_prevalidated(node_id, offset, data)
                } else {
                    self.core.write_default_stream_by_node_id(pid, node_id, offset, data)
                };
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

    #[cfg(target_os = "linux")]
    fn take_retained_backing(&mut self, ino: u64) -> Option<BackingId> {
        self.retained_backings.remove(&ino)
    }

    #[cfg(target_os = "linux")]
    fn retain_backing(&mut self, ino: u64, backing: BackingId) {
        self.retained_backings.insert(ino, backing);
    }

    #[cfg(target_os = "linux")]
    fn refresh_stale_passthrough_metadata(&mut self, ino: u64) -> FsResult<bool> {
        let Some((node_id, stream_name)) = self.stale_passthrough_metadata.get(&ino).cloned()
        else {
            return Ok(false);
        };
        self.core
            .refresh_backing_len_for_node_stream_from_storage(node_id, &stream_name)?;
        self.stale_passthrough_metadata.remove(&ino);
        Ok(true)
    }

    #[cfg(target_os = "linux")]
    fn maybe_mark_passthrough_metadata_stale(
        &mut self,
        ino: u64,
        writable: bool,
        node_id: u64,
        stream_name: &str,
    ) {
        if !writable {
            return;
        }
        self.stale_passthrough_metadata.insert(ino, (node_id, stream_name.to_string()));
    }

    #[cfg(target_os = "linux")]
    fn maybe_prepare_empty_passthrough_backing(&self, ino: u64) {
        if !self.passthrough_active() {
            return;
        }

        let Some(node_id) = self.node_id_from_inode(ino) else {
            return;
        };

        let attr = match self.core.getattr_by_id(node_id) {
            Ok(attr) => attr,
            Err(_) => return,
        };
        if attr.len != 0 || attr.is_dir || attr.is_symlink || attr.special_kind.is_some() {
            return;
        }

        if let Err(err) = self
            .core
            .open_passthrough_backing_file_for_node_stream(node_id, "", false, false)
        {
            debug!(
                target: "agentfs::fuse",
                ino,
                node_id,
                ?err,
                "failed to pre-materialize empty passthrough backing"
            );
        }
    }

    fn forget_inode(&mut self, inode: u64) {
        if inode == FUSE_ROOT_ID || inode == AGENTFS_DIR_INO || inode == CONTROL_FILE_INO {
            return;
        }

        self.lookup_refcounts.remove(&inode);
        self.tombstoned_inodes.remove(&inode);

        if let Some(handles) = self.inode_handles.remove(&inode) {
            for fh in handles {
                self.handle_index.remove(&fh);
            }
        }

        #[cfg(target_os = "linux")]
        self.retained_backings.remove(&inode);
        #[cfg(target_os = "linux")]
        self.stale_passthrough_metadata.remove(&inode);
        self.inode_attr_cache.remove(&inode);

        self.inodes.remove(&inode);
        self.paths.retain(|_, &mut ino| ino != inode);
    }

    /// Convert a path slice to a Path
    fn path_from_bytes<'a>(&self, path: &'a [u8]) -> &'a Path {
        Path::new(OsStr::from_bytes(path))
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
    fn attr_to_fuse(&self, attr: &Attributes, ino: u64) -> FileAttr {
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

    fn attr_to_kernel_fuse(&self, attr: &Attributes, ino: u64) -> fuser::KernelFileAttr {
        let rdev = attr
            .special_kind
            .as_ref()
            .map(|kind| kind.rdev().try_into().unwrap_or(u32::MAX))
            .unwrap_or(0);

        let mut file_attr = fuser::KernelFileAttr {
            ino,
            size: attr.len,
            blocks: attr.len.div_ceil(512),
            atime_sec: attr.times.atime,
            atime_nsec: attr.times.atime_nsec,
            mtime_sec: attr.times.mtime,
            mtime_nsec: attr.times.mtime_nsec,
            ctime_sec: attr.times.ctime,
            ctime_nsec: attr.times.ctime_nsec,
            #[cfg(target_os = "macos")]
            crtime_sec: attr.times.birthtime.max(0) as u64,
            #[cfg(target_os = "macos")]
            crtime_nsec: attr.times.birthtime_nsec,
            mode: attr.mode(),
            nlink: attr.nlink.max(1),
            uid: attr.uid,
            gid: attr.gid,
            rdev,
            blksize: 512,
            #[cfg(target_os = "macos")]
            flags: 0,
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

    fn stat_to_kernel_fuse(&self, stat: &StatData, ino: u64) -> fuser::KernelFileAttr {
        let mut file_attr = fuser::KernelFileAttr {
            ino,
            size: stat.st_size,
            blocks: stat.st_blocks,
            atime_sec: stat.st_atime as i64,
            atime_nsec: stat.st_atime_nsec,
            mtime_sec: stat.st_mtime as i64,
            mtime_nsec: stat.st_mtime_nsec,
            ctime_sec: stat.st_ctime as i64,
            ctime_nsec: stat.st_ctime_nsec,
            #[cfg(target_os = "macos")]
            crtime_sec: 0,
            #[cfg(target_os = "macos")]
            crtime_nsec: 0,
            mode: stat.st_mode,
            nlink: stat.st_nlink.max(1),
            uid: stat.st_uid,
            gid: stat.st_gid,
            rdev: stat.st_rdev.try_into().unwrap_or(u32::MAX),
            blksize: stat.st_blksize,
            #[cfg(target_os = "macos")]
            flags: 0,
        };

        if ino == FUSE_ROOT_ID {
            file_attr.uid = self.config.security.default_uid;
            file_attr.gid = self.config.security.default_gid;
        }

        file_attr
    }

    fn open_flags(&self) -> u32 {
        if self.force_direct_io {
            FOPEN_DIRECT_IO
        } else {
            0
        }
    }

    fn create_open_flags_for_ephemeral_handle(&self, options: &OpenOptions) -> u32 {
        let mut flags = self.open_flags();
        if options.write && !options.read && !self.config.cache.writeback_cache {
            flags |= FOPEN_NOFLUSH_FLAG;
        }
        flags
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
        let refresh_result = if let Some(backing_handle) = state.backing_handle.as_ref() {
            match backing_handle.metadata_len() {
                Ok(len) => self.core.refresh_backing_len_for_node_stream(
                    state.node_id,
                    &state.stream_name,
                    len,
                ),
                Err(err) => Err(err),
            }
        } else {
            self.core.refresh_backing_len(HandleId(fh))
        };
        if let Err(err) = refresh_result {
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
    fn passthrough_open_eligible(
        &self,
        ino: u64,
        user_path: &Path,
        handle_id: HandleId,
        options: &OpenOptions,
    ) -> bool {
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
            return false;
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
                        false
                    } else {
                        true
                    }
                } else if is_clean {
                    true
                } else {
                    debug!(
                        target: "agentfs::fuse",
                        ino,
                        fh = handle_id.0,
                        path = %user_path.display(),
                        reason = "dirty",
                        "passthrough skipped (dirty branch-local stream)"
                    );
                    false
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
                false
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn try_passthrough_open(
        &mut self,
        ino: u64,
        user_path: &Path,
        handle_id: HandleId,
        options: &OpenOptions,
        reply: ReplyOpen,
    ) -> Result<(), ReplyOpen> {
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

        if !self.passthrough_open_eligible(ino, user_path, handle_id, options) {
            return Err(reply);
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

        let backing_id = if let Some(backing_id) = self.take_retained_backing(ino) {
            backing_id
        } else {
            match file.with_file(|backing_file| reply.open_backing(backing_file)) {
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
            }
        };

        let fh = handle_id.0;
        let writable = options.write || options.append || options.truncate;
        let node_id = match self.core.describe_handle_node(handle_id) {
            Ok(node_id) => node_id,
            Err(err) => {
                debug!(
                    target: "agentfs::fuse",
                    ino,
                    fh,
                    path = %user_path.display(),
                    ?err,
                    reason = "describe_handle_failed",
                    "passthrough skipped (failed to resolve node id)"
                );
                return Err(reply);
            }
        };
        self.passthrough_handles.insert(
            fh,
            PassthroughHandle {
                backing: backing_id,
                writable,
                node_id,
                stream_name: options.stream.clone().unwrap_or_default(),
                backing_handle: writable.then_some(file),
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
            reply.opened_passthrough(fh, self.open_flags(), &state.backing);
            Ok(())
        } else {
            Err(reply)
        }
    }

    /// macOS stub for try_passthrough_open - passthrough not supported on macOS
    #[cfg(not(target_os = "linux"))]
    fn try_passthrough_open(
        &mut self,
        _ino: u64,
        _user_path: &Path,
        _handle_id: HandleId,
        _options: &OpenOptions,
        reply: ReplyOpen,
    ) -> Result<(), ReplyOpen> {
        Err(reply) // Passthrough not supported on macOS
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
        } = req;

        self.passthrough_metrics.record_attempt();
        if !self.passthrough_active() {
            self.passthrough_metrics.record_not_ready();
            return Err(reply);
        }

        if !self.enable_passthrough_create
            || !self.passthrough_open_eligible(ino, user_path, handle_id, options)
        {
            return Err(reply);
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

        let backing_id = if let Some(backing_id) = self.take_retained_backing(ino) {
            backing_id
        } else {
            match file.with_file(|backing_file| reply.open_backing(backing_file)) {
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
            }
        };

        let fh = handle_id.0;
        let write_intent = options.write || options.append || options.truncate;
        let node_id = match self.core.describe_handle_node(handle_id) {
            Ok(node_id) => node_id,
            Err(err) => {
                debug!(
                    target: "agentfs::fuse",
                    ino,
                    fh,
                    path = %user_path.display(),
                    ?err,
                    reason = "describe_handle_failed",
                    "passthrough create skipped (failed to resolve node id)"
                );
                return Err(reply);
            }
        };
        self.passthrough_handles.insert(
            fh,
            PassthroughHandle {
                backing: backing_id,
                writable: write_intent,
                node_id,
                stream_name: options.stream.clone().unwrap_or_default(),
                backing_handle: write_intent.then_some(file),
            },
        );

        if let Some(state) = self.passthrough_handles.get(&fh) {
            self.passthrough_metrics.record_success();
            reply.created_passthrough(ttl, attr, generation, fh, self.open_flags(), &state.backing);
            Ok(())
        } else {
            Err(reply)
        }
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

    #[cfg(target_os = "linux")]
    fn try_passthrough_no_handle_create(
        &mut self,
        request: NoHandleCreatePassthroughRequest<'_>,
        reply: ReplyCreate,
    ) -> Result<(), ReplyCreate> {
        let NoHandleCreatePassthroughRequest {
            ino,
            fh,
            node_id,
            options,
            ttl,
            attr,
            generation,
            backing_handle,
        } = request;
        self.passthrough_metrics.record_attempt();
        if !self.passthrough_active() {
            self.passthrough_metrics.record_not_ready();
            return Err(reply);
        }
        if !self.enable_passthrough_create {
            return Err(reply);
        }
        let requires_data_path = options.read || options.write || options.append;
        if !requires_data_path {
            return Err(reply);
        }

        let backing_id = match backing_handle
            .with_file(|backing_file| reply.open_backing(backing_file))
        {
            Ok(id) => id,
            Err(err) => {
                debug!(
                    target: "agentfs::fuse",
                    ino,
                    fh,
                    %err,
                    reason = "ioctl_failed",
                    "open_backing ioctl failed for no-handle passthrough create"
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

        let write_intent = options.write || options.append || options.truncate;
        self.passthrough_handles.insert(
            fh,
            PassthroughHandle {
                backing: backing_id,
                writable: write_intent,
                node_id,
                stream_name: options.stream.clone().unwrap_or_default(),
                backing_handle: write_intent.then_some(backing_handle),
            },
        );

        if let Some(state) = self.passthrough_handles.get(&fh) {
            self.passthrough_metrics.record_success();
            reply.created_passthrough(ttl, attr, generation, fh, self.open_flags(), &state.backing);
            Ok(())
        } else {
            Err(reply)
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn try_passthrough_no_handle_create(
        &mut self,
        _request: NoHandleCreatePassthroughRequest<'_>,
        reply: ReplyCreate,
    ) -> Result<(), ReplyCreate> {
        Err(reply)
    }

    fn reply_no_handle_create(&mut self, reply: ReplyCreate, request: NoHandleCreateReplyRequest<'_>) {
        let NoHandleCreateReplyRequest {
            entry_ttl,
            attr,
            node_id,
            options,
            canonical_path,
            #[cfg(target_os = "linux")]
            backing_handle,
        } = request;
        let ino = canonical_path
            .map(|path| self.record_path_for_node(path, node_id))
            .unwrap_or_else(|| self.fuse_ino_from_node(node_id));
        let kernel_attr = self.cache_inode_attr(ino, &attr);
        let fuse_attr = self.attr_to_fuse(&attr, ino);
        let fh = self.alloc_untracked_ephemeral_handle();
        self.bump_lookup(ino, 1);

        #[cfg(target_os = "linux")]
        if let Some(backing_handle) = backing_handle {
            match self.try_passthrough_no_handle_create(
                NoHandleCreatePassthroughRequest {
                    ino,
                    fh,
                    node_id,
                    options,
                    ttl: entry_ttl,
                    attr: &fuse_attr,
                    generation: 0,
                    backing_handle,
                },
                reply,
            ) {
                Ok(()) => return,
                Err(reply) => {
                    reply.created_kernel(
                        entry_ttl,
                        &kernel_attr,
                        0,
                        fh,
                        self.create_open_flags_for_ephemeral_handle(options),
                    );
                    return;
                }
            }
        }

        reply.created_kernel(
            entry_ttl,
            &kernel_attr,
            0,
            fh,
            self.create_open_flags_for_ephemeral_handle(options),
        );
    }

    /// Convert FUSE flags to OpenOptions
    fn fuse_flags_to_options(&self, flags: i32) -> OpenOptions {
        use libc::{O_APPEND, O_CREAT, O_RDWR, O_TRUNC, O_WRONLY};

        let mut options = OpenOptions::default();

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

    /// Handle control plane operations via ioctl
    fn handle_control_ioctl(&self, data: &[u8]) -> Result<Vec<u8>, c_int> {
        use agentfs_proto::*;

        let request_bytes = Self::extract_framed_payload(data).inspect_err(|&code| {
            error!("Malformed control request payload (errno={})", code);
        })?;

        let request: Request = <Request as Decode>::from_ssz_bytes(request_bytes).map_err(|e| {
            error!("Failed to decode SSZ control request: {:?}", e);
            EINVAL
        })?;

        // Validate request structure
        if let Err(e) = validate_request(&request) {
            error!("Request validation failed: {}", e);
            let response = Response::error(format!("{}", e), Some(EINVAL as u32));
            return Ok(Self::frame_response_bytes(
                <Response as Encode>::as_ssz_bytes(&response),
            ));
        }

        match request {
            Request::SnapshotCreate((_, req)) => {
                let name_str = req.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
                // If a branch_id is specified, snapshot that specific branch
                // instead of the default (caller-process) branch. This is used
                // by the provider when it needs to snapshot a workspace branch
                // that was created during prepare_writable_workspace.
                let snapshot_result = if let Some(ref branch_bytes) = req.branch_id {
                    let branch_hex = String::from_utf8_lossy(branch_bytes);
                    match branch_hex.parse::<agentfs_core::types::BranchId>() {
                        Ok(bid) => self.core.snapshot_create_for_branch(bid, name_str.as_deref()),
                        Err(_) => Err(agentfs_core::FsError::InvalidArgument),
                    }
                } else {
                    self.core.snapshot_create(name_str.as_deref())
                };
                match snapshot_result {
                    Ok(snapshot_id) => {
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
                        Ok(Self::frame_response_bytes(
                            <Response as Encode>::as_ssz_bytes(&response),
                        ))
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
                        Ok(Self::frame_response_bytes(
                            <Response as Encode>::as_ssz_bytes(&response),
                        ))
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
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
            Request::BranchCreate((_, req)) => {
                let from_str = String::from_utf8_lossy(&req.from).to_string();
                let name_str = req.name.as_ref().map(|n| String::from_utf8_lossy(n).to_string());
                match self.core.branch_create_from_snapshot(
                    from_str.parse().map_err(|_| EINVAL)?,
                    name_str.as_deref(),
                ) {
                    Ok(branch_id) => {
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
                        Ok(Self::frame_response_bytes(
                            <Response as Encode>::as_ssz_bytes(&response),
                        ))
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
                        Ok(Self::frame_response_bytes(
                            <Response as Encode>::as_ssz_bytes(&response),
                        ))
                    }
                }
            }
            // M4: BranchBind is removed - path-based branching via _in_branch() APIs
            // Branch binding no longer exists in FUSE mode
            Request::BranchBind((_, _req)) => {
                let response = Response::error(
                    "BranchBind is not supported - use path-based access /branches/<id>/..."
                        .to_string(),
                    Some(ENOTSUP as u32),
                );
                Ok(Self::frame_response_bytes(
                    <Response as Encode>::as_ssz_bytes(&response),
                ))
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
                        Ok(Self::frame_response_bytes(
                            <Response as Encode>::as_ssz_bytes(&response),
                        ))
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
                        Ok(Self::frame_response_bytes(
                            <Response as Encode>::as_ssz_bytes(&response),
                        ))
                    }
                }
            }
            // F18: BranchUnbind - Unbind a process from its current branch.
            // Note: The protocol unbinds by PID, returning the previous branch binding.
            Request::BranchUnbind((_, req)) => {
                let pid = req.pid.unwrap_or_else(std::process::id);

                // Get the current branch binding for this PID before unbinding
                let previous_branch = self
                    .core
                    .get_process_branch_binding(pid)
                    .map(|id| id.to_string().into_bytes())
                    .unwrap_or_default();

                match self.core.unbind_process_for_interpose_with_pid(pid) {
                    Ok(()) => {
                        let response = Response::branch_unbind(pid, previous_branch);
                        Ok(Self::frame_response_bytes(
                            <Response as Encode>::as_ssz_bytes(&response),
                        ))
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
                        Ok(Self::frame_response_bytes(
                            <Response as Encode>::as_ssz_bytes(&response),
                        ))
                    }
                }
            }
            _ => {
                // For now, only handle the basic control operations mentioned in the milestone
                let response =
                    Response::error("Unsupported operation".to_string(), Some(ENOTSUP as u32));
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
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

const DEFAULT_MAX_WRITE_BYTES: u32 = 4 * 1024 * 1024;
const DEFAULT_MAX_BACKGROUND: u16 = 64;
const MAX_SUPPORTED_WRITE_BYTES: u32 = 16 * 1024 * 1024;
#[cfg(target_os = "linux")]
const DESIRED_PASSTHROUGH_STACK_DEPTH: u32 = 2;

#[cfg(target_os = "linux")]
trait LinuxPassthroughKernelConfig {
    fn add_capabilities(&mut self, capabilities: u64) -> Result<(), u64>;
    fn set_max_stack_depth(&mut self, value: u32) -> Result<u32, u32>;
}

#[cfg(target_os = "linux")]
impl LinuxPassthroughKernelConfig for fuser::KernelConfig {
    fn add_capabilities(&mut self, capabilities: u64) -> Result<(), u64> {
        fuser::KernelConfig::add_capabilities(self, capabilities)
    }

    fn set_max_stack_depth(&mut self, value: u32) -> Result<u32, u32> {
        fuser::KernelConfig::set_max_stack_depth(self, value)
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PassthroughKernelSetup {
    ready: bool,
    stack_depth: u32,
    stack_depth_clamped: bool,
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

#[cfg(target_os = "linux")]
fn configure_passthrough_kernel<C: LinuxPassthroughKernelConfig>(
    config: &mut C,
) -> Result<PassthroughKernelSetup, u64> {
    config.add_capabilities(FUSE_PASSTHROUGH)?;

    match config.set_max_stack_depth(DESIRED_PASSTHROUGH_STACK_DEPTH) {
        Ok(_) => Ok(PassthroughKernelSetup {
            ready: true,
            stack_depth: DESIRED_PASSTHROUGH_STACK_DEPTH,
            stack_depth_clamped: false,
        }),
        Err(limit) if limit > 0 => {
            let _ = config.set_max_stack_depth(limit);
            Ok(PassthroughKernelSetup {
                ready: true,
                stack_depth: limit,
                stack_depth_clamped: true,
            })
        }
        Err(_) => Ok(PassthroughKernelSetup {
            ready: false,
            stack_depth: 0,
            stack_depth_clamped: true,
        }),
    }
}

impl Drop for AgentFsFuse {
    fn drop(&mut self) {
        self.op_profiler.write_snapshot();
        self.log_passthrough_stats();
    }
}

impl fuser::Filesystem for AgentFsFuse {
    fn init(&mut self, _req: &Request, config: &mut fuser::KernelConfig) -> Result<(), c_int> {
        // Linux-only passthrough capability negotiation
        #[cfg(target_os = "linux")]
        {
            if self.enable_passthrough {
                match configure_passthrough_kernel(config) {
                    Ok(setup) if setup.ready => {
                        self.passthrough_ready = true;
                        info!("Passthrough capability negotiated with kernel");
                        if setup.stack_depth_clamped {
                            warn!(
                                "Kernel limited passthrough max_stack_depth to {} (desired {}).",
                                setup.stack_depth, DESIRED_PASSTHROUGH_STACK_DEPTH
                            );
                        } else {
                            info!("Configured FUSE max_stack_depth={}", setup.stack_depth);
                        }
                    }
                    Ok(_) => {
                        self.passthrough_ready = false;
                        warn!(
                            "Kernel accepted passthrough capability but left max_stack_depth at 0; disabling passthrough"
                        );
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
            "AgentFS FUSE adapter initialized (trace_writes={})",
            self.trace_writes
        );
        Ok(())
    }

    fn destroy(&mut self) {
        info!("AgentFS FUSE adapter destroyed");
    }

    fn forget(&mut self, _req: &Request, ino: u64, nlookup: u64) {
        if !self.should_track_lookups_for(ino) {
            return;
        }
        if self.drop_lookup(ino, nlookup) {
            self.forget_inode(ino);
        }
    }

    fn batch_forget(&mut self, _req: &Request, nodes: &[fuse_forget_one]) {
        for node in nodes {
            let ino = node.nodeid;
            if !self.should_track_lookups_for(ino) {
                continue;
            }
            if self.drop_lookup(ino, node.nlookup) {
                self.forget_inode(ino);
            }
        }
    }

    fn lookup(&mut self, req: &Request, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let _profile = self.op_profiler.lookup();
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

            // Return synthetic directory for branch root.
            // Cache the inode-to-path mapping so that subsequent write operations
            // (mkdir, create, etc.) can resolve the parent path via inode_to_path().
            let branch_root_path = format!("/branches/{}", branch_id);
            let branch_root_bytes = branch_root_path.as_bytes().to_vec();
            let ino = generate_inode(branch_id, Path::new("/"));
            self.cache_inode_path(ino, branch_root_bytes);
            let attr = self.make_virtual_dir_attr(ino);
            reply.entry(&self.entry_ttl, &attr, 0);
            self.bump_lookup(ino, 1);
            return;
        }

        // All other lookups: resolve parent to (branch_id, parent_path) and construct child path
        // We need to reverse-engineer which branch this inode belongs to
        // For now, we'll use the inode_to_path mapping if it exists (old path)
        // but we need a better approach for branch paths

        // Try to get the parent path from the inode map (legacy behavior)
        let parent_path = match self.inode_to_path(parent) {
            Some(p) => p,
            None => {
                // Parent inode not found - might be a branch root or branch path
                // Try to extract branch from inode
                // For now, return ENOENT as we need more context
                reply.error(ENOENT);
                return;
            }
        };

        if !self.config.overlay.enabled {
            if let Some(parent_node_id) = self.node_id_from_inode(parent) {
                let lookup_result = if self.kernel_default_permissions && !self.config.track_events
                {
                    self.core.lookup_child_by_id_name_prevalidated(parent_node_id, name_bytes)
                } else {
                    let full_path = Self::child_path_bytes(parent_path, name_bytes);

                    if let Some(&cached_ino) = self.paths.get(full_path.as_slice()) {
                        if let Some(kernel_attr) = self.cached_inode_attr(cached_ino) {
                            reply.entry_kernel(&self.entry_ttl, &kernel_attr, 0);
                            self.bump_lookup(cached_ino, 1);
                            return;
                        }
                        if let Some(node_id) = self.node_id_from_inode(cached_ino) {
                            match self.core.getattr_by_id(node_id) {
                                Ok(attr) => {
                                    let kernel_attr = self.cache_inode_attr(cached_ino, &attr);
                                    reply.entry_kernel(&self.entry_ttl, &kernel_attr, 0);
                                    self.bump_lookup(cached_ino, 1);
                                    return;
                                }
                                Err(FsError::NotFound) => {}
                                Err(err) => {
                                    reply.error(errno_from_fs_error(&err));
                                    return;
                                }
                            }
                        }
                    }

                    let client_pid = self.get_client_pid(req);
                    self.core.lookup_child_by_id_name(&client_pid, parent_node_id, name_bytes)
                };
                match lookup_result {
                    Ok((node_id, mut attr)) => {
                        let ino = self.fuse_ino_from_node(node_id);
                        #[cfg(target_os = "linux")]
                        match self.refresh_stale_passthrough_metadata(ino) {
                            Ok(true) => {
                                attr = match self.core.getattr_by_id(node_id) {
                                    Ok(attr) => attr,
                                    Err(err) => {
                                        reply.error(errno_from_fs_error(&err));
                                        return;
                                    }
                                };
                            }
                            Ok(false) => {}
                            Err(err) => {
                                reply.error(errno_from_fs_error(&err));
                                return;
                            }
                        }
                        let ino = if self.should_cache_path_for_attr(&attr) {
                            if let Some(cached_parent_path) =
                                self.inode_to_path(parent).map(|path| path.to_vec())
                            {
                                self.record_path_for_node(
                                    Self::child_path_bytes(&cached_parent_path, name_bytes),
                                    node_id,
                                )
                            } else {
                                self.fuse_ino_from_node(node_id)
                            }
                        } else {
                            self.fuse_ino_from_node(node_id)
                        };
                        let kernel_attr = self.cache_inode_attr(ino, &attr);
                        reply.entry_kernel(&self.entry_ttl, &kernel_attr, 0);
                        self.bump_lookup(ino, 1);
                        return;
                    }
                    Err(FsError::NotFound) => {
                        reply.error(ENOENT);
                        return;
                    }
                    Err(err) => {
                        reply.error(errno_from_fs_error(&err));
                        return;
                    }
                }
            }
        }

        let client_pid = self.get_client_pid(req);
        let full_path = Self::child_path_bytes(parent_path, name_bytes);

        if !self.config.overlay.enabled {
            if let Some(&cached_ino) = self.paths.get(full_path.as_slice()) {
                if let Some(kernel_attr) = self.cached_inode_attr(cached_ino) {
                    reply.entry_kernel(&self.entry_ttl, &kernel_attr, 0);
                    self.bump_lookup(cached_ino, 1);
                    return;
                }
                if let Some(node_id) = self.node_id_from_inode(cached_ino) {
                    match self.core.getattr_by_id(node_id) {
                        Ok(attr) => {
                            let kernel_attr = self.cache_inode_attr(cached_ino, &attr);
                            reply.entry_kernel(&self.entry_ttl, &kernel_attr, 0);
                            self.bump_lookup(cached_ino, 1);
                            return;
                        }
                        Err(FsError::NotFound) => {}
                        Err(err) => {
                            reply.error(errno_from_fs_error(&err));
                            return;
                        }
                    }
                }
            }

            if let Some(parent_node_id) =
                self.resolve_parent_node_id(&client_pid, parent, parent_path)
            {
                let lookup_result = if self.kernel_default_permissions {
                    self.core.lookup_child_by_id_name_prevalidated(parent_node_id, name_bytes)
                } else {
                    self.core.lookup_child_by_id_name(&client_pid, parent_node_id, name_bytes)
                };
                match lookup_result {
                    Ok((node_id, mut attr)) => {
                        let ino = self.fuse_ino_from_node(node_id);
                        #[cfg(target_os = "linux")]
                        match self.refresh_stale_passthrough_metadata(ino) {
                            Ok(true) => {
                                attr = match self.core.getattr_by_id(node_id) {
                                    Ok(attr) => attr,
                                    Err(err) => {
                                        reply.error(errno_from_fs_error(&err));
                                        return;
                                    }
                                };
                            }
                            Ok(false) => {}
                            Err(err) => {
                                reply.error(errno_from_fs_error(&err));
                                return;
                            }
                        }
                        let ino = self.record_path_for_node(full_path, node_id);
                        let kernel_attr = self.cache_inode_attr(ino, &attr);
                        reply.entry_kernel(&self.entry_ttl, &kernel_attr, 0);
                        self.bump_lookup(ino, 1);
                        return;
                    }
                    Err(FsError::NotFound) => {
                        reply.error(ENOENT);
                        return;
                    }
                    Err(err) => {
                        reply.error(errno_from_fs_error(&err));
                        return;
                    }
                }
            }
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

                        // Cache the path mapping
                        self.cache_inode_path(ino, full_path);
                        let kernel_attr = self.cache_inode_attr(ino, &attr);
                        reply.entry_kernel(&self.entry_ttl, &kernel_attr, 0);
                        self.bump_lookup(ino, 1);
                    }
                    Err(FsError::NotFound) => reply.error(ENOENT),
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
                            let kernel_attr = self.cache_inode_attr(ino, &attr);
                            reply.entry_kernel(&self.entry_ttl, &kernel_attr, 0);
                            self.bump_lookup(ino, 1);
                        }
                        Err(err) => reply.error(errno_from_fs_error(&err)),
                    },
                    Err(FsError::NotFound) => reply.error(ENOENT),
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
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let want_read = (mask & libc::R_OK) != 0;
        let want_write = (mask & libc::W_OK) != 0;
        let want_exec = (mask & libc::X_OK) != 0;

        let path = self.path_from_bytes(path_bytes);
        let client_pid = self.get_client_pid(req);
        match self.core.check_path_access(&client_pid, path, want_read, want_write, want_exec) {
            Ok(()) => reply.ok(),
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(err) => reply.error(errno_from_fs_error(&err)),
        }
    }

    fn getattr(&mut self, req: &Request, ino: u64, fh: Option<u64>, reply: ReplyAttr) {
        let _profile = self.op_profiler.getattr();
        if let Some(fh_raw) = fh {
            let owner_pid = self.get_client_pid(req);
            debug!("getattr using fh {} for ino {}", fh_raw, ino);
            if let Err(errno) = self.wait_for_handle_writes(fh_raw) {
                reply.error(errno);
                return;
            }
            let handle_id = HandleId(fh_raw);
            #[cfg(target_os = "linux")]
            if self.passthrough_handles.contains_key(&fh_raw) {
                self.maybe_refresh_passthrough_metadata(fh_raw);
            }
            match self.core.fstat(&owner_pid, handle_id) {
                Ok(stat) => {
                    let kernel_attr = self.stat_to_kernel_fuse(&stat, ino);
                    reply.attr_kernel(&self.attr_ttl, &kernel_attr);
                }
                Err(FsError::BadFileDescriptor) => reply.error(EBADF),
                Err(FsError::NotFound) => reply.error(ENOENT),
                Err(_) => reply.error(EIO),
            }
            return;
        }

        if let Some((fh_raw, owner_pid)) = self.handle_for_inode(ino) {
            debug!("getattr using fh {} for ino {}", fh_raw, ino);
            if let Err(errno) = self.wait_for_handle_writes(fh_raw) {
                reply.error(errno);
                return;
            }
            let handle_id = HandleId(fh_raw);
            #[cfg(target_os = "linux")]
            if self.passthrough_handles.contains_key(&fh_raw) {
                self.maybe_refresh_passthrough_metadata(fh_raw);
            }
            match self.core.fstat(&owner_pid, handle_id) {
                Ok(stat) => {
                    let kernel_attr = self.stat_to_kernel_fuse(&stat, ino);
                    reply.attr_kernel(&self.attr_ttl, &kernel_attr);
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

        #[cfg(target_os = "linux")]
        match self.refresh_stale_passthrough_metadata(ino) {
            Ok(_) => {}
            Err(err) => {
                reply.error(errno_from_fs_error(&err));
                return;
            }
        }

        if !self.config.overlay.enabled {
            if let Some(kernel_attr) = self.cached_inode_attr(ino) {
                reply.attr_kernel(&self.attr_ttl, &kernel_attr);
                return;
            }
            if let Some(node_id) = self.node_id_from_inode(ino) {
                match self.core.getattr_by_id(node_id) {
                    Ok(attr) => {
                        let kernel_attr = self.cache_inode_attr(ino, &attr);
                        reply.attr_kernel(&self.attr_ttl, &kernel_attr);
                    }
                    Err(FsError::NotFound) => reply.error(ENOENT),
                    Err(err) => reply.error(errno_from_fs_error(&err)),
                }
                return;
            }
        }

        // M4: Regular files/directories (including branch paths)
        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let path = self.path_from_bytes(path_bytes);
        let resolved = resolve_fuse_path(path);
        let client_pid = self.get_client_pid(req);

        match resolved {
            ResolvedPath::BranchPath(branch_id, ref branch_path) => {
                // Get attributes from the branch
                match self.core.getattr_in_branch(branch_id, &client_pid, branch_path) {
                    Ok(attr) => {
                        let kernel_attr = self.cache_inode_attr(ino, &attr);
                        reply.attr_kernel(&self.attr_ttl, &kernel_attr);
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
                        let kernel_attr = self.cache_inode_attr(ino, &attr);
                        reply.attr_kernel(&self.attr_ttl, &kernel_attr);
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
        let path = if ino == FUSE_ROOT_ID {
            self.path_from_bytes(b"/")
        } else {
            match self.inode_to_path(ino) {
                Some(bytes) => self.path_from_bytes(bytes),
                None => {
                    reply.error(ENOENT);
                    return;
                }
            }
        };

        let client_pid = self.get_client_pid(req);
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
        let _profile = self.op_profiler.open();
        // Special handling for control file
        if ino == CONTROL_FILE_INO {
            reply.opened(0, self.open_flags()); // fh=0 for control file
            return;
        }

        if self.inode_is_tombstoned(ino) {
            reply.error(ESTALE);
            return;
        }

        let options = self.fuse_flags_to_options(flags);
        let access_mode = flags & O_ACCMODE;
        let requested_read = access_mode == libc::O_RDONLY || access_mode == libc::O_RDWR;
        let requested_write = access_mode == libc::O_WRONLY || access_mode == libc::O_RDWR;
        let client_pid = self.get_client_pid(req);
        let req_uid = req.uid();
        let req_gid = req.gid();
        let node_id_hint =
            (!self.config.overlay.enabled).then(|| self.node_id_from_inode(ino)).flatten();

        #[cfg(target_os = "linux")]
        match self.refresh_stale_passthrough_metadata(ino) {
            Ok(_) => {}
            Err(err) => {
                reply.error(errno_from_fs_error(&err));
                return;
            }
        }

        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p,
            None => {
                match self.open_regular_file_by_inode_without_path(&client_pid, ino, &options) {
                    Ok(handle_id) => {
                        self.track_handle(ino, handle_id.0, &client_pid);
                        #[cfg(target_os = "linux")]
                        if self.passthrough_active() {
                            match self.try_passthrough_open(
                                ino,
                                Path::new(""),
                                handle_id,
                                &options,
                                reply,
                            ) {
                                Ok(()) => return,
                                Err(reply) => {
                                    reply.opened(handle_id.0, self.open_flags());
                                    return;
                                }
                            }
                        }
                        reply.opened(handle_id.0, self.open_flags());
                        return;
                    }
                    Err(FsError::NotFound | FsError::InvalidArgument) => {
                        reply.error(ESTALE);
                        return;
                    }
                    Err(FsError::AccessDenied) => {
                        reply.error(EACCES);
                        return;
                    }
                    Err(err) => {
                        reply.error(errno_from_fs_error(&err));
                        return;
                    }
                }
            }
        };

        let canonical_path = path_bytes.to_vec();

        let path = self.path_from_bytes(&canonical_path);
        let user_path = path;

        let mut is_fifo = false;
        if let Some(node_id_u64) = node_id_hint {
            is_fifo = matches!(
                self.core.node_special_kind(node_id_u64),
                Some(SpecialNodeKind::Fifo)
            );
        }
        let getattr_result = if let Some(node_id_u64) = node_id_hint {
            self.core.getattr_by_id(node_id_u64)
        } else {
            self.branch_getattr(&client_pid, path)
        };
        match getattr_result {
            Ok(attrs) => {
                if let Some(kind) = attrs.special_kind.as_ref() {
                    is_fifo = matches!(kind, SpecialNodeKind::Fifo);
                }
                debug!(
                    target: "agentfs::fuse",
                    event = "open_metadata",
                    ino,
                    path = %user_path.display(),
                    uid = req_uid,
                    gid = req_gid,
                    special = ?attrs.special_kind,
                    fifo = is_fifo
                );
            }
            Err(err) => {
                debug!(
                    target: "agentfs::fuse",
                    event = "open_meta_failed",
                    ino,
                    path = %user_path.display(),
                    uid = req_uid,
                    gid = req_gid,
                    fifo = is_fifo,
                    ?err
                );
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
            if let Err(err) = self.branch_check_path_access(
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

        if let Some(parent_path) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            if let Err(err) =
                self.branch_check_path_access(&client_pid, parent_path, false, false, true)
            {
                reply.error(errno_from_fs_error(&err));
                return;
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

        let open_result = if let Some(node_id_u64) = node_id_hint {
            self.core.open_by_node_id(&client_pid, node_id_u64, path, &options)
        } else {
            self.branch_open(&client_pid, path, &options)
        };

        match open_result {
            Ok(handle_id) => {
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
                self.track_handle(ino, handle_id.0, &client_pid);
                let reply = if self.passthrough_active() {
                    match self.try_passthrough_open(
                        ino,
                        self.path_from_bytes(&canonical_path),
                        handle_id,
                        &options,
                        reply,
                    ) {
                        Ok(()) => return,
                        Err(reply) => reply,
                    }
                } else {
                    reply
                };
                reply.opened(handle_id.0, self.open_flags());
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
                reply.error(ENOENT);
            }
            Err(err) => {
                error!(
                    target: "agentfs::fuse",
                    path = ?path,
                    ?err,
                    "open failed"
                );
                reply.error(EIO);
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
            Some(p) => p,
            None => {
                // Inode not in static map - likely a branch directory inode
                // (generated dynamically by generate_inode). Allow opendir;
                // readdir will properly handle BranchRoot and BranchPath.
                reply.opened(0, 0);
                return;
            }
        };

        let path = self.path_from_bytes(path_bytes);
        let client_pid = self.get_client_pid(req);
        if let Err(err) = self.branch_check_path_access(&client_pid, path, true, false, false) {
            reply.error(errno_from_fs_error(&err));
            return;
        }

        reply.opened(0, 0);
    }

    fn readlink(&mut self, req: &Request, ino: u64, reply: ReplyData) {
        // Only valid for symlinks
        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let path = self.path_from_bytes(path_bytes);
        let client_pid = self.get_client_pid(req);
        match self.branch_readlink(&client_pid, path) {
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
            Ok(()) => match self.core.getattr(&client_pid, path) {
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
            },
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

        let handle_id = HandleId(fh);
        let mut buf = vec![0u8; size as usize];
        let client_pid = self.get_client_pid(req);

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
        let _profile = self.op_profiler.write();
        // Control file is not writable
        if ino == CONTROL_FILE_INO {
            reply.error(EACCES);
            return;
        }

        if offset < 0 {
            reply.error(EINVAL);
            return;
        }

        let trace = self.start_write_trace(req, ino, fh, offset, data.len());

        #[cfg(target_os = "linux")]
        let passthrough_ephemeral_node_id = self
            .passthrough_handles
            .get(&fh)
            .and_then(|state| (!self.handle_index.contains_key(&fh)).then_some(state.node_id));
        #[cfg(not(target_os = "linux"))]
        let passthrough_ephemeral_node_id: Option<u64> = None;

        let result = if let Some(node_id) = passthrough_ephemeral_node_id {
            if self.kernel_default_permissions && !self.config.track_events {
                self.core
                    .write_default_stream_by_node_id_prevalidated(node_id, offset as u64, data)
            } else {
                let client_pid = self.get_client_pid(req);
                self.core
                    .write_default_stream_by_node_id(&client_pid, node_id, offset as u64, data)
            }
        } else if self.is_untracked_ephemeral_handle(fh) {
            self.ephemeral_handles_with_writes.insert(fh);
            match self.node_id_from_inode(ino) {
                Some(node_id) => {
                    if self.kernel_default_permissions && !self.config.track_events {
                        self.core.write_default_stream_by_node_id_prevalidated(
                            node_id,
                            offset as u64,
                            data,
                        )
                    } else {
                        let client_pid = self.get_client_pid(req);
                        self.core.write_default_stream_by_node_id(
                            &client_pid,
                            node_id,
                            offset as u64,
                            data,
                        )
                    }
                }
                None => Err(FsError::NotFound),
            }
        } else {
            let client_pid = self.pid_for_handle_or_request(fh, req);
            let handle_id = HandleId(fh);
            if !self.async_writes_enabled {
                self.core_write_with_fast_path(&client_pid, ino, fh, handle_id, offset as u64, data)
            } else {
                let inline_candidate = data.len() <= self.async_inline_max_write_bytes
                    || data.len() >= self.async_direct_min_write_bytes;

                if inline_candidate {
                    if let Some(state) = self.handle_write_state(fh) {
                        if let Some(errno) = state.current_error() {
                            if let Some(trace) = trace {
                                trace.finish();
                            }
                            reply.error(errno);
                            return;
                        }
                        // Preserve per-handle ordering when earlier writes are still queued.
                        if !state.has_inflight() {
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
                        let write_result = self.core_write_with_fast_path(
                            &client_pid,
                            ino,
                            fh,
                            handle_id,
                            offset as u64,
                            data,
                        );
                        if let Some(trace) = trace {
                            trace.finish();
                        }
                        match write_result {
                            Ok(written) => reply.written(written as u32),
                            Err(err) => reply.error(errno_from_fs_error(&err)),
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
                self.write_dispatcher.submit(WriteJob {
                    pid: client_pid,
                    handle_id,
                    offset: offset as u64,
                    data: buffer,
                    completion: state,
                    trace,
                });
                reply.written(data.len() as u32);
                return;
            }
        };

        if let Some(trace) = trace {
            trace.finish();
        }

        match result {
            Ok(n) => {
                if self.is_untracked_ephemeral_handle(fh) {
                    self.refresh_cached_inode_attr_after_write(ino, offset as u64, n);
                } else {
                    self.invalidate_inode_attr(ino);
                }
                reply.written(n as u32);
            }
            Err(e) => reply.error(errno_from_fs_error(&e)),
        }
    }

    fn release(
        &mut self,
        req: &Request,
        ino: u64,
        fh: u64,
        _flags: i32,
        _lock_owner: Option<u64>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        let _profile = self.op_profiler.release();
        // Control file has no handle to release
        if ino == CONTROL_FILE_INO {
            reply.ok();
            return;
        }

        if let Err(errno) = self.wait_for_handle_writes(fh) {
            reply.error(errno);
            return;
        }

        #[cfg(target_os = "linux")]
        if let Some(state) = self.passthrough_handles.get(&fh) {
            if !self.handle_index.contains_key(&fh) {
                let writable = state.writable;
                let node_id = state.node_id;
                let stream_name = state.stream_name.clone();
                self.maybe_mark_passthrough_metadata_stale(ino, writable, node_id, &stream_name);
                self.passthrough_handles.remove(&fh);
                reply.ok();
                return;
            }
            self.maybe_refresh_passthrough_metadata(fh);
        }

        if self.is_untracked_ephemeral_handle(fh) {
            #[cfg(target_os = "linux")]
            if !self.ephemeral_handles_with_writes.remove(&fh) {
                self.maybe_prepare_empty_passthrough_backing(ino);
            }
            reply.ok();
            return;
        }

        let handle_id = HandleId(fh);
        let client_pid = self.get_client_pid(req);
        let close_result = self.core.close(&client_pid, handle_id);
        let close_ok = close_result.is_ok();
        match close_result {
            Ok(()) => reply.ok(),
            Err(_) => reply.error(EIO),
        }
        #[cfg(target_os = "linux")]
        if close_ok {
            if let Some(state) = self.passthrough_handles.remove(&fh) {
                self.retain_backing(ino, state.backing);
            }
        } else {
            self.passthrough_handles.remove(&fh);
        }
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

        // Root directory: list "branches" and ".agentfs"
        if ino == ROOT_INO {
            let entries = [
                (BRANCHES_INO, FileType::Directory, "branches"),
                (AGENTFS_DIR_INO, FileType::Directory, ".agentfs"),
            ];
            for (i, (entry_ino, file_type, name)) in
                entries.iter().enumerate().skip(offset as usize)
            {
                if reply.add(*entry_ino, (i + 1) as i64, *file_type, name) {
                    reply.ok();
                    return;
                }
            }
            reply.ok();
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
                                    self.cache_inode_path(ino, entry_path);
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
                                    self.cache_inode_path(ino, entry_path);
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
                // Path is not in branch structure — try the core filesystem
                // directly.  This handles directories created at the root
                // level in overlay mode (e.g., when workspace_roots=["/"] is
                // configured, or when the test harness creates directories
                // outside the /branches/<id>/… hierarchy).
                //
                // This mirrors how `lookup()` handles non-branch paths by
                // falling through to `self.core.getattr()`.
                let client_pid = self.get_client_pid(req);
                match self.core.opendir(&client_pid, path) {
                    Ok(handle_id) => {
                        let mut entries = Vec::new();

                        // Read all entries from the directory.
                        loop {
                            match self.core.readdir(&client_pid, handle_id) {
                                Ok(Some(entry)) => entries.push(entry),
                                Ok(None) => break,
                                Err(err) => {
                                    let _ = self.core.closedir(&client_pid, handle_id);
                                    reply.error(errno_from_fs_error(&err));
                                    return;
                                }
                            }
                        }

                        // Close the directory handle.
                        let _ = self.core.closedir(&client_pid, handle_id);

                        // Convert entries to FUSE format and add to reply.
                        for (i, entry) in entries.iter().enumerate().skip(offset as usize) {
                            let mut entry_path = path_bytes.to_vec();
                            if !entry_path.ends_with(b"/") {
                                entry_path.push(b'/');
                            }
                            entry_path.extend_from_slice(entry.name.as_bytes());

                            let entry_fuse_path = self.path_from_bytes(&entry_path);

                            // Resolve inode for the entry via getattr on the
                            // core filesystem, just like lookup does.
                            let entry_ino = match self.core.getattr(&client_pid, entry_fuse_path) {
                                Ok(_attr) => {
                                    match self.ensure_inode_for_path(
                                        &client_pid,
                                        &entry_path,
                                        entry_fuse_path,
                                    ) {
                                        Ok(ino) => ino,
                                        Err(_) => continue,
                                    }
                                }
                                Err(_) => continue,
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
            _ => {
                // Other special paths (control dir, branches container) that
                // should have been handled by the ino-based checks above.
                reply.error(ENOENT);
            }
        }
    }

    fn create(
        &mut self,
        req: &Request,
        parent: u64,
        name: &OsStr,
        mode: u32,
        _umask: u32,
        flags: i32,
        reply: ReplyCreate,
    ) {
        let _profile = self.op_profiler.create();
        // Guard component length
        if name.as_bytes().len() > NAME_MAX {
            reply.error(ENAMETOOLONG);
            return;
        }
        let name_bytes = name.as_bytes();
        let options = self.fuse_flags_to_options(flags);
        let final_mode = mode & 0o7777;
        #[cfg(target_os = "linux")]
        let passthrough_create_active = self.enable_passthrough_create && self.passthrough_active();
        #[cfg(not(target_os = "linux"))]
        let passthrough_create_active = false;
        let entry_ttl = self.entry_ttl;

        if !self.config.overlay.enabled {
            if let Some(parent_node_id) = self.node_id_from_inode(parent) {
                let canonical_path = self
                    .should_cache_created_regular_file_path()
                    .then(|| {
                        self.inode_to_path(parent)
                            .map(|parent_path| Self::child_path_bytes(parent_path, name_bytes))
                    })
                    .flatten();
                let use_ephemeral_create_handle = !self.config.track_events
                    && !self.config.cache.writeback_cache
                    && options.write
                    && !options.read;

                if use_ephemeral_create_handle {
                    if self.kernel_default_permissions {
                        #[cfg(target_os = "linux")]
                        if passthrough_create_active {
                            match self
                                .core
                                .create_passthrough_file_child_by_id_name_no_handle_prevalidated(
                                    parent_node_id,
                                    name_bytes,
                                    final_mode,
                                    req.uid(),
                                    req.gid(),
                                ) {
                                Ok((node_id, attr, backing_handle)) => {
                                    self.reply_no_handle_create(
                                        reply,
                                        NoHandleCreateReplyRequest {
                                            entry_ttl: &entry_ttl,
                                            attr,
                                            node_id,
                                            options: &options,
                                            canonical_path: canonical_path.clone(),
                                            backing_handle: Some(backing_handle),
                                        },
                                    );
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

                        match self.core.create_file_child_by_id_name_no_handle_prevalidated(
                            parent_node_id,
                            name_bytes,
                            final_mode,
                            req.uid(),
                            req.gid(),
                        ) {
                            Ok((node_id, attr)) => {
                                self.reply_no_handle_create(
                                    reply,
                                    NoHandleCreateReplyRequest {
                                        entry_ttl: &entry_ttl,
                                        attr,
                                        node_id,
                                        options: &options,
                                        canonical_path,
                                        #[cfg(target_os = "linux")]
                                        backing_handle: None,
                                    },
                                );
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
                    } else {
                        let client_pid = self.get_client_pid(req);
                        match self.core.create_file_child_by_id_name_no_handle(
                            &client_pid,
                            parent_node_id,
                            name_bytes,
                            Path::new(""),
                            final_mode,
                        ) {
                            Ok((node_id, attr)) => {
                                self.reply_no_handle_create(
                                    reply,
                                    NoHandleCreateReplyRequest {
                                        entry_ttl: &entry_ttl,
                                        attr,
                                        node_id,
                                        options: &options,
                                        canonical_path,
                                        #[cfg(target_os = "linux")]
                                        backing_handle: None,
                                    },
                                );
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

                let client_pid = self.get_client_pid(req);
                let create_result = self
                    .core
                    .create_file_child_by_id_name(
                        &client_pid,
                        parent_node_id,
                        name_bytes,
                        Path::new(""),
                        &options,
                        final_mode,
                    )
                    .map(|(handle_id, node_id)| (handle_id, Some(node_id)));

                match create_result {
                    Ok((handle_id, created_node_id)) => {
                        let Some(node_id) = created_node_id else {
                            reply.error(EIO);
                            let _ = self.core.close(&client_pid, handle_id);
                            return;
                        };
                        let attr = match self.core.getattr_by_id(node_id) {
                            Ok(attr) => attr,
                            Err(err) => {
                                reply.error(errno_from_fs_error(&err));
                                let _ = self.core.close(&client_pid, handle_id);
                                return;
                            }
                        };
                        let ino = if let Some(path) = canonical_path {
                            self.record_path_for_node(path, node_id)
                        } else {
                            self.fuse_ino_from_node(node_id)
                        };
                        let kernel_attr = self.cache_inode_attr(ino, &attr);
                        let fuse_attr = self.attr_to_fuse(&attr, ino);

                        self.track_handle(ino, handle_id.0, &client_pid);
                        self.bump_lookup(ino, 1);
                        #[cfg(target_os = "linux")]
                        if self.passthrough_active() {
                            match self.try_passthrough_create(
                                PassthroughOpenRequest {
                                    ino,
                                    user_path: Path::new(""),
                                    handle_id,
                                    options: &options,
                                },
                                reply,
                                &entry_ttl,
                                &fuse_attr,
                                0,
                            ) {
                                Ok(()) => return,
                                Err(reply) => {
                                    reply.created_kernel(
                                        &entry_ttl,
                                        &kernel_attr,
                                        0,
                                        handle_id.0,
                                        self.open_flags(),
                                    );
                                    return;
                                }
                            }
                        }
                        reply.created_kernel(
                            &entry_ttl,
                            &kernel_attr,
                            0,
                            handle_id.0,
                            self.open_flags(),
                        );
                        return;
                    }
                    Err(FsError::NotFound) => {
                        reply.error(ENOENT);
                        return;
                    }
                    Err(FsError::AlreadyExists) => {
                        reply.error(EEXIST);
                        return;
                    }
                    Err(FsError::AccessDenied) => {
                        reply.error(EACCES);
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

        let client_pid = self.get_client_pid(req);

        let Some(parent_path) = self.inode_to_path(parent).map(|p| p.to_vec()) else {
            if self.config.overlay.enabled {
                reply.error(ENOENT);
                return;
            }
            let Some(parent_node_id) = self.node_id_from_inode(parent) else {
                reply.error(ENOENT);
                return;
            };
            let use_ephemeral_create_handle = !self.config.track_events
                && !self.config.cache.writeback_cache
                && options.write
                && !options.read;

            if use_ephemeral_create_handle {
                if self.kernel_default_permissions {
                    #[cfg(target_os = "linux")]
                    if passthrough_create_active {
                        match self
                            .core
                            .create_passthrough_file_child_by_id_name_no_handle_prevalidated(
                                parent_node_id,
                                name_bytes,
                                final_mode,
                                req.uid(),
                                req.gid(),
                            ) {
                            Ok((node_id, attr, backing_handle)) => {
                                self.reply_no_handle_create(
                                    reply,
                                    NoHandleCreateReplyRequest {
                                        entry_ttl: &entry_ttl,
                                        attr,
                                        node_id,
                                        options: &options,
                                        canonical_path: None,
                                        backing_handle: Some(backing_handle),
                                    },
                                );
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

                    match self.core.create_file_child_by_id_name_no_handle_prevalidated(
                        parent_node_id,
                        name_bytes,
                        final_mode,
                        req.uid(),
                        req.gid(),
                    ) {
                        Ok((node_id, attr)) => {
                            self.reply_no_handle_create(
                                reply,
                                NoHandleCreateReplyRequest {
                                    entry_ttl: &entry_ttl,
                                    attr,
                                    node_id,
                                    options: &options,
                                    canonical_path: None,
                                    #[cfg(target_os = "linux")]
                                    backing_handle: None,
                                },
                            );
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
                } else {
                    match self.core.create_file_child_by_id_name_no_handle(
                        &client_pid,
                        parent_node_id,
                        name_bytes,
                        Path::new(""),
                        final_mode,
                    ) {
                        Ok((node_id, attr)) => {
                            self.reply_no_handle_create(
                                reply,
                                NoHandleCreateReplyRequest {
                                    entry_ttl: &entry_ttl,
                                    attr,
                                    node_id,
                                    options: &options,
                                    canonical_path: None,
                                    #[cfg(target_os = "linux")]
                                    backing_handle: None,
                                },
                            );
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

            let create_result = self
                .core
                .create_file_child_by_id_name(
                    &client_pid,
                    parent_node_id,
                    name_bytes,
                    Path::new(""),
                    &options,
                    final_mode,
                )
                .map(|(handle_id, node_id)| (handle_id, Some(node_id)));

            match create_result {
                Ok((handle_id, created_node_id)) => {
                    let Some(node_id) = created_node_id else {
                        reply.error(EIO);
                        let _ = self.core.close(&client_pid, handle_id);
                        return;
                    };
                    let attr = match self.core.getattr_by_id(node_id) {
                        Ok(attr) => attr,
                        Err(err) => {
                            reply.error(errno_from_fs_error(&err));
                            let _ = self.core.close(&client_pid, handle_id);
                            return;
                        }
                    };
                    let ino = self.fuse_ino_from_node(node_id);
                    let kernel_attr = self.cache_inode_attr(ino, &attr);
                    let fuse_attr = self.attr_to_fuse(&attr, ino);

                    self.track_handle(ino, handle_id.0, &client_pid);
                    self.bump_lookup(ino, 1);
                    #[cfg(target_os = "linux")]
                    if self.passthrough_active() {
                        match self.try_passthrough_create(
                            PassthroughOpenRequest {
                                ino,
                                user_path: Path::new(""),
                                handle_id,
                                options: &options,
                            },
                            reply,
                            &entry_ttl,
                            &fuse_attr,
                            0,
                        ) {
                            Ok(()) => return,
                            Err(reply) => {
                                reply.created_kernel(
                                    &entry_ttl,
                                    &kernel_attr,
                                    0,
                                    handle_id.0,
                                    self.open_flags(),
                                );
                                return;
                            }
                        }
                    }
                    reply.created_kernel(
                        &entry_ttl,
                        &kernel_attr,
                        0,
                        handle_id.0,
                        self.open_flags(),
                    );
                    return;
                }
                Err(FsError::NotFound) => {
                    reply.error(ENOENT);
                    return;
                }
                Err(FsError::AlreadyExists) => {
                    reply.error(EEXIST);
                    return;
                }
                Err(FsError::AccessDenied) => {
                    reply.error(EACCES);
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
        };

        let needs_slash = !parent_path.ends_with(b"/");
        let mut full_path =
            Vec::with_capacity(parent_path.len() + usize::from(needs_slash) + name_bytes.len());
        full_path.extend_from_slice(&parent_path);
        if needs_slash {
            full_path.push(b'/');
        }
        full_path.extend_from_slice(name_bytes);

        let path = self.path_from_bytes(&full_path);
        let branch_ctx = Self::resolve_branch_context(path);
        let use_ephemeral_create_handle = branch_ctx.is_none()
            && !self.config.overlay.enabled
            && !self.config.track_events
            && !self.config.cache.writeback_cache
            && options.write
            && !options.read;
        let parent_node_id = branch_ctx
            .as_ref()
            .is_none()
            .then(|| self.resolve_parent_node_id(&client_pid, parent, &parent_path))
            .flatten();

        if use_ephemeral_create_handle {
            if let Some(parent_node_id) = parent_node_id {
                if self.kernel_default_permissions {
                    #[cfg(target_os = "linux")]
                    if passthrough_create_active {
                        match self
                            .core
                            .create_passthrough_file_child_by_id_name_no_handle_prevalidated(
                                parent_node_id,
                                name.as_bytes(),
                                final_mode,
                                req.uid(),
                                req.gid(),
                            ) {
                            Ok((node_id, attr, backing_handle)) => {
                                self.reply_no_handle_create(
                                    reply,
                                    NoHandleCreateReplyRequest {
                                        entry_ttl: &entry_ttl,
                                        attr,
                                        node_id,
                                        options: &options,
                                        canonical_path: Some(full_path.clone()),
                                        backing_handle: Some(backing_handle),
                                    },
                                );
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

                    match self.core.create_file_child_by_id_name_no_handle_prevalidated(
                        parent_node_id,
                        name.as_bytes(),
                        final_mode,
                        req.uid(),
                        req.gid(),
                    ) {
                        Ok((node_id, attr)) => {
                            self.reply_no_handle_create(
                                reply,
                                NoHandleCreateReplyRequest {
                                    entry_ttl: &entry_ttl,
                                    attr,
                                    node_id,
                                    options: &options,
                                    canonical_path: None,
                                    #[cfg(target_os = "linux")]
                                    backing_handle: None,
                                },
                            );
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
                } else {
                    match self.core.create_file_child_by_id_name_no_handle(
                        &client_pid,
                        parent_node_id,
                        name.as_bytes(),
                        Path::new(""),
                        final_mode,
                    ) {
                        Ok((node_id, attr)) => {
                            self.reply_no_handle_create(
                                reply,
                                NoHandleCreateReplyRequest {
                                    entry_ttl: &entry_ttl,
                                    attr,
                                    node_id,
                                    options: &options,
                                    canonical_path: None,
                                    #[cfg(target_os = "linux")]
                                    backing_handle: None,
                                },
                            );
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
        }

        // Route to branch-aware create if path is inside a branch directory.
        let create_result: Result<(HandleId, Option<u64>), FsError> =
            if let Some((branch_id, ref branch_path)) = branch_ctx {
                self.core
                    .create_in_branch(branch_id, &client_pid, branch_path, &options)
                    .map(|handle_id| (handle_id, None))
            } else if let Some(parent_node_id) = parent_node_id {
                self.core
                    .create_file_child_by_id_name(
                        &client_pid,
                        parent_node_id,
                        name.as_bytes(),
                        path,
                        &options,
                        final_mode,
                    )
                    .map(|(handle_id, node_id)| (handle_id, Some(node_id)))
            } else {
                self.core.create(&client_pid, path, &options).map(|handle_id| (handle_id, None))
            };

        match create_result {
            Ok((handle_id, created_node_id)) => {
                let (fuse_attr, ino) = if let Some(node_id) = created_node_id {
                    let attr = match self.core.getattr_by_id(node_id) {
                        Ok(attr) => attr,
                        Err(err) => {
                            reply.error(errno_from_fs_error(&err));
                            let _ = self.core.close(&client_pid, handle_id);
                            return;
                        }
                    };
                    let ino = self.record_path_for_node(full_path.clone(), node_id);
                    self.cache_inode_attr(ino, &attr);
                    (self.attr_to_fuse(&attr, ino), ino)
                } else {
                    if let Err(e) = self.core.fchmod(&client_pid, handle_id, final_mode) {
                        reply.error(match e {
                            FsError::AccessDenied => EACCES,
                            FsError::OperationNotPermitted => EPERM,
                            FsError::InvalidArgument => EINVAL,
                            _ => EIO,
                        });
                        let _ = self.core.close(&client_pid, handle_id);
                        return;
                    }

                    let stat = match self.core.fstat(&client_pid, handle_id) {
                        Ok(stat) => stat,
                        Err(err) => {
                            reply.error(errno_from_fs_error(&err));
                            let _ = self.core.close(&client_pid, handle_id);
                            return;
                        }
                    };

                    let ino = if let Some((branch_id, ref branch_path)) = branch_ctx {
                        let ino = generate_inode(branch_id, branch_path);
                        self.cache_inode_path(ino, full_path.clone());
                        ino
                    } else {
                        let node_id = match self.core.describe_handle_node(handle_id) {
                            Ok(node_id) => node_id,
                            Err(err) => {
                                reply.error(errno_from_fs_error(&err));
                                let _ = self.core.close(&client_pid, handle_id);
                                return;
                            }
                        };
                        self.record_path_for_node(full_path.clone(), node_id)
                    };
                    (self.stat_to_file_attr(&stat, ino), ino)
                };

                self.track_handle(ino, handle_id.0, &client_pid);
                self.bump_lookup(ino, 1);
                #[cfg(target_os = "linux")]
                if self.passthrough_active() {
                    match self.try_passthrough_create(
                        PassthroughOpenRequest {
                            ino,
                            user_path: path,
                            handle_id,
                            options: &options,
                        },
                        reply,
                        &entry_ttl,
                        &fuse_attr,
                        0,
                    ) {
                        Ok(()) => (),
                        Err(reply) => {
                            reply.created(
                                &entry_ttl,
                                &fuse_attr,
                                0,
                                handle_id.0,
                                self.open_flags(),
                            );
                        }
                    }
                } else {
                    reply.created(&entry_ttl, &fuse_attr, 0, handle_id.0, self.open_flags());
                }
                #[cfg(not(target_os = "linux"))]
                reply.created(&entry_ttl, &fuse_attr, 0, handle_id.0, self.open_flags());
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
        _umask: u32,
        reply: ReplyEntry,
    ) {
        let _profile = self.op_profiler.mkdir();
        // Guard component length
        if name.as_bytes().len() > NAME_MAX {
            reply.error(ENAMETOOLONG);
            return;
        }
        if !self.config.overlay.enabled {
            if let Some(parent_node_id) = self.node_id_from_inode(parent) {
                let mkdir_result = if self.kernel_default_permissions && !self.config.track_events {
                    self.core.mkdir_child_by_id_name_with_attr_prevalidated(
                        parent_node_id,
                        name.as_bytes(),
                        mode,
                        req.uid(),
                        req.gid(),
                    )
                } else {
                    let client_pid = self.get_client_pid(req);
                    self.core.mkdir_child_by_id_name_with_attr(
                        &client_pid,
                        parent_node_id,
                        name.as_bytes(),
                        Path::new(""),
                        mode,
                    )
                };

                match mkdir_result {
                    Ok((node_id, attr)) => {
                        let ino = if let Some(parent_path) = self.inode_to_path(parent) {
                            self.record_path_for_node(
                                Self::child_path_bytes(parent_path, name.as_bytes()),
                                node_id,
                            )
                        } else {
                            self.fuse_ino_from_node(node_id)
                        };
                        let kernel_attr = self.cache_inode_attr(ino, &attr);
                        reply.entry_kernel(&self.entry_ttl, &kernel_attr, 0);
                        self.bump_lookup(ino, 1);
                    }
                    Err(FsError::NotFound) => reply.error(ENOENT),
                    Err(FsError::AlreadyExists) => reply.error(EEXIST),
                    Err(FsError::AccessDenied) => reply.error(EACCES),
                    Err(_) => reply.error(EIO),
                }
                return;
            }
        }

        let client_pid = self.get_client_pid(req);

        let Some(parent_path) = self.inode_to_path(parent).map(|p| p.to_vec()) else {
            if self.config.overlay.enabled {
                reply.error(ENOENT);
                return;
            }
            let Some(parent_node_id) = self.node_id_from_inode(parent) else {
                reply.error(ENOENT);
                return;
            };

            let mkdir_result = if self.kernel_default_permissions && !self.config.track_events {
                self.core.mkdir_child_by_id_name_with_attr_prevalidated(
                    parent_node_id,
                    name.as_bytes(),
                    mode,
                    req.uid(),
                    req.gid(),
                )
            } else {
                self.core.mkdir_child_by_id_name_with_attr(
                    &client_pid,
                    parent_node_id,
                    name.as_bytes(),
                    Path::new(""),
                    mode,
                )
            };

            match mkdir_result {
                Ok((node_id, attr)) => {
                    let ino = self.fuse_ino_from_node(node_id);
                    let kernel_attr = self.cache_inode_attr(ino, &attr);
                    reply.entry_kernel(&self.entry_ttl, &kernel_attr, 0);
                    self.bump_lookup(ino, 1);
                }
                Err(FsError::NotFound) => reply.error(ENOENT),
                Err(FsError::AlreadyExists) => reply.error(EEXIST),
                Err(FsError::AccessDenied) => reply.error(EACCES),
                Err(_) => reply.error(EIO),
            }
            return;
        };

        let mut full_path = parent_path.clone();
        if !full_path.ends_with(b"/") {
            full_path.push(b'/');
        }
        full_path.extend_from_slice(name.as_bytes());

        let path = self.path_from_bytes(&full_path);
        let branch_ctx = Self::resolve_branch_context(path);
        let parent_node_id = branch_ctx
            .as_ref()
            .is_none()
            .then(|| self.resolve_parent_node_id(&client_pid, parent, &parent_path))
            .flatten();

        // Route to branch-aware mkdir if path is inside a branch directory
        let mkdir_result: Result<Option<(u64, Attributes)>, FsError> =
            if let Some((branch_id, ref branch_path)) = branch_ctx {
                self.core
                    .mkdir_in_branch(branch_id, &client_pid, branch_path, mode)
                    .map(|()| None)
            } else if let Some(parent_node_id) = parent_node_id {
                if self.kernel_default_permissions
                    && !self.config.overlay.enabled
                    && !self.config.track_events
                {
                    self.core
                        .mkdir_child_by_id_name_with_attr_prevalidated(
                            parent_node_id,
                            name.as_bytes(),
                            mode,
                            req.uid(),
                            req.gid(),
                        )
                        .map(Some)
                } else {
                    let mkdir_path = if !self.config.overlay.enabled && !self.config.track_events {
                        Path::new("")
                    } else {
                        path
                    };
                    self.core
                        .mkdir_child_by_id_name_with_attr(
                            &client_pid,
                            parent_node_id,
                            name.as_bytes(),
                            mkdir_path,
                            mode,
                        )
                        .map(Some)
                }
            } else {
                self.core.mkdir(&client_pid, path, mode).map(|()| None)
            };

        // Get attributes and generate inode for the newly created directory
        match mkdir_result {
            Ok(created_dir) => {
                let (attr, ino) = if let Some((branch_id, ref branch_path)) = branch_ctx {
                    let attr =
                        match self.core.getattr_in_branch(branch_id, &client_pid, branch_path) {
                            Ok(attr) => attr,
                            Err(err) => {
                                reply.error(errno_from_fs_error(&err));
                                return;
                            }
                        };
                    let ino = generate_inode(branch_id, branch_path);
                    self.cache_inode_path(ino, full_path);
                    (attr, ino)
                } else {
                    let (node_id, attr) = if let Some((node_id, attr)) = created_dir {
                        (node_id, attr)
                    } else {
                        let Some(parent_node_id) = parent_node_id else {
                            reply.error(EIO);
                            return;
                        };
                        let node_id = match self
                            .core
                            .resolve_child_id_by_id_name(parent_node_id, name.as_bytes())
                        {
                            Ok(node_id) => node_id,
                            Err(err) => {
                                reply.error(errno_from_fs_error(&err));
                                return;
                            }
                        };
                        let attr = match self.core.getattr_by_id(node_id) {
                            Ok(attr) => attr,
                            Err(err) => {
                                reply.error(errno_from_fs_error(&err));
                                return;
                            }
                        };
                        (node_id, attr)
                    };
                    let ino = self.record_path_for_node(full_path.clone(), node_id);
                    (attr, ino)
                };
                self.cache_inode_attr(ino, &attr);
                let fuse_attr = self.attr_to_fuse(&attr, ino);
                reply.entry(&self.entry_ttl, &fuse_attr, 0);
                self.bump_lookup(ino, 1);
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
        let Some(parent_path) = self.inode_to_path(parent) else {
            if !self.config.overlay.enabled && !self.config.track_events {
                let Some(parent_node_id) = self.node_id_from_inode(parent) else {
                    reply.error(ENOENT);
                    return;
                };
                let client_pid = self.get_client_pid(req);
                match self.core.unlink_child_by_id_name(
                    &client_pid,
                    parent_node_id,
                    name.as_bytes(),
                ) {
                    Ok(()) => reply.ok(),
                    Err(FsError::NotFound) => reply.error(ENOENT),
                    Err(FsError::AccessDenied) => reply.error(EACCES),
                    Err(FsError::IsADirectory) => reply.error(EISDIR),
                    Err(FsError::NotADirectory) => reply.error(ENOTDIR),
                    Err(FsError::InvalidArgument) => reply.error(EINVAL),
                    Err(_) => reply.error(EIO),
                }
                return;
            }
            reply.error(ENOENT);
            return;
        };

        let mut full_path = parent_path.to_vec();
        if !full_path.ends_with(b"/") {
            full_path.push(b'/');
        }
        full_path.extend_from_slice(name.as_bytes());

        let path = self.path_from_bytes(&full_path);
        let client_pid = self.get_client_pid(req);

        // Route to branch-aware unlink if path is inside a branch directory
        let unlink_result =
            if let Some((branch_id, ref branch_path)) = Self::resolve_branch_context(path) {
                self.core.unlink_in_branch(branch_id, &client_pid, branch_path)
            } else {
                self.core.unlink(&client_pid, path)
            };
        match unlink_result {
            Ok(()) => {
                self.purge_by_canonical_path(&full_path, Some(parent), Some(name.as_bytes()));
                reply.ok();
            }
            Err(FsError::NotFound) => {
                reply.error(ENOENT);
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
        let Some(parent_path) = self.inode_to_path(parent) else {
            if !self.config.overlay.enabled && !self.config.track_events {
                let Some(parent_node_id) = self.node_id_from_inode(parent) else {
                    reply.error(ENOENT);
                    return;
                };
                let client_pid = self.get_client_pid(req);
                match self.core.rmdir_child_by_id_name(&client_pid, parent_node_id, name.as_bytes())
                {
                    Ok(()) => reply.ok(),
                    Err(FsError::NotFound) => reply.error(ENOENT),
                    Err(FsError::DirectoryNotEmpty) => reply.error(ENOTEMPTY),
                    Err(FsError::Busy) => reply.error(ENOTEMPTY),
                    Err(FsError::AccessDenied) => reply.error(EACCES),
                    Err(FsError::NotADirectory) => reply.error(ENOTDIR),
                    Err(FsError::InvalidArgument) => reply.error(EINVAL),
                    Err(_) => reply.error(EIO),
                }
                return;
            }
            reply.error(ENOENT);
            return;
        };

        let mut full_path = parent_path.to_vec();
        if !full_path.ends_with(b"/") {
            full_path.push(b'/');
        }
        full_path.extend_from_slice(name.as_bytes());

        let path = self.path_from_bytes(&full_path);
        let client_pid = self.get_client_pid(req);

        // Route to branch-aware rmdir if path is inside a branch directory
        let rmdir_result =
            if let Some((branch_id, ref branch_path)) = Self::resolve_branch_context(path) {
                self.core.rmdir_in_branch(branch_id, &client_pid, branch_path)
            } else {
                self.core.rmdir(&client_pid, path)
            };
        match rmdir_result {
            Ok(()) => {
                self.purge_by_canonical_path(&full_path, Some(parent), Some(name.as_bytes()));
                reply.ok();
            }
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(FsError::DirectoryNotEmpty) => reply.error(ENOTEMPTY),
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

        {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open("/tmp/fuse-debug.log")
            {
                let _ = writeln!(
                    f,
                    "[FUSE rename] parent={} name={:?} (bytes: {:?}) -> newparent={} newname={:?}",
                    parent,
                    name,
                    name.as_bytes(),
                    newparent,
                    newname
                );
                let _ = writeln!(
                    f,
                    "[FUSE rename] old_path={:?} new_path={:?}",
                    String::from_utf8_lossy(&old_path),
                    String::from_utf8_lossy(&new_path)
                );
            }
        }

        match self.branch_rename(&client_pid, old_path_obj, new_path_obj) {
            Ok(()) => {
                self.purge_by_canonical_path(&new_path, Some(newparent), Some(new_name_bytes));

                if let Some(removal) = self.remove_path_mapping(&old_path) {
                    let _inode = self.record_path_for_node(new_path.clone(), removal.node_id);
                }

                self.invalidate_entry(parent, old_name_bytes);
                self.invalidate_entry(newparent, new_name_bytes);
                reply.ok();
            }
            Err(FsError::NotFound) => {
                {
                    use std::io::Write;
                    if let Ok(mut f) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open("/tmp/fuse-debug.log")
                    {
                        let _ = writeln!(
                            f,
                            "[FUSE rename] FAILED with NotFound for old_path={:?}",
                            String::from_utf8_lossy(&old_path)
                        );
                    }
                }
                reply.error(ENOENT);
            }
            Err(FsError::AlreadyExists) => reply.error(EEXIST),
            Err(FsError::AccessDenied) => reply.error(EACCES),
            Err(FsError::NotADirectory) => reply.error(ENOTDIR),
            Err(FsError::IsADirectory) => reply.error(EISDIR),
            Err(FsError::DirectoryNotEmpty) => reply.error(ENOTEMPTY),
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
        match self.branch_symlink(&client_pid, &link.to_string_lossy(), linkpath_obj) {
            Ok(()) => match self.branch_getattr(&client_pid, linkpath_obj) {
                Ok(attr) => {
                    let ino_result = if let Some((branch_id, ref branch_path)) =
                        Self::resolve_branch_context(linkpath_obj)
                    {
                        let ino = generate_inode(branch_id, branch_path);
                        self.cache_inode_path(ino, linkpath.clone());
                        Ok(ino)
                    } else {
                        self.ensure_inode_for_path(&client_pid, &linkpath, linkpath_obj)
                    };
                    match ino_result {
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

        let mut new_path = newparent_path.to_vec();
        if !new_path.ends_with(b"/") {
            new_path.push(b'/');
        }
        new_path.extend_from_slice(newname.as_bytes());

        let old_path = self.path_from_bytes(old_path_bytes);
        let new_path_obj = self.path_from_bytes(&new_path);
        let client_pid = self.get_client_pid(req);

        {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open("/tmp/fuse-debug.log")
            {
                let _ = writeln!(
                    f,
                    "[FUSE link] ino={} old_path_bytes={:?} new_path={:?} newname={:?}",
                    ino,
                    String::from_utf8_lossy(old_path_bytes),
                    String::from_utf8_lossy(&new_path),
                    newname
                );
            }
        }

        match self.branch_link(&client_pid, old_path, new_path_obj) {
            Ok(()) => match self.branch_getattr(&client_pid, new_path_obj) {
                Ok(attr) => {
                    {
                        use std::io::Write;
                        if let Ok(mut f) = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open("/tmp/fuse-debug.log")
                        {
                            let _ = writeln!(
                                f,
                                "[FUSE link] SUCCESS - calling record_hardlink_path({:?}, ino={})",
                                String::from_utf8_lossy(&new_path),
                                ino
                            );
                        }
                    }
                    // Use record_hardlink_path instead of record_path_for_node to avoid
                    // overwriting the inode → path mapping. This is critical for macFUSE
                    // compatibility: see macFUSE issues #409 and #466.
                    self.record_hardlink_path(new_path.clone(), ino);
                    let fuse_attr = self.attr_to_fuse(&attr, ino);
                    reply.entry(&self.entry_ttl, &fuse_attr, 0);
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

        match self.handle_control_ioctl(data) {
            Ok(response_data) => {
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
        let _profile = self.op_profiler.fsync();
        if ino == CONTROL_FILE_INO {
            reply.ok(); // No-op for control file
            return;
        }

        if let Err(errno) = self.wait_for_handle_writes(fh) {
            reply.error(errno);
            return;
        }

        #[cfg(target_os = "linux")]
        if let Some(state) = self.passthrough_handles.get(&fh) {
            if !self.handle_index.contains_key(&fh) {
                let sync_result = if let Some(backing_handle) = state.backing_handle.as_ref() {
                    backing_handle.with_file(|file| {
                        if datasync {
                            file.sync_data()
                        } else {
                            file.sync_all()
                        }
                    })
                } else {
                    Ok(())
                };
                match sync_result {
                    Ok(()) => {
                        self.maybe_refresh_passthrough_metadata(fh);
                        reply.ok();
                    }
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
            let result = if self.kernel_default_permissions {
                self.core.fsync_default_stream_by_node_id_prevalidated(node_id, datasync)
            } else {
                let client_pid = self.get_client_pid(req);
                self.core.fsync_default_stream_by_node_id(&client_pid, node_id, datasync)
            };
            match result {
                Ok(()) => reply.ok(),
                Err(FsError::AccessDenied) => reply.error(EACCES),
                Err(FsError::InvalidArgument) => reply.error(EINVAL),
                Err(FsError::NotFound) => reply.error(ENOENT),
                Err(_) => reply.error(EIO),
            }
            return;
        }

        let client_pid = self.pid_for_handle_or_request(fh, req);
        let handle_id = HandleId(fh);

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
        let _profile = self.op_profiler.flush();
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

        let name_str = name.to_str().unwrap_or("");
        if self.kernel_default_permissions {
            if let Some(node_id) = self.node_id_from_inode(ino) {
                match self.core.xattr_get_by_id(node_id, name_str) {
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
                return;
            }
        }

        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let path = self.path_from_bytes(path_bytes);
        let client_pid = self.get_client_pid(req);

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
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let path = self.path_from_bytes(path_bytes);
        let name_str = name.to_str().unwrap_or("");
        let client_pid = self.get_client_pid(req);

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

        if self.kernel_default_permissions {
            if let Some(node_id) = self.node_id_from_inode(ino) {
                match self.core.xattr_list_by_id(node_id) {
                    Ok(names) => {
                        let mut buffer = Vec::new();
                        for name in &names {
                            buffer.extend_from_slice(name.as_bytes());
                            buffer.push(0);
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
                return;
            }
        }

        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let path = self.path_from_bytes(path_bytes);
        let client_pid = self.get_client_pid(req);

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
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let path = self.path_from_bytes(path_bytes);
        let name_str = name.to_str().unwrap_or("");
        let client_pid = self.get_client_pid(req);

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

            if let Err(errno) = self.wait_for_handle_writes(fh) {
                reply.error(errno);
                return;
            }

            let client_pid = self.get_client_pid(req);
            let handle_id = HandleId(fh);
            match self.core.fallocate(
                &client_pid,
                handle_id,
                fallocate_mode,
                offset as u64,
                length as u64,
            ) {
                Ok(()) => {
                    self.invalidate_inode_attr(ino);
                    reply.ok();
                }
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
        if let Err(errno) = self.wait_for_handle_writes(fh_in) {
            reply.error(errno);
            return;
        }
        if fh_out != fh_in {
            if let Err(errno) = self.wait_for_handle_writes(fh_out) {
                reply.error(errno);
                return;
            }
        }
        let client_pid = self.get_client_pid(req);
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
                self.invalidate_inode_attr(ino_out);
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

        let path = self.path_from_bytes(&canonical_path);
        let client_pid = self.get_client_pid(req);
        let mut metadata_changed = false;

        if let Some(fh_val) = fh {
            if let Err(errno) = self.wait_for_handle_writes(fh_val) {
                reply.error(errno);
                return;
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
                match self.branch_open(&client_pid, path, &opts) {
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
            } else {
                // Route to branch-aware set_mode for branch paths
                let chmod_result = if let Some((branch_id, ref branch_path)) =
                    Self::resolve_branch_context(path)
                {
                    self.core.set_mode_in_branch(branch_id, &client_pid, branch_path, new_mode)
                } else {
                    self.core.fchmodat(&client_pid, path, new_mode, 0)
                };
                if let Err(e) = chmod_result {
                    reply.error(match e {
                        FsError::NotFound => ENOENT,
                        FsError::AccessDenied => EACCES,
                        FsError::OperationNotPermitted => EPERM,
                        _ => EIO,
                    });
                    return;
                }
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
            if let Err(err) = self.branch_getattr(&client_pid, path) {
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
                let client_attr = self.branch_getattr(&client_pid, parent_path);
                let internal_attr = self.branch_getattr(&self.internal_pid, parent_path);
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
                    self.branch_check_path_access(&client_pid, parent_path, false, false, true)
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
            let branch_ctx = Self::resolve_branch_context(path);
            let attempt_chown = |pid: &PID| -> FsResult<()> {
                if let Some(fh_val) = fh {
                    core.fchown(pid, HandleId(fh_val), new_uid, new_gid)
                } else if let Some((branch_id, ref branch_path)) = branch_ctx {
                    core.set_owner_in_branch(branch_id, pid, branch_path, new_uid, new_gid)
                } else {
                    core.fchownat(pid, path, new_uid, new_gid, 0)
                }
            };

            match attempt_chown(&client_pid) {
                Ok(()) => {}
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
            } else {
                // Route to branch-aware utimensat for branch paths.
                // We use utimensat_in_branch (via the core's path resolution) for
                // branch paths so that TimespecData (with UTIME_NOW/UTIME_OMIT
                // semantics) is handled correctly by the VFS.
                let times_result = if let Some((branch_id, ref branch_path)) =
                    Self::resolve_branch_context(path)
                {
                    self.core.utimensat_in_branch(
                        branch_id,
                        &client_pid,
                        branch_path,
                        Some((a_ts, m_ts)),
                    )
                } else {
                    // Always use AT_SYMLINK_NOFOLLOW: the FUSE kernel already
                    // resolved the correct inode (symlink or target) before
                    // calling setattr, so the path we have points directly at
                    // the intended node. Re-following would modify the wrong node.
                    self.core.utimensat(
                        &client_pid,
                        path,
                        Some((a_ts, m_ts)),
                        agentfs_core::platform::AT_SYMLINK_NOFOLLOW,
                    )
                };
                if let Err(e) = times_result {
                    reply.error(match e {
                        FsError::NotFound => ENOENT,
                        FsError::AccessDenied => EACCES,
                        FsError::OperationNotPermitted => EPERM,
                        _ => EIO,
                    });
                    return;
                }
                metadata_changed = true;
            }
        }

        if metadata_changed {
            self.invalidate_inode_attr(ino);
            if let Some((parent_ino, name)) =
                self.resolve_parent_and_name(&canonical_path, None, None)
            {
                self.invalidate_entry(parent_ino, name.as_os_str().as_bytes());
            }
            self.invalidate_inode_metadata(ino);
        }

        // Return updated attributes
        match self.branch_getattr(&client_pid, path) {
            Ok(attr) => {
                self.cache_inode_attr(ino, &attr);
                let fuse_attr = self.attr_to_fuse(&attr, ino);
                reply.attr(&self.attr_ttl, &fuse_attr);
            }
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(_) => reply.error(EIO),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentfs_core::config::BackstoreMode;
    use agentfs_proto::{Request as ControlRequest, Response as ControlResponse};
    #[cfg(unix)]
    use std::os::unix::fs::FileExt;

    #[cfg(target_os = "linux")]
    struct FakeKernelConfig {
        add_capabilities_result: Result<(), u64>,
        set_stack_depth_result: Result<u32, u32>,
        add_capabilities_calls: Vec<u64>,
        set_stack_depth_calls: Vec<u32>,
    }

    #[cfg(target_os = "linux")]
    impl Default for FakeKernelConfig {
        fn default() -> Self {
            Self {
                add_capabilities_result: Ok(()),
                set_stack_depth_result: Ok(0),
                add_capabilities_calls: Vec::new(),
                set_stack_depth_calls: Vec::new(),
            }
        }
    }

    #[cfg(target_os = "linux")]
    impl LinuxPassthroughKernelConfig for FakeKernelConfig {
        fn add_capabilities(&mut self, capabilities: u64) -> Result<(), u64> {
            self.add_capabilities_calls.push(capabilities);
            self.add_capabilities_result
        }

        fn set_max_stack_depth(&mut self, value: u32) -> Result<u32, u32> {
            self.set_stack_depth_calls.push(value);
            self.set_stack_depth_result
        }
    }

    /// Verifies that cache TTL values from FsConfig are correctly propagated
    /// to the AgentFsFuse adapter's attr_ttl, entry_ttl, and negative_ttl fields.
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
    fn client_identity_cache_reuses_matching_identity() {
        let fuse = AgentFsFuse::new(FsConfig::default()).expect("fuse init");
        let registered = PID::new(42);

        fuse.cache_client_identity(42, 1000, 100, registered);

        assert_eq!(fuse.cached_client_identity(42, 1000, 100), Some(registered));
        assert_eq!(fuse.cached_client_identity(42, 1001, 100), None);
        assert_eq!(fuse.cached_client_identity(42, 1000, 101), None);
    }

    #[test]
    fn root_inode_always_maps_to_root_path() {
        let fuse = AgentFsFuse::new(FsConfig::default()).expect("fuse init");
        assert_eq!(fuse.inode_to_path(ROOT_INO), Some(&b"/"[..]));
    }

    #[test]
    fn pathless_regular_file_open_succeeds_when_event_tracking_is_disabled() {
        let tempdir = tempfile::TempDir::new().expect("create hostfs tempdir");
        let mut config = FsConfig::default();
        config.track_events = false;
        config.backstore = BackstoreMode::HostFs {
            root: tempdir.path().join("backstore"),
            prefer_native_snapshots: false,
        };

        let fuse = AgentFsFuse::new(config).expect("fuse init");
        let (root_node_id, _) = fuse
            .core
            .resolve_path_public(&fuse.internal_pid, Path::new("/"))
            .expect("resolve root");
        let (node_id, _) = fuse
            .core
            .create_file_child_by_id_name_no_handle_prevalidated(
                root_node_id,
                b"hot.txt",
                0o644,
                1000,
                1000,
            )
            .expect("create regular file");
        let ino = fuse.fuse_ino_from_node(node_id);
        let options = OpenOptions {
            read: true,
            ..OpenOptions::default()
        };

        assert_eq!(fuse.inode_to_path(ino), None);

        let handle = fuse
            .open_regular_file_by_inode_without_path(&fuse.internal_pid, ino, &options)
            .expect("pathless regular file open");
        fuse.core.close(&fuse.internal_pid, handle).expect("close pathless handle");
    }

    #[test]
    fn pathless_open_rejects_non_regular_nodes() {
        let tempdir = tempfile::TempDir::new().expect("create hostfs tempdir");
        let mut config = FsConfig::default();
        config.track_events = false;
        config.backstore = BackstoreMode::HostFs {
            root: tempdir.path().join("backstore"),
            prefer_native_snapshots: false,
        };

        let fuse = AgentFsFuse::new(config).expect("fuse init");
        let (root_node_id, _) = fuse
            .core
            .resolve_path_public(&fuse.internal_pid, Path::new("/"))
            .expect("resolve root");
        let (node_id, _) = fuse
            .core
            .mkdir_child_by_id_name_with_attr_prevalidated(
                root_node_id,
                b"subdir",
                0o755,
                1000,
                1000,
            )
            .expect("create directory");
        let ino = fuse.fuse_ino_from_node(node_id);
        let options = OpenOptions {
            read: true,
            ..OpenOptions::default()
        };

        assert!(matches!(
            fuse.open_regular_file_by_inode_without_path(&fuse.internal_pid, ino, &options),
            Err(FsError::InvalidArgument)
        ));
    }

    #[test]
    fn ephemeral_create_write_only_handles_skip_flush_without_writeback_cache() {
        let fuse = AgentFsFuse::new(FsConfig::default()).expect("fuse init");
        let options = OpenOptions {
            write: true,
            ..OpenOptions::default()
        };

        assert_eq!(
            fuse.create_open_flags_for_ephemeral_handle(&options),
            FOPEN_NOFLUSH_FLAG
        );
    }

    #[test]
    fn ephemeral_create_handles_keep_flush_when_writeback_cache_is_enabled() {
        let mut config = FsConfig::default();
        config.cache.writeback_cache = true;
        let fuse = AgentFsFuse::new(config).expect("fuse init");
        let options = OpenOptions {
            write: true,
            ..OpenOptions::default()
        };

        assert_eq!(fuse.create_open_flags_for_ephemeral_handle(&options), 0);
    }

    #[test]
    fn ephemeral_create_read_write_handles_do_not_skip_flush() {
        let fuse = AgentFsFuse::new(FsConfig::default()).expect("fuse init");
        let options = OpenOptions {
            read: true,
            write: true,
            ..OpenOptions::default()
        };

        assert_eq!(fuse.create_open_flags_for_ephemeral_handle(&options), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn passthrough_kernel_setup_requests_stack_depth() {
        let mut config = FakeKernelConfig::default();

        let setup = configure_passthrough_kernel(&mut config).expect("passthrough setup");

        assert_eq!(
            setup,
            PassthroughKernelSetup {
                ready: true,
                stack_depth: DESIRED_PASSTHROUGH_STACK_DEPTH,
                stack_depth_clamped: false,
            }
        );
        assert_eq!(config.add_capabilities_calls, vec![FUSE_PASSTHROUGH]);
        assert_eq!(
            config.set_stack_depth_calls,
            vec![DESIRED_PASSTHROUGH_STACK_DEPTH]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn passthrough_kernel_setup_clamps_stack_depth_when_needed() {
        let mut config = FakeKernelConfig {
            set_stack_depth_result: Err(1),
            ..Default::default()
        };

        let setup = configure_passthrough_kernel(&mut config).expect("passthrough setup");

        assert_eq!(
            setup,
            PassthroughKernelSetup {
                ready: true,
                stack_depth: 1,
                stack_depth_clamped: true,
            }
        );
        assert_eq!(config.add_capabilities_calls, vec![FUSE_PASSTHROUGH]);
        assert_eq!(config.set_stack_depth_calls, vec![2, 1]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn passthrough_kernel_setup_stops_on_capability_rejection() {
        let mut config = FakeKernelConfig {
            add_capabilities_result: Err(FUSE_PASSTHROUGH),
            ..Default::default()
        };

        let err = configure_passthrough_kernel(&mut config).expect_err("capability rejection");

        assert_eq!(err, FUSE_PASSTHROUGH);
        assert_eq!(config.add_capabilities_calls, vec![FUSE_PASSTHROUGH]);
        assert!(config.set_stack_depth_calls.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stale_passthrough_metadata_refreshes_size_on_demand() {
        let tempdir = tempfile::TempDir::new().expect("create hostfs tempdir");
        let mut config = FsConfig::default();
        config.backstore = BackstoreMode::HostFs {
            root: tempdir.path().join("backstore"),
            prefer_native_snapshots: false,
        };
        let mut fuse = AgentFsFuse::new(config).expect("fuse init");
        let (root_node_id, _) = fuse
            .core
            .resolve_path_public(&fuse.internal_pid, Path::new("/"))
            .expect("resolve root");
        let (node_id, attr, backing_handle) = fuse
            .core
            .create_passthrough_file_child_by_id_name_no_handle_prevalidated(
                root_node_id,
                b"lazy-refresh.txt",
                0o644,
                1000,
                1000,
            )
            .expect("create passthrough file");
        assert_eq!(attr.len, 0);

        let payload = b"metadata-test\n";
        backing_handle
            .with_file(|file| file.write_all_at(payload, 0))
            .expect("write backing content");

        let ino = fuse.fuse_ino_from_node(node_id);
        fuse.maybe_mark_passthrough_metadata_stale(ino, true, node_id, "");
        assert!(fuse.stale_passthrough_metadata.contains_key(&ino));

        assert!(fuse.refresh_stale_passthrough_metadata(ino).expect("refresh stale metadata"));
        assert!(!fuse.stale_passthrough_metadata.contains_key(&ino));
        assert_eq!(
            fuse.core.getattr_by_id(node_id).expect("getattr by id").len,
            payload.len() as u64
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn empty_inline_file_release_prepares_passthrough_backing() {
        let tempdir = tempfile::TempDir::new().expect("create hostfs tempdir");
        let backstore_root = tempdir.path().join("backstore");
        let mut config = FsConfig::default();
        config.backstore = BackstoreMode::HostFs {
            root: backstore_root.clone(),
            prefer_native_snapshots: false,
        };
        let mut fuse = AgentFsFuse::new(config).expect("fuse init");
        fuse.enable_passthrough = true;
        fuse.passthrough_ready = true;

        let (root_node_id, _) = fuse
            .core
            .resolve_path_public(&fuse.internal_pid, Path::new("/"))
            .expect("resolve root");
        let (node_id, attr) = fuse
            .core
            .create_file_child_by_id_name_no_handle_prevalidated(
                root_node_id,
                b"throughput.bin",
                0o644,
                1000,
                1000,
            )
            .expect("create empty file");
        assert_eq!(attr.len, 0);
        assert_eq!(
            std::fs::read_dir(&backstore_root).expect("read backstore").count(),
            0
        );

        fuse.maybe_prepare_empty_passthrough_backing(fuse.fuse_ino_from_node(node_id));

        assert_eq!(
            std::fs::read_dir(&backstore_root).expect("read backstore").count(),
            1
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nonempty_inline_file_release_skips_passthrough_backing_prematerialization() {
        let tempdir = tempfile::TempDir::new().expect("create hostfs tempdir");
        let backstore_root = tempdir.path().join("backstore");
        let mut config = FsConfig::default();
        config.backstore = BackstoreMode::HostFs {
            root: backstore_root.clone(),
            prefer_native_snapshots: false,
        };
        let mut fuse = AgentFsFuse::new(config).expect("fuse init");
        fuse.enable_passthrough = true;
        fuse.passthrough_ready = true;

        let (root_node_id, _) = fuse
            .core
            .resolve_path_public(&fuse.internal_pid, Path::new("/"))
            .expect("resolve root");
        let (node_id, _) = fuse
            .core
            .create_file_child_by_id_name_no_handle_prevalidated(
                root_node_id,
                b"metadata.txt",
                0o644,
                1000,
                1000,
            )
            .expect("create inline file");
        fuse.core
            .write_default_stream_by_node_id_prevalidated(node_id, 0, b"metadata-test\n")
            .expect("write inline content");
        assert_eq!(
            std::fs::read_dir(&backstore_root).expect("read backstore").count(),
            0
        );

        fuse.maybe_prepare_empty_passthrough_backing(fuse.fuse_ino_from_node(node_id));

        assert_eq!(
            std::fs::read_dir(&backstore_root).expect("read backstore").count(),
            0
        );
    }

    /// Helper to frame SSZ bytes with 4-byte length prefix for control ioctl.
    fn frame_request(ssz_bytes: Vec<u8>) -> Vec<u8> {
        let mut framed = Vec::with_capacity(ssz_bytes.len() + 4);
        framed.extend_from_slice(&(ssz_bytes.len() as u32).to_le_bytes());
        framed.extend_from_slice(&ssz_bytes);
        framed
    }

    /// Helper to extract SSZ payload from framed response (skip 4-byte length prefix).
    fn unframe_response(framed: &[u8]) -> &[u8] {
        assert!(framed.len() >= 4, "framed response too short");
        let len = u32::from_le_bytes([framed[0], framed[1], framed[2], framed[3]]) as usize;
        assert!(framed.len() >= 4 + len, "framed response truncated");
        &framed[4..4 + len]
    }

    /// Verifies that snapshot create and list operations via the control ioctl
    /// interface correctly encode/decode SSZ-framed requests and responses.
    #[test]
    fn control_ioctl_snapshot_roundtrip() {
        let fuse = AgentFsFuse::new(FsConfig::default()).expect("fuse init");

        let create_req = ControlRequest::snapshot_create(Some("snap-one".to_string()), None);
        let framed_req = frame_request(create_req.as_ssz_bytes());
        let framed_resp = fuse.handle_control_ioctl(&framed_req).expect("snapshot create resp");
        let create_resp = unframe_response(&framed_resp);
        match ControlResponse::from_ssz_bytes(create_resp).expect("decode response") {
            ControlResponse::SnapshotCreate(info) => {
                assert!(info.snapshot.name.is_some());
            }
            other => panic!("unexpected response: {:?}", other),
        }

        let list_req = ControlRequest::snapshot_list();
        let framed_list_req = frame_request(list_req.as_ssz_bytes());
        let framed_list_resp =
            fuse.handle_control_ioctl(&framed_list_req).expect("snapshot list resp");
        let list_resp = unframe_response(&framed_list_resp);
        match ControlResponse::from_ssz_bytes(list_resp).expect("decode list") {
            ControlResponse::SnapshotList(entries) => {
                assert_eq!(entries.snapshots.len(), 1);
            }
            other => panic!("unexpected response: {:?}", other),
        }
    }
}
