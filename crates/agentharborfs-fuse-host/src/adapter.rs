// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS FUSE adapter implementation
//!
//! Maps FUSE operations to AgentHarborFS Core calls.
//!
//! # Cross-process read-after-write coherency
//!
//! Parallel build workloads — `cargo`, `ninja`, `just` — race a
//! writer process that produces an object file with a sibling reader
//! that consumes it.  Under the default FUSE setup this race surfaces
//! as flaky `E0463: can't find crate`: the reader's `read(2)` returns
//! zero bytes even though the writer's `write(2)` and `close(2)` have
//! already returned.  The root cause is that the FUSE WRITE reply
//! carries no attributes (no `out_size` field in `fuse_write_out`),
//! so the kernel's cached `inode.size` — captured at CREATE — never
//! advances.  A subsequent `read(2)` from any process whose page
//! cache still trusts the cached size short-circuits to EOF without
//! issuing a single FUSE READ.
//!
//! Two complementary fixes are applied:
//!
//! 1. **`FOPEN_DIRECT_IO`** (per-handle, set via
//!    `CachePolicy::direct_io`).  Every regular-file open replies
//!    with this flag so the kernel bypasses its page cache and
//!    serves every `read(2)` straight from a FUSE READ round-trip.
//!    Closes the size-cache race at the cost of one round-trip per
//!    read.  Always on for daemon-managed mounts.
//!
//! 2. **`FUSE_PASSTHROUGH`** (per-session, negotiated at `init`,
//!    gated by `CachePolicy::enable_passthrough`).  When the kernel
//!    accepts the capability and the open's user-path resolves to a
//!    real backing file (`core.handle_backing_path`), the adapter
//!    asks the kernel to take a backing-fd reference via the
//!    `FUSE_DEV_IOC_BACKING_OPEN` ioctl, and subsequent `read(2)`s
//!    and `write(2)`s on that fd run directly against the backing
//!    file with no userspace round-trip.  Negotiation falls back
//!    gracefully on Linux < 6.9 or `CONFIG_FUSE_PASSTHROUGH=n`.
//!    Per-handle passthrough is a no-op for InMemory backstores —
//!    `handle_backing_path` returns None there — so the default
//!    `enable_passthrough = true` is safe across every backstore.
//!
//! ## Eager Upperization is a passthrough invariant
//!
//! Passthrough writes go *straight to the backing file* with no
//! adapter-mediated stream-rewrite step.  That makes passthrough
//! incompatible with lazy copy-up: a writable open against a
//! `ContentId` still shared with a snapshot or sibling branch would
//! mutate the shared base content directly, breaking CoW isolation
//! for every consumer of that snapshot/branch.
//!
//! The contract is upheld in `agentharborfs_core::vfs::FsCore::open_in_branch`:
//! when the requested open is writable AND the underlying stream
//! shares its `ContentId` with another branch or snapshot, the core
//! clones the content (`storage.clone_cow`) *before* returning the
//! handle.  The handle that reaches `try_passthrough_open` is
//! therefore always bound to a branch-private upper, and the
//! backing path the adapter forwards to the kernel can never alias
//! shared content.  See `vfs.rs` (`eager_upperize_for_write`) for
//! the implementation and the CoW spec for the underlying rule.

#[cfg(not(all(feature = "fuse", any(target_os = "linux", target_os = "macos"))))]
compile_error!("This module requires the 'fuse' feature on Linux or macOS");

#[cfg(target_os = "linux")]
use agentharborfs_core::FallocateMode;
use agentharborfs_core::{
    Attributes, BranchId, FsConfig, FsCore, FsError, HandleId, OpenOptions, ShareMode,
    SpecialNodeKind,
    error::FsResult,
    path_classify::{self, ResolvedPath},
    vfs::PID,
};
use agentharborfs_proto::messages::{StatData, TimespecData};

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
use ssz::{Decode, Encode};
// ahash's no-DoS-resistance HashMap is fine here: every map below is
// keyed by inode / fh / pid / path-bytes from a trusted in-process
// FUSE pipeline; we never ingest adversarial input.  In exchange we
// get a noticeably cheaper hash on the metadata hot path (lookup,
// getattr, open, create) that round-trips through these maps on
// every op.
use ahash::{AHashMap as HashMap, AHashSet as HashSet};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicU32, AtomicU64, Ordering},
};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, error, info, warn};

/// Reserved inode for the root directory "/"
const ROOT_INO: u64 = FUSE_ROOT_ID; // = 1

/// Reserved inode for the /branches container
const BRANCHES_INO: u64 = 2;

/// Reserved inode for the .agentharborfs directory
const AGENTHARBORFS_DIR_INO: u64 = 3;

/// Reserved inode for the .agentharborfs/control file
const CONTROL_FILE_INO: u64 = 4;

/// Base value for dynamically allocated filesystem inodes mapped from AgentHarborFS node IDs.
const FIRST_DYNAMIC_INO: u64 = CONTROL_FILE_INO + 1;

/// Namespace for lazy-overlay entries that exist only in the lower layer.
///
/// These entries have no AgentHarborFS node ID until copy-up, but FUSE still requires
/// a stable inode at LOOKUP/READDIR time. Keep them far above normal node-based
/// inodes and below `u64::MAX - FIRST_DYNAMIC_INO` so existing inode bookkeeping
/// can safely round-trip them through `fuse_ino_from_node`.
const LOWER_ONLY_INO_NAMESPACE: u64 = 1 << 62;
const LOWER_ONLY_INO_MASK: u64 = LOWER_ONLY_INO_NAMESPACE - 1;

/// IOCTL command for AgentHarborFS control operations (matches _IOWR('A','F', 4096))
const AGENTHARBORFS_IOCTL_CMD: u32 = 0xD000_4146;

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

/// Soft upper bound on the per-pid identity cache that `get_client_pid`
/// uses to skip `/proc/<pid>/status` reads on hot FUSE ops.  Sized to
/// comfortably cover the worst observed concurrency (cargo build
/// fan-out, parallel test runners) without retaining entries
/// indefinitely.
const CLIENT_IDENTITY_CACHE_CAPACITY: usize = 64;

/// FUSE capability bit for writeback caching (ABI 7.23+).
const FUSE_WRITEBACK_CACHE_FLAG: u64 = 1 << 16;

/// M4: Classifies FUSE mount paths to support the Branch Directory Architecture.
// Path classification and inode generation are shared with FSKit via agentharborfs_core::path_classify.
// Local aliases for convenience:
fn resolve_fuse_path(path: &Path) -> ResolvedPath {
    path_classify::resolve_branch_path(path)
}

fn generate_inode(branch_id: BranchId, path: &Path, node_id: u64) -> u64 {
    path_classify::generate_inode(branch_id, path, node_id)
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
                    target: "agentharborfs::fuse",
                    "failed to acquire notifier slot lock; cache invalidations disabled"
                );
            }
        } else {
            warn!(
                target: "agentharborfs::fuse",
                "filesystem dropped before notifier could be installed"
            );
        }
    }
}

// Linux-only passthrough handle (requires abi-7-40 feature for BackingId)
#[cfg(target_os = "linux")]
struct PassthroughHandle {
    /// Shared with `passthrough_inode_backings[ino]`.  Reference-counted so
    /// concurrent opens of the *same* inode share one backing entry —
    /// `fuse_inode_uncached_io_start` returns `-EBUSY` (which surfaces as
    /// `openat(2) = -EIO`) when a second passthrough open arrives for an
    /// inode that already has a *different* backing registered.  Reusing
    /// the existing backing across opens sidesteps that race entirely;
    /// the kernel-side `struct fuse_backing` only goes away when the
    /// last handle is `RELEASE`d (BackingId Drop issues
    /// `FUSE_DEV_IOC_BACKING_CLOSE`).
    backing: Arc<BackingId>,
    writable: bool,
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

/// Per-op latency counter for the optional FUSE op profiler.  Updated
/// from `OpProfileGuard::drop` so handlers don't need to plumb timing
/// through their early-return paths — the guard records on scope exit.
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
        serde_json::json!({
            "count": count,
            "total_ms": total_nanos as f64 / 1_000_000.0,
            "avg_us": avg_micros,
        })
    }
}

/// RAII guard returned by `OpProfiler::<op>()`.  Records the elapsed
/// time into the corresponding counter on drop.  Handlers bind it to
/// `let _profile = ...;` at function entry; the borrow ends on
/// function return (covering every early-return branch).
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

/// Optional per-op latency profiler.  Enabled by setting
/// `AGENTHARBORFS_FUSE_PROFILE_OPS_FILE=<path>` in the daemon's environment;
/// on drop, the adapter writes a JSON snapshot (count / total_ms /
/// avg_us per op) to that path.  When the env var is unset every
/// `<op>()` call returns `None` and instrumentation is a no-op.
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
            output_path: std::env::var_os("AGENTHARBORFS_FUSE_PROFILE_OPS_FILE").map(PathBuf::from),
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

    fn enabled(&self) -> bool {
        self.output_path.is_some()
    }

    fn start(counter: &Arc<OpProfileCounter>, enabled: bool) -> Option<OpProfileGuard> {
        enabled.then(|| OpProfileGuard::new(Arc::clone(counter)))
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
        let value = serde_json::json!({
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

/// Cache entry for the per-PID identity lookup in `get_client_pid`.
/// Re-keying on (uid, gid) lets us detect a PID reused by a new
/// process with different credentials: the entry won't match and the
/// slow path runs again, registering the new identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CachedClientIdentity {
    pid: PID,
    uid: u32,
    gid: u32,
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
            target: "agentharborfs::write",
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

/// AgentHarborFS FUSE filesystem adapter
pub struct AgentHarborFsFuse {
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
    inodes: HashMap<u64, Vec<u8>>, // inode -> canonical path
    /// Reverse mapping from path to inode
    paths: HashMap<Vec<u8>, u64>, // path -> inode
    /// Open handles tracked per inode for fh-less operations
    inode_handles: HashMap<u64, HashSet<u64>>,
    /// Map handle IDs to (inode, owning pid)
    handle_index: HashMap<u64, (u64, u32)>,
    /// If true, force DIRECT_IO on opened files to bypass the kernel page cache
    force_direct_io: bool,
    /// Whether to attempt Linux passthrough fast-path (Linux only)
    #[cfg(target_os = "linux")]
    enable_passthrough: bool,
    /// True when kernel accepted the passthrough capability (Linux only)
    #[cfg(target_os = "linux")]
    passthrough_ready: bool,
    /// Active passthrough handles, keyed by FUSE file handle (Linux only)
    #[cfg(target_os = "linux")]
    passthrough_handles: HashMap<u64, PassthroughHandle>,
    /// Per-inode shared backing entries.  Multiple `passthrough_handles`
    /// for the same inode share one `Arc<BackingId>` from this map.  See
    /// the comment on `PassthroughHandle::backing` for why.
    #[cfg(target_os = "linux")]
    passthrough_inode_backings: HashMap<u64, Arc<BackingId>>,
    #[cfg(target_os = "linux")]
    passthrough_metrics: PassthroughMetrics,
    /// Optional per-op latency profiler.  Enabled at construction by
    /// `AGENTHARBORFS_FUSE_PROFILE_OPS_FILE=<path>`; otherwise inert.
    op_profiler: OpProfiler,
    /// Whether to emit per-write latency tracing
    trace_writes: bool,
    /// Number of in-flight write requests (only tracked when tracing enabled)
    inflight_writes: Arc<AtomicU64>,
    /// Max observed concurrent write depth
    max_write_depth: Arc<AtomicU64>,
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
    /// Per-pid cache mapping `(client_pid, uid, gid)` → registered
    /// AgentHarborFS `PID`.  Populated only for real PIDs whose groups we
    /// successfully resolved from `/proc/<pid>/status`; synthetic pid=0
    /// requests and `/proc`-read failures are not cached so they pick
    /// up fresh group memberships on retry.  Bypassing this cache on
    /// the FUSE hot path saves a `/proc` read + `register_process_identity`
    /// per op for repeat callers.
    client_identity_cache: Mutex<HashMap<u32, CachedClientIdentity>>,
    /// Atomic single-slot shortcut over `client_identity_cache` for
    /// the rapid-fire-same-client pattern (e.g. a single rustc emitting
    /// thousands of getattrs back-to-back).  Pid is published last
    /// (Release) and read first (Acquire); a reader that observes the
    /// published pid is guaranteed to see the matching uid/gid/eff_pid.
    last_client_pid: AtomicU32,
    last_client_uid: AtomicU32,
    last_client_gid: AtomicU32,
    last_client_effective_pid: AtomicU32,
}

impl AgentHarborFsFuse {
    /// Create a new FUSE adapter with the given configuration
    pub fn new(config: FsConfig) -> FsResult<Self> {
        let core = Arc::new(FsCore::new(config.clone())?);
        Self::with_core(core, config)
    }

    /// A FUSE adapter serving an existing core, which other transports of
    /// the same process also serve: one owner serves every transport of a
    /// store (`AgentHarborFS-Persistence.md` § Ownership). `config` is the
    /// configuration `core` was made with.
    pub fn with_core(core: Arc<FsCore>, config: FsConfig) -> FsResult<Self> {
        info!(
            target = "agentharborfs::fuse",
            default_uid = config.security.default_uid,
            default_gid = config.security.default_gid,
            "mount default owner"
        );
        info!(
            target = "agentharborfs::fuse",
            enforce_posix_permissions = config.security.enforce_posix_permissions,
            root_bypass_permissions = config.security.root_bypass_permissions,
            "security policy"
        );
        // Direct-IO opts: respect both the config flag (set via
        // `FsConfig`/JSON by the daemon or test harnesses) and the env-var
        // override.  When either is on, every regular-file OPEN replies
        // with `FOPEN_DIRECT_IO` so the kernel bypasses its page cache,
        // which is currently the most reliable workaround for the
        // FUSE-protocol gap where WRITE replies don't update the kernel's
        // cached `inode.size`.  See project memory under cargo E0463 on
        // AgentHarborFS-FUSE bench for the full investigation.
        let force_direct_io = config.cache.direct_io
            || std::env::var("AGENTHARBORFS_FUSE_DIRECT_IO")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
        let host_pid = std::process::id();
        let internal_pid = core.register_process_identity(host_pid, 0, 0, &[0]);
        let root_owner = FsCore::with_vfs_paths(|| {
            core.set_owner(
                &internal_pid,
                Path::new("/"),
                config.security.default_uid,
                config.security.default_gid,
            )
            .and_then(|()| core.getattr(&internal_pid, Path::new("/")))
        });
        match root_owner {
            Err(err) => warn!(
                target: "agentharborfs::fuse",
                ?err,
                "failed to set root directory owner"
            ),
            Ok(attrs) => info!(
                target = "agentharborfs::fuse",
                root_uid = attrs.uid,
                root_gid = attrs.gid,
                "root owner after init"
            ),
        }
        let mut inodes = HashMap::new();
        let mut paths = HashMap::new();

        // Pre-populate special inodes
        inodes.insert(FUSE_ROOT_ID, b"/".to_vec());
        paths.insert(b"/".to_vec(), FUSE_ROOT_ID);
        inodes.insert(AGENTHARBORFS_DIR_INO, b"/.agentharborfs".to_vec());
        paths.insert(b"/.agentharborfs".to_vec(), AGENTHARBORFS_DIR_INO);
        inodes.insert(CONTROL_FILE_INO, b"/.agentharborfs/control".to_vec());
        paths.insert(b"/.agentharborfs/control".to_vec(), CONTROL_FILE_INO);

        let attr_ttl = Duration::from_millis(config.cache.attr_ttl_ms as u64);
        let entry_ttl = Duration::from_millis(config.cache.entry_ttl_ms as u64);
        let negative_ttl = Duration::from_millis(config.cache.negative_ttl_ms as u64);
        let trace_writes = std::env::var("AGENTHARBORFS_FUSE_TRACE_WRITES")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        // Passthrough is controlled by the FsConfig the daemon writes for
        // us; `AGENTHARBORFS_FUSE_PASSTHROUGH=0` is an explicit kill switch for
        // ad-hoc runs where the user wants to bypass the negotiation
        // entirely (e.g. when reproducing a non-passthrough code path).
        // Anything else — unset, `1`, `true` — leaves the config in
        // charge.
        #[cfg(target_os = "linux")]
        let enable_passthrough = {
            let kill_switch = std::env::var("AGENTHARBORFS_FUSE_PASSTHROUGH")
                .map(|v| v == "0" || v.eq_ignore_ascii_case("false"))
                .unwrap_or(false);
            config.cache.enable_passthrough && !kill_switch
        };

        let inflight_writes = Arc::new(AtomicU64::new(0));
        let max_write_depth = Arc::new(AtomicU64::new(0));
        let notifier_slot = Arc::new(Mutex::new(None));

        // Get the process UID/GID to use for control file ownership.
        // When the FUSE host runs as the user (not root), this ensures the control file
        // is accessible to the user without requiring --allow-other.
        let process_uid = unsafe { libc::getuid() };
        let process_gid = unsafe { libc::getgid() };
        debug!(
            target: "agentharborfs::fuse",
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
            inode_handles: HashMap::new(),
            handle_index: HashMap::new(),
            force_direct_io,
            #[cfg(target_os = "linux")]
            enable_passthrough,
            #[cfg(target_os = "linux")]
            passthrough_ready: false,
            #[cfg(target_os = "linux")]
            passthrough_handles: HashMap::new(),
            #[cfg(target_os = "linux")]
            passthrough_inode_backings: HashMap::new(),
            #[cfg(target_os = "linux")]
            passthrough_metrics: PassthroughMetrics::default(),
            op_profiler: OpProfiler::from_env(),
            trace_writes,
            inflight_writes,
            max_write_depth,
            notifier_slot,
            lookup_refcounts: HashMap::new(),
            tombstoned_inodes: HashSet::new(),
            pseudo_pid_counter: AtomicU32::new(0),
            pseudo_pid_map: Mutex::new(HashMap::new()),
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

    /// Whether the kernel must not cache `attr`, or a name bound to it.
    ///
    /// A branch inode is derived from the path as well as the core's node
    /// (`generate_inode`), so the names of a hard link are distinct kernel
    /// inodes of one node, and a change through one name (a write, a
    /// truncate, `chmod`) updates only that inode's cached size, times and
    /// mode: the other name keeps reporting what it cached, for up to the
    /// attribute TTL, and a reader sized by it (`tail`, `mmap`) reads stale
    /// content (link(2): both names "refer to the same file",
    /// <https://man7.org/linux/man-pages/man2/link.2.html>; issue
    /// 2026-11-21 "over the FUSE branch view a write through a new hard
    /// link to a baseline file is not seen through its other name"). The
    /// core holds one node for every name, so a regular file with more
    /// than one link is never cached: each stat and open asks the core.
    /// Invalidating the other names' inodes instead would need a node to
    /// inode index and `notify_inval_inode` traffic, which races passthrough
    /// opens (see `maybe_refresh_passthrough_metadata`); hard-linked files
    /// are rare enough that the extra round trips cost nothing measurable.
    fn attr_is_uncacheable(attr: &FileAttr) -> bool {
        attr.kind == FileType::RegularFile && attr.nlink > 1
    }

    /// The attribute TTL to reply with for `attr`; see
    /// [`Self::attr_is_uncacheable`].
    fn attr_ttl_for(&self, attr: &FileAttr) -> Duration {
        if Self::attr_is_uncacheable(attr) {
            Duration::ZERO
        } else {
            self.attr_ttl
        }
    }

    /// The entry TTL to reply with for a name bound to `attr`: an entry
    /// reply carries the attributes too, under the same TTL. See
    /// [`Self::attr_is_uncacheable`].
    fn entry_ttl_for(&self, attr: &FileAttr) -> Duration {
        if Self::attr_is_uncacheable(attr) {
            Duration::ZERO
        } else {
            self.entry_ttl
        }
    }

    fn invalidate_inode_metadata(&self, ino: u64) {
        if matches!(ino, FUSE_ROOT_ID | AGENTHARBORFS_DIR_INO | CONTROL_FILE_INO) {
            return;
        }
        let path_hint =
            self.inode_to_path(ino).map(|bytes| self.path_from_bytes(bytes).to_path_buf());
        self.spawn_notifier_task(move |notifier| {
            if let Err(err) = notifier.inval_inode(ino, 0, 0) {
                warn!(
                    target: "agentharborfs::fuse",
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
            if let Err(err) = thread::Builder::new()
                .name("agentharborfs-fuse-inval".into())
                .spawn(move || task(notifier))
            {
                warn!(
                    target: "agentharborfs::fuse",
                    ?err,
                    "failed to spawn notifier task"
                );
            }
        }
    }

    /// Get the path for a given inode
    fn inode_to_path(&self, ino: u64) -> Option<&[u8]> {
        self.inodes.get(&ino).map(|p| p.as_slice())
    }

    /// Resolve a FUSE path to its branch context, if any.
    ///
    /// Returns `Some((branch_id, branch_path))` when the path is inside a branch
    /// directory (e.g., `/branches/<16-hex>/path/to/file`), or `None` for paths
    /// outside the branch namespace (root, `.agentharborfs`, or non-branch paths).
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

    /// The inode for a name `mknod` just made: a branch path gets the
    /// branch-scoped inode `create` and `mkdir` give it, any other path the
    /// regular one.
    fn mknod_inode(
        &mut self,
        pid: &PID,
        full_path: &[u8],
        path: &Path,
        branch_ctx: &Option<(BranchId, PathBuf)>,
    ) -> FsResult<u64> {
        let Some((branch_id, branch_path)) = branch_ctx else {
            return self.ensure_inode_for_path(pid, full_path, path);
        };
        let node_id = self
            .core
            .resolve_path_in_branch_public(*branch_id, pid, branch_path)
            .map(|(nid, _)| nid)
            .unwrap_or(0);
        let ino = generate_inode(*branch_id, branch_path, node_id);
        self.inodes.insert(ino, full_path.to_vec());
        self.paths.insert(full_path.to_vec(), ino);
        Ok(ino)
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
        if delta == 0 || !Self::track_lookups_for(ino) {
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
        ino != ROOT_INO
            && ino != BRANCHES_INO
            && ino != AGENTHARBORFS_DIR_INO
            && ino != CONTROL_FILE_INO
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
            self.paths.get(&parent_bytes).copied()
        }?;

        Some((parent_ino, OsString::from_vec(name_bytes)))
    }

    fn invalidate_entry(&self, parent_ino: u64, name_bytes: &[u8]) {
        let name_os = OsString::from_vec(name_bytes.to_vec());
        self.spawn_notifier_task(move |notifier| {
            if let Err(err) = notifier.inval_entry(parent_ino, &name_os) {
                warn!(
                    target: "agentharborfs::fuse",
                    parent = parent_ino,
                    name = %name_os.to_string_lossy(),
                    %err,
                    "failed to invalidate entry"
                );
            }
        });
    }

    /// Gets the AgentHarborFS PID for the client process making the request.
    /// This registers the process with its correct UID/GID if not seen before.
    ///
    /// On the FUSE hot path this hits the per-pid identity cache (and
    /// the atomic single-slot fast path for the rapid-fire-same-client
    /// pattern), so a repeat caller skips both `/proc/<pid>/status` and
    /// `register_process_identity`.  Cache misses run the full slow
    /// path and, if the groups were resolved from `/proc`, populate the
    /// cache for next time.
    fn get_client_pid(&self, req: &Request) -> PID {
        let client_pid = req.pid();
        let client_uid = req.uid();
        let client_gid = req.gid();
        let metadata_debug_enabled =
            tracing::enabled!(target: "agentharborfs::metadata", tracing::Level::DEBUG);
        if client_pid != 0 {
            if let Some(cached_pid) =
                self.cached_client_identity(client_pid, client_uid, client_gid)
            {
                if metadata_debug_enabled {
                    debug!(
                        target: "agentharborfs::metadata",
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
                target: "agentharborfs::metadata",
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

    /// Fast path for `get_client_pid`.  Returns the cached PID if both
    /// the atomic single-slot and the per-pid map agree on the
    /// `(pid, uid, gid)` triple.  A reader that observes the published
    /// `last_client_pid` is guaranteed (by the Release ordering in
    /// `cache_client_identity`) to also see the matching uid / gid /
    /// effective_pid.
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

    /// Slow-path side of `get_client_pid`.  Stores the just-registered
    /// identity in both the per-pid map and the atomic single-slot
    /// cache.  The pid is written last (Release) so concurrent readers
    /// of the single-slot path never observe a torn tuple — they
    /// either see the old fully-consistent state or the new one.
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

        // Publish pid last so a matching-pid read on the atomic fast
        // path also observes the matching uid/gid/effective_pid.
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
            debug!(
                target: "agentharborfs::permissions",
                event = "synthetic_pid_groups_diverge",
                uid = existing_uid,
                gid = existing_gid,
                previous_groups_hash = format_args!("{:016x}", seen_hash),
                new_groups_hash = format_args!("{:016x}", groups_hash),
                previous_pid = seen_pid
            );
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

    /// Returns `(groups, resolved_from_proc)`.  The bool is false when
    /// `/proc/<pid>/status` couldn't be read — callers use that to
    /// decide whether the identity is safe to cache: an unresolved
    /// process may have a different group set on its next op.
    fn load_process_groups(pid: u32, primary_gid: u32) -> (Vec<u32>, bool) {
        let status_path = format!("/proc/{pid}/status");
        let (mut groups, resolved_from_proc) = match std::fs::read_to_string(&status_path) {
            Ok(contents) => {
                let parsed = contents
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("Groups:").map(|rest| {
                            rest.split_whitespace()
                                .filter_map(|g| g.parse::<u32>().ok())
                                .collect::<Vec<_>>()
                        })
                    })
                    .unwrap_or_default();
                (parsed, true)
            }
            Err(err) => {
                warn!(
                    target: "agentharborfs::fuse",
                    pid,
                    %status_path,
                    %err,
                    "failed to read supplementary groups; falling back to primary gid"
                );
                (Vec::new(), false)
            }
        };
        debug!(
            target: "agentharborfs::metadata",
            pid,
            primary_gid = primary_gid,
            groups = ?groups,
            "resolved process groups"
        );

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
            Err(FsError::NotFound) if self.core.lower_layer_provides(pid, logical_path) => {
                Ok(self.record_lower_only_path(canonical_path.to_vec(), logical_path))
            }
            Err(err) => Err(err),
        }
    }

    fn record_lower_only_path(&mut self, path: Vec<u8>, logical_path: &Path) -> u64 {
        let base = generate_inode(BranchId::DEFAULT, logical_path, 0) & LOWER_ONLY_INO_MASK;
        let mut inode = LOWER_ONLY_INO_NAMESPACE | base;
        loop {
            match self.inodes.get(&inode) {
                Some(existing) if existing != &path => {
                    let next = (inode & LOWER_ONLY_INO_MASK).wrapping_add(1) & LOWER_ONLY_INO_MASK;
                    inode = LOWER_ONLY_INO_NAMESPACE | next;
                }
                _ => break,
            }
        }
        self.paths.insert(path.clone(), inode);
        self.inodes.insert(inode, path);
        self.clear_tombstone(inode);
        inode
    }

    fn root_directory_entries(&mut self, pid: &PID) -> FsResult<Vec<(u64, FileType, OsString)>> {
        let mut result = vec![
            (
                BRANCHES_INO,
                FileType::Directory,
                OsString::from("branches"),
            ),
            (
                AGENTHARBORFS_DIR_INO,
                FileType::Directory,
                OsString::from(".agentharborfs"),
            ),
        ];

        let handle = self.core.opendir(pid, Path::new("/"))?;
        let mut entries = Vec::new();
        let read_result = loop {
            match self.core.readdir(pid, handle) {
                Ok(Some(entry)) => entries.push(entry),
                Ok(None) => break Ok(()),
                Err(err) => break Err(err),
            }
        };
        let close_result = self.core.closedir(pid, handle);
        read_result?;
        close_result?;

        for entry in entries {
            if entry.name == "branches" || entry.name == ".agentharborfs" {
                continue;
            }
            let logical_path = Path::new("/").join(&entry.name);
            let canonical_path = logical_path.as_os_str().as_bytes().to_vec();
            let inode = self.ensure_inode_for_path(pid, &canonical_path, &logical_path)?;
            let file_type = if entry.is_dir {
                FileType::Directory
            } else if entry.is_symlink {
                FileType::Symlink
            } else {
                FileType::RegularFile
            };
            result.push((inode, file_type, OsString::from(entry.name)));
        }
        Ok(result)
    }

    /// Associate a path with a node, preserving canonical mapping.
    fn record_path_for_node(&mut self, path: Vec<u8>, node_id: u64) -> u64 {
        let inode = self.fuse_ino_from_node(node_id);
        self.paths.insert(path.clone(), inode);
        self.inodes.insert(inode, path);
        self.clear_tombstone(inode);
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
        self.paths.insert(path, inode);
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
            target: "agentharborfs::write",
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

    fn ensure_upper_parent_dirs(&mut self, pid: &PID, path: &Path) -> FsResult<()> {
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
            self.inodes.get(&inode).map(|p| p.as_slice() == path).unwrap_or(false);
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

    fn move_descendant_path_mappings(&mut self, old_parent: &[u8], new_parent: &[u8]) {
        let mut old_prefix = old_parent.to_vec();
        if !old_prefix.ends_with(b"/") {
            old_prefix.push(b'/');
        }
        let mut new_prefix = new_parent.to_vec();
        if !new_prefix.ends_with(b"/") {
            new_prefix.push(b'/');
        }

        let remaps: Vec<_> = self
            .paths
            .iter()
            .filter_map(|(path, &inode)| {
                let suffix = path.strip_prefix(old_prefix.as_slice())?;
                let mut new_path = Vec::with_capacity(new_prefix.len() + suffix.len());
                new_path.extend_from_slice(&new_prefix);
                new_path.extend_from_slice(suffix);
                let was_canonical =
                    self.inodes.get(&inode).map(|p| p.as_slice() == path).unwrap_or(false);
                Some((path.clone(), new_path, inode, was_canonical))
            })
            .collect();

        for (old_path, _, _, _) in &remaps {
            self.paths.remove(old_path);
        }
        for (_, new_path, inode, was_canonical) in remaps {
            self.paths.insert(new_path.clone(), inode);
            if was_canonical {
                self.inodes.insert(inode, new_path);
            }
            self.clear_tombstone(inode);
        }
    }

    fn record_successful_rename(
        &mut self,
        pid: &PID,
        old_path: &[u8],
        new_path: &[u8],
        new_path_obj: &Path,
    ) {
        if let Some(removal) = self.remove_path_mapping(old_path) {
            self.record_path_for_node(new_path.to_vec(), removal.node_id);
        } else if let Ok((node_id, _)) = self.core.resolve_path_public(pid, new_path_obj) {
            // Under concurrent load the kernel can issue FORGET for the source
            // dentry before the rename reply refreshes our path cache.  The
            // core rename has already succeeded, so re-resolve the destination
            // and restore the inode->path mapping that subsequent dcache hits
            // need for child lookups and opens.
            self.record_path_for_node(new_path.to_vec(), node_id);
        }

        self.move_descendant_path_mappings(old_path, new_path);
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
                target: "agentharborfs::fuse",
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
                        target: "agentharborfs::fuse",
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
                            target: "agentharborfs::fuse",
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
    }

    fn handle_for_inode(&self, ino: u64) -> Option<(u64, PID)> {
        self.inode_handles
            .get(&ino)
            .and_then(|handles| handles.iter().next())
            .and_then(|fh| self.handle_index.get(fh).map(|(_, pid)| (*fh, PID::new(*pid))))
    }

    fn forget_inode(&mut self, inode: u64) {
        if inode == FUSE_ROOT_ID || inode == AGENTHARBORFS_DIR_INO || inode == CONTROL_FILE_INO {
            return;
        }

        self.lookup_refcounts.remove(&inode);
        self.tombstoned_inodes.remove(&inode);

        if let Some(handles) = self.inode_handles.remove(&inode) {
            for fh in handles {
                self.handle_index.remove(&fh);
            }
        }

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
            // Virtual directories (the root `/`, `/branches/`, each
            // `/branches/<id>/` root, and `/.agentharborfs/`) follow the
            // FsConfig's chosen ownership rather than the FUSE host
            // process's identity.  Using `process_uid`/`process_gid`
            // here previously caused the daemon-spawned host (running as
            // root or as the daemon-drop-target uid) to report virtual
            // dirs as owned by the *host process*, which doesn't match
            // the rest of the mount's ownership and breaks
            // `mkdir`/`creat` under the kernel's `DefaultPermissions`
            // check when the calling process's uid differs from the
            // host's.
            uid: self.config.security.default_uid,
            gid: self.config.security.default_gid,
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
                agentharborfs_core::SpecialNodeKind::Fifo => (FileType::NamedPipe, 0),
                agentharborfs_core::SpecialNodeKind::CharDevice { dev } => {
                    (FileType::CharDevice, (*dev).try_into().unwrap_or(u32::MAX))
                }
                agentharborfs_core::SpecialNodeKind::BlockDevice { dev } => {
                    (FileType::BlockDevice, (*dev).try_into().unwrap_or(u32::MAX))
                }
                agentharborfs_core::SpecialNodeKind::Socket => (FileType::Socket, 0),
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

    fn open_flags(&self) -> u32 {
        if self.force_direct_io {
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
    fn passthrough_writable(&self, fh: u64) -> bool {
        self.passthrough_handles.get(&fh).map(|state| state.writable).unwrap_or(false)
    }

    #[cfg(not(target_os = "linux"))]
    #[allow(dead_code)] // Stub to maintain API parity with Linux
    fn passthrough_writable(&self, _fh: u64) -> bool {
        false
    }

    #[cfg(target_os = "linux")]
    fn log_passthrough_stats(&self) {
        if !self.enable_passthrough {
            return;
        }
        let snapshot = self.passthrough_metrics.snapshot();
        info!(
            target: "agentharborfs::fuse",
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
    fn maybe_refresh_passthrough_metadata(&self, ino: u64, fh: u64) {
        if !self.passthrough_writable(fh) {
            return;
        }
        if let Err(err) = self.core.refresh_backing_len(HandleId(fh)) {
            warn!(
                target: "agentharborfs::fuse",
                fh,
                ?err,
                "failed to refresh metadata for passthrough handle"
            );
        }
        // Intentionally NOT calling `invalidate_inode_metadata(ino)` here.
        //
        // History: an earlier version of this method issued an async
        // `notify_inval_inode` after every passthrough RELEASE, on the
        // theory that passthrough writes bypass `fn write` and so the
        // kernel's cached attrs go stale.  In practice that inval was
        // *itself* tripping the cross-process EIO race documented in
        // `docs/contributors/how-to-debug-fuse-passthrough.md`:
        // - Pre-removal: ~100 % of `daemon_passthrough_tests` stress
        //   runs failed, with EIOs from `openat(2)` clustered at low
        //   iterations (i3–i17).
        // - Post-removal: ~20 % of runs fail at *high* iterations
        //   (i39+) only, suggesting the residual flake is a different
        //   bug at much higher load.
        // strace traces showed the EIO surfacing at `openat(2)` (not
        // at read), implying the kernel was marking the inode bad
        // during the open dispatch — and the only thing differing
        // between the failing/passing window was the burst of
        // `notify_inval_inode` traffic from this hook.  Removing it
        // does not regress cross-process size visibility because
        // `getattr_in_branch` now does a fresh `fs::metadata` on the
        // backing file before returning attrs (see
        // `refresh_node_backing_size_if_passthrough`).
        let _ = ino;
    }

    #[cfg(not(target_os = "linux"))]
    #[allow(dead_code)] // Stub to maintain API parity with Linux
    fn maybe_refresh_passthrough_metadata(&self, _ino: u64, _fh: u64) {
        // Passthrough not supported on macOS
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
                target: "agentharborfs::fuse",
                ino,
                fh = handle_id.0,
                path = %user_path.display(),
                reason = "not_ready",
                "passthrough disabled or unsupported"
            );
            self.passthrough_metrics.record_not_ready();
            return Err(reply);
        }

        let requires_data_path = options.read || options.write || options.append;
        if !requires_data_path {
            debug!(
                target: "agentharborfs::fuse",
                ino,
                fh = handle_id.0,
                path = %user_path.display(),
                reason = "metadata_only",
                "passthrough skipped (metadata access)"
            );
            return Err(reply);
        }

        // Ask the storage backend for a passthrough-capable fd.  For
        // read-only opens the backend may return a `Shared` handle
        // from its LRU handle cache, skipping a per-OPEN `open(2)`
        // syscall; write-intent and append opens always get a fresh
        // `Owned` fd.
        let file = match self.core.open_passthrough_backing_file(handle_id, options) {
            Ok(f) => f,
            Err(FsError::Unsupported) => {
                // Backend doesn't store content as files (e.g. in-memory
                // backstore) — passthrough not applicable here.
                debug!(
                    target: "agentharborfs::fuse",
                    ino,
                    fh = handle_id.0,
                    path = %user_path.display(),
                    reason = "missing_content",
                    "passthrough skipped (no backing file path)"
                );
                self.passthrough_metrics.record_missing_path();
                return Err(reply);
            }
            Err(err) => {
                debug!(
                    target: "agentharborfs::fuse",
                    ino,
                    fh = handle_id.0,
                    path = %user_path.display(),
                    ?err,
                    reason = "open_failed",
                    "passthrough backing open failed"
                );
                self.passthrough_metrics.record_open_failed();
                return Err(reply);
            }
        };

        // Reuse the existing per-inode backing if one is already registered.
        // The kernel's `fuse_inode_uncached_io_start` rejects a second
        // passthrough open with a *different* backing for the same inode
        // (-EBUSY -> surfaces as `openat(2) = -EIO`).  By sharing one
        // `Arc<BackingId>` across concurrent passthrough opens of the
        // same inode we avoid that race entirely; the kernel sees the
        // same `backing_id` on every reply and the per-inode check passes.
        let backing_arc: Arc<BackingId> = if let Some(existing) =
            self.passthrough_inode_backings.get(&ino)
        {
            Arc::clone(existing)
        } else {
            let backing_id = match file.with_file(|f| reply.open_backing(f)) {
                Ok(id) => id,
                Err(err) => {
                    debug!(
                        target: "agentharborfs::fuse",
                        ino,
                        fh = handle_id.0,
                        path = %user_path.display(),
                        %err,
                        reason = "ioctl_failed",
                        "open_backing ioctl failed"
                    );
                    self.passthrough_metrics.record_ioctl_failed();
                    warn!(
                        target: "agentharborfs::fuse",
                        fh = handle_id.0,
                        %err,
                        "open_backing ioctl failed"
                    );
                    if matches!(err.raw_os_error(), Some(libc::EPERM) | Some(libc::EACCES)) {
                        self.passthrough_ready = false;
                        warn!(
                            target: "agentharborfs::fuse",
                            "Passthrough disabled after permission error (requires CAP_SYS_ADMIN on /dev/fuse connection)"
                        );
                        self.log_passthrough_stats();
                    }
                    return Err(reply);
                }
            };
            let arc = Arc::new(backing_id);
            self.passthrough_inode_backings.insert(ino, Arc::clone(&arc));
            arc
        };

        let fh = handle_id.0;
        let writable = options.write || options.append || options.truncate;
        self.passthrough_handles.insert(
            fh,
            PassthroughHandle {
                backing: backing_arc,
                writable,
            },
        );

        if let Some(state) = self.passthrough_handles.get(&fh) {
            debug!(
                target: "agentharborfs::fuse",
                ino,
                fh,
                path = %user_path.display(),
                writable,
                "passthrough enabled"
            );
            self.passthrough_metrics.record_success();
            // CRITICAL: do NOT set `FOPEN_DIRECT_IO` alongside `FOPEN_PASSTHROUGH`.
            // The kernel's `fuse_passthrough_read_iter` checks `IOCB_DIRECT` and
            // routes to its alignment-required direct path when set — which
            // returns `EIO` for any read whose offset/size aren't multiples of
            // `FUSE_PASSTHROUGH_DIRECT_IO_SIZE` (512 on Linux 6.12).  For our
            // small-file workload (e.g. 4–8 byte stress files in
            // `daemon_passthrough_tests`) every read tripped that and the
            // kernel surfaced `EIO` on the second read after EOF.  Passthrough
            // already bypasses the kernel page cache, so `DIRECT_IO` here is
            // both redundant and actively harmful — drop it.
            reply.opened_passthrough(fh, 0, &state.backing);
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

    /// Set up passthrough on a freshly-created file and reply with
    /// `ReplyCreate::created_passthrough` in the same FUSE round-trip
    /// that answered CREATE.  Without this, every CREATE-then-write
    /// pattern pays a userspace round-trip on its first write — even
    /// if a later OPEN of the same file would have set up passthrough,
    /// the file handle returned by CREATE is what userland writes
    /// against first.  Mirrors `try_passthrough_open` and reuses the
    /// same per-inode `Arc<BackingId>` map so concurrent opens never
    /// see mismatched backings (see the comment on
    /// `PassthroughHandle::backing` for the kernel-side constraint).
    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_arguments)]
    fn try_passthrough_create(
        &mut self,
        ino: u64,
        user_path: &Path,
        handle_id: HandleId,
        options: &OpenOptions,
        ttl: &Duration,
        attr: &fuser::FileAttr,
        generation: u64,
        reply: ReplyCreate,
    ) -> Result<(), ReplyCreate> {
        self.passthrough_metrics.record_attempt();
        if !self.passthrough_active() {
            self.passthrough_metrics.record_not_ready();
            return Err(reply);
        }

        let requires_data_path = options.read || options.write || options.append;
        if !requires_data_path {
            return Err(reply);
        }

        let file = match self.core.open_passthrough_backing_file(handle_id, options) {
            Ok(f) => f,
            Err(FsError::Unsupported) => {
                self.passthrough_metrics.record_missing_path();
                return Err(reply);
            }
            Err(err) => {
                debug!(
                    target: "agentharborfs::fuse",
                    ino,
                    fh = handle_id.0,
                    path = %user_path.display(),
                    ?err,
                    reason = "open_failed",
                    "passthrough backing open failed (create)"
                );
                self.passthrough_metrics.record_open_failed();
                return Err(reply);
            }
        };

        let backing_arc: Arc<BackingId> = if let Some(existing) =
            self.passthrough_inode_backings.get(&ino)
        {
            Arc::clone(existing)
        } else {
            let backing_id = match file.with_file(|f| reply.open_backing(f)) {
                Ok(id) => id,
                Err(err) => {
                    debug!(
                        target: "agentharborfs::fuse",
                        ino,
                        fh = handle_id.0,
                        path = %user_path.display(),
                        %err,
                        reason = "ioctl_failed",
                        "open_backing ioctl failed (create)"
                    );
                    self.passthrough_metrics.record_ioctl_failed();
                    if matches!(err.raw_os_error(), Some(libc::EPERM) | Some(libc::EACCES)) {
                        self.passthrough_ready = false;
                        warn!(
                            target: "agentharborfs::fuse",
                            "Passthrough disabled after permission error (requires CAP_SYS_ADMIN on /dev/fuse connection)"
                        );
                        self.log_passthrough_stats();
                    }
                    return Err(reply);
                }
            };
            let arc = Arc::new(backing_id);
            self.passthrough_inode_backings.insert(ino, Arc::clone(&arc));
            arc
        };

        let fh = handle_id.0;
        let writable = options.write || options.append || options.truncate;
        self.passthrough_handles.insert(
            fh,
            PassthroughHandle {
                backing: backing_arc,
                writable,
            },
        );

        if let Some(state) = self.passthrough_handles.get(&fh) {
            debug!(
                target: "agentharborfs::fuse",
                ino,
                fh,
                path = %user_path.display(),
                writable,
                "passthrough enabled on create"
            );
            self.passthrough_metrics.record_success();
            // Same rationale as try_passthrough_open: don't set FOPEN_DIRECT_IO
            // alongside FOPEN_PASSTHROUGH — the kernel's passthrough read path
            // checks IOCB_DIRECT and routes through alignment-required direct IO.
            reply.created_passthrough(ttl, attr, generation, fh, 0, &state.backing);
            Ok(())
        } else {
            Err(reply)
        }
    }

    /// macOS stub for try_passthrough_create - passthrough not supported on macOS
    #[cfg(not(target_os = "linux"))]
    #[allow(clippy::too_many_arguments)]
    fn try_passthrough_create(
        &mut self,
        _ino: u64,
        _user_path: &Path,
        _handle_id: HandleId,
        _options: &OpenOptions,
        _ttl: &Duration,
        _attr: &fuser::FileAttr,
        _generation: u64,
        reply: ReplyCreate,
    ) -> Result<(), ReplyCreate> {
        Err(reply)
    }

    /// Convert FUSE flags to OpenOptions
    fn fuse_flags_to_options(&self, flags: i32) -> OpenOptions {
        use libc::{O_APPEND, O_CREAT, O_RDWR, O_TRUNC, O_WRONLY};

        let mut options = OpenOptions::default();

        // POSIX semantics allow multiple opens unless explicit locking is requested.
        // Default to sharing read/write/delete so multiple descriptors can coexist.
        options.share.push(ShareMode::Read);
        options.share.push(ShareMode::Write);
        options.share.push(ShareMode::Delete);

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
        // Note: O_EXCL (create_new) is not directly supported in agentharborfs_core::OpenOptions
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
        use agentharborfs_proto::*;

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
                    match branch_hex.parse::<agentharborfs_core::types::BranchId>() {
                        Ok(bid) => self.core.snapshot_create_for_branch(bid, name_str.as_deref()),
                        Err(_) => Err(agentharborfs_core::FsError::InvalidArgument),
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
                // Version 2 adds each snapshot's source branch and orphan flag.
                let snapshot_infos = self
                    .core
                    .snapshot_records()
                    .into_iter()
                    .map(|s| agentharborfs_proto::SnapshotGenesisInfo {
                        id: s.id.to_string().into_bytes(),
                        name: s.name.map(String::into_bytes),
                        source_branch: s
                            .source_branch
                            .map(|b| b.to_string())
                            .unwrap_or_default()
                            .into_bytes(),
                        orphaned: s.orphaned,
                    })
                    .collect();

                let response =
                    Response::snapshot_list_reply(request.wants_genesis(), snapshot_infos);
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
            }
            Request::SnapshotInfo((_, info_req)) => {
                let id_str = String::from_utf8_lossy(&info_req.id);
                let snapshot_id = match id_str.parse::<agentharborfs_core::types::SnapshotId>() {
                    Ok(id) => id,
                    Err(_) => {
                        let response =
                            Response::error("invalid snapshot id".into(), Some(EINVAL as u32));
                        return Ok(Self::frame_response_bytes(response.as_ssz_bytes()));
                    }
                };
                match self.core.snapshot_info(snapshot_id) {
                    Ok(info) => {
                        let response =
                            Response::snapshot_info(info.used_bytes, info.referenced_bytes);
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                    Err(e) => {
                        let errno = match e {
                            FsError::NotFound => ENOENT,
                            FsError::InvalidArgument => EINVAL,
                            _ => EIO,
                        };
                        let response = Response::error(format!("{:?}", e), Some(errno as u32));
                        Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
                    }
                }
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
            Request::BranchList(_) => {
                let branch_infos = self
                    .core
                    .branch_list()
                    .into_iter()
                    .map(|branch| agentharborfs_proto::BranchGenesisInfo {
                        id: branch.id.to_string().into_bytes(),
                        name: branch.name.map(String::into_bytes),
                        parent: branch
                            .parent
                            .map(|parent| parent.to_string())
                            .unwrap_or_default()
                            .into_bytes(),
                        parent_branch: branch
                            .parent_branch
                            .map(|b| b.to_string())
                            .unwrap_or_default()
                            .into_bytes(),
                    })
                    .collect();

                // Version 2 adds each branch's genesis parent.
                let response = Response::branch_list_reply(request.wants_genesis(), branch_infos);
                Ok(Self::frame_response_bytes(response.as_ssz_bytes()))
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
            // This is used during sandbox cleanup to explicitly free AgentHarborFS resources.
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
            // `snapshot.delete`: delete a snapshot and reclaim what only it
            // held; `EBUSY` while a live branch was made from it
            // (`AgentHarborFS-Control-Messages.md` § Operations).
            Request::SnapshotDelete((_, req)) => {
                let snapshot_str = String::from_utf8_lossy(&req.snapshot).to_string();
                let response = match snapshot_str.parse() {
                    Err(_) => Response::error(
                        format!("invalid snapshot id: {snapshot_str}"),
                        Some(EINVAL as u32),
                    ),
                    Ok(snapshot_id) => match self.core.snapshot_delete_reclaiming(snapshot_id) {
                        Ok(bytes_reclaimed) => {
                            Response::snapshot_delete(req.snapshot.clone(), bytes_reclaimed)
                        }
                        Err(FsError::Busy) => Response::error(
                            format!(
                                "snapshot {snapshot_str} is in use: a live branch was made from it"
                            ),
                            Some(EBUSY as u32),
                        ),
                        Err(e) => {
                            let errno = match e {
                                FsError::NotFound => ENOENT,
                                FsError::InvalidArgument => EINVAL,
                                _ => EIO,
                            };
                            Response::error(format!("{:?}", e), Some(errno as u32))
                        }
                    },
                };
                Ok(Self::frame_response_bytes(
                    <Response as Encode>::as_ssz_bytes(&response),
                ))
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

fn desired_max_write_bytes() -> u32 {
    std::env::var("AGENTHARBORFS_FUSE_MAX_WRITE")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|value| *value > 0)
        .map(|value| value.min(MAX_SUPPORTED_WRITE_BYTES))
        .unwrap_or(DEFAULT_MAX_WRITE_BYTES)
}

fn desired_max_background() -> u16 {
    std::env::var("AGENTHARBORFS_FUSE_MAX_BACKGROUND")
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

impl Drop for AgentHarborFsFuse {
    fn drop(&mut self) {
        self.op_profiler.write_snapshot();
        self.log_passthrough_stats();
    }
}

impl fuser::Filesystem for AgentHarborFsFuse {
    fn init(&mut self, _req: &Request, config: &mut fuser::KernelConfig) -> Result<(), c_int> {
        // Every request is served on the session thread that calls `init`:
        // this transport names objects by VFS path, also in a core that
        // serves interposed processes too (a branch view).
        FsCore::serve_vfs_paths_on_this_thread();
        // Linux-only passthrough capability negotiation
        #[cfg(target_os = "linux")]
        {
            if self.enable_passthrough {
                // The kernel sets `fc->passthrough = 1` only when BOTH the
                // FUSE_PASSTHROUGH capability is requested AND the INIT
                // message's `max_stack_depth > 0` (see fs/fuse/inode.c in
                // Linux 6.12).  Fuser defaults `max_stack_depth = 0`, so
                // negotiating the capability alone is insufficient — every
                // subsequent `FUSE_DEV_IOC_BACKING_OPEN` returns EPERM from
                // the `!fc->passthrough` check in
                // `fuse_backing_open()` (fs/fuse/passthrough.c).  Setting
                // depth=1 unlocks the path; depth=2 would also allow the
                // backing files to live on a stacked filesystem
                // (overlayfs etc.).  We use 1 here because the HostFs
                // backstore is a plain filesystem.
                match config.set_max_stack_depth(1) {
                    Ok(_) => {}
                    Err(prev) => warn!(
                        "Kernel rejected max_stack_depth=1 (previous value {prev}); \
                         passthrough negotiation may still report success but \
                         every BACKING_OPEN will fail with EPERM"
                    ),
                }
                match config.add_capabilities(FUSE_PASSTHROUGH) {
                    Ok(()) => {
                        self.passthrough_ready = true;
                        info!("Passthrough capability negotiated with kernel");
                        // Force ``attr_ttl = 0`` once passthrough is engaged.
                        // Passthrough writes go straight to the backing file
                        // and the FUSE protocol's WRITE reply carries no
                        // attr update, so a kernel-cached ``inode.size``
                        // becomes stale the moment a sibling process writes
                        // via passthrough.  The kernel then short-circuits
                        // a concurrent reader's ``read(2)`` to ``min(N,
                        // cached_size)``, returning a zero-length read on
                        // a non-empty file.  ``attr_ttl = 0`` makes every
                        // operation that touches attrs re-issue ``GETATTR``,
                        // hitting our ``getattr_in_branch`` which does a
                        // fresh ``fs::metadata`` on the backing file via
                        // ``refresh_node_backing_size_if_passthrough``.
                        //
                        // The cost is one extra ``GETATTR`` per attr-touching
                        // op, but passthrough already round-trips kernel<->FUSE
                        // for every open, so the relative overhead is small
                        // — and the alternative is the documented residual
                        // ~5% flake under
                        // ``passthrough_many_subprocesses_concurrent_create_read``
                        // (measured at HEAD before this change).
                        //
                        // Non-passthrough mounts (e.g. InMemory backstore
                        // where ``open_passthrough_backing_file`` returns
                        // ``Unsupported``) keep the configured TTL because
                        // WRITE there goes through the FUSE handler and our
                        // in-core ``stream.size`` stays consistent.
                        if !self.attr_ttl.is_zero() {
                            info!(
                                target: "agentharborfs::fuse",
                                previous_ms = self.attr_ttl.as_millis() as u64,
                                "Forcing attr_ttl=0 because passthrough is active"
                            );
                            self.attr_ttl = Duration::ZERO;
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
            "AgentHarborFS FUSE adapter initialized (trace_writes={})",
            self.trace_writes
        );
        Ok(())
    }

    fn destroy(&mut self) {
        info!("AgentHarborFS FUSE adapter destroyed");
    }

    fn forget(&mut self, _req: &Request, ino: u64, nlookup: u64) {
        if !Self::track_lookups_for(ino) {
            return;
        }
        if self.drop_lookup(ino, nlookup) {
            self.forget_inode(ino);
        }
    }

    fn batch_forget(&mut self, _req: &Request, nodes: &[fuse_forget_one]) {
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
        let _profile = self.op_profiler.lookup();
        let name_bytes = name.as_bytes();

        if name_bytes.len() > NAME_MAX {
            reply.error(ENAMETOOLONG);
            return;
        }

        // M4: Handle virtual directory lookups
        // Root directory lookups: "branches" and ".agentharborfs"
        if parent == ROOT_INO {
            if name == "branches" {
                let attr = self.make_virtual_dir_attr(BRANCHES_INO);
                reply.entry(&self.entry_ttl, &attr, 0);
                return;
            }
            if name == ".agentharborfs" {
                let attr = self.make_virtual_dir_attr(AGENTHARBORFS_DIR_INO);
                reply.entry(&self.entry_ttl, &attr, 0);
                return;
            }
            // Not a virtual directory - fall through to check the core filesystem
            // for actual files that may have been created at the root level
            // (e.g., overlay mode with workspace_roots=["/"])
        }

        // /.agentharborfs directory lookups: "control"
        if parent == AGENTHARBORFS_DIR_INO {
            if name == "control" {
                let attr = self.make_control_file_attr();
                reply.entry(&self.entry_ttl, &attr, 0);
                return;
            }
            // Unknown entry in .agentharborfs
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
            // The branch root is a synthetic directory with no rename/unlink
            // hazard, so passing `0` as the node_id is fine — different
            // branches still get distinct inodes via the `branch_id` term.
            let ino = generate_inode(branch_id, Path::new("/"), 0);
            self.inodes.insert(ino, branch_root_bytes.clone());
            self.paths.insert(branch_root_bytes, ino);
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

        let client_pid = self.get_client_pid(req);

        // Build full path
        let mut full_path = parent_path.to_vec();
        if !full_path.ends_with(b"/") {
            full_path.push(b'/');
        }
        full_path.extend_from_slice(name_bytes);

        // Resolve the path
        let path = self.path_from_bytes(&full_path);
        let resolved = resolve_fuse_path(path);

        match resolved {
            ResolvedPath::BranchPath(branch_id, ref branch_path) => {
                // Perform lookup within the branch
                match self.core.getattr_in_branch(branch_id, &client_pid, branch_path) {
                    Ok(attr) => {
                        let node_id = self
                            .core
                            .resolve_path_in_branch_public(branch_id, &client_pid, branch_path)
                            .map(|(nid, _)| nid)
                            .unwrap_or(0);
                        let ino = generate_inode(branch_id, branch_path, node_id);

                        // Cache the path mapping
                        self.inodes.insert(ino, full_path.clone());
                        self.paths.insert(full_path, ino);

                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        reply.entry(&self.entry_ttl_for(&fuse_attr), &fuse_attr, 0);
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
                            let fuse_attr = self.attr_to_fuse(&attr, ino);
                            reply.entry(&self.entry_ttl_for(&fuse_attr), &fuse_attr, 0);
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
        match self.branch_check_path_access(&client_pid, path, want_read, want_write, want_exec) {
            Ok(()) => reply.ok(),
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(err) => reply.error(errno_from_fs_error(&err)),
        }
    }

    fn getattr(&mut self, req: &Request, ino: u64, fh: Option<u64>, reply: ReplyAttr) {
        let _profile = self.op_profiler.getattr();
        let client_pid = self.get_client_pid(req);

        let mut fh_candidate = fh.map(|fh_raw| (fh_raw, client_pid));
        if fh_candidate.is_none() {
            fh_candidate = self.handle_for_inode(ino);
        }

        if let Some((fh_raw, owner_pid)) = fh_candidate {
            debug!("getattr using fh {} for ino {}", fh_raw, ino);
            let handle_id = HandleId(fh_raw);
            match self.core.fstat(&owner_pid, handle_id) {
                Ok(stat) => {
                    let fuse_attr = self.stat_to_file_attr(&stat, ino);
                    reply.attr(&self.attr_ttl_for(&fuse_attr), &fuse_attr);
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

        if ino == AGENTHARBORFS_DIR_INO {
            let mut attr = self.make_virtual_dir_attr(AGENTHARBORFS_DIR_INO);
            // Use config's default uid/gid for .agentharborfs directory ownership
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
            Some(p) => p,
            None => {
                reply.error(ENOENT);
                return;
            }
        };

        let path = self.path_from_bytes(path_bytes);
        let resolved = resolve_fuse_path(path);

        match resolved {
            ResolvedPath::BranchPath(branch_id, ref branch_path) => {
                // Get attributes from the branch
                match self.core.getattr_in_branch(branch_id, &client_pid, branch_path) {
                    Ok(attr) => {
                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        reply.attr(&self.attr_ttl_for(&fuse_attr), &fuse_attr);
                    }
                    Err(FsError::NotFound) => reply.error(ENOENT),
                    Err(_) => reply.error(EIO),
                }
            }
            ResolvedPath::BranchRoot(branch_id) => {
                // Return synthetic directory for branch root.  Branch roots
                // are synthetic — no rename hazard — so node_id=0 is fine.
                let attr = self.make_virtual_dir_attr(generate_inode(branch_id, Path::new("/"), 0));
                reply.attr(&self.attr_ttl, &attr);
            }
            ResolvedPath::NotFound | ResolvedPath::Root => {
                // Path is not in branch structure - check the core filesystem directly.
                // This handles files created at the root level in overlay mode.
                match self.core.getattr(&client_pid, path) {
                    Ok(attr) => {
                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        reply.attr(&self.attr_ttl_for(&fuse_attr), &fuse_attr);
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
            Err(err) => reply.error(errno_from_fs_error(&err)),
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

        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p,
            None => {
                reply.error(ESTALE);
                return;
            }
        };

        let canonical_path = path_bytes.to_vec();

        let path = self.path_from_bytes(&canonical_path);
        let user_path = path;
        let options = self.fuse_flags_to_options(flags);
        let access_mode = flags & O_ACCMODE;
        let requested_read = access_mode == libc::O_RDONLY || access_mode == libc::O_RDWR;
        let requested_write = access_mode == libc::O_WRONLY || access_mode == libc::O_RDWR;
        let client_pid = self.get_client_pid(req);
        let req_uid = req.uid();
        let req_gid = req.gid();

        let mut is_fifo = false;
        if let Some(node_id_u64) = self.node_id_from_inode(ino) {
            let branch = Self::resolve_branch_context(path)
                .map(|(branch, _)| branch)
                .unwrap_or(BranchId::DEFAULT);
            is_fifo = matches!(
                self.core.node_special_kind(branch, node_id_u64),
                Some(SpecialNodeKind::Fifo)
            );
        }
        match self.branch_getattr(&client_pid, path) {
            Ok(attrs) => {
                if let Some(kind) = attrs.special_kind.as_ref() {
                    is_fifo = matches!(kind, SpecialNodeKind::Fifo);
                }
                debug!(
                    target: "agentharborfs::fuse",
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
                    target: "agentharborfs::fuse",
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
            target: "agentharborfs::fuse",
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

        match self.branch_open(&client_pid, path, &options) {
            Ok(handle_id) => {
                debug!(
                    target: "agentharborfs::fuse",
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
                    target: "agentharborfs::fuse",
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
                    target: "agentharborfs::fuse",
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
        // This includes root, branches container, .agentharborfs, and dynamically-generated
        // branch root/path inodes (which aren't in the static inode map)
        if ino == FUSE_ROOT_ID || ino == BRANCHES_INO || ino == AGENTHARBORFS_DIR_INO {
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
            Err(err) => reply.error(errno_from_fs_error(&err)),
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
        let perm_bits = mode & 0o7777;
        let masked_perm = perm_bits & (!umask & 0o7777);
        let file_type = mode & mode_constant!(libc::S_IFMT);
        let final_mode = file_type | masked_perm;
        debug!(
            target: "agentharborfs::fuse",
            event = "mknod_request",
            path = %path.display(),
            mode = format_args!("{:#o}", mode),
            file_type = format_args!("{:#o}", file_type),
            rdev
        );

        let client_pid = self.get_client_pid(req);
        // Route a name under `/branches/<id>/` to the branch, the way create,
        // mkdir, symlink, link and rename do: plain `mknod` resolves the path
        // against the caller's branch, where `branches/<id>/…` names nothing.
        let branch_ctx = Self::resolve_branch_context(path);
        let mknod_result = if let Some((branch_id, ref branch_path)) = branch_ctx {
            self.core
                .mknod_in_branch(branch_id, &client_pid, branch_path, final_mode, rdev as u64)
        } else {
            self.core.mknod(&client_pid, path, final_mode, rdev as u64)
        };
        match mknod_result {
            Ok(()) => match self.branch_getattr(&client_pid, path) {
                Ok(attr) => match self.mknod_inode(&client_pid, &full_path, path, &branch_ctx) {
                    Ok(ino) => {
                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        // Clear any negative-dentry caching from earlier
                        // failed LOOKUPs of this name — see notes in `create`.
                        self.invalidate_entry(parent, name.as_bytes());
                        reply.entry(&self.entry_ttl_for(&fuse_attr), &fuse_attr, 0);
                        debug!(
                            target: "agentharborfs::fuse",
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
            Err(err) => reply.error(errno_from_fs_error(&err)),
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
            Err(err) => reply.error(errno_from_fs_error(&err)),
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

        let handle_id = HandleId(fh);
        let client_pid = self.get_client_pid(req);
        let trace = self.start_write_trace(req, ino, fh, offset, data.len());

        let result = self.core.write(&client_pid, handle_id, offset as u64, data);

        if let Some(trace) = trace {
            trace.finish();
        }

        match result {
            Ok(n) => {
                // Invalidate the kernel's cached attrs for this inode so a
                // subsequent stat/read from another process sees the new
                // size rather than the (now-stale) value cached at CREATE
                // / last GETATTR.  Without this, a sibling process opening
                // the file within `attr_ttl_ms` reads zero bytes because
                // the kernel short-circuits on the cached `size = 0`.
                self.invalidate_inode_metadata(ino);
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

        #[cfg(target_os = "linux")]
        if self.passthrough_handles.contains_key(&fh) {
            self.maybe_refresh_passthrough_metadata(ino, fh);
        }

        let handle_id = HandleId(fh);
        let client_pid = self.get_client_pid(req);

        match self.core.close(&client_pid, handle_id) {
            Ok(()) => reply.ok(),
            Err(_) => reply.error(EIO),
        }
        #[cfg(target_os = "linux")]
        {
            self.passthrough_handles.remove(&fh);
            // If this was the last passthrough handle pointing at the
            // per-inode backing, drop the inode-level entry too — that
            // triggers `BackingId::drop` -> `FUSE_DEV_IOC_BACKING_CLOSE`
            // and frees the kernel's `struct fuse_backing`.  Skipping
            // this would leak one backing entry per inode for the
            // lifetime of the mount.
            if let Some(arc) = self.passthrough_inode_backings.get(&ino) {
                if Arc::strong_count(arc) == 1 {
                    self.passthrough_inode_backings.remove(&ino);
                }
            }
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

        // Root directory: virtual control entries shadow same-named lower
        // entries, while the remaining lazy-overlay lower/upper union is
        // visible beside them.
        if ino == ROOT_INO {
            let client_pid = self.get_client_pid(req);
            match self.root_directory_entries(&client_pid) {
                Ok(entries) => {
                    for (i, (entry_ino, file_type, name)) in
                        entries.iter().enumerate().skip(offset as usize)
                    {
                        if reply.add(*entry_ino, (i + 1) as i64, *file_type, name) {
                            reply.ok();
                            return;
                        }
                    }
                    reply.ok();
                }
                Err(err) => reply.error(errno_from_fs_error(&err)),
            }
            return;
        }

        // /branches directory: list all branch IDs
        if ino == BRANCHES_INO {
            let branches = self.core.branch_list();
            for (i, branch) in branches.iter().enumerate().skip(offset as usize) {
                let branch_name = format!("{}", branch.id);
                // Branch root: synthetic, node_id=0 (see lookup/BranchRoot).
                let branch_ino = generate_inode(branch.id, Path::new("/"), 0);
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

        // /.agentharborfs directory: list "control" file
        if ino == AGENTHARBORFS_DIR_INO {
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
                                        target: "agentharborfs::fuse",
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
                                target: "agentharborfs::fuse",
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

                            // Generate inode for the entry, using node_id
                            // so the inode is stable across rename and
                            // distinct from any prior file at the same path.
                            let entry_ino = match self.core.getattr_in_branch(
                                branch_id,
                                &client_pid,
                                &entry_branch_path,
                            ) {
                                Ok(_attr) => {
                                    let node_id = self
                                        .core
                                        .resolve_path_in_branch_public(
                                            branch_id,
                                            &client_pid,
                                            &entry_branch_path,
                                        )
                                        .map(|(nid, _)| nid)
                                        .unwrap_or(0);
                                    let ino =
                                        generate_inode(branch_id, &entry_branch_path, node_id);
                                    // Cache the path mapping
                                    self.inodes.insert(ino, entry_path.clone());
                                    self.paths.insert(entry_path, ino);
                                    ino
                                }
                                Err(err) => {
                                    debug!(
                                        target: "agentharborfs::fuse",
                                        event = "readdir_lookup_failed",
                                        ?err,
                                        "readdir entry lookup failed"
                                    );
                                    // Use a fallback inode — node_id=0 here
                                    // is only ever used when the entry is
                                    // unresolvable, so collisions are
                                    // tolerable.
                                    generate_inode(branch_id, &entry_branch_path, 0)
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
                    Err(err) => reply.error(errno_from_fs_error(&err)),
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

                            // Generate inode for the entry, using node_id
                            // so the inode is stable across rename and
                            // distinct from any prior file at the same path.
                            let entry_ino = match self.core.getattr_in_branch(
                                branch_id,
                                &client_pid,
                                &entry_branch_path,
                            ) {
                                Ok(_attr) => {
                                    let node_id = self
                                        .core
                                        .resolve_path_in_branch_public(
                                            branch_id,
                                            &client_pid,
                                            &entry_branch_path,
                                        )
                                        .map(|(nid, _)| nid)
                                        .unwrap_or(0);
                                    let ino =
                                        generate_inode(branch_id, &entry_branch_path, node_id);
                                    // Cache the path mapping
                                    self.inodes.insert(ino, entry_path.clone());
                                    self.paths.insert(entry_path, ino);
                                    ino
                                }
                                Err(err) => {
                                    debug!(
                                        target: "agentharborfs::fuse",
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
        let options = self.fuse_flags_to_options(flags);
        let client_pid = self.get_client_pid(req);

        let branch_ctx = Self::resolve_branch_context(path);
        let final_mode = mode & 0o7777;

        // Route to branch-aware create if path is inside a branch directory
        let create_result = if let Some((branch_id, ref branch_path)) = branch_ctx {
            self.core.create_in_branch(branch_id, &client_pid, branch_path, &options)
        } else {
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
            self.core.create(&client_pid, path, &options)
        };

        match create_result {
            Ok(handle_id) => {
                // Set file mode
                let set_mode_result = if let Some((branch_id, ref branch_path)) = branch_ctx {
                    self.core.set_mode_in_branch(branch_id, &client_pid, branch_path, final_mode)
                } else {
                    self.core.set_mode(&client_pid, path, final_mode)
                };
                if let Err(e) = set_mode_result {
                    reply.error(match e {
                        FsError::AccessDenied => EACCES,
                        FsError::OperationNotPermitted => EPERM,
                        FsError::InvalidArgument => EINVAL,
                        _ => EIO,
                    });
                    let _ = self.core.close(&client_pid, handle_id);
                    return;
                }

                // Get attributes for the created file
                let getattr_result = if let Some((branch_id, ref branch_path)) = branch_ctx {
                    self.core.getattr_in_branch(branch_id, &client_pid, branch_path)
                } else {
                    self.core.getattr(&client_pid, path)
                };

                match getattr_result {
                    Ok(attr) => {
                        let ino = if let Some((branch_id, ref branch_path)) = branch_ctx {
                            let node_id = self
                                .core
                                .resolve_path_in_branch_public(branch_id, &client_pid, branch_path)
                                .map(|(nid, _)| nid)
                                .unwrap_or(0);
                            let ino = generate_inode(branch_id, branch_path, node_id);
                            self.inodes.insert(ino, full_path.clone());
                            self.paths.insert(full_path, ino);
                            ino
                        } else {
                            match self.ensure_inode_for_path(&client_pid, &full_path, path) {
                                Ok(ino) => ino,
                                Err(err) => {
                                    reply.error(errno_from_fs_error(&err));
                                    let _ = self.core.close(&client_pid, handle_id);
                                    return;
                                }
                            }
                        };
                        let fuse_attr = self.attr_to_fuse(&attr, ino);
                        self.track_handle(ino, handle_id.0, &client_pid);
                        self.bump_lookup(ino, 1);
                        // Invalidate any cached *negative* dentry for this
                        // name in `parent`.  Without this, a prior failed
                        // LOOKUP (often done by other tools probing for the
                        // file before it existed) keeps the kernel
                        // returning ENOENT for up to `negative_ttl_ms` even
                        // though we just created the entry — observed as
                        // `E0463: can't find crate for X` during parallel
                        // `cargo build` where one rustc creates an rmeta
                        // and a sibling rustc had previously stat'd the
                        // not-yet-existing path.
                        self.invalidate_entry(parent, name.as_bytes());
                        // Set up passthrough at CREATE time so the first
                        // WRITE to the new file bypasses our userspace
                        // round-trip.  Fall back to the regular CREATE
                        // reply if passthrough is off, unsupported, or
                        // the backing path can't be opened.
                        let user_path = self
                            .inode_to_path(ino)
                            .map(|p| self.path_from_bytes(p).to_path_buf())
                            .unwrap_or_default();
                        let ttl = self.entry_ttl;
                        let reply = match self.try_passthrough_create(
                            ino, &user_path, handle_id, &options, &ttl, &fuse_attr, 0, reply,
                        ) {
                            Ok(()) => return,
                            Err(reply) => reply,
                        };
                        reply.created(
                            &self.entry_ttl,
                            &fuse_attr,
                            0,
                            handle_id.0,
                            self.open_flags(),
                        );
                    }
                    Err(_) => reply.error(EIO),
                }
            }
            Err(err) => reply.error(errno_from_fs_error(&err)),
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

        // Route to branch-aware mkdir if path is inside a branch directory
        let mkdir_result =
            if let Some((branch_id, ref branch_path)) = Self::resolve_branch_context(path) {
                self.core.mkdir_in_branch(branch_id, &client_pid, branch_path, mode)
            } else {
                if let Err(err) = self.ensure_upper_parent_dirs(&client_pid, path) {
                    reply.error(match err {
                        FsError::AccessDenied => EACCES,
                        FsError::OperationNotPermitted => EPERM,
                        FsError::NotFound => ENOENT,
                        _ => EIO,
                    });
                    return;
                }
                self.core.mkdir(&client_pid, path, mode)
            };

        // Get attributes and generate inode for the newly created directory
        let getattr_result =
            if let Some((branch_id, ref branch_path)) = Self::resolve_branch_context(path) {
                self.core.getattr_in_branch(branch_id, &client_pid, branch_path)
            } else {
                self.core.getattr(&client_pid, path)
            };

        match mkdir_result {
            Ok(()) => match getattr_result {
                Ok(attr) => {
                    let ino = if let Some((branch_id, ref branch_path)) =
                        Self::resolve_branch_context(path)
                    {
                        let node_id = self
                            .core
                            .resolve_path_in_branch_public(branch_id, &client_pid, branch_path)
                            .map(|(nid, _)| nid)
                            .unwrap_or(0);
                        let ino = generate_inode(branch_id, branch_path, node_id);
                        self.inodes.insert(ino, full_path.clone());
                        self.paths.insert(full_path, ino);
                        ino
                    } else {
                        match self.ensure_inode_for_path(&client_pid, &full_path, path) {
                            Ok(ino) => ino,
                            Err(err) => {
                                reply.error(errno_from_fs_error(&err));
                                return;
                            }
                        }
                    };
                    let fuse_attr = self.attr_to_fuse(&attr, ino);
                    // Clear any negative-dentry cache for this name — see
                    // notes in `create`.
                    self.invalidate_entry(parent, name.as_bytes());
                    reply.entry(&self.entry_ttl_for(&fuse_attr), &fuse_attr, 0);
                    self.bump_lookup(ino, 1);
                }
                Err(_) => reply.error(EIO),
            },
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

        match self.branch_rename(&client_pid, old_path_obj, new_path_obj) {
            Ok(()) => {
                self.purge_by_canonical_path(&new_path, Some(newparent), Some(new_name_bytes));

                self.record_successful_rename(&client_pid, &old_path, &new_path, new_path_obj);

                self.invalidate_entry(parent, old_name_bytes);
                self.invalidate_entry(newparent, new_name_bytes);
                reply.ok();
            }
            Err(FsError::NotFound) => reply.error(ENOENT),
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
                        let node_id = self
                            .core
                            .resolve_path_in_branch_public(branch_id, &client_pid, branch_path)
                            .map(|(nid, _)| nid)
                            .unwrap_or(0);
                        let ino = generate_inode(branch_id, branch_path, node_id);
                        self.inodes.insert(ino, linkpath.clone());
                        self.paths.insert(linkpath.clone(), ino);
                        Ok(ino)
                    } else {
                        self.ensure_inode_for_path(&client_pid, &linkpath, linkpath_obj)
                    };
                    match ino_result {
                        Ok(ino) => {
                            let fuse_attr = self.attr_to_fuse(&attr, ino);
                            // Negative-dentry invalidate for symlink — see
                            // notes in `create`.
                            self.invalidate_entry(parent, name.as_bytes());
                            reply.entry(&self.entry_ttl_for(&fuse_attr), &fuse_attr, 0);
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

        // Owned: the source's name is invalidated after the link, past the
        // mutable borrows of `self` that record the new name.
        let old_path_bytes = match self.inode_to_path(ino) {
            Some(p) => p.to_vec(),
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

        let old_path = self.path_from_bytes(&old_path_bytes);
        let new_path_obj = self.path_from_bytes(&new_path);
        let client_pid = self.get_client_pid(req);

        match self.branch_link(&client_pid, old_path, new_path_obj) {
            Ok(()) => match self.branch_getattr(&client_pid, new_path_obj) {
                Ok(attr) => {
                    // Use record_hardlink_path instead of record_path_for_node to avoid
                    // overwriting the inode → path mapping. This is critical for macFUSE
                    // compatibility: see macFUSE issues #409 and #466.
                    self.record_hardlink_path(new_path.clone(), ino);
                    let fuse_attr = self.attr_to_fuse(&attr, ino);
                    // Negative-dentry invalidate for the new hardlink path
                    // — see notes in `create`.
                    self.invalidate_entry(newparent, newname.as_bytes());
                    // And drop the kernel's view of the source name. A branch
                    // inode is derived from the path and the core's node
                    // (`generate_inode`), and a source only the lower layer
                    // had has no node until the core copies it up for this
                    // link: its name stays bound to the pre-copy-up inode,
                    // whose cached size and pages describe the lower file,
                    // while every later lookup of either name reaches the
                    // copied-up node under another inode. Without this a
                    // write through the new name is not seen through the
                    // source's name until its entry expires (link(2): both
                    // names "refer to the same file",
                    // <https://man7.org/linux/man-pages/man2/link.2.html>;
                    // issue 2026-11-21 "over the FUSE branch view a write
                    // through a new hard link to a baseline file is not
                    // seen through its other name"). For a source the
                    // branch already had, the lookup this forces returns
                    // the same inode, so it costs one lookup and nothing
                    // else; link(2) changes the source's link count and
                    // ctime anyway.
                    if let Some((old_parent, old_name)) =
                        self.resolve_parent_and_name(&old_path_bytes, None, None)
                    {
                        self.invalidate_entry(old_parent, old_name.as_bytes());
                    }
                    self.invalidate_inode_metadata(ino);
                    reply.entry(&self.entry_ttl_for(&fuse_attr), &fuse_attr, 0);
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

        if cmd != AGENTHARBORFS_IOCTL_CMD {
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

        let handle_id = HandleId(fh);
        let client_pid = self.get_client_pid(req);

        #[cfg(target_os = "linux")]
        if self.passthrough_handles.contains_key(&fh) {
            self.maybe_refresh_passthrough_metadata(ino, fh);
        }

        match self.core.fsync(&client_pid, handle_id, datasync) {
            Ok(()) => reply.ok(),
            Err(err) => reply.error(errno_from_fs_error(&err)),
        }
    }

    fn flush(&mut self, _req: &Request, ino: u64, fh: u64, _lock_owner: u64, reply: ReplyEmpty) {
        let _profile = self.op_profiler.flush();
        let _ = fh; // used on Linux for passthrough
        if ino == CONTROL_FILE_INO {
            reply.ok(); // No-op for control file
            return;
        }

        #[cfg(target_os = "linux")]
        if self.passthrough_handles.contains_key(&fh) {
            self.maybe_refresh_passthrough_metadata(ino, fh);
        }

        reply.ok();
    }

    fn getxattr(&mut self, req: &Request, ino: u64, name: &OsStr, size: u32, reply: ReplyXattr) {
        if ino == CONTROL_FILE_INO {
            reply.error(libc::ENODATA);
            return;
        }

        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p,
            // A virtual inode the kernel already resolved (e.g. `/branches`)
            // exists but models no extended attributes, so a request for a
            // named attribute is "no such attribute" (ENODATA), not "no such
            // file" (ENOENT). This matches the CONTROL_FILE_INO arm above and
            // the NotFound mapping below.
            None => {
                reply.error(libc::ENODATA);
                return;
            }
        };

        let path = self.path_from_bytes(path_bytes);
        let name_str = name.to_str().unwrap_or("");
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

        let path_bytes = match self.inode_to_path(ino) {
            Some(p) => p,
            // A virtual inode the kernel resolved but that has no path mapping
            // (e.g. `/branches`, whose BRANCHES_INO is not in the path table):
            // it exists and simply has no extended attributes. `listxattr(2)`
            // must report an empty list, not ENOENT — the wrong errno makes
            // GNU `ls` print a `?` after the directory's mode bits.
            //
            // The reply TYPE has to match the request phase. `listxattr`
            // arrives twice: a size probe (`size == 0`, answered with
            // `reply.size`) and a data fetch (`size > 0`, answered with
            // `reply.data`). Answering a data fetch with `reply.size` is a
            // FUSE protocol violation that the kernel turns into EIO — which
            // is exactly what `ls -la <mount>` then `getfattr`/`cp -a`/`tar`
            // hit against `/branches`. Mirror the size branch below.
            None => {
                if size == 0 {
                    reply.size(0);
                } else {
                    reply.data(&[]);
                }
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
            // The kernel only issues listxattr against an inode it already
            // resolved (via lookup/getattr), so the object exists. A core
            // NotFound/Unsupported here means it has no extended attributes we
            // model — e.g. a virtual node such as `/branches` or
            // `/.agentharborfs`, or a lower-only object on a provider that
            // models no xattrs. `listxattr(2)` on a file with no attributes
            // must report an empty list, never ENOENT; the wrong errno makes
            // GNU `ls` unable to classify the entry and print a `?` after its
            // mode bits. (The core already maps lower-only files to an empty
            // list; this is the boundary belt for everything else.)
            Err(FsError::NotFound) | Err(FsError::Unsupported) => {
                if size == 0 {
                    reply.size(0);
                } else {
                    reply.data(&[]);
                }
            }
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

            let client_pid = self.get_client_pid(req);
            let handle_id = HandleId(fh);
            match self.core.fallocate(
                &client_pid,
                handle_id,
                fallocate_mode,
                offset as u64,
                length as u64,
            ) {
                Ok(()) => reply.ok(),
                Err(err) => reply.error(errno_from_fs_error(&err)),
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
            target: "agentharborfs::fuse",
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
            Err(err) => reply.error(errno_from_fs_error(&err)),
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

        // Apply size (truncate)
        if let Some(new_size) = size {
            if let Some(fh_val) = fh {
                let h = HandleId(fh_val);
                if let Err(e) = self.core.ftruncate(&client_pid, h, new_size) {
                    reply.error(errno_from_fs_error(&e));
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
                            reply.error(errno_from_fs_error(&e));
                            return;
                        }
                        let _ = self.core.close(&client_pid, h);
                        metadata_changed = true;
                    }
                    Err(e) => {
                        reply.error(errno_from_fs_error(&e));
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
                target: "agentharborfs::fuse",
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
                target: "agentharborfs::fuse",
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
                            target: "agentharborfs::fuse",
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
                            target: "agentharborfs::fuse",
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
                    target: "agentharborfs::fuse",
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
                        target: "agentharborfs::fuse",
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
                    target: "agentharborfs::fuse",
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
                        target: "agentharborfs::fuse",
                        event = "chown_failed",
                        path = %path.display(),
                        requested_uid = new_uid,
                        requested_gid = new_gid,
                        errno,
                        ?e,
                        "fchown operation failed during setattr"
                    );
                    debug!(
                        target: "agentharborfs::fuse",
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
                        agentharborfs_core::platform::AT_SYMLINK_NOFOLLOW,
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
                let fuse_attr = self.attr_to_fuse(&attr, ino);
                reply.attr(&self.attr_ttl_for(&fuse_attr), &fuse_attr);
            }
            Err(FsError::NotFound) => reply.error(ENOENT),
            Err(_) => reply.error(EIO),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentharborfs_proto::{Request as ControlRequest, Response as ControlResponse};

    #[test]
    fn lazy_lower_entries_have_stable_inodes_and_root_visibility() {
        use std::io::Write as _;

        let lower = tempfile::tempdir().expect("create lower layer");
        std::fs::write(lower.path().join("lower.txt"), b"lower contents")
            .expect("write lower fixture");
        std::fs::create_dir(lower.path().join("lower_dir")).expect("create lower directory");
        std::fs::write(
            lower.path().join("lower_dir/nested.txt"),
            b"nested contents",
        )
        .expect("write nested lower fixture");
        let mut config = FsConfig::for_workspace(lower.path());
        config.backstore = agentharborfs_core::BackstoreMode::InMemory;
        config.cache.enable_passthrough = false;
        config.security.enforce_posix_permissions = true;
        config.security.default_uid = unsafe { libc::geteuid() };
        config.security.default_gid = unsafe { libc::getegid() };
        let mut fuse = AgentHarborFsFuse::new(config).expect("fuse init");
        let pid = fuse.internal_pid;

        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs");
        std::fs::create_dir_all(&log_dir).expect("create test log directory");
        let log_path = log_dir.join(format!(
            "agentharborfs-fuse-lazy-lower-inode-{}-{}.log",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
        ));
        let mut log = std::fs::File::create(&log_path).expect("create test log");

        let first = fuse
            .ensure_inode_for_path(&pid, b"/lower.txt", Path::new("/lower.txt"))
            .expect("register lower-only inode");
        let root_entries = fuse.root_directory_entries(&pid).expect("enumerate root union");
        let root_names = root_entries
            .iter()
            .map(|(_, _, name)| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        writeln!(log, "first_inode={first}\nroot_entries={root_names:?}")
            .expect("write pre-copy-up evidence");

        assert!(
            first >= LOWER_ONLY_INO_NAMESPACE,
            "lower-only inode must use its reserved namespace; log={} size={} bytes",
            log_path.display(),
            log.metadata().map(|metadata| metadata.len()).unwrap_or(0)
        );
        assert!(
            root_names.iter().any(|name| name == "lower.txt")
                && root_names.iter().any(|name| name == "lower_dir")
                && root_names.iter().any(|name| name == "branches")
                && root_names.iter().any(|name| name == ".agentharborfs"),
            "root must merge lower and virtual entries; log={} size={} bytes",
            log_path.display(),
            log.metadata().map(|metadata| metadata.len()).unwrap_or(0)
        );

        let lower_dir_inode = fuse
            .ensure_inode_for_path(&pid, b"/lower_dir", Path::new("/lower_dir"))
            .expect("register lower-only directory inode");
        let nested_inode = fuse
            .ensure_inode_for_path(
                &pid,
                b"/lower_dir/nested.txt",
                Path::new("/lower_dir/nested.txt"),
            )
            .expect("register nested lower-only inode without readdir");
        let traverse_result =
            fuse.branch_check_path_access(&pid, Path::new("/lower_dir"), false, false, true);
        writeln!(
            log,
            "lower_dir_inode={lower_dir_inode} nested_inode={nested_inode} traverse={traverse_result:?}"
        )
        .expect("write nested lookup evidence");
        assert!(
            lower_dir_inode >= LOWER_ONLY_INO_NAMESPACE
                && nested_inode >= LOWER_ONLY_INO_NAMESPACE
                && traverse_result.is_ok(),
            "direct nested lookup must traverse a lower-only parent; log={} size={} bytes",
            log_path.display(),
            log.metadata().map(|metadata| metadata.len()).unwrap_or(0)
        );

        let handle = fuse
            .core
            .open(
                &pid,
                Path::new("/lower.txt"),
                &OpenOptions {
                    read: true,
                    ..OpenOptions::default()
                },
            )
            .expect("copy up lower file on open");
        fuse.core.close(&pid, handle).expect("close copied-up file");
        let second = fuse
            .ensure_inode_for_path(&pid, b"/lower.txt", Path::new("/lower.txt"))
            .expect("resolve copied-up inode");
        writeln!(log, "second_inode={second}").expect("write post-copy-up evidence");
        assert_eq!(
            second,
            first,
            "inode must remain stable across lazy copy-up; log={} size={} bytes",
            log_path.display(),
            log.metadata().map(|metadata| metadata.len()).unwrap_or(0)
        );
    }

    /// Verifies that cache TTL values from FsConfig are correctly propagated
    /// to the AgentHarborFsFuse adapter's attr_ttl, entry_ttl, and negative_ttl fields.
    #[test]
    fn cache_ttls_follow_config() {
        let mut config = FsConfig::default();
        config.cache.attr_ttl_ms = 1500;
        config.cache.entry_ttl_ms = 2500;
        config.cache.negative_ttl_ms = 3500;

        let fuse = AgentHarborFsFuse::new(config).expect("fuse init");
        assert_eq!(fuse.attr_ttl, Duration::from_millis(1500));
        assert_eq!(fuse.entry_ttl, Duration::from_millis(2500));
        assert_eq!(fuse.negative_ttl, Duration::from_millis(3500));
    }

    #[test]
    fn directory_rename_moves_cached_descendant_paths() {
        let mut fuse = AgentHarborFsFuse::new(FsConfig::default()).expect("fuse init");
        let dir_ino = fuse.record_path_for_node(b"/work/atomic_dir_a".to_vec(), 10);
        let child_ino = fuse.record_path_for_node(b"/work/atomic_dir_a/inner.txt".to_vec(), 11);
        let hardlinked_ino = fuse.record_path_for_node(b"/outside/original.txt".to_vec(), 12);
        fuse.record_hardlink_path(b"/work/atomic_dir_a/hardlink.txt".to_vec(), hardlinked_ino);

        fuse.move_descendant_path_mappings(b"/work/atomic_dir_a", b"/work/atomic_dir_b");

        assert_eq!(
            fuse.inode_to_path(dir_ino),
            Some(b"/work/atomic_dir_a".as_slice()),
            "the helper only moves descendants; rename moves the directory mapping separately"
        );
        assert_eq!(
            fuse.paths.get(b"/work/atomic_dir_b/inner.txt".as_slice()),
            Some(&child_ino)
        );
        assert_eq!(
            fuse.inode_to_path(child_ino),
            Some(b"/work/atomic_dir_b/inner.txt".as_slice())
        );
        assert!(!fuse.paths.contains_key(b"/work/atomic_dir_a/inner.txt".as_slice()));
        assert_eq!(
            fuse.paths.get(b"/work/atomic_dir_b/hardlink.txt".as_slice()),
            Some(&hardlinked_ino)
        );
        assert_eq!(
            fuse.inode_to_path(hardlinked_ino),
            Some(b"/outside/original.txt".as_slice()),
            "moving a hard-link path must not steal the inode's canonical path"
        );
    }

    #[test]
    fn successful_rename_recovers_when_source_mapping_was_forgotten() {
        let mut fuse = AgentHarborFsFuse::new(FsConfig::default()).expect("fuse init");
        let pid = fuse.internal_pid;

        fuse.core.mkdir(&pid, Path::new("/work"), 0o755).unwrap();
        fuse.core.mkdir(&pid, Path::new("/work/atomic_dir_a"), 0o755).unwrap();
        let handle = fuse
            .core
            .create(
                &pid,
                Path::new("/work/atomic_dir_a/inner.txt"),
                &OpenOptions {
                    write: true,
                    create: true,
                    ..OpenOptions::default()
                },
            )
            .unwrap();
        fuse.core.close(&pid, handle).unwrap();

        let (dir_node, _) =
            fuse.core.resolve_path_public(&pid, Path::new("/work/atomic_dir_a")).unwrap();
        let (child_node, _) = fuse
            .core
            .resolve_path_public(&pid, Path::new("/work/atomic_dir_a/inner.txt"))
            .unwrap();
        let dir_ino = fuse.fuse_ino_from_node(dir_node);
        let child_ino =
            fuse.record_path_for_node(b"/work/atomic_dir_a/inner.txt".to_vec(), child_node);

        fuse.core
            .rename(
                &pid,
                Path::new("/work/atomic_dir_a"),
                Path::new("/work/atomic_dir_b"),
            )
            .unwrap();
        fuse.record_successful_rename(
            &pid,
            b"/work/atomic_dir_a",
            b"/work/atomic_dir_b",
            Path::new("/work/atomic_dir_b"),
        );

        assert_eq!(
            fuse.paths.get(b"/work/atomic_dir_b".as_slice()),
            Some(&dir_ino)
        );
        assert_eq!(
            fuse.inode_to_path(dir_ino),
            Some(b"/work/atomic_dir_b".as_slice())
        );
        assert_eq!(
            fuse.paths.get(b"/work/atomic_dir_b/inner.txt".as_slice()),
            Some(&child_ino)
        );
        assert_eq!(
            fuse.inode_to_path(child_ino),
            Some(b"/work/atomic_dir_b/inner.txt".as_slice())
        );
        assert!(!fuse.paths.contains_key(b"/work/atomic_dir_a".as_slice()));
        assert!(!fuse.paths.contains_key(b"/work/atomic_dir_a/inner.txt".as_slice()));
    }

    #[test]
    fn storage_and_handle_errors_use_posix_errnos() {
        use std::io::Write as _;
        use std::path::PathBuf;
        use std::time::{SystemTime, UNIX_EPOCH};

        struct FailureLog(PathBuf);
        impl Drop for FailureLog {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "test log: {} ({size} bytes)",
                        self.0.display()
                    );
                }
            }
        }

        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        let log_path = log_dir.join(format!(
            "agentharborfs-fuse-host-errno-mapping-{}-{}.log",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
        ));
        let mut log = std::fs::File::create(&log_path).unwrap();
        let _failure_log = FailureLog(log_path);

        assert_eq!(errno_from_fs_error(&FsError::AccessDenied), EACCES);
        assert_eq!(errno_from_fs_error(&FsError::NotFound), ENOENT);
        assert_eq!(errno_from_fs_error(&FsError::InvalidArgument), EINVAL);
        assert_eq!(
            errno_from_fs_error(&FsError::TooManyOpenFiles),
            libc::EMFILE
        );
        assert_eq!(errno_from_fs_error(&FsError::NoSpace), libc::ENOSPC);
        assert_eq!(
            errno_from_fs_error(&FsError::Io(std::io::Error::other("injected"))),
            EIO
        );
        writeln!(log, "AccessDenied=EACCES NotFound=ENOENT InvalidArgument=EINVAL TooManyOpenFiles=EMFILE NoSpace=ENOSPC Io=EIO").unwrap();
    }

    #[test]
    fn branch_access_resolves_the_branch_relative_path() {
        let mut config = FsConfig::default();
        config.security.enforce_posix_permissions = true;
        let fuse = AgentHarborFsFuse::new(config).expect("fuse init");
        let pid = fuse.internal_pid;
        fuse.core.mkdir(&pid, Path::new("/workspace"), 0o755).expect("mkdir");
        let snapshot = fuse.core.snapshot_create(Some("access-base")).expect("snapshot");
        let branch = fuse
            .core
            .branch_create_from_snapshot(snapshot, Some("access-branch"))
            .expect("branch");
        let fuse_path = PathBuf::from(format!("/branches/{branch}/workspace"));

        assert!(
            fuse.core.check_path_access(&pid, &fuse_path, false, false, true).is_err(),
            "the virtual FUSE path is not a default-branch core path"
        );
        assert!(
            fuse.branch_check_path_access(&pid, &fuse_path, false, false, true).is_ok(),
            "branch-aware access must resolve /branches/<id> relative to that branch"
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
        let fuse = AgentHarborFsFuse::new(FsConfig::default()).expect("fuse init");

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

    /// Branch discovery is part of the mounted control-file contract used by
    /// `ah agent branch list`, not only an internal core operation.
    #[test]
    fn control_ioctl_branch_list_roundtrip() {
        let fuse = AgentHarborFsFuse::new(FsConfig::default()).expect("fuse init");
        let snapshot_id = fuse.core.snapshot_create(Some("branch-base")).expect("snapshot");
        let branch_id = fuse
            .core
            .branch_create_from_snapshot(snapshot_id, Some("worktree"))
            .expect("branch");

        let request = ControlRequest::branch_list();
        let framed_request = frame_request(request.as_ssz_bytes());
        let framed_response =
            fuse.handle_control_ioctl(&framed_request).expect("branch list response");
        let response = unframe_response(&framed_response);

        match ControlResponse::from_ssz_bytes(response).expect("decode branch list") {
            ControlResponse::BranchList(list) => {
                let branch = list
                    .branches
                    .iter()
                    .find(|branch| branch.id == branch_id.to_string().into_bytes())
                    .expect("created branch in response");
                assert_eq!(branch.name.as_deref(), Some(b"worktree".as_slice()));
                assert_eq!(branch.parent, snapshot_id.to_string().into_bytes());
            }
            other => panic!("unexpected response: {:?}", other),
        }
    }
}
