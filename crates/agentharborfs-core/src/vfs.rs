// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Virtual filesystem implementation for AgentHarborFS Core
//!
//! # Eager Upperization on writable open
//!
//! `open_in_branch` enforces the *Eager Upperization* contract from
//! the AgentHarborFS spec: whenever a handle is opened for write, append,
//! or truncate AND the underlying stream's `ContentId` is still
//! shared with another branch or snapshot, the core clones the
//! content (`storage.clone_cow`) *before* the handle is returned to
//! the caller.  The clone is recorded in the stream entry and the
//! shared `ContentId` is swapped for the new branch-private one
//! under the same `nodes` lock that produced the handle, so no
//! cross-branch observer can see the upper while it is being
//! materialised.
//!
//! The motivation is FUSE passthrough.  The FUSE adapter
//! (`agentharborfs-fuse-host::adapter`) hands the kernel a *backing-file*
//! reference via `FUSE_DEV_IOC_BACKING_OPEN`; once that reference is
//! taken, the kernel routes `write(2)` straight to the backing fd
//! with no userspace mediation.  If the backing fd referenced a
//! still-shared `ContentId`, a passthrough write would silently
//! mutate the content seen by snapshots and sibling branches —
//! violating CoW isolation in the most invisible way possible.
//! Pushing the clone-CoW into the open path makes the upperization
//! atomic with handle creation, so every subsequent code path
//! (passthrough, regular FUSE write, FSKit, FFI client) sees a
//! handle whose backing path is already branch-private.
//!
//! The rule is broader than just passthrough — it would apply
//! identically to any FFI client that takes a `handle_backing_path`
//! and writes to it out-of-band.  See `eager_upperize_for_write` for
//! the implementation, and `crates/agentharborfs-fuse-host/src/adapter.rs`
//! for the consumer-side contract.

// VFS metadata maps (nodes, branches, dir entries, snapshots, etc.)
// are queried on every lookup/getattr/create/rename/unlink/readdir
// op, dominating allocation and hashing time on metadata-heavy
// workloads.  ahash trades DoS-resistance for faster hashing; the
// keys here (NodeId, BranchId, names) come exclusively from the
// kernel-side FUSE pipeline, never from untrusted network input.
use ahash::{AHashMap as HashMap, AHashSet as HashSet};
use std::fs::OpenOptions as StdOpenOptions;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{FsError, FsResult};
use crate::platform;
use crate::storage::StorageBackend;
use crate::{
    AgentHarborFsSnapshotIdentifier, AgentHarborFsSnapshotMetadata, Attributes, BackstoreInfo,
    BranchId, BranchInfo, ContentId, DirEntry, FallocateMode, FileMode, FileTimes, FsConfig,
    FsStats, HandleId, LinkKind, LockKind, LockRange, MissingComponent, OpenOptions, QueriedByName,
    RenameReplace, ShareMode, SnapshotId, SnapshotInfoData, SpecialNodeKind, StreamSpec,
    WindowsOpenTarget,
};

use crate::{Backstore, ListingDotEntry, LowerFs, ObjectIdentity, ObjectMetadata};
#[cfg(feature = "events")]
use crate::{EventKind, EventSink, SubscriptionId};

// Import proto types for interpose operations
use agentharborfs_proto::messages::{StatData, StatfsData, TimespecData};

/// POSIX seconds and nanoseconds since 1970 as a `FILETIME` (100 ns since
/// 1601-01-01 UTC); 0 before 1601.
fn unix_to_filetime(secs: i64, nsec: u32) -> u64 {
    /// 100 ns intervals from 1601-01-01 to 1970-01-01.
    const EPOCH_DIFF: i64 = 116_444_736_000_000_000;
    secs.saturating_mul(10_000_000)
        .saturating_add(i64::from(nsec / 100))
        .saturating_add(EPOCH_DIFF)
        .max(0) as u64
}

/// The four times of an [`ObjectMetadata`] record as a node keeps them;
/// `None` when one is before 1970.
fn file_times_of(m: &ObjectMetadata) -> Option<FileTimes> {
    let (atime, atime_nsec) = filetime_to_unix(m.last_access_time)?;
    let (mtime, mtime_nsec) = filetime_to_unix(m.last_write_time)?;
    let (ctime, ctime_nsec) = filetime_to_unix(m.change_time)?;
    let (birthtime, birthtime_nsec) = filetime_to_unix(m.creation_time)?;
    let secs = |s: u64| i64::try_from(s).ok();
    Some(FileTimes {
        atime: secs(atime)?,
        atime_nsec,
        mtime: secs(mtime)?,
        mtime_nsec,
        ctime: secs(ctime)?,
        ctime_nsec,
        birthtime: secs(birthtime)?,
        birthtime_nsec,
    })
}

/// A `FILETIME` (100 ns since 1601-01-01 UTC) as POSIX seconds and
/// nanoseconds since 1970; `None` for one before 1970.
fn filetime_to_unix(time: u64) -> Option<(u64, u32)> {
    /// 100 ns intervals from 1601-01-01 to 1970-01-01.
    const EPOCH_DIFF: u64 = 116_444_736_000_000_000;
    let since = time.checked_sub(EPOCH_DIFF)?;
    Some((since / 10_000_000, (since % 10_000_000) as u32 * 100))
}

/// The most links one path may cross before resolution gives up with
/// `FsError::TooManySymlinks` — also how a link cycle ends.  Windows allows
/// "63 reparse points on any given path"
/// (<https://learn.microsoft.com/windows/win32/fileio/reparse-points>);
/// elsewhere this is Linux's `MAXSYMLINKS` (40).
#[cfg(windows)]
const MAX_LINK_HOPS: u32 = 63;
#[cfg(not(windows))]
const MAX_LINK_HOPS: u32 = 40;

/// How many lower-layer directories [`FsCore`] remembers as plain
/// directories (`lower_plain_dirs`) before it forgets them all and starts
/// over — a bound on memory for a workspace with very many directories,
/// paid for with one host query per directory when it is reached again.
const LOWER_DIR_CACHE_LIMIT: usize = 64 * 1024;
use tracing::{debug, info, warn};

/// Environment override for BumpAllocator backing files created without an
/// explicit device path.
///
/// FSKit capacity-mode backstores historically used the process temporary
/// directory. In the macOS app extension that resolves to the app container's
/// `Data/tmp`, so crashed test runs could leave many large sparse files outside
/// the repo. Test wrappers set this to a worktree-local directory under
/// `target/` and clean it before each run.
pub const ENV_BUMP_BACKING_DIR: &str = "AGENTHARBORFS_BUMP_BACKING_DIR";

// Directory file descriptor mapping for *at functions.
// Uses i64 for cross-platform compatibility (holds Unix RawFd or Windows HANDLE).
#[derive(Clone, Debug)]
pub struct DirfdMapping {
    /// Current working directory for AT_FDCWD resolution
    cwd: std::path::PathBuf,
    /// File descriptor/handle to path mappings
    fd_paths: HashMap<i64, std::path::PathBuf>,
}

impl DirfdMapping {
    pub fn new() -> Self {
        Self {
            cwd: std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("/")),
            fd_paths: HashMap::new(),
        }
    }

    /// Get the path for a directory file descriptor/handle
    pub fn get_path(&self, dirfd: i64) -> Option<&std::path::PathBuf> {
        self.fd_paths.get(&dirfd)
    }

    /// Set the path for a directory file descriptor/handle
    pub fn set_path(&mut self, dirfd: i64, path: std::path::PathBuf) {
        self.fd_paths.insert(dirfd, path);
    }

    /// Remove a directory file descriptor/handle mapping
    pub fn remove_path(&mut self, dirfd: i64) {
        self.fd_paths.remove(&dirfd);
    }

    /// Update current working directory
    pub fn set_cwd(&mut self, cwd: std::path::PathBuf) {
        self.cwd = cwd;
    }

    /// Get current working directory
    pub fn get_cwd(&self) -> &std::path::PathBuf {
        &self.cwd
    }

    /// Duplicate file descriptor/handle mapping
    pub fn dup_fd(&mut self, old_fd: i64, new_fd: i64) {
        if let Some(path) = self.fd_paths.get(&old_fd).cloned() {
            self.fd_paths.insert(new_fd, path);
        }
    }
}

impl Default for DirfdMapping {
    fn default() -> Self {
        Self::new()
    }
}

/// Internal node ID for filesystem nodes
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NodeId(pub(crate) u64);

/// How [`FsCore::rmdir`] removes a directory, decided by
/// `FsCore::plan_rmdir` before anything changes.
enum RmdirPlan {
    /// A host directory: a writable carve-out, or the session upper of an
    /// overlay-backed cache (`std::fs::remove_dir`).
    Host(PathBuf),
    /// The branch's node: a directory empty in the branch's merged view, or
    /// a directory link.
    Node {
        node_id: NodeId,
        parent_id: NodeId,
        name: String,
        branch: BranchId,
    },
    /// A directory link only the lower layer has: whited out, its target
    /// untouched.
    LowerLink,
    /// A plain directory only the lower layer has, empty in the branch's
    /// view: its backstore shadow removed and the name whited out.
    LowerDir,
}

#[derive(Clone, Copy, Debug)]
struct PosixMode {
    owner_uid: u32,
    owner_gid: u32,
    bits: u32,
}

#[derive(Clone, Copy, Debug)]
struct RequestedAccess {
    read: bool,
    write: bool,
    execute: bool,
}

/// Per-stream copy-on-write state
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamCowState {
    Clean,
    Dirty,
}

/// File stream metadata
#[derive(Clone, Debug)]
pub(crate) struct StreamState {
    pub content_id: ContentId,
    pub size: u64,
    cow_state: StreamCowState,
}

impl StreamState {
    pub fn new(content_id: ContentId, size: u64) -> Self {
        Self {
            content_id,
            size,
            cow_state: StreamCowState::Dirty,
        }
    }

    pub fn mark_clean(&mut self) {
        self.cow_state = StreamCowState::Clean;
    }

    pub fn mark_dirty(&mut self) {
        self.cow_state = StreamCowState::Dirty;
    }

    pub fn is_clean(&self) -> bool {
        matches!(self.cow_state, StreamCowState::Clean)
    }
}

/// Filesystem node types
#[derive(Clone, Debug)]
pub(crate) enum NodeKind {
    File {
        streams: HashMap<String, StreamState>, // stream_name -> stream metadata
    },
    Directory {
        children: HashMap<String, NodeId>,
    },
    Symlink {
        target: String,
        /// Which Windows link object this is (`LinkKind::Symlink` for every
        /// POSIX symbolic link).
        kind: LinkKind,
    },
}

/// The first character of the key a directory keeps an entry under when
/// its name is not UTF-8 ([`FsCore::raw_name_key`]): NUL, which no file
/// name holds, so no UTF-8 name's key starts with it.
const NON_UTF8_NAME_KEY_MARK: char = '\0';

/// Filesystem node
#[derive(Clone, Debug)]
pub(crate) struct Node {
    #[allow(dead_code)] // ID currently unused outside of debugging; kept for future referencing
    pub(crate) id: NodeId,
    pub kind: NodeKind,
    pub times: FileTimes,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub special_kind: Option<SpecialNodeKind>,
    pub xattrs: HashMap<String, Vec<u8>>, // Extended attributes
    pub acls: HashMap<u32, Vec<u8>>,      // ACLs by type (ACL_TYPE_EXTENDED, etc.)
    pub flags: u32,                       // BSD flags (UF_* flags)
    pub nlink: u32,
    /// Daemon-side cached metadata-only fd for workspace-passthrough
    /// files (Milestone 2, 2026-06-01).
    ///
    /// Populated by `fd_open`'s create branch when it opens a brand-
    /// new file on the workspace lower_dir: one fd is shipped to the
    /// caller via SCM_RIGHTS, a SECOND independent open is wrapped
    /// here so the daemon's `lstat`/`stat` paths can answer from
    /// `MetadataOnlyFd::fstat` instead of re-probing `lower_fs.stat`.
    ///
    /// `Arc` because `Node` is `Clone` (CoW path in
    /// `clone_node_cow_recursive`).  Sharing the cached fd across
    /// CoW clones is safe: every code path that touches the inner
    /// `MetadataOnlyFd` only calls offset-independent inode syscalls
    /// (see `MetadataOnlyFd` doc).  Cleared (via `take`) by the
    /// close-session per-node hook when the owning branch is dropped;
    /// the last `Arc` dropped closes the fd.
    #[cfg(unix)]
    pub passthrough_fd: Option<std::sync::Arc<crate::types::MetadataOnlyFd>>,
    /// Stable inode number to report for this node, overriding the
    /// default `node_id`-derived value.
    ///
    /// Set for nodes copied up from the lower layer (interpose overlay
    /// mode): a lower-only file has no upper node before it is opened,
    /// so the `lstat`/`stat` lower-fallback derives `st_ino` from a
    /// path hash (`simple_inode_from_path`). When the file is later
    /// copied up — even by a plain `O_RDONLY` open — a fresh node is
    /// created, and without this override the post-copy-up
    /// `fstat`/`stat` would switch to the `node_id`-derived inode.
    /// GNU `cp -r` performs `lstat -> open -> fstat` per file and
    /// aborts every file with "replaced while being copied" when the
    /// `(st_dev, st_ino)` pair changes across that sequence. Pinning
    /// the path-derived inode here keeps the pre- and post-copy-up
    /// identities equal. `None` for nodes created fresh in the upper
    /// layer, which legitimately use their `node_id` as the inode.
    pub stable_ino: Option<u64>,
    /// The host file index of the lower-layer object this node was copied up
    /// from, when that object had no other name: the node is the object the
    /// program was looking at, so it keeps the object's identity
    /// ([`ObjectIdentity::Host`]). `None` for a node created in the branch,
    /// and for a copy of a hard-linked object, which is a new file
    /// ([`ObjectIdentity::Node`]).
    pub host_identity: Option<u64>,
}

/// Handle types
#[derive(Debug)]
pub(crate) enum HandleType {
    File {
        options: OpenOptions,
        deleted: bool, // For delete-on-close semantics
    },
    Directory {
        /// Index into the listing's entries.
        position: usize,
        /// The directory's entries: taken at the first read of the handle,
        /// not at its open ([`DirListing`]).
        listing: DirListing,
        /// The directory of the branch the entries are listed from, for the
        /// identities of the objects they name
        /// ([`FsCore::readdir_all_with_identities`]); `None` for a listing
        /// of a host directory outside the workspace.
        listed: Option<(BranchId, PathBuf)>,
        /// The directory was removed while this handle held it: its node is
        /// kept for the handles that hold it, as a removed file's is
        /// (`File::deleted`), and goes with the last of them
        /// ([`FsCore::close`]).
        deleted: bool,
    },
}

impl HandleType {
    /// Whether the object this handle holds lost its last name while the
    /// handle held it ([`FsCore::mark_handles_deleted`]).
    fn deleted(&self) -> bool {
        match self {
            HandleType::File { deleted, .. } | HandleType::Directory { deleted, .. } => *deleted,
        }
    }
}

/// The entries of a directory handle.
///
/// An open of a directory lists nothing: the listing is taken by the first
/// read of the handle ([`FsCore::readdir`], [`FsCore::readdir_all`],
/// [`FsCore::readdir_snapshot`]) and is that handle's listing from then on.
/// A host file system lists a directory when a program enumerates it, not
/// when it opens it — and an enumeration is an access: NTFS, with
/// last-access updates on (`fsutil behavior query disablelastaccess`, the
/// default on a system volume), moves the directory's last-access time at
/// each one
/// (<https://learn.microsoft.com/windows/win32/sysinfo/file-times>,
/// <https://learn.microsoft.com/windows-server/administration/windows-commands/fsutil-behavior>).
/// An open only to read a directory's attributes — what a `stat` makes, and
/// every handle a program queries — must not move it, or the directory
/// reports a different last-access time by handle than by name
/// (`Local-Sandboxing-on-Windows.md` § 1.2 "A query by name"); it also
/// costs a full enumeration of the directory's layers per open.
#[derive(Debug)]
pub(crate) enum DirListing {
    /// Not listed yet: how to list it.
    Deferred(DirListingSource),
    /// The entries the first read of the handle listed.
    Taken(Vec<DirEntry>),
}

/// What a directory handle lists ([`DirListing::Deferred`]), each the way
/// [`FsCore::opendir`] / [`FsCore::opendir_in_branch`] opened it.
#[derive(Debug, Clone)]
pub(crate) enum DirListingSource {
    /// A host directory outside the workspace — or, for an overlay-backed
    /// cache directory, its session upper (`FsCore::opendir`).
    Host(PathBuf),
    /// A workspace directory as `pid` sees it ([`FsCore::readdir_plus`]).
    Workspace { pid: PID, path: PathBuf },
    /// A directory of `branch` (`FsCore::opendir_in_branch`).
    Branch {
        branch: BranchId,
        pid: PID,
        path: PathBuf,
    },
}

/// Open handle (file or directory)
#[derive(Debug)]
pub(crate) struct Handle {
    #[allow(dead_code)] // Handle ID reserved for future handle table queries
    pub(crate) id: HandleId,
    pub node_id: NodeId,
    /// The branch whose object table `node_id` is in. Object numbers are
    /// stable across snapshots and branches, so this is what names the
    /// object version the handle reads and writes.
    pub branch: BranchId,
    pub path: PathBuf, // Store the path for event emission
    pub kind: HandleType,
    /// PID of the process this handle was opened for.
    ///
    /// Recorded so the handle table can be reaped per process. Without it the
    /// table could only ever shrink via an explicit `close`, and the kernel
    /// reaps a dying process's HANDLEs without the interpose shim's
    /// `NtClose` hook ever running — so every process that exited while
    /// holding a handle leaked one for the daemon's lifetime. Against
    /// `FsLimits::max_open_handles` that is an unbounded leak in a long-lived
    /// daemon: `bench-nim`'s `koch boot` spawns thousands of short-lived
    /// gcc/cc1/as/ld processes, the table hit its 10000 cap partway through the
    /// run, and every subsequent `opendir` failed with `TooManyOpenFiles`
    /// (observed as `unable to open object pack directory: .git/objects/pack:
    /// Too many open files`).
    pub owner: u32,
}

/// Who owns the entry a directory operation removes or renames, and what it
/// is: all the sticky rule of [`FsCore::check_dir_permissions_for`] asks of
/// it. In a directory with `S_ISVTX` set, only the owner of the entry or of
/// the directory, or a privileged process, may remove or rename an entry
/// (POSIX `unlink(2)`, `EACCES`/`EPERM`, after XBD "Directory Protection":
/// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/unlink.html>).
///
/// Taken from the branch's node for an object of the branch, and for an
/// object only the lower layer has from that layer's attributes: the owner
/// `stat` reports for it, which an interposed copy-up keeps
/// ([`FsCore::register_lower_copyup_node`]).
#[derive(Clone, Copy, Debug)]
struct EntryOwner {
    uid: u32,
    /// `dir`, `file` or `symlink`, for the sticky trace.
    kind: &'static str,
}

impl EntryOwner {
    fn of_node(node: &Node) -> Self {
        EntryOwner {
            uid: node.uid,
            kind: match node.kind {
                NodeKind::Directory { .. } => "dir",
                NodeKind::File { .. } => "file",
                NodeKind::Symlink { .. } => "symlink",
            },
        }
    }

    fn of_lower(attrs: &Attributes) -> Self {
        EntryOwner {
            uid: attrs.uid,
            kind: if attrs.is_symlink {
                "symlink"
            } else if attrs.is_dir {
                "dir"
            } else {
                "file"
            },
        }
    }
}

#[cfg(test)]
impl Node {
    /// A file object with one empty default stream, for tests of the object
    /// tables.
    pub(crate) fn test_file(id: u64, mode: u32) -> Self {
        let mut streams = HashMap::new();
        streams.insert(String::new(), StreamState::new(ContentId(id), 0));
        Node {
            id: NodeId(id),
            kind: NodeKind::File { streams },
            times: FileTimes {
                atime: 0,
                atime_nsec: 0,
                mtime: 0,
                mtime_nsec: 0,
                ctime: 0,
                ctime_nsec: 0,
                birthtime: 0,
                birthtime_nsec: 0,
            },
            mode,
            uid: 0,
            gid: 0,
            special_kind: None,
            xattrs: HashMap::new(),
            acls: HashMap::new(),
            flags: 0,
            nlink: 1,
            stable_ino: None,
            host_identity: None,
            #[cfg(unix)]
            passthrough_fd: None,
        }
    }
}

/// Snapshot containing immutable tree state
#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    pub id: SnapshotId,
    pub root_id: NodeId,
    pub name: Option<String>,
    pub created_at_unix_ms: u64,
    /// The overlay state of the branch at the time of the snapshot: what it
    /// had deleted from, or hidden of, the lower layer, and whether it read
    /// the lower layer at all. A branch created from the snapshot starts
    /// with the same view.
    pub whiteouts: HashSet<PathBuf>,
    pub opaque_dirs: HashSet<PathBuf>,
    pub sealed_from_lower: bool,
    /// Taken by `branch_create_from_current` to share the source branch's
    /// state with the new one; not listed.
    pub implicit: bool,
    /// The branch this snapshot was taken of; `None` for a snapshot of the
    /// default branch, which is the lower layer
    /// (`AgentHarborFS-Snapshots-and-Branching.md` § Branch Identification).
    /// A branch made from the snapshot records it as its parent.
    pub source_branch: Option<BranchId>,
    /// The scopes this snapshot was created within (`created_within`,
    /// `AgentHarborFS-Control-Messages.md` § Bound control channels): the
    /// branch whose bound control channel created it, then the scope that
    /// branch was created within, and so on; empty when an unbound channel
    /// created it. It decides which bound channels may reach the snapshot.
    /// The whole chain is recorded, so it still answers after a branch in
    /// it is deleted.
    pub created_within: Vec<BranchId>,
}

/// Branch state containing a tree of nodes (writable clone of a snapshot)
#[derive(Clone, Debug)]
pub(crate) struct Branch {
    pub id: BranchId,
    pub root_id: NodeId,
    pub parent_snapshot: Option<SnapshotId>,
    /// The branch's genesis parent: the branch its snapshot was taken of,
    /// recorded once when the branch is made and never changed, also after
    /// the parent is deleted (D1, `specs/CLI/snapshot.md` § `ah branch
    /// create`, "Parent"). `None` for a blank branch and for a branch of a
    /// snapshot of the default branch.
    pub parent_branch: Option<BranchId>,
    /// The scopes this branch was created within, nearest first (see
    /// [`Snapshot::created_within`]). Scope follows the creator, which is
    /// not always the parent: the operator may branch a session's snapshot
    /// on an unbound channel.
    pub created_within: Vec<BranchId>,
    pub name: Option<String>,
    /// The materialization mode used when this branch was created.
    pub materialization_mode: crate::config::MaterializationMode,
    /// Whether this branch is "sealed" from lower layer visibility.
    /// When true, files not in the upper layer are NOT visible (Eager mode isolation).
    /// When false, files fall back to the lower layer (Lazy mode behavior).
    pub sealed_from_lower: bool,
    /// Paths that have been deleted from the lower layer (overlay whiteouts).
    /// When a file only exists in the lower layer and is unlinked, we record it here
    /// so that subsequent getattr/readdir calls don't resurrect it from lower.
    pub whiteouts: HashSet<PathBuf>,
    /// Directories the branch made where it had taken the name from the
    /// lower layer — removed the lower object (a link among them), renamed
    /// it away — and directories it renamed into place: *opaque*
    /// directories, overlayfs calls them
    /// (<https://docs.kernel.org/filesystems/overlayfs.html#whiteouts-and-opaque-directories>).
    /// Nothing the lower layer has at or below such a name is part of the
    /// branch's view: the directory is the branch's own object, new where it
    /// was made, everything it holds already moved with it where it was
    /// renamed to. Keyed like `whiteouts` ([`FsCore::whiteout_key`]).
    ///
    /// Unlike a whiteout, which also tells the routes that serve an upper
    /// object by name that the object was removed, this hides the LOWER layer
    /// alone: every route asks [`FsCore::lower_visible_in_branch`].
    pub opaque_dirs: HashSet<PathBuf>,
    /// Workspace's drive-relative POSIX prefix, e.g. `/ah/dev/agent-harbor`
    /// for a workspace at `D:\ah\dev\agent-harbor`.  The WinFsp host uses
    /// this to lay out the branch with the workspace files at the prefix
    /// path inside the branch (so a per-process device map can redirect
    /// the drive letter to the branch root and the child sees its CWD at
    /// the original host path).  `None` preserves the legacy "workspace
    /// at branch root" layout for non-Windows hosts and for tests that
    /// don't go through the sandbox.  See
    /// `specs/AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md`.
    pub workspace_prefix: Option<String>,
    /// Optional per-branch `PathPolicyConfig`.  When `Some`, every VFS
    /// access in this branch consults THIS policy tree first (workspace
    /// / writable-carveout / blacklisted lists, default-outside).
    /// When `None`, the host's `FsConfig.overlay.path_policy` applies
    /// (legacy behaviour for non-sandbox use).
    ///
    /// The sandbox always supplies a per-branch policy compiled from
    /// its CLI flags (`--mount-rw`, `--overlay`, `--blacklist`) plus
    /// platform-default sensitive paths so distinct sandbox sessions
    /// served by the same WinFsp host don't share a single host-wide
    /// policy.  See `specs/Sandboxing/Local-Sandboxing-on-Windows.md`
    /// §5.2.
    pub path_policy: Option<crate::config::PathPolicyConfig>,
}

/// Active byte-range lock
#[derive(Clone, Debug)]
pub(crate) struct ActiveLock {
    pub handle_id: HandleId,
    pub range: LockRange,
}

/// Lock manager for tracking byte-range locks per node
#[derive(Clone, Debug)]
pub(crate) struct LockManager {
    pub locks: HashMap<(BranchId, NodeId), Vec<ActiveLock>>,
}

/// Process identifier for type safety in the filesystem API.
/// All filesystem operations require a registered PID obtained via `register_process`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PID(pub(crate) u32);

impl PID {
    pub fn new(pid: u32) -> Self {
        Self(pid)
    }

    pub fn as_u32(&self) -> u32 {
        self.0
    }
}

/// User represents the security identity of a process (uid, gid, and groups)
#[derive(Clone, Debug)]
pub(crate) struct User {
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) groups: Vec<u32>,
}

/// Path category for access control and policy enforcement.
///
/// Public so downstream adapters (WinFsp host, FUSE host) can query
/// the classifier via [`FsCore::classify_path_for_branch`] and gate
/// per-entry-point read/write access on the returned category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathCategory {
    /// Inside the workspace - full overlay semantics
    Workspace,
    /// Overlay-backed cache (spec §5.2 row 2) — reads pass through to the
    /// host (surfacing pre-existing cache contents), writes copy-up into
    /// the session upper layer and are discarded at branch teardown.  The
    /// host copy is never mutated.  Distinct from [`WritableCarveout`],
    /// which mutates the host directly and persists past teardown.
    OverlayBackedCache,
    /// Outside workspace but in writable carve-outs - passthrough writes
    WritableCarveout,
    /// Outside workspace and read-only - passthrough reads, deny writes
    ReadOnlyPassthrough,
    /// Blacklisted - deny all access
    Blacklisted,
}

/// The main filesystem core implementation
/// Identifies one stream: the node it belongs to plus the stream name
/// (the default data stream, or a named alternate data stream).
type StreamKey = (BranchId, NodeId, String);

/// Serializes writes to a single stream. See [`FsCore::stream_write_locks`].
type StreamWriteLock = Arc<Mutex<()>>;

thread_local! {
    /// See [`FsCore::serve_vfs_paths_on_this_thread`].
    static SERVES_VFS_PATHS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A new core's overlay backstore, and the private directory that holds it
/// when the core made one ([`FsCore::new_core_backstore`]).
type CoreBackstore = (Option<Box<dyn Backstore>>, Option<tempfile::TempDir>);

pub struct FsCore {
    config: FsConfig,
    storage: Arc<dyn StorageBackend>,
    backstore: Option<Box<dyn Backstore>>, // Backstore for overlay operations
    /// The private directory an interpose core with an InMemory backstore
    /// keeps its upper in; removed with the core. See
    /// [`Self::new_core_backstore`].
    _interpose_upper_dir: Option<tempfile::TempDir>,
    lower_fs: Option<Box<dyn LowerFs>>, // Lower filesystem provider for overlay
    overlay_visible_subdir: Option<PathBuf>,
    nodes: Arc<Mutex<crate::node_tables::NodeTables>>,
    pub(crate) snapshots: Arc<Mutex<HashMap<SnapshotId, Snapshot>>>,
    pub(crate) branches: Arc<Mutex<HashMap<BranchId, Branch>>>,
    handles: Mutex<HashMap<HandleId, Handle>>,
    // Monotonic counters; never contended for read+modify because every
    // path that bumps them already holds an unrelated mutable lock, so
    // a relaxed atomic suffices and we drop the per-call mutex acquisition.
    next_node_id: Arc<std::sync::atomic::AtomicU64>,
    next_handle_id: std::sync::atomic::AtomicU64,
    /// The persistent store this core commits to, for a core opened with
    /// [`FsCore::open_persistent`] (`AgentHarborFS-Persistence.md`).
    persistence: Option<Arc<crate::persistence::Persistence>>,
    #[cfg(feature = "events")]
    next_subscription_id: Mutex<u64>,
    pub(crate) process_branches: Mutex<HashMap<u32, BranchId>>, // Process ID -> Branch ID mapping
    process_identities: Mutex<HashMap<u32, User>>,              // Process ID -> security identity
    process_children: Mutex<HashMap<u32, Vec<u32>>>,            // Parent PID -> list of child PIDs
    process_parents: Mutex<HashMap<u32, u32>>,                  // Child PID -> parent PID
    process_dirfd_mappings: Mutex<HashMap<u32, DirfdMapping>>, // Process ID -> directory fd mappings
    locks: Mutex<LockManager>,                                 // Byte-range lock manager
    /// Per-stream write serialization, so a write never has to hold a
    /// process-global lock across blocking storage I/O.
    ///
    /// `nodes` protects the node MAP. Holding it across
    /// `StorageBackend::write` (a real `seek`+`write_all` on the HostFs
    /// backend) makes every unrelated operation on the volume — getattr,
    /// lookup, readdir, resolve — queue behind that I/O, and turns any slow
    /// or re-entrant write into a whole-filesystem deadlock. On macOS/FSKit
    /// that is the "wedge": `mount`, `ps` and `find` block in the kernel
    /// because the extension's threads are all parked on one mutex.
    ///
    /// Writes to the SAME stream must still be serialized, because POSIX
    /// `O_APPEND` has to pick EOF and write there as one atomic step, and
    /// because two concurrent first-writes must not each copy-on-write the
    /// same shared content. This map provides exactly that scope and no more.
    ///
    /// Lock order is always: this stream lock FIRST, then `nodes` briefly.
    /// Never acquire a stream lock while holding `nodes`.
    stream_write_locks: Mutex<HashMap<StreamKey, StreamWriteLock>>,
    #[cfg(feature = "events")]
    event_subscriptions: Mutex<HashMap<SubscriptionId, Arc<dyn EventSink>>>,
    permissions_tracing_enabled: bool,
    /// Set once any link node has been created in any branch.  Link
    /// expansion (`expand_branch_links`) walks the branch on every path
    /// operation that can cross a link; this flag keeps that walk off the
    /// hot path of every session that never creates one.
    link_nodes_exist: std::sync::atomic::AtomicBool,
    /// Lower-layer directories a path walk has found to be plain
    /// directories, not links, by case-folded host path
    /// ([`Self::lower_link_at`]).  Every path an interpose operation names
    /// crosses the lower-layer directories above it, and each would cost a
    /// host query per operation; this keeps that to one query per directory
    /// per session.  The lower layer is the host workspace, which the
    /// session never changes; a directory the host replaces with a link
    /// during the session is seen as a directory until the session ends.
    /// Bounded by [`LOWER_DIR_CACHE_LIMIT`].
    lower_plain_dirs: Mutex<std::collections::HashSet<String>>,
    /// The workspace root's copy in the backstore given the lower root's
    /// attributes and times ([`Self::copy_up_root`]). The root's copy is
    /// the backstore root itself, which the session makes before anything
    /// else, so no copy-up gives it the host root's record as one gives
    /// every other directory's copy; this does, once, when the session's
    /// first process registers.
    root_copy_up: std::sync::Once,
}

impl Drop for FsCore {
    fn drop(&mut self) {
        if let Some(persistence) = self.persistence.take() {
            if let Err(error) = persistence.shutdown() {
                warn!(%error, "final AgentHarborFS commit failed");
            }
        }
    }
}

/// [`std::fs::create_dir_all`] that never asks the file system to create a
/// directory that is already there.
///
/// `create_dir_all` tries to create `path` first and only then asks whether
/// it was already a directory, and an attempt to create a name a directory
/// already holds is an access to that directory: NTFS, with last-access
/// updates on (`fsutil behavior query disablelastaccess` 0 or 2, the default
/// on a system volume), moves its last-access time even though the create
/// fails (measured on Windows 11 26200: `os.mkdir` of an existing `a\b`
/// moved `a`'s, a create of `a\b\f.txt` and a query of it did not;
/// <https://learn.microsoft.com/windows/win32/sysinfo/file-times>). Every
/// open of a workspace directory makes sure its backstore copy and the
/// directories above it are there, so with `create_dir_all` an open or a
/// create in `a\b` moved the time of `a`'s copy, which a query of `a` then
/// reported (`Local-Sandboxing-on-Windows.md` § 5.8 "File size and times").
/// This asks whether each directory is there first and creates only the
/// ones that are not, outermost first; a directory another thread makes in
/// between is taken as made.
fn make_dir_all(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() || path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        make_dir_all(parent)?;
    }
    match std::fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        Err(e) => Err(e),
    }
}

impl FsCore {
    /// Create a new FsCore instance with the given configuration
    pub fn new(config: FsConfig) -> FsResult<Self> {
        if matches!(
            config.backstore,
            crate::config::BackstoreMode::Persistent { .. }
        ) {
            return Self::open_persistent(config);
        }
        // Initialize storage backend based on backstore configuration
        let storage: Arc<dyn StorageBackend> = match &config.backstore {
            crate::config::BackstoreMode::Persistent { .. } => unreachable!("handled above"),
            crate::config::BackstoreMode::InMemory => Arc::new(
                crate::storage::InMemoryBackend::with_capacity(config.memory.max_bytes_in_memory),
            ),
            crate::config::BackstoreMode::HostFs { root, .. } => {
                Arc::new(crate::storage::HostFsBackend::new(root.clone())?)
            }
            crate::config::BackstoreMode::RamDisk { .. } => {
                // RamDisk creates an APFS volume for backstore, but uses in-memory for core storage
                Arc::new(crate::storage::InMemoryBackend::with_capacity(
                    config.memory.max_bytes_in_memory,
                ))
            }
            crate::config::BackstoreMode::BumpAllocator {
                device_path,
                block_size,
            } => Arc::new(crate::bump_allocator::BumpAllocatorBackend::new(
                device_path.clone(),
                *block_size,
            )?),
        };

        // Initialize backstore for overlay operations or standalone backstore modes
        let (backstore, interpose_upper_dir) = Self::new_core_backstore(&config)?;

        // Initialize lower filesystem if overlay is enabled
        let (lower_fs, overlay_visible_subdir) = if config.overlay.enabled {
            if let Some(lower_root) = &config.overlay.lower_root {
                let lower_fs = Some(crate::overlay::create_lower_fs(lower_root)?);
                (lower_fs, config.overlay.visible_subdir.clone())
            } else {
                return Err(FsError::InvalidArgument);
            }
        } else {
            (None, None)
        };

        let mut core = Self {
            config,
            storage,
            backstore,
            _interpose_upper_dir: interpose_upper_dir,
            lower_fs,
            nodes: Arc::new(Mutex::new(crate::node_tables::NodeTables::default())),
            snapshots: Arc::new(Mutex::new(HashMap::new())),
            branches: Arc::new(Mutex::new(HashMap::new())),
            handles: Mutex::new(HashMap::new()),
            next_node_id: Arc::new(std::sync::atomic::AtomicU64::new(3)),
            persistence: None,
            next_handle_id: std::sync::atomic::AtomicU64::new(1),
            link_nodes_exist: std::sync::atomic::AtomicBool::new(false),
            lower_plain_dirs: Mutex::new(std::collections::HashSet::new()),
            root_copy_up: std::sync::Once::new(),
            #[cfg(feature = "events")]
            next_subscription_id: Mutex::new(1),
            process_branches: Mutex::new(HashMap::new()), // No processes initially bound
            process_identities: Mutex::new(HashMap::new()), // No processes initially registered
            process_children: Mutex::new(HashMap::new()), // No process hierarchy initially
            process_parents: Mutex::new(HashMap::new()),  // No process hierarchy initially
            process_dirfd_mappings: Mutex::new(HashMap::new()), // No dirfd mappings initially
            locks: Mutex::new(LockManager {
                locks: HashMap::new(),
            }),
            stream_write_locks: Mutex::new(HashMap::new()),
            #[cfg(feature = "events")]
            event_subscriptions: Mutex::new(HashMap::new()),
            permissions_tracing_enabled: std::env::var("AGENTHARBORFS_TRACE_PERMISSIONS")
                .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
            overlay_visible_subdir,
        };

        // Create root directory
        core.create_root_directory()?;
        Ok(core)
    }

    /// The workspace's drive-relative POSIX prefix — see
    /// [`FsConfig::workspace_prefix`].
    pub fn workspace_prefix(&self) -> Option<String> {
        self.config.workspace_prefix()
    }

    /// Create a new FsCore instance with a custom storage backend (test-only)
    ///
    /// This constructor allows tests to inject mock storage backends for fault injection
    /// and error testing without going through the production storage initialization.
    ///
    /// # Arguments
    ///
    /// * `config` - Filesystem configuration
    /// * `storage` - Custom storage backend implementation (typically a mock)
    ///
    /// # Example
    ///
    /// ```ignore
    /// use agentharborfs_core::testing::mock_storage::{MockStorageBackend, FailureBehavior};
    /// use agentharborfs_core::storage::InMemoryBackend;
    ///
    /// let base = Arc::new(InMemoryBackend::new());
    /// let mock = Arc::new(MockStorageBackend::with_behavior(
    ///     base,
    ///     FailureBehavior::FailAfter { op: "write", count: 5, error: eio_error() }
    /// ));
    ///
    /// let core = FsCore::new_with_storage(FsConfig::default(), mock).unwrap();
    /// ```
    /// Open the persistent filesystem stored at `config`'s HostFs backstore
    /// root, creating it there if it does not exist yet
    /// (`specs/AgentHarborFS/AgentHarborFS-Persistence.md`).
    ///
    /// Every snapshot and branch committed by a previous owner of the store
    /// comes back with the same identifiers and contents. The store is
    /// owned exclusively while the returned core lives; changes are
    /// committed at the latest after [`crate::persistence::COMMIT_INTERVAL`],
    /// and immediately on `fsync`, on snapshot and branch operations, and
    /// when the core is dropped.
    pub fn open_persistent(config: FsConfig) -> FsResult<Self> {
        let root = match &config.backstore {
            crate::config::BackstoreMode::HostFs { root, .. }
            | crate::config::BackstoreMode::Persistent { root } => root,
            _ => return Err(FsError::InvalidArgument),
        };
        let root = root.clone();
        // Interposed content is kept in the store's blobs, like every
        // transport's (`AgentHarborFS-Persistence.md` § The interpose
        // transport). What still needs a host directory (the session-local
        // overlay-backed caches) lives beside the store's contents.
        let mut config = config;
        config.backstore = crate::config::BackstoreMode::Persistent { root: root.clone() };
        let fingerprint = format!(
            "case={:?};lower={:?};visible={:?}",
            config.case_sensitivity, config.overlay.lower_root, config.overlay.visible_subdir,
        );
        let backend = Arc::new(crate::storage::HostFsBackend::new(root.clone())?);
        let storage: Arc<dyn StorageBackend> = backend.clone();
        let mut core = Self::new_with_storage(config, storage)?;
        let (store, loaded) = crate::persist::Store::open(&root, &fingerprint)?;

        match loaded {
            Some(loaded) => {
                {
                    let mut nodes = core.nodes.lock().unwrap();
                    *nodes = crate::node_tables::NodeTables::default();
                    for (scope, table) in loaded.tables {
                        nodes.install_table(scope, table);
                    }
                    nodes.track_changes();
                }
                *core.branches.lock().unwrap() =
                    loaded.branches.into_iter().map(|b| (b.id, b)).collect();
                *core.snapshots.lock().unwrap() =
                    loaded.snapshots.into_iter().map(|sn| (sn.id, sn)).collect();
                core.next_node_id
                    .store(loaded.next_node_id, std::sync::atomic::Ordering::Relaxed);
                core.recover(&store, &backend)?;
            }
            None => {
                let mut store = store;
                let mut nodes = core.nodes.lock().unwrap();
                nodes.track_changes();
                // The default branch and its root directory are the store's
                // first contents.
                let root_id = core.branches.lock().unwrap()[&BranchId::DEFAULT].root_id;
                let root_node =
                    nodes.get(BranchId::DEFAULT, &root_id).cloned().ok_or(FsError::NotFound)?;
                nodes.insert(BranchId::DEFAULT, root_id, root_node);
                drop(nodes);
                let default_branch = core.branches.lock().unwrap()[&BranchId::DEFAULT].clone();
                store.create_branch(
                    &default_branch,
                    None,
                    core.next_node_id.load(std::sync::atomic::Ordering::Relaxed),
                )?;
                core.persistence = Some(crate::persistence::Persistence::new(
                    store,
                    core.nodes.clone(),
                    core.branches.clone(),
                    core.next_node_id.clone(),
                    core.storage.clone(),
                ));
                core.persistence.as_ref().unwrap().commit()?;
                return Ok(core);
            }
        }
        core.persistence = Some(crate::persistence::Persistence::new(
            store,
            core.nodes.clone(),
            core.branches.clone(),
            core.next_node_id.clone(),
            core.storage.clone(),
        ));
        Ok(core)
    }

    /// After reopening a store: drop the blobs nothing references (those of
    /// a transaction that never committed, of deleted branches and
    /// snapshots), take each branch stream's size from its blob (the kernel
    /// may have written past the last committed size through a passthrough
    /// descriptor), and note whether any link exists.
    fn recover(
        &self,
        store: &crate::persist::Store,
        backend: &crate::storage::HostFsBackend,
    ) -> FsResult<()> {
        let referenced = store.referenced_blobs()?;
        let mut removed = 0usize;
        for id in backend.blob_ids()? {
            if !referenced.contains(&id.0) {
                backend.remove_blob(id)?;
                removed += 1;
            }
        }
        let branch_ids: Vec<BranchId> = self.branches.lock().unwrap().keys().copied().collect();
        let mut nodes = self.nodes.lock().unwrap();
        let mut resized: Vec<(BranchId, NodeId, String, u64)> = Vec::new();
        let mut links = false;
        for branch in &branch_ids {
            let Some(table) = nodes.table(*branch) else {
                continue;
            };
            for (id, node) in table.iter() {
                match &node.kind {
                    NodeKind::File { streams } => {
                        for (name, stream) in streams {
                            if let Some(len) = backend.blob_len(stream.content_id) {
                                if len != stream.size {
                                    resized.push((*branch, *id, name.clone(), len));
                                }
                            }
                        }
                    }
                    NodeKind::Symlink { .. } => links = true,
                    NodeKind::Directory { .. } => {}
                }
            }
        }
        for (branch, id, name, len) in resized {
            if let Some(node) = nodes.get_mut(branch, &id) {
                if let NodeKind::File { streams } = &mut node.kind {
                    if let Some(stream) = streams.get_mut(&name) {
                        stream.size = len;
                    }
                }
            }
        }
        if links {
            self.link_nodes_exist.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        info!(removed_blobs = removed, "reopened AgentHarborFS store");
        Ok(())
    }

    /// Commit every pending change of a persistent core now. A no-op for a
    /// scratch core.
    pub fn commit(&self) -> FsResult<()> {
        match &self.persistence {
            Some(p) => p.commit(),
            None => Ok(()),
        }
    }

    /// The backstore a new core keeps its overlay upper in, for overlay
    /// operations or a standalone backstore mode.
    ///
    /// An interpose core forwards real descriptors and keeps its upper on
    /// disk; an InMemory backstore has no root on disk, so an interpose
    /// core configured with one gets a private directory for its upper,
    /// removed with the core. Without it, creates and copy-ups would land
    /// on the workspace path, which is the baseline (`AgentHarborFS.md` §
    /// Interpose Mode: Critical Requirements, "Read-only baseline").
    fn new_core_backstore(config: &FsConfig) -> FsResult<CoreBackstore> {
        if !(config.overlay.enabled
            || matches!(
                config.backstore,
                crate::config::BackstoreMode::RamDisk { .. }
            ))
        {
            return Ok((None, None));
        }
        if config.interpose.enabled
            && matches!(config.backstore, crate::config::BackstoreMode::InMemory)
        {
            let dir = tempfile::Builder::new()
                .prefix("agentharborfs-interpose-upper-")
                .tempdir()
                .map_err(FsError::Io)?;
            let backstore = crate::storage::HostFsBackstore::new(dir.path().to_path_buf(), false)?;
            return Ok((Some(Box::new(backstore)), Some(dir)));
        }
        Ok((
            Some(crate::storage::create_backstore(&config.backstore)?),
            None,
        ))
    }

    pub fn new_with_storage(config: FsConfig, storage: Arc<dyn StorageBackend>) -> FsResult<Self> {
        // Initialize backstore for overlay operations or standalone backstore modes
        let (backstore, interpose_upper_dir) = Self::new_core_backstore(&config)?;

        // Initialize lower filesystem if overlay is enabled
        let (lower_fs, overlay_visible_subdir) = if config.overlay.enabled {
            if let Some(lower_root) = &config.overlay.lower_root {
                let lower_fs = Some(crate::overlay::create_lower_fs(lower_root)?);
                (lower_fs, config.overlay.visible_subdir.clone())
            } else {
                return Err(FsError::InvalidArgument);
            }
        } else {
            (None, None)
        };

        let mut core = Self {
            config,
            storage,
            backstore,
            _interpose_upper_dir: interpose_upper_dir,
            lower_fs,
            nodes: Arc::new(Mutex::new(crate::node_tables::NodeTables::default())),
            snapshots: Arc::new(Mutex::new(HashMap::new())),
            branches: Arc::new(Mutex::new(HashMap::new())),
            handles: Mutex::new(HashMap::new()),
            next_node_id: Arc::new(std::sync::atomic::AtomicU64::new(3)),
            persistence: None,
            next_handle_id: std::sync::atomic::AtomicU64::new(1),
            link_nodes_exist: std::sync::atomic::AtomicBool::new(false),
            lower_plain_dirs: Mutex::new(std::collections::HashSet::new()),
            root_copy_up: std::sync::Once::new(),
            #[cfg(feature = "events")]
            next_subscription_id: Mutex::new(1),
            process_branches: Mutex::new(HashMap::new()),
            process_identities: Mutex::new(HashMap::new()),
            process_children: Mutex::new(HashMap::new()),
            process_parents: Mutex::new(HashMap::new()),
            process_dirfd_mappings: Mutex::new(HashMap::new()),
            locks: Mutex::new(LockManager {
                locks: HashMap::new(),
            }),
            stream_write_locks: Mutex::new(HashMap::new()),
            #[cfg(feature = "events")]
            event_subscriptions: Mutex::new(HashMap::new()),
            permissions_tracing_enabled: std::env::var("AGENTHARBORFS_TRACE_PERMISSIONS")
                .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
            overlay_visible_subdir,
        };

        // Create root directory
        core.create_root_directory()?;
        Ok(core)
    }

    /// Get information about the current backstore configuration
    pub fn get_backstore_info(&self) -> Option<BackstoreInfo> {
        self.backstore.as_ref().map(|backstore| BackstoreInfo {
            root_path: backstore.root_path(),
            supports_native_snapshots: backstore.supports_native_snapshots(),
            mount_point: backstore.mount_point(),
        })
    }

    /// Get a reference to the storage backend (crate-internal).
    pub(crate) fn storage(&self) -> Arc<dyn StorageBackend> {
        Arc::clone(&self.storage)
    }

    /// Get a reference to the node table (crate-internal).
    pub(crate) fn nodes(&self) -> &Mutex<crate::node_tables::NodeTables> {
        &self.nodes
    }

    #[cfg(test)]
    pub(crate) fn mutate_node_for_test(
        &self,
        pid: &PID,
        path: &Path,
        mutate: impl FnOnce(&mut Node),
    ) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        let (node_id, _) = self.resolve_path(pid, path)?;
        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
        mutate(node);
        Ok(())
    }

    /// Create a new FsCore instance with RamDisk backstore for testing
    ///
    /// This creates an APFS RAM disk and configures the FsCore to use it for backstore operations.
    /// Returns both the FsCore and a placeholder for cleanup.
    ///
    /// This function is only available on macOS and requires root privileges or appropriate entitlements.
    #[cfg(test)]
    pub fn new_ephemeral() -> FsResult<(Self, Box<dyn std::any::Any>)> {
        use crate::config::{
            BackstoreMode, CachePolicy, FsConfig, FsLimits, InterposeConfig, MemoryPolicy,
            OverlayConfig, SecurityPolicy,
        };

        let config = FsConfig {
            case_sensitivity: crate::config::CaseSensitivity::Sensitive,
            memory: MemoryPolicy {
                max_bytes_in_memory: Some(1024 * 1024 * 1024), // 1GB
                spill_directory: None,
            },
            limits: FsLimits {
                max_open_handles: 10000,
                max_branches: 1000,
                max_snapshots: 10000,
            },
            cache: CachePolicy {
                attr_ttl_ms: 1000,
                entry_ttl_ms: 1000,
                negative_ttl_ms: 1000,
                enable_readdir_plus: true,
                auto_cache: true,
                writeback_cache: false,
                direct_io: false,
                enable_passthrough: true,
            },
            enable_xattrs: true,
            enable_ads: false,
            track_events: false,
            security: SecurityPolicy::default(),
            backstore: BackstoreMode::RamDisk { size_mb: 128 }, // 128MB RAM disk for testing
            overlay: OverlayConfig::default(),
            interpose: InterposeConfig::default(),
        };

        let core = Self::new(config)?;
        // Return placeholder for cleanup - in practice, tests should manage ramdisk lifecycle
        Ok((core, Box::new(())))
    }

    fn create_root_directory(&mut self) -> FsResult<()> {
        let root_node_id = self.allocate_node_id();
        let (now_sec, now_nsec) = Self::current_time_components();

        let root_node = Node {
            id: root_node_id,
            kind: NodeKind::Directory {
                children: HashMap::new(),
            },
            times: FileTimes {
                atime: now_sec,
                atime_nsec: now_nsec,
                mtime: now_sec,
                mtime_nsec: now_nsec,
                ctime: now_sec,
                ctime_nsec: now_nsec,
                birthtime: now_sec,
                birthtime_nsec: now_nsec,
            },
            mode: 0o755,
            uid: self.config.security.default_uid,
            gid: self.config.security.default_gid,
            special_kind: None,
            xattrs: HashMap::new(),
            acls: HashMap::new(),
            flags: 0,
            nlink: 2, // root has '.' and '..'
            stable_ino: None,
            host_identity: None,
            #[cfg(unix)]
            passthrough_fd: None,
        };

        let default_branch = Branch {
            id: BranchId::DEFAULT,
            root_id: root_node_id,
            parent_snapshot: None, // Default branch has no parent snapshot
            parent_branch: None,
            created_within: Vec::new(),
            name: Some("default".to_string()),
            materialization_mode: self.config.overlay.materialization,
            // Default branch is NOT sealed - it uses normal overlay semantics
            sealed_from_lower: false,
            whiteouts: HashSet::new(),
            opaque_dirs: HashSet::new(),
            workspace_prefix: None,
            path_policy: None,
        };

        self.nodes.lock().unwrap().insert(BranchId::DEFAULT, root_node_id, root_node);
        self.branches.lock().unwrap().insert(default_branch.id, default_branch);

        Ok(())
    }

    fn allocate_node_id(&self) -> NodeId {
        NodeId(self.next_node_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }

    fn allocate_handle_id(&self) -> HandleId {
        HandleId::new(self.next_handle_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }

    /// Register a newly allocated file or directory handle without allowing
    /// concurrent opens to exceed the configured filesystem-wide limit.
    ///
    /// The limit check and insertion deliberately happen while holding the
    /// same mutex. A separate preflight check would allow several callers to
    /// observe spare capacity and collectively oversubscribe the table.
    fn insert_handle(&self, handle: Handle) -> FsResult<()> {
        let mut handles = self.handles.lock().unwrap();
        if handles.len() >= self.config.limits.max_open_handles as usize {
            return Err(FsError::TooManyOpenFiles);
        }
        handles.insert(handle.id, handle);
        Ok(())
    }

    fn current_timestamp() -> i64 {
        Self::current_time_components().0
    }

    fn current_timestamp_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_else(|_| std::time::Duration::from_secs(0))
            .as_millis() as u64
    }

    fn current_time_components() -> (i64, u32) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_else(|_| std::time::Duration::from_secs(0));
        (now.as_secs() as i64, now.subsec_nanos())
    }

    fn current_process_id() -> u32 {
        std::process::id()
    }

    /// Check if overlay mode is enabled
    fn is_overlay_enabled(&self) -> bool {
        self.config.overlay.enabled
    }

    /// Check if the given process's branch is sealed from lower layer visibility.
    /// When sealed, files not in the upper layer are NOT visible (Eager mode isolation).
    fn is_branch_sealed_for_pid(&self, pid: &PID) -> bool {
        let process_branches = self.process_branches.lock().unwrap();
        if let Some(branch_id) = process_branches.get(&pid.0) {
            let branches = self.branches.lock().unwrap();
            if let Some(branch) = branches.get(branch_id) {
                return branch.sealed_from_lower;
            }
        }
        // Default branch or not found - check default branch
        let branches = self.branches.lock().unwrap();
        branches.get(&BranchId::DEFAULT).map(|b| b.sealed_from_lower).unwrap_or(false)
    }

    /// Check if a branch is sealed (doesn't fallback to lower layer)
    fn is_branch_sealed(&self, branch_id: BranchId) -> bool {
        let branches = self.branches.lock().unwrap();
        branches.get(&branch_id).map(|b| b.sealed_from_lower).unwrap_or(false)
    }

    /// Check if lower layer fallback should be used for the given process.
    /// Returns false if the branch is sealed (Eager/CloneEager), true otherwise.
    fn should_fallback_to_lower(&self, pid: &PID) -> bool {
        self.is_overlay_enabled() && !self.is_branch_sealed_for_pid(pid)
    }

    /// Check if lower layer fallback should be used for the given branch.
    /// Returns false if the branch is sealed (Eager/CloneEager), true otherwise.
    fn should_fallback_to_lower_for_branch(&self, branch_id: BranchId) -> bool {
        self.is_overlay_enabled() && !self.is_branch_sealed(branch_id)
    }

    /// Check if a path has an upper entry in the current branch
    pub fn has_upper_entry(&self, pid: &PID, path: &Path) -> FsResult<bool> {
        if !self.is_overlay_enabled() {
            return Ok(false);
        }

        // Try to resolve the path - if it succeeds, there's an upper entry
        match self.resolve_path(pid, path) {
            Ok(_) => Ok(true),
            Err(FsError::NotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Does this path name a file that the overlay's LOWER layer provides —
    /// whether or not it has since been copied up into the upper layer?
    ///
    /// Adapters need this to keep a file's identity STABLE across copy-up.
    /// FSKit (and any adapter that binds kernel vnode identity to the id we
    /// report) must return the same identity for a path before and after the
    /// first write: on macOS, an identity that changes under the kernel makes
    /// it silently stop dispatching `removeItem`, so `unlink()` returns
    /// success having done nothing and the file appears to resurrect.
    ///
    /// Deliberately independent of whether an upper node exists — that is the
    /// whole point. It answers "did this path originate below?", which does
    /// not change when the file is copied up, rather than "where does this
    /// path live right now?", which does.
    ///
    /// Whiteouts count as absent: a deleted lower entry no longer provides the
    /// path, so a file later recreated there is a genuinely new file and is
    /// entitled to a fresh identity.
    pub fn lower_layer_provides(&self, pid: &PID, path: &Path) -> bool {
        self.lower_stat_in_branch(self.branch_for_process(pid), path).is_ok()
    }

    /// The lower layer's object at `path` as `branch` sees it: its
    /// attributes, or [`FsError::NotFound`] when the branch reads no lower
    /// layer (none is configured, or the branch is sealed from it), has
    /// whited the name out — deleted the file, removed the directory or the
    /// link, renamed it away — or the lower layer has nothing there.
    ///
    /// `path` is a workspace path as an interposed process names it, or a
    /// VFS path; the whiteout is looked up under its canonical key
    /// ([`Self::whiteout_key`]) either way.
    ///
    /// Every route that may serve, copy up or register a node for a lower
    /// object by name asks this rather than the lower layer itself: a
    /// whiteout is the branch's statement that the object is gone, and a
    /// route that skips it brings the object back for that route alone —
    /// an open that finds a removed directory, a second removal that
    /// succeeds, an exclusive create that finds the name taken
    /// (`specs/AgentHarborFS/AgentHarborFS.md` § "Copy-up Triggers &
    /// Whiteouts"; `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2).
    fn lower_stat_in_branch(&self, branch: BranchId, path: &Path) -> FsResult<Attributes> {
        if !self.lower_visible_in_branch(branch, path) {
            return Err(FsError::NotFound);
        }
        self.lower_fs.as_ref().ok_or(FsError::NotFound)?.stat(path)
    }

    /// Is the lower layer's object at `path` — whatever the host has there,
    /// if anything — part of `branch`'s view?
    ///
    /// Not when the branch reads no lower layer (overlay off, or the branch
    /// sealed from it), and not when the branch took the name or one of the
    /// directories above it from the lower layer: whited it out (deleted
    /// the file, removed the directory or the link, renamed it away), or
    /// made or renamed its own directory there (`Branch::opaque_dirs`).
    /// A whiteout hides everything below the name too: nothing is below a
    /// removed object, though the host still has what was there. An opaque
    /// directory hides the lower layer at and below its name: it is a new
    /// object of the branch, and nothing of what the host had there shows
    /// through it — overlayfs's opaque directory
    /// (<https://docs.kernel.org/filesystems/overlayfs.html#whiteouts-and-opaque-directories>).
    ///
    /// The one statement of the branch's mask over the lower layer: every
    /// route that serves, lists, copies up or registers a node for a lower
    /// object by name asks it, through [`Self::lower_stat_in_branch`] and
    /// [`Self::lower_entries_in_branch`] where it reads the object. A route
    /// that asks a narrower question — the exact name's whiteout alone —
    /// shows what the branch took for that route only: until 2026-10-07 a
    /// directory made where a host junction was removed listed the
    /// junction target's entries, and could not be removed
    /// (`specs/AgentHarborFS/AgentHarborFS.md` § "Copy-up Triggers &
    /// Whiteouts"; `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2).
    fn lower_visible_in_branch(&self, branch: BranchId, path: &Path) -> bool {
        if !self.should_fallback_to_lower_for_branch(branch) {
            return false;
        }
        let key = self.whiteout_key(path);
        let branches = self.branches.lock().unwrap();
        let Some(b) = branches.get(&branch) else {
            return true;
        };
        if b.whiteouts.is_empty() && b.opaque_dirs.is_empty() {
            return true;
        }
        !key.ancestors()
            .any(|name| b.whiteouts.contains(name) || b.opaque_dirs.contains(name))
    }

    /// [`Self::lower_visible_in_branch`] in the branch `pid` is bound to.
    fn lower_visible(&self, pid: &PID, path: &Path) -> bool {
        self.lower_visible_in_branch(self.branch_for_process(pid), path)
    }

    /// The lower layer's entries of the directory `dir` that are part of
    /// `branch`'s view: [`FsError::NotFound`] when the directory itself is
    /// not ([`Self::lower_visible_in_branch`]), else the host's entries
    /// minus the names the branch whited out. Every merged listing reads the
    /// lower layer through this, so a listing and a lookup of a name in it
    /// cannot disagree.
    fn lower_entries_in_branch(&self, branch: BranchId, dir: &Path) -> FsResult<Vec<DirEntry>> {
        if !self.lower_visible_in_branch(branch, dir) {
            return Err(FsError::NotFound);
        }
        let entries = self.lower_fs.as_ref().ok_or(FsError::NotFound)?.readdir(dir)?;
        Ok(entries
            .into_iter()
            .filter(|entry| !self.is_whiteout_in_branch(branch, &dir.join(&entry.name)))
            .collect())
    }

    /// The branch made a new object at `path`, which it may have taken from
    /// the lower layer before: the whiteout goes — every route that serves
    /// a branch object by name honours it, and would hide the new one — and
    /// a new directory is opaque, so nothing the lower layer still has at or
    /// below the name shows through it ([`Self::lower_visible_in_branch`]).
    /// A directory made where the branch took nothing is not: an overlay
    /// directory made over nothing merges with whatever the lower layer
    /// gains there, as overlayfs's does.
    fn branch_made_object_at(&self, branch: BranchId, path: &Path, is_dir: bool) {
        let key = self.whiteout_key(path);
        let mut branches = self.branches.lock().unwrap();
        if let Some(b) = branches.get_mut(&branch) {
            if b.whiteouts.remove(&key) && is_dir {
                // The whiteouts below the name hid lower objects the opaque
                // directory hides now.
                b.whiteouts.retain(|name| !name.starts_with(&key));
                b.opaque_dirs.insert(key);
            }
        }
    }

    /// The branch's object at `path` is gone — removed, or renamed away
    /// (`moved_to`, its new name): the lower layer's object of that name, if
    /// the branch could see one, or the one an opaque directory there hid,
    /// is whited out so it does not come back; and the opaque directories
    /// at and below `path` go, or move with the object to `moved_to`.
    fn branch_object_left(&self, branch: BranchId, path: &Path, moved_to: Option<&Path>) {
        let key = self.whiteout_key(path);
        let new_key = moved_to.map(|to| self.whiteout_key(to));
        // Asked before the lock: `LowerFs::stat` is host I/O.
        let reads_lower = self.should_fallback_to_lower_for_branch(branch);
        let lower_has_object = self.lower_visible_in_branch(branch, path)
            && self.lower_fs.as_ref().is_some_and(|lower| lower.stat(path).is_ok());
        let mut branches = self.branches.lock().unwrap();
        let Some(b) = branches.get_mut(&branch) else {
            return;
        };
        let was_opaque = b.opaque_dirs.contains(&key);
        let moved: Vec<PathBuf> =
            b.opaque_dirs.iter().filter(|name| name.starts_with(&key)).cloned().collect();
        for name in moved {
            b.opaque_dirs.remove(&name);
            if let Some(new_key) = &new_key {
                let below = name.strip_prefix(&key).unwrap_or(Path::new(""));
                b.opaque_dirs.insert(if below.as_os_str().is_empty() {
                    new_key.clone()
                } else {
                    new_key.join(below)
                });
            }
        }
        if (was_opaque || lower_has_object) && reads_lower {
            b.whiteouts.insert(key);
        }
    }

    /// Make every lower object in `branch`'s view of the directory `path` —
    /// at any depth — an object of the branch, and each directory on the way
    /// opaque, so the directory's view no longer reads the lower layer at
    /// all. A rename moves the branch's objects; the lower layer's stay where
    /// the host has them, so this runs before a directory is renamed, and the
    /// renamed directory holds at its new name what it held at its old one.
    ///
    /// The trade-off is overlayfs's without `redirect_dir`, where `rename(2)`
    /// of such a directory fails `EXDEV` and `mv` copies it
    /// (<https://docs.kernel.org/filesystems/overlayfs.html#renaming-directories>):
    /// the copy is made here, because `MoveFileExW` and `rename(2)` do not
    /// fall back to one. It costs the subtree's bytes once (a clone where
    /// the backstore can make one), the first time the directory moves.
    /// Recording a redirect instead would cost nothing at rename time but
    /// every lower read below the new name would have to follow it.
    ///
    /// Iterative, as `populate_vfs_from_lower` is: the WinFsp dispatcher
    /// threads this runs on have a 1 MB stack.
    fn materialize_lower_tree(&self, branch: BranchId, pid: &PID, path: &Path) -> FsResult<()> {
        let user_opt = self.user_for_process(pid);
        let mut to_visit = vec![path.to_path_buf()];
        // Marked opaque only once the whole subtree is the branch's: an
        // opaque directory hides the lower layer below it from the walk too.
        let mut visited = Vec::new();
        while let Some(dir) = to_visit.pop() {
            let entries = match self.lower_entries_in_branch(branch, &dir) {
                Ok(entries) => entries,
                Err(FsError::NotFound) => Vec::new(),
                Err(FsError::Io(e)) if e.kind() == io::ErrorKind::NotADirectory => Vec::new(),
                Err(e) => return Err(e),
            };
            for entry in entries {
                let child = dir.join(&entry.name);
                let is_directory = match self.resolve_path_impl(branch, &child, user_opt.clone()) {
                    // The branch's own object shadows the lower one; a
                    // directory of the branch may still show lower entries.
                    Ok((node_id, _)) => matches!(
                        self.nodes.lock().unwrap().get(branch, &node_id).map(|n| &n.kind),
                        Some(NodeKind::Directory { .. })
                    ),
                    Err(FsError::NotFound) => {
                        self.copy_up_for_move(branch, pid, &child)?;
                        entry.is_dir && !entry.is_symlink
                    }
                    Err(e) => return Err(e),
                };
                if is_directory {
                    to_visit.push(child);
                }
            }
            visited.push(self.whiteout_key(&dir));
        }
        if let Some(b) = self.branches.lock().unwrap().get_mut(&branch) {
            b.opaque_dirs.extend(visited);
        }
        Ok(())
    }

    /// Copy the lower object at `path` up into `branch` for
    /// [`Self::materialize_lower_tree`], the way the branch serves it: in an
    /// interpose session with a HostFs backstore, as the interposed open
    /// copies it (`fd_open_windows_resolve_expanded`) — the object's copy at
    /// its backstore path, which is what the session's opens are served from
    /// — and otherwise as [`Self::copy_up_from_lower`] does. A link is a link
    /// node either way, never a copy of what it points to.
    fn copy_up_for_move(&self, branch: BranchId, pid: &PID, path: &Path) -> FsResult<()> {
        let attrs = self.lower_stat_in_branch(branch, path)?;
        let interposed = self.interpose_upper()
            && !attrs.is_symlink
            && self.backstore.as_ref().is_some_and(|b| !b.root_path().as_os_str().is_empty());
        if !interposed {
            return self.copy_up_from_lower_in_branch(branch, pid, path);
        }
        let vfs_path = self.effective_vfs_path(path)?;
        let upper_path = self.backstore_path_for_vfs_path(&vfs_path).ok_or(FsError::Unsupported)?;
        // Copied up as an open copies it up (`copy_up_directory_chain`,
        // `keeping_parent_times`): the copy-up is not the rename, and moves
        // no directory's times.
        if attrs.is_dir {
            self.copy_up_directory_chain(branch, &vfs_path)?;
        } else {
            let lower_root =
                self.config.overlay.lower_root.as_ref().ok_or(FsError::InvalidArgument)?;
            let lower_path = lower_root.join(vfs_path.strip_prefix("/").unwrap_or(&vfs_path));
            self.copy_up_directory_chain(branch, vfs_path.parent().unwrap_or(Path::new("/")))?;
            // A rename cannot decline: the bytes move with the name.
            self.keeping_parent_times(&upper_path, || {
                self.fd_open_copy_up(&lower_path, &upper_path, attrs.len, false)
            })?;
        }
        self.register_lower_copyup_node(pid, path, &vfs_path, &attrs)
    }

    /// May an object be renamed onto `path`, which the branch has no node
    /// for? Only as onto the lower layer's object there, if the branch sees
    /// one, by the rules of `rename(2)`: a directory replaces only an empty
    /// directory — empty in the branch's merged view, as `rmdir` judges it —
    /// and a file only a file
    /// (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/rename.html>).
    /// Without this a rename over a lower directory the branch still shows
    /// entries of would hide them: the renamed directory is opaque there.
    fn check_rename_onto_lower_object(
        &self,
        branch: BranchId,
        src_is_dir: bool,
        path: &Path,
    ) -> FsResult<()> {
        let Ok(attrs) = self.lower_stat_in_branch(branch, path) else {
            return Ok(());
        };
        let dest_is_dir = attrs.is_dir && !attrs.is_symlink;
        match (src_is_dir, dest_is_dir) {
            (true, true) if self.branch_directory_has_entries(branch, path, None)? => {
                Err(FsError::Busy)
            }
            (true, false) => Err(FsError::NotADirectory),
            (false, true) => Err(FsError::IsADirectory),
            _ => Ok(()),
        }
    }

    /// Whether a Windows rename of an object (a directory when `src_is_dir`)
    /// may take the name `target.path` from what is there, by NTFS's rules
    /// ([`RenameReplace`]): nothing there, or a case-only rename, is not
    /// asked about. What is there is the branch's node, else the lower
    /// layer's object the branch still shows. The open state of a file is
    /// [`Self::check_windows_rename_target_open`]'s.
    fn check_windows_rename_target<F: FnOnce() -> Option<u32>>(
        &self,
        src_is_dir: bool,
        target: WindowsRenameTarget<'_, F>,
        how: RenameReplace,
    ) -> FsResult<()> {
        const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
        let RenameReplace::Windows {
            replace_if_exists,
            posix_semantics,
            ignore_readonly_attribute,
        } = how
        else {
            return Ok(());
        };
        let (is_dir, children) = match target.node {
            Some(node) => match &node.kind {
                NodeKind::Directory { children } => (true, Some(children)),
                // A directory link is a directory to Win32.
                NodeKind::Symlink { kind, .. } => (kind.is_directory(), None),
                _ => (false, None),
            },
            None => match self.lower_stat_in_branch(target.branch, target.path) {
                Ok(attrs) => (attrs.is_dir, None),
                Err(_) => return Ok(()),
            },
        };
        if !replace_if_exists {
            return Err(FsError::AlreadyExists);
        }
        let attributes = target.attributes;
        let read_only = move || {
            !is_dir
                && !ignore_readonly_attribute
                && attributes().is_some_and(|a| a & FILE_ATTRIBUTE_READONLY != 0)
        };
        if !posix_semantics {
            // A file or a directory replaces a file, and nothing else.
            if is_dir || read_only() {
                return Err(FsError::AccessDenied);
            }
            return Ok(());
        }
        if src_is_dir {
            if !is_dir {
                return Err(FsError::NotADirectory);
            }
            if self.branch_directory_has_entries(target.branch, target.path, children)? {
                return Err(FsError::DirectoryNotEmpty);
            }
            return Ok(());
        }
        if is_dir {
            return Err(FsError::IsADirectory);
        }
        if read_only() {
            return Err(FsError::AccessDenied);
        }
        Ok(())
    }

    /// Whether a Windows rename may replace the branch file `node` at `new`
    /// while it is open: on NTFS a replacing rename onto an open file fails
    /// `STATUS_ACCESS_DENIED`, and one with POSIX semantics replaces it — its
    /// opens keep the replaced file — unless one of them does not share
    /// delete (`STATUS_SHARING_VIOLATION`). In an interpose session every
    /// open of a branch file is an open of its copy in the backstore, so the
    /// copy's open state is the file's ([`crate::win_host_object::open_state`]).
    #[cfg(windows)]
    fn check_windows_rename_target_open(
        &self,
        new: &Path,
        node: Option<&Node>,
        how: RenameReplace,
    ) -> FsResult<()> {
        use crate::win_host_object::OpenState;
        let RenameReplace::Windows {
            posix_semantics, ..
        } = how
        else {
            return Ok(());
        };
        if !self.interpose_upper() || !matches!(node.map(|n| &n.kind), Some(NodeKind::File { .. }))
        {
            return Ok(());
        }
        let Some(upper) = self.interpose_upper_path(new)? else {
            return Ok(());
        };
        match crate::win_host_object::open_state(&upper) {
            OpenState::Closed => Ok(()),
            OpenState::SharesDelete if posix_semantics => Ok(()),
            OpenState::SharesDelete => Err(FsError::AccessDenied),
            OpenState::DeniesDelete if posix_semantics => Err(FsError::Busy),
            OpenState::DeniesDelete => Err(FsError::AccessDenied),
        }
    }

    /// The host object a sandboxed process's open of `path` is an open of, in
    /// an interpose session (`pid`'s view; links of the branch followed, the
    /// final one not): for a workspace object, its copy in the backstore —
    /// every open of a workspace object is served on a handle on that copy
    /// (`Local-Sandboxing-on-Windows.md` § 5.8 "File identity"), so the
    /// kernel's handles on it are the object's opens, in every process — and
    /// for a writable carve-out the host object itself. `None` for any other
    /// path, or outside an interpose session.
    ///
    /// The kernel then answers for the object what the overlay cannot know:
    /// whether a handle of any open of it is still held. A delete completed
    /// at one open's last close waits on it
    /// ([`crate::win_host_object::mark_for_delete`]).
    #[cfg(windows)]
    pub fn host_object_of(&self, pid: &PID, path: &Path) -> Option<PathBuf> {
        if !self.interpose_upper() {
            return None;
        }
        let expanded = self.expand_links_for(pid, path, false).ok()?;
        match self.classify_path(self.branch_for_process(pid), &expanded) {
            PathCategory::Workspace => self.interpose_upper_path(&expanded).ok().flatten(),
            PathCategory::WritableCarveout => Some(expanded),
            _ => None,
        }
    }

    #[cfg(not(windows))]
    fn check_windows_rename_target_open(
        &self,
        _new: &Path,
        _node: Option<&Node>,
        _how: RenameReplace,
    ) -> FsResult<()> {
        Ok(())
    }

    /// Rename the backstore copy `old_upper` to `new_upper` in one call that
    /// replaces what is there — with POSIX semantics, so a copy a sandboxed
    /// process holds open is replaced as the host replaces an open file
    /// (the open keeps reading the replaced one), except where a directory
    /// replaces a file, which NTFS refuses with them — and that renames a
    /// copy whose name only changes case. `false` when it could not, and the
    /// caller falls back to removing and renaming.
    #[cfg(windows)]
    fn rename_backstore_copy(old_upper: &Path, new_upper: &Path) -> bool {
        let src_is_dir = fs::symlink_metadata(old_upper).is_ok_and(|m| m.is_dir());
        let dst_is_file = fs::symlink_metadata(new_upper).is_ok_and(|m| !m.is_dir());
        let posix = !(src_is_dir && dst_is_file);
        match crate::win_host_object::rename_replacing(old_upper, new_upper, posix) {
            Ok(()) => true,
            Err(e) => {
                tracing::debug!(
                    "replacing rename of backstore copy {:?} to {:?} failed: {}",
                    old_upper,
                    new_upper,
                    e
                );
                false
            }
        }
    }

    /// Whether the volume of the lower layer (the host workspace) is ReFS.
    /// Where NTFS and ReFS answer a rename differently — a case-only rename
    /// with POSIX semantics and no replace, a rename onto a delete-pending
    /// name — the session answers as the workspace's own file system does
    /// (measured with `rename_probe` on both, 2026-10-08). Every other file
    /// system is answered as NTFS; one query per volume.
    pub fn lower_volume_is_refs(&self) -> bool {
        #[cfg(windows)]
        {
            use std::collections::HashMap as StdHashMap;
            use std::sync::OnceLock;
            static CACHE: OnceLock<Mutex<StdHashMap<PathBuf, bool>>> = OnceLock::new();
            let Some(root) = self.config.overlay.lower_root.as_ref() else {
                return false;
            };
            let cache = CACHE.get_or_init(|| Mutex::new(StdHashMap::new()));
            if let Some(&refs) = cache.lock().unwrap().get(root) {
                return refs;
            }
            let refs = crate::reflink::windows_volume_is_refs(root);
            cache.lock().unwrap().insert(root.clone(), refs);
            refs
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Whether a case-only Windows rename (`how`) of an object is refused:
    /// NTFS answers one with POSIX semantics and without
    /// `FILE_RENAME_REPLACE_IF_EXISTS` as a collision with the object itself
    /// (`STATUS_OBJECT_NAME_COLLISION`); ReFS, and every other combination
    /// on both, renames it.
    fn case_only_windows_rename_collides(&self, how: RenameReplace) -> bool {
        matches!(
            how,
            RenameReplace::Windows {
                replace_if_exists: false,
                posix_semantics: true,
                ..
            }
        ) && !self.lower_volume_is_refs()
    }

    /// Whether two backstore paths name one object: on Windows, whose
    /// backstore compares names without case, two spellings of one path.
    fn backstore_names_one_object(a: &Path, b: &Path) -> bool {
        cfg!(windows)
            && crate::casefold::names_equal_ignore_case(&a.to_string_lossy(), &b.to_string_lossy())
    }

    /// A directory the branch renamed to `path` holds what it held, and
    /// nothing the lower layer has there ([`Self::materialize_lower_tree`]
    /// made everything it held from the lower layer the branch's own): any
    /// whiteout of the name goes, as for an object made there, and the
    /// directory is opaque. The whiteouts below the name go too: they hid
    /// lower objects the opaque directory now hides, and left in place they
    /// would hide the moved directory's own entries of the same names from
    /// the routes that honour a whiteout before a node (the interposed open
    /// among them). A file renamed there only clears the whiteout.
    fn branch_moved_object_to(&self, branch: BranchId, path: &Path, is_dir: bool) {
        let key = self.whiteout_key(path);
        let mut branches = self.branches.lock().unwrap();
        if let Some(b) = branches.get_mut(&branch) {
            b.whiteouts.remove(&key);
            if is_dir {
                b.whiteouts.retain(|name| !name.starts_with(&key));
                b.opaque_dirs.insert(key);
            }
        }
    }

    /// The configured directory-name comparison policy.
    ///
    /// Every name lookup, creation, removal and rename in the upper layer
    /// goes through `crate::casefold` with this value, so the whole VFS
    /// agrees on when two spellings denote one entry.  See
    /// `specs/AgentHarborFS/AgentHarborFS-Core.md` (`FsConfig::case_sensitivity`)
    /// and `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.6.
    #[inline]
    fn case_sensitivity(&self) -> crate::config::CaseSensitivity {
        self.config.case_sensitivity
    }

    /// Check if a path is whiteout (deleted from lower layer) in the current branch.
    fn is_whiteout(&self, pid: &PID, path: &Path) -> bool {
        let branch_id = self.branch_for_process(pid);
        self.is_whiteout_in_branch(branch_id, path)
    }

    /// Return the canonical VFS key used for branch whiteouts.
    ///
    /// Interpose operations can describe the same workspace entry either as
    /// an absolute host path or as a VFS path. Storing those spellings
    /// verbatim lets a removal recorded by `unlinkat` be missed by a later
    /// `fd_open`, resurrecting the lower entry. Normalize at the whiteout
    /// boundary so every consumer observes one path identity.
    ///
    /// Under `CaseSensitivity::InsensitivePreserving` the key is
    /// additionally case-folded: `unlink("CoNfIg")` must hide the lower
    /// layer's `config`, and a whiteout set keyed by the caller's exact
    /// spelling would let the deleted entry keep showing up in `readdir`.
    fn whiteout_key(&self, path: &Path) -> PathBuf {
        let normalized = self
            .effective_vfs_path(path)
            .unwrap_or_else(|_| Self::lexically_normalize_path(path));
        match self.case_sensitivity() {
            crate::config::CaseSensitivity::Sensitive => normalized,
            crate::config::CaseSensitivity::InsensitivePreserving => {
                PathBuf::from(crate::casefold::fold_key(
                    &normalized.to_string_lossy(),
                    crate::config::CaseSensitivity::InsensitivePreserving,
                ))
            }
        }
    }

    /// Check if a path is whiteout in a specific branch.
    fn is_whiteout_in_branch(&self, branch_id: BranchId, path: &Path) -> bool {
        let key = self.whiteout_key(path);
        let branches = self.branches.lock().unwrap();
        branches.get(&branch_id).map(|b| b.whiteouts.contains(&key)).unwrap_or(false)
    }

    /// Record a whiteout for a path in the current branch.
    fn record_whiteout(&self, pid: &PID, path: &Path) {
        let branch_id = self.branch_for_process(pid);
        let key = self.whiteout_key(path);
        let mut branches = self.branches.lock().unwrap();
        if let Some(branch) = branches.get_mut(&branch_id) {
            branch.whiteouts.insert(key);
        }
    }

    /// Clear a whiteout for a path (e.g., when re-creating a previously deleted file).
    fn clear_whiteout(&self, pid: &PID, path: &Path) {
        self.clear_whiteout_in_branch(self.branch_for_process(pid), path);
    }

    /// [`Self::clear_whiteout`] in `branch`.
    fn clear_whiteout_in_branch(&self, branch_id: BranchId, path: &Path) {
        let key = self.whiteout_key(path);
        let mut branches = self.branches.lock().unwrap();
        if let Some(branch) = branches.get_mut(&branch_id) {
            branch.whiteouts.remove(&key);
        }
    }

    fn backstore_path_for_workspace_path(&self, path: &Path) -> Option<PathBuf> {
        let vfs_path = self.effective_vfs_path(path).ok()?;
        self.backstore_path_for_vfs_path(&vfs_path)
    }

    /// `vfs_path`'s copy under the backstore root on disk. `None` for a
    /// backstore with no root on disk (InMemory): joining the empty root
    /// would give a relative path, which the daemon resolves against its own
    /// working directory, and a removal or rename there can reach the
    /// baseline.
    fn backstore_path_for_vfs_path(&self, vfs_path: &Path) -> Option<PathBuf> {
        let root = self.backstore.as_ref()?.root_path();
        if root.as_os_str().is_empty() {
            return None;
        }
        Some(root.join(vfs_path.strip_prefix("/").unwrap_or(vfs_path)))
    }

    #[cfg(unix)]
    fn propagate_mode_to_interpose_disk(
        &self,
        path: &Path,
        cached_fd: Option<std::sync::Arc<crate::types::MetadataOnlyFd>>,
        mode: u32,
    ) {
        if !self.interpose_upper() {
            return;
        }

        let disk_mode = (mode & 0o7777) as libc::mode_t;
        if let Some(fd) = cached_fd {
            if fd.fchmod(disk_mode).is_ok() {
                return;
            }
        }

        // Only the upper's copy (made now if the object has none): the
        // workspace path is the baseline, which a session never changes
        // (`interpose_upper_copy`).
        let mut candidates = Vec::new();
        if let Some(upper_path) = self.interpose_upper_copy(path) {
            candidates.push(upper_path);
        }

        use std::os::unix::fs::PermissionsExt;
        for candidate in candidates {
            let Ok(metadata) = std::fs::symlink_metadata(&candidate) else {
                continue;
            };
            let mut perms = metadata.permissions();
            perms.set_mode(mode & 0o7777);
            if std::fs::set_permissions(&candidate, perms).is_ok() {
                return;
            }
        }
    }

    /// The upper's on-disk copy of the workspace object at `path` in a
    /// scratch interpose core, made now from the lower layer when the object
    /// has none: a metadata change that must persist copies the object up
    /// first (`AgentHarborFS.md` § Overlay Mode, "Kernel-Backstore Proxy":
    /// "On first data mutation or metadata change that must persist, the
    /// core performs copy-up"), and is applied to the copy, never to the
    /// workspace path, which is the baseline. `None` outside a scratch
    /// interpose core, for a symbolic link, or when no copy can be made.
    #[cfg(unix)]
    fn interpose_upper_copy(&self, path: &Path) -> Option<PathBuf> {
        let upper = self.interpose_upper_path(path).ok().flatten()?;
        match fs::symlink_metadata(&upper) {
            Ok(meta) if meta.file_type().is_symlink() => return None,
            Ok(_) => return Some(upper),
            Err(_) => {}
        }
        let lower = fs::symlink_metadata(path).ok()?;
        if let Some(parent) = upper.parent() {
            make_dir_all(parent).ok()?;
        }
        if lower.is_dir() {
            make_dir_all(&upper).ok()?;
        } else if lower.is_file() {
            self.fd_open_copy_up(path, &upper, lower.len(), false).ok()?;
        } else {
            return None;
        }
        Some(upper)
    }

    fn remove_backstore_file_for_path(&self, path: &Path) -> bool {
        let Some(upper_path) = self.backstore_path_for_workspace_path(path) else {
            return false;
        };
        match std::fs::remove_file(&upper_path) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => {
                tracing::debug!(
                    path = %path.display(),
                    upper_path = %upper_path.display(),
                    %error,
                    "failed to remove backstore file during unlink"
                );
                false
            }
        }
    }

    fn remove_backstore_dir_for_path(&self, path: &Path) -> bool {
        let Some(upper_path) = self.backstore_path_for_workspace_path(path) else {
            return false;
        };
        match std::fs::remove_dir(&upper_path) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => {
                tracing::debug!(
                    path = %path.display(),
                    upper_path = %upper_path.display(),
                    %error,
                    "failed to remove backstore directory during rmdir"
                );
                false
            }
        }
    }

    fn merge_backstore_dir_entries(
        &self,
        pid: &PID,
        path: &Path,
        entries: &mut HashMap<String, (DirEntry, Attributes)>,
    ) {
        // NOTE: `entries` is keyed by `casefold::fold_key(name, cs)`; the
        // owning `readdir_plus*` explains why.
        // Merge HostFs backstore (upper) children into an overlay directory
        // listing. This is required on every platform that uses the interpose
        // + HostFs backstore path: a directory can exist only in the lower
        // workspace while files written through fd_open's kernel-fd
        // passthrough live only in the backstore (e.g. an interrupted
        // `git init` leaves an empty `.git` in the lower workspace and its
        // `config`/objects in the backstore). Without this merge, readdir of
        // such a lower-only directory would omit the upper-only children.
        if !self.interpose_upper() || self.backstore.is_none() {
            return;
        }

        let Some(upper_path) = self.backstore_path_for_workspace_path(path) else {
            return;
        };

        let read_dir = match std::fs::read_dir(&upper_path) {
            Ok(read_dir) => read_dir,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => {
                tracing::debug!(
                    path = %path.display(),
                    upper_path = %upper_path.display(),
                    %error,
                    "failed to read backstore directory while merging overlay entries"
                );
                return;
            }
        };

        for entry_result in read_dir {
            let Ok(entry) = entry_result else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().to_string();
            let entry_path = path.join(&name);
            if self.is_whiteout(pid, &entry_path) {
                continue;
            }

            // The entry's own metadata, as the listing reports it — not a
            // `symlink_metadata` of its path. Both describe the entry without
            // following a final link (an `lstat` relative to the directory on
            // Unix), but on Windows `symlink_metadata` OPENS the object and
            // closes the handle again, and NTFS brings the directory entry of a
            // file up to date — its size and allocation size — when a handle on
            // it closes: listing a directory made every file the session was
            // still writing list as its open reports, where the host's listing
            // still reports what its entry last recorded (measured 2026-10-09
            // on NTFS: a 4-byte file created and still open lists 0 / 0 on the
            // host, 4 / 8 in the session; `Local-Sandboxing-on-Windows.md`
            // § 5.8 "File size and times"). It also cost an open per entry.
            // `DirEntry::metadata` takes it from the find data on Windows:
            // <https://doc.rust-lang.org/std/fs/struct.DirEntry.html#method.metadata>.
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let attrs = Self::attributes_from_host_metadata(&metadata);
            let dir_entry = DirEntry {
                name: name.clone(),
                is_dir: attrs.is_dir,
                is_symlink: attrs.is_symlink,
                len: attrs.len,
                link_kind: LinkKind::of_host_file_type(&metadata.file_type()),
            };
            entries.insert(
                crate::casefold::fold_key(&name, self.case_sensitivity()),
                (dir_entry, attrs),
            );
        }
    }

    fn record_interpose_backstore_tombstone(&self, pid: &PID, path: &Path) {
        if self.interposed() && self.backstore.is_some() {
            self.record_whiteout(pid, path);
        }
    }

    /// Register a VFS node for a file that was copied up in the fd_open path.
    ///
    /// The fd_open path copies files from lower to backstore on disk but doesn't
    /// create VFS nodes. Without this registration, subsequent fd_open calls
    /// fail resolve_path and re-copy from lower, overwriting any user writes.
    ///
    /// `host_path` is the original host filesystem path (used for resolve_path which
    /// does its own interpose normalization). `vfs_path` is the VFS-relative path
    /// (used for lower_fs lookups and file name extraction).
    ///
    /// For an entry with no lower-layer object behind it (a file created in
    /// the branch, an upper entry found on disk); one copied up from the
    /// lower layer is [`Self::register_lower_copyup_node`].
    fn register_fd_copyup_node(
        &self,
        pid: &PID,
        host_path: &Path,
        vfs_path: &Path,
        attrs: &Attributes,
    ) -> FsResult<()> {
        self.register_fd_node(pid, host_path, vfs_path, attrs, None)
    }

    /// [`Self::register_fd_copyup_node`] for the copy of the lower-layer
    /// object at `vfs_path`: the node keeps that object's host identity
    /// ([`Self::pinned_host_identity`]), as a copy-up through
    /// [`Self::copy_up_from_lower`] does — so an open in interpose mode,
    /// which always copies up, leaves the object's identity as it was
    /// (§ 5.8 "File identity").
    fn register_lower_copyup_node(
        &self,
        pid: &PID,
        host_path: &Path,
        vfs_path: &Path,
        attrs: &Attributes,
    ) -> FsResult<()> {
        let host_identity = self
            .lower_fs
            .as_deref()
            .and_then(|lower_fs| Self::pinned_host_identity(lower_fs, vfs_path, attrs.is_dir));
        let new = self.resolve_path(pid, host_path).is_err();
        self.register_fd_node(pid, host_path, vfs_path, attrs, host_identity)?;
        if new {
            self.copy_lower_attributes_to_upper(vfs_path);
        }
        Ok(())
    }

    /// Give the backstore copy of the lower-layer object at `vfs_path` that
    /// object's Windows attributes and four times
    /// (`Local-Sandboxing-on-Windows.md` § 1.2, § 5.8 "File attributes",
    /// "File size and times"): a copy-up keeps a read-only, hidden, system,
    /// not-content-indexed or temporary file what it was, as it keeps its
    /// data — and keeps its times, which the copy is otherwise made with
    /// anew, so an object the session has only read reports, once an open
    /// has copied it up, the times it reported before and the host reports.
    ///
    /// In interpose mode the copy **is** where the branch keeps the object's
    /// attributes, as it keeps its data and times: the forwarded handle is
    /// on it, so `GetFileInformationByHandle` and `SetFileAttributesW` read
    /// and set them there and the file system enforces them (a read-only
    /// copy refuses a write open and a delete), and
    /// [`Self::interposed_object_metadata`] and
    /// [`Self::listing_object_metadata`] read them back for by-name queries
    /// and listings. The times are set last: setting the attributes changes
    /// the change time. Best-effort: a copy whose attributes or times cannot
    /// be set keeps the ones it was made with. A no-op off Windows and
    /// outside interpose mode, where no copy is a host file of its own.
    fn copy_lower_attributes_to_upper(&self, vfs_path: &Path) {
        #[cfg(windows)]
        {
            if !self.interpose_upper() {
                return;
            }
            let Some(lower) = self
                .lower_fs
                .as_deref()
                .and_then(|lower_fs| lower_fs.metadata(vfs_path).ok().flatten())
            else {
                return;
            };
            if let Some(upper) = self.backstore_path_for_vfs_path(vfs_path) {
                if let Err(error) = crate::win_host_object::set_attributes(&upper, lower.attributes)
                {
                    debug!(?upper, lower.attributes, %error, "copy-up: could not give the copy its attributes");
                }
                let times = crate::win_host_object::Times {
                    creation: lower.creation_time,
                    last_access: lower.last_access_time,
                    last_write: lower.last_write_time,
                    change: lower.change_time,
                };
                if let Err(error) = crate::win_host_object::set_times(&upper, times) {
                    debug!(?upper, %error, "copy-up: could not give the copy its times");
                }
            }
        }
        #[cfg(not(windows))]
        let _ = vfs_path;
    }

    /// Run `copy_up`, which makes the backstore object at `upper` (and any
    /// directory above it that is missing), and keep the times of the
    /// nearest directory above `upper` that was already there as they were:
    /// a copy-up is not a change the session made, and on the host the
    /// directory was not touched — but adding an entry to a directory sets
    /// its last write and change times (§ 5.8 "File size and times"). The
    /// directories the copy-up makes are given the lower directories' times
    /// when they are registered ([`Self::copy_lower_attributes_to_upper`]).
    /// Off Windows and outside interpose mode, `copy_up` alone.
    fn keeping_parent_times<T>(&self, upper: &Path, copy_up: impl FnOnce() -> T) -> T {
        #[cfg(windows)]
        {
            if !self.interpose_upper() {
                return copy_up();
            }
            let parent = upper.ancestors().skip(1).find(|dir| dir.is_dir());
            let saved = parent.and_then(|dir| {
                crate::win_host_object::query(dir)
                    .ok()
                    .map(|object| (dir.to_path_buf(), object.times()))
            });
            let result = copy_up();
            if let Some((dir, times)) = saved {
                if let Err(error) = crate::win_host_object::set_times(&dir, times) {
                    debug!(?dir, %error, "copy-up: could not keep the directory's times");
                }
            }
            result
        }
        #[cfg(not(windows))]
        {
            let _ = upper;
            copy_up()
        }
    }

    /// Give the workspace root's copy — the backstore root — the lower
    /// root's attributes and times, once ([`Self::root_copy_up`]).
    ///
    /// Every other workspace directory is copied up by the session's first
    /// open of it, or of something in it, and the copy-up gives the copy the
    /// host directory's record ([`Self::copy_lower_attributes_to_upper`]), so
    /// an open reports the times a query by name and a listing reported
    /// before it. The root's copy is the backstore root, made with the
    /// session before anything was asked of it, with the times of that
    /// moment: until 2026-10-09 an open of the workspace root reported them
    /// while a query of it by name reported the host root's, and a file the
    /// session made in the root moved the times its handle reported and not
    /// those its query by name did (`Local-Sandboxing-on-Windows.md` § 5.8
    /// "File size and times"). Called when a process registers
    /// ([`Self::register_process_with_groups`]): the session's first
    /// process registers before it can name anything, and after whatever the
    /// host made in the workspace to start the session. From then on the
    /// root's record is its copy's ([`Self::root_record_is_its_copy`]), as
    /// for every directory the session has copied up. A no-op off Windows
    /// and outside interpose mode, as the copy-up's attributes and times
    /// are.
    fn copy_up_root(&self) {
        self.root_copy_up
            .call_once(|| self.copy_lower_attributes_to_upper(Path::new("/")));
    }

    /// Is the workspace root's record its copy's, the backstore root
    /// ([`Self::copy_up_root`])? Only in interpose mode on Windows, where a
    /// copy is a host directory of its own, and once the root is copied up.
    fn root_record_is_its_copy(&self) -> bool {
        cfg!(windows) && self.interpose_upper() && self.root_copy_up.is_completed()
    }

    /// Make the backstore copy of the branch directory `vfs_dir` and of each
    /// directory above it that has none, as a copy-up makes a directory's
    /// copy: the nearest directory above that already has one keeps its
    /// times ([`Self::keeping_parent_times`]), and each copy made of a
    /// directory the lower layer has in `branch` gets that directory's
    /// attributes and times ([`Self::copy_lower_attributes_to_upper`]).
    ///
    /// For every route that makes an object's copy in a directory that may
    /// have none yet: the open of a directory, the copy-up of a file, and a
    /// create, which makes its new object in the directory's copy only once
    /// the copy holds the host directory's record — so the create moves the
    /// directory's times from the host's, as a create in it does on the
    /// host. Until 2026-10-09 a create in a directory the session had not
    /// opened made the copy anew and gave it the host directory's times only
    /// after the new object was in it, when the node was registered, so the
    /// directory reported the host's times as if nothing had been made in it
    /// (§ 5.8 "File size and times"). A directory that already has its copy
    /// is left as it is, its time of last access too ([`make_dir_all`]).
    fn copy_up_directory_chain(&self, branch: BranchId, vfs_dir: &Path) -> FsResult<()> {
        let Some(upper) = self.backstore_path_for_vfs_path(vfs_dir) else {
            return Ok(());
        };
        if upper.is_dir() {
            return Ok(());
        }
        let missing: Vec<&Path> = vfs_dir
            .ancestors()
            .take_while(|dir| {
                self.backstore_path_for_vfs_path(dir).is_some_and(|copy| !copy.is_dir())
            })
            .collect();
        self.keeping_parent_times(&upper, || make_dir_all(&upper))
            .map_err(FsError::Io)?;
        for dir in missing {
            if self.lower_visible_in_branch(branch, dir) {
                self.copy_lower_attributes_to_upper(dir);
            }
        }
        Ok(())
    }

    /// Give the backstore object an interposed open has just created at
    /// `upper` the attributes the open named (`attributes`, `NtCreateFile`'s
    /// `FileAttributes`; 0 names none), as the host's file system gives them
    /// to a new object: the settable ones but `FILE_ATTRIBUTE_NOT_CONTENT_INDEXED`,
    /// which NTFS does not give an object at its creation (measured on the
    /// host 2026-10-07, `NtCreateFile` and `CreateFileW` alike, file and
    /// directory: named alone or with `FILE_ATTRIBUTE_HIDDEN`, it is not set;
    /// only `SetFileAttributesW` / `FILE_BASIC_INFORMATION` set it), and
    /// `FILE_ATTRIBUTE_ARCHIVE` for a file, which a new file has — but a
    /// file's `FILE_ATTRIBUTE_READONLY`, which would refuse the open that
    /// created it ([`WindowsOpenTarget::created`]). Best-effort, like a
    /// copy-up's ([`Self::copy_lower_attributes_to_upper`]). A no-op off
    /// Windows.
    fn give_new_object_attributes(upper: &Path, attributes: u32, is_dir: bool) {
        #[cfg(windows)]
        {
            use crate::win_host_object::{ATTRIBUTE_NORMAL, SETTABLE_ATTRIBUTES};
            const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
            const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;
            const FILE_ATTRIBUTE_NOT_CONTENT_INDEXED: u32 = 0x2000;
            let mut named = attributes
                & SETTABLE_ATTRIBUTES
                & !ATTRIBUTE_NORMAL
                & !FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;
            if !is_dir {
                named &= !FILE_ATTRIBUTE_READONLY;
            }
            if named == 0 {
                return;
            }
            let attributes = if is_dir {
                named
            } else {
                named | FILE_ATTRIBUTE_ARCHIVE
            };
            if let Err(error) = crate::win_host_object::set_attributes(upper, attributes) {
                debug!(?upper, attributes, %error, "create: could not give the object its attributes");
            }
        }
        #[cfg(not(windows))]
        let _ = (upper, attributes, is_dir);
    }

    /// The host identity a node copied up from the lower-layer object at
    /// `path` keeps ([`Node::host_identity`]): that object's file index —
    /// the node is the object the program has been looking at — unless it
    /// is a file with other names, which keep showing the host object while
    /// this name becomes a separate file (§ 5.8 "File identity"). `None`
    /// where the lower layer reports no identity (everywhere but Windows).
    fn pinned_host_identity(lower_fs: &dyn LowerFs, path: &Path, is_dir: bool) -> Option<u64> {
        lower_fs
            .identity(path)
            .ok()
            .flatten()
            .filter(|id| is_dir || id.links <= 1)
            .map(|id| id.file_index)
    }

    /// Give the directory `host_path` is in (`vfs_path` in the branch) its
    /// node, if it has none and is a directory the branch has — one the
    /// lower layer has, registered as its copy-up registers it
    /// ([`Self::register_lower_copyup_node`]), or one only the backstore
    /// has. Done by [`Self::register_fd_node`] for every node it registers,
    /// and by a create before it makes its object in the directory's copy:
    /// registering the copy-up of a lower directory gives the copy the host
    /// directory's times, which must not undo the times the create gives it.
    fn register_parent_node(&self, pid: &PID, host_path: &Path, vfs_path: &Path) -> FsResult<()> {
        // Ensure parent directories exist in VFS
        if let Some(host_parent) = host_path.parent() {
            if let Some(vfs_parent) = vfs_path.parent() {
                let vfs_parent_str = vfs_parent.to_string_lossy();
                if vfs_parent_str != "/"
                    && !vfs_parent_str.is_empty()
                    && self.resolve_path(pid, host_parent).is_err()
                {
                    // Parent doesn't exist in VFS; check if it's a directory
                    // the lower layer still has in this branch — a parent
                    // the branch removed is not brought back under a child.
                    let branch = self.branch_for_process(pid);
                    if let Ok(parent_attrs) = self.lower_stat_in_branch(branch, vfs_parent) {
                        if parent_attrs.is_dir {
                            self.register_lower_copyup_node(
                                pid,
                                host_parent,
                                vfs_parent,
                                &parent_attrs,
                            )?;
                        }
                    }
                    if self.resolve_path(pid, host_parent).is_err() {
                        if let Some(upper_parent) = self.backstore_path_for_vfs_path(vfs_parent) {
                            if let Ok(metadata) = std::fs::symlink_metadata(&upper_parent) {
                                let parent_attrs = Self::attributes_from_host_metadata(&metadata);
                                if parent_attrs.is_dir {
                                    self.register_fd_copyup_node(
                                        pid,
                                        host_parent,
                                        vfs_parent,
                                        &parent_attrs,
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The body of [`Self::register_fd_copyup_node`] and
    /// [`Self::register_lower_copyup_node`]: a new node keeps `host_identity`.
    fn register_fd_node(
        &self,
        pid: &PID,
        host_path: &Path,
        vfs_path: &Path,
        attrs: &Attributes,
        host_identity: Option<u64>,
    ) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        self.register_parent_node(pid, host_path, vfs_path)?;

        // Resolve parent to get the parent node ID (use host path for interpose compat)
        let host_parent = host_path.parent().unwrap_or(host_path);
        let (parent_node_id, _) = self.resolve_path(pid, host_parent)?;

        let file_name = vfs_path
            .file_name()
            .ok_or(FsError::InvalidArgument)?
            .to_string_lossy()
            .to_string();

        // Check if node already exists.  If it does and the existing kind
        // matches what the caller is registering (file/dir), the
        // registration is a no-op.  If the kinds disagree — e.g. an
        // earlier probe registered `.git` as a file via the
        // O_CREAT-without-O_DIRECTORY path, and the current call wants a
        // directory because the on-disk entry is actually a dir — the
        // stale node must be replaced so subsequent `resolve_path()` for
        // children inside this directory don't hit `NotADirectory` and
        // bail.
        //
        // This case arises in interpose mode when callers issue a
        // stat/open sequence that races directory creation: a `da=0
        // OPEN_EXISTING` probe creates a placeholder entry as a regular
        // file (no `O_DIRECTORY` flag), and a subsequent
        // CreateDirectory / NtCreateFile(FILE_DIRECTORY_FILE) materialises
        // the upper-layer entry as a directory on disk but the VFS
        // metadata's parent-children map still points at the stale file
        // node.  Replacing the entry here keeps the metadata aligned with
        // the on-disk reality.
        {
            let nodes = self.nodes.lock().unwrap();
            if let Some(parent_node) = nodes.get(nscope, &parent_node_id) {
                if let NodeKind::Directory { children } = &parent_node.kind {
                    if let Some(existing_id) =
                        crate::casefold::get(children, &file_name, self.case_sensitivity()).copied()
                    {
                        let existing_is_dir = nodes
                            .get(nscope, &existing_id)
                            .map(|n| matches!(n.kind, NodeKind::Directory { .. }))
                            .unwrap_or(false);
                        if existing_is_dir == attrs.is_dir {
                            return Ok(()); // Already registered with matching kind
                        }
                        // Kind mismatch: fall through to overwrite the
                        // existing entry below.  Note we drop the lock
                        // before mutating to avoid a double-lock; the
                        // mutation code below re-acquires under
                        // `nodes.lock()`.
                    }
                }
            }
        }

        let node_id = self.allocate_node_id();

        // Pin the inode to the path-derived value that the pre-open
        // lower-fallback `lstat`/`stat` already returned for this entry,
        // so the inode is stable across the fd_open copy-up boundary.
        // `host_path` is hashed (not `vfs_path`) because in interpose
        // mode `lstat`/`stat` receive the host path and hash *that* (see
        // `attributes_to_stat_data` callers in `lstat`/`stat_follow_symlinks`).
        // Without this, GNU `cp -r`'s `lstat -> fd_open -> fstat` sequence
        // sees `st_ino` flip from the path hash to the fresh `node_id`
        // and aborts every file with "replaced while being copied".
        let stable_ino = Some(self.simple_inode_from_path(host_path));

        let node = if attrs.is_dir {
            Node {
                id: node_id,
                kind: NodeKind::Directory {
                    children: HashMap::new(),
                },
                times: attrs.times,
                mode: attrs.mode_bits & 0o7777,
                uid: attrs.uid,
                gid: attrs.gid,
                special_kind: None,
                xattrs: HashMap::new(),
                acls: HashMap::new(),
                flags: 0,
                nlink: 2,
                stable_ino,
                host_identity,
                #[cfg(unix)]
                passthrough_fd: None,
            }
        } else {
            Node {
                id: node_id,
                kind: NodeKind::File {
                    streams: HashMap::new(),
                },
                times: attrs.times,
                mode: attrs.mode_bits & 0o7777,
                uid: attrs.uid,
                gid: attrs.gid,
                special_kind: None,
                xattrs: HashMap::new(),
                acls: HashMap::new(),
                flags: 0,
                nlink: 1,
                stable_ino,
                host_identity,
                #[cfg(unix)]
                passthrough_fd: None,
            }
        };

        self.nodes.lock().unwrap().insert(nscope, node_id, node);

        // Link into parent directory
        let cs = self.case_sensitivity();
        let mut nodes = self.nodes.lock().unwrap();
        if let Some(parent_node) = nodes.get_mut(nscope, &parent_node_id) {
            if let NodeKind::Directory { children } = &mut parent_node.kind {
                // Displace any differently-cased spelling of the same
                // name rather than sitting next to it — see
                // `crate::casefold::insert`.
                crate::casefold::insert(children, file_name, node_id, cs);
            }
        }

        Ok(())
    }

    /// Best-effort backstore reconciliation for paths that exist on disk
    /// in the upper layer but are NOT registered in the VFS metadata tree.
    ///
    /// **Why this is needed (interpose-mode only).** Some operations can
    /// target the HostFs backstore directly after the daemon returns a native
    /// file descriptor/HANDLE. On Unix this happens when a build script
    /// intentionally disables the shim for a toolchain step that writes into
    /// the backstore bind mount. On Windows, `NtCreateFile` with a non-NULL
    /// `RootDirectory` can similarly create a file relative to a cached
    /// backstore directory HANDLE. In both cases the write lands in the
    /// backstore on disk, but the daemon's VFS metadata tree remains empty
    /// for that path.
    ///
    /// **Symptom.** A subsequent `lstat(".gitignore")` or
    /// `stat("bin/nim")` reaches the daemon via the shim, then
    /// `FsCore::stat()`/`FsCore::lstat()` sees `resolve_path()` return
    /// `NotFound`. Without this reconciliation step the stat returns ENOENT
    /// even though the upper file exists on disk.
    ///
    /// **The fix.** When `resolve_path()` returns `NotFound` for a
    /// workspace path in interpose mode, and the lower layer also
    /// doesn't have the entry (or we're past whiteout), probe the
    /// backstore directly.  If a file/directory exists at the expected
    /// upper path, register a corresponding VFS node — exactly as if
    /// the entry had been created through `fd_open_windows_resolve`.
    /// Subsequent lookups then hit the VFS metadata tree directly.
    ///
    /// This is a no-op when interpose mode is disabled or the
    /// backstore is not configured.  The probe is a single
    /// `symlink_metadata()` (lstat) on the backstore path — equivalent
    /// cost to one extra inode lookup, only paid on the
    /// `NotFound` path where we'd otherwise be failing anyway.
    fn try_reconcile_unhooked_backstore_entry(
        &self,
        pid: &PID,
        path: &Path,
    ) -> Option<crate::types::Attributes> {
        // Only meaningful in interpose mode with a backstore configured.
        if !self.interpose_upper() {
            return None;
        }
        if self.is_whiteout(pid, path) {
            return None;
        }

        // Compute the backstore disk path.  effective_vfs_path strips
        // the lower_root prefix and yields a workspace-relative VFS path
        // (e.g. "/.gitignore"); join it with the backstore root.
        let vfs_path = self.effective_vfs_path(path).ok()?;
        let upper_path = self.backstore_path_for_workspace_path(path)?;

        // Probe the backstore on disk.  symlink_metadata is the lstat
        // equivalent — does NOT follow symlinks.
        let meta = std::fs::symlink_metadata(&upper_path).ok()?;

        #[cfg(not(target_os = "windows"))]
        let attrs = Self::attributes_from_host_metadata(&meta);

        #[cfg(target_os = "windows")]
        let attrs = {
            // Build Attributes from the disk metadata.  We synthesize uid/gid
            // from the calling process's effective user so the resulting VFS
            // node passes `enforce_posix_permissions` checks owned by the same
            // user as everything else in the workspace.  Without this the
            // synthesized node would be uid=0 and the process couldn't
            // unlink/chmod its own files.  Use mtime as the canonical
            // timestamp for atime/ctime/birthtime to match the convention
            // used elsewhere when the metadata source lacks separate
            // timestamps.
            use crate::types::{Attributes, FileMode, FileTimes};
            let modified_secs = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let is_dir = meta.is_dir();
            let is_symlink = meta.file_type().is_symlink();
            // Mirror the synthesized mode the HostLowerFs adapter uses for
            // workspace entries on Windows: `mode_bits = 0o777`, fully
            // accessible to user/group, with the exec bit reflecting
            // directory-vs-file (so traversal works on dirs and arbitrary
            // tools don't mistakenly chmod files thinking they "need
            // tightening").  This matches what `HostLowerFs::stat` returns
            // for any Windows file, so reconciled entries behave
            // identically to lower-layer entries from the caller's POV.
            let mode_bits: u32 = 0o777;
            Attributes {
                len: if is_dir { 0 } else { meta.len() },
                times: FileTimes {
                    atime: modified_secs,
                    atime_nsec: 0,
                    mtime: modified_secs,
                    mtime_nsec: 0,
                    ctime: modified_secs,
                    ctime_nsec: 0,
                    birthtime: modified_secs,
                    birthtime_nsec: 0,
                },
                // Match HostLowerFs's uid/gid synthesis (0, 0 on Windows).
                uid: 0,
                gid: 0,
                is_dir,
                is_symlink,
                special_kind: None,
                nlink: if is_dir { 2 } else { 1 },
                mode_user: FileMode {
                    read: true,
                    write: true,
                    exec: true,
                },
                mode_group: FileMode {
                    read: true,
                    write: true,
                    exec: true,
                },
                mode_other: FileMode {
                    read: true,
                    write: false,
                    exec: is_dir,
                },
                mode_bits,
            }
        };

        // Register the entry in VFS metadata so subsequent lookups resolve
        // without re-probing the disk. Best-effort: a failure here (e.g.
        // parent directory still missing in VFS for an already-deleted
        // ancestor) just means we'll re-probe next time; the caller still
        // gets the correct attrs.
        //
        // **Restricted to regular files.** Registering directories or
        // symlinks via this path is risky: a directory created through an
        // unhooked path is typically followed by hooked file creations inside
        // it, which take the canonical registration path and would observe a
        // directory child node already exists with an unexpected kind. When
        // the missing entry is a directory we still return synthesized attrs
        // so the caller's stat succeeds, but leave the VFS tree untouched and
        // let a future hooked open re-establish registration via the canonical
        // path.
        if !attrs.is_dir && !attrs.is_symlink {
            let _ = self.register_fd_copyup_node(pid, path, vfs_path.as_path(), &attrs);
        }

        Some(attrs)
    }

    /// Materialise a lower-layer entry into the upper (VFS) layer.
    ///
    /// This is the overlay copy-on-write operation: the file is read
    /// from the lower filesystem and created as a full upper entry so
    /// subsequent operations work normally.  Internal — bypasses
    /// POSIX permission checks.  Parent directories are recursively
    /// copied up first.
    ///
    /// ## Why we ALWAYS copy up — even for read-only opens
    ///
    /// It looks tempting to make `FsCore::open` skip this call for
    /// read-only opens and instead hand the caller a direct fd to the
    /// lower-layer file (which would make reads as cheap as
    /// `std::fs::File::open`, eliminating the dominant overhead the
    /// microbench in `crates/agentharborfs-microbench/` measures).  **That
    /// optimisation does not work under AgentHarborFS's overlay semantics
    /// and must never be reintroduced.**
    ///
    /// Concrete failure mode: client A opens `/foo` read-only.  If we
    /// returned a direct lower-layer fd, that fd is bound to the
    /// lower-layer inode.  Later, client B opens `/foo` for write —
    /// which triggers copy-up here and produces a new upper-layer
    /// entry that the rest of the VFS treats as the canonical
    /// `/foo`.  B's subsequent writes go to the upper entry.  But
    /// A's still-open fd is *not* the upper entry — it's a lower
    /// fd that nothing else points at.  A holds a stale view that no
    /// other handle will ever see.  Worse, if A re-stats `/foo` via
    /// `FsCore::stat` (path-based, not `fstat` on the fd), it gets
    /// the upper entry's metadata while reading the lower entry's
    /// bytes — a coherence violation any tool that does
    /// open → stat → read would notice.
    ///
    /// The fix is exactly what this function does: every overlay
    /// open that resolves to a lower-only entry materialises the
    /// file into the upper layer first, so all handles — and all
    /// subsequent stats / reads / writes — agree on a single inode
    /// identity.
    ///
    /// The right way to make this fast is the
    /// `StorageBackend::allocate_from_reflink` path taken below: on
    /// reflink-capable backstores (APFS / Btrfs / XFS / ReFS) the
    /// "byte copy" is a metadata-only block-clone, preserving the
    /// coherent-inode-identity guarantee at O(metadata) cost.  When
    /// reflink isn't available we fall back to the read-to-end +
    /// byte-copy path.  See `specs/AgentHarborFS/AgentHarborFS.md`
    /// § "Overlay Mode".
    fn copy_up_from_lower(&self, pid: &PID, path: &Path) -> FsResult<()> {
        self.copy_up_from_lower_in_branch(self.branch_for_process(pid), pid, path)
    }

    /// [`Self::copy_up_from_lower`] into `branch`, which need not be the one
    /// `pid` is bound to — the branch-explicit entry points the WinFsp
    /// adapter serves its mounted volume through name the branch per call.
    /// `pid` only supplies the user the copy is owned by.
    fn copy_up_from_lower_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> FsResult<()> {
        let lower_fs = self.lower_fs.as_ref().ok_or(FsError::NotFound)?;
        let user_opt = self.user_for_process(pid);

        // Read attributes and content from lower
        let attrs = lower_fs.stat(path)?;

        // Ensure parent directories exist in upper (applies to both files and directories)
        if let Some(parent) = path.parent() {
            if parent != Path::new("/")
                && self.resolve_path_impl(branch, parent, user_opt.clone()).is_err()
            {
                self.copy_up_from_lower_in_branch(branch, pid, parent)?;
            }
        }

        // Resolve parent so we can link the new node into the tree
        let parent_path = path.parent().ok_or(FsError::InvalidArgument)?;
        let entry_name = path.file_name().and_then(|n| n.to_str()).ok_or(FsError::InvalidName)?;
        let (parent_id, _) = self.resolve_path_impl(branch, parent_path, user_opt.clone())?;

        // When the calling process doesn't own the lower-layer entry, re-own
        // the copied-up node to the process user.  This ensures the overlay
        // workspace is writable even when the lower layer has root-owned (or
        // otherwise foreign-owned) directories, which is the common case when
        // the daemon runs as root but serves a non-root user's workspace.
        let (effective_uid, effective_gid) = match &user_opt {
            Some(user) if user.uid != attrs.uid => (user.uid, user.gid),
            _ => (attrs.uid, attrs.gid),
        };

        // Pin the inode this node reports to the path-derived value the
        // lower-fallback `lstat`/`stat` already returned before copy-up,
        // so the inode is stable across the copy-up boundary (see
        // `Node::stable_ino` and the `cp -r` regression test).
        let stable_ino = self.simple_inode_from_path(path);
        // The node is the lower object the program has been looking at, so
        // it keeps that object's host identity — unless the object has other
        // names, which keep showing the host object while this name becomes
        // a separate file (§ 5.8 "File identity"; `Node::host_identity`).
        let host_identity = Self::pinned_host_identity(lower_fs.as_ref(), path, attrs.is_dir);

        // A link is copied up as the link it is — a link node with the
        // target and kind the host stores (`LowerFs::lookup`), as eager
        // materialization copies one — never as a copy of what it points
        // to, which reading it would follow to.
        if attrs.is_symlink {
            if let Ok(crate::LowerObject::Link { target, kind }) = lower_fs.lookup(path) {
                let link_id = self.create_symlink_node(branch, target, kind)?;
                // The link's own four times, as the host keeps them: its
                // record has the change time `std`'s metadata lacks (its
                // "ctime" is the creation time on Windows), and the node is
                // where a link's times are kept from now on
                // (`link_node_metadata`; § 5.8 "File size and times").
                let times = lower_fs
                    .metadata(path)
                    .ok()
                    .flatten()
                    .and_then(|m| file_times_of(&m))
                    .unwrap_or(attrs.times);
                {
                    let mut nodes = self.nodes.lock().unwrap();
                    if let Some(node) = nodes.get_mut(branch, &link_id) {
                        node.uid = effective_uid;
                        node.gid = effective_gid;
                        node.times = times;
                        node.stable_ino = Some(stable_ino);
                        node.host_identity = host_identity;
                    }
                }
                self.link_child_into_parent(branch, parent_id, entry_name, link_id)?;
                self.clear_whiteout_in_branch(branch, path);
                return Ok(());
            }
        }

        if attrs.is_dir {
            let dir_id = self.create_directory_node(branch)?;
            {
                let mut nodes = self.nodes.lock().unwrap();
                if let Some(node) = nodes.get_mut(branch, &dir_id) {
                    node.mode = attrs.mode_bits & 0o7777;
                    node.uid = effective_uid;
                    node.gid = effective_gid;
                    node.times = attrs.times;
                    node.stable_ino = Some(stable_ino);
                    node.host_identity = host_identity;
                }
            }
            self.link_child_into_parent(branch, parent_id, entry_name, dir_id)?;
            self.clear_whiteout_in_branch(branch, path);
            return Ok(());
        }

        // File case.  Try the reflink fast path first: when the
        // backstore lives on a reflink-capable filesystem and the
        // lower file is on the same volume, this is metadata-only.
        // Falls through to the byte-copy path on every other
        // configuration (in-memory backstore, non-reflink FS,
        // cross-volume lower/upper, etc.).
        //
        // The clone's source is the host file the byte copy below would
        // read, so it comes from the lower layer's own path mapping: an
        // interposed `path` is already the host path, and joining it onto
        // `lower_root` named a file that does not exist, so no interposed
        // copy-up ever took the fast path.
        let abs_lower_path = lower_fs.host_path(path);

        let (content_id, file_len) = match abs_lower_path
            .as_deref()
            .and_then(|abs| self.storage.allocate_from_reflink(abs).ok())
        {
            Some(id) => {
                crate::copy_up_stats::record_reflink();
                tracing::trace!(?path, "copy_up_from_lower: reflink fast path");
                (id, attrs.len)
            }
            None => {
                // Slow path: read full file into memory, then allocate.
                // Same byte-for-byte semantics as the fast path — we
                // just paid for the copy in user space.
                crate::copy_up_stats::record_byte_copy();
                tracing::trace!(?path, "copy_up_from_lower: byte-copy slow path");
                let mut reader = lower_fs.open_ro(path)?;
                let mut content = Vec::new();
                std::io::Read::read_to_end(&mut reader, &mut content)?;
                let file_len = content.len() as u64;
                let id = self.storage.allocate(&content)?;
                (id, file_len)
            }
        };

        // Create the file node directly (bypassing permission-checked create())
        let file_id = self.create_file_node(branch, content_id)?;
        {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(node) = nodes.get_mut(branch, &file_id) {
                node.mode = attrs.mode_bits & 0o7777;
                node.uid = effective_uid;
                node.gid = effective_gid;
                node.times = attrs.times;
                node.stable_ino = Some(stable_ino);
                node.host_identity = host_identity;
                // Set the stream size to match actual content length
                if let NodeKind::File { streams } = &mut node.kind {
                    if let Some(stream) = streams.get_mut("") {
                        stream.size = file_len;
                    }
                }
            }
        }
        self.link_child_into_parent(branch, parent_id, entry_name, file_id)?;
        self.clear_whiteout_in_branch(branch, path);

        Ok(())
    }

    /// Ensures a lower-layer file is copied up to the VFS before a mutation.
    ///
    /// If the file already exists in the VFS, this is a no-op.
    /// If it exists only in the lower layer (and is not whited out), it is
    /// copied up so that subsequent `resolve_path` / `resolve_following_symlinks`
    /// calls will find it. If it doesn't exist in either layer, returns Ok(())
    /// and lets the caller's own resolve produce the appropriate error.
    fn ensure_overlay_copy_up(&self, pid: &PID, path: &Path) -> FsResult<()> {
        // When the branch has no overlay configured, there's no lower layer to
        // copy up from — every following step (resolve_path,
        // should_fallback_to_lower) is a no-op that still pays a path walk and
        // lock acquisition.  Skipping the body here saves that work for every
        // modifying op in the HostFs configuration (the common bench case),
        // where this is called from create / mkdir / unlink / rmdir / rename /
        // setattr / setxattr / removexattr / link.
        if !self.is_overlay_enabled() {
            return Ok(());
        }
        // Already materialised in the VFS — nothing to do.
        match self.resolve_path(pid, path) {
            Ok(_) => return Ok(()),
            // Permission errors must propagate — the entry exists in the upper
            // layer but is inaccessible; copy-up from lower would be wrong.
            Err(FsError::AccessDenied) => return Err(FsError::AccessDenied),
            Err(FsError::OperationNotPermitted) => return Err(FsError::OperationNotPermitted),
            Err(_) => {} // NotFound, etc. — may need copy-up
        }
        if self.lower_visible(pid, path) {
            if let Some(lower_fs) = &self.lower_fs {
                if lower_fs.stat(path).is_ok() {
                    return self.copy_up_from_lower(pid, path);
                }
            }
        }
        Ok(())
    }

    /// [`Self::ensure_overlay_copy_up`] for a branch that need not be the one
    /// `pid` is bound to. The branch-explicit metadata ops
    /// (`set_mode_in_branch`, `set_owner_in_branch`) — the path the WinFsp
    /// adapter and `/branches/<id>/` access take — must copy a lower-only
    /// file up into the *operated* branch before mutating it, exactly as the
    /// process-branch `set_mode` / `set_owner` do through
    /// `ensure_overlay_copy_up`. Without it those ops resolve no branch node
    /// for a not-yet-copied-up lower file and fail `NotFound` (ENOENT), so a
    /// `chmod` / `chown` (or a Windows read-only-attribute change) on a
    /// pristine workspace file errors "No such file or directory". `pid` only
    /// supplies the user the copy is owned by, as in
    /// [`Self::copy_up_from_lower_in_branch`].
    fn ensure_overlay_copy_up_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> FsResult<()> {
        if !self.is_overlay_enabled() {
            return Ok(());
        }
        // Already materialised in the operated branch — nothing to do.
        let user_opt = self.user_for_process(pid);
        match self.resolve_path_impl(branch, path, user_opt) {
            Ok(_) => return Ok(()),
            // An entry present but inaccessible in the upper layer must not be
            // overwritten by a copy-up from lower.
            Err(FsError::AccessDenied) => return Err(FsError::AccessDenied),
            Err(FsError::OperationNotPermitted) => return Err(FsError::OperationNotPermitted),
            Err(_) => {} // NotFound, etc. — may need copy-up
        }
        if self.lower_visible_in_branch(branch, path) {
            if let Some(lower_fs) = &self.lower_fs {
                if lower_fs.stat(path).is_ok() {
                    return self.copy_up_from_lower_in_branch(branch, pid, path);
                }
            }
        }
        Ok(())
    }

    /// Collect all upper layer files for a given branch root
    /// Returns a list of (upper_file_path, overlay_path) pairs
    fn collect_upper_layer_files(
        &self,
        nscope: impl Into<crate::node_tables::Scope> + Copy,
        branch_root_id: NodeId,
    ) -> FsResult<Vec<(std::path::PathBuf, std::path::PathBuf)>> {
        let mut upper_files = Vec::new();

        // Only collect files if we have a backstore that supports reflink
        if let Some(backstore) = &self.backstore {
            if backstore.supports_native_reflink() {
                let mut to_visit = vec![(branch_root_id, std::path::PathBuf::new())];
                let nodes = self.nodes.lock().unwrap();
                let backstore_root = backstore.root_path();

                debug!(
                    "Collecting upper files, backstore root: {}",
                    backstore_root.display()
                );
                debug!("Branch root id: {}", branch_root_id.0);

                while let Some((node_id, current_path)) = to_visit.pop() {
                    debug!(
                        "Visiting node {} at path {}",
                        node_id.0,
                        current_path.display()
                    );
                    if let Some(node) = nodes.get(nscope, &node_id) {
                        match &node.kind {
                            NodeKind::File { streams } => {
                                debug!("Found file with {} streams", streams.len());
                                // For each stream, get the content file path from the storage backend
                                for stream in streams.values() {
                                    // Get the actual file path where this content is stored
                                    if let Some(content_path) =
                                        self.storage.get_content_path(stream.content_id)
                                    {
                                        debug!("Found content file: {}", content_path.display());
                                        // Check if the content file actually exists
                                        if content_path.exists() {
                                            debug!("Content file exists!");
                                            upper_files.push((content_path, current_path.clone()));
                                        } else {
                                            debug!("Content file does not exist");
                                        }
                                    } else {
                                        debug!(
                                            "No content path for content_id {}",
                                            stream.content_id.0
                                        );
                                    }
                                }
                            }
                            NodeKind::Directory { children } => {
                                debug!("Found directory with {} children", children.len());
                                // Recursively visit all children
                                for (child_name, child_id) in children {
                                    let child_path = current_path.join(child_name);
                                    to_visit.push((*child_id, child_path));
                                }
                            }
                            NodeKind::Symlink { .. } => {
                                // Symlinks don't have upper layer files to clonefile
                                // The symlink target is stored in the node metadata
                            }
                        }
                    } else {
                        debug!("Node {} not found", node_id.0);
                    }
                }
            } else {
                debug!("Backstore does not support native reflink");
            }
        } else {
            debug!("No backstore available");
        }

        Ok(upper_files)
    }

    /// Registers a process with the filesystem, establishing its security identity and process hierarchy.
    /// All filesystem operations require a registered PID obtained from this function.
    ///
    /// This function is idempotent: calling it multiple times for the same process ID will return
    /// the same PID token without modifying the existing registration.
    ///
    /// The process inherits active branch bindings from its parent process (and all ancestors).
    /// If the parent process has an active binding, this process will use the same branch.
    ///
    /// # Parameters
    /// - `pid`: The process ID to register
    /// - `parent_pid`: The parent process ID (use the same PID for root processes)
    /// - `uid`: User ID for security identity
    /// - `gid`: Group ID for security identity
    ///
    /// # Returns
    /// A `PID` token for use in filesystem operations
    pub fn register_process(&self, pid: u32, parent_pid: u32, uid: u32, gid: u32) -> PID {
        self.register_process_with_groups(pid, parent_pid, uid, gid, &[gid])
    }

    /// Registers a process while supplying the full supplementary group list.
    ///
    /// This is the full registration path used by **interpose mode**: it records
    /// the POSIX identity *and* establishes parent-child relationships plus
    /// branch inheritance.  FUSE / FSKit / WinFsp adapters should prefer the
    /// lighter [`register_process_identity`] which only stores identity.
    pub fn register_process_with_groups(
        &self,
        pid: u32,
        parent_pid: u32,
        uid: u32,
        gid: u32,
        groups: &[u32],
    ) -> PID {
        // The workspace root is copied up before the session's first
        // process can name anything (`copy_up_root`).
        self.copy_up_root();
        // Step 1 – identity (shared with register_process_identity)
        let already_known = self.upsert_process_identity(pid, uid, gid, groups);
        if already_known {
            return PID(pid);
        }

        // Step 2 – parent-child hierarchy (interpose-only)
        {
            let mut children = self.process_children.lock().unwrap();
            children.entry(parent_pid).or_default().push(pid);
        }

        {
            let mut parents = self.process_parents.lock().unwrap();
            parents.insert(pid, parent_pid);
        }

        // Step 3 – branch inheritance from parent (interpose-only). A binding
        // made before the process first connected (a launcher binding its
        // child, possibly down into a child branch) is kept: inheritance only
        // fills in a process nobody bound.
        let inherited_branch = self.find_inherited_branch(parent_pid);
        if let Some(branch_id) = inherited_branch {
            let mut branches = self.process_branches.lock().unwrap();
            branches.entry(pid).or_insert(branch_id);
        }

        PID(pid)
    }

    /// Registers only the POSIX identity (uid / gid / groups) of a process.
    ///
    /// Use this from adapters that resolve branches via path prefixes
    /// (FUSE, FSKit, WinFsp).  It does **not** establish parent-child
    /// relationships or inherit branch bindings — those are only meaningful
    /// for the interpose shim.
    pub fn register_process_identity(&self, pid: u32, uid: u32, gid: u32, groups: &[u32]) -> PID {
        self.upsert_process_identity(pid, uid, gid, groups);
        PID(pid)
    }

    /// Convenience wrapper that passes `&[gid]` as the supplementary group list.
    pub fn register_process_identity_simple(&self, pid: u32, uid: u32, gid: u32) -> PID {
        self.register_process_identity(pid, uid, gid, &[gid])
    }

    /// Insert or update the POSIX identity for `pid`.
    /// Returns `true` if the pid was already registered.
    fn upsert_process_identity(&self, pid: u32, uid: u32, gid: u32, groups: &[u32]) -> bool {
        let normalized_groups = Self::normalize_groups(gid, groups);
        let user = User {
            uid,
            gid,
            groups: normalized_groups.clone(),
        };

        let mut identities = self.process_identities.lock().unwrap();
        if let Some(existing) = identities.get_mut(&pid) {
            if existing.uid != uid || existing.gid != gid || existing.groups != normalized_groups {
                existing.uid = uid;
                existing.gid = gid;
                existing.groups = normalized_groups;
            }
            return true;
        }
        identities.insert(pid, user);
        false
    }

    pub fn node_special_kind(&self, nscope: BranchId, node_id_u64: u64) -> Option<SpecialNodeKind> {
        let nodes = self.nodes.lock().ok()?;
        nodes
            .get(nscope, &NodeId(node_id_u64))
            .and_then(|node| node.special_kind.clone())
    }

    fn normalize_groups(primary_gid: u32, groups: &[u32]) -> Vec<u32> {
        let mut normalized = Vec::new();
        if groups.is_empty() {
            normalized.push(primary_gid);
            return normalized;
        }

        for &gid in groups {
            if !normalized.contains(&gid) {
                normalized.push(gid);
            }
        }

        if !normalized.contains(&primary_gid) {
            normalized.push(primary_gid);
        }

        normalized
    }

    fn groups_identity_hash(groups: &[u32]) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut hasher = DefaultHasher::new();
        groups.hash(&mut hasher);
        hasher.finish()
    }

    /// Finds the active branch for a process by walking up the process hierarchy.
    /// Returns the first active branch found in the ancestry chain.
    fn find_inherited_branch(&self, pid: u32) -> Option<BranchId> {
        let branches = self.process_branches.lock().unwrap();
        let parents = self.process_parents.lock().unwrap();

        let mut current_pid = pid;
        loop {
            if let Some(branch) = branches.get(&current_pid) {
                return Some(*branch);
            }

            // Move up to parent
            if let Some(parent) = parents.get(&current_pid) {
                current_pid = *parent;
                // Prevent infinite loops in case of cycles (shouldn't happen in normal process trees)
                if current_pid == pid {
                    break;
                }
            } else {
                break;
            }
        }

        None
    }

    /// The branch `pid` is bound to under interpose, explicitly or by
    /// inheriting its parent's binding when it registered; `None` for a
    /// process that is not bound (it uses [`BranchId::DEFAULT`]).
    ///
    /// The daemon confines a connection from a bound process to that
    /// branch's scope (`agentharborfs-daemon`'s `bound_scope`).
    pub fn interpose_bound_branch(&self, pid: u32) -> Option<BranchId> {
        self.process_branches.lock().unwrap().get(&pid).copied()
    }

    /// The processes bound to `branch_id` under interpose, live or not: a
    /// binding outlives its process until something removes it, so a caller
    /// that asks whether a branch is in use checks which of these still run.
    pub fn branch_bound_pids(&self, branch_id: BranchId) -> Vec<u32> {
        self.process_branches
            .lock()
            .unwrap()
            .iter()
            .filter(|&(_, &bid)| bid == branch_id)
            .map(|(&pid, _)| pid)
            .collect()
    }

    pub(crate) fn branch_for_process(&self, pid: &PID) -> BranchId {
        let process_branches = self.process_branches.lock().unwrap();
        *process_branches.get(&pid.0).unwrap_or(&BranchId::DEFAULT)
    }

    pub(crate) fn user_for_process(&self, pid: &PID) -> Option<User> {
        let identities = self.process_identities.lock().unwrap();
        identities.get(&pid.0).cloned()
    }

    fn has_group(&self, user: &User, gid: u32) -> bool {
        user.gid == gid || user.groups.contains(&gid)
    }

    #[inline]
    fn permissions_log_enabled(&self) -> bool {
        self.permissions_tracing_enabled
    }

    #[allow(clippy::too_many_arguments)]
    fn log_permission_event(
        &self,
        context: &str,
        path: Option<&Path>,
        node: &Node,
        user: &User,
        want_read: bool,
        want_write: bool,
        want_exec: bool,
        allow_read: Option<bool>,
        allow_write: Option<bool>,
        allow_exec: Option<bool>,
        decision: bool,
    ) {
        if !self.permissions_log_enabled() {
            return;
        }
        let node_mode = format!("{:o}", node.mode);
        let path_str = path.map(|p| p.display().to_string());
        debug!(
            target: "agentharborfs::permissions",
            context,
            path = path_str.as_deref().unwrap_or("-"),
            node_uid = node.uid,
            node_gid = node.gid,
            node_mode = %node_mode,
            user_uid = user.uid,
            user_gid = user.gid,
            want_read,
            want_write,
            want_exec,
            allow_read = ?allow_read,
            allow_write = ?allow_write,
            allow_exec = ?allow_exec,
            decision
        );
    }

    fn allowed_for_user(
        &self,
        node: &Node,
        user: &User,
        want_read: bool,
        want_write: bool,
        want_exec: bool,
    ) -> bool {
        let mode = PosixMode {
            owner_uid: node.uid,
            owner_gid: node.gid,
            bits: node.mode,
        };
        let requested = RequestedAccess {
            read: want_read,
            write: want_write,
            execute: want_exec,
        };
        let (allow_r, allow_w, allow_x) = self.mode_access_decisions(mode, user, requested);
        let decision = allow_r && allow_w && allow_x;
        self.log_permission_event(
            "allowed_for_user",
            None,
            node,
            user,
            want_read,
            want_write,
            want_exec,
            Some(allow_r),
            Some(allow_w),
            Some(allow_x),
            decision,
        );
        decision
    }

    fn mode_access_decisions(
        &self,
        mode: PosixMode,
        user: &User,
        requested: RequestedAccess,
    ) -> (bool, bool, bool) {
        if !self.config.security.enforce_posix_permissions {
            return (true, true, true);
        }
        if self.config.security.root_bypass_permissions && user.uid == 0 {
            return (true, true, true);
        }

        let (r_bit, w_bit, x_bit) = if user.uid == mode.owner_uid {
            (0o400, 0o200, 0o100)
        } else if self.has_group(user, mode.owner_gid) {
            (0o040, 0o020, 0o010)
        } else {
            (0o004, 0o002, 0o001)
        };

        let allow_r = !requested.read || (mode.bits & r_bit) != 0;
        let allow_w = !requested.write || (mode.bits & w_bit) != 0;
        let allow_x = !requested.execute || (mode.bits & x_bit) != 0;
        (allow_r, allow_w, allow_x)
    }

    fn mode_allowed_for_user(
        &self,
        mode: PosixMode,
        user: &User,
        requested: RequestedAccess,
    ) -> bool {
        let (allow_read, allow_write, allow_exec) =
            self.mode_access_decisions(mode, user, requested);
        allow_read && allow_write && allow_exec
    }

    fn clear_setid_bits_after_unprivileged_write(node: &mut Node, user: &User) {
        if user.uid == 0 || user.uid == node.uid {
            return;
        }

        if !matches!(node.kind, NodeKind::File { .. }) {
            return;
        }

        let mut mask = 0u32;
        if (node.mode & platform::S_ISUID) != 0 {
            mask |= platform::S_ISUID;
        }
        if (node.mode & platform::S_ISGID) != 0 {
            mask |= platform::S_ISGID;
        }

        if mask != 0 {
            node.mode &= !mask;
        }
    }

    fn get_node_clone(
        &self,
        nscope: impl Into<crate::node_tables::Scope> + Copy,
        node_id: NodeId,
    ) -> FsResult<Node> {
        let nodes = self.nodes.lock().unwrap();
        nodes.get(nscope, &node_id).cloned().ok_or(FsError::NotFound)
    }

    /// Check that `pid`'s user may write the directory `dir_id`, and the sticky
    /// rule for `child`.
    ///
    /// `scope` is the branch the *caller resolved `dir_id` in*, and the node is
    /// looked up there. A branch-explicit caller (`*_in_branch`) passes its
    /// operated `branch`; a plain caller passes `self.branch_for_process(pid)`.
    /// This must not be re-derived from `pid`: a FUSE client serving
    /// `/branches/<id>/` is registered against the mount's default branch, so a
    /// node that exists only in the operated branch (e.g. a copied-up
    /// subdirectory) would be looked up in the wrong branch and answer
    /// `NotFound`, failing the operation with a spurious `ENOENT`.
    fn check_dir_permissions(
        &self,
        scope: impl Into<crate::node_tables::Scope> + Copy,
        pid: &PID,
        dir_id: NodeId,
        child: Option<&Node>,
    ) -> FsResult<()> {
        self.check_dir_permissions_for(scope, pid, dir_id, child.map(EntryOwner::of_node))
    }

    /// [`Self::check_dir_permissions`] for an entry known by its owner
    /// ([`EntryOwner`]): one the branch has no node for, which only the
    /// lower layer has.
    fn check_dir_permissions_for(
        &self,
        scope: impl Into<crate::node_tables::Scope> + Copy,
        pid: &PID,
        dir_id: NodeId,
        child: Option<EntryOwner>,
    ) -> FsResult<()> {
        if !self.config.security.enforce_posix_permissions {
            return Ok(());
        }
        let Some(user) = self.user_for_process(pid) else {
            return Ok(());
        };
        let dir_node = self.get_node_clone(scope, dir_id)?;
        if !self.allowed_for_user(&dir_node, &user, false, true, true) {
            return Err(FsError::AccessDenied);
        }

        if let Some(child) = child {
            let sticky = (dir_node.mode & platform::S_ISVTX) != 0;
            let should_log = sticky && user.uid != 0;
            let should_deny = Self::sticky_rule_denies(dir_node.mode, dir_node.uid, &user, child);

            if should_log {
                let action = if should_deny { "deny" } else { "allow" };
                self.log_sticky_event(pid, dir_id, &dir_node, Some(child), user.uid, action, None);
            }

            if should_deny {
                return Err(FsError::AccessDenied);
            }
        }

        Ok(())
    }

    /// The sticky rule ([`EntryOwner`]): may `user` not remove or rename
    /// `child` from a directory of mode `dir_mode` that `dir_uid` owns? Not
    /// when `S_ISVTX` is set and `user` is neither root nor the owner of
    /// the directory or of `child`.
    fn sticky_rule_denies(dir_mode: u32, dir_uid: u32, user: &User, child: EntryOwner) -> bool {
        (dir_mode & platform::S_ISVTX) != 0
            && user.uid != 0
            && user.uid != dir_uid
            && user.uid != child.uid
    }

    /// The owner, group and mode the lower layer gives its object at `path`
    /// as `branch` sees it ([`Self::lower_stat_in_branch`]): the ones `stat`
    /// reports for an object the branch has no node for.
    fn lower_posix_mode_in_branch(&self, branch: BranchId, path: &Path) -> FsResult<PosixMode> {
        let attrs = self.lower_stat_in_branch(branch, path)?;
        Ok(PosixMode {
            owner_uid: attrs.uid,
            owner_gid: attrs.gid,
            bits: attrs.mode(),
        })
    }

    fn ensure_search_permission(&self, pid: &PID, dir_id: NodeId) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        if !self.config.security.enforce_posix_permissions {
            return Ok(());
        }
        let Some(user) = self.user_for_process(pid) else {
            return Err(FsError::AccessDenied);
        };
        let nodes = self.nodes.lock().unwrap();
        let dir_node = nodes.get(nscope, &dir_id).ok_or(FsError::NotFound)?;
        // Skip the per-call branch-id lookup + groups hashing + mode
        // formatting unless someone is actually subscribed to the
        // permissions trace.  Path resolution calls this for every
        // intermediate component, so on a deep path with logging off
        // we shave several lock acquisitions and a couple of small
        // allocations per LOOKUP/GETATTR.
        if self.permissions_log_enabled() {
            let branch_id = self.branch_for_process(pid);
            let groups_hash = Self::groups_identity_hash(&user.groups);
            let mode_str = format!("{:#o}", dir_node.mode);
            debug!(
                target: "agentharborfs::permissions",
                event = "ensure_search_permission",
                pid = pid.as_u32(),
                branch = %branch_id,
                dir_id = dir_id.0,
                mode = %mode_str,
                dir_uid = dir_node.uid,
                dir_gid = dir_node.gid,
                node_ctime = dir_node.times.ctime,
                node_ctime_nsec = dir_node.times.ctime_nsec,
                user_uid = user.uid,
                user_gid = user.gid,
                user_groups = ?user.groups,
                user_groups_hash = format_args!("{:016x}", groups_hash)
            );
        }
        if self.allowed_for_user(dir_node, &user, false, false, true) {
            Ok(())
        } else {
            Err(FsError::AccessDenied)
        }
    }

    fn check_dir_cross_parent_permissions(
        &self,
        pid: &PID,
        dir_id: NodeId,
        child: &Node,
    ) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        if !self.config.security.enforce_posix_permissions {
            return Ok(());
        }

        let Some(user) = self.user_for_process(pid) else {
            return Ok(());
        };

        let dir_node = self.get_node_clone(nscope, dir_id)?;
        let sticky = (dir_node.mode & platform::S_ISVTX) != 0;
        if !sticky {
            return Ok(());
        }

        if self.config.security.root_bypass_permissions && user.uid == 0 {
            return Ok(());
        }

        let should_deny = user.uid != child.uid;

        let decision = if should_deny {
            "deny_cross_parent"
        } else {
            "allow_cross_parent"
        };
        self.log_sticky_event(
            pid,
            dir_id,
            &dir_node,
            Some(EntryOwner::of_node(child)),
            user.uid,
            decision,
            None,
        );

        if should_deny {
            return Err(FsError::AccessDenied);
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn log_sticky_event(
        &self,
        pid: &PID,
        dir_id: NodeId,
        dir_node: &Node,
        child: Option<EntryOwner>,
        user_uid: u32,
        tag: &str,
        extra: Option<String>,
    ) {
        if user_uid == 0 {
            return;
        }
        let sticky = (dir_node.mode & platform::S_ISVTX) != 0;
        if !sticky {
            return;
        }

        let dir_path = self
            .path_for_node(pid, dir_id)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("inode:{}", dir_id.0));
        let child_uid = child.map(|child| child.uid);
        let child_kind = child.map(|child| child.kind);
        let child_uid_str = child_uid.map(|uid| uid.to_string()).unwrap_or_else(|| "-".to_string());
        let child_kind_str = child_kind.unwrap_or("-");

        if let Ok(mut log) = StdOpenOptions::new()
            .create(true)
            .append(true)
            .open("/tmp/agentharborfs-sticky.log")
        {
            if let Some(extra_str) = extra.as_deref() {
                let _ = writeln!(
                    log,
                    "{} dir_id={} dir_uid={} child_uid={} child_kind={} user_uid={} mode={:o} path={} {}",
                    tag,
                    dir_id.0,
                    dir_node.uid,
                    child_uid_str,
                    child_kind_str,
                    user_uid,
                    dir_node.mode,
                    dir_path,
                    extra_str
                );
            } else {
                let _ = writeln!(
                    log,
                    "{} dir_id={} dir_uid={} child_uid={} child_kind={} user_uid={} mode={:o} path={}",
                    tag,
                    dir_id.0,
                    dir_node.uid,
                    child_uid_str,
                    child_kind_str,
                    user_uid,
                    dir_node.mode,
                    dir_path
                );
            }
        }
    }

    /// Classify a path to determine access policy.
    ///
    /// Consults the per-branch [`Branch::path_policy`] first if `branch_id`
    /// has one set; otherwise falls back to the host-level
    /// `FsConfig.overlay.path_policy`.  This is the per-branch
    /// enforcement point that makes
    /// `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §5.2
    /// classes operative across concurrent sandbox sessions served by a
    /// single shared WinFsp host.
    ///
    /// Priority order (first match wins):
    /// 1. `Blacklisted` — path is in (or under) any `blacklisted_paths` entry,
    ///    including symlink targets that resolve into the blacklist in
    ///    interpose mode.
    /// 2. `Workspace` — path is in (or under) any `workspace_roots` entry
    ///    (or a relative path in interpose mode; or the legacy `lower_root`
    ///    when `workspace_roots` is empty).
    /// 3. `OverlayBackedCache` — path is in (or under) any `overlay_paths`
    ///    entry (spec §5.2 row 2: reads passthrough to host, writes copy-up
    ///    into session upper).
    /// 4. `WritableCarveout` — path is in (or under) any `writable_carveouts`
    ///    entry (writes go directly to host and persist past teardown).
    /// 5. `ReadOnlyPassthrough` — default for any other path (reads
    ///    passthrough to host, writes denied).
    fn classify_path(&self, branch_id: BranchId, path: &Path) -> PathCategory {
        let path = Self::lexically_normalize_path(path);
        let host_policy = &self.config.overlay.path_policy;
        let branch_policy = self.branch_path_policy(branch_id);
        let policy = branch_policy.as_ref().unwrap_or(host_policy);

        // Check blacklist first (highest priority)
        if Self::blacklist_covers(policy, &path) {
            return PathCategory::Blacklisted;
        }

        // SECURITY (interpose mode only): the lexical check above only
        // covers the *link path* the agent named. In interpose
        // (LD_PRELOAD) mode the kernel resolves symlinks against the REAL
        // host filesystem, so an agent can create `link -> /etc/passwd`
        // inside the workspace and then read `link` to exfiltrate a
        // blacklisted host file — the lexical path `…/link` is not itself
        // blacklisted. Treat the blacklist as covering symlink TARGETS:
        // canonicalize the realpath of the requested path and re-check the
        // (resolved) host path against the blacklist before classifying it
        // as anything readable.
        //
        // FUSE mode is contained (the VFS resolves links itself within the
        // overlay), so this realpath probe is scoped to interpose mode to
        // avoid touching the host FS on the hot path otherwise.
        //
        // Defence in depth for § 5.11 "junctions / mount points / directory
        // symlinks onto the workspace volume": the kernel follows a reparse
        // point that the lexical classifier does not, so a junction / mount
        // point / directory symlink whose target is inside the workspace or a
        // blacklisted directory must be classified by its *resolved* target,
        // not its lexical spelling.  `std::fs::canonicalize` follows every
        // reparse point in the path, so the resolved host path is the object
        // an access actually reaches.  A resolved blacklist target denies; a
        // resolved workspace target routes the access through the overlay
        // (mediated) instead of letting it reach the host workspace.  The
        // shim refuses *creating* such a reparse point from inside the
        // sandbox; this covers whatever still reaches the volume (host-placed
        // reparse points, a future hook gap).
        if self.interposed() {
            if let Ok(resolved) = std::fs::canonicalize(&path) {
                let resolved =
                    Self::strip_verbatim_prefix(&Self::lexically_normalize_path(&resolved));
                if resolved != path {
                    if Self::blacklist_covers(policy, &resolved) {
                        return PathCategory::Blacklisted;
                    }
                    for workspace_root in &policy.workspace_roots {
                        let workspace_root = Self::lexically_normalize_path(workspace_root);
                        if resolved == workspace_root || resolved.starts_with(&workspace_root) {
                            return PathCategory::Workspace;
                        }
                    }
                }
            }
        }

        // Interpose can receive relative paths from libc/shell syscalls
        // whose cwd is already inside the workspace. Treat simple relative
        // paths as workspace paths so creation flows such as
        // `mkdir csources_v3 && cd csources_v3` reach normal overlay logic.
        // Leading `..` is not classified here; later path resolution must
        // account for cwd/dirfd context before granting workspace access.
        if self.interposed()
            && path.is_relative()
            && !matches!(
                path.components().next(),
                Some(std::path::Component::ParentDir)
            )
        {
            return PathCategory::Workspace;
        }

        // Check if inside any workspace root
        for workspace_root in &policy.workspace_roots {
            let workspace_root = Self::lexically_normalize_path(workspace_root);
            if path == workspace_root || path.starts_with(&workspace_root) {
                return PathCategory::Workspace;
            }
        }

        // Also check lower_root for backward compatibility
        // (if workspace_roots is empty, lower_root acts as the workspace)
        if policy.workspace_roots.is_empty() {
            if let Some(ref lower_root) = self.config.overlay.lower_root {
                let lower_root = Self::lexically_normalize_path(lower_root);
                if path == lower_root || path.starts_with(&lower_root) {
                    return PathCategory::Workspace;
                }
            }
        }

        // Check overlay-backed cache paths (spec §5.2 row 2).  Priority is
        // below blacklist + workspace and above writable_carveouts: an
        // `--overlay` path that also happens to be listed as a workspace
        // root stays a workspace (full CoW semantics), while an overlay
        // entry beats a `--mount-rw` carveout at the same prefix.
        for overlay in &policy.overlay_paths {
            let overlay = Self::lexically_normalize_path(overlay);
            if path == overlay || path.starts_with(&overlay) {
                return PathCategory::OverlayBackedCache;
            }
        }

        // Check writable carve-outs
        for carveout in &policy.writable_carveouts {
            let carveout = Self::lexically_normalize_path(carveout);
            if path == carveout || path.starts_with(&carveout) {
                return PathCategory::WritableCarveout;
            }
        }

        // Default to read-only passthrough based on policy
        PathCategory::ReadOnlyPassthrough
    }

    /// Whether a blacklisted path covers `path` (already normalized).
    ///
    /// A writable carve-out lying strictly inside a blacklisted path is an
    /// explicit exception to it: the path stays reachable through the
    /// carve-out. This is how a session keeps its own
    /// `recordings/<session>/artifacts` directory while every other recording
    /// is hidden (`specs/Sensitive-Data-Sources.md` § "Session availability"),
    /// and it matches the Linux sandbox, which carries a sandbox mount across
    /// the tmpfs that hides its ancestor. A carve-out equal to or above the
    /// blacklisted path does not un-hide it.
    fn blacklist_covers(policy: &crate::config::PathPolicyConfig, path: &Path) -> bool {
        policy.blacklisted_paths.iter().any(|blacklisted| {
            let blacklisted = Self::lexically_normalize_path(blacklisted);
            if !(path == blacklisted || path.starts_with(&blacklisted)) {
                return false;
            }
            !policy.writable_carveouts.iter().any(|carveout| {
                let carveout = Self::lexically_normalize_path(carveout);
                carveout != blacklisted
                    && carveout.starts_with(&blacklisted)
                    && (path == carveout || path.starts_with(&carveout))
            })
        })
    }

    /// Normalize `.` and `..` path components without touching the filesystem.
    ///
    /// This intentionally differs from `canonicalize()`: symlinks are not followed and the path
    /// does not need to exist. Absolute paths are clamped at their root, matching normal path
    /// resolution inside a mounted filesystem.
    /// Strip a Windows verbatim prefix (`\\?\D:\…` → `D:\…`,
    /// `\\?\UNC\server\share` → `\\server\share`) that `std::fs::canonicalize`
    /// prepends, so a canonicalized host path compares componentwise against
    /// the policy roots (which are stored in their plain drive-letter / UNC
    /// spelling).  A no-op on non-verbatim paths and on non-Windows targets.
    fn strip_verbatim_prefix(path: &Path) -> PathBuf {
        #[cfg(windows)]
        {
            let s = path.to_string_lossy();
            if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
        path.to_path_buf()
    }

    fn lexically_normalize_path(path: &Path) -> PathBuf {
        let mut normalized = PathBuf::new();
        let mut normal_components = 0usize;
        let is_absolute = path.is_absolute();

        for component in path.components() {
            match component {
                std::path::Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
                std::path::Component::RootDir => normalized.push(std::path::MAIN_SEPARATOR_STR),
                std::path::Component::CurDir => {}
                std::path::Component::Normal(name) => {
                    normalized.push(name);
                    normal_components += 1;
                }
                std::path::Component::ParentDir => {
                    if normal_components > 0 {
                        normalized.pop();
                        normal_components -= 1;
                    } else if !is_absolute {
                        normalized.push("..");
                    }
                }
            }
        }

        if normalized.as_os_str().is_empty() {
            if is_absolute {
                PathBuf::from(std::path::MAIN_SEPARATOR_STR)
            } else {
                PathBuf::from(".")
            }
        } else {
            normalized
        }
    }

    fn attributes_from_host_metadata(metadata: &std::fs::Metadata) -> Attributes {
        let to_parts = |time: std::io::Result<std::time::SystemTime>| {
            let ts = time.unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            match ts.duration_since(std::time::SystemTime::UNIX_EPOCH) {
                Ok(dur) => (dur.as_secs() as i64, dur.subsec_nanos()),
                Err(_) => (0, 0),
            }
        };

        let file_type = metadata.file_type();
        let (atime, atime_nsec) = to_parts(metadata.accessed());
        let (mtime, mtime_nsec) = to_parts(metadata.modified());
        let (ctime, ctime_nsec) = to_parts(metadata.created());

        #[cfg(unix)]
        let mode_bits = {
            use std::os::unix::fs::PermissionsExt;
            metadata.permissions().mode() & 0o7777
        };
        #[cfg(not(unix))]
        let mode_bits = 0o777;

        #[cfg(unix)]
        let (uid, gid) = {
            use std::os::unix::fs::MetadataExt;
            (metadata.uid(), metadata.gid())
        };
        #[cfg(not(unix))]
        let (uid, gid) = (0, 0);

        let mode_from_bits = |read: u32, write: u32, exec: u32| FileMode {
            read: (mode_bits & read) != 0,
            write: (mode_bits & write) != 0,
            exec: (mode_bits & exec) != 0,
        };

        Attributes {
            len: metadata.len(),
            times: FileTimes {
                atime,
                atime_nsec,
                mtime,
                mtime_nsec,
                ctime,
                ctime_nsec,
                birthtime: ctime,
                birthtime_nsec: ctime_nsec,
            },
            uid,
            gid,
            is_dir: file_type.is_dir(),
            is_symlink: file_type.is_symlink(),
            special_kind: None,
            nlink: 1,
            mode_user: mode_from_bits(0o400, 0o200, 0o100),
            mode_group: mode_from_bits(0o040, 0o020, 0o010),
            mode_other: mode_from_bits(0o004, 0o002, 0o001),
            mode_bits,
        }
    }

    /// Convert an interposed syscall path into the VFS namespace after lexical normalization.
    ///
    /// Interpose receives host paths under `lower_root`. Normalize before stripping the root so
    /// parent-dir traversal in symlink targets has one consistent workspace classification for
    /// VFS lookup, lower lookup, and upper copy-up.
    fn effective_vfs_path(&self, path: &Path) -> FsResult<PathBuf> {
        let normalized_path = Self::lexically_normalize_path(path);

        if path.is_absolute() && self.interposed() {
            if let Some(ref lower_root) = self.config.overlay.lower_root {
                let normalized_lower_root = Self::lexically_normalize_path(lower_root);
                if normalized_path == normalized_lower_root {
                    Ok(PathBuf::from("/"))
                } else if let Ok(relative) = normalized_path.strip_prefix(&normalized_lower_root) {
                    Ok(PathBuf::from("/").join(relative))
                } else {
                    Err(FsError::PathOutsideWorkspace)
                }
            } else {
                Ok(normalized_path)
            }
        } else {
            Ok(normalized_path)
        }
    }

    /// Whether this core serves interposed processes from a path-mirrored
    /// upper (a scratch interpose core: a `HostFs` or `InMemory` backstore,
    /// no store). Such a core writes file content and parent directories
    /// through to the workspace path, so it keeps the baseline unchanged
    /// only where a sandbox has bound the upper over the workspace
    /// (`AgentHarborFS-Persistence.md` § The interpose transport, item 2).
    pub fn serves_interpose_from_a_path_mirrored_upper(&self) -> bool {
        self.config.interpose.enabled && self.persistence.is_none()
    }

    /// Whether interposed content lives in the path-mirrored upper
    /// directory: only in a scratch interpose core. A persistent core keeps
    /// it in the store like every transport, and routes every operation
    /// through the core (`AgentHarborFS-Persistence.md` § The interpose
    /// transport).
    fn interpose_upper(&self) -> bool {
        self.interposed() && self.persistence.is_none()
    }

    /// Whether the calling thread serves the interpose transport: an
    /// interpose core, called by a thread that has not declared that it
    /// names objects by VFS path ([`Self::serve_vfs_paths_on_this_thread`]).
    /// Interposed paths are host paths, classified against the workspace and
    /// the path policy; a FUSE branch view of the same core names objects
    /// in the branch, as every FUSE host does.
    fn interposed(&self) -> bool {
        self.config.interpose.enabled && !SERVES_VFS_PATHS.with(|serves| serves.get())
    }

    /// Declare that the calling thread serves a transport that names
    /// objects by VFS path (a FUSE branch view), in a core that also serves
    /// interposed processes (`AgentHarborFS-Persistence.md` § The interpose
    /// transport, item 2). For the thread's lifetime.
    pub fn serve_vfs_paths_on_this_thread() {
        SERVES_VFS_PATHS.with(|serves| serves.set(true));
    }

    /// Run `f` as a transport that names objects by VFS path
    /// ([`Self::serve_vfs_paths_on_this_thread`]), on this thread only.
    pub fn with_vfs_paths<T>(f: impl FnOnce() -> T) -> T {
        let previous = SERVES_VFS_PATHS.with(|serves| serves.replace(true));
        let out = f();
        SERVES_VFS_PATHS.with(|serves| serves.set(previous));
        out
    }

    fn interpose_upper_path(&self, path: &Path) -> FsResult<Option<PathBuf>> {
        if !self.interpose_upper() {
            return Ok(None);
        }

        let Some(backstore) = &self.backstore else {
            return Ok(None);
        };
        // An InMemory backstore has no root on disk; see
        // `backstore_path_for_vfs_path`.
        if backstore.root_path().as_os_str().is_empty() {
            return Ok(None);
        }

        let vfs_path = self.effective_vfs_path(path)?;
        Ok(Some(
            backstore.root_path().join(vfs_path.strip_prefix("/").unwrap_or(&vfs_path)),
        ))
    }

    fn lower_lookup_path_for_stat(&self, path: &Path) -> FsResult<PathBuf> {
        if self.interposed() {
            self.effective_vfs_path(path)
        } else {
            Ok(path.to_path_buf())
        }
    }

    fn remove_existing_backstore_entry(path: &Path) -> io::Result<()> {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.is_dir() {
                    fs::remove_dir(path)
                } else {
                    fs::remove_file(path)
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn remove_interpose_upper_file(&self, path: &Path) -> FsResult<()> {
        let Some(upper_path) = self.interpose_upper_path(path)? else {
            return Ok(());
        };

        match fs::symlink_metadata(&upper_path) {
            Ok(meta) if meta.is_dir() => Err(FsError::IsADirectory),
            Ok(_) => fs::remove_file(&upper_path).map_err(FsError::Io),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(FsError::Io(e)),
        }
    }

    /// Internal implementation of path resolution that takes explicit branch_id and user
    /// Resolve a path to a node ID and parent information (read-only)
    fn resolve_path_impl(
        &self,
        branch_id: BranchId,
        path: &Path,
        user_opt: Option<User>,
    ) -> FsResult<(NodeId, Option<(NodeId, String)>)> {
        // PATH_MAX validation (1024 on macOS, 4096 on Linux)
        #[cfg(target_os = "macos")]
        const PATH_MAX: usize = 1024;
        #[cfg(not(target_os = "macos"))]
        const PATH_MAX: usize = 4096;
        if path.as_os_str().len() > PATH_MAX {
            return Err(FsError::NameTooLong);
        }

        // Read the branch root, then release `self.branches` immediately: the
        // rest of resolution only walks `self.nodes`, so there is no reason to
        // hold `branches` across it. Holding both `branches` and `nodes` (nested)
        // for the whole traversal is what let concurrent FSKit operations deadlock
        // when an overlay lower path resolves back INTO the same FSKit mount: the
        // blocking re-entrant `lstat` arrives as a fresh `getattr`/`resolve_id`
        // that needs `branches`, but a sibling op holds it while parked on the
        // wedged mount. Narrowing the hold removes that cross-operation coupling.
        let mut current_node_id = {
            let branches = self.branches.lock().unwrap();
            branches.get(&branch_id).ok_or(FsError::NotFound)?.root_id
        };

        // Handle absolute paths when interpose mode is enabled:
        // In interpose mode, paths come from real syscalls and need to be normalized:
        // - If path equals lower_root → treat as VFS root "/"
        // - If path starts with lower_root → strip prefix and use relative path
        // - If path is absolute but outside lower_root → return PathOutsideWorkspace error
        //   (caller should handle this by proxying to real filesystem for reads)
        //
        // In FUSE/overlay mode (non-interpose), paths are already VFS paths like "/file.txt"
        // and should be used directly without workspace checking.
        let effective_path = self.effective_vfs_path(path)?;

        // Build a list of resolved components, handling ".." by walking up
        enum PathComponent<'a> {
            Normal(std::borrow::Cow<'a, str>),
            ParentDir,
        }
        let mut components: Vec<PathComponent<'_>> = Vec::new();
        for c in effective_path.components() {
            match c {
                std::path::Component::Normal(s) => {
                    // Fix 1: NAME_MAX validation - reject component names > 255 bytes
                    if s.len() > 255 {
                        return Err(FsError::NameTooLong);
                    }
                    // A name that is not UTF-8 is looked up by the key an
                    // entry of that name has (`Self::raw_name_key`), which
                    // no UTF-8 name has. Until 2026-12-12 such a component
                    // was dropped: `/d/<0xff>` named `/d`, and `/d/<0xff>/f`
                    // named `/d/f`, so an unlink of the one removed the
                    // other.
                    let name = match s.to_str() {
                        Some(name) => std::borrow::Cow::Borrowed(name),
                        None => std::borrow::Cow::Owned(Self::raw_name_key(s.as_encoded_bytes())?),
                    };
                    components.push(PathComponent::Normal(name));
                }
                std::path::Component::ParentDir => {
                    // Fix 7: handle ".." by popping the last Normal component if possible
                    // (logical resolution, like shell `cd`)
                    if let Some(PathComponent::Normal(_)) = components.last() {
                        components.pop();
                    } else {
                        components.push(PathComponent::ParentDir);
                    }
                }
                _ => {} // RootDir, CurDir, Prefix - skip
            }
        }

        if components.is_empty() {
            // Root directory
            return Ok((current_node_id, None));
        }

        let nodes = self.nodes.lock().unwrap();
        // Enforce that a process must be registered when permission checks are enabled
        if self.config.security.enforce_posix_permissions && user_opt.is_none() {
            return Err(FsError::AccessDenied);
        }
        let mut parent_node_id = None;
        let mut parent_name = None;
        // Track parent stack for ".." traversal
        let mut parent_stack: Vec<NodeId> = Vec::new();
        // Set when the walk reaches a link node with components left after it.
        let mut crossed_link = false;

        let total = components.len();
        for (i, component) in components.iter().enumerate() {
            match component {
                PathComponent::ParentDir => {
                    // Walk up to parent - pop from parent stack if possible
                    if let Some(prev_parent) = parent_stack.pop() {
                        parent_node_id = parent_stack.last().copied();
                        parent_name = None; // We don't track name for ".." traversal
                        current_node_id = prev_parent;
                    }
                    // else: already at root, stay at root (like real filesystems)
                    if i == total - 1 {
                        return Ok((
                            current_node_id,
                            parent_node_id.map(|p| (p, "..".to_string())),
                        ));
                    }
                }
                PathComponent::Normal(comp) => {
                    let node = nodes.get(branch_id, &current_node_id).ok_or(FsError::NotFound)?;

                    match &node.kind {
                        NodeKind::Directory { children } => {
                            if self.config.security.enforce_posix_permissions {
                                if let Some(user) = &user_opt {
                                    if !self.allowed_for_user(node, user, false, false, true) {
                                        return Err(FsError::AccessDenied);
                                    }
                                }
                            }
                            // Case policy: `crate::casefold::get` is an exact
                            // hash hit in `Sensitive` mode and on the common
                            // same-spelling path in `InsensitivePreserving`
                            // mode; only a differently-cased name pays for a
                            // scan.  Spec: Local-Sandboxing-on-Windows.md §5.6.
                            if let Some(child_id) =
                                crate::casefold::get(children, comp, self.case_sensitivity())
                            {
                                if i == total - 1 {
                                    // Last component
                                    return Ok((
                                        *child_id,
                                        Some((current_node_id, comp.to_string())),
                                    ));
                                } else {
                                    parent_stack.push(current_node_id);
                                    parent_node_id = Some(current_node_id);
                                    parent_name = Some(comp.to_string());
                                    current_node_id = *child_id;
                                }
                            } else {
                                return Err(FsError::NotFound);
                            }
                        }
                        NodeKind::File { .. } => {
                            // current_node_id is a file from a previous iteration;
                            // we cannot look up any child inside a file.
                            return Err(FsError::NotADirectory);
                        }
                        NodeKind::Symlink { .. } => {
                            // current_node_id is a link from a previous
                            // iteration, with components left after it.  In
                            // interpose mode it is followed through the
                            // branch's own view (§ 1.2) — below, once `nodes`
                            // is released.  Elsewhere the kernel resolves
                            // links before FsCore sees a path, so this cannot
                            // be traversed.
                            if !self.interposed() {
                                return Err(FsError::NotADirectory);
                            }
                            crossed_link = true;
                            break;
                        }
                    }
                }
            }
        }

        if crossed_link {
            drop(nodes);
            // Expansion follows every link in the middle of the path, so the
            // path it returns has none left in the branch and this recursion
            // ends there: in the branch, or at `PathOutsideWorkspace` when the
            // link leads out of the workspace (the caller classifies that).
            let normalized = Self::lexically_normalize_path(path);
            let expanded = self.expand_branch_links(branch_id, &normalized, false)?;
            if expanded != normalized {
                return self.resolve_path_impl(branch_id, &expanded, user_opt);
            }
            return Err(FsError::NotADirectory);
        }

        Ok((current_node_id, parent_node_id.zip(parent_name)))
    }

    /// Resolve a path to a node ID and parent information (read-only)
    /// In overlay mode, this will fall back to lower filesystem if no upper entry exists
    fn resolve_path(&self, pid: &PID, path: &Path) -> FsResult<(NodeId, Option<(NodeId, String)>)> {
        let current_branch = self.branch_for_process(pid);
        let user_opt = self.user_for_process(pid);
        self.resolve_path_impl(current_branch, path, user_opt)
    }

    fn path_exists(&self, pid: &PID, path: &Path) -> FsResult<bool> {
        match self.resolve_path(pid, path) {
            Ok(_) => Ok(true),
            Err(FsError::NotFound) => {
                // Also check lower layer in overlay mode (unless whiteout)
                if self.lower_visible(pid, path) {
                    if let Some(lower_fs) = &self.lower_fs {
                        return Ok(lower_fs.stat(path).is_ok());
                    }
                }
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    fn validate_symlink_target(target: &str) -> FsResult<()> {
        // Symlink targets are opaque strings — the kernel resolves them at
        // access time, not at creation time.  Parent-dir (..) components are
        // valid (`../../Lib/foo.py` is common), and so are absolute Windows
        // targets (`C:\dir`, `\\?\C:\dir`, `\\server\share`): `mklink /D
        // link C:\dir` works outside the sandbox, so per
        // `Local-Sandboxing-on-Windows.md` § 1.2 it works inside it, and the
        // target is classified (§ 5.2) when the link is FOLLOWED
        // (`expand_branch_links`), not refused when it is created.
        let _ = target;
        Ok(())
    }

    /// Respell a link target as a host path FsCore can join and classify.
    ///
    /// A reparse buffer's *SubstituteName* is an NT path, and
    /// `CreateSymbolicLinkW` may be given a Win32 verbatim one:
    ///
    /// * `\??\C:\dir` and `\\?\C:\dir` become `C:\dir`;
    /// * `\??\UNC\srv\share\dir` and `\\?\UNC\…` become `\\srv\share\dir`;
    /// * off Windows, `\??\/abs/path` becomes `/abs/path` — the host's own
    ///   absolute spelling, since a POSIX host has no drive letters and
    ///   nothing there can open a `\\?\…` name;
    /// * any other `\??\…` (e.g. `\??\Volume{guid}\dir`) becomes the
    ///   verbatim Win32 spelling `\\?\…` of the same object, left to the
    ///   host to resolve.
    ///
    /// On Windows `/` separators become `\`.  Relative targets otherwise keep
    /// their spelling.  Formats: MS-FSCC 2.1.2.4 / 2.1.2.5
    /// (<https://learn.microsoft.com/openspecs/windows_protocols/ms-fscc/>)
    /// and "Naming Files, Paths, and Namespaces"
    /// (<https://learn.microsoft.com/windows/win32/fileio/naming-a-file>).
    pub(crate) fn link_target_host_spelling(target: &str) -> String {
        #[cfg(windows)]
        let target = target.replace('/', "\\");
        #[cfg(not(windows))]
        let target = target.to_string();
        for prefix in [r"\??\", r"\\?\"] {
            let Some(rest) = target.strip_prefix(prefix) else {
                continue;
            };
            #[cfg(not(windows))]
            if Path::new(rest).is_absolute() {
                return rest.to_string();
            }
            if rest.get(..4).is_some_and(|head| head.eq_ignore_ascii_case("UNC\\")) {
                return format!(r"\\{}", &rest[4..]);
            }
            let bytes = rest.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                return rest.to_string();
            }
            // Off Windows an absolute host path starts with `/` rather than
            // with a drive letter, and the Linux and macOS interpose daemons
            // resolve through this same function (see the `windows_links`
            // module doc). Without this the fallback below respelled
            // `\??\/ws/tdir` as `\\?\/ws/tdir`, a Win32 object name no POSIX
            // host can open, so creating and querying such a link worked while
            // FOLLOWING it answered `NotFound`.
            #[cfg(not(windows))]
            if rest.starts_with('/') {
                return rest.to_string();
            }
            return format!(r"\\?\{rest}");
        }
        target
    }

    /// The host path a link points to, given the link's own absolute host
    /// path and its stored target: an absolute target replaces the path; a
    /// relative one is joined to the link's directory and `..` is collapsed
    /// lexically — how Windows resolves a relative symbolic link, and how
    /// FsCore treats `..` everywhere (`lexically_normalize_path`).  On
    /// Windows a root-relative target (`\dir`) keeps the link's drive,
    /// exactly as `Path::join` does.
    pub(crate) fn link_target_path(link_path: &Path, target: &str) -> PathBuf {
        let spelled = Self::link_target_host_spelling(target);
        let parent = link_path.parent().unwrap_or(link_path);
        Self::lexically_normalize_path(&parent.join(spelled))
    }

    /// `path` respelled under `root` when it names `root` or something below
    /// it under the volume's case rules — drive letters always compare
    /// without case, other components per `cs` — so a link target typed as
    /// `c:\ws\x` reaches the workspace spelled `C:\ws`.  `None` when `path`
    /// is not under `root`.
    fn respell_under(
        root: &Path,
        path: &Path,
        cs: crate::config::CaseSensitivity,
    ) -> Option<PathBuf> {
        use std::path::Component;
        let mut rest = path.components();
        for root_component in root.components() {
            let candidate = rest.next()?;
            let same = match (root_component, candidate) {
                (Component::Prefix(a), Component::Prefix(b)) => a
                    .as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy()),
                (Component::Normal(a), Component::Normal(b)) => {
                    crate::casefold::names_equal(&a.to_string_lossy(), &b.to_string_lossy(), cs)
                }
                (a, b) => a == b,
            };
            if !same {
                return None;
            }
        }
        let mut respelled = root.to_path_buf();
        for component in rest {
            respelled.push(component);
        }
        Some(respelled)
    }

    /// Follow the link nodes of `branch_id` along an interpose host `path`
    /// (Windows-Sandbox-Transparency M2).  `Local-Sandboxing-on-Windows.md`
    /// § 1.2: a link created in the workspace is "a link stored in the
    /// branch. Following it resolves through the session's own view, and the
    /// resolved target is classified (§ 5.2) like any other path."
    ///
    /// Walks `path` through the branch's own node tree.  At a link node in
    /// the middle of the path — or at the final component when
    /// `follow_final` is set — the link's target replaces the components
    /// walked so far ([`Self::link_target_path`]) and the walk restarts on
    /// the result.  It stops, returning the path reached, when the path
    /// leaves the workspace (the host resolves its own links there, and
    /// classifying the result is the caller's job), or when nothing is left
    /// to follow.  Crossing more than [`MAX_LINK_HOPS`] links is
    /// `FsError::TooManySymlinks`.
    ///
    /// Where the walk leaves the branch's own tree — a name the branch has
    /// no node for — the rest of the path is in the lower layer, the host
    /// workspace, and a link there is followed the same way
    /// ([`Self::lower_link_at`]): a junction or symbolic link that was in
    /// the workspace before the session leads through the session's view of
    /// its target, so a path through it and the target's own path reach one
    /// branch object.  Until 2026-10-05 the host kernel followed such a link
    /// to the HOST target when the object was read, and the copy-up a write
    /// makes then put a second copy under the link's path, which diverged
    /// from the first.
    ///
    /// Returns the path reached and the number of links crossed.  Interpose
    /// mode only — FUSE, FSKit and WinFsp hand FsCore paths their kernel
    /// already resolved — and free until some link node exists or the
    /// branch has a lower layer whose links are followed
    /// ([`Self::lower_links_followed`]).
    fn expand_branch_links_counted(
        &self,
        branch_id: BranchId,
        path: &Path,
        follow_final: bool,
    ) -> FsResult<(PathBuf, u32)> {
        use std::path::Component;
        if !self.interposed() || !path.is_absolute() {
            return Ok((path.to_path_buf(), 0));
        }
        let lower_links = self.lower_links_followed(branch_id);
        if !lower_links && !self.link_nodes_exist.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok((path.to_path_buf(), 0));
        }
        let Some(lower_root) = self.config.overlay.lower_root.as_ref() else {
            return Ok((path.to_path_buf(), 0));
        };
        let lower_root = Self::lexically_normalize_path(lower_root);
        let root_id = {
            let branches = self.branches.lock().unwrap();
            match branches.get(&branch_id) {
                Some(branch) => branch.root_id,
                None => return Ok((path.to_path_buf(), 0)),
            }
        };
        let cs = self.case_sensitivity();
        let mut current = Self::lexically_normalize_path(path);
        let mut hops = 0u32;
        loop {
            let Ok(relative) = current.strip_prefix(&lower_root) else {
                return Ok((current, hops));
            };
            let names: Vec<String> = relative
                .components()
                .filter_map(|c| match c {
                    Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect();
            // The branch's own tree first: a node shadows the lower layer.
            // `left_branch_at` is the first name the branch has no node for,
            // under a directory node — where the lower layer takes over.
            let (link, left_branch_at) = {
                let nodes = self.nodes.lock().unwrap();
                let mut node_id = root_id;
                let mut link = None;
                let mut left_branch_at = None;
                for (index, name) in names.iter().enumerate() {
                    let Some(NodeKind::Directory { children }) =
                        nodes.get(branch_id, &node_id).map(|n| &n.kind)
                    else {
                        break;
                    };
                    let Some(child_id) = crate::casefold::get(children, name, cs) else {
                        left_branch_at = Some(index);
                        break;
                    };
                    let Some(child) = nodes.get(branch_id, child_id) else {
                        break;
                    };
                    if let NodeKind::Symlink { target, .. } = &child.kind {
                        if index + 1 < names.len() || follow_final {
                            link = Some((index, target.clone()));
                        }
                        break;
                    }
                    node_id = *child_id;
                }
                (link, left_branch_at)
            };
            let link = match (link, left_branch_at) {
                (Some(link), _) => Some(link),
                (None, Some(from)) if lower_links => {
                    let last = if follow_final {
                        names.len()
                    } else {
                        names.len() - 1
                    };
                    self.lower_link_at(branch_id, &lower_root, &names, from, last)?
                }
                _ => None,
            };
            let Some((index, target)) = link else {
                return Ok((current, hops));
            };
            hops += 1;
            if hops > MAX_LINK_HOPS {
                return Err(FsError::TooManySymlinks);
            }
            let mut link_path = lower_root.clone();
            for name in &names[..=index] {
                link_path.push(name);
            }
            let mut resolved = Self::link_target_path(&link_path, &target);
            for name in &names[index + 1..] {
                resolved.push(name);
            }
            let resolved = Self::lexically_normalize_path(&resolved);
            // A target may name the workspace, or a blacklisted directory,
            // through 8.3 short names; compare it in the roots' spelling.
            let resolved = self.long_spelling_of_link_target(branch_id, &resolved);
            current = Self::respell_under(&lower_root, &resolved, cs).unwrap_or(resolved);
        }
    }

    /// Are the links of `branch_id`'s lower layer followed by FsCore
    /// ([`Self::expand_branch_links_counted`], [`Self::branch_path_crosses_link`],
    /// [`Self::link_query_in_branch`])?  On Windows, for a branch that falls
    /// back to a lower layer (not sealed): `Local-Sandboxing-on-Windows.md`
    /// § 1.2 makes a link in the workspace one the session's view follows,
    /// and the host workspace is the lower layer.  The Linux and macOS
    /// interpose daemons keep letting the host resolve lower-layer links —
    /// no spec of theirs decides it.
    fn lower_links_followed(&self, branch_id: BranchId) -> bool {
        cfg!(windows)
            && self.lower_fs.is_some()
            && self.should_fallback_to_lower_for_branch(branch_id)
    }

    /// The first link of the lower layer among `names[from..last]`, the
    /// components below `base` (the lower root's host path, or `/` for a
    /// VFS path) that the branch has no node for: its index and its target
    /// as stored.  `names[..from]` are directories of the branch, so the
    /// walk starts at `from`; it stops at a name that is no directory
    /// (nothing below it can be a link) and at a name the lower layer does
    /// not have.  A whited-out name — deleted in the branch, a link removed
    /// with `RemoveDirectoryW` among them — ends it too, and with
    /// `FsError::NotFound` when names follow it: nothing is below a deleted
    /// object, though the host still has what was there.  A plain directory
    /// is remembered (`lower_plain_dirs`), so a later walk through it asks
    /// the host nothing.
    fn lower_link_at(
        &self,
        branch_id: BranchId,
        base: &Path,
        names: &[String],
        from: usize,
        last: usize,
    ) -> FsResult<Option<(usize, String)>> {
        let Some(lower_fs) = self.lower_fs.as_ref() else {
            return Ok(None);
        };
        let cs = self.case_sensitivity();
        let mut prefix = base.to_path_buf();
        for name in &names[..from] {
            prefix.push(name);
        }
        for (index, name) in names.iter().enumerate().take(last).skip(from) {
            prefix.push(name);
            // The branch took this name from the lower layer, or a directory
            // above it: what the host has here is not the branch's.
            if !self.lower_visible_in_branch(branch_id, &prefix) {
                return if index + 1 < names.len() {
                    Err(FsError::NotFound)
                } else {
                    Ok(None)
                };
            }
            let key = crate::casefold::fold_key(&prefix.to_string_lossy(), cs);
            if self.lower_plain_dirs.lock().unwrap().contains(&key) {
                continue;
            }
            match lower_fs.lookup(&prefix) {
                Ok(crate::LowerObject::Directory) => {
                    let mut known = self.lower_plain_dirs.lock().unwrap();
                    if known.len() >= LOWER_DIR_CACHE_LIMIT {
                        known.clear();
                    }
                    known.insert(key);
                }
                Ok(crate::LowerObject::Link { target, .. }) => return Ok(Some((index, target))),
                Ok(crate::LowerObject::Other) | Err(_) => return Ok(None),
            }
        }
        Ok(None)
    }

    /// `target` — the absolute host path a link leads to — with every 8.3
    /// short name that could change how it classifies replaced by the long
    /// name, so § 5.2 sees the object it names (`Local-Sandboxing-on-Windows.md`
    /// § 5.6: "8.3 short names where enabled … must canonicalize these
    /// consistently before policy lookup").  A link target is stored as the
    /// process spelled it, and a short spelling of the workspace shares no
    /// prefix with the workspace root: without this the link would leave the
    /// branch (a directory created only in the session would not be found,
    /// a write would be denied as read-only passthrough) and a short
    /// spelling of a blacklisted directory would be compared in that
    /// spelling (Windows-Sandbox-Transparency M3).
    ///
    /// The rule is the one the shim and the WinFsp adapter apply to every
    /// path (`ah_win_short_names::resolve_short_names`): only a component
    /// shaped like an 8.3 name, at a position where it could alias a root,
    /// is looked up, on the host volume — the daemon runs outside the
    /// sandbox, with no private device map.  Paths with no such component
    /// are returned unchanged without touching the file system.
    #[cfg(windows)]
    fn long_spelling_of_link_target(&self, branch_id: BranchId, target: &Path) -> PathBuf {
        use ah_win_short_names::{AliasCache, Root, RootKind, resolve_short_names, win32};
        let Some(spelled) = target.to_str() else {
            return target.to_path_buf();
        };
        let oracle = win32::DirectHostOracle;
        let host_policy = &self.config.overlay.path_policy;
        let branch_policy = self.branch_path_policy(branch_id);
        let policy = branch_policy.as_ref().unwrap_or(host_policy);
        let mut roots = Vec::new();
        let mut add = |kind: RootKind, paths: &[PathBuf]| {
            for root in paths {
                if let Some(root) = root.to_str().and_then(|r| Root::new(kind, r, &oracle)) {
                    roots.push(root);
                }
            }
        };
        if let Some(lower_root) = &self.config.overlay.lower_root {
            add(RootKind::Workspace, std::slice::from_ref(lower_root));
        }
        add(RootKind::Workspace, &policy.workspace_roots);
        add(RootKind::Blacklist, &policy.blacklisted_paths);
        add(RootKind::Carveout, &policy.writable_carveouts);
        add(RootKind::Overlay, &policy.overlay_paths);
        // Per call, not per process: only a path that crossed a link gets
        // here, and the roots' aliases are host state that may appear later.
        let cache = AliasCache::default();
        PathBuf::from(resolve_short_names(spelled, &roots, &oracle, &cache))
    }

    /// No 8.3 names outside Windows.
    #[cfg(not(windows))]
    fn long_spelling_of_link_target(&self, _branch_id: BranchId, target: &Path) -> PathBuf {
        target.to_path_buf()
    }

    /// [`Self::expand_branch_links_counted`] without the count.
    fn expand_branch_links(
        &self,
        branch_id: BranchId,
        path: &Path,
        follow_final: bool,
    ) -> FsResult<PathBuf> {
        Ok(self.expand_branch_links_counted(branch_id, path, follow_final)?.0)
    }

    /// [`Self::expand_branch_links`] in the branch `pid` is bound to — the
    /// first step of every path operation that can cross a link, so the
    /// classification and resolution after it see the link's target.
    fn expand_links_for(&self, pid: &PID, path: &Path, follow_final: bool) -> FsResult<PathBuf> {
        self.expand_branch_links(self.branch_for_process(pid), path, follow_final)
    }

    /// The target and kind of a host link (a lower-layer or out-of-workspace
    /// one, which FsCore does not own) as the host reports them — the
    /// SubstituteName as stored, a junction as a junction
    /// (`crate::overlay::host_link`); `InvalidArgument` for an object that
    /// is not a link.
    fn host_link_info(path: &Path) -> FsResult<(String, LinkKind)> {
        match crate::overlay::host_link(path) {
            Ok(Some(link)) => Ok(link),
            Ok(None) => Err(FsError::InvalidArgument),
            Err(e) => Err(match e.kind() {
                io::ErrorKind::NotFound => FsError::NotFound,
                io::ErrorKind::PermissionDenied => FsError::AccessDenied,
                _ => FsError::Io(e),
            }),
        }
    }

    /// The kind of a link node, `None` for any other node — what a directory
    /// listing reports for the entry (Windows-Sandbox-Transparency M3).
    fn node_link_kind(node: &Node) -> Option<LinkKind> {
        match &node.kind {
            NodeKind::Symlink { kind, .. } => Some(*kind),
            _ => None,
        }
    }

    /// Create a new file node
    fn create_file_node(&self, nscope: BranchId, content_id: ContentId) -> FsResult<NodeId> {
        let node_id = self.allocate_node_id();
        let (now_sec, now_nsec) = Self::current_time_components();

        let mut streams = HashMap::new();
        streams.insert("".to_string(), StreamState::new(content_id, 0)); // Default unnamed stream

        let node = Node {
            id: node_id,
            kind: NodeKind::File { streams },
            times: FileTimes {
                atime: now_sec,
                atime_nsec: now_nsec,
                mtime: now_sec,
                mtime_nsec: now_nsec,
                ctime: now_sec,
                ctime_nsec: now_nsec,
                birthtime: now_sec,
                birthtime_nsec: now_nsec,
            },
            mode: 0o644,
            uid: self.config.security.default_uid,
            gid: self.config.security.default_gid,
            special_kind: None,
            xattrs: HashMap::new(),
            acls: HashMap::new(),
            flags: 0,
            nlink: 1,
            stable_ino: None,
            host_identity: None,
            #[cfg(unix)]
            passthrough_fd: None,
        };

        self.nodes.lock().unwrap().insert(nscope, node_id, node);
        Ok(node_id)
    }

    fn create_special_node(&self, nscope: BranchId, kind: SpecialNodeKind) -> FsResult<NodeId> {
        let node_id = self.allocate_node_id();
        let (now_sec, now_nsec) = Self::current_time_components();

        let node = Node {
            id: node_id,
            kind: NodeKind::File {
                streams: HashMap::new(),
            },
            times: FileTimes {
                atime: now_sec,
                atime_nsec: now_nsec,
                mtime: now_sec,
                mtime_nsec: now_nsec,
                ctime: now_sec,
                ctime_nsec: now_nsec,
                birthtime: now_sec,
                birthtime_nsec: now_nsec,
            },
            mode: 0o644,
            uid: self.config.security.default_uid,
            gid: self.config.security.default_gid,
            special_kind: Some(kind),
            xattrs: HashMap::new(),
            acls: HashMap::new(),
            flags: 0,
            nlink: 1,
            stable_ino: None,
            host_identity: None,
            #[cfg(unix)]
            passthrough_fd: None,
        };

        self.nodes.lock().unwrap().insert(nscope, node_id, node);
        Ok(node_id)
    }

    /// Create a new directory node
    pub(crate) fn create_directory_node(&self, nscope: BranchId) -> FsResult<NodeId> {
        let node_id = self.allocate_node_id();
        let (now_sec, now_nsec) = Self::current_time_components();

        let node = Node {
            id: node_id,
            kind: NodeKind::Directory {
                children: HashMap::new(),
            },
            times: FileTimes {
                atime: now_sec,
                atime_nsec: now_nsec,
                mtime: now_sec,
                mtime_nsec: now_nsec,
                ctime: now_sec,
                ctime_nsec: now_nsec,
                birthtime: now_sec,
                birthtime_nsec: now_nsec,
            },
            mode: 0o755,
            uid: self.config.security.default_uid,
            gid: self.config.security.default_gid,
            special_kind: None,
            xattrs: HashMap::new(),
            acls: HashMap::new(),
            flags: 0,
            nlink: 2, // '.' and '..'
            stable_ino: None,
            host_identity: None,
            #[cfg(unix)]
            passthrough_fd: None,
        };

        self.nodes.lock().unwrap().insert(nscope, node_id, node);
        Ok(node_id)
    }

    /// Change ownership of a node addressed by path
    pub fn set_owner(&self, pid: &PID, path: &Path, uid: u32, gid: u32) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // Overlay: copy-up lower-only files before mutation
        self.ensure_overlay_copy_up(pid, path)?;
        let (node_id, parent_info) = match self.resolve_path(pid, path) {
            Ok(resolved) => resolved,
            Err(err) => {
                debug!(
                    target: "agentharborfs::metadata",
                    path = %path.display(),
                    requested_uid = uid,
                    requested_gid = gid,
                    ?err,
                    "set_owner failed to resolve path"
                );
                return Err(err);
            }
        };
        let branch_id = self.branch_for_process(pid);
        if let Some((parent_id, _)) = parent_info {
            if self.permissions_log_enabled() {
                let nodes = self.nodes.lock().unwrap();
                if let Some(parent_node) = nodes.get(nscope, &parent_id) {
                    let mode_str = format!("{:#o}", parent_node.mode);
                    debug!(
                        target: "agentharborfs::permissions",
                        event = "set_owner_parent_mode",
                        branch = %branch_id,
                        pid = pid.as_u32(),
                        parent_id = parent_id.0,
                        mode = %mode_str,
                        parent_uid = parent_node.uid,
                        parent_gid = parent_node.gid,
                        parent_ctime = parent_node.times.ctime,
                        parent_ctime_nsec = parent_node.times.ctime_nsec
                    );
                }
            }
            self.ensure_search_permission(pid, parent_id)?;
        }
        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
        if self.permissions_log_enabled() {
            let mode_str = format!("{:#o}", node.mode);
            debug!(
                target: "agentharborfs::permissions",
                event = "set_owner_target_mode",
                branch = %branch_id,
                pid = pid.as_u32(),
                node_id = node_id.0,
                path = %path.display(),
                mode = %mode_str,
                node_uid = node.uid,
                node_gid = node.gid,
                requested_uid = uid,
                requested_gid = gid,
                node_ctime = node.times.ctime,
                node_ctime_nsec = node.times.ctime_nsec
            );
        }
        let (new_uid, new_gid, changed_uid, changed_gid) =
            self.evaluate_owner_change(pid, node, uid, gid)?;
        let old_uid = node.uid;
        let old_gid = node.gid;
        node.uid = new_uid;
        node.gid = new_gid;
        if self.permissions_log_enabled() {
            let branch_id = self.branch_for_process(pid);
            debug!(
                target: "agentharborfs::permissions",
                event = "set_node_owner_applied",
                branch = %branch_id,
                pid = pid.as_u32(),
                node_id = node_id.0,
                old_uid,
                old_gid,
                new_uid,
                new_gid,
                node_mode = format_args!("{:#o}", node.mode),
                node_ctime = node.times.ctime,
                node_ctime_nsec = node.times.ctime_nsec
            );
        }
        if changed_uid || changed_gid {
            // Clear setuid/setgid on metadata ownership change
            node.mode &= !0o6000;
        }
        let (sec, nsec) = Self::current_time_components();
        node.times.ctime = sec;
        node.times.ctime_nsec = nsec;

        // Emit Modified event for metadata change
        #[cfg(feature = "events")]
        self.emit_event(EventKind::Modified {
            path: path.to_string_lossy().to_string(),
        });

        Ok(())
    }

    /// Percent-encode arbitrary bytes: `[A-Za-z0-9._-]` as they are, every
    /// other byte as `%XX` (uppercase hex), `%` itself included, so no two
    /// byte strings have one encoding ([`Self::raw_name_of_key`] decodes it).
    fn percent_encode_name(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 3);
        for &b in bytes {
            let is_safe = b.is_ascii_uppercase()
                || b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'-' | b'_' | b'.');
            if is_safe {
                s.push(b as char);
            } else {
                s.push('%');
                s.push_str(&format!("{:02X}", b));
            }
        }
        s
    }

    /// The key in a directory's `children` of the entry named `bytes`, as
    /// the by-id entry points are given names (FSKit's `FSFileName`, a byte
    /// string: `AgentHarborFS-FsKit-Adapter.md`). One key per name, and one
    /// name per key:
    ///
    /// - a UTF-8 name is its own key, as the path entry points key it, so
    ///   both reach one entry by one name;
    /// - any other name is [`NON_UTF8_NAME_KEY_MARK`] (NUL) and then its
    ///   percent-encoding ([`Self::percent_encode_name`]). No UTF-8 name's
    ///   key holds a NUL, so none is the key of a name that is not UTF-8;
    /// - a name no directory entry can have is refused with
    ///   `InvalidArgument`, which the adapters answer `EINVAL`, as the FSKit
    ///   adapter's spec asks of a value the core refuses: the empty name,
    ///   `.` and `..`, and a name that holds `/` or NUL. A filename is made
    ///   of any bytes but those two
    ///   (POSIX.1-2024 § 3.146 Filename,
    ///   <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap03.html#tag_03_146>),
    ///   and a NUL in a UTF-8 name would let it spell the key of another.
    ///
    /// Until 2026-12-12 a name that is not UTF-8 was keyed by its
    /// percent-encoding alone, which is itself a UTF-8 name: `b"\xff"` and
    /// `"%FF"` were one entry. Whichever was made first refused the other,
    /// and a lookup of `%FF`, by id or by path, found the `\xff` file.
    fn raw_name_key(bytes: &[u8]) -> FsResult<String> {
        if matches!(bytes, b"" | b"." | b"..") || bytes.iter().any(|&b| b == b'/' || b == 0) {
            return Err(FsError::InvalidArgument);
        }
        Ok(match std::str::from_utf8(bytes) {
            Ok(name) => name.to_string(),
            Err(_) => {
                let mut key = String::from(NON_UTF8_NAME_KEY_MARK);
                key.push_str(&Self::percent_encode_name(bytes));
                key
            }
        })
    }

    /// The name of the entry keyed `key`: the inverse of
    /// [`Self::raw_name_key`]. A key without the mark (every name the path
    /// entry points make, and every name the lower layer lists) is the
    /// name's UTF-8 bytes.
    fn raw_name_of_key(key: &str) -> Vec<u8> {
        let Some(encoded) = key.strip_prefix(NON_UTF8_NAME_KEY_MARK) else {
            return key.as_bytes().to_vec();
        };
        let hex = |b: Option<&u8>| b.and_then(|&b| (b as char).to_digit(16));
        let encoded = encoded.as_bytes();
        let mut name = Vec::with_capacity(encoded.len());
        let mut i = 0;
        while i < encoded.len() {
            match (encoded[i], hex(encoded.get(i + 1)), hex(encoded.get(i + 2))) {
                (b'%', Some(high), Some(low)) => {
                    // Two hex digits: at most 0xFF.
                    name.push((high * 16 + low) as u8);
                    i += 3;
                }
                (byte, _, _) => {
                    name.push(byte);
                    i += 1;
                }
            }
        }
        name
    }

    /// Create a child under a parent directory by parent node id and raw name bytes.
    /// Returns created node id.
    pub fn create_child_by_id(
        &self,
        nscope: BranchId,
        parent_id_u64: u64,
        name_bytes: &[u8],
        item_type: u32,
        mode: u32,
    ) -> FsResult<u64> {
        let parent_id = NodeId(parent_id_u64);
        let mut nodes = self.nodes.lock().unwrap();
        let parent_node = nodes.get_mut(nscope, &parent_id).ok_or(FsError::NotFound)?;

        // Determine internal name used for map lookup
        let internal_name = Self::raw_name_key(name_bytes)?;

        // Ensure parent is a directory and the child doesn't exist
        match &mut parent_node.kind {
            NodeKind::Directory { children } => {
                if crate::casefold::contains_key(children, &internal_name, self.case_sensitivity())
                {
                    return Err(FsError::AlreadyExists);
                }
            }
            _ => return Err(FsError::NotADirectory),
        }
        drop(nodes);

        // Create the node
        let new_node_id = match item_type {
            0 => {
                // file
                let content_id = self.storage.allocate(&[])?;
                self.create_file_node(nscope, content_id)?
            }
            1 => {
                // directory
                self.create_directory_node(nscope)?
            }
            _ => return Err(FsError::InvalidArgument),
        };

        // Apply mode. The name is not kept anywhere else: its key decodes
        // to it (`raw_name_of_key`), so a listing reports the name the entry
        // has, after a rename too.
        {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(n) = nodes.get_mut(nscope, &new_node_id) {
                n.mode = mode;
            }
        }

        // Insert into parent directory
        self.link_child_into_parent(nscope, parent_id, &internal_name, new_node_id)?;

        Ok(new_node_id.0)
    }

    /// Get attributes of a child under a parent directory by raw name bytes
    pub fn getattr_child_by_id_name(
        &self,
        nscope: BranchId,
        parent_id_u64: u64,
        name_bytes: &[u8],
    ) -> FsResult<Attributes> {
        let parent_id = NodeId(parent_id_u64);
        let internal_name = Self::raw_name_key(name_bytes)?;

        let nodes = self.nodes.lock().unwrap();
        let parent = nodes.get(nscope, &parent_id).ok_or(FsError::NotFound)?;
        let child_id = match &parent.kind {
            NodeKind::Directory { children } => {
                crate::casefold::get(children, &internal_name, self.case_sensitivity())
                    .ok_or(FsError::NotFound)
                    .copied()?
            }
            _ => return Err(FsError::NotADirectory),
        };
        drop(nodes);
        self.get_node_attributes(nscope, child_id)
    }

    /// Resolve child node id by parent id and raw name bytes
    pub fn resolve_child_id_by_id_name(
        &self,
        nscope: BranchId,
        parent_id_u64: u64,
        name_bytes: &[u8],
    ) -> FsResult<u64> {
        let parent_id = NodeId(parent_id_u64);
        let internal_name = Self::raw_name_key(name_bytes)?;

        let nodes = self.nodes.lock().unwrap();
        let parent = nodes.get(nscope, &parent_id).ok_or(FsError::NotFound)?;
        let child_id = match &parent.kind {
            NodeKind::Directory { children } => {
                crate::casefold::get(children, &internal_name, self.case_sensitivity())
                    .ok_or(FsError::NotFound)
                    .copied()?
            }
            _ => return Err(FsError::NotADirectory),
        };
        Ok(child_id.0)
    }

    /// Update node timestamps
    fn update_node_times(&self, nscope: BranchId, node_id: NodeId, times: FileTimes) {
        {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(node) = nodes.get_mut(nscope, &node_id) {
                node.times = times;
            }
        }
        self.settle_blob_mtime(nscope, node_id);
    }

    /// A persistent core reports a file's modification time from its blob
    /// when the blob's is later than the node's: a process may have written
    /// through a forwarded descriptor since the core last saw the stream
    /// (`get_node_attributes` overlay; `AgentHarborFS-Persistence.md` § The
    /// interpose transport). Times set through the core would then be lost
    /// to the blob's own, so the blob is given the node's modification time
    /// when it is later. A blob another version still shares is first
    /// replaced by this branch's own (Eager Upperization), so the times
    /// never reach a snapshot or another branch. Best effort: a blob that
    /// cannot be updated leaves the blob's time reported.
    #[cfg(unix)]
    fn settle_blob_mtime(&self, nscope: BranchId, node_id: NodeId) {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        if self.persistence.is_none() {
            return;
        }
        let stream = |core: &Self| {
            let nodes = core.nodes.lock().unwrap();
            let node = nodes.get(nscope, &node_id)?;
            match &node.kind {
                NodeKind::File { streams } => streams
                    .get("")
                    .map(|s| (s.content_id, (node.times.mtime, node.times.mtime_nsec))),
                _ => None,
            }
        };
        let Some((content_id, mtime)) = stream(self) else {
            return;
        };
        let later = |content_id| {
            self.storage
                .get_content_path(content_id)
                .and_then(|p| fs::metadata(&p).ok().map(|m| (p, m)))
                .filter(|(_, m)| (m.mtime(), m.mtime_nsec() as u32) > mtime)
                .map(|(p, _)| p)
        };
        if later(content_id).is_none() {
            return;
        }
        if self.eager_upperize_for_write(nscope, node_id).is_err() {
            return;
        }
        let Some((content_id, mtime)) = stream(self) else {
            return;
        };
        let Some(blob) = later(content_id) else {
            return;
        };
        let Ok(blob) = std::ffi::CString::new(blob.as_os_str().as_bytes()) else {
            return;
        };
        let times = [
            libc::timespec {
                tv_sec: 0,
                tv_nsec: libc::UTIME_OMIT,
            },
            libc::timespec {
                tv_sec: mtime.0 as libc::time_t,
                tv_nsec: mtime.1 as _,
            },
        ];
        // SAFETY: `blob` is a NUL-terminated path and `times` two timespecs.
        unsafe { libc::utimensat(libc::AT_FDCWD, blob.as_ptr(), times.as_ptr(), 0) };
    }

    #[cfg(not(unix))]
    fn settle_blob_mtime(&self, _nscope: BranchId, _node_id: NodeId) {}

    fn getattr_with_node_id(
        &self,
        pid: &PID,
        path: &Path,
    ) -> FsResult<(Attributes, Option<NodeId>)> {
        let nscope = self.branch_for_process(pid);
        match self.resolve_path(pid, path) {
            Ok((node_id, _)) => {
                let attrs = self.get_node_attributes(nscope, node_id)?;
                if let Some(kind) = &attrs.special_kind {
                    debug!(
                        target: "agentharborfs::core.attr",
                        event = "getattr_path",
                        path = %path.display(),
                        node_id = node_id.0,
                        special = ?kind,
                        mode = format_args!("{:#o}", attrs.mode_bits)
                    );
                }
                Ok((attrs, Some(node_id)))
            }
            Err(FsError::NotFound) => {
                // Fall back to lower layer only if:
                // 1. Overlay is enabled
                // 2. The branch is NOT sealed (i.e., Lazy mode allows lower fallback)
                // 3. The path is NOT whiteout (deleted from lower layer)
                if self.lower_visible(pid, path) {
                    if let Some(lower_fs) = &self.lower_fs {
                        if let Ok(attrs) = lower_fs.stat(path) {
                            return Ok((attrs, None));
                        }
                    }
                }
                // Final interpose fallback, mirroring `stat`/`lstat`: an
                // unhooked NT call may have created the file directly in the
                // backstore. `readdir` already merges such entries
                // (`merge_backstore_dir_entries`), so without this `getattr`
                // reports ENOENT for a name the listing just returned — the
                // `-????????? … FETCH_HEAD` line `ls` prints when readdir
                // succeeds and `lstat` does not.
                if let Some(attrs) = self.try_reconcile_unhooked_backstore_entry(pid, path) {
                    return Ok((attrs, None));
                }
                Err(FsError::NotFound)
            }
            Err(e) => Err(e),
        }
    }

    /// Get file attributes
    pub fn getattr(&self, pid: &PID, path: &Path) -> FsResult<Attributes> {
        self.getattr_with_node_id(pid, path).map(|(attrs, _)| attrs)
    }

    /// Get file attributes in a specific branch
    pub fn getattr_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> FsResult<Attributes> {
        let user_opt = self.user_for_process(pid);
        match self.resolve_path_impl(branch, path, user_opt) {
            Ok((node_id, _)) => {
                // For backstores that support FUSE passthrough (e.g. HostFs),
                // writes can bypass our `WRITE` handler — the kernel writes
                // straight to the backing fd and our in-memory `stream.size`
                // stays at the value captured at CREATE / last refresh.  A
                // sibling process doing `stat(2)` then reads the stale size
                // and (with the kernel page cache short-circuit) gets a
                // zero-length read.  Refresh from disk here so every
                // getattr reflects the backing file's authoritative size.
                self.refresh_node_backing_size_if_passthrough(branch, node_id);
                let attrs = self.get_node_attributes(branch, node_id)?;
                Ok(attrs)
            }
            Err(FsError::NotFound) => {
                // Fall back to lower layer only if overlay is enabled, branch is not sealed,
                // and the path is not whiteout.
                if self.lower_visible_in_branch(branch, path) {
                    if let Some(lower_fs) = &self.lower_fs {
                        if let Ok(attrs) = lower_fs.stat(path) {
                            return Ok(attrs);
                        }
                    }
                }
                // Same final interpose fallback as `getattr_with_node_id`, but
                // only when the caller is asking about the branch this pid is
                // actually on: reconciliation registers a node in *that*
                // branch's tree, so running it for a cross-branch query would
                // write into the wrong branch.
                if self.branch_for_process(pid) == branch {
                    if let Some(attrs) = self.try_reconcile_unhooked_backstore_entry(pid, path) {
                        return Ok(attrs);
                    }
                }
                Err(FsError::NotFound)
            }
            Err(e) => Err(e),
        }
    }

    /// The identity of the object `path` names in `branch`, as a file system
    /// that reports file identities gives it ([`ObjectIdentity`]; Windows'
    /// `FileInternalInformation`, `Local-Sandboxing-on-Windows.md` § 5.8
    /// "File identity"). A link node is the link itself. `Ok(None)` for a
    /// lower-layer object the lower file system reports no identity for.
    ///
    /// The branch root is the lower root's object when there is a lower
    /// layer: the root node is the workspace directory the program reaches
    /// it as, and the host lists that directory under its own identity.
    pub fn object_identity_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> FsResult<Option<ObjectIdentity>> {
        let user_opt = self.user_for_process(pid);
        let is_root = path.components().all(|c| matches!(c, std::path::Component::RootDir));
        match self.resolve_path_impl(branch, path, user_opt) {
            Ok((node_id, _)) => {
                if is_root {
                    if let Some(lower_fs) = self.lower_fs.as_ref() {
                        if self.is_overlay_enabled() {
                            if let Ok(Some(id)) = lower_fs.identity(path) {
                                return Ok(Some(ObjectIdentity::Host(id.file_index)));
                            }
                        }
                    }
                }
                Ok(Some(self.node_identity(branch, node_id)))
            }
            Err(FsError::NotFound) => {
                if !self.lower_visible_in_branch(branch, path) {
                    return Err(FsError::NotFound);
                }
                let lower_fs = self.lower_fs.as_ref().ok_or(FsError::NotFound)?;
                Ok(lower_fs.identity(path)?.map(|id| ObjectIdentity::Host(id.file_index)))
            }
            Err(e) => Err(e),
        }
    }

    /// [`Self::object_identity_in_branch`] for each of `names` in the
    /// directory `dir`, in order — `None` for a name with no identity. A
    /// lower-layer entry's comes from one listing of the lower directory,
    /// not from one host query per entry.
    pub fn child_identities_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        dir: &Path,
        names: &[&str],
    ) -> Vec<Option<ObjectIdentity>> {
        let user_opt = self.user_for_process(pid);
        let cs = self.case_sensitivity();
        let mut lower: Option<HashMap<String, u64>> = None;
        names
            .iter()
            .map(|name| {
                let path = dir.join(name);
                match self.resolve_path_impl(branch, &path, user_opt.clone()) {
                    Ok((node_id, _)) => Some(self.node_identity(branch, node_id)),
                    Err(FsError::NotFound) => {
                        if !self.lower_visible_in_branch(branch, &path) {
                            return None;
                        }
                        let lower_fs = self.lower_fs.as_ref()?;
                        let listing = lower.get_or_insert_with(|| {
                            lower_fs
                                .identities_in(dir)
                                .unwrap_or_default()
                                .into_iter()
                                .map(|(n, id)| (crate::casefold::fold_key(&n, cs), id.file_index))
                                .collect()
                        });
                        listing
                            .get(&crate::casefold::fold_key(name, cs))
                            .map(|index| ObjectIdentity::Host(*index))
                    }
                    Err(_) => None,
                }
            })
            .collect()
    }

    /// What a Windows open of the workspace object `path` names in `branch`
    /// reports of it besides its identity — its `FILE_ATTRIBUTE_*` bits,
    /// size, allocation size and four times ([`ObjectMetadata`]) — and so
    /// what every by-name query of it reports (`Local-Sandboxing-on-Windows.md`
    /// § 1.2, § 5.8 "File attributes", "File size and times"). `path` is a
    /// path of the branch, as [`Self::object_identity_in_branch`] takes it.
    ///
    /// One record per object, kept where the object keeps its data: a
    /// lower-layer object nothing in the session has copied up reports the
    /// host object's; an object of the branch reports its copy's in the
    /// backstore, which the session's forwarded handle is on — so a write,
    /// truncation or time change made through that handle, which the
    /// overlay's node never sees, is what the next query reports. The
    /// interposed copy-up gave the copy the host object's attributes
    /// ([`Self::copy_lower_attributes_to_upper`]), an interposed create the
    /// open's. The branch root is the workspace directory the program
    /// reaches it as, and reports that directory's.
    ///
    /// `None` when the platform keeps no such record (everywhere but
    /// Windows), for an object with no copy of its own (outside interpose
    /// mode, or a link node — whose record is the link's), and for a name
    /// that does not exist; the caller then reports what the object's kind
    /// and its `stat` imply.
    pub fn object_metadata_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> Option<ObjectMetadata> {
        let user_opt = self.user_for_process(pid);
        let is_root = path.components().all(|c| matches!(c, std::path::Component::RootDir));
        match self.resolve_path_impl(branch, path, user_opt) {
            // The branch root is the lower root until it is copied up
            // (`copy_up_root`), its copy afterwards, as every directory.
            Ok(_) if is_root && !self.root_record_is_its_copy() => {
                self.lower_fs.as_ref()?.metadata(path).ok().flatten()
            }
            Ok((node_id, _)) => match self.link_node_metadata(branch, node_id) {
                Some(link) => Some(ObjectMetadata {
                    attributes: self.upper_metadata(path).map_or(0, |m| m.attributes),
                    ..link
                }),
                None => self.upper_metadata(path),
            },
            Err(FsError::NotFound) => {
                if !self.lower_visible_in_branch(branch, path) {
                    return None;
                }
                self.lower_fs.as_ref()?.metadata(path).ok().flatten()
            }
            Err(_) => None,
        }
    }

    /// The record of a link node of the branch ([`ObjectMetadata`]): the
    /// link's own times — a host link's, copied up with it, or those of the
    /// link the session made — and no size of its own; its attributes are
    /// the caller's to fill in (0 here). A link node's copy in the backstore
    /// is only the empty placeholder an open of the link itself is served on
    /// ([`Self::fd_open_windows_resolve_target`]), which is given these
    /// times at every open of the link (`give_placeholder_the_links_times`).
    /// `None` for a node that is no link, and off Windows.
    fn link_node_metadata(
        &self,
        nscope: impl Into<crate::node_tables::Scope> + Copy,
        node_id: NodeId,
    ) -> Option<ObjectMetadata> {
        if !cfg!(windows) {
            return None;
        }
        let nodes = self.nodes.lock().unwrap();
        let node = nodes.get(nscope, &node_id)?;
        if !matches!(node.kind, NodeKind::Symlink { .. }) {
            return None;
        }
        let t = node.times;
        Some(ObjectMetadata {
            attributes: 0,
            size: 0,
            allocation_size: 0,
            creation_time: unix_to_filetime(t.birthtime, t.birthtime_nsec),
            last_access_time: unix_to_filetime(t.atime, t.atime_nsec),
            last_write_time: unix_to_filetime(t.mtime, t.mtime_nsec),
            change_time: unix_to_filetime(t.ctime, t.ctime_nsec),
        })
    }

    /// Give the placeholder at `upper` that an open of the link node
    /// `node_id` itself is served on the link's times
    /// ([`Self::link_node_metadata`]), so the handle reports what a listing
    /// and a by-name query of the link report. Called at every open of the
    /// link itself. Best-effort; off Windows a no-op.
    fn give_placeholder_the_links_times(
        &self,
        upper: &Path,
        nscope: impl Into<crate::node_tables::Scope> + Copy,
        node_id: NodeId,
    ) {
        #[cfg(windows)]
        if let Some(link) = self.link_node_metadata(nscope, node_id) {
            let times = crate::win_host_object::Times {
                creation: link.creation_time,
                last_access: link.last_access_time,
                last_write: link.last_write_time,
                change: link.change_time,
            };
            if let Err(error) = crate::win_host_object::set_times(upper, times) {
                debug!(?upper, %error, "could not give a link's placeholder its times");
            }
        }
        #[cfg(not(windows))]
        let _ = (upper, nscope, node_id);
    }

    /// The Windows `FILE_ATTRIBUTE_*` bits of the workspace object `path`
    /// names in `branch`: those of [`Self::object_metadata_in_branch`].
    pub fn file_attributes_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> Option<u32> {
        self.object_metadata_in_branch(branch, pid, path).map(|m| m.attributes)
    }

    /// [`Self::object_metadata_in_branch`] for each of `names` in the
    /// directory `dir`, in order, as a listing of `dir` reports them: from
    /// at most two listings — the directory's copy in the backstore for the
    /// entries of the branch, the lower directory for the others — not from
    /// one query per entry. A listing is the file system's own answer, so an
    /// entry reports what the host's listing of the same object would: on
    /// NTFS, a file still being written as its directory entry last
    /// recorded it.
    pub fn child_metadata_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        dir: &Path,
        names: &[&str],
    ) -> Vec<Option<ObjectMetadata>> {
        let user_opt = self.user_for_process(pid);
        let cs = self.case_sensitivity();
        let listing_of =
            |entries: Vec<(String, ObjectMetadata)>| -> HashMap<String, ObjectMetadata> {
                entries
                    .into_iter()
                    .map(|(name, metadata)| (crate::casefold::fold_key(&name, cs), metadata))
                    .collect()
            };
        let mut upper: Option<HashMap<String, ObjectMetadata>> = None;
        let mut lower: Option<HashMap<String, ObjectMetadata>> = None;
        names
            .iter()
            .map(|name| {
                let path = dir.join(name);
                let key = crate::casefold::fold_key(name, cs);
                match self.resolve_path_impl(branch, &path, user_opt.clone()) {
                    Ok((node_id, _)) => {
                        let listed = upper
                            .get_or_insert_with(|| listing_of(self.upper_dir_metadata(dir)))
                            .get(&key)
                            .copied();
                        match self.link_node_metadata(branch, node_id) {
                            Some(link) => Some(ObjectMetadata {
                                attributes: listed.map_or(0, |m| m.attributes),
                                ..link
                            }),
                            None => listed,
                        }
                    }
                    Err(FsError::NotFound) => {
                        if !self.lower_visible_in_branch(branch, &path) {
                            return None;
                        }
                        let lower_fs = self.lower_fs.as_ref()?;
                        lower
                            .get_or_insert_with(|| {
                                listing_of(lower_fs.metadata_in(dir).unwrap_or_default())
                            })
                            .get(&key)
                            .copied()
                    }
                    Err(_) => None,
                }
            })
            .collect()
    }

    /// What an open of the backstore copy of the branch object at
    /// `vfs_path` reports ([`Self::object_metadata_in_branch`]); `None`
    /// outside interpose mode, off Windows, or when the object has no copy.
    fn upper_metadata(&self, vfs_path: &Path) -> Option<ObjectMetadata> {
        #[cfg(windows)]
        {
            if !self.interpose_upper() {
                return None;
            }
            let upper = self.backstore_path_for_vfs_path(vfs_path)?;
            crate::win_host_object::query(&upper).ok().map(|object| object.metadata())
        }
        #[cfg(not(windows))]
        {
            let _ = vfs_path;
            None
        }
    }

    /// What a listing of the backstore copy of the branch directory
    /// `vfs_dir` reports of its entries, from one listing; empty where
    /// [`Self::upper_metadata`] has none.
    fn upper_dir_metadata(&self, vfs_dir: &Path) -> Vec<(String, ObjectMetadata)> {
        #[cfg(windows)]
        {
            if !self.interpose_upper() {
                return Vec::new();
            }
            let Some(upper) = self.backstore_path_for_vfs_path(vfs_dir) else {
                return Vec::new();
            };
            crate::win_host_object::list_dir(&upper)
                .map(|entries| {
                    entries
                        .into_iter()
                        .map(|e| {
                            let metadata = e.metadata();
                            (e.name, metadata)
                        })
                        .collect()
                })
                .unwrap_or_default()
        }
        #[cfg(not(windows))]
        {
            let _ = vfs_dir;
            Vec::new()
        }
    }

    /// What a Windows open of the object an interposed process names
    /// `path` reports of it ([`ObjectMetadata`]; `path` a host path, links
    /// of the branch followed but a final one, as [`Self::lstat`] takes it)
    /// — what its by-name queries (`GetFileAttributes{,Ex}W`,
    /// `NtQuery{,Full}AttributesFile`) report; `NtQueryInformationByName`
    /// reads the same host object ([`Self::queried_by_name`]).
    /// A workspace object's is [`Self::object_metadata_in_branch`]; an
    /// object outside the workspace is the host's own and reports the
    /// host's (an overlay-backed cache entry its copy's once it has one).
    /// `None` as there, and for a blacklisted path.
    pub fn interposed_object_metadata(&self, pid: &PID, path: &Path) -> Option<ObjectMetadata> {
        let expanded = self.expand_links_for(pid, path, false).ok()?;
        self.interposed_object_metadata_expanded(pid, &expanded)
    }

    /// The Windows `FILE_ATTRIBUTE_*` bits of the object an interposed
    /// process names `path`: those of [`Self::interposed_object_metadata`].
    pub fn interposed_file_attributes(&self, pid: &PID, path: &Path) -> Option<u32> {
        self.interposed_object_metadata(pid, path).map(|m| m.attributes)
    }

    /// The body of [`Self::interposed_object_metadata`], on a path whose
    /// branch links but a final one are already followed.
    fn interposed_object_metadata_expanded(
        &self,
        pid: &PID,
        expanded: &Path,
    ) -> Option<ObjectMetadata> {
        let branch = self.branch_for_process(pid);
        if self.interposed() {
            match self.classify_path(branch, expanded) {
                PathCategory::Blacklisted => return None,
                PathCategory::Workspace => {}
                PathCategory::OverlayBackedCache => {
                    return self.host_object_metadata(
                        &self
                            .interpose_upper_path(expanded)
                            .ok()
                            .flatten()
                            .filter(|upper| upper.symlink_metadata().is_ok())
                            .unwrap_or_else(|| expanded.to_path_buf()),
                    );
                }
                PathCategory::WritableCarveout | PathCategory::ReadOnlyPassthrough => {
                    return self.host_object_metadata(expanded);
                }
            }
        }
        let vfs_path = self.effective_vfs_path(expanded).ok()?;
        self.object_metadata_in_branch(branch, pid, &vfs_path)
    }

    /// What a query of the object an interposed process names `path` **by
    /// name** reads (`NtQueryInformationByName`, under
    /// `GetFileInformationByName` and CPython ≥ 3.12's `os.stat`;
    /// `Local-Sandboxing-on-Windows.md` § 1.2): `path` is a host path, its
    /// branch links followed but a final one, which a query by name never
    /// follows.
    ///
    /// The object is looked up exactly as [`Self::lstat`] looks it up, so a
    /// name the session removed, a missing directory on the way or a
    /// blacklisted path fails as there. Nothing is opened or copied up:
    /// [`QueriedByName::host_object`] is the host object that already holds
    /// the object's metadata — an object the branch has not changed is the
    /// lower layer's object itself, one it has is its copy in the backstore
    /// (where its data, times and attributes live, and what an open of it
    /// is served on), an object outside the workspace is the host's own.
    pub fn queried_by_name(&self, pid: &PID, path: &Path) -> FsResult<QueriedByName> {
        let nscope = self.branch_for_process(pid);
        let branch = self.branch_for_process(pid);
        let expanded = self.expand_links_for(pid, path, false)?;
        // The same lookup, and so the same failures, as a path query.
        self.lstat_expanded(pid, &expanded)?;
        let file_index = self
            .workspace_object_identity(branch, pid, &expanded)
            .map_or(0, ObjectIdentity::file_index);
        let category = if self.interposed() {
            self.classify_path(branch, &expanded)
        } else {
            PathCategory::Workspace
        };
        let existing = |p: PathBuf| p.symlink_metadata().is_ok().then_some(p);
        let host_object = match category {
            PathCategory::Blacklisted => return Err(FsError::AccessDenied),
            PathCategory::WritableCarveout | PathCategory::ReadOnlyPassthrough => {
                Some(expanded.clone())
            }
            PathCategory::OverlayBackedCache => self
                .interpose_upper_path(&expanded)
                .ok()
                .flatten()
                .and_then(existing)
                .or_else(|| Some(expanded.clone())),
            PathCategory::Workspace => {
                let vfs_path = self.effective_vfs_path(&expanded)?;
                let lower_object = || {
                    let lower_root = self.config.overlay.lower_root.as_ref()?;
                    existing(lower_root.join(vfs_path.strip_prefix("/").unwrap_or(&vfs_path)))
                };
                let is_root =
                    vfs_path.components().all(|c| matches!(c, std::path::Component::RootDir));
                let user = self.user_for_process(pid);
                match self.resolve_path_impl(branch, &vfs_path, user) {
                    // The branch root is the workspace directory the program
                    // reaches it as (as for its identity and attributes),
                    // until it is copied up (`copy_up_root`); its copy, the
                    // backstore root, afterwards, as for every directory.
                    Ok(_)
                        if is_root
                            && self.is_overlay_enabled()
                            && !self.root_record_is_its_copy() =>
                    {
                        lower_object()
                    }
                    // A node of the branch: its copy in the backstore, when
                    // it has one (a link node has none until an open of the
                    // link itself makes its placeholder). A directory made in
                    // the branch gets its empty backstore directory here if
                    // it has none yet, as an open of it does
                    // (`fd_open_windows_resolve_expanded`): that directory is
                    // what every handle on it is served on, so the query by
                    // name and a later handle read one object.
                    Ok((node_id, _)) => {
                        let copy = self.backstore_path_for_vfs_path(&vfs_path);
                        let is_dir = matches!(
                            self.nodes.lock().unwrap().get(nscope, &node_id).map(|n| &n.kind),
                            Some(NodeKind::Directory { .. })
                        );
                        match copy {
                            Some(copy) if copy.symlink_metadata().is_ok() => Some(copy),
                            Some(copy) if is_dir => {
                                self.copy_up_directory_chain(branch, &vfs_path).ok().map(|()| copy)
                            }
                            _ => None,
                        }
                    }
                    // Not in the branch: the lower layer's object, which the
                    // lookup above found visible — or an entry an unhooked
                    // call made in the backstore, which that lookup
                    // reconciled.
                    Err(FsError::NotFound) => lower_object()
                        .filter(|_| self.lower_visible_in_branch(branch, &vfs_path))
                        .or_else(|| self.backstore_path_for_vfs_path(&vfs_path).and_then(existing)),
                    Err(e) => return Err(e),
                }
            }
        };
        Ok(QueriedByName {
            host_object,
            volume_object: self.backstore.as_ref().map(|b| b.root_path().to_path_buf()),
            file_index,
        })
    }

    /// What an open of the host object at `path` reports; `None` off
    /// Windows.
    fn host_object_metadata(&self, path: &Path) -> Option<ObjectMetadata> {
        #[cfg(windows)]
        {
            crate::win_host_object::query(path).ok().map(|object| object.metadata())
        }
        #[cfg(not(windows))]
        {
            let _ = path;
            None
        }
    }

    /// What a listing reports of the objects the entries of the directory
    /// handle `handle_id` name ([`Self::child_metadata_in_branch`]), for
    /// `names` — the entries a listing of it returned — in order; `None`
    /// for each entry of a listing outside the workspace.
    pub fn listing_object_metadata(
        &self,
        pid: &PID,
        handle_id: HandleId,
        names: &[&str],
    ) -> FsResult<Vec<Option<ObjectMetadata>>> {
        let listed = {
            let handles = self.handles.lock().unwrap();
            match &handles.get(&handle_id).ok_or(FsError::InvalidArgument)?.kind {
                HandleType::Directory { listed, .. } => listed.clone(),
                HandleType::File { .. } => return Err(FsError::InvalidArgument),
            }
        };
        Ok(match listed {
            Some((branch, dir)) if !names.is_empty() => {
                self.child_metadata_in_branch(branch, pid, &dir, names)
            }
            _ => vec![None; names.len()],
        })
    }

    /// The `.` and `..` entries a Windows listing of the directory handle
    /// `handle_id` holds ahead of its other entries
    /// (`agentharborfs_proto::dot_entries`) — none for a volume root (a
    /// workspace that is a drive's root), and none off Windows. They lead
    /// the stream, so only the handle's first read carries them: asked for
    /// once its listing is taken ([`DirListing`]) — by that first read —
    /// there are none, and a scan restarted on a fresh stream has them
    /// again.
    ///
    /// `.` reports what an open of the directory reports — its identity
    /// ([`Self::object_identity_in_branch`]) and record
    /// ([`Self::object_metadata_in_branch`]) where it is named now, or, for a
    /// directory another open removed, its node's. `..` reports its parent's
    /// — the workspace's own parent, a host directory, for the workspace
    /// root — or, on a ReFS volume, the directory's own record with file id
    /// 0, as ReFS reports it (`win_host_object::dot_dot_record`); a parent
    /// that cannot be asked about is reported so too.
    pub fn listing_dot_entries(
        &self,
        pid: &PID,
        handle_id: HandleId,
    ) -> FsResult<Vec<ListingDotEntry>> {
        #[cfg(windows)]
        {
            use agentharborfs_proto::dot_entries::{self, DotDotRecord};
            let (node_id, listed, host_dir) = {
                let handles = self.handles.lock().unwrap();
                let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;
                match &handle.kind {
                    HandleType::Directory {
                        listed,
                        listing: DirListing::Deferred(source),
                        ..
                    } => (
                        handle.node_id,
                        listed.clone(),
                        match source {
                            DirListingSource::Host(dir) => Some(dir.clone()),
                            _ => None,
                        },
                    ),
                    // Read already: the stream is past its `.` and `..`.
                    HandleType::Directory { .. } => return Ok(Vec::new()),
                    HandleType::File { .. } => return Err(FsError::InvalidArgument),
                }
            };
            let host_entry = |path: &Path| {
                crate::win_host_object::query(path).ok().map(|object| ListingDotEntry {
                    name: dot_entries::DOT,
                    file_index: object.file_index,
                    metadata: Some(object.metadata()),
                })
            };
            let (dot, parent, record) = match (listed, host_dir) {
                (Some((branch, opened_at)), _) => {
                    let now = if node_id == NodeId(0) {
                        Some(opened_at.clone())
                    } else {
                        self.node_path_in_branch(branch, pid, node_id, &opened_at)
                    };
                    let workspace = self.config.overlay.lower_root.clone();
                    let dir = now.as_deref().unwrap_or(&opened_at);
                    let at_root =
                        dir.components().all(|c| matches!(c, std::path::Component::RootDir));
                    if !dot_entries::lists_dot_entries(
                        at_root && workspace.as_ref().is_some_and(|w| w.parent().is_none()),
                    ) {
                        return Ok(Vec::new());
                    }
                    let in_branch = |path: &Path| ListingDotEntry {
                        name: dot_entries::DOT,
                        file_index: self
                            .object_identity_in_branch(branch, pid, path)
                            .ok()
                            .flatten()
                            .map_or(0, ObjectIdentity::file_index),
                        metadata: self.object_metadata_in_branch(branch, pid, path),
                    };
                    let dot = match &now {
                        Some(path) => in_branch(path),
                        None => ListingDotEntry {
                            name: dot_entries::DOT,
                            file_index: self.node_identity(branch, node_id).file_index(),
                            metadata: self.node_directory_metadata(branch, node_id),
                        },
                    };
                    let parent = if at_root {
                        workspace.as_deref().and_then(Path::parent).and_then(host_entry)
                    } else {
                        dir.parent().map(in_branch)
                    };
                    let record = workspace
                        .as_deref()
                        .map_or(DotDotRecord::Parent, crate::win_host_object::dot_dot_record);
                    (dot, parent, record)
                }
                (None, Some(dir)) => {
                    let Some(parent_dir) = dir.parent() else {
                        return Ok(Vec::new());
                    };
                    let Some(dot) = host_entry(&dir) else {
                        return Ok(Vec::new());
                    };
                    (
                        dot,
                        host_entry(parent_dir),
                        crate::win_host_object::dot_dot_record(&dir),
                    )
                }
                (None, None) => return Ok(Vec::new()),
            };
            let without_id = ListingDotEntry {
                file_index: 0,
                ..dot
            };
            let dot_dot = match record {
                DotDotRecord::DirectoryWithoutId => without_id,
                DotDotRecord::Parent => parent.unwrap_or(without_id),
            };
            Ok(vec![
                dot,
                ListingDotEntry {
                    name: dot_entries::DOT_DOT,
                    ..dot_dot
                },
            ])
        }
        #[cfg(not(windows))]
        {
            let _ = (pid, handle_id);
            Ok(Vec::new())
        }
    }

    /// The record of the directory node `node_id` of `branch` itself — a directory with
    /// the node's times — for one no name leads to any more
    /// ([`Self::listing_dot_entries`]); `None` for a node that is no
    /// directory.
    #[cfg(windows)]
    fn node_directory_metadata(&self, branch: BranchId, node_id: NodeId) -> Option<ObjectMetadata> {
        let nodes = self.nodes.lock().unwrap();
        let node = nodes.get(branch, &node_id)?;
        if !matches!(node.kind, NodeKind::Directory { .. }) {
            return None;
        }
        let t = node.times;
        Some(ObjectMetadata {
            attributes: windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY,
            size: 0,
            allocation_size: 0,
            creation_time: unix_to_filetime(t.birthtime, t.birthtime_nsec),
            last_access_time: unix_to_filetime(t.atime, t.atime_nsec),
            last_write_time: unix_to_filetime(t.mtime, t.mtime_nsec),
            change_time: unix_to_filetime(t.ctime, t.ctime_nsec),
        })
    }

    /// The attributes of the objects the entries of the directory handle
    /// `handle_id` name: those of [`Self::listing_object_metadata`].
    pub fn listing_file_attributes(
        &self,
        pid: &PID,
        handle_id: HandleId,
        names: &[&str],
    ) -> FsResult<Vec<Option<u32>>> {
        Ok(self
            .listing_object_metadata(pid, handle_id, names)?
            .into_iter()
            .map(|m| m.map(|m| m.attributes))
            .collect())
    }

    /// A node's [`ObjectIdentity`]: the host object it was copied up from,
    /// else the node itself.
    fn node_identity(
        &self,
        nscope: impl Into<crate::node_tables::Scope> + Copy,
        node_id: NodeId,
    ) -> ObjectIdentity {
        let nodes = self.nodes.lock().unwrap();
        match nodes.get(nscope, &node_id).and_then(|n| n.host_identity) {
            Some(index) => ObjectIdentity::Host(index),
            None => ObjectIdentity::Node(node_id.0),
        }
    }

    /// Get node attributes
    fn get_node_attributes(
        &self,
        nscope: impl Into<crate::node_tables::Scope> + Copy,
        node_id: NodeId,
    ) -> FsResult<Attributes> {
        let nodes = self.nodes.lock().unwrap();
        let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;

        let (len, is_dir, is_symlink) = match &node.kind {
            NodeKind::File { streams } => {
                // Size is the size of the unnamed stream (default data stream)
                let size = streams.get("").map(|stream| stream.size).unwrap_or(0);
                (size, false, false)
            }
            NodeKind::Directory { .. } => (0, true, false),
            NodeKind::Symlink { target, .. } => (target.len() as u64, false, true),
        };

        // Extract permission bits from mode (ignore file type bits in high bits)
        let perm_bits = node.mode & 0o777;

        if let Some(kind) = &node.special_kind {
            debug!(
                target: "agentharborfs::core.attr",
                node_id = node_id.0,
                special = ?kind,
                mode = format_args!("{:#o}", node.mode)
            );
        }

        Ok(Attributes {
            len,
            times: node.times,
            uid: node.uid,
            gid: node.gid,
            is_dir,
            is_symlink,
            special_kind: node.special_kind.clone(),
            nlink: node.nlink,
            mode_user: FileMode {
                read: (perm_bits & 0o400) != 0,
                write: (perm_bits & 0o200) != 0,
                exec: (perm_bits & 0o100) != 0,
            },
            mode_group: FileMode {
                read: (perm_bits & 0o040) != 0,
                write: (perm_bits & 0o020) != 0,
                exec: (perm_bits & 0o010) != 0,
            },
            mode_other: FileMode {
                read: (perm_bits & 0o004) != 0,
                write: (perm_bits & 0o002) != 0,
                exec: (perm_bits & 0o001) != 0,
            },
            mode_bits: node.mode,
        })
    }

    // Snapshot operations

    pub fn snapshot_create(&self, name: Option<&str>) -> FsResult<SnapshotId> {
        let current_pid = PID::new(Self::current_process_id());
        self.snapshot_create_for_pid(&current_pid, name)
    }

    pub fn snapshot_create_for_pid(&self, pid: &PID, name: Option<&str>) -> FsResult<SnapshotId> {
        let current_branch = self.branch_for_process(pid);
        self.snapshot_create_for_branch(current_branch, name)
    }

    /// Create a snapshot of a specific branch's state.
    ///
    /// This captures the branch's current root node as a snapshot, allowing
    /// new branches to be created from this point-in-time state. The branch
    /// is identified directly by its `BranchId`, bypassing PID-based
    /// resolution.
    pub fn snapshot_create_for_branch(
        &self,
        branch_id: BranchId,
        name: Option<&str>,
    ) -> FsResult<SnapshotId> {
        self.snapshot_create_inner(branch_id, name, false, None)
    }

    /// [`Self::snapshot_create_for_branch`] on behalf of a control channel
    /// bound to `within` (`None`: an unbound one), which the snapshot records
    /// as [`Self::snapshot_created_within`].
    pub fn snapshot_create_for_branch_within(
        &self,
        branch_id: BranchId,
        name: Option<&str>,
        within: Option<BranchId>,
    ) -> FsResult<SnapshotId> {
        self.snapshot_create_inner(branch_id, name, false, within)
    }

    /// The scopes `snapshot` was created within, nearest first (empty for
    /// one created unbound, or an unknown id).
    pub fn snapshot_created_within(&self, snapshot: SnapshotId) -> Vec<BranchId> {
        self.snapshots
            .lock()
            .ok()
            .and_then(|s| s.get(&snapshot).map(|s| s.created_within.clone()))
            .unwrap_or_default()
    }

    /// The scopes `branch` was created within, nearest first (empty for one
    /// created unbound, or an unknown id).
    pub fn branch_created_within(&self, branch: BranchId) -> Vec<BranchId> {
        self.branches
            .lock()
            .ok()
            .and_then(|b| b.get(&branch).map(|b| b.created_within.clone()))
            .unwrap_or_default()
    }

    /// The chain an object created on a channel bound to `within` records:
    /// `within`, then the scopes `within` itself was created within.
    fn creation_scopes(&self, within: Option<BranchId>) -> Vec<BranchId> {
        let Some(within) = within else {
            return Vec::new();
        };
        let mut chain = vec![within];
        chain.extend(self.branch_created_within(within));
        chain
    }

    /// Snapshot `branch_id`. An `implicit` snapshot is one
    /// `branch_create_from_current` takes to share the source branch's state:
    /// it is not listed and costs no backstore materialization.
    fn snapshot_create_inner(
        &self,
        branch_id: BranchId,
        name: Option<&str>,
        implicit: bool,
        created_within: Option<BranchId>,
    ) -> FsResult<SnapshotId> {
        // A persistent core holds its store for the whole operation, so no
        // commit interleaves between taking the branch's pending changes and
        // moving them to the snapshot (`crate::persist`).
        let mut store = self.persistence.as_ref().map(|p| p.lock_store());
        let snapshot_id = SnapshotId::new();
        let name_owned = name.map(|s| s.to_string());
        let snapshot_name = name_owned
            .clone()
            .unwrap_or_else(|| format!("snapshot_{}", hex::encode(snapshot_id.0)));

        let (branch_root_id, whiteouts, opaque_dirs, sealed_from_lower) = {
            let branches = self.branches.lock().unwrap();
            let branch = branches.get(&branch_id).ok_or_else(|| {
                warn!(%branch_id, "snapshot_create_for_branch: branch not found");
                FsError::NotFound
            })?;
            (
                branch.root_id,
                branch.whiteouts.clone(),
                branch.opaque_dirs.clone(),
                branch.sealed_from_lower,
            )
        };

        // If we have a backstore that supports native snapshots, delegate to it
        // A persistent core's snapshots are immutable through its object
        // tables and copy-on-write blobs; they need no materialized copy.
        if let Some(backstore) =
            self.backstore.as_ref().filter(|_| !implicit && self.persistence.is_none())
        {
            if backstore.supports_native_snapshots() {
                backstore.snapshot_native(&snapshot_name)?;
            } else if backstore.supports_native_reflink() {
                let upper_files = self.collect_upper_layer_files(branch_id, branch_root_id)?;
                debug!("Collected {} upper files for snapshot", upper_files.len());
                // Pass the ID, not `snapshot_name`: the backstore turns this
                // into a directory, and caller-supplied names may carry path
                // syntax (`:` on Windows, `..`, separators).
                backstore.snapshot_clonefile_materialize(snapshot_id, &upper_files)?;
            }
        }

        // The snapshot's object table is the branch's, by reference (O(1)).
        // From now on every change in the branch replaces versions in the
        // branch's table only, so the snapshot never changes.
        let pending = {
            let mut nodes = self.nodes.lock().unwrap();
            let pending = if store.is_some() {
                nodes.drain_changes(Some(branch_id))
            } else {
                Vec::new()
            };
            if !nodes.fork(branch_id, snapshot_id) {
                return Err(FsError::NotFound);
            }
            pending
        };

        let snapshot = Snapshot {
            id: snapshot_id,
            root_id: branch_root_id,
            name: name_owned.clone(),
            created_at_unix_ms: Self::current_timestamp_ms(),
            whiteouts,
            opaque_dirs,
            sealed_from_lower,
            implicit,
            // The default branch is the lower layer, not a branch of the tree.
            source_branch: (branch_id != BranchId::DEFAULT).then_some(branch_id),
            created_within: self.creation_scopes(created_within),
        };
        if let Some(store) = store.as_mut() {
            self.storage.sync_written()?;
            store.snapshot_branch(branch_id, &pending, &snapshot)?;
        }
        self.snapshots.lock().unwrap().insert(snapshot_id, snapshot);
        drop(store);
        info!(%branch_id, %snapshot_id, ?name, "snapshot created");

        #[cfg(feature = "events")]
        self.emit_event(EventKind::SnapshotCreated {
            id: snapshot_id,
            name: name_owned.clone(),
        });

        Ok(snapshot_id)
    }

    /// Every listed (non-implicit) snapshot with its genesis facts: the
    /// branch it was taken of, and whether that branch is gone, which makes
    /// it an orphan kept for the branches made from it.
    pub fn snapshot_records(&self) -> Vec<crate::types::SnapshotRecord> {
        let snapshots = self.snapshots.lock().unwrap();
        let branches = self.branches.lock().unwrap();
        snapshots
            .values()
            .filter(|s| !s.implicit)
            .map(|s| crate::types::SnapshotRecord {
                id: s.id,
                name: s.name.clone(),
                source_branch: s.source_branch,
                orphaned: s.source_branch.is_some_and(|b| !branches.contains_key(&b)),
            })
            .collect()
    }

    pub fn snapshot_list(&self) -> Vec<(SnapshotId, Option<String>)> {
        let snapshots = self.snapshots.lock().unwrap();
        snapshots
            .values()
            .filter(|s| !s.implicit)
            .map(|s| (s.id, s.name.clone()))
            .collect()
    }

    /// Return verifiable metadata for a snapshot.
    ///
    /// The content identifier is derived from the immutable AgentHarborFS node tree
    /// rooted at the snapshot and follows the `ah1s:` format defined in
    /// specs/AgentHarborFS/Cross-Machine-Branch-Sharing.md.
    pub fn snapshot_metadata(
        &self,
        snapshot_id: SnapshotId,
    ) -> FsResult<AgentHarborFsSnapshotMetadata> {
        let snapshot = {
            let snapshots = self.snapshots.lock().unwrap();
            snapshots.get(&snapshot_id).cloned().ok_or(FsError::NotFound)?
        };

        let (root_digest, size_bytes) = {
            let nodes = self.nodes.lock().unwrap();
            let table = nodes.table(snapshot_id).ok_or(FsError::NotFound)?;
            self.hash_snapshot_node(table, snapshot.root_id)?
        };
        let root_hash = Self::encode_snapshot_digest(root_digest);
        let content_identifier =
            AgentHarborFsSnapshotIdentifier::blake3(root_hash.clone(), size_bytes)
                .map_err(|_| FsError::InvalidArgument)?;

        Ok(AgentHarborFsSnapshotMetadata {
            id: snapshot.id,
            name: snapshot.name,
            created_at_unix_ms: snapshot.created_at_unix_ms,
            root_hash,
            content_identifier,
            size_bytes,
        })
    }

    /// Return verifiable metadata for every local snapshot.
    pub fn snapshot_metadata_list(&self) -> FsResult<Vec<AgentHarborFsSnapshotMetadata>> {
        let snapshot_ids = {
            let snapshots = self.snapshots.lock().unwrap();
            snapshots.keys().copied().collect::<Vec<_>>()
        };

        let mut metadata = snapshot_ids
            .into_iter()
            .map(|id| self.snapshot_metadata(id))
            .collect::<FsResult<Vec<_>>>()?;
        metadata.sort_by_key(|snapshot| snapshot.created_at_unix_ms);
        Ok(metadata)
    }

    /// Per-snapshot disk-cost figures (Milestone 3 —
    /// AgentHarborFS-FUSE per-snapshot byte counter, 2026-06-01).
    ///
    /// Walks the snapshot's node tree post-order (reusing
    /// `collect_subtree_post_order`) and sums two counters:
    ///
    /// * `referenced_bytes` — `StreamState::size` for every File
    ///   node reachable from `Snapshot::root_id` (with NO refcount
    ///   filtering).  This is the total content visible through
    ///   the snapshot.
    /// * `used_bytes` — the SAME `StreamState::size` ONLY when the
    ///   underlying `ContentId` appears EXACTLY ONCE across the
    ///   union of all branch roots' subtrees and all snapshot
    ///   roots' subtrees.  That's "this snapshot is the sole
    ///   referrer", which is exactly what `btrfs qgroup show -e`'s
    ///   `excl` column means and what would actually be reclaimed
    ///   if this snapshot were destroyed.
    ///
    /// Backs the daemon's `Request::SnapshotInfo` RPC, which
    /// `ah-fs-snapshots::AgentHarborFsProvider::snapshot_usage` calls
    /// for FUSE-mode sessions.  Interpose-mode sessions never
    /// invoke this — their snapshots are metadata-only.
    ///
    /// Returns `Err(FsError::NotFound)` if the snapshot id is
    /// unknown.  An empty snapshot reports `0/0`.
    pub fn snapshot_info(&self, snapshot_id: SnapshotId) -> FsResult<SnapshotInfoData> {
        // Step 1: get the snapshot's root id.
        let root_id = {
            let snapshots = self.snapshots.lock().unwrap();
            snapshots.get(&snapshot_id).ok_or(FsError::NotFound)?.root_id
        };

        // Step 2: collect every other-snapshot and every branch root,
        // so we can compute a store-wide ContentId refcount.  This
        // mirrors the share-set computation in
        // `drop_branch_with_hook`.
        let other_snapshot_roots: Vec<(crate::node_tables::Scope, NodeId)> = {
            let snapshots = self.snapshots.lock().unwrap();
            snapshots
                .iter()
                .filter_map(|(id, s)| {
                    if *id == snapshot_id {
                        None
                    } else {
                        Some(((*id).into(), s.root_id))
                    }
                })
                .collect()
        };
        let branch_roots: Vec<(crate::node_tables::Scope, NodeId)> = {
            let branches = self.branches.lock().unwrap();
            branches.iter().map(|(id, b)| ((*id).into(), b.root_id)).collect()
        };

        // Step 3: a single `nodes` lock for the whole walk.  We
        // build:
        //   * `store_refcounts`: ContentId -> total references
        //     across the union of all branch and snapshot subtrees
        //     (including this snapshot).
        //   * `(used_bytes, referenced_bytes)` for the target
        //     snapshot, by walking its subtree once and consulting
        //     `store_refcounts` for the "exactly one reference"
        //     check.
        //
        // We deliberately count references through the snapshot
        // tree alongside every other reachability root: snapshots
        // and branches share node ids until a CoW write, so the
        // ContentId at a given node is the same regardless of
        // which root reaches it.
        let nodes = self.nodes.lock().unwrap();

        // Build store-wide refcount table by walking every root
        // (this snapshot + every other snapshot + every branch).
        // A ContentId reachable from two distinct subtrees is
        // counted twice; a ContentId reachable from a single
        // subtree (== this snapshot only) is counted once.
        let mut store_refcounts: HashMap<ContentId, u32> = HashMap::new();
        let mut all_roots = vec![(snapshot_id.into(), root_id)];
        all_roots.extend(other_snapshot_roots);
        all_roots.extend(branch_roots);
        for (scope, root) in all_roots {
            let Some(table) = nodes.table(scope) else {
                continue;
            };
            let mut collected: Vec<NodeId> = Vec::new();
            Self::collect_subtree_post_order(table, root, &mut collected);
            for nid in collected {
                if let Some(node) = nodes.get(scope, &nid) {
                    if let NodeKind::File { streams } = &node.kind {
                        for stream in streams.values() {
                            *store_refcounts.entry(stream.content_id).or_insert(0) += 1;
                        }
                    }
                }
            }
        }

        // Walk the target snapshot's subtree, summing
        // referenced_bytes always and used_bytes only when the
        // backing ContentId has refcount == 1.
        let mut snapshot_nodes: Vec<NodeId> = Vec::new();
        let snapshot_table = nodes.table(snapshot_id).ok_or(FsError::NotFound)?;
        Self::collect_subtree_post_order(snapshot_table, root_id, &mut snapshot_nodes);

        let mut used_bytes: u64 = 0;
        let mut referenced_bytes: u64 = 0;
        for nid in snapshot_nodes {
            if let Some(node) = nodes.get(snapshot_id, &nid) {
                if let NodeKind::File { streams } = &node.kind {
                    for stream in streams.values() {
                        referenced_bytes = referenced_bytes.saturating_add(stream.size);
                        let count = store_refcounts.get(&stream.content_id).copied().unwrap_or(0);
                        if count == 1 {
                            used_bytes = used_bytes.saturating_add(stream.size);
                        }
                    }
                }
            }
        }

        Ok(SnapshotInfoData {
            used_bytes,
            referenced_bytes,
        })
    }

    fn encode_snapshot_digest(digest: blake3::Hash) -> String {
        data_encoding::BASE32_NOPAD.encode(digest.as_bytes()).to_ascii_lowercase()
    }

    fn hash_snapshot_node(
        &self,
        nodes: &crate::node_tables::NodeMap,
        node_id: NodeId,
    ) -> FsResult<(blake3::Hash, u64)> {
        let node = nodes.get(&node_id).ok_or(FsError::NotFound)?;
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"agentharborfs-snapshot-node-v2");

        match &node.kind {
            NodeKind::File { streams } => {
                Self::hash_node_metadata(&mut hasher, node, b"file");
                let mut size_bytes = 0u64;
                let mut ordered_streams = streams.iter().collect::<Vec<_>>();
                ordered_streams.sort_by(|(left, _), (right, _)| left.cmp(right));
                Self::hash_len(&mut hasher, ordered_streams.len() as u64);

                for (name, stream) in ordered_streams {
                    Self::hash_string(&mut hasher, name);
                    Self::hash_len(&mut hasher, stream.size);
                    let content_digest = self.hash_stream_content(stream)?;
                    hasher.update(content_digest.as_bytes());
                    size_bytes = size_bytes.saturating_add(stream.size);
                }

                Ok((hasher.finalize(), size_bytes))
            }
            NodeKind::Directory { children } => {
                Self::hash_node_metadata(&mut hasher, node, b"dir");
                let mut ordered_children = children.iter().collect::<Vec<_>>();
                ordered_children.sort_by(|(left, _), (right, _)| left.cmp(right));
                Self::hash_len(&mut hasher, ordered_children.len() as u64);

                let mut size_bytes = 0u64;
                for (name, child_id) in ordered_children {
                    Self::hash_string(&mut hasher, name);
                    let (child_digest, child_size) = self.hash_snapshot_node(nodes, *child_id)?;
                    hasher.update(child_digest.as_bytes());
                    size_bytes = size_bytes.saturating_add(child_size);
                }

                Ok((hasher.finalize(), size_bytes))
            }
            NodeKind::Symlink { target, .. } => {
                Self::hash_node_metadata(&mut hasher, node, b"symlink");
                Self::hash_string(&mut hasher, target);
                Ok((hasher.finalize(), target.len() as u64))
            }
        }
    }

    fn hash_stream_content(&self, stream: &StreamState) -> FsResult<blake3::Hash> {
        let mut hasher = blake3::Hasher::new();
        let mut offset = 0u64;
        let mut buffer = [0u8; 8192];

        while offset < stream.size {
            let remaining = (stream.size - offset) as usize;
            let read_len = remaining.min(buffer.len());
            let bytes_read =
                self.storage.read(stream.content_id, offset, &mut buffer[..read_len])?;
            if bytes_read == 0 {
                return Err(FsError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "snapshot stream ended before recorded size",
                )));
            }
            hasher.update(&buffer[..bytes_read]);
            offset += bytes_read as u64;
        }

        Ok(hasher.finalize())
    }

    fn hash_node_metadata(hasher: &mut blake3::Hasher, node: &Node, kind: &[u8]) {
        hasher.update(kind);
        Self::hash_special_kind(hasher, &node.special_kind);
        hasher.update(&node.mode.to_le_bytes());
        hasher.update(&node.uid.to_le_bytes());
        hasher.update(&node.gid.to_le_bytes());
        hasher.update(&node.times.mtime.to_le_bytes());
        hasher.update(&node.times.mtime_nsec.to_le_bytes());
        hasher.update(Self::hash_xattr_root(node).as_bytes());
    }

    fn hash_special_kind(hasher: &mut blake3::Hasher, special_kind: &Option<SpecialNodeKind>) {
        match special_kind {
            Some(SpecialNodeKind::Fifo) => {
                hasher.update(b"special:fifo");
            }
            Some(SpecialNodeKind::Socket) => {
                hasher.update(b"special:socket");
            }
            Some(SpecialNodeKind::CharDevice { dev }) => {
                hasher.update(b"special:char");
                hasher.update(&dev.to_le_bytes());
            }
            Some(SpecialNodeKind::BlockDevice { dev }) => {
                hasher.update(b"special:block");
                hasher.update(&dev.to_le_bytes());
            }
            None => {
                hasher.update(b"special:none");
            }
        };
    }

    fn hash_xattr_root(node: &Node) -> blake3::Hash {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"agentharborfs-snapshot-xattr-root-v1");
        let mut xattrs = node.xattrs.iter().collect::<Vec<_>>();
        xattrs.sort_by(|(left, _), (right, _)| left.cmp(right));
        Self::hash_len(&mut hasher, xattrs.len() as u64);
        for (name, value) in xattrs {
            Self::hash_string(&mut hasher, name);
            Self::hash_bytes(&mut hasher, value);
        }
        hasher.finalize()
    }

    fn hash_string(hasher: &mut blake3::Hasher, value: &str) {
        Self::hash_bytes(hasher, value.as_bytes());
    }

    fn hash_bytes(hasher: &mut blake3::Hasher, value: &[u8]) {
        Self::hash_len(hasher, value.len() as u64);
        hasher.update(value);
    }

    fn hash_len(hasher: &mut blake3::Hasher, value: u64) {
        hasher.update(&value.to_le_bytes());
    }

    /// Export a snapshot (or a subtree of it) to a target directory.
    ///
    /// # Arguments
    /// * `snapshot_id` - The snapshot to export
    /// * `target` - The target directory to export to
    /// * `export_path` - Optional subtree path to export. If Some, only exports the
    ///   contents under that path. The export root will be the specified path itself.
    ///   If None, exports the entire snapshot.
    pub fn export_snapshot(
        &self,
        snapshot_id: SnapshotId,
        target: &Path,
        export_path: Option<&Path>,
    ) -> FsResult<()> {
        fs::create_dir_all(target)?;
        let snapshot = {
            let snapshots = self.snapshots.lock().unwrap();
            snapshots.get(&snapshot_id).cloned().ok_or(FsError::NotFound)?
        };

        // Determine the starting node and absolute path for export
        let (start_node_id, start_absolute_path) = if let Some(scoped_path) = export_path {
            // Resolve the scoped path within the snapshot to find the starting node
            let node_id =
                self.resolve_path_in_snapshot(snapshot_id, snapshot.root_id, scoped_path)?;
            (node_id, scoped_path.to_path_buf())
        } else {
            (snapshot.root_id, PathBuf::from("/"))
        };

        self.export_node_overlay(snapshot_id, start_node_id, &start_absolute_path, target)
    }

    /// Export only the materialized snapshot node tree to a target directory.
    ///
    /// Unlike [`Self::export_snapshot`], this does not fall back to the live
    /// lower filesystem for paths absent from the snapshot tree. Task-management
    /// snapshot diffs use this point-in-time export to avoid showing files that
    /// were created after the earlier snapshot.
    pub fn export_snapshot_materialized(
        &self,
        snapshot_id: SnapshotId,
        target: &Path,
        export_path: Option<&Path>,
    ) -> FsResult<()> {
        fs::create_dir_all(target)?;
        let snapshot = {
            let snapshots = self.snapshots.lock().unwrap();
            snapshots.get(&snapshot_id).cloned().ok_or(FsError::NotFound)?
        };

        let start_node_id = if let Some(scoped_path) = export_path {
            self.resolve_path_in_snapshot(snapshot_id, snapshot.root_id, scoped_path)?
        } else {
            snapshot.root_id
        };

        self.export_node_materialized(snapshot_id, start_node_id, target)
    }

    /// Resolve a path within a snapshot's node tree.
    ///
    /// This is a simplified path resolution that walks from a root node through
    /// the VFS node tree without branch/PID handling (since snapshots are frozen).
    fn resolve_path_in_snapshot(
        &self,
        nscope: impl Into<crate::node_tables::Scope> + Copy,
        root_id: NodeId,
        path: &Path,
    ) -> FsResult<NodeId> {
        let components: Vec<&str> = path
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(s) => s.to_str(),
                _ => None,
            })
            .collect();

        if components.is_empty() {
            return Ok(root_id);
        }

        let nodes = self.nodes.lock().unwrap();
        let mut current_node_id = root_id;

        for component in components {
            let node = nodes.get(nscope, &current_node_id).ok_or(FsError::NotFound)?;

            match &node.kind {
                NodeKind::Directory { children } => {
                    if let Some(child_id) =
                        crate::casefold::get(children, component, self.case_sensitivity())
                    {
                        current_node_id = *child_id;
                    } else {
                        // Component not found in overlay - check lower_fs
                        // For now, return NotFound; scoped export expects the path to exist
                        // in the snapshot's overlay (modifications)
                        return Err(FsError::NotFound);
                    }
                }
                NodeKind::Symlink { target, .. } => {
                    // Follow symlinks during resolution (simplified - assumes absolute target)
                    // For complex symlink resolution, we'd need recursive handling
                    tracing::debug!(
                        "resolve_path_in_snapshot: encountered symlink to {} at component {}",
                        target,
                        component
                    );
                    return Err(FsError::NotFound);
                }
                NodeKind::File { .. } => {
                    // Can't traverse into a file
                    return Err(FsError::NotADirectory);
                }
            }
        }

        Ok(current_node_id)
    }

    fn export_node_overlay(
        &self,
        nscope: impl Into<crate::node_tables::Scope> + Copy,
        node_id: NodeId,
        absolute_path: &Path,
        destination: &Path,
    ) -> FsResult<()> {
        let node = {
            let nodes = self.nodes.lock().unwrap();
            nodes.get(nscope, &node_id).cloned().ok_or(FsError::NotFound)?
        };

        match node.kind {
            NodeKind::Directory { children } => {
                fs::create_dir_all(destination)?;

                let lower_base_path = self.overlay_visible_subdir.as_ref().map(|subdir| {
                    if absolute_path == Path::new("/") {
                        PathBuf::from("/").join(subdir)
                    } else {
                        Path::new("/")
                            .join(subdir)
                            .join(absolute_path.strip_prefix("/").unwrap_or(absolute_path))
                    }
                });

                let mut entry_map: HashMap<String, Option<NodeId>> =
                    HashMap::with_capacity(children.len());
                for (name, child_id) in children.iter() {
                    entry_map.insert(name.clone(), Some(*child_id));
                }

                if let Some(lower_fs) = self.lower_fs.as_ref() {
                    let lower_view_path = lower_base_path.as_deref().unwrap_or(absolute_path);
                    match lower_fs.readdir(lower_view_path) {
                        Ok(lower_entries) => {
                            for entry in lower_entries {
                                entry_map.entry(entry.name.clone()).or_insert(None);
                            }
                        }
                        Err(FsError::NotFound) => {}
                        Err(err) => return Err(err),
                    }
                }

                let mut entries: Vec<(String, Option<NodeId>)> = entry_map.into_iter().collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));

                for (name, maybe_child_id) in entries {
                    let child_destination = destination.join(&name);
                    let child_absolute_path = if absolute_path == Path::new("/") {
                        PathBuf::from("/").join(&name)
                    } else {
                        absolute_path.join(&name)
                    };

                    if let Some(child_id) = maybe_child_id {
                        self.export_node_overlay(
                            nscope,
                            child_id,
                            &child_absolute_path,
                            &child_destination,
                        )?;
                    } else if let Some(lower_fs) = self.lower_fs.as_ref() {
                        self.export_lower_entry(
                            lower_fs.as_ref(),
                            &child_absolute_path,
                            &child_destination,
                        )?;
                    }
                }

                Ok(())
            }
            NodeKind::File { streams } => {
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut file = File::create(destination)?;
                if let Some(stream) = streams.get("") {
                    let mut offset = 0u64;
                    let mut buffer = vec![0u8; 8192];
                    while offset < stream.size {
                        let remaining = (stream.size - offset) as usize;
                        let read_len = remaining.min(buffer.len());
                        let bytes_read = self.storage.read(
                            stream.content_id,
                            offset,
                            &mut buffer[..read_len],
                        )?;
                        if bytes_read == 0 {
                            break;
                        }
                        file.write_all(&buffer[..bytes_read])?;
                        offset += bytes_read as u64;
                    }
                }
                Ok(())
            }
            NodeKind::Symlink { target, .. } => {
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)?;
                }
                #[cfg(unix)]
                {
                    std::os::unix::fs::symlink(&target, destination)?;
                    Ok(())
                }
                #[cfg(not(unix))]
                {
                    let _ = target;
                    Err(FsError::Unsupported)
                }
            }
        }
    }

    fn export_node_materialized(
        &self,
        nscope: impl Into<crate::node_tables::Scope> + Copy,
        node_id: NodeId,
        destination: &Path,
    ) -> FsResult<()> {
        let node = {
            let nodes = self.nodes.lock().unwrap();
            nodes.get(nscope, &node_id).cloned().ok_or(FsError::NotFound)?
        };

        match node.kind {
            NodeKind::Directory { children } => {
                fs::create_dir_all(destination)?;
                let mut entries = children.into_iter().collect::<Vec<_>>();
                entries.sort_by(|(left, _), (right, _)| left.cmp(right));

                for (name, child_id) in entries {
                    self.export_node_materialized(nscope, child_id, &destination.join(name))?;
                }

                Ok(())
            }
            NodeKind::File { streams } => {
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut file = File::create(destination)?;
                if let Some(stream) = streams.get("") {
                    let mut offset = 0u64;
                    let mut buffer = vec![0u8; 8192];
                    while offset < stream.size {
                        let remaining = (stream.size - offset) as usize;
                        let read_len = remaining.min(buffer.len());
                        let bytes_read = self.storage.read(
                            stream.content_id,
                            offset,
                            &mut buffer[..read_len],
                        )?;
                        if bytes_read == 0 {
                            return Err(FsError::Io(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "snapshot stream ended before recorded size",
                            )));
                        }
                        file.write_all(&buffer[..bytes_read])?;
                        offset += bytes_read as u64;
                    }
                }
                Ok(())
            }
            NodeKind::Symlink { target, .. } => {
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)?;
                }
                #[cfg(unix)]
                {
                    std::os::unix::fs::symlink(&target, destination)?;
                    Ok(())
                }
                #[cfg(not(unix))]
                {
                    let _ = target;
                    Err(FsError::Unsupported)
                }
            }
        }
    }

    #[allow(clippy::only_used_in_recursion)]
    fn export_lower_entry(
        &self,
        lower_fs: &dyn LowerFs,
        absolute_path: &Path,
        destination: &Path,
    ) -> FsResult<()> {
        let view_path = self.overlay_visible_subdir.as_ref().map(|base| {
            if absolute_path == Path::new("/") {
                PathBuf::from("/").join(base)
            } else {
                Path::new("/")
                    .join(base)
                    .join(absolute_path.strip_prefix("/").unwrap_or(absolute_path))
            }
        });

        let attrs = match lower_fs.stat(view_path.as_deref().unwrap_or(absolute_path)) {
            Ok(attrs) => attrs,
            Err(FsError::NotFound) => return Ok(()),
            Err(err) => return Err(err),
        };

        if attrs.is_dir {
            fs::create_dir_all(destination)?;
            match lower_fs.readdir(view_path.as_deref().unwrap_or(absolute_path)) {
                Ok(entries) => {
                    for entry in entries {
                        let child_path =
                            view_path.as_deref().unwrap_or(absolute_path).join(&entry.name);
                        let child_destination = destination.join(&entry.name);
                        self.export_lower_entry(lower_fs, &child_path, &child_destination)?;
                    }
                }
                Err(FsError::NotFound) => {}
                Err(err) => return Err(err),
            }
            return Ok(());
        }

        if attrs.is_symlink {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            #[cfg(unix)]
            {
                let target = lower_fs.readlink(view_path.as_deref().unwrap_or(absolute_path))?;
                std::os::unix::fs::symlink(target, destination)?;
                return Ok(());
            }
            #[cfg(not(unix))]
            {
                return Err(FsError::Unsupported);
            }
        }

        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut reader = lower_fs.open_ro(view_path.as_deref().unwrap_or(absolute_path))?;
        let mut writer = File::create(destination)?;
        std::io::copy(&mut reader, &mut writer)?;
        Ok(())
    }

    pub fn snapshot_delete(&self, snapshot_id: SnapshotId) -> FsResult<()> {
        self.snapshot_delete_reclaiming(snapshot_id).map(|_| ())
    }

    /// [`Self::snapshot_delete`], returning the bytes of content reclaimed.
    pub fn snapshot_delete_reclaiming(&self, snapshot_id: SnapshotId) -> FsResult<u64> {
        let mut store = self.persistence.as_ref().map(|p| p.lock_store_committed()).transpose()?;
        let mut snapshots = self.snapshots.lock().unwrap();
        let branches = self.branches.lock().unwrap();

        // Check if any branches depend on this snapshot
        let has_dependents = branches.values().any(|b| b.parent_snapshot == Some(snapshot_id));

        if has_dependents {
            return Err(FsError::Busy); // Cannot delete snapshot with dependent branches
        }

        if !snapshots.contains_key(&snapshot_id) {
            return Ok(0);
        }
        let unreferenced = match store.as_mut() {
            Some(store) => store.delete_snapshot(snapshot_id)?,
            None => Vec::new(),
        };
        snapshots.remove(&snapshot_id);
        drop(branches);
        drop(snapshots);
        self.nodes.lock().unwrap().drop_table(snapshot_id);
        drop(store);
        Ok(self.persistence.as_ref().map_or(0, |p| p.reclaim(&unreferenced)))
    }

    // Branch operations
    pub fn branch_create_from_snapshot(
        &self,
        snapshot_id: SnapshotId,
        name: Option<&str>,
    ) -> FsResult<BranchId> {
        self.branch_create_from_snapshot_with_prefix(snapshot_id, name, None)
    }

    /// Like [`branch_create_from_snapshot`] but additionally records the
    /// branch's workspace-prefix.  See [`Branch::workspace_prefix`] for
    /// the semantics; in short: when the WinFsp host serves a path under
    /// `branches/<id>/`, it consults this prefix to position the
    /// workspace files at their drive-shaped path so the sandboxed
    /// child's per-process device map can redirect the workspace's
    /// drive letter to the branch root.
    pub fn branch_create_from_snapshot_with_prefix(
        &self,
        snapshot_id: SnapshotId,
        name: Option<&str>,
        workspace_prefix: Option<String>,
    ) -> FsResult<BranchId> {
        self.branch_create_from_snapshot_with_policy(snapshot_id, name, workspace_prefix, None)
    }

    /// Like [`branch_create_from_snapshot_with_prefix`] but also records
    /// the branch's per-branch [`crate::config::PathPolicyConfig`].
    /// When the policy is `Some`, every VFS access in this branch
    /// consults the per-branch policy first (falling back to the host's
    /// policy when the branch doesn't override).
    pub fn branch_create_from_snapshot_with_policy(
        &self,
        snapshot_id: SnapshotId,
        name: Option<&str>,
        workspace_prefix: Option<String>,
        path_policy: Option<crate::config::PathPolicyConfig>,
    ) -> FsResult<BranchId> {
        self.branch_create_from_snapshot_within(
            snapshot_id,
            name,
            workspace_prefix,
            path_policy,
            None,
        )
    }

    /// [`Self::branch_create_from_snapshot_with_policy`] on behalf of a
    /// control channel bound to `created_within` (`None`: an unbound one),
    /// which the branch records as [`Self::branch_created_within`], in the
    /// same store write as the branch itself.
    pub fn branch_create_from_snapshot_within(
        &self,
        snapshot_id: SnapshotId,
        name: Option<&str>,
        workspace_prefix: Option<String>,
        path_policy: Option<crate::config::PathPolicyConfig>,
        created_within: Option<BranchId>,
    ) -> FsResult<BranchId> {
        let creation_scopes = self.creation_scopes(created_within);
        // Held until the branch is registered, so no commit writes the new
        // branch's objects before the store knows the branch.
        let mut store = self.persistence.as_ref().map(|p| p.lock_store());
        let snapshots = self.snapshots.lock().unwrap();
        let snapshot = snapshots.get(&snapshot_id).ok_or_else(|| {
            warn!(
                %snapshot_id,
                "branch_create_from_snapshot: snapshot NOT FOUND"
            );
            FsError::NotFound
        })?;
        let snapshot_root_id = snapshot.root_id;
        let parent_branch = snapshot.source_branch;
        let inherited_whiteouts = snapshot.whiteouts.clone();
        let inherited_opaque_dirs = snapshot.opaque_dirs.clone();
        let snapshot_sealed = snapshot.sealed_from_lower;
        drop(snapshots);
        info!(%snapshot_id, ?name, "branch_create_from_snapshot");

        // The branch's object table is the snapshot's, by reference (O(1)).
        let branch_id = BranchId::new();
        if !self.nodes.lock().unwrap().fork(snapshot_id, branch_id) {
            return Err(FsError::NotFound);
        }
        let branch_root_id = snapshot_root_id;

        let configured_mode = self.config.overlay.materialization;

        // The Eager-self-nesting case (covered in `apply_materialization`'s
        // long comment): when the backstore lives INSIDE lower_root — the
        // default `FsConfig::for_workspace` configuration — naive Eager
        // materialization would copy `.ah/backstore` into itself, infinitely
        // nesting on every subsequent branch creation.  The guard there
        // skips materialization but the SEALING flag was still set based on
        // the configured mode, leaving the branch with: (empty upper layer)
        // + (sealed-from-lower = true) = a completely invisible workspace
        // tree.  That's the regression that surfaced as "WinFSP sandbox cwd
        // looks empty; bench-nim bails with `koch.nim missing`".  Degrade
        // the EFFECTIVE mode to Lazy when self-nesting is detected so the
        // sealing decision below honours the degradation.  On-write copy-up
        // via the lazy path still gives correct CoW isolation.
        let backstore_inside_lower = if let (Some(backstore), Some(lower_root)) =
            (&self.backstore, self.config.overlay.lower_root.as_ref())
        {
            backstore.root_path().starts_with(lower_root)
        } else {
            false
        };
        let effective_mode = if matches!(configured_mode, crate::config::MaterializationMode::Eager)
            && backstore_inside_lower
        {
            tracing::debug!(
                "branch_create_from_snapshot: backstore inside lower_root, \
                 degrading Eager → Lazy effective mode for sealing decision"
            );
            crate::config::MaterializationMode::Lazy
        } else {
            configured_mode
        };

        // Apply materialization using the configured mode — the function's
        // own self-nesting guard still applies and is the source of truth
        // for what actually got copied.  We pass the configured mode (not
        // the effective one) so that, if the guard ever changes, this call
        // site doesn't silently mask the new semantics.
        let start_time = std::time::Instant::now();
        let (materialized_count, used_reflink) = if snapshot_sealed {
            // The snapshot already holds everything it shows; there is no
            // lower layer to materialize.
            (0, false)
        } else {
            self.apply_materialization(branch_id, branch_root_id, configured_mode)?
        };
        let elapsed = start_time.elapsed();

        if materialized_count > 0 {
            debug!(
                "Branch materialization complete: mode={:?}, files={}, reflink={}, elapsed={:?}",
                configured_mode, materialized_count, used_reflink, elapsed
            );
        }

        // Eager mode seals the branch from lower-layer visibility,
        // providing ZFS-like point-in-time isolation semantics — but only
        // when Eager actually materialized the lower into the upper.  When
        // the self-nesting guard degraded us to Lazy semantics, sealing
        // would strand the lower layer behind an empty upper and the
        // branch would appear empty (the `opendir_in_branch` overlay
        // union depends on `should_fallback_to_lower_for_branch` returning
        // true, which it does iff sealed_from_lower=false).
        let sealed_from_lower =
            snapshot_sealed || matches!(effective_mode, crate::config::MaterializationMode::Eager);
        let branch = Branch {
            id: branch_id,
            root_id: branch_root_id,
            parent_snapshot: Some(snapshot_id),
            parent_branch,
            created_within: creation_scopes,
            name: name.map(|s| s.to_string()),
            // Record the EFFECTIVE mode (after self-nesting degradation), not
            // the configured one — the rest of the branch's lifecycle should
            // see the mode that actually applies to its layer semantics.
            materialization_mode: effective_mode,
            sealed_from_lower,
            whiteouts: inherited_whiteouts,
            opaque_dirs: inherited_opaque_dirs,
            workspace_prefix,
            path_policy,
        };

        if let Some(store) = store.as_mut() {
            store.create_branch(
                &branch,
                Some(snapshot_id.into()),
                self.next_node_id.load(std::sync::atomic::Ordering::Relaxed),
            )?;
        }
        self.branches.lock().unwrap().insert(branch_id, branch);
        drop(store);

        // Emit event
        #[cfg(feature = "events")]
        self.emit_event(EventKind::BranchCreated {
            id: branch_id,
            name: name.map(|s| s.to_string()),
        });

        Ok(branch_id)
    }

    /// The genesis parent recorded for `branch_id` ([`BranchInfo::parent_branch`]).
    pub fn branch_parent(&self, branch_id: BranchId) -> Option<BranchId> {
        self.branches.lock().ok()?.get(&branch_id)?.parent_branch
    }

    /// Return the workspace prefix recorded for the given branch, if any.
    /// See [`Branch::workspace_prefix`].
    pub fn branch_workspace_prefix(&self, branch_id: BranchId) -> Option<String> {
        self.branches.lock().ok()?.get(&branch_id)?.workspace_prefix.clone()
    }

    /// Return the per-branch `PathPolicyConfig` recorded for `branch_id`,
    /// if any.  See [`Branch::path_policy`].
    pub fn branch_path_policy(
        &self,
        branch_id: BranchId,
    ) -> Option<crate::config::PathPolicyConfig> {
        self.branches.lock().ok()?.get(&branch_id)?.path_policy.clone()
    }

    /// Public accessor for the immutable host-level [`FsConfig`] used at
    /// construction time. Adapters (WinFsp host, FUSE host) need this to
    /// short-circuit the path-class enforcement helpers when no sandbox
    /// policy is configured — a zero-config mount that a bench harness or
    /// shared test suite drives directly must fall through to the default
    /// pass-through behavior rather than gate every write on the
    /// classifier's `ReadOnlyPassthrough` default-outside category.
    pub fn config(&self) -> &crate::config::FsConfig {
        &self.config
    }

    /// Returns `true` when any branch registered on this `FsCore` has a
    /// per-branch `PathPolicyConfig` installed. Used by adapters to
    /// decide whether path-class enforcement is meaningful — a mount
    /// serving branches that all inherit the host's (empty) default
    /// policy is a zero-config mount and enforcement must no-op.
    pub fn any_branch_has_policy(&self) -> bool {
        let Ok(branches) = self.branches.lock() else {
            return false;
        };
        branches.values().any(|b| b.path_policy.is_some())
    }

    /// Public wrapper around [`FsCore::classify_path`] for downstream
    /// adapters (WinFsp host, FUSE host).  Consults the per-branch
    /// `PathPolicyConfig` and returns the spec §5.2 category of `path`
    /// so callers can gate read/write access at every entry point.
    ///
    /// This is the sole authoritative classifier — callers MUST NOT
    /// reinvent the priority order (see `classify_path` for the ordered
    /// list).  Blacklisted read-time enforcement (M3) and outside-workspace
    /// write-time enforcement (M4) both flow through this method.
    pub fn classify_path_for_branch(&self, branch_id: BranchId, path: &Path) -> PathCategory {
        self.classify_path(branch_id, path)
    }

    /// Public wrapper for callers that operate on a `PID` rather than a
    /// resolved `BranchId` — resolves the branch via
    /// [`FsCore::branch_for_process`] first, then delegates to
    /// [`FsCore::classify_path_for_branch`].
    pub fn classify_path_for_pid(&self, pid: &PID, path: &Path) -> PathCategory {
        let branch_id = self.branch_for_process(pid);
        self.classify_path(branch_id, path)
    }

    /// The branch whose view `pid` is bound to — the branch
    /// [`FsCore::classify_path_for_pid`] classifies against.  Public so an
    /// adapter that must prepare a path before classifying it (the WinFsp
    /// host resolves 8.3 short names against the policy's roots) can look up
    /// the same policy the classifier will use.
    pub fn branch_for_pid(&self, pid: &PID) -> BranchId {
        self.branch_for_process(pid)
    }

    /// Create a branch with a fresh empty upper-VFS root.
    ///
    /// Unlike `branch_create_from_snapshot` (which clones the snapshot's
    /// directory tree, including any ghost entries that prior sessions
    /// wrote into the source branch), this creates a branch whose upper
    /// has no children at all. In overlay mode every read falls through
    /// to `lower_root`; writes accumulate in this branch's own upper.
    ///
    /// This is the right primitive for "give me a fresh session view of
    /// the workspace" — interpose-mode sandboxes use it so they don't
    /// inherit accumulated upper-VFS state from prior sessions that
    /// wrote to the default branch (e.g., when their processes weren't
    /// branch-bound and writes leaked to BranchId::DEFAULT).
    pub fn branch_create_blank(&self, name: Option<&str>) -> FsResult<BranchId> {
        self.branch_create_blank_with_policy(name, None)
    }

    pub fn branch_create_blank_with_policy(
        &self,
        name: Option<&str>,
        path_policy: Option<crate::config::PathPolicyConfig>,
    ) -> FsResult<BranchId> {
        let mut store = self.persistence.as_ref().map(|p| p.lock_store());
        let root_node_id = self.allocate_node_id();
        let (now_sec, now_nsec) = Self::current_time_components();
        let root_node = Node {
            id: root_node_id,
            kind: NodeKind::Directory {
                children: HashMap::new(),
            },
            times: FileTimes {
                atime: now_sec,
                atime_nsec: now_nsec,
                mtime: now_sec,
                mtime_nsec: now_nsec,
                ctime: now_sec,
                ctime_nsec: now_nsec,
                birthtime: now_sec,
                birthtime_nsec: now_nsec,
            },
            mode: 0o755,
            uid: self.config.security.default_uid,
            gid: self.config.security.default_gid,
            special_kind: None,
            xattrs: HashMap::new(),
            acls: HashMap::new(),
            flags: 0,
            nlink: 2,
            stable_ino: None,
            host_identity: None,
            #[cfg(unix)]
            passthrough_fd: None,
        };
        let branch_id = BranchId::new();
        self.nodes.lock().unwrap().insert(branch_id, root_node_id, root_node);

        let branch = Branch {
            id: branch_id,
            root_id: root_node_id,
            parent_snapshot: None,
            parent_branch: None,
            created_within: Vec::new(),
            name: name.map(|s| s.to_string()),
            materialization_mode: self.config.overlay.materialization,
            sealed_from_lower: false,
            whiteouts: HashSet::new(),
            opaque_dirs: HashSet::new(),
            workspace_prefix: None,
            path_policy,
        };
        if let Some(store) = store.as_mut() {
            store.create_branch(
                &branch,
                None,
                self.next_node_id.load(std::sync::atomic::Ordering::Relaxed),
            )?;
        }
        self.branches.lock().unwrap().insert(branch_id, branch);
        drop(store);

        #[cfg(feature = "events")]
        self.emit_event(EventKind::BranchCreated {
            id: branch_id,
            name: name.map(|s| s.to_string()),
        });

        Ok(branch_id)
    }

    pub fn branch_create_from_current(&self, name: Option<&str>) -> FsResult<BranchId> {
        // The new branch starts from the current branch's state, through an
        // implicit (unlisted) snapshot both share: the two then diverge
        // independently, and a persistent store records both as deltas over
        // it (`AgentHarborFS-Persistence.md` § Copy-on-write model).
        let current_branch = self.branch_for_process(&PID::new(Self::current_process_id()));
        let snapshot = self.snapshot_create_inner(current_branch, None, true, None)?;
        self.branch_create_from_snapshot(snapshot, name)
    }

    /// Delete the snapshot a removed branch was created from once no branch
    /// is created from it any more, when nothing else keeps it:
    ///
    /// - an implicit snapshot (`branch_create_from_current`): the branch it
    ///   was taken of keeps its state, and a persistent store folds the
    ///   snapshot's delta back into it;
    /// - an **orphan** snapshot, one whose source branch was deleted while a
    ///   live branch depended on it: it remained only for its dependents
    ///   (`AgentHarborFS-Persistence.md`, "Reclaiming space").
    ///
    /// Returns the bytes of content reclaimed.
    fn release_implicit_snapshot(&self, parent: Option<SnapshotId>) -> u64 {
        let Some(snapshot) = parent else {
            return 0;
        };
        let releasable = {
            let snapshots = self.snapshots.lock().unwrap();
            let branches = self.branches.lock().unwrap();
            snapshots.get(&snapshot).is_some_and(|s| {
                s.implicit || s.source_branch.is_some_and(|b| !branches.contains_key(&b))
            })
        };
        if !releasable {
            return 0;
        }
        match self.snapshot_delete_reclaiming(snapshot) {
            Ok(freed) => freed,
            Err(error) => {
                if !matches!(error, FsError::Busy) {
                    warn!(%snapshot, ?error, "could not delete an implicit snapshot");
                }
                0
            }
        }
    }

    /// Return the root node ID of the given branch.
    pub fn branch_root_node_id(&self, branch_id: BranchId) -> FsResult<u64> {
        let branches = self.branches.lock().unwrap();
        let branch = branches.get(&branch_id).ok_or(FsError::NotFound)?;
        Ok(branch.root_id.0)
    }

    pub fn branch_list(&self) -> Vec<BranchInfo> {
        // A branch made from another branch's current state reports no
        // parent: the implicit snapshot it shares with that branch is an
        // implementation detail (`branch_create_from_current`).
        let implicit: HashSet<SnapshotId> = self
            .snapshots
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.implicit)
            .map(|s| s.id)
            .collect();
        let branches = self.branches.lock().unwrap();
        branches
            .values()
            .map(|b| BranchInfo {
                id: b.id,
                parent: b.parent_snapshot.filter(|s| !implicit.contains(s)),
                // Reported even when the snapshot is implicit: the parent is
                // genesis, not an implementation detail.
                parent_branch: b.parent_branch,
                name: b.name.clone(),
                materialization_mode: b.materialization_mode,
                sealed_from_lower: b.sealed_from_lower,
            })
            .collect()
    }

    /// Delete a branch and reclaim its storage.
    ///
    /// # Arguments
    /// * `branch_id` - The branch to delete
    /// * `force` - If true, delete even if processes are bound to this branch
    ///
    /// # Returns
    /// * `Ok(bytes_reclaimed)` - Bytes of content reclaimed (a persistent store; 0 for scratch cores)
    /// * `Err(FsError::Busy)` - Processes are still bound to this branch (and force=false)
    /// * `Err(FsError::NotFound)` - Branch does not exist
    ///
    /// # Note
    /// Deleting a branch that processes are bound to (with force=true) will leave those
    /// processes in an undefined state. They should be unbound first or will be
    /// automatically unbound.
    pub fn branch_delete(&self, branch_id: BranchId, force: bool) -> FsResult<u64> {
        // Check if the branch exists
        {
            let branches = self.branches.lock().unwrap();
            if !branches.contains_key(&branch_id) {
                return Err(FsError::NotFound);
            }
        }

        // Check if any processes are bound to this branch
        let bound_pids: Vec<u32> = {
            let process_branches = self.process_branches.lock().unwrap();
            process_branches
                .iter()
                .filter(|&(_, &bid)| bid == branch_id)
                .map(|(&pid, _)| pid)
                .collect()
        };

        if !bound_pids.is_empty() && !force {
            warn!(
                "Cannot delete branch {:?}: {} processes still bound",
                branch_id,
                bound_pids.len()
            );
            return Err(FsError::Busy);
        }

        // Force unbind all processes from this branch
        if !bound_pids.is_empty() {
            let mut process_branches = self.process_branches.lock().unwrap();
            for pid in &bound_pids {
                process_branches.remove(pid);
            }
            debug!(
                "Force-unbound {} processes from branch {:?}",
                bound_pids.len(),
                branch_id
            );
        }

        // Remove the branch and its object table. Versions no other table
        // holds are freed with it; in a persistent store, so is the content
        // only they named (AgentHarborFS-Persistence.md § Reclaiming space).
        let (parent, unreferenced) = self.remove_branch_and_table(branch_id)?;
        let mut bytes_reclaimed = self.persistence.as_ref().map_or(0, |p| p.reclaim(&unreferenced));
        bytes_reclaimed += self.release_implicit_snapshot(parent);

        debug!(
            "Deleted branch {:?}, reclaimed {} bytes",
            branch_id, bytes_reclaimed
        );
        Ok(bytes_reclaimed)
    }

    /// Remove a branch's record and object table, and its delta from the
    /// store, as one step under the store lock: the store first takes every
    /// pending change (so it knows every version the core holds), and no
    /// commit can write the branch's objects again after it is gone.
    /// Returns the branch's parent snapshot and the blobs nothing references
    /// any more, for the caller to remove.
    fn remove_branch_and_table(
        &self,
        branch_id: BranchId,
    ) -> FsResult<(Option<SnapshotId>, Vec<u64>)> {
        let mut store = self.persistence.as_ref().map(|p| p.lock_store_committed()).transpose()?;
        let unreferenced = match store.as_mut() {
            Some(store) => store.delete_branch(branch_id)?,
            None => Vec::new(),
        };
        let parent =
            self.branches.lock().unwrap().remove(&branch_id).and_then(|b| b.parent_snapshot);
        self.nodes.lock().unwrap().drop_table(branch_id);
        Ok((parent, unreferenced))
    }

    /// Walk every node reachable from `branch_id`'s root, invoking
    /// `visitor` for each one.  The walk is bottom-up (children
    /// before their parent) so the visitor is free to remove nodes
    /// from `self.nodes` as it goes without breaking the traversal.
    ///
    /// Returns `Err(FsError::NotFound)` if the branch doesn't exist.
    ///
    /// This is the per-node hook the daemon's Stage-A close-session
    /// handler (Milestone 1, 2026-06-01) uses to invoke any session
    /// cleanup logic.  Stage A's per-node hook is a no-op;
    /// Milestone 2 plugs cached-fd eviction in so workspace teardown
    /// no longer EBUSYs on cached `MetadataOnlyFd` handles.
    pub fn walk_branch_nodes<F>(&self, branch_id: BranchId, mut visitor: F) -> FsResult<()>
    where
        F: FnMut(u64),
    {
        let root_id = {
            let branches = self.branches.lock().unwrap();
            branches.get(&branch_id).ok_or(FsError::NotFound)?.root_id
        };

        let mut collected: Vec<NodeId> = Vec::new();
        {
            let nodes = self.nodes.lock().unwrap();
            let table = nodes.table(branch_id).ok_or(FsError::NotFound)?;
            Self::collect_subtree_post_order(table, root_id, &mut collected);
        }

        for node_id in collected {
            visitor(node_id.0);
        }
        Ok(())
    }

    /// Post-order DFS collecting `node_id` and every descendant
    /// reachable through directory `children`.  Used by
    /// `walk_branch_nodes` and `drop_branch_with_hook` to give the
    /// caller a bottom-up node list.
    fn collect_subtree_post_order(
        nodes: &crate::node_tables::NodeMap,
        node_id: NodeId,
        out: &mut Vec<NodeId>,
    ) {
        if let Some(node) = nodes.get(&node_id) {
            if let NodeKind::Directory { children } = &node.kind {
                let child_ids: Vec<NodeId> = children.values().copied().collect();
                for child_id in child_ids {
                    Self::collect_subtree_post_order(nodes, child_id, out);
                }
            }
        }
        out.push(node_id);
    }

    fn collect_subtree_paths_post_order(
        nodes: &crate::node_tables::NodeMap,
        node_id: NodeId,
        path: &Path,
        out: &mut Vec<(NodeId, PathBuf)>,
    ) {
        if let Some(node) = nodes.get(&node_id) {
            if let NodeKind::Directory { children } = &node.kind {
                let mut child_entries: Vec<(&String, &NodeId)> = children.iter().collect();
                child_entries.sort_by(|(left, _), (right, _)| left.cmp(right));
                for (name, child_id) in child_entries {
                    let child_path = if path == Path::new("/") {
                        PathBuf::from("/").join(name)
                    } else {
                        path.join(name)
                    };
                    Self::collect_subtree_paths_post_order(nodes, *child_id, &child_path, out);
                }
            }
        }
        out.push((node_id, path.to_path_buf()));
    }

    fn remove_exclusive_interpose_backstore_paths(&self, paths: Vec<PathBuf>) {
        if !self.interpose_upper() {
            return;
        }
        let Some(backstore) = &self.backstore else {
            return;
        };
        let backstore_root = backstore.root_path();
        if backstore_root.as_os_str().is_empty() {
            return;
        }

        for vfs_path in paths {
            if vfs_path == Path::new("/") {
                continue;
            }
            let rel = vfs_path.strip_prefix("/").unwrap_or(&vfs_path);
            let upper_path = backstore_root.join(rel);
            match fs::symlink_metadata(&upper_path) {
                Ok(metadata) if metadata.is_dir() => {
                    if let Err(error) = fs::remove_dir(&upper_path) {
                        if error.kind() != io::ErrorKind::NotFound {
                            debug!(
                                path = %vfs_path.display(),
                                upper_path = %upper_path.display(),
                                %error,
                                "failed to remove exclusive interpose backstore directory during branch drop"
                            );
                        }
                    }
                }
                Ok(_) => {
                    if let Err(error) = fs::remove_file(&upper_path) {
                        if error.kind() != io::ErrorKind::NotFound {
                            debug!(
                                path = %vfs_path.display(),
                                upper_path = %upper_path.display(),
                                %error,
                                "failed to remove exclusive interpose backstore file during branch drop"
                            );
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    debug!(
                        path = %vfs_path.display(),
                        upper_path = %upper_path.display(),
                        %error,
                        "failed to stat exclusive interpose backstore entry during branch drop"
                    );
                }
            }
        }
    }

    /// Take (evict) the cached `MetadataOnlyFd` for a node, if any.
    ///
    /// Used by `agentharborfs-daemon::evict_session_resources` (Milestone 2
    /// — 2026-06-01) as the per-node close-session hook: dropping the
    /// returned `Arc` releases the cached fd back to the kernel via
    /// `MetadataOnlyFd::Drop`, which is what breaks the `umount(2)`
    /// `EBUSY` deadlock when the sandbox launcher tears the workspace
    /// down.
    ///
    /// Returns `None` if the node doesn't exist or has no cached fd
    /// (default branch nodes, lower-layer-resident files, or nodes
    /// whose fd_open was a backstore fallback path that didn't cache).
    /// Both cases are normal — the caller drops what it gets and
    /// continues the close-session walk.
    #[cfg(unix)]
    pub fn take_passthrough_fd(
        &self,
        nscope: BranchId,
        node_id: u64,
    ) -> Option<std::sync::Arc<crate::types::MetadataOnlyFd>> {
        let mut nodes = self.nodes.lock().unwrap();
        nodes
            .get_mut(nscope, &NodeId(node_id))
            .and_then(|node| node.passthrough_fd.take())
    }

    /// Drop a session's branch and free the storage it owns.
    ///
    /// Walks every node reachable from the branch root, invokes the
    /// per-node `node_hook` on each (this is where future cached-fd
    /// eviction plugs in — see Milestone 2), then removes every node
    /// that isn't reachable from any OTHER branch's root or any
    /// snapshot's root, and finally removes the branch entry itself.
    ///
    /// Force-unbinds any processes that are still bound to this
    /// branch so workspace teardown can proceed even if the agent's
    /// child processes haven't exited yet.
    ///
    /// Idempotent: returns `Ok(())` if the branch doesn't exist
    /// (already dropped, or never created).
    ///
    /// This is the FsCore-level primitive backing the daemon's
    /// `Request::CloseSession` (Milestone 1 — Stage-A close-session,
    /// 2026-06-01).  The daemon's handler factors per-session
    /// cleanup through this method specifically so adding cached-fd
    /// eviction in Milestone 2 is a single closure body change
    /// rather than a refactor of the session-teardown flow.
    pub fn drop_branch_with_hook<F>(&self, branch_id: BranchId, mut node_hook: F) -> FsResult<()>
    where
        F: FnMut(u64),
    {
        // Idempotency: lookup but don't fail if the branch is already gone.
        let branch_root_id = {
            let branches = self.branches.lock().unwrap();
            match branches.get(&branch_id) {
                Some(b) => b.root_id,
                None => return Ok(()),
            }
        };

        // Collect the branch's full node tree (post-order so the hook sees
        // children before their parent).  Keep VFS paths as well: HostFs
        // interpose backstores are path-keyed, so close-session has to remove
        // branch-exclusive upper entries from disk or a later sandbox bind
        // mount can see stale files before the shim has a chance to hide them.
        let mut branch_node_paths: Vec<(NodeId, PathBuf)> = Vec::new();
        {
            let nodes = self.nodes.lock().unwrap();
            if let Some(table) = nodes.table(branch_id) {
                Self::collect_subtree_paths_post_order(
                    table,
                    branch_root_id,
                    Path::new("/"),
                    &mut branch_node_paths,
                );
            }
        }
        let branch_nodes: Vec<NodeId> =
            branch_node_paths.iter().map(|(node_id, _)| *node_id).collect();

        // Run the per-node hook on each (Stage A: no-op; M2: cached-fd
        // eviction).
        for &node_id in &branch_nodes {
            node_hook(node_id.0);
        }

        // Objects and paths that another branch or a snapshot still has.
        // Interpose backstores are path-keyed, so an upper entry is only
        // exclusive to this branch when no other table has that path.
        let other_roots: Vec<(crate::node_tables::Scope, NodeId)> = {
            let branches = self.branches.lock().unwrap();
            let snapshots = self.snapshots.lock().unwrap();
            branches
                .iter()
                .filter(|(id, _)| **id != branch_id)
                .map(|(id, b)| ((*id).into(), b.root_id))
                .chain(snapshots.iter().map(|(id, sn)| ((*id).into(), sn.root_id)))
                .collect()
        };
        let (shared_nodes, retained_paths): (HashSet<NodeId>, HashSet<PathBuf>) = {
            let nodes = self.nodes.lock().unwrap();
            let mut shared: HashSet<NodeId> = HashSet::new();
            let mut retained_paths: HashSet<PathBuf> = HashSet::new();
            for (scope, root_id) in &other_roots {
                let Some(table) = nodes.table(*scope) else {
                    continue;
                };
                let mut collected: Vec<(NodeId, PathBuf)> = Vec::new();
                Self::collect_subtree_paths_post_order(
                    table,
                    *root_id,
                    Path::new("/"),
                    &mut collected,
                );
                for (node_id, path) in collected {
                    shared.insert(node_id);
                    retained_paths.insert(path);
                }
            }
            (shared, retained_paths)
        };

        let exclusive_interpose_paths: Vec<PathBuf> = branch_node_paths
            .iter()
            .filter(|(node_id, path)| {
                path != Path::new("/")
                    && !shared_nodes.contains(node_id)
                    && !retained_paths.contains(path)
            })
            .map(|(_, path)| path.clone())
            .collect();

        // Force-unbind processes from this branch.  The bench-nim
        // workload routinely keeps a shell process alive across
        // close_session calls; without force-unbinding, the next
        // operation in the same shell would inherit a dangling
        // BranchId.
        {
            let mut process_branches = self.process_branches.lock().unwrap();
            process_branches.retain(|_, bid| *bid != branch_id);
        }

        // Drop the branch, its object table and (in a persistent store) the
        // content only it named.
        let (parent, unreferenced) = self.remove_branch_and_table(branch_id)?;
        if let Some(persistence) = &self.persistence {
            persistence.reclaim(&unreferenced);
        }

        self.remove_exclusive_interpose_backstore_paths(exclusive_interpose_paths);

        self.release_implicit_snapshot(parent);

        debug!(?branch_id, "drop_branch_with_hook complete");

        Ok(())
    }

    /// Get the branch ID a process is currently bound to, if any.
    ///
    /// Returns `None` if the process is not bound to any branch (uses default branch).
    pub fn get_process_branch_binding(&self, pid: u32) -> Option<BranchId> {
        let process_branches = self.process_branches.lock().unwrap();
        process_branches.get(&pid).copied()
    }

    /// Apply materialization strategy based on the configured mode.
    ///
    /// Returns `(files_materialized, used_reflink)`:
    /// - `files_materialized`: number of files copied from lower to upper layer
    /// - `used_reflink`: true iff the backstore filesystem supported
    ///   reflink and the `Eager` per-file path used it.
    fn apply_materialization(
        &self,
        nscope: BranchId,
        branch_root_id: NodeId,
        mode: crate::config::MaterializationMode,
    ) -> FsResult<(usize, bool)> {
        use crate::config::MaterializationMode;

        match mode {
            MaterializationMode::Lazy => {
                // Lazy mode: no upfront materialization, files remain in lower layer
                // until first write triggers copy-up. O(1) branch creation time.
                Ok((0, false))
            }
            MaterializationMode::Eager => {
                // Self-nesting guard: `FsConfig::for_workspace` (the production default)
                // places the backstore at `<workspace>/.ah/backstore` — i.e. INSIDE the
                // lower_root.  Naively walking the lower layer in eager mode then sees
                // `.ah/backstore/` as a regular directory and `materialize_directory_recursive`
                // copies it into the backstore itself.  The next `branch_create_from_snapshot`
                // re-walks and finds the now-populated `.ah/backstore/.ah/backstore/`,
                // each round burying the path 14 chars deeper.  On Windows this crosses
                // MAX_PATH (260) within a handful of branches and every subsequent
                // `prepare_writable_workspace` fails with `ERROR_FILENAME_EXCED_RANGE`
                // (errno 206) — symptom observed on the WinFsp host before this guard.
                //
                // Detection: if the backstore root path is inside the configured
                // `overlay.lower_root`, eager materialization would consume itself.
                // Fall back to lazy semantics for this branch — on-write copy-up still
                // gives correct isolation; we just skip the upfront snapshot-style copy.
                if let (Some(backstore), Some(lower_root)) =
                    (&self.backstore, self.config.overlay.lower_root.as_ref())
                {
                    if backstore.root_path().starts_with(lower_root) {
                        tracing::warn!(
                            backstore_root = %backstore.root_path().display(),
                            lower_root = %lower_root.display(),
                            "Eager materialization skipped: backstore is inside lower_root \
                             (would infinitely nest the backstore into itself). \
                             Falling back to lazy semantics for this branch."
                        );
                        return Ok((0, false));
                    }
                }
                // Eager mode: copy every lower-layer file into the upper
                // layer at branch creation, giving ZFS-like point-in-time
                // isolation.  Uses reflink/clonefile/block-clone when the
                // backstore filesystem supports it (metadata-only); falls
                // back to byte-copy otherwise.  When
                // `overlay.require_reflink` is set, a non-reflink
                // backstore fails the operation instead of degrading.
                let lower_fs = match &self.lower_fs {
                    Some(lower) => lower,
                    None => {
                        // No lower layer configured, nothing to materialize
                        return Ok((0, false));
                    }
                };

                // Compute use_reflink once and short-circuit on policy
                // violation.  `can_reflink` is cached, so the per-file
                // path doesn't re-probe.
                let use_reflink = if let Some(backstore) = &self.backstore {
                    let supported = Self::can_reflink(&backstore.root_path());
                    if !supported && self.config.overlay.require_reflink {
                        return Err(FsError::Unsupported);
                    }
                    supported
                } else {
                    false
                };

                // Populate the VFS tree with files from lower layer
                let mut count = 0;
                self.populate_vfs_from_lower(
                    nscope,
                    lower_fs.as_ref(),
                    branch_root_id,
                    Path::new("/"),
                    &mut count,
                )?;

                // Also write to backstore if configured (for persistence)
                if let Some(backstore) = &self.backstore {
                    let mut _backstore_count = 0;
                    self.materialize_directory_recursive(
                        lower_fs.as_ref(),
                        backstore.as_ref(),
                        Path::new("/"),
                        Path::new(""),
                        &mut _backstore_count,
                        use_reflink,
                    )?;
                }

                Ok((count, use_reflink))
            }
        }
    }

    /// Populate the VFS tree with files from the lower layer.
    ///
    /// Used by Eager mode to copy every lower-layer file into the VFS at
    /// branch-create time, giving ZFS-like point-in-time snapshot isolation.
    ///
    /// Iterative on purpose: this is called on WinFsp dispatcher threads
    /// (1 MB default stack) and per `branch_create_from_snapshot`.  A naive
    /// recursive walk over a real workspace (this repo's `nim-bench` tree,
    /// `cpython`, `llvm-subset`, …) crashed the host with
    /// `thread '<unknown>' has overflowed its stack`, leaving the WinFsp
    /// mount in a zombie state and cascading every concurrent test into a
    /// 240 s nextest timeout.  The explicit work stack lives on the heap;
    /// only the loop frame stays on the dispatcher stack regardless of
    /// tree depth.
    fn populate_vfs_from_lower(
        &self,
        nscope: BranchId,
        lower_fs: &dyn LowerFs,
        parent_node_id: NodeId,
        lower_path: &Path,
        count: &mut usize,
    ) -> FsResult<()> {
        let mut to_visit: Vec<(NodeId, std::path::PathBuf)> =
            vec![(parent_node_id, lower_path.to_path_buf())];

        while let Some((current_parent, current_lower)) = to_visit.pop() {
            let entries = match lower_fs.readdir(&current_lower) {
                Ok(e) => e,
                Err(FsError::NotFound) => continue, // Directory doesn't exist in lower
                Err(e) => return Err(e),
            };

            for entry in entries {
                let entry_lower_path = current_lower.join(&entry.name);

                if entry.is_dir {
                    let dir_node_id = self.create_directory_node(nscope)?;

                    if let Ok(attrs) = lower_fs.stat(&entry_lower_path) {
                        let mut nodes = self.nodes.lock().unwrap();
                        if let Some(node) = nodes.get_mut(nscope, &dir_node_id) {
                            node.mode = attrs.mode_bits;
                            node.uid = attrs.uid;
                            node.gid = attrs.gid;
                            node.times = attrs.times;
                        }
                    }

                    self.link_child_into_parent(nscope, current_parent, &entry.name, dir_node_id)?;
                    to_visit.push((dir_node_id, entry_lower_path));
                } else if entry.is_symlink {
                    if let Ok(target) = lower_fs.readlink(&entry_lower_path) {
                        let symlink_node_id = self.create_symlink_node(
                            nscope,
                            target.to_string_lossy().to_string(),
                            self.lower_link_kind(&entry_lower_path),
                        )?;

                        if let Ok(attrs) = lower_fs.stat(&entry_lower_path) {
                            let mut nodes = self.nodes.lock().unwrap();
                            if let Some(node) = nodes.get_mut(nscope, &symlink_node_id) {
                                node.uid = attrs.uid;
                                node.gid = attrs.gid;
                                node.times = attrs.times;
                            }
                        }

                        self.link_child_into_parent(
                            nscope,
                            current_parent,
                            &entry.name,
                            symlink_node_id,
                        )?;
                        *count += 1;
                    }
                } else {
                    let file_node_id =
                        self.create_file_from_lower(nscope, lower_fs, &entry_lower_path)?;
                    self.link_child_into_parent(nscope, current_parent, &entry.name, file_node_id)?;
                    *count += 1;
                }
            }
        }

        Ok(())
    }

    /// Create a VFS file node by reading content from the lower layer.
    fn create_file_from_lower(
        &self,
        nscope: BranchId,
        lower_fs: &dyn LowerFs,
        lower_path: &Path,
    ) -> FsResult<NodeId> {
        // Read the file content from lower layer
        let mut reader = lower_fs.open_ro(lower_path)?;
        let mut contents = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut contents)?;

        // Allocate storage for the content
        let content_id = self.storage.allocate(&contents)?;

        // Create the file node
        let node_id = self.allocate_node_id();
        let (now_sec, now_nsec) = Self::current_time_components();

        let mut streams = HashMap::new();
        streams.insert(
            "".to_string(),
            StreamState::new(content_id, contents.len() as u64),
        );

        // Get attributes from lower layer
        let (mode, uid, gid, times) = if let Ok(attrs) = lower_fs.stat(lower_path) {
            (attrs.mode_bits, attrs.uid, attrs.gid, attrs.times)
        } else {
            (
                0o644,
                self.config.security.default_uid,
                self.config.security.default_gid,
                FileTimes {
                    atime: now_sec,
                    atime_nsec: now_nsec,
                    mtime: now_sec,
                    mtime_nsec: now_nsec,
                    ctime: now_sec,
                    ctime_nsec: now_nsec,
                    birthtime: now_sec,
                    birthtime_nsec: now_nsec,
                },
            )
        };

        let node = Node {
            id: node_id,
            kind: NodeKind::File { streams },
            times,
            mode,
            uid,
            gid,
            special_kind: None,
            xattrs: HashMap::new(),
            acls: HashMap::new(),
            flags: 0,
            nlink: 1,
            stable_ino: None,
            host_identity: None,
            #[cfg(unix)]
            passthrough_fd: None,
        };

        self.nodes.lock().unwrap().insert(nscope, node_id, node);
        Ok(node_id)
    }

    /// Materialize a directory and all its contents to the backstore.
    ///
    /// Writes files from the lower layer to the backstore for persistence,
    /// complementing the VFS population done by `populate_vfs_from_lower`.
    ///
    /// Iterative for the same reason as `populate_vfs_from_lower` — see
    /// the comment there.  Eager-mode `branch_create_from_snapshot` runs
    /// both functions back-to-back on a single dispatcher thread, so both
    /// must stay off the stack regardless of input tree depth.
    fn materialize_directory_recursive(
        &self,
        lower_fs: &dyn LowerFs,
        backstore: &dyn Backstore,
        lower_path: &Path,
        upper_relative_path: &Path,
        count: &mut usize,
        use_reflink: bool,
    ) -> FsResult<()> {
        let mut to_visit: Vec<(std::path::PathBuf, std::path::PathBuf)> =
            vec![(lower_path.to_path_buf(), upper_relative_path.to_path_buf())];

        while let Some((current_lower, current_upper)) = to_visit.pop() {
            let entries = match lower_fs.readdir(&current_lower) {
                Ok(e) => e,
                Err(FsError::NotFound) => continue, // Directory doesn't exist in lower
                Err(e) => return Err(e),
            };

            for entry in entries {
                let entry_lower_path = current_lower.join(&entry.name);
                let entry_upper_path = current_upper.join(&entry.name);

                if entry.is_dir {
                    backstore.create_dir(&entry_upper_path)?;
                    to_visit.push((entry_lower_path, entry_upper_path));
                } else if entry.is_symlink {
                    if let Ok(target) = lower_fs.readlink(&entry_lower_path) {
                        backstore.create_symlink(&entry_upper_path, &target)?;
                        *count += 1;
                    }
                } else {
                    self.materialize_file(
                        lower_fs,
                        backstore,
                        &entry_lower_path,
                        &entry_upper_path,
                        use_reflink,
                    )?;
                    *count += 1;
                }
            }
        }

        Ok(())
    }

    /// Materialize a single file from lower to upper layer.
    fn materialize_file(
        &self,
        lower_fs: &dyn LowerFs,
        backstore: &dyn Backstore,
        lower_path: &Path,
        upper_path: &Path,
        use_reflink: bool,
    ) -> FsResult<()> {
        // Get the lower layer root to construct the absolute source path
        let lower_root = self.config.overlay.lower_root.as_ref().ok_or(FsError::InvalidArgument)?;
        let abs_lower_path = lower_root.join(lower_path.strip_prefix("/").unwrap_or(lower_path));
        let abs_upper_path = backstore.root_path().join(upper_path);

        if use_reflink {
            // Try reflink first
            match Self::try_reflink(&abs_lower_path, &abs_upper_path) {
                Ok(()) => return Ok(()),
                Err(_) => {
                    // Fall back to regular copy
                    debug!(
                        "Reflink failed for {:?} -> {:?}, falling back to copy",
                        lower_path, upper_path
                    );
                }
            }
        }

        // Regular copy: read from lower, write to backstore
        let mut reader = lower_fs.open_ro(lower_path)?;
        let mut contents = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut contents)?;
        backstore.write_file(upper_path, &contents)?;

        // Copy metadata
        if let Ok(attrs) = lower_fs.stat(lower_path) {
            backstore.set_mode(upper_path, attrs.mode_bits)?;
        }

        Ok(())
    }

    /// Check whether the filesystem at `path` supports reflink/copy-on-write cloning.
    ///
    /// Delegates to [`crate::reflink::supports_reflink_cached`]: per-backstore
    /// answer is computed once and cached for the process lifetime.  Spec
    /// reference: `MaterializationMode::Eager` in
    /// `specs/AgentHarborFS/AgentHarborFS-Core.md`.
    pub fn can_reflink(path: &Path) -> bool {
        crate::reflink::supports_reflink_cached(path)
    }

    /// Attempt to create a reflink (copy-on-write clone) of a file.
    ///
    /// Delegates to [`crate::reflink::try_reflink`] for the platform-specific
    /// syscall (Linux FICLONE / macOS clonefile / Windows
    /// FSCTL_DUPLICATE_EXTENTS_TO_FILE).
    fn try_reflink(src: &Path, dst: &Path) -> FsResult<()> {
        match crate::reflink::try_reflink(src, dst) {
            Ok(()) => Ok(()),
            Err(crate::reflink::ReflinkError::Unsupported)
            | Err(crate::reflink::ReflinkError::NotEligible(_)) => Err(FsError::Unsupported),
            Err(crate::reflink::ReflinkError::Io(e)) => Err(FsError::from(e)),
        }
    }

    // Process binding operations
    pub fn bind_process_to_branch_for_interpose(&self, branch_id: BranchId) -> FsResult<()> {
        self.bind_process_to_branch_for_interpose_with_pid(branch_id, Self::current_process_id())
    }

    pub fn bind_process_to_branch_for_interpose_with_pid(
        &self,
        branch_id: BranchId,
        pid: u32,
    ) -> FsResult<()> {
        let branches = self.branches.lock().unwrap();
        if !branches.contains_key(&branch_id) {
            return Err(FsError::NotFound);
        }
        drop(branches);

        let mut process_branches = self.process_branches.lock().unwrap();
        process_branches.insert(pid, branch_id);
        Ok(())
    }

    pub fn unbind_process_for_interpose(&self) -> FsResult<()> {
        self.unbind_process_for_interpose_with_pid(Self::current_process_id())
    }

    pub fn unbind_process_for_interpose_with_pid(&self, pid: u32) -> FsResult<()> {
        let mut process_branches = self.process_branches.lock().unwrap();
        process_branches.remove(&pid);
        Ok(())
    }

    /// Check if a branch exists in the filesystem
    pub fn branch_exists(&self, branch_id: BranchId) -> bool {
        let branches = self.branches.lock().unwrap();
        branches.contains_key(&branch_id)
    }

    // Directory file descriptor mapping operations for *at functions
    pub fn register_process_dirfd_mapping(&self, pid: u32) -> FsResult<()> {
        let mut mappings = self.process_dirfd_mappings.lock().unwrap();
        mappings.entry(pid).or_default();
        Ok(())
    }

    pub fn open_dir_fd(&self, pid: u32, path: std::path::PathBuf, fd: i64) -> FsResult<()> {
        let mut mappings = self.process_dirfd_mappings.lock().unwrap();
        let mapping = mappings.entry(pid).or_default();
        mapping.set_path(fd, path);
        Ok(())
    }

    pub fn close_fd(&self, pid: u32, fd: i64) -> FsResult<()> {
        let mut mappings = self.process_dirfd_mappings.lock().unwrap();
        if let Some(mapping) = mappings.get_mut(&pid) {
            mapping.remove_path(fd);
        }
        Ok(())
    }

    pub fn dup_fd(&self, pid: u32, old_fd: i64, new_fd: i64) -> FsResult<()> {
        let mut mappings = self.process_dirfd_mappings.lock().unwrap();
        if let Some(mapping) = mappings.get_mut(&pid) {
            mapping.dup_fd(old_fd, new_fd);
        }
        Ok(())
    }

    pub fn set_process_cwd(&self, pid: u32, cwd: std::path::PathBuf) -> FsResult<()> {
        let mut mappings = self.process_dirfd_mappings.lock().unwrap();
        let mapping = mappings.entry(pid).or_default();
        mapping.set_cwd(cwd);
        Ok(())
    }

    pub fn resolve_dirfd(&self, pid: u32, dirfd: i64) -> FsResult<Option<std::path::PathBuf>> {
        let mappings = self.process_dirfd_mappings.lock().unwrap();
        if let Some(mapping) = mappings.get(&pid) {
            match dirfd {
                fd if fd == platform::AT_FDCWD => Ok(Some(mapping.get_cwd().clone())),
                fd if fd >= 0 => Ok(mapping.get_path(fd).cloned()),
                _ => Ok(None),
            }
        } else {
            Ok(None)
        }
    }

    pub fn resolve_path_with_dirfd(
        &self,
        pid: u32,
        dirfd: i64,
        relative_path: &std::path::Path,
    ) -> FsResult<std::path::PathBuf> {
        let base_path = self.resolve_dirfd(pid, dirfd)?.ok_or(FsError::InvalidArgument)?;

        let mut resolved_path = base_path.clone();
        resolved_path.push(relative_path);

        // Canonicalize the path to resolve . and .. components
        match resolved_path.canonicalize() {
            Ok(canonical) => Ok(canonical),
            Err(_) => {
                // If canonicalization fails, return the non-canonicalized path
                // This allows operations on non-existent files to work correctly
                Ok(resolved_path)
            }
        }
    }

    // Event subscription operations
    #[cfg(feature = "events")]
    pub fn subscribe_events(&self, cb: Arc<dyn EventSink>) -> FsResult<SubscriptionId> {
        let mut subscriptions = self.event_subscriptions.lock().unwrap();
        let mut next_id = self.next_subscription_id.lock().unwrap();
        let subscription_id = SubscriptionId::new(*next_id);
        *next_id += 1;
        subscriptions.insert(subscription_id, cb);
        Ok(subscription_id)
    }

    #[cfg(feature = "events")]
    pub fn unsubscribe_events(&self, sub: SubscriptionId) -> FsResult<()> {
        let mut subscriptions = self.event_subscriptions.lock().unwrap();
        if subscriptions.remove(&sub).is_none() {
            return Err(FsError::NotFound);
        }
        Ok(())
    }

    // Statistics
    /// Set the storage backend's aggregate capacity, in bytes.
    ///
    /// Exists because a mount's true capacity is not known when the core is
    /// constructed. The FSKit adapter creates an `FsCore` in `loadResource`
    /// and only afterwards learns the block device's geometry; before this,
    /// its bridge passed a hardcoded 64 MiB ceiling that had nothing to do
    /// with the 20 GiB volume the user asked for, so mounts ran out of space
    /// almost immediately.
    ///
    /// `statfs` reports whatever is set here, so the advertised size and the
    /// enforced limit cannot drift apart.
    pub fn set_memory_limit(&self, max_bytes: Option<u64>) -> FsResult<()> {
        self.storage.set_capacity_bytes(max_bytes)
    }

    /// The aggregate capacity the storage backend enforces, or `None` when it
    /// enforces none.
    ///
    /// This is the single source of truth for "how big is this volume";
    /// `statfs` and every adapter's volume-statistics call derive their answer
    /// from it rather than keeping their own constant.
    ///
    /// Deliberately does NOT fall back to `config.memory.max_bytes_in_memory`.
    /// That value is already baked into the backend at construction, so
    /// consulting it again is redundant — and worse, it would resurrect the
    /// construction-time figure after an explicit
    /// `set_memory_limit(None)`, turning "unlimited" back into a stale
    /// ceiling. For a backend that enforces nothing, reporting the config
    /// number would advertise a limit no code applies.
    pub fn capacity_bytes(&self) -> Option<u64> {
        self.storage.capacity_bytes()
    }

    pub fn stats(&self) -> FsStats {
        let branches = self.branches.lock().unwrap();
        let snapshots = self.snapshots.lock().unwrap();
        let handles = self.handles.lock().unwrap();

        // Report the storage backend's own accounting when it keeps exact
        // figures. Backends that can't answer cheaply return `None` and are
        // reported as 0, which is what every backend used to report
        // unconditionally: this was a hardcoded placeholder, and the FSKit
        // adapter derives its `statfs` free-space figure from it, so `df`
        // showed a volume as completely empty while it was refusing writes
        // with ENOSPC.
        //
        // `bytes_spilled` stays 0 until a spilling backend exists to report it
        // (`MemoryPolicy::spill_directory` is plumbed but unimplemented);
        // there is no accounting to read yet, so inventing one would be worse
        // than the honest zero.
        let bytes_in_memory = self.storage.usage_bytes().unwrap_or(0);
        let bytes_spilled = 0;

        FsStats {
            branches: branches.len() as u32,
            snapshots: snapshots.len() as u32,
            open_handles: handles.len() as u32,
            bytes_in_memory,
            bytes_spilled,
        }
    }

    // Helper method to emit events to all subscribers
    #[cfg(feature = "events")]
    /// Reconstruct the absolute path for a node ID within the caller's branch
    fn path_for_node(&self, pid: &PID, target_id: NodeId) -> Option<PathBuf> {
        let branch_id = self.branch_for_process(pid);
        let branches = self.branches.lock().unwrap();
        let branch = branches.get(&branch_id)?;
        let root_id = branch.root_id;
        drop(branches);

        let nodes = self.nodes.lock().unwrap();
        let mut components = Vec::new();
        if Self::find_path_components(nodes.table(branch_id)?, root_id, target_id, &mut components)
        {
            let mut path = PathBuf::from("/");
            for component in components.iter() {
                path.push(component);
            }
            return Some(path);
        }
        None
    }

    fn find_path_components(
        nodes: &crate::node_tables::NodeMap,
        current: NodeId,
        target: NodeId,
        components: &mut Vec<String>,
    ) -> bool {
        if current == target {
            return true;
        }
        if let Some(node) = nodes.get(&current) {
            if let NodeKind::Directory { children } = &node.kind {
                for (name, child_id) in children {
                    components.push(name.clone());
                    if Self::find_path_components(nodes, *child_id, target, components) {
                        return true;
                    }
                    components.pop();
                }
            }
        }
        false
    }

    fn emit_event(&self, event: EventKind) {
        if !self.config.track_events {
            return;
        }

        let subscriptions = self.event_subscriptions.lock().unwrap();
        for sink in subscriptions.values() {
            sink.on_event(&event);
        }
    }

    /// Closure-based event emission: the `EventKind` is only built when
    /// the tracker is actually enabled.  Callers that would otherwise
    /// allocate (e.g. `to_string_lossy().to_string()` on a PathBuf) save
    /// the allocation when no one is listening.
    #[inline]
    fn emit_event_lazy(&self, build: impl FnOnce() -> EventKind) {
        if !self.config.track_events {
            return;
        }
        let event = build();
        let subscriptions = self.event_subscriptions.lock().unwrap();
        for sink in subscriptions.values() {
            sink.on_event(&event);
        }
    }

    /// Returns the path to store in a newly-created `Handle`, but
    /// avoids the `to_path_buf()` allocation entirely when event
    /// tracking is disabled — the path is only ever read on event
    /// emission, so an empty PathBuf is fine when no events fire.
    #[inline]
    fn handle_path_for_events(&self, path: &Path) -> PathBuf {
        if self.config.track_events {
            path.to_path_buf()
        } else {
            PathBuf::new()
        }
    }

    /// Whether `pid` may create in directory `parent_id` of `branch`. The
    /// branch is the one the operation is in, which a branch-explicit entry
    /// point (a FUSE branch view) names rather than the process's binding:
    /// each branch has its own object table.
    fn ensure_parent_dir_allows_creation(
        &self,
        branch: BranchId,
        pid: &PID,
        parent_id: NodeId,
    ) -> FsResult<()> {
        let nscope = branch;
        if self.config.security.enforce_posix_permissions {
            if let Some(user) = self.user_for_process(pid) {
                let nodes = self.nodes.lock().unwrap();
                let parent_node = nodes.get(nscope, &parent_id).ok_or(FsError::NotFound)?;
                if !self.allowed_for_user(parent_node, &user, false, true, true) {
                    return Err(FsError::AccessDenied);
                }
            }
        }
        Ok(())
    }

    fn link_child_into_parent(
        &self,
        nscope: BranchId,
        parent_id: NodeId,
        child_name: &str,
        child_id: NodeId,
    ) -> FsResult<()> {
        let mut nodes = self.nodes.lock().unwrap();
        Self::link_child_into_parent_locked(
            nscope,
            &mut nodes,
            parent_id,
            child_name,
            child_id,
            self.case_sensitivity(),
        )
    }

    /// Lock-held variant of `link_child_into_parent`.  Used by `rename` so
    /// the unlink-from-old and link-into-new pair can run under a *single*
    /// `self.nodes.lock()` acquisition — POSIX requires rename(2) to be
    /// atomic, and the previous lock-per-step implementation let a
    /// concurrent `getattr`/`lookup` observe the node in neither parent.
    fn link_child_into_parent_locked(
        nscope: BranchId,
        nodes: &mut crate::node_tables::NodeTables,
        parent_id: NodeId,
        child_name: &str,
        child_id: NodeId,
        cs: crate::config::CaseSensitivity,
    ) -> FsResult<()> {
        let child_is_dir = matches!(
            nodes.get(nscope, &child_id).map(|n| &n.kind),
            Some(NodeKind::Directory { .. })
        );
        let Some(parent_node) = nodes.get_mut(nscope, &parent_id) else {
            return Err(FsError::NotFound);
        };
        let NodeKind::Directory { children } = &mut parent_node.kind else {
            return Err(FsError::NotADirectory);
        };
        if crate::casefold::contains_key(children, child_name, cs) {
            return Err(FsError::AlreadyExists);
        }
        children.insert(child_name.to_string(), child_id);
        let (sec, nsec) = Self::current_time_components();
        parent_node.times.mtime = sec;
        parent_node.times.mtime_nsec = nsec;
        parent_node.times.ctime = sec;
        parent_node.times.ctime_nsec = nsec;
        if child_is_dir {
            parent_node.nlink = parent_node.nlink.saturating_add(1);
        }
        Ok(())
    }

    fn unlink_child_from_parent(&self, nscope: BranchId, parent_id: NodeId, child_name: &str) {
        let mut nodes = self.nodes.lock().unwrap();
        Self::unlink_child_from_parent_locked(
            nscope,
            &mut nodes,
            parent_id,
            child_name,
            self.case_sensitivity(),
        );
    }

    /// Lock-held variant — see `link_child_into_parent_locked` for the
    /// rationale.  Returns the removed child id (or `None` if `child_name`
    /// was absent / parent wasn't a directory) so callers can chain a
    /// matching `link_child_into_parent_locked` without releasing the lock.
    fn unlink_child_from_parent_locked(
        nscope: BranchId,
        nodes: &mut crate::node_tables::NodeTables,
        parent_id: NodeId,
        child_name: &str,
        cs: crate::config::CaseSensitivity,
    ) -> Option<NodeId> {
        let removed_child = {
            let parent_node = nodes.get_mut(nscope, &parent_id)?;
            if let NodeKind::Directory { children } = &mut parent_node.kind {
                if let Some(child_id) = crate::casefold::remove(children, child_name, cs) {
                    let (sec, nsec) = Self::current_time_components();
                    parent_node.times.mtime = sec;
                    parent_node.times.mtime_nsec = nsec;
                    parent_node.times.ctime = sec;
                    parent_node.times.ctime_nsec = nsec;
                    Some(child_id)
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(child_id) = removed_child {
            let child_is_dir = matches!(
                nodes.get(nscope, &child_id).map(|n| &n.kind),
                Some(NodeKind::Directory { .. })
            );
            if child_is_dir {
                if let Some(parent_node) = nodes.get_mut(nscope, &parent_id) {
                    parent_node.nlink = parent_node.nlink.saturating_sub(1);
                }
            }
        }
        removed_child
    }

    /// Atomically move `child_id` from `(src_parent, src_name)` to
    /// `(dst_parent, dst_name)`.  Performed under a single `self.nodes`
    /// lock so external observers never see the child briefly absent from
    /// both parents.
    ///
    /// If `(dst_parent, dst_name)` is already occupied, the destination is
    /// **atomically replaced** (POSIX `rename(2)` overwrite semantics): the
    /// previously-linked node is unlinked from its slot in the same lock
    /// acquisition as the link of `child_id`, so a concurrent reader of the
    /// destination never observes a transient `ENOENT`.  The displaced node
    /// id (if any) is returned so the caller can complete its post-unlink
    /// cleanup (nlink decrement, handle-delete bookkeeping, and removal of
    /// the node from `self.nodes` when it has no remaining hard links and no
    /// open file handles).
    ///
    /// Type-compatibility between `child_id` and any existing destination
    /// (file-replaces-file, empty-dir-replaces-empty-dir, etc.) is the
    /// caller's responsibility — `FsCore::rename` validates this before
    /// invoking the helper.
    fn move_child_atomically(
        &self,
        nscope: BranchId,
        src_parent: NodeId,
        src_name: &str,
        dst_parent: NodeId,
        dst_name: &str,
        child_id: NodeId,
    ) -> FsResult<Option<NodeId>> {
        let cs = self.case_sensitivity();
        let mut nodes = self.nodes.lock().unwrap();

        // Validate destination parent is a directory.
        match nodes.get(nscope, &dst_parent) {
            Some(p) => match &p.kind {
                NodeKind::Directory { .. } => {}
                NodeKind::File { .. } | NodeKind::Symlink { .. } => {
                    return Err(FsError::NotADirectory);
                }
            },
            None => return Err(FsError::NotFound),
        }

        // Verify the source link still exists *and* points at `child_id`.
        // We do this before any mutation so we can return `NotFound` without
        // having to roll back a partial move.
        let src_ok = match nodes.get(nscope, &src_parent) {
            Some(p) => match &p.kind {
                NodeKind::Directory { children } => {
                    crate::casefold::get(children, src_name, cs) == Some(&child_id)
                }
                _ => false,
            },
            None => false,
        };
        if !src_ok {
            return Err(FsError::NotFound);
        }

        let (sec, nsec) = Self::current_time_components();

        // Same directory, same entry, different spelling — a case-change
        // rename under `InsensitivePreserving`.  This MUST be a re-key, not
        // the insert-then-remove pair below: that pair would insert
        // `dst_name`, then have the case-insensitive `remove(src_name)` match
        // the entry it had just inserted and delete it, losing the file —
        // while simultaneously reporting `child_id` itself as the "displaced"
        // node for the caller to unlink.  Nothing is displaced here, hence
        // `Ok(None)`.
        if src_parent == dst_parent && crate::casefold::names_equal(src_name, dst_name, cs) {
            let parent = nodes
                .get_mut(nscope, &dst_parent)
                .expect("dst_parent existence rechecked above");
            let NodeKind::Directory { children } = &mut parent.kind else {
                return Err(FsError::NotADirectory);
            };
            crate::casefold::remove(children, src_name, cs);
            children.insert(dst_name.to_string(), child_id);
            parent.times.mtime = sec;
            parent.times.mtime_nsec = nsec;
            parent.times.ctime = sec;
            parent.times.ctime_nsec = nsec;
            return Ok(None);
        }

        // Single-step swap inside the destination's children map.  Using
        // `HashMap::insert` returns the displaced entry (if any) atomically
        // under the same lock, so external observers see either the old
        // destination or the new destination — never neither.
        let displaced = {
            let parent = nodes
                .get_mut(nscope, &dst_parent)
                .expect("dst_parent existence rechecked above");
            let NodeKind::Directory { children } = &mut parent.kind else {
                return Err(FsError::NotADirectory);
            };
            // `casefold::insert` also evicts a differently-cased
            // spelling of `dst_name`, so renaming `a.txt` onto an
            // existing `A.TXT` replaces it instead of producing two
            // entries that both claim the same name.
            let displaced = crate::casefold::insert(children, dst_name.to_string(), child_id, cs);
            parent.times.mtime = sec;
            parent.times.mtime_nsec = nsec;
            parent.times.ctime = sec;
            parent.times.ctime_nsec = nsec;
            displaced
        };

        // Remove the source link.  At this point both parents still have a
        // link to `child_id` (we haven't unlinked the source yet, only added
        // the new link).  Removing the source from the source parent — under
        // the same lock — completes the move.  This is the second half of
        // the atomic move and matches POSIX rename(2): readdir on the source
        // parent must no longer show `src_name`, but readdir on the
        // destination parent always shows `dst_name`.
        let removed = {
            let parent = nodes
                .get_mut(nscope, &src_parent)
                .expect("src_parent existence rechecked above");
            let NodeKind::Directory { children } = &mut parent.kind else {
                return Err(FsError::NotADirectory);
            };
            let removed = crate::casefold::remove(children, src_name, cs);
            parent.times.mtime = sec;
            parent.times.mtime_nsec = nsec;
            parent.times.ctime = sec;
            parent.times.ctime_nsec = nsec;
            removed
        };
        debug_assert_eq!(removed, Some(child_id));

        // If the source and destination were *different* directories and
        // `child_id` is itself a directory, the parents' nlink counts move
        // with the entry: the source loses a `..` reference and the
        // destination gains one.  When the source and destination parents
        // are the same node we end up with a no-op delta.
        let child_is_dir = matches!(
            nodes.get(nscope, &child_id).map(|n| &n.kind),
            Some(NodeKind::Directory { .. })
        );
        if child_is_dir && src_parent != dst_parent {
            if let Some(p) = nodes.get_mut(nscope, &src_parent) {
                p.nlink = p.nlink.saturating_sub(1);
            }
            if let Some(p) = nodes.get_mut(nscope, &dst_parent) {
                p.nlink = p.nlink.saturating_add(1);
            }
        }

        // If the destination's `dst_name` slot held an existing entry, the
        // newly-inserted `child_id` overwrote it in the children map.  The
        // displaced node now has one fewer link.  Decrement its nlink under
        // the same lock; if the displaced node is a directory, the parent
        // also loses one nlink (the previous entry's `..` link).  Removal of
        // the displaced node from `self.nodes` only happens when it has no
        // remaining links *and* no open file handles — the open-handle
        // check requires `self.handles`, which is acquired by the caller
        // (see `unlink_displaced_after_rename` below).
        if let Some(displaced_id) = displaced {
            let displaced_was_dir = matches!(
                nodes.get(nscope, &displaced_id).map(|n| &n.kind),
                Some(NodeKind::Directory { .. })
            );
            if let Some(n) = nodes.get_mut(nscope, &displaced_id) {
                n.nlink = n.nlink.saturating_sub(1);
                n.times.ctime = sec;
                n.times.ctime_nsec = nsec;
            }
            if displaced_was_dir {
                if let Some(p) = nodes.get_mut(nscope, &dst_parent) {
                    p.nlink = p.nlink.saturating_sub(1);
                }
            }
        }

        // Bump ctime on the moved node since its name/path changed.
        if let Some(node) = nodes.get_mut(nscope, &child_id) {
            node.times.ctime = sec;
            node.times.ctime_nsec = nsec;
        }
        Ok(displaced)
    }

    /// Finishes the unlink of a node that was atomically displaced by an
    /// overwriting `rename(2)`.  Returns once the displaced node's
    /// open-handle bookkeeping has been adjusted and — if the node has no
    /// remaining links and no live handles — the node has been removed from
    /// `self.nodes`.
    ///
    /// Split from `move_child_atomically` so the rename helper can keep its
    /// single `self.nodes` lock scope; this function takes both locks
    /// separately, which is fine because by the time it runs the displaced
    /// node is already detached from every parent and no observer can reach
    /// it via path lookup.
    fn unlink_displaced_after_rename(&self, nscope: BranchId, displaced_id: NodeId) {
        let has_open_handles = self.mark_handles_deleted(displaced_id);
        if !has_open_handles {
            let mut nodes = self.nodes.lock().unwrap();
            let nlink = nodes.get(nscope, &displaced_id).map(|n| n.nlink).unwrap_or(0);
            if nlink == 0 {
                nodes.remove(nscope, &displaced_id);
            }
        }
    }

    fn increment_link_count(&self, nscope: BranchId, node_id: NodeId) {
        let mut nodes = self.nodes.lock().unwrap();
        if let Some(node) = nodes.get_mut(nscope, &node_id) {
            node.nlink = node.nlink.saturating_add(1);
        }
    }

    fn decrement_link_count(&self, nscope: BranchId, node_id: NodeId) -> u32 {
        let mut nodes = self.nodes.lock().unwrap();
        if let Some(node) = nodes.get_mut(nscope, &node_id) {
            if node.nlink > 0 {
                node.nlink -= 1;
            }
            return node.nlink;
        }
        0
    }

    fn node_link_count(
        &self,
        nscope: impl Into<crate::node_tables::Scope> + Copy,
        node_id: NodeId,
    ) -> u32 {
        let nodes = self.nodes.lock().unwrap();
        nodes.get(nscope, &node_id).map(|n| n.nlink).unwrap_or(0)
    }

    fn create_special_at_path(
        &self,
        pid: &PID,
        path: &Path,
        kind: SpecialNodeKind,
        mode: u32,
    ) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        if self.path_exists(pid, path)? {
            return Err(FsError::AlreadyExists);
        }

        let parent_path = path.parent().ok_or(FsError::InvalidArgument)?;
        let name = path.file_name().and_then(|n| n.to_str()).ok_or(FsError::InvalidName)?;

        let (parent_id, _) = self.resolve_path(pid, parent_path)?;
        self.ensure_parent_dir_allows_creation(self.branch_for_process(pid), pid, parent_id)?;

        {
            let nodes = self.nodes.lock().unwrap();
            let parent_node = nodes.get(nscope, &parent_id).ok_or(FsError::NotFound)?;
            if let NodeKind::Directory { children } = &parent_node.kind {
                if crate::casefold::contains_key(children, name, self.case_sensitivity()) {
                    return Err(FsError::AlreadyExists);
                }
            } else {
                return Err(FsError::NotADirectory);
            }
        }

        let node_id = self.create_special_node(nscope, kind)?;

        {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(node) = nodes.get_mut(nscope, &node_id) {
                node.mode = mode & 0o7777;
            }
        }

        if let Some(user) = self.user_for_process(pid) {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(node) = nodes.get_mut(nscope, &node_id) {
                node.uid = user.uid;
                node.gid = user.gid;
            }
        }

        self.link_child_into_parent(nscope, parent_id, name, node_id)?;

        #[cfg(feature = "events")]
        self.emit_event(EventKind::Created {
            path: path.to_string_lossy().to_string(),
        });

        Ok(())
    }

    fn create_regular_via_mknod(&self, pid: &PID, path: &Path, mode: u32) -> FsResult<()> {
        let opts = OpenOptions {
            create: true,
            write: true,
            ..Default::default()
        };
        let handle = self.create(pid, path, &opts)?;
        self.set_mode(pid, path, mode & 0o7777)?;
        self.close(pid, handle)?;
        Ok(())
    }

    // File operations
    pub fn create(&self, pid: &PID, path: &Path, opts: &OpenOptions) -> FsResult<HandleId> {
        let nscope = self.branch_for_process(pid);
        // Check if the path already exists
        if self.path_exists(pid, path)? {
            return Err(FsError::AlreadyExists);
        }

        // Get parent directory
        let parent_path = path.parent().ok_or(FsError::InvalidArgument)?;
        let parent_name = path.file_name().and_then(|n| n.to_str()).ok_or(FsError::InvalidName)?;

        // Copy-up parent directory from lower layer if needed
        self.ensure_overlay_copy_up(pid, parent_path)?;

        let (parent_id, _) = self.resolve_path(pid, parent_path)?;

        // Permission check for parent directory w+x access
        self.ensure_parent_dir_allows_creation(nscope, pid, parent_id)?;

        let nodes = self.nodes.lock().unwrap();
        let parent_node = nodes.get(nscope, &parent_id).ok_or(FsError::NotFound)?;

        match &parent_node.kind {
            NodeKind::Directory { children } => {
                if crate::casefold::contains_key(children, parent_name, self.case_sensitivity()) {
                    return Err(FsError::AlreadyExists);
                }
            }
            NodeKind::File { .. } => return Err(FsError::NotADirectory),
            NodeKind::Symlink { .. } => return Err(FsError::NotADirectory),
        }
        drop(nodes);

        // Allocate content for the file
        let content_id = self.storage.allocate(&[])?;
        let file_node_id = self.create_file_node(nscope, content_id)?;

        self.link_child_into_parent(nscope, parent_id, parent_name, file_node_id)?;

        // Set ownership to creating process
        if let Some(user) = self.user_for_process(pid) {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(n) = nodes.get_mut(nscope, &file_node_id) {
                n.uid = user.uid;
                n.gid = user.gid;
            }
        }

        // Create handle
        let handle_id = self.allocate_handle_id();
        let handle = Handle {
            id: handle_id,
            owner: pid.0,
            branch: nscope,
            node_id: file_node_id,
            path: self.handle_path_for_events(path),
            kind: HandleType::File {
                options: opts.clone(),
                deleted: false,
            },
        };

        self.insert_handle(handle)?;

        // Clear any whiteout at this path since we're creating a new file here
        self.clear_whiteout(pid, path);

        // Emit event (only builds the EventKind when track_events is on,
        // skipping the unconditional path-to-string allocation otherwise).
        #[cfg(feature = "events")]
        self.emit_event_lazy(|| EventKind::Created {
            path: path.to_string_lossy().to_string(),
        });

        Ok(handle_id)
    }

    /// Create a file in a specific branch
    pub fn create_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        opts: &OpenOptions,
    ) -> FsResult<HandleId> {
        // Check if the path already exists
        let user_opt = self.user_for_process(pid);
        if self.resolve_path_impl(branch, path, user_opt.clone()).is_ok() {
            return Err(FsError::AlreadyExists);
        }

        // Get parent directory
        let parent_path = path.parent().ok_or(FsError::InvalidArgument)?;
        let parent_name = path.file_name().and_then(|n| n.to_str()).ok_or(FsError::InvalidName)?;

        let parent_id =
            self.resolve_dir_for_new_name_in_branch(branch, pid, parent_path, user_opt.clone())?;

        // Permission check for parent directory w+x access
        self.ensure_parent_dir_allows_creation(branch, pid, parent_id)?;

        let nodes = self.nodes.lock().unwrap();
        let parent_node = nodes.get(branch, &parent_id).ok_or(FsError::NotFound)?;

        match &parent_node.kind {
            NodeKind::Directory { children } => {
                if crate::casefold::contains_key(children, parent_name, self.case_sensitivity()) {
                    return Err(FsError::AlreadyExists);
                }
            }
            NodeKind::File { .. } => return Err(FsError::NotADirectory),
            NodeKind::Symlink { .. } => return Err(FsError::NotADirectory),
        }
        drop(nodes);

        // Allocate content for the file
        let content_id = self.storage.allocate(&[])?;
        let file_node_id = self.create_file_node(branch, content_id)?;

        self.link_child_into_parent(branch, parent_id, parent_name, file_node_id)?;

        // Set ownership to creating process
        if let Some(user) = user_opt {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(n) = nodes.get_mut(branch, &file_node_id) {
                n.uid = user.uid;
                n.gid = user.gid;
            }
        }

        // Create handle
        let handle_id = self.allocate_handle_id();
        let handle = Handle {
            id: handle_id,
            owner: pid.0,
            branch,
            node_id: file_node_id,
            path: self.handle_path_for_events(path),
            kind: HandleType::File {
                options: opts.clone(),
                deleted: false,
            },
        };

        self.insert_handle(handle)?;

        // Emit event (lazy — skips the path-to-string allocation when
        // event tracking is disabled).
        #[cfg(feature = "events")]
        self.emit_event_lazy(|| EventKind::Created {
            path: path.to_string_lossy().to_string(),
        });

        Ok(handle_id)
    }

    pub fn mkfifo(&self, pid: &PID, path: &Path, mode: u32) -> FsResult<()> {
        self.create_special_at_path(pid, path, SpecialNodeKind::Fifo, mode)
    }

    pub fn mknod(&self, pid: &PID, path: &Path, mode: u32, dev: u64) -> FsResult<()> {
        let file_type = mode & platform::S_IFMT;
        match file_type {
            t if t == 0 || t == platform::S_IFREG => self.create_regular_via_mknod(pid, path, mode),
            t if t == platform::S_IFIFO => {
                self.create_special_at_path(pid, path, SpecialNodeKind::Fifo, mode)
            }
            t if t == platform::S_IFCHR => {
                self.create_special_at_path(pid, path, SpecialNodeKind::CharDevice { dev }, mode)
            }
            t if t == platform::S_IFBLK => {
                self.create_special_at_path(pid, path, SpecialNodeKind::BlockDevice { dev }, mode)
            }
            t if t == platform::S_IFSOCK => {
                self.create_special_at_path(pid, path, SpecialNodeKind::Socket, mode)
            }
            _ => Err(FsError::Unsupported),
        }
    }

    /// [`Self::mknod`] in a specific branch — what a FUSE host's `MKNOD`
    /// under `/branches/<id>/` makes.
    ///
    /// Like the other branch-explicit calls that make a name, the parent is
    /// resolved in `branch` and copied up first when only the lower layer
    /// has it ([`Self::resolve_dir_for_new_name_in_branch`]). Before
    /// 2026-10-24 the FUSE host sent every `MKNOD` to [`Self::mknod`], which
    /// resolves the path against the calling process's branch, so a `mkfifo`
    /// (or a `mknod` of a regular file) through `/branches/<id>/` failed
    /// `ENOENT` — the path, `branches/<id>/…`, names nothing there.
    pub fn mknod_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        mode: u32,
        dev: u64,
    ) -> FsResult<()> {
        let file_type = mode & platform::S_IFMT;
        let kind = match file_type {
            t if t == 0 || t == platform::S_IFREG => {
                let opts = OpenOptions {
                    create: true,
                    write: true,
                    ..Default::default()
                };
                let handle = self.create_in_branch(branch, pid, path, &opts)?;
                let set_mode = self.set_mode_in_branch(branch, pid, path, mode & 0o7777);
                self.close(pid, handle)?;
                return set_mode;
            }
            t if t == platform::S_IFIFO => SpecialNodeKind::Fifo,
            t if t == platform::S_IFCHR => SpecialNodeKind::CharDevice { dev },
            t if t == platform::S_IFBLK => SpecialNodeKind::BlockDevice { dev },
            t if t == platform::S_IFSOCK => SpecialNodeKind::Socket,
            _ => return Err(FsError::Unsupported),
        };

        let user_opt = self.user_for_process(pid);
        if self.resolve_path_impl(branch, path, user_opt.clone()).is_ok() {
            return Err(FsError::AlreadyExists);
        }

        let parent_path = path.parent().ok_or(FsError::InvalidArgument)?;
        let name = path.file_name().and_then(|n| n.to_str()).ok_or(FsError::InvalidName)?;

        let parent_id =
            self.resolve_dir_for_new_name_in_branch(branch, pid, parent_path, user_opt.clone())?;
        self.ensure_parent_dir_allows_creation(branch, pid, parent_id)?;

        {
            let nodes = self.nodes.lock().unwrap();
            let parent_node = nodes.get(branch, &parent_id).ok_or(FsError::NotFound)?;
            if let NodeKind::Directory { children } = &parent_node.kind {
                if crate::casefold::contains_key(children, name, self.case_sensitivity()) {
                    return Err(FsError::AlreadyExists);
                }
            } else {
                return Err(FsError::NotADirectory);
            }
        }

        let node_id = self.create_special_node(branch, kind)?;
        {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(node) = nodes.get_mut(branch, &node_id) {
                node.mode = mode & 0o7777;
                if let Some(user) = &user_opt {
                    node.uid = user.uid;
                    node.gid = user.gid;
                }
            }
        }

        self.link_child_into_parent(branch, parent_id, name, node_id)?;
        // A name deleted from the lower layer earlier is visible again now.
        self.clear_whiteout_in_branch(branch, path);

        #[cfg(feature = "events")]
        self.emit_event(EventKind::Created {
            path: path.to_string_lossy().to_string(),
        });

        Ok(())
    }

    /// Open `path` and return a handle.  When the path resolves
    /// to a lower-layer entry, this triggers `copy_up_from_lower`
    /// *even for read-only opens* — that is intentional and the
    /// reasoning is non-obvious; see the doc comment on
    /// `copy_up_from_lower` for why a "read-only pass-through" fast
    /// path that hands out a lower-layer fd directly would break
    /// overlay coherence and must not be added here.
    pub fn open(&self, pid: &PID, path: &Path, opts: &OpenOptions) -> FsResult<HandleId> {
        let nscope = self.branch_for_process(pid);
        match self.resolve_path(pid, path) {
            Ok((node_id, _)) => {
                // Permission check
                if self.config.security.enforce_posix_permissions {
                    let Some(user) = self.user_for_process(pid) else {
                        return Err(FsError::AccessDenied);
                    };
                    let nodes = self.nodes.lock().unwrap();
                    let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
                    let allow = self.allowed_for_user(node, &user, opts.read, opts.write, false);
                    self.log_permission_event(
                        "open",
                        Some(path),
                        node,
                        &user,
                        opts.read,
                        opts.write,
                        false,
                        None,
                        None,
                        None,
                        allow,
                    );
                    if !allow {
                        return Err(FsError::AccessDenied);
                    }
                }

                // Check share mode conflicts with existing handles
                if self.share_mode_conflicts(nscope, node_id, opts) {
                    return Err(FsError::AccessDenied);
                }

                // Create handle
                let handle_id = self.allocate_handle_id();
                let handle = Handle {
                    id: handle_id,
                    owner: pid.0,
                    branch: nscope,
                    node_id,
                    path: self.handle_path_for_events(path),
                    kind: HandleType::File {
                        options: opts.clone(),
                        deleted: false,
                    },
                };

                self.insert_handle(handle)?;
                Ok(handle_id)
            }
            Err(FsError::NotFound) => {
                // No upper entry — check lower filesystem in overlay mode.
                if self.lower_visible(pid, path) {
                    if let Some(lower_fs) = &self.lower_fs {
                        if lower_fs.stat(path).is_ok() {
                            // Copy-up from lower to upper, then open normally.
                            // This materializes the file so all subsequent operations
                            // (read, write, truncate, etc.) go through the standard path.
                            self.copy_up_from_lower(pid, path)?;
                            return self.open(pid, path, opts);
                        }
                    }
                }

                Err(FsError::NotFound)
            }
            Err(e) => Err(e),
        }
    }

    /// Open a file in a specific branch
    pub fn open_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        opts: &OpenOptions,
    ) -> FsResult<HandleId> {
        // RAII guard for the temporary pid → branch binding that lets
        // `copy_up_from_lower` (pid-based) be reused from the branch-based
        // entry points without duplicating its long materialization logic.
        struct TemporaryBranchBinding<'a> {
            core: &'a FsCore,
            pid: u32,
            previous: Option<BranchId>,
        }
        impl<'a> TemporaryBranchBinding<'a> {
            fn new(core: &'a FsCore, pid: u32, branch: BranchId) -> Self {
                let previous = {
                    let mut process_branches = core.process_branches.lock().unwrap();
                    let previous = process_branches.get(&pid).copied();
                    process_branches.insert(pid, branch);
                    previous
                };
                Self {
                    core,
                    pid,
                    previous,
                }
            }
        }
        impl Drop for TemporaryBranchBinding<'_> {
            fn drop(&mut self) {
                let mut process_branches = self.core.process_branches.lock().unwrap();
                if let Some(prev) = self.previous {
                    process_branches.insert(self.pid, prev);
                } else {
                    process_branches.remove(&self.pid);
                }
            }
        }
        let user_opt = self.user_for_process(pid);
        match self.resolve_path_impl(branch, path, user_opt.clone()) {
            Ok((node_id, _)) => {
                // Permission check
                if self.config.security.enforce_posix_permissions {
                    let Some(user) = user_opt else {
                        return Err(FsError::AccessDenied);
                    };
                    let nodes = self.nodes.lock().unwrap();
                    let node = nodes.get(branch, &node_id).ok_or(FsError::NotFound)?;
                    let allow = self.allowed_for_user(node, &user, opts.read, opts.write, false);
                    self.log_permission_event(
                        "open",
                        Some(path),
                        node,
                        &user,
                        opts.read,
                        opts.write,
                        false,
                        None,
                        None,
                        None,
                        allow,
                    );
                    if !allow {
                        return Err(FsError::AccessDenied);
                    }
                }

                // Check share mode conflicts with existing handles
                if self.share_mode_conflicts(branch, node_id, opts) {
                    return Err(FsError::AccessDenied);
                }

                // Eager Upperization for writable opens: when the handle
                // is being opened for write/append/truncate and the
                // underlying stream is still sharing its `ContentId` with
                // a snapshot or sibling branch, clone-CoW the content
                // now so the handle is bound to a *branch-private* upper
                // before it leaves the API.  This is required for FUSE
                // passthrough correctness — the FUSE adapter registers
                // the handle's backing file with the kernel via
                // `FUSE_DEV_IOC_BACKING_OPEN`, after which kernel
                // `read(2)`/`write(2)` calls bypass our adapter entirely
                // and operate on that backing file directly.  Without
                // this pre-emptive copy-up, those direct writes would
                // mutate the shared base content and corrupt every
                // branch and snapshot still referring to it.
                //
                // Spec: AgentHarborFS.md "Write path" / "Eager Upperization":
                //   "When FD-forwarding is enabled, the system always
                //    returns an upper handle.  If the path has not yet
                //    been copied-up, the core creates the upper via
                //    reflink/clone when available or by bounded copy."
                //
                // The check is cheap (one lock, one map lookup); the
                // copy only fires when content was actually shared, so
                // the common case (cargo creating a fresh refcount=1
                // output file) does no extra work.  The regression test
                // is `writable_open_of_shared_content_must_diverge_backing_paths`
                // in `tests/mod.rs`.
                if opts.write || opts.append || opts.truncate {
                    self.eager_upperize_for_write(branch, node_id)?;
                }

                // Create handle
                let handle_id = self.allocate_handle_id();
                let handle = Handle {
                    id: handle_id,
                    owner: pid.0,
                    branch,
                    node_id,
                    path: self.handle_path_for_events(path),
                    kind: HandleType::File {
                        options: opts.clone(),
                        deleted: false,
                    },
                };

                self.insert_handle(handle)?;
                Ok(handle_id)
            }
            Err(FsError::NotFound) => {
                // Lazy copy-up from lower: when overlay is enabled and the
                // branch isn't sealed, a file that exists in the workspace
                // (lower) but not yet in this branch's upper should be
                // materialized on first open.  Without this, the FUSE /
                // WinFSP shells see directory listings (via the lower-
                // fallback I added to opendir_in_branch) but stat / open
                // for every regular file fails with NotFound — that's the
                // exact `ls -la` "?????????" sigil + bench-nim
                // `koch.nim missing` symptom.
                //
                // copy_up_from_lower takes a pid and resolves its branch
                // from `process_branches`.  The WinFSP path doesn't pid-
                // bind processes (it dispatches per request) so we
                // temporarily insert a binding before the call and remove
                // it afterwards.  Hold the binding through the recursive
                // parent copy-up — copy_up_from_lower walks up the parent
                // chain via `resolve_path(pid, …)` and needs the same
                // branch context throughout.
                if !self.lower_visible_in_branch(branch, path) || self.lower_fs.is_none() {
                    return Err(FsError::NotFound);
                }
                let bind_guard = TemporaryBranchBinding::new(self, pid.0, branch);
                self.copy_up_from_lower(pid, path)?;
                drop(bind_guard);

                // Now that the upper has the file, repeat the open against
                // it.  This second resolve_path_impl is guaranteed to hit
                // the upper layer (we just materialized it).
                let (node_id, _) = self.resolve_path_impl(branch, path, user_opt.clone())?;
                if self.config.security.enforce_posix_permissions {
                    let Some(user) = user_opt else {
                        return Err(FsError::AccessDenied);
                    };
                    let nodes = self.nodes.lock().unwrap();
                    let node = nodes.get(branch, &node_id).ok_or(FsError::NotFound)?;
                    let allow = self.allowed_for_user(node, &user, opts.read, opts.write, false);
                    if !allow {
                        return Err(FsError::AccessDenied);
                    }
                }
                if self.share_mode_conflicts(branch, node_id, opts) {
                    return Err(FsError::AccessDenied);
                }
                if opts.write || opts.append || opts.truncate {
                    self.eager_upperize_for_write(branch, node_id)?;
                }
                let handle_id = self.allocate_handle_id();
                let handle = Handle {
                    id: handle_id,
                    owner: pid.0,
                    branch,
                    node_id,
                    path: self.handle_path_for_events(path),
                    kind: HandleType::File {
                        options: opts.clone(),
                        deleted: false,
                    },
                };
                self.insert_handle(handle)?;
                Ok(handle_id)
            }
            Err(e) => Err(e),
        }
    }

    /// Force a copy-up of every stream in `node_id` that's still sharing
    /// its `ContentId` with another branch or snapshot.  See the comment
    /// at the call site in `open_in_branch` for the full rationale —
    /// briefly, this enforces the spec's "Eager Upperization" rule so
    /// FUSE-passthrough writes can't bleed across CoW boundaries.
    fn eager_upperize_for_write(&self, nscope: BranchId, node_id: NodeId) -> FsResult<()> {
        // First pass under the lock: collect the (stream_name, content_id)
        // pairs that need cloning.  We can't hold the nodes lock across
        // `storage.clone_cow` because the backstore may take its own
        // locks; doing the clone outside avoids any chance of
        // lock-ordering inversion under heavy concurrency.
        // `get_mut`, not `get`: if another table (a snapshot, another
        // branch) still holds this object's version, it gives this branch
        // its own version first and marks its streams shared, which is what
        // `is_content_shared` reads.
        let to_clone: Vec<(String, ContentId)> = {
            let mut nodes = self.nodes.lock().unwrap();
            let Some(node) = nodes.get_mut(nscope, &node_id) else {
                return Err(FsError::NotFound);
            };
            match &node.kind {
                NodeKind::File { streams } => streams
                    .iter()
                    .filter(|(_, s)| self.is_content_shared(s))
                    .map(|(name, s)| (name.clone(), s.content_id))
                    .collect(),
                _ => return Ok(()), // not a file — nothing to do
            }
        };

        for (stream_name, old_content) in to_clone {
            let new_content = self.storage.clone_cow(old_content)?;
            // Second pass: under the lock again, re-check the stream
            // still points at the same old content (another writer may
            // have raced ahead of us and already cloned) and swap in
            // the new content.  If the stream no longer matches, drop
            // our clone — `clone_cow` already incremented refcount on
            // the orphan, but `decrement_refcount` is currently
            // dead-code so we accept the leak (it's bounded by the
            // race window and dwarfed by what we'd lose in
            // correctness if we skipped the check).
            let mut nodes = self.nodes.lock().unwrap();
            let Some(node) = nodes.get_mut(nscope, &node_id) else {
                return Err(FsError::NotFound);
            };
            if let NodeKind::File { streams } = &mut node.kind {
                if let Some(stream) = streams.get_mut(&stream_name) {
                    if stream.content_id == old_content {
                        stream.content_id = new_content;
                        stream.mark_dirty();
                    }
                }
            }
        }
        Ok(())
    }

    /// Check whether the current process is allowed to access a path with the requested intent.
    pub fn check_path_access(
        &self,
        pid: &PID,
        path: &Path,
        want_read: bool,
        want_write: bool,
        want_exec: bool,
    ) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        if !self.config.security.enforce_posix_permissions {
            return Ok(());
        }

        let Some(user) = self.user_for_process(pid) else {
            return Err(FsError::AccessDenied);
        };

        let allowed = match self.resolve_path(pid, path) {
            Ok((node_id, _)) => {
                let nodes = self.nodes.lock().unwrap();
                let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
                if self.permissions_log_enabled() {
                    let node_mode = format!("{:o}", node.mode);
                    let branch_id = self.branch_for_process(pid);
                    let groups_hash = Self::groups_identity_hash(&user.groups);
                    debug!(
                        target: "agentharborfs::permissions",
                        context = "check_path_access",
                        path = %path.display(),
                        node_id = node.id.0,
                        node_uid = node.uid,
                        node_gid = node.gid,
                        node_mode = %node_mode,
                        node_ctime = node.times.ctime,
                        node_ctime_nsec = node.times.ctime_nsec,
                        branch = %branch_id,
                        user_uid = user.uid,
                        user_gid = user.gid,
                        user_groups = ?user.groups,
                        user_groups_hash = format_args!("{:016x}", groups_hash),
                        want_read,
                        want_write,
                        want_exec
                    );
                }
                self.allowed_for_user(node, &user, want_read, want_write, want_exec)
            }
            Err(FsError::NotFound) if self.lower_visible(pid, path) => {
                let attributes = self.lower_fs.as_ref().ok_or(FsError::NotFound)?.stat(path)?;
                self.mode_allowed_for_user(
                    PosixMode {
                        owner_uid: attributes.uid,
                        owner_gid: attributes.gid,
                        bits: attributes.mode(),
                    },
                    &user,
                    RequestedAccess {
                        read: want_read,
                        write: want_write,
                        execute: want_exec,
                    },
                )
            }
            Err(err) => return Err(err),
        };

        if allowed {
            Ok(())
        } else {
            Err(FsError::AccessDenied)
        }
    }

    /// Open file for interpose mode with eager upperization
    ///
    /// This method implements the eager upperization policy for interposed opens:
    /// - If the file exists only in the lower layer and is being opened read-only,
    ///   eagerly create an upper entry using reflink (preferred) or bounded copy
    /// - Returns a file descriptor to the upper file for direct I/O
    /// - Falls back to FORWARDING_UNAVAILABLE error if conditions aren't met
    ///
    /// Opens a file and returns a platform-agnostic handle for FD forwarding in interpose mode.
    /// On Unix, this returns a raw file descriptor; on Windows, this would return a HANDLE.
    #[cfg(unix)]
    pub fn fd_open(&self, pid: u32, path: &Path, flags: u32, _mode: u32) -> Result<i64, String> {
        if self.persistence.is_some() && self.interposed() {
            let branch = self.branch_for_process(&PID::new(pid));
            if self.classify_path(branch, path) == PathCategory::Workspace {
                return self.fd_open_from_store(pid, path, flags, _mode);
            }
        }
        self.fd_open_inner(pid, path, flags, _mode, 0)
    }

    /// An interposed open of a workspace object in a persistent core,
    /// served as a FUSE passthrough open is: the object is resolved in the
    /// process's branch, copied up from the lower layer when only it has
    /// the object, its content is cloned when it is shared with another
    /// branch or a snapshot and the open may write, and the caller gets a
    /// descriptor onto the stream's blob (`AgentHarborFS-Persistence.md`
    /// § The interpose transport, item 1). A directory has no blob: its open
    /// is declined (`ForwardingUnavailable`), and the shim opens it on the
    /// mounted branch view instead.
    #[cfg(unix)]
    fn fd_open_from_store(
        &self,
        pid: u32,
        path: &Path,
        flags: u32,
        mode: u32,
    ) -> Result<i64, String> {
        use std::os::fd::IntoRawFd;
        let err = |e: FsError| format!("{e:?}");
        let pid = PID::new(pid);
        let branch = self.branch_for_process(&pid);

        let access = flags & (platform::O_WRONLY | platform::O_RDWR);
        let write = access != 0;
        let opts = OpenOptions {
            read: access != platform::O_WRONLY,
            write,
            create: false,
            truncate: (flags & platform::O_TRUNC) != 0 && write,
            append: (flags & platform::O_APPEND) != 0,
            share: Vec::new(),
            stream: None,
        };
        let create = (flags & platform::O_CREAT) != 0;
        let exclusive = create && (flags & platform::O_EXCL) != 0;
        let nofollow = (flags & platform::O_NOFOLLOW) != 0 || exclusive;

        // Interposed paths are host paths; the core's entry points map them
        // into the branch themselves.
        let vfs_path = self.expand_links_for(&pid, path, !nofollow).map_err(err)?;

        let handle = match self.open_in_branch(branch, &pid, &vfs_path, &opts) {
            Ok(handle) => {
                if exclusive {
                    let _ = self.close(&pid, handle);
                    return Err("File exists".to_string());
                }
                handle
            }
            Err(FsError::NotFound) if create => {
                let created = OpenOptions {
                    create: true,
                    ..opts.clone()
                };
                let handle =
                    self.create_in_branch(branch, &pid, &vfs_path, &created).map_err(err)?;
                let create_mode = if mode == 0 { 0o644 } else { mode & 0o7777 };
                if let Err(e) = self.set_mode_in_branch(branch, &pid, &vfs_path, create_mode) {
                    let _ = self.close(&pid, handle);
                    return Err(err(e));
                }
                handle
            }
            Err(e) => return Err(err(e)),
        };

        let node_kind = self.handle_node(handle).ok().flatten().and_then(|node_id| {
            let nodes = self.nodes.lock().unwrap();
            nodes.get(branch, &node_id).map(|node| match &node.kind {
                NodeKind::File { .. } => 0u8,
                NodeKind::Directory { .. } => 1,
                NodeKind::Symlink { .. } => 2,
            })
        });
        // The process gets an open of its own (its own file offset): a
        // read-only open is not served from the backend's shared handles.
        let backing = match node_kind {
            Some(0) if write || opts.append => self
                .open_passthrough_backing_file(handle, &opts)
                .and_then(|backing| match backing {
                    crate::storage::PassthroughBackingHandle::Owned(file) => Ok(file),
                    crate::storage::PassthroughBackingHandle::Shared(_) => {
                        Err(FsError::ForwardingUnavailable)
                    }
                }),
            Some(0) => self
                .handle_backing_path(handle)
                .ok_or(FsError::ForwardingUnavailable)
                .and_then(|blob| fs::File::open(blob).map_err(FsError::Io)),
            Some(1) if write => Err(FsError::IsADirectory),
            Some(2) => Err(FsError::TooManySymlinks),
            _ => Err(FsError::ForwardingUnavailable),
        };
        let _ = self.close(&pid, handle);
        let file = backing.map_err(err)?;
        if opts.truncate {
            file.set_len(0).map_err(|e| err(e.into()))?;
        }
        Ok(file.into_raw_fd() as i64)
    }

    #[cfg(unix)]
    fn fd_open_inner(
        &self,
        pid: u32,
        path: &Path,
        flags: u32,
        _mode: u32,
        symlink_depth: u32,
    ) -> Result<i64, String> {
        let nscope = self.branch_for_process(&PID::new(pid));
        const MAX_SYMLINK_DEPTH: u32 = 40;
        if symlink_depth > MAX_SYMLINK_DEPTH {
            return Err("Too many levels of symbolic links".to_string());
        }

        // Only support interpose mode
        if !self.interposed() {
            return Err("Interpose mode not enabled".to_string());
        }

        // PATH_MAX validation
        #[cfg(target_os = "macos")]
        const PATH_MAX: usize = 1024;
        #[cfg(not(target_os = "macos"))]
        const PATH_MAX: usize = 4096;
        if path.as_os_str().len() > PATH_MAX {
            return Err(format!("{:?}", FsError::NameTooLong));
        }

        // Convert host path to a normalized VFS path. Outside-workspace paths are handled by the
        // PathOutsideWorkspace branch after resolve_path().
        let vfs_path = self.effective_vfs_path(path).ok();

        // Convert flags to OpenOptions for internal use
        let has_write = (flags & platform::O_WRONLY) != 0;
        let has_rdwr = (flags & platform::O_RDWR) != 0;
        let read = !has_write || has_rdwr; // Read access if not write-only, or read-write
        let write = has_write || has_rdwr; // Write access if write-only or read-write
        let create = (flags & platform::O_CREAT) != 0;

        // Support file creation and writing for interpose mode
        let truncate = (flags & platform::O_TRUNC) != 0;
        let append = (flags & platform::O_APPEND) != 0;
        let excl = (flags & platform::O_EXCL) != 0;

        let pid_struct = PID(pid);

        // A whiteout dominates both upper VFS state and the lower layer. A
        // stale upper node can survive long enough for resolve_path to succeed
        // after a recursive removal; opening that node then falls back from a
        // missing upper disk entry to the still-present lower directory. Force
        // whiteouts through the not-found/create arm so plain opens return
        // ENOENT and O_CREAT can recreate the entry and clear the whiteout.
        let path_is_whiteout = self.is_whiteout(&pid_struct, path);
        let resolved_path = if path_is_whiteout {
            Err(FsError::NotFound)
        } else {
            // Use the original path because resolve_path performs its own
            // interpose path normalization.
            self.resolve_path(&pid_struct, path)
        };
        match resolved_path {
            Ok((node_id, _)) => {
                // O_CREAT|O_EXCL: file must not already exist
                if create && excl {
                    return Err("File exists".to_string());
                }

                // Check if the resolved node is a directory and enforce permissions
                {
                    let nodes = self.nodes.lock().unwrap();
                    if let Some(node) = nodes.get(nscope, &node_id) {
                        if matches!(&node.kind, NodeKind::Directory { .. }) && write {
                            return Err("Is a directory".to_string());
                        }
                        // Enforce POSIX file permissions for the requested access mode
                        if self.config.security.enforce_posix_permissions {
                            let user_opt = self.user_for_process(&pid_struct);
                            if let Some(user) = user_opt {
                                let allowed =
                                    self.allowed_for_user(node, &user, read, write, false);
                                if !allowed {
                                    return Err("Permission denied".to_string());
                                }
                            }
                        }
                    }
                }

                // Fix 3: O_NOFOLLOW - if set and node is a symlink, return ELOOP
                let nofollow = (flags & platform::O_NOFOLLOW) != 0;

                // If the resolved node is a symlink, follow it by resolving the target
                {
                    let nodes = self.nodes.lock().unwrap();
                    if let Some(node) = nodes.get(nscope, &node_id) {
                        if let NodeKind::Symlink { target, .. } = &node.kind {
                            if nofollow {
                                return Err("Too many levels of symbolic links".to_string());
                            }
                            // Follow the symlink by recursively opening the target.
                            // For absolute targets in interpose mode, the target is
                            // a host path that fd_open already knows how to handle.
                            let target_path = if Path::new(target).is_absolute() {
                                PathBuf::from(target)
                            } else {
                                // Relative target: resolve relative to symlink's parent
                                // Use the *host* path's parent so interpose path
                                // normalization works correctly.
                                let parent = path.parent().unwrap_or(Path::new("/"));
                                parent.join(target)
                            };
                            // Lexically normalize `..` and `.` components. Without this,
                            // the recursive call would carry the unresolved components
                            // through to upper_path construction, and the backstore disk
                            // does not contain the intermediate directories that POSIX
                            // path resolution would traverse.
                            let target_path = crate::overlay::normalize_path(&target_path);
                            drop(nodes);
                            return self.fd_open_inner(
                                pid,
                                &target_path,
                                flags,
                                _mode,
                                symlink_depth + 1,
                            );
                        }
                    }
                }
                let effective_vfs_path = vfs_path
                    .as_deref()
                    .ok_or("Path outside workspace unexpectedly resolved in upper layer")?;

                // File exists in upper layer - open directly from backstore:
                // the upper's copy, or (below) the lower layer's object when
                // the upper has none.
                if let Some(backstore) = &self.backstore {
                    use std::os::unix::io::IntoRawFd;

                    // A backstore with no root on disk (InMemory) has no
                    // upper copy to open; an interpose core never has one,
                    // because `new_core_backstore` gives it a private on-disk
                    // upper. Refused rather than opened on the workspace
                    // path, which is the baseline (`AgentHarborFS.md` §
                    // Interpose Mode: Critical Requirements, "Read-only
                    // baseline").
                    if backstore.root_path().as_os_str().is_empty() {
                        return Err("Backstore has no on-disk upper to open".to_string());
                    }
                    let upper_path = backstore
                        .root_path()
                        .join(effective_vfs_path.strip_prefix("/").unwrap_or(effective_vfs_path));

                    let mut open_options = std::fs::OpenOptions::new();
                    open_options.read(read);
                    if write {
                        open_options.write(true);
                    }
                    if truncate {
                        open_options.truncate(true);
                    }
                    if append {
                        open_options.append(true);
                    }
                    // Don't set create here - file already exists

                    match open_options.open(&upper_path) {
                        Ok(file) => Ok(file.into_raw_fd() as i64),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            // The upper has no copy: the node is still the
                            // lower layer's object (a branch link or a
                            // copied-up node whose content was never
                            // opened). A read may be served from the lower
                            // copy; an open that may write is copied up
                            // into the upper first and served there, never
                            // from the workspace path, which is the
                            // baseline (`AgentHarborFS.md` § Interpose Mode:
                            // Critical Requirements, "Read-only baseline").
                            if !(write || truncate || append) {
                                return match open_options.open(path) {
                                    Ok(file) => Ok(file.into_raw_fd() as i64),
                                    Err(e2) => Err(format!(
                                        "Failed to open upper file: {} (lower: {})",
                                        e, e2
                                    )),
                                };
                            }
                            let lower_len = fs::metadata(path)
                                .map_err(|e2| {
                                    format!("Failed to open upper file: {} (lower: {})", e, e2)
                                })?
                                .len();
                            if let Some(parent) = upper_path.parent() {
                                make_dir_all(parent)
                                    .map_err(|e2| format!("Failed to create upper parent: {e2}"))?;
                            }
                            self.fd_open_copy_up(path, &upper_path, lower_len, true)
                                .map_err(|e2| format!("{e2:?}"))?;
                            match open_options.open(&upper_path) {
                                Ok(file) => Ok(file.into_raw_fd() as i64),
                                Err(e2) => Err(format!("Failed to open upper file: {}", e2)),
                            }
                        }
                        Err(e) => Err(format!("Failed to open upper file: {}", e)),
                    }
                } else {
                    Err("No backstore configured for interpose mode".to_string())
                }
            }
            Err(FsError::NotFound) => {
                // Check if file exists in lower layer
                // Use vfs_path for lower_fs operations since it expects VFS-relative paths
                if self.lower_fs.is_some() {
                    let vfs_path = vfs_path
                        .as_deref()
                        .ok_or("Path outside workspace unexpectedly resolved as not found")?;
                    // A whiteout is the upper layer's authoritative statement
                    // that this lower entry no longer exists. Treat it exactly
                    // like a failed lower probe so a plain open returns ENOENT
                    // while O_CREAT continues through the recreation branch.
                    // Reopening the stale host directory here makes callers such
                    // as GNU cp use it as an existing destination, after which
                    // mkdirat fails because the daemon's VFS correctly considers
                    // the whiteouted parent absent. The same holds below a
                    // name the branch took — a whited-out or opaque directory
                    // above this one — so the one check every route shares
                    // decides (`lower_stat_in_branch`).
                    let lower_result = if path_is_whiteout {
                        Err(FsError::NotFound)
                    } else {
                        self.lower_stat_in_branch(self.branch_for_process(&pid_struct), vfs_path)
                    };
                    match lower_result {
                        Ok(attrs) => {
                            // O_CREAT|O_EXCL: file must not already exist (even in lower layer)
                            if create && excl {
                                return Err("File exists".to_string());
                            }

                            if attrs.is_dir {
                                if write || truncate || append {
                                    return Err("Is a directory".to_string());
                                }

                                let lower_root = self
                                    .config
                                    .overlay
                                    .lower_root
                                    .as_ref()
                                    .ok_or("No lower root configured")?;
                                let lower_path =
                                    lower_root.join(vfs_path.strip_prefix("/").unwrap_or(vfs_path));

                                let mut open_options = std::fs::OpenOptions::new();
                                open_options.read(read);

                                return match open_options.open(&lower_path) {
                                    Ok(file) => {
                                        use std::os::unix::io::IntoRawFd;
                                        Ok(file.into_raw_fd() as i64)
                                    }
                                    Err(e) => Err(format!("Failed to open lower directory: {}", e)),
                                };
                            }

                            // Check if backstore supports native reflink
                            let backstore_supports_reflink =
                                if let Some(backstore) = &self.backstore {
                                    backstore.supports_native_reflink()
                                } else {
                                    false
                                };

                            // Large read-only lower files do not need copy-up. Open them
                            // directly and pass the descriptor to the shim so tools like Git
                            // can read pack files without inlining or duplicating them.
                            if attrs.len > self.config.interpose.max_copy_bytes
                                && !write
                                && !truncate
                                && !append
                            {
                                let lower_root = self
                                    .config
                                    .overlay
                                    .lower_root
                                    .as_ref()
                                    .ok_or("No lower root configured")?;
                                let lower_path =
                                    lower_root.join(vfs_path.strip_prefix("/").unwrap_or(vfs_path));

                                let mut open_options = std::fs::OpenOptions::new();
                                open_options.read(read);

                                return match open_options.open(&lower_path) {
                                    Ok(file) => {
                                        use std::os::unix::io::IntoRawFd;
                                        Ok(file.into_raw_fd() as i64)
                                    }
                                    Err(e) => Err(format!("Failed to open lower file: {}", e)),
                                };
                            }

                            // File exists in lower layer, check copy-up size limits.
                            if attrs.len > self.config.interpose.max_copy_bytes {
                                return Err("File too large for forwarding".to_string());
                            }

                            // Check policy requirements
                            if self.config.interpose.require_reflink && !backstore_supports_reflink
                            {
                                return Err("Reflink required but not supported".to_string());
                            }

                            // Create upper entry with copy-up
                            if let Some(backstore) = &self.backstore {
                                // Create the upper file path using vfs_path
                                let upper_path = backstore
                                    .root_path()
                                    .join(vfs_path.strip_prefix("/").unwrap_or(vfs_path));

                                // Ensure parent directories exist
                                if let Some(parent) = upper_path.parent() {
                                    if let Err(e) = std::fs::create_dir_all(parent) {
                                        return Err(format!(
                                            "Failed to create parent directories: {}",
                                            e
                                        ));
                                    }
                                }

                                // Get the lower file path using vfs_path
                                let lower_root = self
                                    .config
                                    .overlay
                                    .lower_root
                                    .as_ref()
                                    .ok_or("No lower root configured")?;
                                let lower_path =
                                    lower_root.join(vfs_path.strip_prefix("/").unwrap_or(vfs_path));

                                // Try reflink first, then copy
                                let copy_result = if backstore_supports_reflink {
                                    backstore.reflink(&lower_path, &upper_path)
                                } else {
                                    // Fallback to copy
                                    match std::fs::copy(&lower_path, &upper_path) {
                                        Ok(_) => Ok(()),
                                        Err(e) => Err(FsError::Io(e)),
                                    }
                                };

                                match copy_result {
                                    Ok(()) | Err(FsError::AlreadyExists) => {
                                        // Register the copied-up file in the VFS node tree so
                                        // subsequent resolve_path() calls find it in the upper
                                        // layer rather than re-copying from lower (which would
                                        // overwrite any writes made through the returned fd).
                                        // `AlreadyExists` is also success here: concurrent readers
                                        // can race to copy up the same lower file, and the loser
                                        // should open the upper file the winner materialized.
                                        if let Err(e) = self.register_lower_copyup_node(
                                            &pid_struct,
                                            path,
                                            vfs_path,
                                            &attrs,
                                        ) {
                                            warn!(
                                                ?vfs_path,
                                                ?e,
                                                "VFS node registration after fd_open copy-up failed"
                                            );
                                        }

                                        // Now open the upper file with proper flags
                                        use std::os::unix::io::IntoRawFd;

                                        let mut open_options = std::fs::OpenOptions::new();
                                        open_options.read(read);
                                        if write {
                                            open_options.write(true);
                                        }
                                        if truncate {
                                            open_options.truncate(true);
                                        }
                                        if append {
                                            open_options.append(true);
                                        }

                                        match open_options.open(&upper_path) {
                                            Ok(file) => Ok(file.into_raw_fd() as i64),
                                            Err(e) => {
                                                Err(format!("Failed to open upper file: {}", e))
                                            }
                                        }
                                    }
                                    Err(e) => Err(format!("Failed to copy-up file: {:?}", e)),
                                }
                            } else {
                                Err("No backstore configured for interpose mode".to_string())
                            }
                        }
                        Err(_) => {
                            // File not found in lower filesystem
                            if let Some(backstore) = &self.backstore {
                                let upper_path = if backstore.root_path().as_os_str().is_empty() {
                                    path.to_path_buf()
                                } else {
                                    backstore
                                        .root_path()
                                        .join(vfs_path.strip_prefix("/").unwrap_or(vfs_path))
                                };

                                if let Ok(metadata) = std::fs::symlink_metadata(&upper_path) {
                                    let attrs = Self::attributes_from_host_metadata(&metadata);
                                    if let Err(e) = self.register_fd_copyup_node(
                                        &pid_struct,
                                        path,
                                        vfs_path,
                                        &attrs,
                                    ) {
                                        return Err(format!(
                                            "Failed to register existing upper entry: {:?}",
                                            e
                                        ));
                                    }

                                    if attrs.is_dir {
                                        if write || truncate || append {
                                            return Err("Is a directory".to_string());
                                        }

                                        let mut open_options = std::fs::OpenOptions::new();
                                        open_options.read(read);
                                        return match open_options.open(&upper_path) {
                                            Ok(file) => {
                                                use std::os::unix::io::IntoRawFd;
                                                Ok(file.into_raw_fd() as i64)
                                            }
                                            Err(e) => Err(format!(
                                                "Failed to open upper directory: {}",
                                                e
                                            )),
                                        };
                                    }

                                    let mut open_options = std::fs::OpenOptions::new();
                                    open_options.read(read);
                                    if write {
                                        open_options.write(true);
                                    }
                                    if truncate {
                                        open_options.truncate(true);
                                    }
                                    if append {
                                        open_options.append(true);
                                    }

                                    return match open_options.open(&upper_path) {
                                        Ok(file) => {
                                            use std::os::unix::io::IntoRawFd;
                                            Ok(file.into_raw_fd() as i64)
                                        }
                                        Err(e) => Err(format!(
                                            "Failed to open existing upper entry: {}",
                                            e
                                        )),
                                    };
                                }
                            }

                            if create {
                                // Create a new file in the overlay
                                // Use vfs_path for file_name extraction, but use original path's parent
                                // for resolve_path since it expects host paths in interpose mode
                                let parent_host_path = path.parent().unwrap_or(Path::new("/"));
                                let file_name = vfs_path.file_name().ok_or("Invalid file name")?;

                                // Resolve parent directory using original host path.
                                // If the parent exists only on the lower layer (e.g.
                                // `nim-bootstrap/bin/` pre-exists on the workspace but
                                // no in-session op has touched it yet), `resolve_path`
                                // returns `NotFound` because the upper-VFS tree is
                                // populated lazily. Without recovery the create here
                                // fails with `Parent directory does not exist`, the
                                // shim propagates ENOENT, and the toolchain — gcc/ld
                                // writing `../bin/nim` after the csources build is
                                // the bench-nim canonical case — sees the open fail.
                                // Materialise the parent from lower via
                                // `register_fd_copyup_node` (which recurses up the
                                // chain) and retry.
                                //
                                // A parent that exists in neither the branch nor
                                // the lower layer is `ENOENT`, as `open(O_CREAT)`
                                // answers on every file system and over every
                                // other transport. It is never created on the
                                // workspace, which is the baseline
                                // (`AgentHarborFS.md` § Interpose Mode: Critical
                                // Requirements, "Read-only baseline").
                                let parent_node_id = match self
                                    .resolve_path(&pid_struct, parent_host_path)
                                {
                                    Ok((id, _)) => id,
                                    Err(FsError::NotFound) => {
                                        let parent_vfs = vfs_path
                                            .parent()
                                            .ok_or("Cannot derive parent for create path")?;
                                        let materialised = self
                                            .lower_stat_in_branch(
                                                self.branch_for_process(&pid_struct),
                                                parent_vfs,
                                            )
                                            .ok()
                                            .filter(|attrs| attrs.is_dir);
                                        let Some(parent_attrs) = materialised else {
                                            return Err(
                                                "Parent directory does not exist".to_string()
                                            );
                                        };
                                        if let Err(e) = self.register_lower_copyup_node(
                                            &pid_struct,
                                            parent_host_path,
                                            parent_vfs,
                                            &parent_attrs,
                                        ) {
                                            return Err(format!(
                                                "Failed to materialise parent {} from lower: {:?}",
                                                parent_host_path.display(),
                                                e
                                            ));
                                        }
                                        match self.resolve_path(&pid_struct, parent_host_path) {
                                            Ok((id, _)) => id,
                                            Err(e) => {
                                                return Err(format!(
                                                    "Parent still unresolvable after materialising from lower: {:?}",
                                                    e
                                                ));
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        return Err(format!("Failed to resolve parent: {:?}", e));
                                    }
                                };

                                // Check parent directory write permission for O_CREAT
                                if self.config.security.enforce_posix_permissions {
                                    if let Some(user) = self.user_for_process(&pid_struct) {
                                        let nodes = self.nodes.lock().unwrap();
                                        if let Some(parent_node) =
                                            nodes.get(nscope, &parent_node_id)
                                        {
                                            if !self.allowed_for_user(
                                                parent_node,
                                                &user,
                                                false,
                                                true,
                                                true,
                                            ) {
                                                return Err(format!(
                                                    "O_CREAT in parent directory: {:?}",
                                                    FsError::AccessDenied
                                                ));
                                            }
                                        }
                                    }
                                }

                                // Create the file node
                                let file_node_id = self.allocate_node_id();
                                let (now_sec, now_nsec) = Self::current_time_components();

                                // Use the creating process's identity for ownership
                                let (file_uid, file_gid) =
                                    if let Some(user) = self.user_for_process(&pid_struct) {
                                        (user.uid, user.gid)
                                    } else {
                                        (
                                            self.config.security.default_uid,
                                            self.config.security.default_gid,
                                        )
                                    };

                                // Honour the caller-supplied creation mode (open(2)'s
                                // `mode_t` argument, passed to `fd_open` as `_mode`).
                                // Falling back to 0o644 was masking the executable bit
                                // that gcc/ld passes when writing a binary, so the
                                // bench-nim script's `[ -x bin/nim ]` check would
                                // fail even when ld had successfully produced an
                                // ELF executable.
                                let create_mode = if _mode == 0 { 0o644 } else { _mode & 0o7777 };
                                let file_node = Node {
                                    id: file_node_id,
                                    kind: NodeKind::File {
                                        streams: HashMap::new(),
                                    },
                                    times: FileTimes {
                                        atime: now_sec,
                                        atime_nsec: now_nsec,
                                        mtime: now_sec,
                                        mtime_nsec: now_nsec,
                                        ctime: now_sec,
                                        ctime_nsec: now_nsec,
                                        birthtime: now_sec,
                                        birthtime_nsec: now_nsec,
                                    },
                                    mode: create_mode,
                                    uid: file_uid,
                                    gid: file_gid,
                                    special_kind: None,
                                    xattrs: HashMap::new(),
                                    acls: HashMap::new(),
                                    flags: 0,
                                    nlink: 1,
                                    stable_ino: None,
                                    host_identity: None,
                                    #[cfg(unix)]
                                    passthrough_fd: None,
                                };

                                // Add to nodes
                                self.nodes.lock().unwrap().insert(nscope, file_node_id, file_node);

                                // Add to parent directory
                                {
                                    let mut nodes = self.nodes.lock().unwrap();
                                    if let Some(parent_node) =
                                        nodes.get_mut(nscope, &parent_node_id)
                                    {
                                        if let NodeKind::Directory { children } =
                                            &mut parent_node.kind
                                        {
                                            crate::casefold::insert(
                                                children,
                                                file_name.to_string_lossy().to_string(),
                                                file_node_id,
                                                self.case_sensitivity(),
                                            );
                                        } else {
                                            return Err("Parent is not a directory".to_string());
                                        }
                                    } else {
                                        return Err("Parent node not found".to_string());
                                    }
                                }

                                // Spec: AgentHarborFS.md §"Kernel-Backstore Proxy"
                                // and §"Interpose Mode Critical Requirements"
                                // are explicit — new file writes go to the
                                // backstore upper layer; the backstore path
                                // is never visible to applications.
                                // Application-visible kernel paths come
                                // from the sandbox's bind-mount of
                                // backstore_root over the workspace path
                                // (see crates/ah-cli/src/sandbox.rs and
                                // crates/sandbox-core/src/process/mod.rs
                                // mount_agentharborfs_overlay).  Writing the
                                // create to the workspace path directly
                                // breaks that isolation: the daemon runs
                                // outside the sandbox's mount namespace,
                                // so `open(workspace_path)` lands the file
                                // on the host workspace, leaking past the
                                // sandbox.  This is the regression
                                // exercised by
                                // `linux_sandbox_agentharborfs_interpose_does_not_leak_writes`.
                                if let Some(backstore) = &self.backstore {
                                    use std::os::unix::io::IntoRawFd;

                                    // For HostFs backstores `root_path()` returns the
                                    // upper-layer host root and the create goes there
                                    // (kernel-invisible on the host; visible inside
                                    // the sandbox via the bind-mount of
                                    // backstore_root over the workspace path — see
                                    // `linux_sandbox_agentharborfs_interpose_does_not_leak_writes`).
                                    //
                                    // A backstore with no root on disk (InMemory)
                                    // has no host path to receive the create; an
                                    // interpose core never has one, because
                                    // `new_core_backstore` gives it a private
                                    // on-disk upper. The create is refused rather
                                    // than made on the workspace path, which is
                                    // the baseline (`AgentHarborFS.md` §
                                    // Interpose Mode: Critical Requirements,
                                    // "Read-only baseline").
                                    if backstore.root_path().as_os_str().is_empty() {
                                        return Err(
                                            "Backstore has no on-disk upper for the create"
                                                .to_string(),
                                        );
                                    }
                                    let upper_path = backstore
                                        .root_path()
                                        .join(vfs_path.strip_prefix("/").unwrap_or(vfs_path));

                                    if let Some(parent) = upper_path.parent() {
                                        if let Err(e) = std::fs::create_dir_all(parent) {
                                            return Err(format!(
                                                "Failed to create parent directories: {}",
                                                e
                                            ));
                                        }
                                    }

                                    let mut open_options = std::fs::OpenOptions::new();
                                    open_options.read(read);
                                    open_options.create(true);
                                    if write {
                                        open_options.write(true);
                                    }
                                    if truncate {
                                        open_options.truncate(true);
                                    }
                                    if append {
                                        open_options.append(true);
                                    }

                                    let file = match open_options.open(&upper_path) {
                                        Ok(f) => f,
                                        Err(e) => {
                                            return Err(format!(
                                                "Failed to create new file: {}",
                                                e
                                            ));
                                        }
                                    };

                                    // Set the requested creation mode on the
                                    // backstore file so subsequent
                                    // kernel-level access(X_OK) and exec see
                                    // the right bits through the sandbox
                                    // bind-mount.
                                    {
                                        use std::os::unix::fs::PermissionsExt;
                                        let _ = std::fs::set_permissions(
                                            &upper_path,
                                            std::fs::Permissions::from_mode(create_mode & 0o7777),
                                        );
                                    }

                                    // Chown the on-disk backstore file to the
                                    // caller's identity.  The daemon runs as
                                    // root, so an unqualified create yields a
                                    // root-owned file that sandboxed
                                    // processes (running as the host user)
                                    // can't write to.  git's append-style
                                    // updates (e.g. `.git/logs/HEAD`,
                                    // `.git/index`) open with
                                    // O_APPEND|O_WRONLY and the very first
                                    // `write()` returns EACCES against a
                                    // root-owned 0644 file.  Idempotent —
                                    // chown to (uid, uid) when the daemon
                                    // and caller are the same UID is a
                                    // no-op.
                                    if let Ok(c_path) = std::ffi::CString::new(
                                        upper_path.as_os_str().as_encoded_bytes(),
                                    ) {
                                        unsafe {
                                            libc::chown(
                                                c_path.as_ptr(),
                                                file_uid as libc::uid_t,
                                                file_gid as libc::gid_t,
                                            );
                                        }
                                    }

                                    // Clear any whiteout so the new file is visible
                                    self.clear_whiteout(&pid_struct, vfs_path);

                                    // Milestone 2 (2026-06-01): open the SAME
                                    // backstore upper path a SECOND time and
                                    // stash the fd as a `MetadataOnlyFd` on
                                    // the upper VFS node.  The two opens
                                    // produce independent kernel OFDs that
                                    // point at the same inode — so the
                                    // daemon's stat path can answer with
                                    // `fstat(2)` on its cached fd (seeing
                                    // any writes the caller makes through
                                    // the shipped fd) without sharing the
                                    // caller's file offset.  See
                                    // `MetadataOnlyFd` doc for the
                                    // safety/invariant discussion.
                                    let cached: Option<
                                        std::sync::Arc<crate::types::MetadataOnlyFd>,
                                    > = unsafe {
                                        let c_path = std::ffi::CString::new(
                                            upper_path.as_os_str().as_encoded_bytes(),
                                        );
                                        match c_path {
                                            Ok(c) => {
                                                let raw = libc::open(
                                                    c.as_ptr(),
                                                    libc::O_RDONLY | libc::O_CLOEXEC,
                                                );
                                                if raw < 0 {
                                                    None
                                                } else {
                                                    Some(std::sync::Arc::new(
                                                        crate::types::MetadataOnlyFd::from_raw_fd(
                                                            raw,
                                                        ),
                                                    ))
                                                }
                                            }
                                            Err(_) => None,
                                        }
                                    };
                                    if let Some(arc) = cached {
                                        let mut nodes = self.nodes.lock().unwrap();
                                        if let Some(node) = nodes.get_mut(nscope, &file_node_id) {
                                            node.passthrough_fd = Some(arc);
                                        }
                                    }

                                    Ok(file.into_raw_fd() as i64)
                                } else {
                                    Err("No backstore configured for interpose mode".to_string())
                                }
                            } else {
                                Err("File not found in lower filesystem".to_string())
                            }
                        }
                    }
                } else {
                    Err("Overlay mode not enabled".to_string())
                }
            }
            Err(FsError::PathOutsideWorkspace) => {
                // Path is outside the workspace - handle according to path category
                let branch_id = self.branch_for_process(&PID::new(pid));
                let category = self.classify_path(branch_id, path);

                match category {
                    PathCategory::Blacklisted => {
                        Err("Access denied: path is blacklisted".to_string())
                    }
                    PathCategory::ReadOnlyPassthrough => {
                        // Read-only passthrough: open directly from host filesystem
                        if write {
                            Err(
                                "Read-only filesystem: cannot write to path outside workspace"
                                    .to_string(),
                            )
                        } else {
                            // Open the file directly from the host filesystem
                            match std::fs::File::open(path) {
                                Ok(file) => {
                                    use std::os::unix::io::IntoRawFd;
                                    Ok(file.into_raw_fd() as i64)
                                }
                                Err(e) => Err(format!("Failed to open host file: {}", e)),
                            }
                        }
                    }
                    PathCategory::WritableCarveout => {
                        // Writable carve-out: open directly from host filesystem (allow writes).
                        //
                        // Carry the full open-mode set so semantics like O_TRUNC, O_APPEND, and
                        // O_EXCL match what the caller's libc open() would have done; without
                        // them, e.g. an O_TRUNC write would leave trailing bytes from the
                        // previous contents in place and silently corrupt overlay-style
                        // workloads in /var/folders or /tmp.
                        //
                        // Additional wrinkle: the daemon runs as root, but the kernel's
                        // `fs.protected_regular=1` hardening (enabled by default on
                        // most distros, including NixOS) blocks root from opening a
                        // file in a sticky directory like `/tmp` if it's owned by
                        // another user and the open carries `O_CREAT` without
                        // `O_EXCL`. cc1's flow (gcc → mkstemps in libc internal
                        // __openat creates `/tmp/ccXXXXXX.s` as uid 1000, then `as`
                        // re-opens with `O_WRONLY|O_CREAT|O_TRUNC`) hits exactly
                        // this case and surfaces as EACCES from the kernel,
                        // breaking essentially any toolchain that uses temp files.
                        // Detect the file's existence and only set `create(true)`
                        // when we actually need to create it.
                        let file_exists = path.exists();
                        let mut open_options = std::fs::OpenOptions::new();
                        open_options.read(read);
                        if write {
                            open_options.write(true);
                        }
                        if truncate {
                            open_options.truncate(true);
                        }
                        if append {
                            open_options.append(true);
                        }
                        if create {
                            if excl {
                                open_options.create_new(true);
                            } else if !file_exists {
                                open_options.create(true);
                            }
                            // else: file_exists && create && !excl — skip
                            // create() to dodge protected_regular; the file is
                            // already there to open.
                        }

                        match open_options.open(path) {
                            Ok(file) => {
                                use std::os::unix::io::IntoRawFd;

                                // When WE just created this carve-out file,
                                // chown it to the caller's identity.  The
                                // daemon runs as root, so an unqualified
                                // create yields a root-owned file that the
                                // sandboxed process (running as the host
                                // user) can neither rewrite nor unlink —
                                // `rm` of such a file fails with EPERM even
                                // when the parent directory is writable.
                                // This mirrors the workspace-branch chown
                                // above (see "Chown the on-disk backstore
                                // file to the caller's identity").  Only the
                                // create case is chowned: a pre-existing
                                // host file under a carve-out keeps its real
                                // owner so we never silently re-own files the
                                // caller doesn't own.  Idempotent when the
                                // daemon and caller share a UID.
                                if create && !file_exists {
                                    if let Some(user) = self.user_for_process(&PID::new(pid)) {
                                        if let Ok(c_path) = std::ffi::CString::new(
                                            path.as_os_str().as_encoded_bytes(),
                                        ) {
                                            unsafe {
                                                libc::chown(
                                                    c_path.as_ptr(),
                                                    user.uid as libc::uid_t,
                                                    user.gid as libc::gid_t,
                                                );
                                            }
                                        }
                                    }
                                }

                                Ok(file.into_raw_fd() as i64)
                            }
                            Err(e) => Err(format!("Failed to open carve-out file: {}", e)),
                        }
                    }
                    PathCategory::OverlayBackedCache => {
                        // Spec §5.2 row 2: reads come from the host cache
                        // (upper checked first, then host), writes copy-up
                        // into the session upper (backstore) so the host
                        // cache is never mutated.  We don't have a full
                        // per-branch backstore-path resolver for arbitrary
                        // outside-workspace paths in the Unix interpose
                        // flow yet (the WinFsp adapter is the primary
                        // consumer of overlay-backed caches — see M3/M4
                        // of the Windows-Sandbox-Path-Class-Enforcement
                        // campaign).  Route through the backstore-rooted
                        // upper if one is configured; otherwise fall
                        // through to a host-read for non-write intents so
                        // pre-existing cache files remain visible.
                        if let Some(backstore) = &self.backstore {
                            let upper_path = if backstore.root_path().as_os_str().is_empty() {
                                path.to_path_buf()
                            } else {
                                let rel = path
                                    .strip_prefix(std::path::MAIN_SEPARATOR_STR)
                                    .unwrap_or(path);
                                backstore.root_path().join(rel)
                            };
                            if let Some(parent) = upper_path.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            let upper_exists = upper_path.exists();
                            if write {
                                let mut open_options = std::fs::OpenOptions::new();
                                open_options.read(read).write(true);
                                if truncate {
                                    open_options.truncate(true);
                                }
                                if append {
                                    open_options.append(true);
                                }
                                // Copy-up: seed the upper with host contents
                                // on first write so the caller observes the
                                // pre-existing cache data at offset 0
                                // instead of a fresh empty file.
                                if !upper_exists && !truncate && !excl {
                                    if let Ok(bytes) = std::fs::read(path) {
                                        let _ = std::fs::write(&upper_path, &bytes);
                                    }
                                }
                                if create {
                                    if excl {
                                        open_options.create_new(true);
                                    } else if !upper_path.exists() {
                                        open_options.create(true);
                                    }
                                }
                                match open_options.open(&upper_path) {
                                    Ok(file) => {
                                        use std::os::unix::io::IntoRawFd;
                                        Ok(file.into_raw_fd() as i64)
                                    }
                                    Err(e) => Err(format!(
                                        "Failed to open overlay-backed cache upper: {}",
                                        e
                                    )),
                                }
                            } else {
                                // Read-only intent: prefer session upper if
                                // present, else fall through to host.
                                let read_path = if upper_exists {
                                    upper_path
                                } else {
                                    path.to_path_buf()
                                };
                                match std::fs::File::open(&read_path) {
                                    Ok(file) => {
                                        use std::os::unix::io::IntoRawFd;
                                        Ok(file.into_raw_fd() as i64)
                                    }
                                    Err(e) => Err(format!(
                                        "Failed to open overlay-backed cache read: {}",
                                        e
                                    )),
                                }
                            }
                        } else {
                            Err("No backstore configured for overlay-backed cache".to_string())
                        }
                    }
                    PathCategory::Workspace => {
                        // This shouldn't happen since PathOutsideWorkspace was returned
                        Err("Unexpected workspace path in outside-workspace handler".to_string())
                    }
                }
            }
            Err(err) => Err(format!("Failed to resolve upper file: {:?}", err)),
        }
    }

    /// Opens a file for FD forwarding - stub for non-Unix platforms.
    #[cfg(not(unix))]
    pub fn fd_open(&self, _pid: u32, _path: &Path, _flags: u32, _mode: u32) -> Result<i64, String> {
        Err("FD forwarding is only supported on Unix platforms".to_string())
    }

    /// Windows-specific FD-forwarding path resolver.
    ///
    /// Resolves an absolute host path into the absolute backstore path that the
    /// AgentHarborFS daemon should open with `CreateFileW` for FD forwarding.  This
    /// is the platform-agnostic counterpart to `fd_open` for the Windows shim
    /// flow described in `Windows-FS-Hooks.md`: the daemon opens the
    /// backstore file natively and then `DuplicateHandle`s the result into
    /// the requesting process, so this resolver only needs to surface the
    /// backstore *path* — not an open fd.
    ///
    /// Side effects:
    ///   * Enforces `PathPolicyConfig.blacklisted_paths`: blacklisted paths
    ///     return `FsError::AccessDenied` regardless of intent.
    ///   * For workspace paths opened with write intent, eagerly upperizes
    ///     the file (per AgentHarborFS.md:28).  If no upper entry exists yet, the
    ///     file is copied from the lower layer into the backstore (subject
    ///     to `interpose.max_copy_bytes`); if an upper entry already exists
    ///     but its content is shared via CoW with another branch, the
    ///     shared content is cloned.  Parent directories under the
    ///     backstore root are created on demand.
    ///   * Returns the absolute backstore path the daemon should open.  The
    ///     `O_CREAT`/`O_EXCL` flags are honored to the extent that an
    ///     already-existing upper entry with `O_EXCL` returns
    ///     `FsError::AlreadyExists`.
    ///
    /// This method is intentionally NOT cross-platform: it returns a host
    /// path that only makes sense to consume with native Windows file APIs
    /// (`CreateFileW` plus `DuplicateHandle`).  The Unix shim uses
    /// `fd_open` (above) which returns an actual fd because Unix can ship
    /// the fd to the client via `SCM_RIGHTS`.
    /// Materialize `upper_path` from `lower_path` for an interpose-mode
    /// `fd_open`, following the copy-up ladder specified in
    /// `specs/AgentHarborFS/AgentHarborFS-Core.md`
    /// § "Interpose / FD forwarding control-plane":
    ///
    /// > On first interposed open of a path—even if `O_RDONLY`—AgentHarborFS
    /// > creates an upper entry via:
    /// > - **reflink/clone** (O(metadata) cost) when supported by the
    /// >   backstore filesystem
    /// > - **bounded copy** (up to `interpose-max-copy-bytes`) when reflink
    /// >   unavailable but file size ≤ threshold
    /// > - **decline forwarding** with `FORWARDING_UNAVAILABLE` when size
    /// >   exceeds threshold and no reflink available
    ///
    /// Three properties of that ladder are load-bearing and easy to get
    /// wrong, so they are spelled out here:
    ///
    /// 1. **Clone is tried first and is size-independent.** Its cost is
    ///    O(metadata), so `max_copy_bytes` — a bound on how many *bytes*
    ///    we are willing to copy — must not gate it. A 10 GiB file on a
    ///    clone-capable backstore forwards fine.
    /// 2. **A clone refusal is not an error.** `ReflinkError::Unsupported`
    ///    (wrong filesystem) and `NotEligible` (right filesystem, wrong
    ///    files — cross-volume, ref-count cap, integrity-stream mismatch)
    ///    both mean "take the next rung". Only `ReflinkError::Io` is a
    ///    real failure.
    /// 3. **The decline is a distinct outcome**, not `Unsupported`. See
    ///    [`FsError::ForwardingUnavailable`]: the shim is expected to
    ///    fall back to the mounted volume for that one file (T8), which
    ///    it cannot do if the decline arrives as `EIO`.
    ///
    /// `interpose.require_reflink` is honoured the same way the Unix
    /// `fd_open` ladder honours it (see the `require_reflink` check in
    /// `fd_open_inner`): when set, a backstore that cannot clone declines
    /// rather than silently paying O(bytes) — the "Forwarding Declined
    /// (Policy)" case.
    /// Test accessor for the backstore's clone capability, so a test can
    /// assert the precondition it thinks it set up rather than assume it.
    /// The harness points `TMPDIR` at the workspace volume, which on a
    /// ReFS Dev Drive silently makes a `tempdir()` backstore
    /// clone-capable — an ablation that assumed otherwise would test the
    /// wrong thing and still pass.
    #[doc(hidden)]
    pub fn backstore_supports_native_reflink_for_tests(&self) -> bool {
        self.backstore.as_ref().map(|b| b.supports_native_reflink()).unwrap_or(false)
    }

    /// Copy `lower_path` up to `upper_path` for a forwarded open: a clone
    /// when the backstore can make one, else a byte copy bounded by
    /// `interpose.max_copy_bytes` (`FORWARDING_UNAVAILABLE` past it).
    ///
    /// `may_decline` is false for a copy-up no fallback can replace — an
    /// overlay-backed cache object (§ 5.2 row 2), which the mounted volume
    /// does not serve for writing (`passthrough_write_allowed` in the WinFsp
    /// adapter): the copy is then made whatever its size, because declining
    /// would turn the caller's open into a failure the host never reports.
    fn fd_open_copy_up(
        &self,
        lower_path: &Path,
        upper_path: &Path,
        lower_len: u64,
        may_decline: bool,
    ) -> Result<(), FsError> {
        let backstore = self.backstore.as_ref().ok_or(FsError::Unsupported)?;
        // One cached probe per backstore root over the process lifetime;
        // see `crate::reflink::supports_reflink_cached`.
        let can_clone = backstore.supports_native_reflink();

        if can_clone {
            match crate::reflink::try_reflink(lower_path, upper_path) {
                Ok(()) => {
                    crate::copy_up_stats::record_reflink();
                    debug!(
                        lower = ?lower_path,
                        upper = ?upper_path,
                        len = lower_len,
                        "fd_open copy-up: cloned (reflink)"
                    );
                    return Ok(());
                }
                Err(crate::reflink::ReflinkError::Io(e)) => return Err(FsError::Io(e)),
                Err(e) => {
                    // Rung 1 declined for this pair; fall through to the
                    // bounded copy.  Logged because "the backstore says it
                    // supports cloning but this file would not clone" is
                    // the interesting diagnostic — a silent fall-through
                    // here is how a whole-workload copy regression hides.
                    debug!(
                        lower = ?lower_path,
                        upper = ?upper_path,
                        reason = ?e,
                        "fd_open copy-up: clone-capable backstore refused this pair; \
                         falling back to bounded copy"
                    );
                }
            }
        } else if may_decline && self.config.interpose.require_reflink {
            // Forwarding Declined (Policy): the operator asked for
            // O(metadata) copy-up only.
            debug!(
                lower = ?lower_path,
                "fd_open copy-up: declining — require_reflink is set and the \
                 backstore cannot clone"
            );
            return Err(FsError::ForwardingUnavailable);
        }

        if may_decline && lower_len > self.config.interpose.max_copy_bytes {
            debug!(
                lower = ?lower_path,
                len = lower_len,
                max_copy_bytes = self.config.interpose.max_copy_bytes,
                clone_capable = can_clone,
                "fd_open copy-up: declining with FORWARDING_UNAVAILABLE — over \
                 max_copy_bytes and no clone available"
            );
            return Err(FsError::ForwardingUnavailable);
        }

        std::fs::copy(lower_path, upper_path).map_err(FsError::Io)?;
        crate::copy_up_stats::record_byte_copy();
        Ok(())
    }

    pub fn fd_open_windows_resolve(
        &self,
        pid: u32,
        path: &Path,
        flags: u32,
    ) -> Result<PathBuf, FsError> {
        self.fd_open_windows_resolve_target(pid, path, flags).map(|target| target.path)
    }

    /// The session copy of the overlay-backed cache object `path` (§ 5.2
    /// row 2): the same path under the backstore root, without its drive or
    /// UNC prefix.
    ///
    /// `Path::join` with an absolute right-hand side REPLACES the left-hand
    /// side, and on Windows `C:\…` has no leading separator to strip, so the
    /// prefix and root are dropped component by component: a naive
    /// `backstore.join(path)` names the host object itself, and a write
    /// through it would land in the host cache — the leak § 5.2 row 2
    /// forbids.
    fn overlay_cache_upper_path(&self, path: &Path) -> Result<PathBuf, FsError> {
        let backstore = self.backstore.as_ref().ok_or(FsError::Unsupported)?;
        if backstore.root_path().as_os_str().is_empty() {
            return Ok(path.to_path_buf());
        }
        let mut rel = PathBuf::new();
        for comp in path.components() {
            match comp {
                std::path::Component::Prefix(_)
                | std::path::Component::RootDir
                | std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    rel.pop();
                }
                std::path::Component::Normal(name) => rel.push(name),
            }
        }
        Ok(backstore.root_path().join(rel))
    }

    /// [`Self::fd_open_windows_resolve_target`] for an overlay-backed cache
    /// object (§ 5.2 row 2: "Read existing host data at same path; writes
    /// copy-up into session upper; discarded at teardown").
    ///
    /// The cache is an overlay of two layers, as the workspace is: the
    /// object an open names is its session copy when there is one, and
    /// otherwise the host cache's. The open is honoured as on the host
    /// (`Local-Sandboxing-on-Windows.md` § 1.2; the dispositions of
    /// <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>
    /// and
    /// <https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile>):
    ///
    /// * an exclusive create (`O_CREAT | O_EXCL`: `CREATE_NEW`,
    ///   `FILE_CREATE`) of an object either layer has fails `AlreadyExists`,
    ///   and of a missing one makes it in the session;
    /// * an open without `O_CREAT` of a missing object fails `NotFound`;
    /// * an open that may change the object — write access, `O_CREAT`,
    ///   `O_TRUNC`, `O_APPEND` — of one only the host cache has is served on
    ///   a session copy holding the host content, which the daemon's own
    ///   open then truncates if, and only if, the open asked for that;
    /// * any other open is served from the layer that has the object.
    ///
    /// A file or directory the open makes gets the attributes it names, as
    /// in the workspace. Returns the path the daemon opens and whether the
    /// open made the object ([`WindowsOpenTarget::created`]). Every path that can be
    /// opened to change or create something is in the session: the daemon
    /// never opens a host object of the cache with such a disposition.
    fn fd_open_windows_overlay_cache(
        &self,
        path: &Path,
        flags: u32,
        attributes: u32,
        new_file: NewFile,
    ) -> Result<(PathBuf, Option<bool>), FsError> {
        let write = (flags & (platform::O_WRONLY | platform::O_RDWR)) != 0;
        let create = (flags & platform::O_CREAT) != 0;
        let excl = (flags & platform::O_EXCL) != 0;
        let may_change = write || create || (flags & (platform::O_TRUNC | platform::O_APPEND)) != 0;
        let want_dir = (flags & platform::O_DIRECTORY) != 0;

        let upper_path = self.overlay_cache_upper_path(path)?;
        let in_session = std::fs::symlink_metadata(&upper_path).is_ok();
        let on_host = if in_session {
            None
        } else {
            std::fs::metadata(path).ok()
        };
        let ensure_parent = |target: &Path| -> Result<(), FsError> {
            match target.parent() {
                Some(parent) => std::fs::create_dir_all(parent).map_err(FsError::Io),
                None => Ok(()),
            }
        };

        if !in_session && on_host.is_none() {
            // Neither layer has it.
            if !create {
                return Err(FsError::NotFound);
            }
            ensure_parent(&upper_path)?;
            if !want_dir && new_file == NewFile::CallersOpen {
                // The caller's own open makes it (`NewFile`).
                return Ok((upper_path, Some(true)));
            }
            let made = if want_dir {
                std::fs::create_dir(&upper_path)
            } else {
                StdOpenOptions::new().write(true).create_new(true).open(&upper_path).map(drop)
            };
            return match made {
                Ok(()) => {
                    // The attributes the open named, as a workspace create
                    // gives them (`give_new_object_attributes`).
                    Self::give_new_object_attributes(&upper_path, attributes, want_dir);
                    Ok((upper_path, Some(true)))
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(FsError::AlreadyExists),
                Err(e) => Err(FsError::Io(e)),
            };
        }
        if create && excl {
            return Err(FsError::AlreadyExists);
        }
        let Some(host) = on_host else {
            // The session has it.
            return Ok((upper_path, Some(false)));
        };

        // Only the host cache has it.
        if !may_change {
            return Ok((path.to_path_buf(), Some(false)));
        }
        ensure_parent(&upper_path)?;
        if host.is_dir() {
            std::fs::create_dir_all(&upper_path).map_err(FsError::Io)?;
        } else {
            // The host content, whatever its size: no fallback serves an
            // overlay-cache write (see `fd_open_copy_up`).
            self.fd_open_copy_up(path, &upper_path, host.len(), false)?;
        }
        Ok((upper_path, Some(false)))
    }

    /// [`Self::fd_open_windows_resolve`], also reporting whether the open
    /// named a link node itself (Windows-Sandbox-Transparency M2).
    ///
    /// Links of the branch along `path` are followed first — the final
    /// component too, unless `flags` carries `O_NOFOLLOW` (the shim's
    /// spelling of `FILE_FLAG_OPEN_REPARSE_POINT`) — and the path they lead
    /// to is what gets classified (§ 5.2) and opened: a workspace target is
    /// served from the branch, a blacklisted one is denied, a read-only
    /// passthrough one is read from the host and never written.  An
    /// `O_NOFOLLOW` open of a link is served on an empty placeholder of the
    /// link's type in the backstore, and [`WindowsOpenTarget::reparse_tag`]
    /// tells the shim to report the handle as that link.
    pub fn fd_open_windows_resolve_target(
        &self,
        pid: u32,
        path: &Path,
        flags: u32,
    ) -> Result<WindowsOpenTarget, FsError> {
        self.fd_open_windows_resolve_target_with_attributes(pid, path, flags, 0)
    }

    /// [`Self::fd_open_windows_resolve_target`] for an open that names
    /// `FILE_ATTRIBUTE_*` bits (`NtCreateFile`'s `FileAttributes`): a
    /// workspace object the open creates is created with them, as the host
    /// creates one — the settable ones, a new file archive too
    /// (`Local-Sandboxing-on-Windows.md` § 1.2). `0` names none. An existing
    /// object's attributes are not the resolver's business: the open of its
    /// copy applies them as the host's file system does.
    pub fn fd_open_windows_resolve_target_with_attributes(
        &self,
        pid: u32,
        path: &Path,
        flags: u32,
        attributes: u32,
    ) -> Result<WindowsOpenTarget, FsError> {
        self.fd_open_windows_resolve_target_for(pid, path, flags, attributes, NewFile::Here)
    }

    /// [`Self::fd_open_windows_resolve_target_with_attributes`] for a caller
    /// that opens the target itself and hands that open to the program — the
    /// daemon: a FILE the open creates is left for that open to make
    /// ([`WindowsOpenTarget::create_pending`]), so the file is made by the
    /// handle the program writes through, as on the host.
    ///
    /// A file system lays out and lists a file written through the handle
    /// that created it differently from one created, closed and opened
    /// again. Measured 2026-10-10 on ReFS (`D:`): 4 bytes written through the
    /// creating handle report an allocation size of 1024, listed at once;
    /// through a reopen of a file created and closed, 4, listed 0 until a
    /// handle on it closes (on NTFS 8, listed 0, either way). The session
    /// made every new file with an open of its own and closed it, so a file
    /// a program created reported 4 / 4 on ReFS where the host reports
    /// 4 / 1024 (`Local-Sandboxing-on-Windows.md` § 5.8 "File size and
    /// times"; agent-harbor-pm
    /// `issues/2026-10-10-a-file-the-session-creates-is-made-by-an-open-the-program-does-not-hold.md`).
    pub fn fd_open_windows_resolve_target_for_open(
        &self,
        pid: u32,
        path: &Path,
        flags: u32,
        attributes: u32,
    ) -> Result<WindowsOpenTarget, FsError> {
        self.fd_open_windows_resolve_target_for(pid, path, flags, attributes, NewFile::CallersOpen)
    }

    fn fd_open_windows_resolve_target_for(
        &self,
        pid: u32,
        path: &Path,
        flags: u32,
        attributes: u32,
        new_file: NewFile,
    ) -> Result<WindowsOpenTarget, FsError> {
        let branch_id = self.branch_for_process(&PID::new(pid));
        let follow_final = (flags & platform::O_NOFOLLOW) == 0;
        let (expanded, hops) = self.expand_branch_links_counted(branch_id, path, follow_final)?;
        let (backstore_path, created) = self
            .fd_open_windows_resolve_expanded(pid, &expanded, flags, hops, attributes, new_file)?;
        // Only a new FILE is left to the caller; a directory is made here.
        let create_pending = new_file == NewFile::CallersOpen
            && created == Some(true)
            && (flags & platform::O_DIRECTORY) == 0;
        let reparse_tag = if follow_final {
            0
        } else {
            let user = self.user_for_process(&PID::new(pid));
            match self.resolve_path_impl(branch_id, &expanded, user) {
                Ok((node_id, _)) => {
                    match self.nodes.lock().unwrap().get(branch_id, &node_id).map(|n| &n.kind) {
                        Some(NodeKind::Symlink { kind, .. }) => kind.reparse_tag(),
                        _ => 0,
                    }
                }
                Err(_) => 0,
            }
        };
        // Taken after the open's copy-up, which a workspace object's
        // identity survives (`register_lower_copyup_node`).
        let file_index = self
            .workspace_object_identity(branch_id, &PID::new(pid), &expanded)
            .map_or(0, ObjectIdentity::file_index);
        Ok(WindowsOpenTarget {
            path: backstore_path,
            reparse_tag,
            file_index,
            created,
            create_pending,
        })
    }

    /// The identity of the workspace object `path` names in `branch`
    /// ([`Self::object_identity_in_branch`]), `path` as an interposed process
    /// names it (a host path in the workspace; links of the branch already
    /// followed). `None` for a path outside the workspace — a carve-out or a
    /// read-only passthrough is the host object itself, with the host's own
    /// identity — and for an object with no identity.
    fn workspace_object_identity(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> Option<ObjectIdentity> {
        if self.interposed() && self.classify_path(branch, path) != PathCategory::Workspace {
            return None;
        }
        let vfs_path = self.effective_vfs_path(path).ok()?;
        self.object_identity_in_branch(branch, pid, &vfs_path).ok().flatten()
    }

    /// The body of [`Self::fd_open_windows_resolve_target`], on a path whose
    /// branch links are already followed; `links_crossed` counts them.
    /// Returns the path the daemon opens and whether the open made the
    /// object ([`WindowsOpenTarget::created`]): decided here for a workspace
    /// object — which exists when the branch has a node for it, the session
    /// upper an unhooked entry for it, or the lower layer the object — and
    /// for an overlay-backed cache object
    /// ([`Self::fd_open_windows_overlay_cache`]), and left to the daemon's own
    /// open (`None`) for every other class.
    fn fd_open_windows_resolve_expanded(
        &self,
        pid: u32,
        path: &Path,
        flags: u32,
        links_crossed: u32,
        attributes: u32,
        new_file: NewFile,
    ) -> Result<(PathBuf, Option<bool>), FsError> {
        // 1. Blacklist enforcement.  Done first so a blacklisted path never
        //    reaches the lower-FS / backstore code at all.
        let branch_id = self.branch_for_process(&PID::new(pid));
        let category = self.classify_path(branch_id, path);
        if category == PathCategory::Blacklisted {
            return Err(FsError::AccessDenied);
        }

        // 2. Only support interpose-mode opens.
        if !self.interposed() {
            return Err(FsError::Unsupported);
        }

        // 3. PATH_MAX validation matches the Unix counterpart.
        const PATH_MAX: usize = 4096;
        if path.as_os_str().len() > PATH_MAX {
            return Err(FsError::NameTooLong);
        }

        // 4. Decode access intent (use the same POSIX-style flag values the
        //    shim has been sending across the wire).
        let has_write = (flags & platform::O_WRONLY) != 0;
        let has_rdwr = (flags & platform::O_RDWR) != 0;
        let write = has_write || has_rdwr;
        let create = (flags & platform::O_CREAT) != 0;
        let excl = (flags & platform::O_EXCL) != 0;

        // 5. Workspace paths require an upperized backstore entry.  Outside-
        //    workspace categories are handled below (passthrough or refusal).
        match category {
            PathCategory::Workspace => {}
            PathCategory::OverlayBackedCache => {
                return self.fd_open_windows_overlay_cache(path, flags, attributes, new_file);
            }
            PathCategory::ReadOnlyPassthrough => {
                if write {
                    // Reached through a link, the write is answered as the
                    // shim answers the same write to the target directly
                    // (its § 5.2 write-deny: `STATUS_ACCESS_DENIED`) — the
                    // error the OS returns for a denied operation (§ 1.2).
                    return Err(if links_crossed > 0 {
                        FsError::AccessDenied
                    } else {
                        FsError::ReadOnlyFilesystem
                    });
                }
                return Ok((path.to_path_buf(), None));
            }
            PathCategory::WritableCarveout => {
                return Ok((path.to_path_buf(), None));
            }
            PathCategory::Blacklisted => {
                // already handled above; here for exhaustiveness
                return Err(FsError::AccessDenied);
            }
        }

        // 6. Compute the VFS-relative path and the absolute backstore path.
        let vfs_path = self.effective_vfs_path(path)?;
        let backstore = self.backstore.as_ref().ok_or(FsError::Unsupported)?;
        let upper_path =
            backstore.root_path().join(vfs_path.strip_prefix("/").unwrap_or(&vfs_path));

        // 7. Materialize the parent directory chain in the backstore ONLY when
        //    we are about to create a file / directory there.  Deferring the
        //    `create_dir_all(parent)` call into the create branches prevents
        //    a read-only open of a non-existent workspace path from
        //    persistently materialising parent directories in the backstore
        //    (bench-nim reproducer: Cygwin/MSYS bash on Windows can issue
        //    NtCreateFile with a workspace-prefixed path whose tail is the
        //    entire bash `-c` script text with embedded `\` separators;
        //    unconditional `create_dir_all(parent)` would then create the
        //    script-text-derived directory chain in the backstore, and the
        //    top-level entry would leak into every subsequent readdir of
        //    the workspace root as a phantom entry).  The materialization
        //    below is a closure to avoid duplicating the same three lines
        //    at every actual-create site.
        //    The directories are made as copy-ups make them
        //    (`copy_up_directory_chain`): the lower directories' times, and
        //    none of a directory that is already there moved.
        let vfs_parent = vfs_path.parent().unwrap_or(Path::new("/")).to_path_buf();
        let ensure_parent =
            || -> Result<(), FsError> { self.copy_up_directory_chain(branch_id, &vfs_parent) };

        let pid_struct = PID(pid);

        // 8. If the upper entry already exists, this is a fast path: ensure
        //    eager upperization (clone the shared content if any other
        //    branch is still sharing it), materialize metadata-only
        //    directories, and return the backstore path.
        match self.resolve_path(&pid_struct, path) {
            Ok((node_id, _)) => {
                if create && excl {
                    return Err(FsError::AlreadyExists);
                }
                let (is_dir, link_kind) = {
                    let nodes = self.nodes.lock().unwrap();
                    let node = nodes.get(branch_id, &node_id).ok_or(FsError::NotFound)?;
                    match &node.kind {
                        NodeKind::Directory { .. } => (true, None),
                        NodeKind::Symlink { kind, .. } => (false, Some(*kind)),
                        NodeKind::File { .. } => (false, None),
                    }
                };
                if let Some(kind) = link_kind {
                    // The link itself (`O_NOFOLLOW`; a followed link was
                    // expanded away above).  The handle names an empty
                    // placeholder of the link's type — never a reparse
                    // point, so the kernel has nothing to follow — and the
                    // caller reports it as the link (`reparse_tag`).
                    if std::fs::symlink_metadata(&upper_path).is_err() {
                        ensure_parent()?;
                        self.keeping_parent_times(&upper_path, || {
                            if kind.is_directory() {
                                std::fs::create_dir(&upper_path).map_err(FsError::Io)
                            } else {
                                std::fs::File::create(&upper_path).map(drop).map_err(FsError::Io)
                            }
                        })?;
                    }
                    // Every time, not only when the placeholder is made: the
                    // node is where the link's times are kept, and they can
                    // change after the placeholder was (a link copied up
                    // with its host link's times, a link the session set
                    // times on), so the handle reports what a listing and a
                    // query by name of the link report now.
                    self.give_placeholder_the_links_times(&upper_path, branch_id, node_id);
                    return Ok((upper_path, Some(false)));
                }
                if is_dir {
                    // The directory's copy, made as a copy-up makes it when
                    // it has none yet; one that is there is left as it is.
                    self.copy_up_directory_chain(branch_id, &vfs_path)?;
                } else if write
                    || (flags & platform::O_APPEND) != 0
                    || (flags & platform::O_TRUNC) != 0
                {
                    self.eager_upperize_for_write(branch_id, node_id)?;
                }
                Ok((upper_path, Some(false)))
            }
            Err(FsError::NotFound) => {
                // The file may already exist in the session upper with no VFS
                // node behind it — an unhooked NT call (typically
                // `NtCreateFile` with a non-NULL `RootDirectory` derived from a
                // handle the daemon forwarded) writes straight into the
                // backstore. `readdir` merges such entries
                // (`merge_backstore_dir_entries`) and `stat` reconciles them,
                // so `open` has to as well: otherwise the shim reports ENOENT
                // for a file `ls` just listed and whose bytes are on disk.
                // This is the `git fetch` → `.git/FETCH_HEAD` case; the
                // following `git checkout FETCH_HEAD` died with
                // `pathspec 'FETCH_HEAD' did not match any file(s) known to
                // git`.
                //
                // Runs BEFORE the lower-layer copy-up below because the upper
                // layer shadows the lower one — copying the lower version over
                // an already-written upper file would destroy data.
                //
                // `try_reconcile_unhooked_backstore_entry` deliberately does
                // not register directories or symlinks, so only take this fast
                // path once `resolve_path` confirms a node now exists; anything
                // else falls through to the normal materialisation logic.
                if let Some(reconciled) =
                    self.try_reconcile_unhooked_backstore_entry(&pid_struct, path)
                {
                    if !reconciled.is_dir && !reconciled.is_symlink {
                        if let Ok((node_id, _)) = self.resolve_path(&pid_struct, path) {
                            if create && excl {
                                return Err(FsError::AlreadyExists);
                            }
                            if write
                                || (flags & platform::O_APPEND) != 0
                                || (flags & platform::O_TRUNC) != 0
                            {
                                self.eager_upperize_for_write(branch_id, node_id)?;
                            }
                            return Ok((upper_path, Some(false)));
                        }
                    }
                }
                // Try to copy-up from the lower layer — the object it has
                // under this name in this branch: none when the branch
                // whited the name out (deleted, removed or renamed it
                // away), however many objects the host still has there.
                // Skipping that check here brought a removed lower
                // directory back on its next open: the open copied it up
                // again, a second `RemoveDirectoryW` removed it again and
                // `CREATE_NEW` / `FILE_CREATE` found the name taken
                // (`Local-Sandboxing-on-Windows.md` § 1.2).
                let vfs_rel = vfs_path.as_path();
                match self.lower_stat_in_branch(branch_id, vfs_rel) {
                    Ok(attrs) => {
                        if create && excl {
                            return Err(FsError::AlreadyExists);
                        }
                        // A link of the lower layer, opened itself
                        // (`O_NOFOLLOW`; a followed one was expanded
                        // away by the caller): copied up as the link
                        // node it is, then served as a link node is — an
                        // empty placeholder the caller reports as the
                        // link (`reparse_tag`).  Copying its bytes would
                        // follow it on the host.
                        if attrs.is_symlink {
                            self.copy_up_from_lower(&pid_struct, path)?;
                            if self.resolve_path(&pid_struct, path).is_ok() {
                                return self.fd_open_windows_resolve_expanded(
                                    pid,
                                    path,
                                    flags,
                                    links_crossed,
                                    attributes,
                                    new_file,
                                );
                            }
                            return Err(FsError::NotFound);
                        }
                        // M3.7: directories must NOT be copy-up'd via
                        // `std::fs::copy` (which only works on regular
                        // files — Win32 returns Access Denied otherwise).
                        // Instead, materialize an empty upper directory
                        // (overlay's "this directory exists in the
                        // merged view" marker) and return its backstore
                        // path so the daemon's CreateFileW(...,
                        // FILE_FLAG_BACKUP_SEMANTICS) succeeds.  No
                        // contents are copied — the upper directory is
                        // initially empty; readdir merges upper +
                        // lower minus whiteouts at enumeration time.
                        if attrs.is_dir {
                            self.copy_up_directory_chain(branch_id, vfs_rel)?;
                            let _ =
                                self.register_lower_copyup_node(&pid_struct, path, vfs_rel, &attrs);
                            return Ok((upper_path, Some(false)));
                        }
                        let lower_root = self
                            .config
                            .overlay
                            .lower_root
                            .as_ref()
                            .ok_or(FsError::InvalidArgument)?;
                        let lower_path =
                            lower_root.join(vfs_rel.strip_prefix("/").unwrap_or(vfs_rel));
                        // The specified copy-up ladder — clone, then
                        // bounded copy, then decline.  Replaces a bare
                        // size gate that returned `Unsupported` (→ EIO)
                        // and never consulted reflink at all.
                        ensure_parent()?;
                        self.keeping_parent_times(&upper_path, || {
                            self.fd_open_copy_up(&lower_path, &upper_path, attrs.len, true)
                        })?;
                        // Register the new upper node so subsequent
                        // resolve_path() calls see it as an upper entry
                        // rather than re-copying from lower.  We do this
                        // best-effort; the file is already materialized
                        // on disk either way.
                        let _ = self.register_lower_copyup_node(&pid_struct, path, vfs_rel, &attrs);
                        Ok((upper_path, Some(false)))
                    }
                    Err(_) if create => {
                        // Neither layer has the name.  Materialize the
                        // upper-layer entry in the backstore AND register it
                        // in the VFS metadata tree.  Without the register
                        // call subsequent resolve_path() lookups (e.g. when
                        // a different process opens the same path) return
                        // NotFound and the daemon would respond with ENOENT
                        // even though the file is sitting in the backstore.
                        //
                        // A name is made only in a directory that is there: a
                        // create below a missing directory (or a file) fails as
                        // on the host, where it is `STATUS_OBJECT_PATH_NOT_FOUND`
                        // (`Local-Sandboxing-on-Windows.md` § 1.2), instead of
                        // making the missing directories in the backstore.
                        self.require_parent_directory(&pid_struct, path)?;
                        let want_dir = (flags & platform::O_DIRECTORY) != 0;
                        // The directory the name is made in gets its copy,
                        // and its node, as a copy-up gives them — the host
                        // directory's record — before the new object is
                        // made in it, so making it moves the directory's
                        // times from the host's, as on the host
                        // (`copy_up_directory_chain`).
                        ensure_parent()?;
                        self.register_parent_node(&pid_struct, path, &vfs_path)?;
                        if want_dir {
                            make_dir_all(&upper_path).map_err(FsError::Io)?;
                            Self::give_new_object_attributes(&upper_path, attributes, true);
                        } else if new_file == NewFile::Here {
                            std::fs::File::create(&upper_path).map_err(FsError::Io)?;
                            Self::give_new_object_attributes(&upper_path, attributes, false);
                        }
                        // Otherwise the caller's own open makes the file, with
                        // the attributes it names (`NewFile::CallersOpen`).
                        let mut new_attrs = synthesize_new_file_attrs();
                        new_attrs.is_dir = want_dir;
                        if want_dir {
                            new_attrs.mode_bits = 0o755;
                            new_attrs.nlink = 2;
                        }
                        // The name made again is the branch's new object:
                        // the whiteout of the one removed before goes, or
                        // every route that honours it (`readdir`'s merge of
                        // the backstore among them) would hide the new one;
                        // and a directory made there is opaque, so nothing
                        // the lower layer still has there shows through it.
                        self.branch_made_object_at(branch_id, path, want_dir);
                        let _ = self.register_fd_copyup_node(
                            &pid_struct,
                            path,
                            vfs_path.as_path(),
                            &new_attrs,
                        );
                        Ok((upper_path, Some(true)))
                    }
                    Err(_) => Err(FsError::NotFound),
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Open by internal node id (adapter pathless open)
    pub fn open_by_id(
        &self,
        pid: &PID,
        node_id_u64: u64,
        opts: &OpenOptions,
    ) -> FsResult<HandleId> {
        let nscope = self.branch_for_process(pid);
        let node_id = NodeId(node_id_u64);

        // Verify node exists
        {
            let nodes = self.nodes.lock().unwrap();
            let _ = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
        }

        // Check share mode conflicts with existing handles
        if self.share_mode_conflicts(nscope, node_id, opts) {
            return Err(FsError::AccessDenied);
        }

        let handle_id = self.allocate_handle_id();
        let path = self.path_for_node(pid, node_id).unwrap_or_else(|| PathBuf::from("/unknown"));
        let handle = Handle {
            id: handle_id,
            owner: pid.0,
            branch: nscope,
            node_id,
            path,
            kind: HandleType::File {
                options: opts.clone(),
                deleted: false,
            },
        };
        self.insert_handle(handle)?;
        Ok(handle_id)
    }

    /// Check if a node is shared between branches/snapshots
    #[allow(dead_code)]
    fn is_node_shared(&self, _node_id: NodeId) -> bool {
        // For simplicity, assume all nodes need CoW for now
        true
    }

    pub fn read(
        &self,
        pid: &PID,
        handle_id: HandleId,
        offset: u64,
        buf: &mut [u8],
    ) -> FsResult<usize> {
        let nscope = self.handle_branch(handle_id)?;
        let (node_id, stream_name) = {
            let handles = self.handles.lock().unwrap();
            let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;

            // Ensure this is a file handle
            let options = match &handle.kind {
                HandleType::File { options, .. } => options,
                HandleType::Directory { .. } => return Err(FsError::InvalidArgument),
            };

            // POSIX semantics: open(2) checked the file's mode against the
            // requested access at open time. Once the handle exists with
            // `options.read = true`, subsequent reads through it succeed even
            // if the file's mode is later tightened (this matches the kernel
            // behaviour every other Unix filesystem provides). The handle's
            // own read flag below is the authoritative check.
            let _ = pid;

            if !options.read {
                return Err(FsError::AccessDenied);
            }

            (handle.node_id, Self::get_stream_name(handle).to_string())
        };

        // Resolve the content id under `nodes`, then release it. As with
        // `write`, `StorageBackend::read` is real blocking I/O (a `seek` +
        // `read` on the HostFs backstore), and holding a process-global lock
        // across it makes every other operation on the volume queue behind it
        // — the deadlock that wedges the macOS FSKit extension.
        let content_id = {
            let nodes = self.nodes.lock().unwrap();
            let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;

            match &node.kind {
                NodeKind::File { streams } => {
                    streams
                        .get(&stream_name)
                        .map(|stream| stream.content_id)
                        .ok_or(FsError::NotFound)? // Stream doesn't exist
                }
                NodeKind::Directory { .. } => return Err(FsError::IsADirectory),
                // Symlinks are not readable like files
                NodeKind::Symlink { .. } => return Err(FsError::InvalidArgument),
            }
        };

        self.storage.read(content_id, offset, buf)
    }

    pub fn write(
        &self,
        pid: &PID,
        handle_id: HandleId,
        offset: u64,
        data: &[u8],
    ) -> FsResult<usize> {
        let nscope = self.handle_branch(handle_id)?;
        let (node_id, stream_name, handle_path, append) = {
            let handles = self.handles.lock().unwrap();
            let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;

            match &handle.kind {
                HandleType::File { options, .. } => {
                    if !options.write {
                        return Err(FsError::AccessDenied);
                    }
                    (
                        handle.node_id,
                        Self::get_stream_name(handle).to_string(),
                        handle.path.clone(),
                        options.append,
                    )
                }
                HandleType::Directory { .. } => return Err(FsError::InvalidArgument),
            }
        };

        let user = if self.config.security.enforce_posix_permissions {
            self.user_for_process(pid)
        } else {
            None
        };

        // POSIX semantics: once a file is opened for write (handle's
        // OpenOptions::write check above), subsequent writes through that
        // handle succeed even if the file's mode no longer permits writes
        // for the calling user — this is what lets `open(path, O_RDWR|O_CREAT,
        // 0444)` followed by `write()` work, as git's `index-pack` and
        // many other tools rely on. Re-checking against the current mode
        // here causes a write that the kernel would have permitted to fail
        // with EACCES whenever the file's mode is later tightened (e.g.
        // git creates pack files with mode 0444 to mark them immutable
        // after fetch, but writes the data first).

        // Validate the branch, then release `branches` immediately. Nothing
        // below needs it, and holding it across the write would couple every
        // write to every branch operation on the volume.
        let current_branch_id = self.branch_for_process(pid);
        {
            let branches = self.branches.lock().unwrap();
            branches.get(&current_branch_id).ok_or(FsError::NotFound)?;
        }

        // Serialize writes to THIS stream, and only this stream. That is the
        // real requirement: POSIX O_APPEND must select EOF and write there
        // atomically, and two concurrent first writes must not each
        // copy-on-write the same shared content and lose one clone.
        //
        // Doing it with `nodes` instead — as this function used to — also
        // serialized every unrelated operation on the volume behind each
        // write's blocking storage I/O, which is what deadlocks the macOS
        // FSKit extension (`mount`/`ps` hang) under a write-heavy workload.
        let stream_lock = self.stream_write_lock(nscope, node_id, &stream_name);
        let _stream_guard = stream_lock.lock().unwrap();

        // Phase 1 — metadata only, under `nodes`. Establishes the stream and
        // picks the offset. No storage I/O happens while the map is locked.
        // `get_mut`, not `get`: the version this branch writes must be its
        // own (see `eager_upperize_for_write`).
        let existing = {
            let mut nodes = self.nodes.lock().unwrap();
            let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
            match &node.kind {
                NodeKind::File { streams } => streams
                    .get(&stream_name)
                    .map(|entry| (entry.content_id, entry.size, self.is_content_shared(entry))),
                NodeKind::Directory { .. } => return Err(FsError::IsADirectory),
                NodeKind::Symlink { .. } => return Err(FsError::InvalidArgument),
            }
        };

        let (content_id_before_cow, current_size, needs_cow) = match existing {
            Some(found) => found,
            None => {
                // First write to this stream. `allocate(&[])` creates the
                // backing object, so it is storage I/O and stays outside the
                // map lock; the stream lock makes the create-then-insert safe.
                let new_content_id = self.storage.allocate(&[])?;
                let mut nodes = self.nodes.lock().unwrap();
                let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
                match &mut node.kind {
                    NodeKind::File { streams } => {
                        let entry = streams
                            .entry(stream_name.clone())
                            .or_insert_with(|| StreamState::new(new_content_id, 0));
                        (entry.content_id, entry.size, self.is_content_shared(entry))
                    }
                    NodeKind::Directory { .. } => return Err(FsError::IsADirectory),
                    NodeKind::Symlink { .. } => return Err(FsError::InvalidArgument),
                }
            }
        };

        // O_APPEND: EOF is selected here, under the stream lock, so it stays
        // atomic with the write below even though `nodes` is not held.
        let effective_offset = if append { current_size } else { offset };

        // Phase 2 — copy-on-write break, outside `nodes`. Safe because the
        // stream lock is held, so no other writer can observe or duplicate it.
        // `clone_cow` can copy the whole object on backends without reflink,
        // which is exactly the kind of work that must not pin a global lock.
        let content_id = if needs_cow {
            let new_content_id = self.storage.clone_cow(content_id_before_cow)?;
            let mut nodes = self.nodes.lock().unwrap();
            let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
            match &mut node.kind {
                NodeKind::File { streams } => {
                    let entry = streams.get_mut(&stream_name).ok_or(FsError::NotFound)?;
                    entry.content_id = new_content_id;
                }
                NodeKind::Directory { .. } => return Err(FsError::IsADirectory),
                NodeKind::Symlink { .. } => return Err(FsError::InvalidArgument),
            }
            new_content_id
        } else {
            content_id_before_cow
        };

        // Phase 3 — the blocking storage write, holding NO global lock.
        let written = self.storage.write(content_id, effective_offset, data)?;

        // Phase 4 — publish the new size and timestamps under `nodes` again.
        // Size is updated only after the bytes are durable in the backend, so a
        // concurrent reader never sees a length covering unwritten bytes.
        {
            let mut nodes = self.nodes.lock().unwrap();
            let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
            match &mut node.kind {
                NodeKind::File { streams } => {
                    let entry = streams.get_mut(&stream_name).ok_or(FsError::NotFound)?;
                    entry.mark_dirty();
                    entry.size = std::cmp::max(entry.size, effective_offset + written as u64);
                }
                NodeKind::Directory { .. } => return Err(FsError::IsADirectory),
                NodeKind::Symlink { .. } => return Err(FsError::InvalidArgument),
            }

            let (sec, nsec) = Self::current_time_components();
            node.times.mtime = sec;
            node.times.mtime_nsec = nsec;
            node.times.ctime = sec;
            node.times.ctime_nsec = nsec;
            if let Some(user_ref) = user.as_ref() {
                Self::clear_setid_bits_after_unprivileged_write(node, user_ref);
            }
        }

        #[cfg(feature = "events")]
        if written > 0 {
            self.emit_event(EventKind::Modified {
                path: handle_path.to_string_lossy().to_string(),
            });
        }
        #[cfg(not(feature = "events"))]
        let _ = &handle_path;

        Ok(written)
    }

    pub fn fallocate(
        &self,
        pid: &PID,
        handle_id: HandleId,
        mode: FallocateMode,
        offset: u64,
        len: u64,
    ) -> FsResult<()> {
        let nscope = self.handle_branch(handle_id)?;
        if len == 0 {
            return Ok(());
        }
        let (node_id, stream_name, handle_path) = {
            let handles = self.handles.lock().unwrap();
            let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;
            match &handle.kind {
                HandleType::File { options, .. } => {
                    if !options.write {
                        return Err(FsError::AccessDenied);
                    }
                    (
                        handle.node_id,
                        Self::get_stream_name(handle).to_string(),
                        handle.path.clone(),
                    )
                }
                HandleType::Directory { .. } => return Err(FsError::InvalidArgument),
            }
        };

        // POSIX semantics: fallocate(2) operates on an already-open FD;
        // the kernel does not re-check file mode for each operation on
        // a writable handle. See the matching note in `write()` —
        // the handle's `options.write` check above is the authoritative
        // gate, in line with what every other Unix filesystem does.
        let user = if self.config.security.enforce_posix_permissions {
            self.user_for_process(pid)
        } else {
            None
        };

        let content_id = {
            let mut nodes = self.nodes.lock().unwrap();
            let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
            match &mut node.kind {
                NodeKind::File { streams } => {
                    if !streams.contains_key(&stream_name) {
                        let new_content_id = self.storage.allocate(&[])?;
                        streams.insert(stream_name.clone(), StreamState::new(new_content_id, 0));
                    }
                    let entry = streams.get_mut(&stream_name).ok_or(FsError::NotFound)?;
                    if self.is_content_shared(entry) {
                        let new_content_id = self.storage.clone_cow(entry.content_id)?;
                        entry.content_id = new_content_id;
                    }
                    entry.mark_dirty();
                    entry.content_id
                }
                _ => return Err(FsError::InvalidArgument),
            }
        };

        self.storage.fallocate(content_id, mode, offset, len)?;

        {
            let mut nodes = self.nodes.lock().unwrap();
            let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
            match &mut node.kind {
                NodeKind::File { streams } => {
                    if let Some(stream) = streams.get_mut(&stream_name) {
                        if matches!(mode, FallocateMode::Allocate) {
                            let new_size = offset.saturating_add(len);
                            if new_size > stream.size {
                                stream.size = new_size;
                            }
                        }
                        let (sec, nsec) = Self::current_time_components();
                        node.times.mtime = sec;
                        node.times.mtime_nsec = nsec;
                        node.times.ctime = sec;
                        node.times.ctime_nsec = nsec;
                        if let Some(user_ref) = user.as_ref() {
                            Self::clear_setid_bits_after_unprivileged_write(node, user_ref);
                        }
                    }
                }
                _ => return Err(FsError::InvalidArgument),
            }
        }

        #[cfg(feature = "events")]
        {
            self.emit_event(EventKind::Modified {
                path: handle_path.to_string_lossy().to_string(),
            });
        }
        #[cfg(not(feature = "events"))]
        let _ = &handle_path;

        Ok(())
    }

    pub fn copy_file_range(
        &self,
        pid: &PID,
        src_handle: HandleId,
        dst_handle: HandleId,
        src_offset: u64,
        dst_offset: u64,
        len: u64,
    ) -> FsResult<u64> {
        if len == 0 {
            return Ok(0);
        }

        // Resolve each handle's node in the branch the HANDLE was opened in
        // (`Handle::branch`), not in `branch_for_process(pid)`. A
        // copy_file_range can arrive on a process other than the one that
        // opened the handles: the shell running `cat README > tmp` opens the
        // `tmp` write handle, then forks+execs `cat`, which inherits that fd
        // and — as a different pid, not associated with the branch the files
        // live in — issues the copy with its own pid. Looking the handles'
        // nodes up in the caller's branch answered NotFound → ENOENT, which
        // `cat` reports as "README.md: No such file or directory" and does not
        // fall back from, so a `cmd > tmp && mv tmp file` atomic save silently
        // replaces the file with a truncated copy. The handle already records
        // the branch its node_id lives in; use it. (Same "operated branch, not
        // process branch" rule as the bbc5d280c4a dirent fix.)
        let (src_info, src_branch, dst_info, dst_branch) = {
            let handles = self.handles.lock().unwrap();
            let src_handle_ref = handles.get(&src_handle).ok_or(FsError::InvalidArgument)?;
            let dst_handle_ref = handles.get(&dst_handle).ok_or(FsError::InvalidArgument)?;
            let src_stream = match &src_handle_ref.kind {
                HandleType::File { options, .. } => {
                    if !options.read {
                        return Err(FsError::AccessDenied);
                    }
                    Self::get_stream_name(src_handle_ref).to_string()
                }
                HandleType::Directory { .. } => return Err(FsError::InvalidArgument),
            };
            let dst_stream = match &dst_handle_ref.kind {
                HandleType::File { options, .. } => {
                    if !options.write {
                        return Err(FsError::AccessDenied);
                    }
                    Self::get_stream_name(dst_handle_ref).to_string()
                }
                HandleType::Directory { .. } => return Err(FsError::InvalidArgument),
            };
            (
                (
                    src_handle_ref.node_id,
                    src_stream,
                    src_handle_ref.path.clone(),
                ),
                src_handle_ref.branch,
                (
                    dst_handle_ref.node_id,
                    dst_stream,
                    dst_handle_ref.path.clone(),
                ),
                dst_handle_ref.branch,
            )
        };

        let user = if self.config.security.enforce_posix_permissions {
            self.user_for_process(pid)
        } else {
            None
        };

        if let Some(user_ref) = user.as_ref() {
            let nodes = self.nodes.lock().unwrap();
            let node = nodes.get(src_branch, &src_info.0).ok_or(FsError::NotFound)?;
            if !self.allowed_for_user(node, user_ref, true, false, false) {
                return Err(FsError::AccessDenied);
            }
        }

        if let Some(user_ref) = user.as_ref() {
            let nodes = self.nodes.lock().unwrap();
            let node = nodes.get(dst_branch, &dst_info.0).ok_or(FsError::NotFound)?;
            if !self.allowed_for_user(node, user_ref, false, true, false) {
                return Err(FsError::AccessDenied);
            }
        }

        let src_content = {
            let nodes = self.nodes.lock().unwrap();
            let node = nodes.get(src_branch, &src_info.0).ok_or(FsError::NotFound)?;
            match &node.kind {
                NodeKind::File { streams } => streams
                    .get(&src_info.1)
                    .map(|stream| stream.content_id)
                    .ok_or(FsError::NotFound)?,
                _ => return Err(FsError::InvalidArgument),
            }
        };

        let dst_content = {
            let mut nodes = self.nodes.lock().unwrap();
            let node = nodes.get_mut(dst_branch, &dst_info.0).ok_or(FsError::NotFound)?;
            match &mut node.kind {
                NodeKind::File { streams } => {
                    let entry = streams.get_mut(&dst_info.1).ok_or(FsError::NotFound)?;
                    if self.is_content_shared(entry) {
                        let new_content_id = self.storage.clone_cow(entry.content_id)?;
                        entry.content_id = new_content_id;
                    }
                    entry.mark_dirty();
                    entry.content_id
                }
                _ => return Err(FsError::InvalidArgument),
            }
        };

        let copied =
            self.storage.copy_range(src_content, src_offset, dst_content, dst_offset, len)?;

        if copied == 0 {
            return Ok(0);
        }

        {
            let mut nodes = self.nodes.lock().unwrap();
            let node = nodes.get_mut(dst_branch, &dst_info.0).ok_or(FsError::NotFound)?;
            match &mut node.kind {
                NodeKind::File { streams } => {
                    if let Some(stream) = streams.get_mut(&dst_info.1) {
                        let target = dst_offset.saturating_add(copied);
                        if target > stream.size {
                            stream.size = target;
                        }
                        let (sec, nsec) = Self::current_time_components();
                        node.times.mtime = sec;
                        node.times.mtime_nsec = nsec;
                        node.times.ctime = sec;
                        node.times.ctime_nsec = nsec;
                        if let Some(user_ref) = user.as_ref() {
                            Self::clear_setid_bits_after_unprivileged_write(node, user_ref);
                        }
                    }
                }
                _ => return Err(FsError::InvalidArgument),
            }
        }

        #[cfg(feature = "events")]
        {
            self.emit_event(EventKind::Modified {
                path: dst_info.2.to_string_lossy().to_string(),
            });
        }
        #[cfg(not(feature = "events"))]
        let _ = &dst_info.2;

        Ok(copied)
    }

    pub fn fsync(&self, pid: &PID, handle_id: HandleId, data_only: bool) -> FsResult<()> {
        let nscope = self.handle_branch(handle_id)?;
        let (node_id, stream_name) = {
            let handles = self.handles.lock().unwrap();
            let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;

            match &handle.kind {
                HandleType::File { options, .. } => {
                    if !options.write {
                        return Err(FsError::AccessDenied);
                    }
                    (handle.node_id, Self::get_stream_name(handle).to_string())
                }
                HandleType::Directory { .. } => return Err(FsError::InvalidArgument),
            }
        };

        // POSIX semantics: fsync(2) on a writable handle only needs to
        // verify the handle was opened for write (checked above). Re-
        // checking the current file mode here would reject fsync after
        // tools like git index-pack mark the just-written file 0444
        // before flushing the buffered data to disk — and that's a
        // routine git pattern, not a permission violation.
        let _ = pid;

        let content_id = {
            let nodes = self.nodes.lock().unwrap();
            let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;

            match &node.kind {
                NodeKind::File { streams } => streams
                    .get(&stream_name)
                    .map(|stream| stream.content_id)
                    .ok_or(FsError::NotFound)?,
                _ => return Err(FsError::InvalidArgument),
            }
        };

        self.storage.sync(content_id, data_only)?;
        // On a persistent core an fsync also commits the metadata, so the
        // file's size and name survive a crash too.
        if let Some(persistence) = &self.persistence {
            persistence.commit()?;
        }
        Ok(())
    }

    /// Check if a stream is currently shared (clean) and requires CoW before writing.
    fn is_content_shared(&self, stream: &StreamState) -> bool {
        stream.is_clean()
    }

    /// Get (creating if needed) the write-serialization lock for one stream.
    ///
    /// Returns an owned handle so the caller can drop the map lock before
    /// acquiring the stream lock — holding the map while blocking on a stream
    /// would just reintroduce a global choke point.
    fn stream_write_lock(
        &self,
        branch: BranchId,
        node_id: NodeId,
        stream_name: &str,
    ) -> StreamWriteLock {
        let mut table = self.stream_write_locks.lock().unwrap();
        table
            .entry((branch, node_id, stream_name.to_string()))
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Check if two lock ranges overlap
    fn ranges_overlap(r1: &LockRange, r2: &LockRange) -> bool {
        r1.offset < (r2.offset + r2.len) && r2.offset < (r1.offset + r1.len)
    }

    /// Check if a lock conflicts with existing locks
    fn lock_conflicts(
        &self,
        branch: BranchId,
        node_id: NodeId,
        new_lock: &LockRange,
        handle_id: HandleId,
    ) -> bool {
        let locks = self.locks.lock().unwrap();
        if let Some(node_locks) = locks.locks.get(&(branch, node_id)) {
            for existing_lock in node_locks {
                // For POSIX semantics, same handle cannot have conflicting locks
                if existing_lock.handle_id == handle_id
                    && Self::ranges_overlap(&existing_lock.range, new_lock)
                {
                    // Same handle: exclusive locks cannot overlap with anything
                    // Shared locks cannot overlap with exclusive locks from same handle
                    if existing_lock.range.kind == LockKind::Exclusive
                        || new_lock.kind == LockKind::Exclusive
                    {
                        return true;
                    }
                }

                // Different handles: check standard conflict rules
                if existing_lock.handle_id != handle_id
                    && Self::ranges_overlap(&existing_lock.range, new_lock)
                {
                    // Exclusive locks conflict with any overlapping lock
                    // Shared locks only conflict with exclusive locks
                    if existing_lock.range.kind == LockKind::Exclusive
                        || new_lock.kind == LockKind::Exclusive
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Returns true if the provided share vector permits the specified mode.
    #[inline]
    fn share_allows(share: &[ShareMode], mode: ShareMode) -> bool {
        share.is_empty() || share.contains(&mode)
    }

    /// Check if opening with given options would conflict with existing handles (Windows share modes)
    fn share_mode_conflicts(
        &self,
        branch: BranchId,
        node_id: NodeId,
        options: &OpenOptions,
    ) -> bool {
        let handles = self.handles.lock().unwrap();

        for handle in handles.values() {
            if handle.branch != branch || handle.node_id != node_id {
                continue;
            }

            // Only check file handles for share mode conflicts
            match &handle.kind {
                HandleType::File {
                    options: handle_options,
                    deleted,
                } => {
                    if *deleted {
                        continue;
                    }

                    // Check each requested access type against existing handle's share modes
                    if options.read && !Self::share_allows(&handle_options.share, ShareMode::Read) {
                        return true;
                    }
                    if options.write && !Self::share_allows(&handle_options.share, ShareMode::Write)
                    {
                        return true;
                    }
                    if handle_options.read && !Self::share_allows(&options.share, ShareMode::Read) {
                        return true;
                    }
                    if handle_options.write && !Self::share_allows(&options.share, ShareMode::Write)
                    {
                        return true;
                    }
                    // Note: Delete access conflicts are typically checked at delete time, not open time
                }
                HandleType::Directory { .. } => {
                    // Directory handles don't participate in share mode conflicts
                }
            }
        }

        false
    }

    /// Number of handles currently in the table.
    ///
    /// Exposed for the daemon's diagnostics and for the reaping regression
    /// test, which asserts the count returns to its baseline after a client
    /// process's connection is unregistered.
    pub fn open_handle_count(&self) -> usize {
        self.handles.lock().unwrap().len()
    }

    /// Release every handle owned by `pid`, returning how many were released.
    ///
    /// Called when a client disconnects (see
    /// `agentharborfs-daemon`'s `unregister_connection`). A process that exits
    /// while holding handles never sends a `close` for them — on Windows the
    /// kernel reaps its HANDLEs directly and the interpose shim's `NtClose`
    /// hook does not run, and on any platform a killed process cannot clean up
    /// after itself. Without this reaper those handles occupy
    /// `FsLimits::max_open_handles` for the daemon's lifetime.
    ///
    /// Mirrors [`FsCore::close`]'s bookkeeping: drops the handle and any locks
    /// it held. It deliberately does NOT run delete-on-close side effects —
    /// those belong to an orderly `close`, and inferring them from a crashed
    /// process's leftovers would delete files the process never asked to
    /// delete.
    pub fn close_handles_for_pid(&self, pid: &PID) -> usize {
        let mut handles = self.handles.lock().unwrap();
        let doomed: Vec<(HandleId, (BranchId, NodeId))> = handles
            .iter()
            .filter(|(_, h)| h.owner == pid.0)
            .map(|(id, h)| (*id, (h.branch, h.node_id)))
            .collect();
        for (handle_id, _) in &doomed {
            handles.remove(handle_id);
        }
        drop(handles);

        // Release byte-range locks the reaped handles held, so a later opener
        // is not blocked by a dead process's lock.
        if !doomed.is_empty() {
            let mut locks = self.locks.lock().unwrap();
            for (handle_id, node_id) in &doomed {
                if let Some(node_locks) = locks.locks.get_mut(node_id) {
                    node_locks.retain(|lock| lock.handle_id != *handle_id);
                    if node_locks.is_empty() {
                        locks.locks.remove(node_id);
                    }
                }
            }
        }
        doomed.len()
    }

    /// Get the stream name for a handle (empty string for unnamed/default stream)
    fn get_stream_name(handle: &Handle) -> &str {
        match &handle.kind {
            HandleType::File { options, .. } => options.stream.as_deref().unwrap_or(""),
            HandleType::Directory { .. } => "",
        }
    }

    /// The branch whose object table a handle's object is in.
    fn handle_branch(&self, handle_id: HandleId) -> FsResult<BranchId> {
        let handles = self.handles.lock().unwrap();
        handles
            .get(&handle_id)
            .map(|handle| handle.branch)
            .ok_or(FsError::InvalidArgument)
    }

    fn handle_stream_info(
        &self,
        handle_id: HandleId,
    ) -> FsResult<(BranchId, NodeId, String, ContentId)> {
        let (branch, node_id, stream_name) = {
            let handles = self.handles.lock().unwrap();
            let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;

            match &handle.kind {
                HandleType::File { .. } => (
                    handle.branch,
                    handle.node_id,
                    Self::get_stream_name(handle).to_string(),
                ),
                HandleType::Directory { .. } => return Err(FsError::InvalidArgument),
            }
        };

        let content_id = {
            let nodes = self.nodes.lock().unwrap();
            let node = nodes.get(branch, &node_id).ok_or(FsError::NotFound)?;

            match &node.kind {
                NodeKind::File { streams } => streams
                    .get(&stream_name)
                    .map(|stream| stream.content_id)
                    .ok_or(FsError::NotFound)?,
                _ => return Err(FsError::InvalidArgument),
            }
        };

        Ok((branch, node_id, stream_name, content_id))
    }

    /// Returns the filesystem path backing the default stream for a file handle, if any.
    pub fn handle_backing_path(&self, handle_id: HandleId) -> Option<PathBuf> {
        let (_, _, _, content_id) = self.handle_stream_info(handle_id).ok()?;
        self.storage.get_content_path(content_id)
    }

    /// Open a passthrough-capable backing file for the content behind
    /// `handle_id`.  The returned `PassthroughBackingHandle` may be
    /// `Owned` (fresh fd, used for write-intent and append opens) or
    /// `Shared` (Arc'd entry from the backend's handle cache, used
    /// for read-only opens to skip the per-OPEN syscall).
    pub fn open_passthrough_backing_file(
        &self,
        handle_id: HandleId,
        options: &OpenOptions,
    ) -> FsResult<crate::storage::PassthroughBackingHandle> {
        let (_, _, _, content_id) = self.handle_stream_info(handle_id)?;
        let write_intent = options.write || options.truncate;
        self.storage
            .open_backing_file_for_passthrough(content_id, write_intent, options.append)
    }

    /// Refresh the stored length metadata for a file handle from the backing storage.
    /// Refresh the in-memory `stream.size` from disk for the node's default
    /// stream, but only if the backstore has a real backing path (i.e. the
    /// path-from-content-id route is non-None).  Best-effort: any error is
    /// silently swallowed because this is invoked from the getattr hot path
    /// and we don't want a transient stat failure to mask a real attr
    /// lookup.
    pub(crate) fn refresh_node_backing_size_if_passthrough(
        &self,
        nscope: BranchId,
        node_id: NodeId,
    ) {
        let content_id = {
            let nodes = self.nodes.lock().unwrap();
            let Some(node) = nodes.get(nscope, &node_id) else {
                return;
            };
            let NodeKind::File { streams } = &node.kind else {
                return;
            };
            let Some(stream) = streams.get("") else {
                return;
            };
            stream.content_id
        };
        let Some(path) = self.storage.get_content_path(content_id) else {
            return;
        };
        let Ok(metadata) = fs::metadata(&path) else {
            return;
        };
        let len = metadata.len();

        let mut nodes = self.nodes.lock().unwrap();
        let Some(node) = nodes.get_mut(nscope, &node_id) else {
            return;
        };
        let NodeKind::File { streams } = &mut node.kind else {
            return;
        };
        if let Some(stream) = streams.get_mut("") {
            if stream.size != len {
                stream.size = len;
                stream.mark_dirty();
            }
        }
    }

    pub fn refresh_backing_len(&self, handle_id: HandleId) -> FsResult<()> {
        let (branch, node_id, stream_name, content_id) = self.handle_stream_info(handle_id)?;
        let path = self.storage.get_content_path(content_id).ok_or(FsError::Unsupported)?;
        let metadata = fs::metadata(&path)?;
        let len = metadata.len();

        let (sec, nsec) = Self::current_time_components();

        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(branch, &node_id).ok_or(FsError::NotFound)?;
        match &mut node.kind {
            NodeKind::File { streams } => {
                if let Some(stream) = streams.get_mut(&stream_name) {
                    stream.size = len;
                    stream.mark_dirty();
                } else {
                    return Err(FsError::NotFound);
                }
            }
            _ => return Err(FsError::InvalidArgument),
        }

        node.times.mtime = sec;
        node.times.mtime_nsec = nsec;
        node.times.ctime = sec;
        node.times.ctime_nsec = nsec;

        Ok(())
    }

    pub fn close(&self, _pid: &PID, handle_id: HandleId) -> FsResult<()> {
        let mut handles = self.handles.lock().unwrap();
        let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;
        let node_id = handle.node_id;
        let branch = handle.branch;
        let was_deleted = handle.kind.deleted();

        handles.remove(&handle_id);

        // Clean up any locks held by this handle
        let mut locks = self.locks.lock().unwrap();
        if let Some(node_locks) = locks.locks.get_mut(&(branch, node_id)) {
            node_locks.retain(|lock| lock.handle_id != handle_id);
            if node_locks.is_empty() {
                locks.locks.remove(&(branch, node_id));
            }
        }
        drop(locks);

        // If this was the last handle to a deleted object with no remaining
        // links, remove the node.
        if was_deleted {
            let remaining_handles =
                handles.values().any(|h| h.branch == branch && h.node_id == node_id);
            if !remaining_handles && self.node_link_count(branch, node_id) == 0 {
                let mut nodes = self.nodes.lock().unwrap();
                nodes.remove(branch, &node_id);
            }
        }

        Ok(())
    }

    // Lock operations
    pub fn lock(&self, handle_id: HandleId, range: LockRange) -> FsResult<()> {
        let handles = self.handles.lock().unwrap();
        let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;
        let key = (handle.branch, handle.node_id);
        drop(handles);

        // Check for conflicts
        if self.lock_conflicts(key.0, key.1, &range, handle_id) {
            return Err(FsError::Busy); // Lock conflict
        }

        // Add the lock
        let mut locks = self.locks.lock().unwrap();
        let node_locks = locks.locks.entry(key).or_default();
        node_locks.push(ActiveLock { handle_id, range });

        Ok(())
    }

    pub fn unlock(&self, handle_id: HandleId, range: LockRange) -> FsResult<()> {
        let handles = self.handles.lock().unwrap();
        let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;
        let key = (handle.branch, handle.node_id);
        drop(handles);

        // Find and remove matching locks
        let mut locks = self.locks.lock().unwrap();
        if let Some(node_locks) = locks.locks.get_mut(&key) {
            // Remove locks that match the handle and range
            node_locks.retain(|lock| {
                !(lock.handle_id == handle_id
                    && lock.range.offset == range.offset
                    && lock.range.len == range.len
                    && lock.range.kind == range.kind)
            });

            // Clean up empty lock lists
            if node_locks.is_empty() {
                locks.locks.remove(&key);
            }
        }

        Ok(())
    }

    pub fn set_times(&self, pid: &PID, path: &Path, times: FileTimes) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // Overlay: copy-up lower-only files before mutation
        self.ensure_overlay_copy_up(pid, path)?;
        let (node_id, _) = self.resolve_path(pid, path)?;
        self.update_node_times(nscope, node_id, times);

        // Emit Modified event for metadata change
        #[cfg(feature = "events")]
        self.emit_event(EventKind::Modified {
            path: path.to_string_lossy().to_string(),
        });

        Ok(())
    }

    // Directory operations
    pub fn mkdir(&self, pid: &PID, path: &Path, mode: u32) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // Links in the branch are followed before classification (M2).
        let expanded = self.expand_links_for(pid, path, false)?;
        let path: &Path = &expanded;
        // Get parent directory and validate name length first
        let parent_path = path.parent().ok_or(FsError::InvalidArgument)?;
        let dir_name = path.file_name().and_then(|n| n.to_str()).ok_or(FsError::InvalidName)?;

        // NAME_MAX validation - reject component names > 255 bytes
        if dir_name.len() > 255 {
            return Err(FsError::NameTooLong);
        }

        // Interpose mode: writable carve-outs (`/tmp`, `~/.cache`, `~/.cargo`
        // etc. — see `default_writable_carveouts` in agentharborfs-daemon) sit
        // outside the workspace VFS tree but must accept writes. The
        // VFS-tree-based parent-resolution path below would fail for
        // these paths with `Parent directory does not exist` because
        // nothing in the VFS tracks `/home/<user>` either; route
        // carveouts directly to the host filesystem instead so e.g.
        // nim's `mkdir($XDG_CACHE_HOME/nim/<proj>_d)`, cargo's
        // registry mkdir, etc. work the same as they do without
        // interpose.
        if self.interposed() {
            let branch_id = self.branch_for_process(pid);
            match self.classify_path(branch_id, path) {
                PathCategory::Blacklisted => return Err(FsError::AccessDenied),
                PathCategory::OverlayBackedCache => {
                    // Spec §5.2 row 2: writes copy-up into the session upper
                    // (backstore) and are NEVER applied to the host cache.
                    // Materialize the directory in the backstore-rooted
                    // upper path so subsequent `fd_open` / `stat` calls
                    // classified as OverlayBackedCache observe it, then
                    // return.  The host cache directory is untouched.
                    let backstore = self.backstore.as_ref().ok_or(FsError::Unsupported)?;
                    let upper_path = if backstore.root_path().as_os_str().is_empty() {
                        path.to_path_buf()
                    } else {
                        let rel = path.strip_prefix(std::path::MAIN_SEPARATOR_STR).unwrap_or(path);
                        backstore.root_path().join(rel)
                    };
                    return match std::fs::create_dir_all(&upper_path) {
                        Ok(()) => {
                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                let _ = std::fs::set_permissions(
                                    &upper_path,
                                    std::fs::Permissions::from_mode(mode & 0o7777),
                                );
                            }
                            #[cfg(not(unix))]
                            {
                                let _ = mode;
                            }
                            Ok(())
                        }
                        Err(e) => match e.kind() {
                            std::io::ErrorKind::AlreadyExists => Err(FsError::AlreadyExists),
                            std::io::ErrorKind::PermissionDenied => Err(FsError::AccessDenied),
                            _ => Err(FsError::Io(e)),
                        },
                    };
                }
                PathCategory::WritableCarveout => {
                    // POSIX-only ownership/perm setup.  On Windows the
                    // carveout directory inherits its ACL from the
                    // parent and the interpose shim never asks the
                    // daemon to chown new dirs (uid/gid have no
                    // meaning), so we route through a `cfg(unix)` block
                    // and leave the Windows path to plain
                    // `std::fs::create_dir`.
                    #[cfg(unix)]
                    let (target_uid, target_gid) =
                        self.user_for_process(pid).map(|u| (u.uid, u.gid)).unwrap_or((
                            self.config.security.default_uid,
                            self.config.security.default_gid,
                        ));
                    #[cfg(unix)]
                    let chown_path = |p: &Path| {
                        // The daemon runs as root, so an unqualified
                        // `std::fs::create_dir` produces a root-owned
                        // directory.  Sandboxed processes that
                        // subsequently try to write *into* that
                        // directory (gcc/as emitting .o files into
                        // nim's `$XDG_CACHE_HOME/nim/<proj>_d/` cache is
                        // the bench-nim canonical case) hit EACCES
                        // because they run as the caller's uid, not
                        // root.  Chown the new dir to the
                        // process-owner uid/gid passed at daemon start.
                        if let Ok(c) = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()) {
                            unsafe {
                                libc::chown(
                                    c.as_ptr(),
                                    target_uid as libc::uid_t,
                                    target_gid as libc::gid_t,
                                );
                            }
                        }
                    };
                    return match std::fs::create_dir(path) {
                        Ok(()) => {
                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                let _ = std::fs::set_permissions(
                                    path,
                                    std::fs::Permissions::from_mode(mode & 0o7777),
                                );
                                chown_path(path);
                            }
                            #[cfg(not(unix))]
                            {
                                let _ = mode;
                            }
                            Ok(())
                        }
                        Err(e) => match e.kind() {
                            std::io::ErrorKind::AlreadyExists => {
                                // POSIX mkdir on existing returns
                                // EEXIST, but if the daemon previously
                                // created the dir as root, the caller
                                // can't write into it.  Re-chown to
                                // the current owner uid so subsequent
                                // writes succeed.  Idempotent.  No
                                // analogue on Windows.
                                #[cfg(unix)]
                                if let Ok(meta) = std::fs::symlink_metadata(path) {
                                    use std::os::unix::fs::MetadataExt;
                                    if meta.uid() != target_uid {
                                        chown_path(path);
                                    }
                                }
                                Err(FsError::AlreadyExists)
                            }
                            std::io::ErrorKind::NotFound => Err(FsError::NotFound),
                            std::io::ErrorKind::PermissionDenied => Err(FsError::AccessDenied),
                            _ => Err(FsError::Io(e)),
                        },
                    };
                }
                PathCategory::ReadOnlyPassthrough => {
                    // Outside-workspace path not in a writable carve-out.
                    // For an mkdir, POSIX semantics demand that *existing*
                    // directories surface as EEXIST rather than EACCES,
                    // because every standard `mkdir -p`-style loop (and
                    // every language stdlib `createDir`/`makedirs`/`os.MkdirAll`)
                    // climbs the path from `/` downward, calls mkdir on
                    // each component, and treats EEXIST as success-keep-
                    // going. Returning EACCES on the first hit (i.e. `/`
                    // itself, or `/home`) makes those loops bail out as
                    // "cannot create directory", killing nim's koch cache
                    // setup, cargo's `~/.cargo/registry/` creation, and
                    // any other tool that walks down through unmanaged
                    // parents into a writable carve-out leaf.
                    //
                    // Probe the host filesystem: if it's already a
                    // directory, surface EEXIST; if it's a non-directory
                    // entry (file/symlink), surface ENOTDIR so the caller
                    // can react properly; only return AccessDenied for
                    // genuinely missing entries that we refuse to create.
                    if let Ok(meta) = std::fs::symlink_metadata(path) {
                        if meta.is_dir() {
                            return Err(FsError::AlreadyExists);
                        }
                        return Err(FsError::NotADirectory);
                    }
                    return Err(FsError::AccessDenied);
                }
                PathCategory::Workspace => {
                    // Fall through to normal VFS handling below.
                }
            }
        }

        // Check if the path already exists
        if self.path_exists(pid, path)? {
            return Err(FsError::AlreadyExists);
        }

        // Copy-up parent directory from lower layer if needed
        self.ensure_overlay_copy_up(pid, parent_path)?;

        let (parent_id, _) = self.resolve_path(pid, parent_path)?;

        // Permission check for parent directory write+execute access (w+x required to modify entries)
        if self.config.security.enforce_posix_permissions {
            if let Some(user) = self.user_for_process(pid) {
                let nodes = self.nodes.lock().unwrap();
                let parent_node = nodes.get(nscope, &parent_id).ok_or(FsError::NotFound)?;
                if !self.allowed_for_user(parent_node, &user, false, true, true) {
                    return Err(FsError::AccessDenied);
                }
            }
        }

        let nodes = self.nodes.lock().unwrap();
        let parent_node = nodes.get(nscope, &parent_id).ok_or(FsError::NotFound)?;

        match &parent_node.kind {
            NodeKind::Directory { children } => {
                if crate::casefold::contains_key(children, dir_name, self.case_sensitivity()) {
                    return Err(FsError::AlreadyExists);
                }
            }
            NodeKind::File { .. } => return Err(FsError::NotADirectory),
            NodeKind::Symlink { .. } => return Err(FsError::NotADirectory),
        }
        drop(nodes);

        // Create directory node
        let dir_node_id = self.create_directory_node(nscope)?;

        // Initialize directory node ownership and mode
        {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(dir_node) = nodes.get_mut(nscope, &dir_node_id) {
                if let Some(user) = self.user_for_process(pid) {
                    dir_node.uid = user.uid;
                    dir_node.gid = user.gid;
                }
                dir_node.mode = mode;
            }
        }

        self.link_child_into_parent(nscope, parent_id, dir_name, dir_node_id)?;

        // A new directory: where the branch took the name from the lower
        // layer, its whiteout goes and the directory is opaque — nothing the
        // host still has there (a removed link's target, a renamed-away
        // directory's entries) shows through it.
        self.branch_made_object_at(self.branch_for_process(pid), path, true);

        // Interpose mode (UNIX ONLY): the host filesystem is the source of
        // truth for subsequent operations (kernel-level chdir/open/stat from
        // sandboxed processes that don't hit our shim, or shim-routed ops
        // that bottom out at the backstore).  Async backstore reconciliation
        // has a window where the VFS knows about the new dir but the disk
        // does not, and GNU `mkdir -p`'s walk-and-open-each-component
        // pattern hits `open(O_DIRECTORY)` for a path that mkdir just
        // created — landing in that window means ENOENT.
        //
        // Synchronously persist the directory to the session's path-mirrored
        // upper (the HostFs backstore) so the next syscall sees it, then chown
        // to the caller's uid so processes running as the sandboxed user can
        // write into it.  Where a Linux sandbox binds that upper over the
        // workspace, the sandboxed process sees it at the workspace path.
        // Never the workspace path itself: the daemon runs outside the
        // sandbox's mount namespace, so `create_dir(<workspace>/foo)` lands
        // in the baseline on the host, and with no sandbox there is nothing
        // over the workspace at all (`AgentHarborFS.md` § Interpose Mode:
        // Critical Requirements, "Read-only baseline").  An interpose core
        // with an InMemory backstore keeps this upper in a private
        // directory (`new_core_backstore`).
        //
        // WINDOWS DOES NOT HAVE THAT BIND MOUNT.  The interpose-mode path
        // delivered to the daemon IS the literal host-side workspace path
        // (e.g. `C:\Users\<user>\AppData\Local\Temp\.tmpXXX\clone_dst`), so
        // calling `std::fs::create_dir(path)` would create a real directory
        // on the host workspace tempdir — the exact ISOLATION VIOLATION
        // the `windows_sandbox_agentharborfs_interpose_*` tests guard against.
        // On Windows the shim's exhaustive hook coverage (CreateDirectoryW,
        // NtCreateFile with FILE_DIRECTORY_FILE, msvcrt!_wmkdir, etc.) is
        // the contract: any subsequent syscall the sandboxed process makes
        // is routed back through the shim and finds the entry in the VFS
        // tree without ever touching the host.  Skip the host-side write.
        #[cfg(unix)]
        if let Some(host_path) = self.interpose_upper_path(path).ok().flatten() {
            if let Some(parent) = host_path.parent() {
                let _ = make_dir_all(parent);
            }
            if let Err(e) = std::fs::create_dir(&host_path) {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    // Log via event — actual error reporting is too aggressive
                    // here because most failures (EACCES on read-only mount,
                    // ENOSPC, etc.) don't invalidate the VFS state we just
                    // built.
                    #[cfg(feature = "events")]
                    self.emit_event_lazy(|| EventKind::Created {
                        path: format!("[mkdir-to-disk failed: {}]", e),
                    });
                }
            } else {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &host_path,
                    std::fs::Permissions::from_mode(mode & 0o7777),
                );
                let (target_uid, target_gid) =
                    self.user_for_process(pid).map(|u| (u.uid, u.gid)).unwrap_or((
                        self.config.security.default_uid,
                        self.config.security.default_gid,
                    ));
                if let Ok(c_path) = std::ffi::CString::new(host_path.as_os_str().as_encoded_bytes())
                {
                    unsafe {
                        libc::chown(
                            c_path.as_ptr(),
                            target_uid as libc::uid_t,
                            target_gid as libc::gid_t,
                        );
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = mode;
            let _ = pid;
        }

        // Emit event (lazy — skips the path-to-string allocation when
        // event tracking is disabled).
        #[cfg(feature = "events")]
        self.emit_event_lazy(|| EventKind::Created {
            path: path.to_string_lossy().to_string(),
        });

        Ok(())
    }

    /// Create a directory in a specific branch
    pub fn mkdir_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        mode: u32,
    ) -> FsResult<()> {
        let user_opt = self.user_for_process(pid);
        // Check if the path already exists
        if self.resolve_path_impl(branch, path, user_opt.clone()).is_ok() {
            return Err(FsError::AlreadyExists);
        }

        // Get parent directory
        let parent_path = path.parent().ok_or(FsError::InvalidArgument)?;
        let dir_name = path.file_name().and_then(|n| n.to_str()).ok_or(FsError::InvalidName)?;

        let parent_id =
            self.resolve_dir_for_new_name_in_branch(branch, pid, parent_path, user_opt.clone())?;

        // Permission check for parent directory write+execute access
        if self.config.security.enforce_posix_permissions {
            if let Some(user) = &user_opt {
                let nodes = self.nodes.lock().unwrap();
                let parent_node = nodes.get(branch, &parent_id).ok_or(FsError::NotFound)?;
                if !self.allowed_for_user(parent_node, user, false, true, true) {
                    return Err(FsError::AccessDenied);
                }
            }
        }

        let nodes = self.nodes.lock().unwrap();
        let parent_node = nodes.get(branch, &parent_id).ok_or(FsError::NotFound)?;

        match &parent_node.kind {
            NodeKind::Directory { children } => {
                if crate::casefold::contains_key(children, dir_name, self.case_sensitivity()) {
                    return Err(FsError::AlreadyExists);
                }
            }
            NodeKind::File { .. } => return Err(FsError::NotADirectory),
            NodeKind::Symlink { .. } => return Err(FsError::NotADirectory),
        }
        drop(nodes);

        // Create directory node
        let dir_node_id = self.create_directory_node(branch)?;

        // Initialize directory node ownership and mode
        {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(dir_node) = nodes.get_mut(branch, &dir_node_id) {
                if let Some(user) = user_opt {
                    dir_node.uid = user.uid;
                    dir_node.gid = user.gid;
                }
                dir_node.mode = mode;
            }
        }

        self.link_child_into_parent(branch, parent_id, dir_name, dir_node_id)?;
        // Made where the branch took the name from the lower layer, the
        // directory is new and opaque, as `mkdir` makes it.
        self.branch_made_object_at(branch, path, true);

        // Emit event (lazy — skips the path-to-string allocation when
        // event tracking is disabled).
        #[cfg(feature = "events")]
        self.emit_event_lazy(|| EventKind::Created {
            path: path.to_string_lossy().to_string(),
        });

        Ok(())
    }

    /// Does the directory `path` have an entry in `branch`'s merged view?
    ///
    /// The view is the one a listing of the directory shows
    /// (`readdir_plus_overlay`, `opendir_in_branch`): the branch's own
    /// children (`upper_children`, when the branch has a node for the
    /// directory), the lower layer's entries the branch has not whited out,
    /// and — in an interpose session with a HostFs backstore — the backstore's
    /// entries that are not whited out (`merge_backstore_dir_entries`).
    ///
    /// `rmdir` removes only a directory for which this is `false`. POSIX
    /// `rmdir(2)` fails `ENOTEMPTY` for any other
    /// (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/rmdir.html>),
    /// and `RemoveDirectoryW` `ERROR_DIR_NOT_EMPTY`
    /// (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-removedirectoryw>);
    /// `Local-Sandboxing-on-Windows.md` § 1.2 asks the branch to answer as
    /// the host does. Judging by the branch's own children alone, or not
    /// looking at all for a directory only the lower layer has, removed a
    /// non-empty workspace directory and hid its whole subtree.
    ///
    /// An error reading a layer is returned, not taken for "empty": refusing
    /// the removal is recoverable, hiding a subtree is not.
    fn branch_directory_has_entries(
        &self,
        branch: BranchId,
        path: &Path,
        upper_children: Option<&HashMap<String, NodeId>>,
    ) -> FsResult<bool> {
        if upper_children.is_some_and(|children| !children.is_empty()) {
            return Ok(true);
        }
        let visible =
            |name: &std::ffi::OsStr| !self.is_whiteout_in_branch(branch, &path.join(name));
        match self.lower_entries_in_branch(branch, path) {
            Ok(entries) => {
                if !entries.is_empty() {
                    return Ok(true);
                }
            }
            // No lower directory the branch sees under this name — nothing
            // there, a file the branch deleted and made a directory of, or
            // one the branch took the name of (an opaque directory).
            Err(FsError::NotFound) => {}
            Err(FsError::Io(e)) if e.kind() == io::ErrorKind::NotADirectory => {}
            Err(e) => return Err(e),
        }
        if self.interpose_upper() && self.backstore.is_some() {
            if let Some(upper_path) = self.backstore_path_for_workspace_path(path) {
                match std::fs::read_dir(&upper_path) {
                    Ok(read_dir) => {
                        for entry in read_dir {
                            if visible(&entry.map_err(FsError::Io)?.file_name()) {
                                return Ok(true);
                            }
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(FsError::Io(e)),
                }
            }
        }
        Ok(false)
    }

    /// Would [`FsCore::rmdir`] remove the directory `path` now? Answers
    /// exactly what `rmdir` would answer — `DirectoryNotEmpty`, `NotFound`,
    /// `NotADirectory`, `AccessDenied`, … or `Ok` — without changing
    /// anything.
    ///
    /// For a caller that must report the refusal before the removal happens:
    /// on Windows a delete disposition (`FileDispositionInformation{,Ex}`,
    /// `SetFileInformationByHandle(FileDispositionInfo{,Ex})`) is refused at
    /// the set call when the directory is not empty — NTFS fails it
    /// `STATUS_DIRECTORY_NOT_EMPTY`
    /// (<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>)
    /// — while the removal itself runs only when the last handle closes, and
    /// a close cannot fail. The interpose daemon (`Request::RmdirCheck`) and
    /// the WinFsp adapter (`SetDelete`) ask this at the set call, and the
    /// close later runs `rmdir` itself: one rule, one implementation
    /// (`FsCore::plan_rmdir`).
    pub fn check_rmdir(&self, pid: &PID, path: &Path) -> FsResult<()> {
        self.plan_rmdir(pid, path).map(|_| ())
    }

    pub fn rmdir(&self, pid: &PID, path: &Path) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        let (path, plan) = self.plan_rmdir(pid, path)?;
        let path: &Path = &path;
        match plan {
            RmdirPlan::Host(host_path) => match std::fs::remove_dir(&host_path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Err(FsError::NotFound),
                Err(e) => Err(FsError::Io(e)),
            },
            RmdirPlan::Node {
                node_id,
                parent_id,
                name,
                branch,
            } => {
                self.unlink_child_from_parent(nscope, parent_id, &name);
                self.remove_backstore_dir_for_path(path);
                self.record_interpose_backstore_tombstone(pid, path);
                self.branch_object_left(branch, path, None);

                // Remove the directory node itself to avoid leaking nodes
                {
                    let mut nodes = self.nodes.lock().unwrap();
                    nodes.remove(nscope, &node_id);
                }

                // Emit event
                let path_str = path.to_string_lossy().to_string();
                #[cfg(feature = "events")]
                self.emit_event(EventKind::Removed { path: path_str });

                Ok(())
            }
            RmdirPlan::LowerLink => {
                self.record_whiteout(pid, path);
                Ok(())
            }
            RmdirPlan::LowerDir => {
                self.remove_backstore_dir_for_path(path);
                self.record_whiteout(pid, path);
                Ok(())
            }
        }
    }

    /// Decide what [`FsCore::rmdir`] does to remove `path`, or why it
    /// refuses, without changing anything. Returns the path with the
    /// branch's links expanded, which is the one the removal acts on.
    ///
    /// Every refusal `rmdir` can give is made here, so [`FsCore::check_rmdir`]
    /// answers as `rmdir` would. A directory only the lower layer has is
    /// judged as `unlink` judges such a file, by the directory that holds
    /// it, and nothing is copied up for that
    /// ([`Self::check_lower_object_removal`]).
    fn plan_rmdir(&self, pid: &PID, path: &Path) -> FsResult<(PathBuf, RmdirPlan)> {
        let nscope = self.branch_for_process(pid);
        // Links in the branch are followed before classification (M2).
        let expanded = self.expand_links_for(pid, path, false)?;
        let path: &Path = &expanded;
        // Interpose mode: writable carve-outs (`/tmp`, `~/.cache`, …) are
        // created on the host by `mkdir`'s carve-out branch, so their
        // removal must also go straight to the host filesystem. Without
        // this, `resolve_path` returns `PathOutsideWorkspace` and the old
        // `Err(e) => Err(e)` arm surfaced EPERM/EACCES — `rm -rf` of a
        // tree the sandbox created under `/tmp` failed on every
        // directory. Symmetric with the `unlink`/`mkdir` carve-out
        // branches. Blacklisted/read-only paths stay denied.
        if self.interposed() {
            let branch_id = self.branch_for_process(pid);
            match self.classify_path(branch_id, path) {
                PathCategory::Blacklisted => return Err(FsError::AccessDenied),
                PathCategory::ReadOnlyPassthrough => {
                    return Err(FsError::AccessDenied);
                }
                PathCategory::OverlayBackedCache => {
                    // Spec §5.2 row 2: mutate the session upper only, never
                    // the host cache directory.  If the upper doesn't
                    // exist, surface NotFound rather than removing the host
                    // directory — a subsequent read would then still see
                    // the host copy.
                    let backstore = self.backstore.as_ref().ok_or(FsError::Unsupported)?;
                    let upper_path = if backstore.root_path().as_os_str().is_empty() {
                        path.to_path_buf()
                    } else {
                        let rel = path.strip_prefix(std::path::MAIN_SEPARATOR_STR).unwrap_or(path);
                        backstore.root_path().join(rel)
                    };
                    Self::check_host_rmdir(&upper_path)?;
                    return Ok((expanded.clone(), RmdirPlan::Host(upper_path)));
                }
                PathCategory::WritableCarveout => {
                    Self::check_host_rmdir(path)?;
                    return Ok((expanded.clone(), RmdirPlan::Host(path.to_path_buf())));
                }
                PathCategory::Workspace => {
                    // Fall through to normal VFS handling below.
                }
            }
        }

        match self.resolve_path(pid, path) {
            Ok((node_id, parent_info)) => {
                let Some((parent_id, name)) = parent_info else {
                    return Err(FsError::Busy); // Can't rmdir the root / mount point
                };

                let node = {
                    let nodes = self.nodes.lock().unwrap();
                    nodes.get(nscope, &node_id).cloned().ok_or(FsError::NotFound)?
                };

                let branch_id = self.branch_for_process(pid);
                match &node.kind {
                    // Empty in the branch's merged view: a directory node
                    // over a lower directory also holds what the lower one
                    // still shows.
                    NodeKind::Directory { children } => {
                        if self.branch_directory_has_entries(branch_id, path, Some(children))? {
                            return Err(FsError::DirectoryNotEmpty);
                        }
                    }
                    // `RemoveDirectoryW` removes a directory symbolic link
                    // or a junction itself, never its target.
                    NodeKind::Symlink { kind, .. } if kind.is_directory() => {}
                    _ => return Err(FsError::NotADirectory),
                }

                self.check_dir_permissions(
                    self.branch_for_process(pid),
                    pid,
                    parent_id,
                    Some(&node),
                )?;

                Ok((
                    expanded.clone(),
                    RmdirPlan::Node {
                        node_id,
                        parent_id,
                        name,
                        branch: branch_id,
                    },
                ))
            }
            Err(FsError::NotFound) => {
                // Directory not in upper layer — record whiteout if it exists in lower
                if self.lower_visible(pid, path) {
                    if let Some(lower_fs) = &self.lower_fs {
                        if let Ok(attrs) = lower_fs.stat(path) {
                            // A directory link of the lower layer is removed
                            // itself, as `RemoveDirectoryW` removes a link
                            // node above — never its target, so what the
                            // target holds does not count.
                            let is_link = attrs.is_symlink;
                            if is_link && self.lower_link_kind(path).is_directory() {
                                self.check_lower_object_removal(nscope, pid, path, &attrs)?;
                                return Ok((expanded.clone(), RmdirPlan::LowerLink));
                            }
                            // A plain directory only the lower layer has is
                            // removed only when empty in the branch's view:
                            // every lower entry whited out, nothing created
                            // in the branch under it. Then, as a directory
                            // of the branch is (above), only by a caller
                            // that may remove its name: until 2026-12-12
                            // nothing asked.
                            if attrs.is_dir && !is_link {
                                let branch_id = self.branch_for_process(pid);
                                if self.branch_directory_has_entries(branch_id, path, None)? {
                                    return Err(FsError::DirectoryNotEmpty);
                                }
                                self.check_lower_object_removal(nscope, pid, path, &attrs)?;
                                return Ok((expanded.clone(), RmdirPlan::LowerDir));
                            }
                        }
                    }
                }
                Err(FsError::NotFound)
            }
            Err(e) => Err(e),
        }
    }

    /// Would `std::fs::remove_dir` remove the host directory `path` — the
    /// removal `rmdir` makes in a writable carve-out or an overlay-backed
    /// cache? (The WinFsp adapter passes a carve-out delete to the host,
    /// which judges it itself.) It fails
    /// for a name that does not exist, a non-directory and a directory with
    /// an entry; a directory link is removed itself, so what its target
    /// holds does not count. Changes nothing.
    pub fn check_host_rmdir(path: &Path) -> FsResult<()> {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(FsError::NotFound),
            Err(e) => return Err(FsError::Io(e)),
        };
        if meta.file_type().is_symlink() {
            return Ok(());
        }
        if !meta.is_dir() {
            return Err(FsError::NotADirectory);
        }
        let mut entries = std::fs::read_dir(path).map_err(FsError::Io)?;
        match entries.next() {
            None => Ok(()),
            Some(Ok(_)) => Err(FsError::DirectoryNotEmpty),
            Some(Err(e)) => Err(FsError::Io(e)),
        }
    }

    // Optional readdir+ that includes attributes without extra getattr calls (libfuse pattern)
    pub fn readdir_plus(&self, pid: &PID, path: &Path) -> FsResult<Vec<(DirEntry, Attributes)>> {
        let nscope = self.branch_for_process(pid);
        // Check if there's an upper directory
        match self.resolve_path(pid, path) {
            Ok((node_id, _)) => {
                let nodes = self.nodes.lock().unwrap();
                let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;

                match &node.kind {
                    NodeKind::Directory { children } => {
                        if self.config.security.enforce_posix_permissions {
                            if let Some(user) = self.user_for_process(pid) {
                                if !self.allowed_for_user(node, &user, true, false, true) {
                                    return Err(FsError::AccessDenied);
                                }
                            }
                        }

                        // In overlay mode with unsealed branch, merge upper and lower entries.
                        // For sealed branches (Eager), only show upper entries.
                        if self.should_fallback_to_lower(pid) {
                            return self.readdir_plus_overlay(
                                pid,
                                path,
                                children,
                                nodes.table(nscope).ok_or(FsError::NotFound)?,
                            );
                        }

                        // Non-overlay or sealed branch: just upper entries
                        return self.readdir_plus_upper_only(
                            children,
                            nodes.table(nscope).ok_or(FsError::NotFound)?,
                        );
                    }
                    NodeKind::File { .. } => return Err(FsError::NotADirectory),
                    NodeKind::Symlink { .. } => return Err(FsError::NotADirectory),
                }
            }
            Err(FsError::NotFound) => {
                // fall through to lower filesystem handling
            }
            Err(e) => return Err(e),
        }

        // No upper entry, check lower filesystem in overlay mode (only for unsealed branches)
        if self.lower_visible(pid, path) {
            if let Some(lower_fs) = &self.lower_fs {
                let lower_entries =
                    self.lower_entries_in_branch(self.branch_for_process(pid), path)?;
                // See `readdir_plus_overlay` for why the key is folded.
                let cs = self.case_sensitivity();
                let mut entries = HashMap::new();
                for entry in lower_entries {
                    let entry_path = path.join(&entry.name);
                    if let Ok(attrs) = lower_fs.stat(&entry_path) {
                        entries.insert(crate::casefold::fold_key(&entry.name, cs), (entry, attrs));
                    }
                }
                self.merge_backstore_dir_entries(pid, path, &mut entries);
                let mut result: Vec<_> = entries.into_values().collect();
                result.sort_by(|a, b| a.0.name.cmp(&b.0.name));
                return Ok(result);
            }
        }

        Err(FsError::NotFound)
    }

    fn readdir_plus_upper_only(
        &self,
        children: &HashMap<String, NodeId>,
        nodes: &crate::node_tables::NodeMap,
    ) -> FsResult<Vec<(DirEntry, Attributes)>> {
        // Collect and sort child names for stable ordering
        let mut names: Vec<_> = children.keys().cloned().collect();
        names.sort();

        let mut entries = Vec::new();
        for name in names {
            let child_id = children.get(&name).ok_or(FsError::NotFound)?;
            let child_node = nodes.get(child_id).ok_or(FsError::NotFound)?;
            let (is_dir, is_symlink, len) = match &child_node.kind {
                NodeKind::Directory { .. } => (true, false, 0),
                NodeKind::File { streams } => {
                    // Size is the size of the unnamed stream
                    let size = streams.get("").map(|stream| stream.size).unwrap_or(0);
                    (false, false, size)
                }
                NodeKind::Symlink { target, .. } => (false, true, target.len() as u64),
            };

            let dir_entry = DirEntry {
                name,
                is_dir,
                is_symlink,
                len,
                link_kind: Self::node_link_kind(child_node),
            };

            let perm_bits = child_node.mode & 0o777;
            let attributes = Attributes {
                len,
                times: child_node.times,
                uid: child_node.uid,
                gid: child_node.gid,
                is_dir,
                is_symlink,
                special_kind: child_node.special_kind.clone(),
                nlink: child_node.nlink,
                mode_user: FileMode {
                    read: (perm_bits & 0o400) != 0,
                    write: (perm_bits & 0o200) != 0,
                    exec: (perm_bits & 0o100) != 0,
                },
                mode_group: FileMode {
                    read: (perm_bits & 0o040) != 0,
                    write: (perm_bits & 0o020) != 0,
                    exec: (perm_bits & 0o010) != 0,
                },
                mode_other: FileMode {
                    read: (perm_bits & 0o004) != 0,
                    write: (perm_bits & 0o002) != 0,
                    exec: (perm_bits & 0o001) != 0,
                },
                mode_bits: child_node.mode,
            };

            entries.push((dir_entry, attributes));
        }
        Ok(entries)
    }

    fn readdir_plus_overlay(
        &self,
        pid: &PID,
        path: &Path,
        upper_children: &HashMap<String, NodeId>,
        nodes: &crate::node_tables::NodeMap,
    ) -> FsResult<Vec<(DirEntry, Attributes)>> {
        // Keyed by `casefold::fold_key`, NOT by the raw name: "upper shadows
        // lower" has to hold under the configured case policy.  With an
        // exact-name key under `InsensitivePreserving`, a `config` in the
        // lower layer and a `CoNfIg` written into the upper layer both
        // survive the merge and the directory lists one file twice — the
        // `git init` symptom.  Each value keeps the winning entry's own
        // `DirEntry.name`, which is the case-*preserving* half.
        let cs = self.case_sensitivity();
        let mut entries = HashMap::new();

        // Add lower entries first (if any): none when the branch took this
        // directory's name from the lower layer (an opaque directory), and
        // never the names it whited out (`lower_entries_in_branch`).
        if let Some(lower_fs) = &self.lower_fs {
            if let Ok(lower_dir_entries) =
                self.lower_entries_in_branch(self.branch_for_process(pid), path)
            {
                for entry in lower_dir_entries {
                    let entry_path = path.join(&entry.name);
                    if let Ok(attrs) = lower_fs.stat(&entry_path) {
                        entries.insert(crate::casefold::fold_key(&entry.name, cs), (entry, attrs));
                    }
                }
            }
        }

        self.merge_backstore_dir_entries(pid, path, &mut entries);

        // Add/override with upper entries
        for (name, child_id) in upper_children {
            if let Some(child_node) = nodes.get(child_id) {
                let (is_dir, is_symlink, len) = match &child_node.kind {
                    NodeKind::Directory { .. } => (true, false, 0),
                    NodeKind::File { streams } => {
                        // Size is the size of the unnamed stream
                        let size = streams.get("").map(|stream| stream.size).unwrap_or(0);
                        (false, false, size)
                    }
                    NodeKind::Symlink { target, .. } => (false, true, target.len() as u64),
                };

                let dir_entry = DirEntry {
                    name: name.clone(),
                    is_dir,
                    is_symlink,
                    len,
                    link_kind: Self::node_link_kind(child_node),
                };

                let perm_bits = child_node.mode & 0o777;
                let attributes = Attributes {
                    len,
                    times: child_node.times,
                    uid: child_node.uid,
                    gid: child_node.gid,
                    is_dir,
                    is_symlink,
                    special_kind: child_node.special_kind.clone(),
                    nlink: child_node.nlink,
                    mode_user: FileMode {
                        read: (perm_bits & 0o400) != 0,
                        write: (perm_bits & 0o200) != 0,
                        exec: (perm_bits & 0o100) != 0,
                    },
                    mode_group: FileMode {
                        read: (perm_bits & 0o040) != 0,
                        write: (perm_bits & 0o020) != 0,
                        exec: (perm_bits & 0o010) != 0,
                    },
                    mode_other: FileMode {
                        read: (perm_bits & 0o004) != 0,
                        write: (perm_bits & 0o002) != 0,
                        exec: (perm_bits & 0o001) != 0,
                    },
                    mode_bits: child_node.mode,
                };

                entries.insert(crate::casefold::fold_key(name, cs), (dir_entry, attributes));
            }
        }

        // Convert to sorted vector
        let mut result: Vec<_> = entries.into_values().collect();
        result.sort_by(|a, b| a.0.name.cmp(&b.0.name));
        Ok(result)
    }

    /// Like `readdir_plus`, but yields each entry's raw name bytes for adapters
    /// that must reproduce names exactly (a name is bytes on POSIX, not
    /// necessarily valid UTF-8).
    ///
    /// Delegates to `readdir_plus` and substitutes raw bytes afterwards, rather
    /// than walking the directory itself. It used to have its own traversal that
    /// read ONLY the upper layer, so any adapter calling it saw no lower-layer
    /// entries at all: on an overlay mount, `ls` at the FSKit mount root omitted
    /// every pass-through file (`test_overlay_readdir_merge`,
    /// `test_overlay_comprehensive`). Overlay policy — whiteouts, backstore
    /// merge, upper-shadows-lower — now exists in exactly one place, so the two
    /// entry points cannot disagree again.
    pub fn readdir_plus_raw(&self, pid: &PID, path: &Path) -> FsResult<Vec<(Vec<u8>, Attributes)>> {
        // Each entry by the name its key decodes to (`raw_name_of_key`): the
        // bytes a by-id create was given, or the UTF-8 name every other
        // entry, the lower layer's included, has.
        //
        // Until 2026-12-12 an entry was listed by its node's
        // `user.agentharborfs.rawname` extended attribute when it had one:
        // a rename left the old name there, so the renamed entry was listed
        // by it, beside a new entry made with it; and any process could set
        // it on any entry.
        Ok(self
            .readdir_plus(pid, path)?
            .into_iter()
            .map(|(entry, attrs)| (Self::raw_name_of_key(&entry.name), attrs))
            .collect())
    }

    /// Open a directory handle
    pub fn opendir(&self, pid: &PID, path: &Path) -> FsResult<HandleId> {
        let nscope = self.branch_for_process(pid);
        // Links in the branch are followed before classification (M2).
        let expanded = self.expand_links_for(pid, path, true)?;
        let path: &Path = &expanded;
        // Path classification is only used in interpose mode where paths come from
        // real syscalls and may be outside the workspace. In non-interpose (FUSE) mode,
        // all paths are VFS paths within the virtual filesystem.
        if self.interposed() {
            let branch_id = self.branch_for_process(pid);
            let category = self.classify_path(branch_id, path);

            match category {
                PathCategory::Blacklisted => {
                    return Err(FsError::AccessDenied);
                }
                PathCategory::OverlayBackedCache
                | PathCategory::WritableCarveout
                | PathCategory::ReadOnlyPassthrough => {
                    // The directory is listed from the host filesystem, at
                    // the first read of the handle (`DirListing`).  For
                    // OverlayBackedCache we prefer the session upper if the
                    // directory has been materialized there (writes copy-up
                    // into it), otherwise the host cache directory is
                    // enumerated so pre-existing entries remain visible.
                    let listed_dir = if matches!(category, PathCategory::OverlayBackedCache) {
                        let upper_path = self.backstore.as_ref().and_then(|bs| {
                            if bs.root_path().as_os_str().is_empty() {
                                None
                            } else {
                                let rel = path
                                    .strip_prefix(std::path::MAIN_SEPARATOR_STR)
                                    .unwrap_or(path);
                                let up = bs.root_path().join(rel);
                                if up.is_dir() { Some(up) } else { None }
                            }
                        });
                        upper_path.unwrap_or_else(|| path.to_path_buf())
                    } else {
                        path.to_path_buf()
                    };
                    // What the open itself finds out, as a host open does:
                    // a missing name, one the caller may not read, or an
                    // object that is not a directory.
                    Self::check_host_dir_listable(&listed_dir)?;

                    // Create a dummy node ID for outside-workspace directories
                    let node_id = NodeId(0);

                    // Create directory handle
                    let handle_id = self.allocate_handle_id();
                    let handle = Handle {
                        id: handle_id,
                        owner: pid.0,
                        branch: nscope,
                        node_id,
                        path: self.handle_path_for_events(path),
                        kind: HandleType::Directory {
                            position: 0,
                            listing: DirListing::Deferred(DirListingSource::Host(listed_dir)),
                            listed: None,
                            deleted: false,
                        },
                    };

                    self.insert_handle(handle)?;
                    return Ok(handle_id);
                }
                PathCategory::Workspace => {
                    // Fall through to normal VFS handling below
                }
            }
        }

        // Normal VFS path handling (non-interpose mode or workspace paths in interpose mode).
        // Lower-only directories are valid in lazy overlay mode; `readdir_plus`
        // already merges lower and upper entries, so don't reject a path just
        // because it has not been materialized into the VFS tree yet.
        let node_id = match self.resolve_path(pid, path) {
            Ok((node_id, _)) => Some(node_id),
            Err(FsError::NotFound) if self.lower_visible(pid, path) => None,
            Err(e) => return Err(e),
        };

        // Permission check for read access
        if let (true, Some(node_id)) = (self.config.security.enforce_posix_permissions, node_id) {
            let Some(user) = self.user_for_process(pid) else {
                return Err(FsError::AccessDenied);
            };
            let nodes = self.nodes.lock().unwrap();
            let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
            let allow = self.allowed_for_user(node, &user, true, false, false);
            self.log_permission_event(
                "opendir",
                Some(path),
                node,
                &user,
                true,
                false,
                false,
                None,
                None,
                None,
                allow,
            );
            if !allow {
                return Err(FsError::AccessDenied);
            }
        }

        // What a listing of it would refuse, the open refuses; the entries
        // themselves are listed at the first read of the handle
        // (`DirListing`).
        self.check_workspace_dir_listable(pid, path)?;

        // Create directory handle
        let handle_id = self.allocate_handle_id();
        let handle = Handle {
            id: handle_id,
            owner: pid.0,
            branch: nscope,
            node_id: node_id.unwrap_or(NodeId(0)),
            path: self.handle_path_for_events(path),
            kind: HandleType::Directory {
                position: 0,
                listing: DirListing::Deferred(DirListingSource::Workspace {
                    pid: *pid,
                    path: path.to_path_buf(),
                }),
                listed: self
                    .effective_vfs_path(path)
                    .ok()
                    .map(|dir| (self.branch_for_process(pid), dir)),
                deleted: false,
            },
        };

        self.insert_handle(handle)?;
        Ok(handle_id)
    }

    /// Read from a directory handle
    pub fn readdir(&self, _pid: &PID, handle_id: HandleId) -> FsResult<Option<DirEntry>> {
        self.take_dir_listing(handle_id)?;
        let mut handles = self.handles.lock().unwrap();
        let handle = handles.get_mut(&handle_id).ok_or(FsError::InvalidArgument)?;

        match &mut handle.kind {
            HandleType::Directory {
                position,
                listing: DirListing::Taken(entries),
                ..
            } => {
                if *position >= entries.len() {
                    Ok(None) // End of directory
                } else {
                    let entry = entries[*position].clone();
                    *position += 1;
                    Ok(Some(entry))
                }
            }
            // Listed above.
            HandleType::Directory { .. } | HandleType::File { .. } => Err(FsError::InvalidArgument),
        }
    }

    /// Drain every remaining entry from a directory handle in one call.
    ///
    /// The agentharborfs-interpose shim's `dir_read` protocol round-trips once
    /// per `opendir` and expects the full entry list back — the handle's
    /// first read lists every merged upper/lower entry at once
    /// ([`DirListing`]), so streaming them
    /// one at a time across the IPC boundary is pure overhead and was
    /// also the source of the readdir-returns-only-one-entry bug when
    /// the daemon's `handle_dir_read` wrapped a single `readdir` result
    /// in a `Vec` of length 1.
    ///
    /// Advances the handle's position to the end so a subsequent call
    /// returns an empty Vec, matching POSIX `readdir` end-of-stream
    /// semantics.
    pub fn readdir_all(&self, _pid: &PID, handle_id: HandleId) -> FsResult<Vec<DirEntry>> {
        self.take_dir_listing(handle_id)?;
        let mut handles = self.handles.lock().unwrap();
        let handle = handles.get_mut(&handle_id).ok_or(FsError::InvalidArgument)?;

        match &mut handle.kind {
            HandleType::Directory {
                position,
                listing: DirListing::Taken(entries),
                ..
            } => {
                if *position >= entries.len() {
                    return Ok(Vec::new());
                }
                let remaining = entries[*position..].to_vec();
                *position = entries.len();
                Ok(remaining)
            }
            // Listed above.
            HandleType::Directory { .. } | HandleType::File { .. } => Err(FsError::InvalidArgument),
        }
    }

    /// [`Self::readdir_all`], with the identity of the object each entry
    /// names, as an open of it reports it ([`Self::object_identity_in_branch`];
    /// `Local-Sandboxing-on-Windows.md` § 5.8 "File identity") — what a
    /// Windows listing of an identity-bearing class reports as the entry's
    /// `FileId`. Taken now, not when the directory was opened, so an entry
    /// opened (and so copied up) since reports what an open of it reports
    /// now. `None` for an entry with no identity, and for every entry of a
    /// listing outside the workspace. The lower-layer entries' identities
    /// come from one listing of the lower directory.
    pub fn readdir_all_with_identities(
        &self,
        pid: &PID,
        handle_id: HandleId,
    ) -> FsResult<Vec<(DirEntry, Option<ObjectIdentity>)>> {
        let listed = {
            let handles = self.handles.lock().unwrap();
            match &handles.get(&handle_id).ok_or(FsError::InvalidArgument)?.kind {
                HandleType::Directory { listed, .. } => listed.clone(),
                HandleType::File { .. } => return Err(FsError::InvalidArgument),
            }
        };
        let entries = self.readdir_all(pid, handle_id)?;
        let identities = match &listed {
            Some((branch, dir)) if !entries.is_empty() => {
                let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
                self.child_identities_in_branch(*branch, pid, dir, &names)
            }
            _ => vec![None; entries.len()],
        };
        Ok(entries.into_iter().zip(identities).collect())
    }

    /// Every entry of a directory handle's listing, **without** moving its
    /// cursor.
    ///
    /// The first read of the handle fixes its listing ([`DirListing`]); this
    /// returns that listing whole, whatever [`FsCore::readdir`] /
    /// [`FsCore::readdir_all`] have consumed from it.  It exists for callers
    /// whose protocol resumes by *name* rather than by position — the
    /// WinFsp adapter's `ReadDirectory`, where the file-system driver asks
    /// for "the entries after `<marker>`" and may restart from the beginning
    /// on the same handle (`FindFirstFile` after a previous enumeration,
    /// `SL_RESTART_SCAN`).  Driving such a protocol with the positional
    /// cursor loses the entry that did not fit in a full reply (the cursor
    /// has already moved past it) and returns nothing on a restart.
    pub fn readdir_snapshot(&self, _pid: &PID, handle_id: HandleId) -> FsResult<Vec<DirEntry>> {
        self.take_dir_listing(handle_id)?;
        let handles = self.handles.lock().unwrap();
        let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;
        match &handle.kind {
            HandleType::Directory {
                listing: DirListing::Taken(entries),
                ..
            } => Ok(entries.clone()),
            // Listed above.
            HandleType::Directory { .. } | HandleType::File { .. } => Err(FsError::InvalidArgument),
        }
    }

    /// List a directory handle's entries if no read of it has yet
    /// ([`DirListing`]): the first read of a handle is what lists it, as an
    /// enumeration is what lists a directory on the host. The listing is
    /// taken without the handle table locked (it locks the node table and
    /// reads the host's directories); of two first reads racing on one
    /// handle, the listing stored first is the handle's.
    fn take_dir_listing(&self, handle_id: HandleId) -> FsResult<()> {
        let (source, node_id) = {
            let handles = self.handles.lock().unwrap();
            let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;
            match &handle.kind {
                HandleType::Directory {
                    listing: DirListing::Deferred(source),
                    ..
                } => (source.clone(), handle.node_id),
                HandleType::Directory { .. } => return Ok(()),
                HandleType::File { .. } => return Err(FsError::InvalidArgument),
            }
        };
        let entries = match &source {
            // A branch directory's handle lists its own directory, wherever
            // it is named now: another open may have renamed it, or removed
            // it — removed only when empty, it lists nothing, as NTFS lists
            // a directory a POSIX-semantics delete took the name of.
            DirListingSource::Branch { branch, pid, path } if node_id != NodeId(0) => {
                match self.node_path_in_branch(*branch, pid, node_id, path) {
                    Some(now) => self.list_branch_dir(*branch, pid, &now)?,
                    None => Vec::new(),
                }
            }
            _ => self.list_dir_source(&source)?,
        };
        let mut handles = self.handles.lock().unwrap();
        if let Some(Handle {
            kind: HandleType::Directory { listing, .. },
            ..
        }) = handles.get_mut(&handle_id)
        {
            if matches!(listing, DirListing::Deferred(_)) {
                *listing = DirListing::Taken(entries);
            }
        }
        Ok(())
    }

    /// The entries of the directory `source` names, listed now, as the open
    /// that deferred them would have listed them.
    fn list_dir_source(&self, source: &DirListingSource) -> FsResult<Vec<DirEntry>> {
        match source {
            DirListingSource::Host(dir) => self.readdir_from_host_filesystem(dir),
            // A file of the lower layer fails the host directory read with
            // `ENOTDIR` / `ERROR_DIRECTORY`: report it as the structured
            // `NotADirectory` it is, as a file node of the branch is, not as
            // an I/O error — `FindFirstFileW("<file>\*")` answers
            // `ERROR_DIRECTORY` (267) on the host, not `ERROR_IO_DEVICE`.
            DirListingSource::Workspace { pid, path } => Ok(self
                .readdir_plus(pid, path)
                .map_err(|e| match e {
                    FsError::Io(err) if err.kind() == io::ErrorKind::NotADirectory => {
                        FsError::NotADirectory
                    }
                    other => other,
                })?
                .into_iter()
                .map(|(entry, _)| entry)
                .collect()),
            DirListingSource::Branch { branch, pid, path } => {
                self.list_branch_dir(*branch, pid, path)
            }
        }
    }

    /// What [`Self::opendir`] refuses for a host directory before listing
    /// it, as a host open of it does: a missing name ([`FsError::NotFound`]),
    /// one the caller may not reach ([`FsError::AccessDenied`]), an object
    /// that is not a directory ([`FsError::NotADirectory`] —
    /// `FindFirstFileW("<file>\*")` answers `ERROR_DIRECTORY` on the host).
    /// Lists nothing.
    fn check_host_dir_listable(dir: &Path) -> FsResult<()> {
        let metadata = std::fs::metadata(dir).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => FsError::NotFound,
            io::ErrorKind::PermissionDenied => FsError::AccessDenied,
            io::ErrorKind::NotADirectory => FsError::NotADirectory,
            _ => FsError::Io(e),
        })?;
        if metadata.is_dir() {
            Ok(())
        } else {
            Err(FsError::NotADirectory)
        }
    }

    /// What a listing of the workspace directory `path`
    /// ([`Self::readdir_plus`]) refuses before it reads an entry: a name
    /// not there, one that is not a directory of the branch or of the lower
    /// layer, a directory the caller may not search. Lists nothing.
    fn check_workspace_dir_listable(&self, pid: &PID, path: &Path) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        match self.resolve_path(pid, path) {
            Ok((node_id, _)) => {
                let nodes = self.nodes.lock().unwrap();
                let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
                if !matches!(node.kind, NodeKind::Directory { .. }) {
                    return Err(FsError::NotADirectory);
                }
                if self.config.security.enforce_posix_permissions {
                    if let Some(user) = self.user_for_process(pid) {
                        if !self.allowed_for_user(node, &user, true, false, true) {
                            return Err(FsError::AccessDenied);
                        }
                    }
                }
                Ok(())
            }
            Err(FsError::NotFound) if self.lower_visible(pid, path) => {
                self.check_lower_dir_listable(path)
            }
            Err(e) => Err(e),
        }
    }

    /// The lower layer's object at `path` is a directory, which a listing
    /// of it reads — or a link, which the listing follows to whatever it
    /// names, as it always has. Lists nothing.
    fn check_lower_dir_listable(&self, path: &Path) -> FsResult<()> {
        let lower_fs = self.lower_fs.as_ref().ok_or(FsError::NotFound)?;
        match lower_fs.stat(path) {
            Ok(attrs) if attrs.is_dir || attrs.is_symlink => Ok(()),
            Ok(_) => Err(FsError::NotADirectory),
            Err(FsError::Io(err)) if err.kind() == io::ErrorKind::NotADirectory => {
                Err(FsError::NotADirectory)
            }
            Err(e) => Err(e),
        }
    }

    /// Close a directory handle
    pub fn closedir(&self, _pid: &PID, handle_id: HandleId) -> FsResult<()> {
        let mut handles = self.handles.lock().unwrap();
        let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;

        // Ensure this is a directory handle
        match handle.kind {
            HandleType::Directory { .. } => {
                handles.remove(&handle_id);
                Ok(())
            }
            HandleType::File { .. } => Err(FsError::InvalidArgument),
        }
    }

    // Extended attributes operations
    pub fn xattr_get(&self, pid: &PID, path: &Path, name: &str) -> FsResult<Vec<u8>> {
        let nscope = self.branch_for_process(pid);
        match self.resolve_path(pid, path) {
            Ok((node_id, _)) => {
                let nodes = self.nodes.lock().unwrap();
                let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
                node.xattrs.get(name).cloned().ok_or(FsError::NotFound)
            }
            // A file that exists only on the lower layer has the extended
            // attributes the lower reports for it. See `xattr_list` for why a
            // lower-only file must not surface as NotFound here.
            Err(FsError::NotFound) if self.lower_visible(pid, path) => {
                let Some(lower_fs) = &self.lower_fs else {
                    return Err(FsError::NotFound);
                };
                match lower_fs.getxattr(path, name) {
                    Ok(value) => Ok(value),
                    // The lower provider models no xattrs: the file exists and
                    // simply has no such attribute (→ ENODATA, not ENOTSUP),
                    // the same answer an in-branch file with no xattr gives.
                    Err(FsError::Unsupported) => Err(FsError::NotFound),
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    }

    pub fn xattr_set(&self, pid: &PID, path: &Path, name: &str, value: &[u8]) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // Copy a lower-only file up before recording an xattr on it, as the
        // `ensure_overlay_copy_up` doc comment already lists setxattr among its
        // callers. Without this the node lookup below finds nothing for a
        // not-yet-copied-up lower file and setxattr fails ENOENT.
        self.ensure_overlay_copy_up(pid, path)?;
        let (node_id, _) = self.resolve_path(pid, path)?;
        let mut nodes = self.nodes.lock().unwrap();
        if let Some(node) = nodes.get_mut(nscope, &node_id) {
            node.xattrs.insert(name.to_string(), value.to_vec());

            // Emit Modified event for metadata change
            #[cfg(feature = "events")]
            drop(nodes); // Release lock before emitting event
            self.emit_event(EventKind::Modified {
                path: path.to_string_lossy().to_string(),
            });

            Ok(())
        } else {
            Err(FsError::NotFound)
        }
    }

    pub fn xattr_list(&self, pid: &PID, path: &Path) -> FsResult<Vec<String>> {
        let nscope = self.branch_for_process(pid);
        match self.resolve_path(pid, path) {
            Ok((node_id, _)) => {
                let nodes = self.nodes.lock().unwrap();
                let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
                Ok(node.xattrs.keys().cloned().collect())
            }
            // A file that exists only on the lower layer has no overlay node,
            // so `resolve_path` reports NotFound — but the file plainly exists,
            // and `listxattr(2)` on a file with no extended attributes must
            // return an empty list, never ENOENT. Returning NotFound here made
            // the FUSE host answer ENOENT for every lower-only entry, which GNU
            // `ls` cannot classify and renders as a `?` in the mode column of
            // every unmodified file in the workspace. Mirror getattr's lower
            // fallback and report the lower's attributes (none, for most
            // files).
            Err(FsError::NotFound) if self.lower_visible(pid, path) => {
                let Some(lower_fs) = &self.lower_fs else {
                    return Err(FsError::NotFound);
                };
                match lower_fs.listxattr(path) {
                    Ok(names) => Ok(names),
                    // The lower provider models no xattrs: the file still
                    // exists and simply has none.
                    Err(FsError::Unsupported) => Ok(Vec::new()),
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    }

    pub fn xattr_remove(&self, pid: &PID, path: &Path, name: &str) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // Copy a lower-only file up first (as setxattr does), so removexattr
        // resolves the file and reports "no such attribute" rather than
        // failing ENOENT on a pristine workspace file.
        self.ensure_overlay_copy_up(pid, path)?;
        let (node_id, _) = self.resolve_path(pid, path)?;
        let mut nodes = self.nodes.lock().unwrap();
        if let Some(node) = nodes.get_mut(nscope, &node_id) {
            if node.xattrs.remove(name).is_some() {
                // Emit Modified event for metadata change
                #[cfg(feature = "events")]
                drop(nodes); // Release lock before emitting event
                self.emit_event(EventKind::Modified {
                    path: path.to_string_lossy().to_string(),
                });

                Ok(())
            } else {
                Err(FsError::NotFound)
            }
        } else {
            Err(FsError::NotFound)
        }
    }

    // l* variants (don't follow symlinks - same as regular since we don't follow symlinks in resolve_path)
    pub fn lgetxattr(&self, pid: &PID, path: &Path, name: &str) -> FsResult<Vec<u8>> {
        self.xattr_get(pid, path, name)
    }

    pub fn lsetxattr(&self, pid: &PID, path: &Path, name: &str, value: &[u8]) -> FsResult<()> {
        self.xattr_set(pid, path, name, value)
    }

    pub fn llistxattr(&self, pid: &PID, path: &Path) -> FsResult<Vec<String>> {
        self.xattr_list(pid, path)
    }

    pub fn lremovexattr(&self, pid: &PID, path: &Path, name: &str) -> FsResult<()> {
        self.xattr_remove(pid, path, name)
    }

    // f* variants (fd-based)
    pub fn fgetxattr(&self, pid: &PID, handle_id: HandleId, name: &str) -> FsResult<Vec<u8>> {
        let nscope = self.handle_branch(handle_id)?;
        let node_id = self.get_node_id_for_handle(pid, handle_id)?;
        let nodes = self.nodes.lock().unwrap();
        let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
        node.xattrs.get(name).cloned().ok_or(FsError::NotFound)
    }

    pub fn fsetxattr(
        &self,
        pid: &PID,
        handle_id: HandleId,
        name: &str,
        value: &[u8],
    ) -> FsResult<()> {
        let nscope = self.handle_branch(handle_id)?;
        let node_id = self.get_node_id_for_handle(pid, handle_id)?;
        let mut nodes = self.nodes.lock().unwrap();
        if let Some(node) = nodes.get_mut(nscope, &node_id) {
            node.xattrs.insert(name.to_string(), value.to_vec());
            Ok(())
        } else {
            Err(FsError::NotFound)
        }
    }

    pub fn flistxattr(&self, pid: &PID, handle_id: HandleId) -> FsResult<Vec<String>> {
        let nscope = self.handle_branch(handle_id)?;
        let node_id = self.get_node_id_for_handle(pid, handle_id)?;
        let nodes = self.nodes.lock().unwrap();
        let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
        Ok(node.xattrs.keys().cloned().collect())
    }

    pub fn fremovexattr(&self, pid: &PID, handle_id: HandleId, name: &str) -> FsResult<()> {
        let nscope = self.handle_branch(handle_id)?;
        let node_id = self.get_node_id_for_handle(pid, handle_id)?;
        let mut nodes = self.nodes.lock().unwrap();
        if let Some(node) = nodes.get_mut(nscope, &node_id) {
            if node.xattrs.remove(name).is_some() {
                Ok(())
            } else {
                Err(FsError::NotFound)
            }
        } else {
            Err(FsError::NotFound)
        }
    }

    // ACL operations
    pub fn acl_get_file(&self, pid: &PID, path: &Path, acl_type: u32) -> FsResult<Vec<u8>> {
        let nscope = self.branch_for_process(pid);
        let (node_id, _) = self.resolve_path(pid, path)?;
        let nodes = self.nodes.lock().unwrap();
        let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
        node.acls.get(&acl_type).cloned().ok_or(FsError::NotFound)
    }

    pub fn acl_set_file(
        &self,
        pid: &PID,
        path: &Path,
        acl_type: u32,
        acl_data: &[u8],
    ) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        let (node_id, _) = self.resolve_path(pid, path)?;
        let mut nodes = self.nodes.lock().unwrap();
        if let Some(node) = nodes.get_mut(nscope, &node_id) {
            node.acls.insert(acl_type, acl_data.to_vec());
            Ok(())
        } else {
            Err(FsError::NotFound)
        }
    }

    pub fn acl_get_fd(&self, pid: &PID, handle_id: HandleId, acl_type: u32) -> FsResult<Vec<u8>> {
        let nscope = self.handle_branch(handle_id)?;
        let node_id = self.get_node_id_for_handle(pid, handle_id)?;
        let nodes = self.nodes.lock().unwrap();
        let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
        node.acls.get(&acl_type).cloned().ok_or(FsError::NotFound)
    }

    pub fn acl_set_fd(
        &self,
        pid: &PID,
        handle_id: HandleId,
        acl_type: u32,
        acl_data: &[u8],
    ) -> FsResult<()> {
        let nscope = self.handle_branch(handle_id)?;
        let node_id = self.get_node_id_for_handle(pid, handle_id)?;
        let mut nodes = self.nodes.lock().unwrap();
        if let Some(node) = nodes.get_mut(nscope, &node_id) {
            node.acls.insert(acl_type, acl_data.to_vec());
            Ok(())
        } else {
            Err(FsError::NotFound)
        }
    }

    pub fn acl_delete_def_file(&self, pid: &PID, path: &Path) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        let (node_id, _) = self.resolve_path(pid, path)?;
        let mut nodes = self.nodes.lock().unwrap();
        if let Some(node) = nodes.get_mut(nscope, &node_id) {
            // Remove default ACLs (ACL_TYPE_DEFAULT)
            node.acls.remove(&1); // ACL_TYPE_DEFAULT = 1 on macOS
            Ok(())
        } else {
            Err(FsError::NotFound)
        }
    }

    // File flags operations
    pub fn chflags(&self, _pid: &PID, path: &Path, flags: u32) -> FsResult<()> {
        let nscope = self.branch_for_process(_pid);
        let (node_id, _) = self.resolve_path(_pid, path)?;
        let mut nodes = self.nodes.lock().unwrap();
        if let Some(node) = nodes.get_mut(nscope, &node_id) {
            node.flags = flags;
            Ok(())
        } else {
            Err(FsError::NotFound)
        }
    }

    pub fn lchflags(&self, pid: &PID, path: &Path, flags: u32) -> FsResult<()> {
        // lchflags doesn't follow symlinks, same as chflags in our implementation
        self.chflags(pid, path, flags)
    }

    pub fn fchflags(&self, pid: &PID, handle_id: HandleId, flags: u32) -> FsResult<()> {
        let nscope = self.handle_branch(handle_id)?;
        let node_id = self.get_node_id_for_handle(pid, handle_id)?;
        let mut nodes = self.nodes.lock().unwrap();
        if let Some(node) = nodes.get_mut(nscope, &node_id) {
            node.flags = flags;
            Ok(())
        } else {
            Err(FsError::NotFound)
        }
    }

    // getattrlist/setattrlist operations (macOS bulk attribute operations)
    pub fn getattrlist(
        &self,
        pid: &PID,
        path: &Path,
        _attr_list: &[u8],
        _options: u32,
    ) -> FsResult<Vec<u8>> {
        let nscope = self.branch_for_process(pid);
        // Resolve the path to get node information
        let (node_id, _) = self.resolve_path(pid, path)?;

        let nodes = self.nodes.lock().unwrap();
        let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;

        // Compute attributes directly to avoid deadlock
        let (len, is_dir, is_symlink) = match &node.kind {
            NodeKind::File { streams } => {
                let size = streams.get("").map(|stream| stream.size).unwrap_or(0);
                (size, false, false)
            }
            NodeKind::Directory { .. } => (0, true, false),
            NodeKind::Symlink { target, .. } => (target.len() as u64, false, true),
        };

        let perm_bits = node.mode & 0o777;

        let stat_data = Attributes {
            len,
            times: node.times,
            uid: node.uid,
            gid: node.gid,
            is_dir,
            is_symlink,
            special_kind: node.special_kind.clone(),
            nlink: node.nlink,
            mode_user: FileMode {
                read: (perm_bits & 0o400) != 0,
                write: (perm_bits & 0o200) != 0,
                exec: (perm_bits & 0o100) != 0,
            },
            mode_group: FileMode {
                read: (perm_bits & 0o040) != 0,
                write: (perm_bits & 0o020) != 0,
                exec: (perm_bits & 0o010) != 0,
            },
            mode_other: FileMode {
                read: (perm_bits & 0o004) != 0,
                write: (perm_bits & 0o002) != 0,
                exec: (perm_bits & 0o001) != 0,
            },
            mode_bits: node.mode,
        };

        // For now, implement a basic version that returns stat-like information
        // In a full implementation, this would parse the attr_list and return
        // the requested attributes in the macOS format

        // Simple implementation: return the stat data as bytes
        // This is a placeholder - real implementation would need to handle
        // the complex macOS attrlist format properly
        let mut result = Vec::new();

        // Add basic file stat information
        result.extend_from_slice(&stat_data.len.to_le_bytes());
        result.extend_from_slice(&stat_data.mode().to_le_bytes());
        result.extend_from_slice(&stat_data.uid.to_le_bytes());
        result.extend_from_slice(&stat_data.gid.to_le_bytes());
        result.extend_from_slice(&(stat_data.times.atime as u64).to_le_bytes());
        result.extend_from_slice(&(stat_data.times.mtime as u64).to_le_bytes());
        result.extend_from_slice(&(stat_data.times.ctime as u64).to_le_bytes());

        // Add any xattrs if requested (simplified)
        if !node.xattrs.is_empty() {
            for (name, value) in &node.xattrs {
                if name.len() <= 255 && value.len() <= 65535 {
                    // reasonable limits
                    result.push(name.len() as u8);
                    result.extend_from_slice(name.as_bytes());
                    result.extend_from_slice(&(value.len() as u16).to_le_bytes());
                    result.extend_from_slice(value);
                }
            }
        }

        Ok(result)
    }

    pub fn setattrlist(
        &self,
        pid: &PID,
        path: &Path,
        _attr_list: &[u8],
        attr_data: &[u8],
        _options: u32,
    ) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // Resolve the path and ensure we can write to it
        let (node_id, _) = self.resolve_path(pid, path)?;

        // Permission check for write access
        if self.config.security.enforce_posix_permissions {
            if let Some(user) = self.user_for_process(pid) {
                let nodes = self.nodes.lock().unwrap();
                let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
                if !self.allowed_for_user(node, &user, false, true, false) {
                    return Err(FsError::AccessDenied);
                }
            }
        }

        // For now, implement a basic version that can set some attributes
        // In a full implementation, this would parse the attr_list and attr_data
        // according to the macOS format and set the appropriate attributes

        // Simple implementation: if attr_data has enough bytes, try to interpret
        // it as basic stat-like data and update the node accordingly
        if attr_data.len() >= 8 + 4 + 4 + 8 + 8 + 8 {
            // len + mode + uid + gid + atime + mtime + ctime
            let mut offset = 0;

            // Skip len (u64)
            offset += 8;

            // Read mode (u32)
            let mode_bytes = &attr_data[offset..offset + 4];
            let mode = u32::from_le_bytes(mode_bytes.try_into().unwrap());
            offset += 4;

            // Read uid (u32)
            let uid_bytes = &attr_data[offset..offset + 4];
            let uid = u32::from_le_bytes(uid_bytes.try_into().unwrap());
            offset += 4;

            // Read gid (u32)
            let gid_bytes = &attr_data[offset..offset + 4];
            let gid = u32::from_le_bytes(gid_bytes.try_into().unwrap());
            offset += 4;

            // Read timestamps (u64 each)
            let atime_bytes = &attr_data[offset..offset + 8];
            let atime = u64::from_le_bytes(atime_bytes.try_into().unwrap());
            offset += 8;

            let mtime_bytes = &attr_data[offset..offset + 8];
            let mtime = u64::from_le_bytes(mtime_bytes.try_into().unwrap());
            offset += 8;

            let ctime_bytes = &attr_data[offset..offset + 8];
            let ctime = u64::from_le_bytes(ctime_bytes.try_into().unwrap());

            // Update the node with the new attributes
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(node) = nodes.get_mut(nscope, &node_id) {
                node.mode = mode;
                node.uid = uid;
                node.gid = gid;
                node.times.atime = atime as i64;
                node.times.atime_nsec = 0;
                node.times.mtime = mtime as i64;
                node.times.mtime_nsec = 0;
                node.times.ctime = ctime as i64;
                node.times.ctime_nsec = 0;

                // Update change time to now
                let (sec, nsec) = Self::current_time_components();
                node.times.ctime = sec;
                node.times.ctime_nsec = nsec;
            }
        }

        Ok(())
    }

    pub fn getattrlistbulk(
        &self,
        _pid: &PID,
        handle_id: HandleId,
        _attr_list: &[u8],
        _options: u32,
    ) -> FsResult<Vec<Vec<u8>>> {
        let nscope = self.handle_branch(handle_id)?;
        // Get the directory handle
        let handles = self.handles.lock().unwrap();
        let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;

        // Ensure this is a directory handle and get children
        let dir_node_id = handle.node_id;
        if !matches!(handle.kind, HandleType::Directory { .. }) {
            return Err(FsError::NotADirectory);
        }
        drop(handles);

        // Collect attributes for all directory entries
        let mut result = Vec::new();

        let nodes = self.nodes.lock().unwrap();
        if let Some(dir_node) = nodes.get(nscope, &dir_node_id) {
            if let NodeKind::Directory { children } = &dir_node.kind {
                for (name, child_node_id) in children {
                    // Get the child node data while we have the lock
                    if let Some(child_node) = nodes.get(nscope, child_node_id) {
                        // Compute attributes directly without calling get_node_attributes
                        // to avoid deadlock
                        let (len, is_dir, is_symlink) = match &child_node.kind {
                            NodeKind::File { streams } => {
                                let size = streams.get("").map(|stream| stream.size).unwrap_or(0);
                                (size, false, false)
                            }
                            NodeKind::Directory { .. } => (0, true, false),
                            NodeKind::Symlink { target, .. } => (target.len() as u64, false, true),
                        };

                        let perm_bits = child_node.mode & 0o777;

                        let attrs = Attributes {
                            len,
                            times: child_node.times,
                            uid: child_node.uid,
                            gid: child_node.gid,
                            is_dir,
                            is_symlink,
                            special_kind: child_node.special_kind.clone(),
                            nlink: child_node.nlink,
                            mode_user: FileMode {
                                read: (perm_bits & 0o400) != 0,
                                write: (perm_bits & 0o200) != 0,
                                exec: (perm_bits & 0o100) != 0,
                            },
                            mode_group: FileMode {
                                read: (perm_bits & 0o040) != 0,
                                write: (perm_bits & 0o020) != 0,
                                exec: (perm_bits & 0o010) != 0,
                            },
                            mode_other: FileMode {
                                read: (perm_bits & 0o004) != 0,
                                write: (perm_bits & 0o002) != 0,
                                exec: (perm_bits & 0o001) != 0,
                            },
                            mode_bits: child_node.mode,
                        };

                        // Format as a simple attribute record
                        // In a real implementation, this would follow the macOS attrlistbulk format
                        let mut entry_data = Vec::new();

                        // Add entry name
                        if name.len() <= 255 {
                            entry_data.push(name.len() as u8);
                            entry_data.extend_from_slice(name.as_bytes());

                            // Add basic attributes
                            entry_data.extend_from_slice(&attrs.len.to_le_bytes());
                            entry_data.extend_from_slice(&attrs.mode().to_le_bytes());
                            entry_data.extend_from_slice(&attrs.uid.to_le_bytes());
                            entry_data.extend_from_slice(&attrs.gid.to_le_bytes());

                            result.push(entry_data);
                        }
                    }
                }
            }
        }

        Ok(result)
    }

    // copyfile/clonefile operations (macOS high-level copy operations)
    pub fn copyfile(
        &self,
        pid: &PID,
        src_path: &Path,
        dst_path: &Path,
        _state: &[u8],
        _flags: u32,
    ) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // Resolve source path
        let (src_node_id, _) = self.resolve_path(pid, src_path)?;

        // Check if destination already exists
        if self.path_exists(pid, dst_path)? {
            return Err(FsError::AlreadyExists);
        }

        // Get parent directory of destination
        let dst_parent_path = dst_path.parent().ok_or(FsError::InvalidArgument)?;
        let dst_name = dst_path.file_name().and_then(|n| n.to_str()).ok_or(FsError::InvalidName)?;

        let (dst_parent_id, _) = self.resolve_path(pid, dst_parent_path)?;

        // Permission checks
        if self.config.security.enforce_posix_permissions {
            if let Some(user) = self.user_for_process(pid) {
                let nodes = self.nodes.lock().unwrap();

                // Check read access to source
                let src_node = nodes.get(nscope, &src_node_id).ok_or(FsError::NotFound)?;
                if !self.allowed_for_user(src_node, &user, true, false, false) {
                    return Err(FsError::AccessDenied);
                }

                // Check write access to destination parent
                let dst_parent_node = nodes.get(nscope, &dst_parent_id).ok_or(FsError::NotFound)?;
                if !self.allowed_for_user(dst_parent_node, &user, false, true, true) {
                    return Err(FsError::AccessDenied);
                }
            }
        }

        // Ensure source is a file
        let nodes = self.nodes.lock().unwrap();
        let src_node = nodes.get(nscope, &src_node_id).ok_or(FsError::NotFound)?;
        let src_content_id = match &src_node.kind {
            NodeKind::File { streams } => {
                streams.get("").map(|stream| stream.content_id).ok_or(FsError::NotFound)?
            }
            _ => return Err(FsError::IsADirectory),
        };
        drop(nodes);

        // Create destination file
        let dst_content_id = self.storage.clone_cow(src_content_id)?;
        let dst_node_id = self.create_file_node(nscope, dst_content_id)?;

        // Copy attributes from source to destination
        let src_attrs = {
            let nodes = self.nodes.lock().unwrap();
            nodes.get(nscope, &src_node_id).map(|node| {
                (
                    node.mode,
                    node.uid,
                    node.gid,
                    node.times,
                    node.xattrs.clone(),
                )
            })
        };

        if let Some((mode, uid, gid, times, xattrs)) = src_attrs {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(dst_node) = nodes.get_mut(nscope, &dst_node_id) {
                dst_node.mode = mode;
                dst_node.uid = uid;
                dst_node.gid = gid;
                dst_node.times = times;
                dst_node.xattrs = xattrs;
                // Note: ACLs and flags are not copied in basic implementation
            }
        }

        // Add destination to parent directory
        {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(parent_node) = nodes.get_mut(nscope, &dst_parent_id) {
                if let NodeKind::Directory { children } = &mut parent_node.kind {
                    crate::casefold::insert(
                        children,
                        dst_name.to_string(),
                        dst_node_id,
                        self.case_sensitivity(),
                    );
                }
            }
        }

        Ok(())
    }

    pub fn fcopyfile(
        &self,
        pid: &PID,
        src_handle_id: HandleId,
        dst_handle_id: HandleId,
        _state: &[u8],
        _flags: u32,
    ) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // Get source handle
        let handles = self.handles.lock().unwrap();
        let src_handle = handles.get(&src_handle_id).ok_or(FsError::InvalidArgument)?;
        let src_node_id = src_handle.node_id;

        // Ensure source is a file
        let src_content_id = match &src_handle.kind {
            HandleType::File { .. } => {
                let nodes = self.nodes.lock().unwrap();
                let src_node = nodes.get(nscope, &src_node_id).ok_or(FsError::NotFound)?;
                match &src_node.kind {
                    NodeKind::File { streams } => {
                        streams.get("").map(|stream| stream.content_id).ok_or(FsError::NotFound)?
                    }
                    _ => return Err(FsError::IsADirectory),
                }
            }
            HandleType::Directory { .. } => return Err(FsError::IsADirectory),
        };

        // Get destination handle - this should be a newly created file
        let dst_node_id = match &handles.get(&dst_handle_id) {
            Some(handle) if matches!(handle.kind, HandleType::File { .. }) => handle.node_id,
            _ => return Err(FsError::InvalidArgument),
        };
        drop(handles);

        // Permission checks
        if self.config.security.enforce_posix_permissions {
            if let Some(user) = self.user_for_process(pid) {
                let nodes = self.nodes.lock().unwrap();

                // Check read access to source
                let src_node = nodes.get(nscope, &src_node_id).ok_or(FsError::NotFound)?;
                if !self.allowed_for_user(src_node, &user, true, false, false) {
                    return Err(FsError::AccessDenied);
                }

                // Check write access to destination
                let dst_node = nodes.get(nscope, &dst_node_id).ok_or(FsError::NotFound)?;
                if !self.allowed_for_user(dst_node, &user, false, true, false) {
                    return Err(FsError::AccessDenied);
                }
            }
        }

        // Copy content using clone_cow
        let dst_content_id = self.storage.clone_cow(src_content_id)?;

        // Get source attributes
        let src_info = {
            let nodes = self.nodes.lock().unwrap();
            nodes.get(nscope, &src_node_id).and_then(|node| {
                if let NodeKind::File { streams } = &node.kind {
                    let src_size = streams.get("").map(|stream| stream.size).unwrap_or(0);
                    Some((
                        src_size,
                        node.mode,
                        node.uid,
                        node.gid,
                        node.times,
                        node.xattrs.clone(),
                    ))
                } else {
                    None
                }
            })
        };

        // Update destination file with copied content and attributes
        if let Some((src_size, mode, uid, gid, times, xattrs)) = src_info {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(dst_node) = nodes.get_mut(nscope, &dst_node_id) {
                // Update the file stream with the copied content
                if let NodeKind::File { streams } = &mut dst_node.kind {
                    streams.insert("".to_string(), StreamState::new(dst_content_id, src_size));
                }

                // Copy attributes
                dst_node.mode = mode;
                dst_node.uid = uid;
                dst_node.gid = gid;
                dst_node.times = times;
                dst_node.xattrs = xattrs;
            }
        }

        Ok(())
    }

    pub fn clonefile(
        &self,
        pid: &PID,
        src_path: &Path,
        dst_path: &Path,
        _flags: u32,
    ) -> FsResult<()> {
        // For AgentHarborFS, clonefile works the same as copyfile since we use
        // copy-on-write semantics for all file operations
        self.copyfile(pid, src_path, dst_path, &[], 0)
    }

    pub fn fclonefileat(
        &self,
        pid: &PID,
        src_dirfd: HandleId,
        src_path: &Path,
        dst_dirfd: HandleId,
        dst_path: &Path,
        _flags: u32,
    ) -> FsResult<()> {
        // For now, implement a simplified version that assumes paths are absolute
        // or relative to current working directory. Full implementation would
        // need proper directory-relative path resolution.

        // Check that the handles are valid directory handles
        let handles = self.handles.lock().unwrap();
        match handles.get(&src_dirfd) {
            Some(handle) if matches!(handle.kind, HandleType::Directory { .. }) => {}
            _ => return Err(FsError::NotADirectory),
        }
        match handles.get(&dst_dirfd) {
            Some(handle) if matches!(handle.kind, HandleType::Directory { .. }) => {}
            _ => return Err(FsError::NotADirectory),
        }
        drop(handles);

        // For simplified implementation, treat paths as if they're relative to root
        // In a full implementation, we'd need to build the full path from the directory handles
        let src_full_path = if src_path.is_absolute() {
            src_path.to_path_buf()
        } else {
            PathBuf::from("/").join(src_path)
        };

        let dst_full_path = if dst_path.is_absolute() {
            dst_path.to_path_buf()
        } else {
            PathBuf::from("/").join(dst_path)
        };

        // Use clonefile for the actual operation
        self.clonefile(pid, &src_full_path, &dst_full_path, _flags)
    }

    // Alternate Data Streams operations
    pub fn streams_list(&self, pid: &PID, path: &Path) -> FsResult<Vec<StreamSpec>> {
        let nscope = self.branch_for_process(pid);
        let (node_id, _) = self.resolve_path(pid, path)?;
        let nodes = self.nodes.lock().unwrap();
        let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;

        match &node.kind {
            NodeKind::File { streams } => {
                let mut stream_specs = Vec::new();
                for stream_name in streams.keys() {
                    if !stream_name.is_empty() {
                        // Skip the unnamed default stream
                        stream_specs.push(StreamSpec {
                            name: stream_name.clone(),
                        });
                    }
                }
                Ok(stream_specs)
            }
            NodeKind::Directory { .. } => Err(FsError::IsADirectory),
            NodeKind::Symlink { .. } => Err(FsError::InvalidArgument), // Symlinks don't have streams
        }
    }

    pub fn unlink(&self, pid: &PID, path: &Path) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // Links in the branch are followed before classification (M2).
        let expanded = self.expand_links_for(pid, path, false)?;
        let path: &Path = &expanded;
        // Interpose mode: writable carve-outs (`/tmp`, `~/.cache`, …) live
        // outside the workspace VFS tree, so `resolve_path` below returns
        // `PathOutsideWorkspace` for them and the old `Err(e) => Err(e)`
        // arm surfaced that as EPERM/EACCES — `rm` of any file the
        // sandbox created under `/tmp` failed even though the file and its
        // parent are caller-owned. Route carve-out unlinks straight to the
        // host filesystem, mirroring the `WritableCarveout` branches in
        // `mkdir`/`rmdir`/`fd_open`. Blacklisted paths stay denied.
        if self.interposed() {
            let branch_id = self.branch_for_process(pid);
            match self.classify_path(branch_id, path) {
                PathCategory::Blacklisted => return Err(FsError::AccessDenied),
                PathCategory::ReadOnlyPassthrough => {
                    return Err(FsError::AccessDenied);
                }
                PathCategory::OverlayBackedCache => {
                    // Spec §5.2 row 2: mutate the session upper only, never
                    // the host cache file.  If the upper doesn't have the
                    // file, surface NotFound; a subsequent read still sees
                    // the host copy.  Sibling directory handling matches
                    // the WritableCarveout arm.
                    let backstore = self.backstore.as_ref().ok_or(FsError::Unsupported)?;
                    let upper_path = if backstore.root_path().as_os_str().is_empty() {
                        path.to_path_buf()
                    } else {
                        let rel = path.strip_prefix(std::path::MAIN_SEPARATOR_STR).unwrap_or(path);
                        backstore.root_path().join(rel)
                    };
                    if let Ok(meta) = std::fs::symlink_metadata(&upper_path) {
                        if meta.is_dir() {
                            return Err(FsError::IsADirectory);
                        }
                    }
                    return match std::fs::remove_file(&upper_path) {
                        Ok(()) => Ok(()),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(FsError::NotFound),
                        Err(e) => Err(FsError::Io(e)),
                    };
                }
                PathCategory::WritableCarveout => {
                    // A directory here must surface `IsADirectory` so the
                    // daemon's POSIX `remove()` handler falls back to
                    // `rmdir` (it keys the fallback off that error).
                    if let Ok(meta) = std::fs::symlink_metadata(path) {
                        if meta.is_dir() {
                            return Err(FsError::IsADirectory);
                        }
                    }
                    return match std::fs::remove_file(path) {
                        Ok(()) => Ok(()),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(FsError::NotFound),
                        Err(e) => Err(FsError::Io(e)),
                    };
                }
                PathCategory::Workspace => {
                    // Fall through to normal VFS handling below.
                }
            }
        }

        match self.resolve_path(pid, path) {
            Ok((node_id, parent_info)) => {
                let Some((parent_id, name)) = parent_info else {
                    return Err(FsError::InvalidArgument); // Can't unlink root
                };

                let node = {
                    let nodes = self.nodes.lock().unwrap();
                    nodes.get(nscope, &node_id).cloned().ok_or(FsError::NotFound)?
                };

                if let NodeKind::Directory { .. } = &node.kind {
                    return Err(FsError::IsADirectory);
                }
                self.check_dir_permissions(
                    self.branch_for_process(pid),
                    pid,
                    parent_id,
                    Some(&node),
                )?;
                self.remove_interpose_upper_file(path)?;

                let mut handles = self.handles.lock().unwrap();
                let has_open_handles = handles.values().any(|h| h.node_id == node_id);
                let remaining_links = self.decrement_link_count(nscope, node_id);

                if has_open_handles {
                    // Mark all file handles to this file as deleted
                    for handle in handles.values_mut() {
                        if handle.node_id == node_id {
                            if let HandleType::File { deleted, .. } = &mut handle.kind {
                                *deleted = true;
                            }
                        }
                    }
                }
                drop(handles);

                let (sec, nsec) = FsCore::current_time_components();
                {
                    let mut nodes = self.nodes.lock().unwrap();
                    if let Some(node) = nodes.get_mut(nscope, &node_id) {
                        node.times.ctime = sec;
                        node.times.ctime_nsec = nsec;
                    }
                    if remaining_links == 0 && !has_open_handles {
                        // No open handles and no more directory links, remove immediately
                        nodes.remove(nscope, &node_id);
                    }
                }

                self.unlink_child_from_parent(nscope, parent_id, &name);
                self.remove_backstore_file_for_path(path);
                self.record_interpose_backstore_tombstone(pid, path);

                // If the file also exists in the lower layer, record a whiteout
                // so that stat/readdir don't fall back and "resurrect" the lower entry.
                self.branch_object_left(self.branch_for_process(pid), path, None);

                // Emit event
                let path_str = path.to_string_lossy().to_string();
                #[cfg(feature = "events")]
                self.emit_event(EventKind::Removed { path: path_str });

                Ok(())
            }
            Err(FsError::NotFound) => {
                // Not in the upper layer: an object only the lower layer has
                // is removed as one of the branch is. A directory is not
                // `unlink`'s to remove, as a directory node is not (above;
                // `unlink_in_branch`): until 2026-12-12 it was whited out
                // here, and with it everything below it, whatever the
                // directories there allow and however full they are. A file
                // is whited out once the caller may remove its name from
                // the directory that holds it.
                if let Ok(attrs) = self.lower_stat_in_branch(nscope, path) {
                    if attrs.is_dir && !attrs.is_symlink {
                        return Err(FsError::IsADirectory);
                    }
                    self.check_lower_object_removal(nscope, pid, path, &attrs)?;
                    self.record_whiteout(pid, path);
                    return Ok(());
                }
                Err(FsError::NotFound)
            }
            Err(e) => Err(e),
        }
    }

    /// Public helper to resolve path and return internal IDs for FFI consumers
    pub fn resolve_path_public(&self, pid: &PID, path: &Path) -> FsResult<(u64, Option<u64>)> {
        let (node_id, parent_info) = self.resolve_path(pid, path)?;
        let parent_id = parent_info.map(|(pid, _name)| pid.0);
        Ok((node_id.0, parent_id))
    }

    /// Public helper to resolve path within a specific branch (for FSKit /branches/<id>/path)
    pub fn resolve_path_in_branch_public(
        &self,
        branch_id: BranchId,
        pid: &PID,
        path: &Path,
    ) -> FsResult<(u64, Option<u64>)> {
        let user_opt = self.user_for_process(pid);
        let (node_id, parent_info) = self.resolve_path_impl(branch_id, path, user_opt)?;
        let parent_id = parent_info.map(|(pid, _name)| pid.0);
        Ok((node_id.0, parent_id))
    }

    /// Get the content ID and physical extent for a file in a branch.
    /// Used by kernel-assisted I/O to report file locations on the backing device.
    ///
    /// Returns a vector of (device_offset, length) pairs representing the physical
    /// extents that cover the requested byte range. Returns an empty vector if the
    /// backend does not support physical extent mapping.
    pub fn get_file_physical_extent(
        &self,
        branch_id: BranchId,
        path: &Path,
        offset: u64,
        length: u64,
    ) -> FsResult<Vec<(u64, u64)>> {
        let (node_id, _) = self.resolve_path_impl(branch_id, path, None)?;

        let nodes = self.nodes.lock().unwrap();
        let node = nodes.get(branch_id, &node_id).ok_or(FsError::NotFound)?;

        let content_id = match &node.kind {
            NodeKind::File { streams } => {
                let stream = streams.get("").ok_or(FsError::NotFound)?;
                stream.content_id
            }
            _ => return Err(FsError::InvalidArgument),
        };
        drop(nodes);

        let extent = match self.storage.get_physical_extent(content_id) {
            Some(ext) => ext,
            None => return Ok(vec![]),
        };

        let (dev_offset, dev_length) = extent;

        // Clamp the requested range to the file's actual data
        if offset >= dev_length {
            return Ok(vec![]);
        }
        let available = dev_length - offset;
        let clamped_length = if length == 0 {
            available
        } else {
            std::cmp::min(length, available)
        };

        Ok(vec![(dev_offset + offset, clamped_length)])
    }

    /// Blockmap a file for kernel-offloaded I/O (FSKit `blockmapFile`).
    ///
    /// For writes: triggers COW if needed, allocates device extents.
    /// For reads: resolves extent chain (including COW fallthrough).
    ///
    /// Returns `(device_offset, length)` tuples suitable for packing
    /// into `FSExtentPacker`.
    pub fn blockmap_file(
        &self,
        branch_id: BranchId,
        path: &Path,
        offset: u64,
        length: u64,
        is_write: bool,
    ) -> FsResult<Vec<(u64, u64)>> {
        tracing::debug!(
            "blockmap_file: branch={:?} path={:?} offset={} length={} is_write={}",
            branch_id,
            path,
            offset,
            length,
            is_write
        );
        let (node_id, _) = self.resolve_path_impl(branch_id, path, None)?;

        let content_id = {
            let mut nodes = self.nodes.lock().unwrap();
            let node = nodes.get_mut(branch_id, &node_id).ok_or(FsError::NotFound)?;
            match &mut node.kind {
                NodeKind::File { streams } => {
                    let stream = streams.get_mut("").ok_or(FsError::NotFound)?;
                    if is_write && self.is_content_shared(stream) {
                        // COW trigger: create independent copy for writes.
                        let new_content_id = self.storage.clone_cow(stream.content_id)?;
                        stream.content_id = new_content_id;
                        stream.mark_dirty();
                    } else if is_write {
                        stream.mark_dirty();
                    }
                    stream.content_id
                }
                _ => return Err(FsError::InvalidArgument),
            }
        };

        // Delegate to the DeviceAllocatorBackend if available.
        if let Some(device_alloc) =
            self.storage
                .as_any()
                .downcast_ref::<crate::device_allocator::DeviceAllocatorBackend>()
        {
            return device_alloc.blockmap_file(branch_id, content_id, offset, length, is_write);
        }

        // Fallback: use get_physical_extent for non-device backends.
        if is_write {
            // For non-device backends, grow the file if needed.
            let end = offset + length;
            self.storage.truncate(content_id, end)?;
        }
        match self.storage.get_physical_extent(content_id) {
            Some((dev_offset, dev_length)) => {
                if offset >= dev_length {
                    return Ok(vec![]);
                }
                let available = dev_length - offset;
                let clamped = if length == 0 {
                    available
                } else {
                    std::cmp::min(length, available)
                };
                Ok(vec![(dev_offset + offset, clamped)])
            }
            None => Ok(vec![]),
        }
    }

    /// Notify the VFS that kernel I/O completed (FSKit `completeIO`).
    ///
    /// Updates file size metadata after the kernel wrote directly to the
    /// block device, bypassing the VFS write path.
    pub fn complete_io(
        &self,
        branch_id: BranchId,
        path: &Path,
        offset: u64,
        length: u64,
        is_write: bool,
    ) -> FsResult<()> {
        if !is_write {
            return Ok(());
        }

        let (node_id, _) = self.resolve_path_impl(branch_id, path, None)?;
        let new_end = offset + length;

        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(branch_id, &node_id).ok_or(FsError::NotFound)?;
        if let NodeKind::File { streams } = &mut node.kind {
            if let Some(stream) = streams.get_mut("") {
                if new_end > stream.size {
                    stream.size = new_end;
                }
                if let Some(device_alloc) =
                    self.storage
                        .as_any()
                        .downcast_ref::<crate::device_allocator::DeviceAllocatorBackend>()
                {
                    device_alloc.complete_io(stream.content_id, offset, length);
                }
            }
        }

        // Update modification time.
        let (sec, nsec) = FsCore::current_time_components();
        let node = nodes.get_mut(branch_id, &node_id).ok_or(FsError::NotFound)?;
        node.times.mtime = sec;
        node.times.mtime_nsec = nsec;
        node.times.ctime = sec;
        node.times.ctime_nsec = nsec;

        Ok(())
    }

    /// Configure overlay root after FsCore creation (for FSKit extension).
    /// This enables overlay mode with the given lower filesystem root path,
    /// allowing the VFS to serve files from the host filesystem.
    pub fn set_overlay_root(&mut self, lower_root: &Path) -> FsResult<()> {
        let lower_fs = crate::overlay::create_lower_fs(lower_root)?;
        self.lower_fs = Some(lower_fs);
        self.config.overlay.enabled = true;
        self.config.overlay.lower_root = Some(lower_root.to_path_buf());
        Ok(())
    }

    /// Switch the storage backend to BumpAllocator mode after FsCore creation.
    ///
    /// This reconfigures the FsCore to use a bump-pointer allocator backed by
    /// the given device path, enabling kernel-assisted I/O via physical extent
    /// reporting. The device file must already exist and have non-zero size.
    ///
    /// This should only be called on a freshly created FsCore before any data
    /// has been written, as existing in-memory data will not be migrated.
    pub fn set_backstore_bump_allocator(
        &mut self,
        device_path: &Path,
        block_size: u64,
    ) -> FsResult<()> {
        let backend = crate::bump_allocator::BumpAllocatorBackend::new(
            device_path.to_path_buf(),
            block_size,
        )?;
        self.storage = Arc::new(backend);
        self.config.backstore = crate::config::BackstoreMode::BumpAllocator {
            device_path: device_path.to_path_buf(),
            block_size,
        };
        Ok(())
    }

    /// Create a new BumpAllocator backstore backed by a temporary file.
    ///
    /// Creates a temp file of `capacity_bytes` and switches the storage backend
    /// to BumpAllocator mode. This is useful when the caller cannot provide
    /// a device path (e.g., FSKit sandbox prevents opening raw devices).
    ///
    /// This should only be called on a freshly created FsCore before any data
    /// has been written, as existing in-memory data will not be migrated.
    /// Replace the storage backend. Used by the FFI to switch to
    /// DeviceAllocatorBackend for kernel-offloaded I/O.
    pub fn set_storage(&mut self, storage: Arc<dyn StorageBackend>) {
        self.storage = storage;
    }

    pub fn create_backstore_bump_allocator(
        &mut self,
        capacity_bytes: u64,
        block_size: u64,
    ) -> FsResult<()> {
        tracing::info!(
            "create_backstore_bump_allocator: capacity_bytes={}, block_size={}",
            capacity_bytes,
            block_size
        );
        let temp_file = create_bump_backing_tempfile()?;
        let path = temp_file.path().to_path_buf();
        tracing::info!("create_backstore_bump_allocator: temp file at {:?}", path);
        // Persist the temp file (prevent auto-deletion) so the mmap stays valid.
        temp_file.persist(&path).map_err(std::io::Error::other)?;
        tracing::info!("create_backstore_bump_allocator: creating BumpAllocatorBackend::from_size");
        let backend = crate::bump_allocator::BumpAllocatorBackend::from_size(
            path.clone(),
            capacity_bytes,
            block_size,
        )?;
        self.storage = Arc::new(backend);
        self.config.backstore = crate::config::BackstoreMode::BumpAllocator {
            device_path: path,
            block_size,
        };
        tracing::info!(
            "create_backstore_bump_allocator: SUCCESS — backstore switched to BumpAllocator"
        );
        Ok(())
    }

    pub fn create_backstore_bump_allocator_in_dir(
        &mut self,
        capacity_bytes: u64,
        block_size: u64,
        backing_dir: &Path,
    ) -> FsResult<()> {
        tracing::info!(
            "create_backstore_bump_allocator_in_dir: capacity_bytes={}, block_size={}, backing_dir={}",
            capacity_bytes,
            block_size,
            backing_dir.display()
        );
        let temp_file = create_bump_backing_tempfile_in(backing_dir)?;
        let path = temp_file.path().to_path_buf();
        tracing::info!(
            "create_backstore_bump_allocator_in_dir: temp file at {:?}",
            path
        );
        temp_file.persist(&path).map_err(std::io::Error::other)?;
        let backend = crate::bump_allocator::BumpAllocatorBackend::from_size(
            path.clone(),
            capacity_bytes,
            block_size,
        )?;
        self.storage = Arc::new(backend);
        self.config.backstore = crate::config::BackstoreMode::BumpAllocator {
            device_path: path,
            block_size,
        };
        tracing::info!(
            "create_backstore_bump_allocator_in_dir: SUCCESS — backstore switched to BumpAllocator"
        );
        Ok(())
    }

    /// Change permissions mode on a path (basic chmod semantics)
    pub fn set_mode(&self, pid: &PID, path: &Path, mode: u32) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // Overlay: copy-up lower-only files before mutation
        self.ensure_overlay_copy_up(pid, path)?;
        // Fix 5: chmod follows symlinks - resolve the symlink target first
        let node_id = self.resolve_following_symlinks(pid, path, 0)?;
        #[cfg(unix)]
        let cached_fd;
        #[cfg(not(unix))]
        let _ = path;
        let new_mode = {
            let mut nodes = self.nodes.lock().unwrap();
            let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
            let mut new_mode = self.sanitize_mode_change(pid, node, mode)?;
            // Defensive (interpose mode only): a chmod that strips the exec
            // bit from a directory makes the directory unsearchable for its
            // own owner, which is never the caller's intent on Windows.
            // The Win32 shim's `SetFileAttributesW` hook translates a
            // "non-readonly" attribute set into chmod(0o644), which would
            // otherwise turn an existing 0o755 directory into 0o644 (no exec
            // for owner, group, or other) and break every subsequent
            // `ensure_search_permission` walk through that directory — the
            // symptom is `git init` failing with "fatal: cannot stat
            // '.git/description': Permission denied" because `.git` itself
            // is no longer traversable.  Preserve all three exec bits when
            // the target is a directory AND we are in interpose mode;
            // direct POSIX callers (Unix tests, etc.) must still be able to
            // legitimately strip search bits for security-policy testing.
            if self.interposed() && matches!(node.kind, NodeKind::Directory { .. }) {
                new_mode |= 0o111;
            }
            let old_mode = node.mode;
            node.mode = new_mode;
            #[cfg(unix)]
            {
                cached_fd = node.passthrough_fd.as_ref().cloned();
            }
            let branch_id = self.branch_for_process(pid);
            debug!(
                target: "agentharborfs::metadata",
                event = "set_mode_applied",
                path = %path.display(),
                branch = %branch_id,
                mode = format_args!("{:#o}", new_mode),
                previous_mode = format_args!("{:#o}", old_mode),
                node_id = node_id.0,
                node_uid = node.uid,
                node_gid = node.gid,
                pid = pid.as_u32()
            );
            // ctime changes on metadata change
            let (sec, nsec) = FsCore::current_time_components();
            node.times.ctime = sec;
            node.times.ctime_nsec = nsec;
            new_mode
        };

        // Emit Modified event for metadata change
        #[cfg(feature = "events")]
        self.emit_event(EventKind::Modified {
            path: path.to_string_lossy().to_string(),
        });

        // Interpose mode: when the file physically lives on the host
        // filesystem (e.g. an `InMemory` backstore on Linux, where
        // `Backstore::root_path()` returns an empty `PathBuf` and the
        // daemon's `OpenOptions::open(<relative>)` ends up writing the
        // file to the daemon-process CWD == workspace lower-dir), the
        // chmod must propagate to the on-disk inode too. Otherwise
        // `access(file, X_OK)` from a process inside the sandbox bypasses
        // our hooks (the shim does not interpose `access`), and the
        // kernel reads the stale on-disk mode — the symptom is
        // `[ ! -x bin/nim ]` returning false after gcc/ld did
        // `fchmod(fd, 0o755)`, breaking every toolchain that uses an
        // open-write-fchmod-exec pattern.
        //
        // Restrict the propagation to interpose mode + when the path
        // exists on the host so non-interpose VFS callers keep their
        // pure in-memory semantics.
        // Mode-bit propagation to the host is only meaningful on Unix
        // (where `access(_, X_OK)` reads st_mode directly). Windows
        // interpose carries its own NtSetInformationFile/SACL plumbing
        // and never consults POSIX bits.
        #[cfg(unix)]
        self.propagate_mode_to_interpose_disk(path, cached_fd, new_mode);
        #[cfg(not(unix))]
        let _ = new_mode;

        Ok(())
    }

    /// Which component of `path` a lookup stopped at, for a path that names
    /// nothing (an operation on it failed [`FsError::NotFound`] or
    /// [`FsError::NotADirectory`]), in `pid`'s own view of the branch.
    ///
    /// POSIX reports both as `ENOENT` (or `ENOTDIR` for a file on the way),
    /// but Windows tells them apart and programs branch on the difference: a
    /// missing last component is `STATUS_OBJECT_NAME_NOT_FOUND` /
    /// `ERROR_FILE_NOT_FOUND`, and a component before it that is missing or
    /// is not a directory is `STATUS_OBJECT_PATH_NOT_FOUND` /
    /// `ERROR_PATH_NOT_FOUND`
    /// (<https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntcreatefile>,
    /// "Return value"). The Windows interpose daemon and the WinFsp adapter
    /// answer with this so a sandboxed program hears what the host would tell
    /// it (`Local-Sandboxing-on-Windows.md` § 1.2).
    ///
    /// The answer is [`MissingComponent::Directory`] when the directory part
    /// of `path` (after `.` and `..` are resolved lexically) does not resolve
    /// to a directory — it is missing, a component on the way to it is, or
    /// it is a file — and [`MissingComponent::Name`] otherwise, including
    /// when that cannot be decided (an access check, an I/O error): the
    /// caller then keeps the error it has.
    pub fn missing_component(&self, pid: &PID, path: &Path) -> MissingComponent {
        Self::missing_component_by(path, |dir| {
            self.stat(pid, dir)
                .map(|stat| stat.st_mode & platform::S_IFMT == platform::S_IFDIR)
        })
    }

    /// `Ok` when the directory that would hold `path` is there in `pid`'s
    /// view — or in the session upper, where an unhooked call may have made
    /// it without the overlay hearing of it — and [`FsError::NotFound`]
    /// otherwise: the answer to a create of `path`, which the Windows daemon
    /// reports as a missing path ([`Self::missing_component`]).
    fn require_parent_directory(&self, pid: &PID, path: &Path) -> FsResult<()> {
        if self.missing_component(pid, path) == MissingComponent::Name {
            return Ok(());
        }
        let upper_parent = self
            .backstore_path_for_workspace_path(path)
            .and_then(|upper| upper.parent().map(Path::to_path_buf));
        if upper_parent.is_some_and(|parent| parent.is_dir()) {
            return Ok(());
        }
        Err(FsError::NotFound)
    }

    /// [`Self::missing_component`] for a path of `branch` as the
    /// branch-explicit entry points (`*_in_branch`, which the WinFsp adapter
    /// serves `\branches\<id>\…` through) name it.
    pub fn missing_component_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> MissingComponent {
        Self::missing_component_by(path, |dir| {
            self.getattr_in_branch(branch, pid, dir).map(|attrs| attrs.is_dir)
        })
    }

    /// The rule of [`Self::missing_component`], given how to ask whether a
    /// directory part is a directory.
    fn missing_component_by(
        path: &Path,
        is_directory: impl FnOnce(&Path) -> FsResult<bool>,
    ) -> MissingComponent {
        let normalized = Self::lexically_normalize_path(path);
        let Some(parent) = normalized.parent() else {
            return MissingComponent::Name;
        };
        if parent.as_os_str().is_empty() {
            return MissingComponent::Name;
        }
        match is_directory(parent) {
            Ok(true) => MissingComponent::Name,
            Ok(false) | Err(FsError::NotFound | FsError::NotADirectory) => {
                MissingComponent::Directory
            }
            Err(_) => MissingComponent::Name,
        }
    }

    /// Get file status (stat) for a path - follows symlinks
    pub fn stat(&self, pid: &PID, path: &Path) -> FsResult<StatData> {
        // Links in the branch are followed before classification (M2).
        let expanded = self.expand_links_for(pid, path, true)?;
        let path: &Path = &expanded;
        // Path classification is only used in interpose mode where paths come from
        // real syscalls and may be outside the workspace. In non-interpose (FUSE) mode,
        // all paths are VFS paths within the virtual filesystem.
        if self.interposed() {
            let branch_id = self.branch_for_process(pid);
            let category = self.classify_path(branch_id, path);

            match category {
                PathCategory::Blacklisted => {
                    return Err(FsError::AccessDenied);
                }
                PathCategory::OverlayBackedCache => {
                    // Spec §5.2 row 2: session upper wins if present,
                    // otherwise fall through to the host cache entry.
                    if let Some(bs) = &self.backstore {
                        if !bs.root_path().as_os_str().is_empty() {
                            let rel =
                                path.strip_prefix(std::path::MAIN_SEPARATOR_STR).unwrap_or(path);
                            let up = bs.root_path().join(rel);
                            if up.symlink_metadata().is_ok() {
                                return self.stat_from_host_filesystem(&up, true);
                            }
                        }
                    }
                    return self.stat_from_host_filesystem(path, true);
                }
                PathCategory::WritableCarveout | PathCategory::ReadOnlyPassthrough => {
                    // Paths outside workspace - passthrough to host filesystem
                    return self.stat_from_host_filesystem(path, true);
                }
                PathCategory::Workspace => {
                    // Fall through to normal VFS handling below
                }
            }
        }

        // Normal VFS path handling (non-interpose mode or workspace paths in interpose mode)
        // stat() follows symlinks, so if the resolved node is a symlink, follow the target
        self.stat_follow_symlinks(pid, path, 0)
    }

    /// Resolve a path to a NodeId, following symlinks (up to max depth to prevent loops)
    fn resolve_following_symlinks(&self, pid: &PID, path: &Path, depth: u32) -> FsResult<NodeId> {
        let nscope = self.branch_for_process(pid);
        const MAX_SYMLINK_DEPTH: u32 = 40;
        if depth > MAX_SYMLINK_DEPTH {
            return Err(FsError::TooManySymlinks);
        }

        let (node_id, _) = self.resolve_path(pid, path)?;

        let symlink_target = {
            let nodes = self.nodes.lock().unwrap();
            if let Some(node) = nodes.get(nscope, &node_id) {
                if let NodeKind::Symlink { target, .. } = &node.kind {
                    Some(target.clone())
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(target) = symlink_target {
            let resolved = Self::link_target_path(path, &target);
            self.resolve_following_symlinks(pid, &resolved, depth + 1)
        } else {
            Ok(node_id)
        }
    }

    /// Stat with symlink following (up to max depth to prevent loops)
    fn stat_follow_symlinks(&self, pid: &PID, path: &Path, depth: u32) -> FsResult<StatData> {
        let nscope = self.branch_for_process(pid);
        const MAX_SYMLINK_DEPTH: u32 = 40;
        if depth > MAX_SYMLINK_DEPTH {
            return Err(FsError::TooManySymlinks);
        }

        match self.resolve_path(pid, path) {
            Ok((node_id, _)) => {
                // Check if the resolved node is a symlink
                let symlink_target = {
                    let nodes = self.nodes.lock().unwrap();
                    if let Some(node) = nodes.get(nscope, &node_id) {
                        if let NodeKind::Symlink { target, .. } = &node.kind {
                            Some(target.clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };

                if let Some(target) = symlink_target {
                    // Resolve symlink target relative to parent directory
                    let resolved = Self::link_target_path(path, &target);
                    self.stat_follow_symlinks(pid, &resolved, depth + 1)
                } else {
                    let mut attrs = self.get_node_attributes(nscope, node_id)?;
                    self.overlay_workspace_size_if_passthrough(nscope, node_id, path, &mut attrs);
                    self.attributes_to_stat_data(nscope, attrs, Some(node_id), Some(path))
                }
            }
            Err(FsError::NotFound) => {
                if self.lower_visible(pid, path) {
                    if let Some(lower_fs) = &self.lower_fs {
                        let lower_path = self.lower_lookup_path_for_stat(path)?;
                        if let Ok(attrs) = lower_fs.stat(&lower_path) {
                            return self.attributes_to_stat_data(nscope, attrs, None, Some(path));
                        }
                    }
                }
                // Final fallback for interpose mode: an unhooked NT
                // call (typically NtCreateFile with non-NULL
                // RootDirectory) may have created the file directly in
                // the backstore without going through the daemon.
                // Reconcile the VFS metadata against the on-disk
                // backstore state so the just-written file is visible
                // to subsequent stat/open calls.  See
                // `try_reconcile_unhooked_backstore_entry` for the full
                // rationale.
                if let Some(attrs) = self.try_reconcile_unhooked_backstore_entry(pid, path) {
                    return self.attributes_to_stat_data(nscope, attrs, None, Some(path));
                }
                Err(FsError::NotFound)
            }
            Err(e) => Err(e),
        }
    }

    /// Overlay live workspace size/times onto upper-VFS attributes for
    /// workspace-passthrough files.
    ///
    /// `fd_open`'s create branch (interpose + HostFs backstore) opens the new
    /// file directly on the workspace lower_dir and returns the kernel fd to
    /// the caller. Subsequent writes via that fd never reach the daemon, so
    /// the upper VFS node has no stream entries and `get_node_attributes`
    /// reports size=0. When git stats the file after a clone+write, it sees
    /// size=0, treats the working tree as empty, and computes the empty-blob
    /// SHA (e69de29) even though the workspace holds the real content. The
    /// next `git checkout` then aborts with "your local changes would be
    /// overwritten" because the apparent working-tree blob differs from
    /// HEAD's blob.
    ///
    /// When the upper File has no stream entries (the signature of a
    /// workspace-passthrough file), probe `lower_fs` for the live size +
    /// times and substitute them. uid/gid/mode stay from the upper node
    /// (the daemon set them at create time per the caller's identity).
    fn overlay_workspace_size_if_passthrough(
        &self,
        nscope: BranchId,
        node_id: NodeId,
        host_path: &Path,
        attrs: &mut Attributes,
    ) {
        // A persistent core forwards descriptors onto blobs: a process may
        // have written through one since the core last saw the stream, so
        // the blob has its size, and its modification time when that is
        // later than the one the node records.
        #[cfg(unix)]
        if self.persistence.is_some() {
            use std::os::unix::fs::MetadataExt;
            self.refresh_node_backing_size_if_passthrough(nscope, node_id);
            let content = {
                let nodes = self.nodes.lock().unwrap();
                match nodes.get(nscope, &node_id).map(|node| &node.kind) {
                    Some(NodeKind::File { streams }) => {
                        streams.get("").map(|s| (s.content_id, s.size))
                    }
                    _ => None,
                }
            };
            if let Some((content_id, size)) = content {
                attrs.len = size;
                if let Some(meta) =
                    self.storage.get_content_path(content_id).and_then(|p| fs::metadata(p).ok())
                {
                    let blob = (meta.mtime(), meta.mtime_nsec() as u32);
                    if blob > (attrs.times.mtime, attrs.times.mtime_nsec) {
                        attrs.times.mtime = blob.0;
                        attrs.times.mtime_nsec = blob.1;
                        attrs.times.ctime = meta.ctime().max(attrs.times.ctime);
                    }
                }
            }
            let _ = host_path;
            return;
        }
        // Milestone 2 (2026-06-01): cached `MetadataOnlyFd` answers
        // first if present.  Path-walk fallback below survives the
        // daemon-restart case where fd_open populated the fd but a
        // subsequent process restart cleared it.
        #[cfg(unix)]
        {
            let cached = {
                let nodes = self.nodes.lock().unwrap();
                nodes
                    .get(nscope, &node_id)
                    .and_then(|node| node.passthrough_fd.as_ref().cloned())
            };
            if let Some(fd) = cached {
                if let Ok(st) = fd.fstat() {
                    attrs.len = st.st_size as u64;
                    // Update times from the cached fstat — the upper
                    // VFS node's last-recorded times are stale once
                    // the caller writes through the SCM_RIGHTS twin.
                    #[cfg(target_os = "linux")]
                    {
                        attrs.times.atime = st.st_atime;
                        attrs.times.atime_nsec = st.st_atime_nsec as u32;
                        attrs.times.mtime = st.st_mtime;
                        attrs.times.mtime_nsec = st.st_mtime_nsec as u32;
                        attrs.times.ctime = st.st_ctime;
                        attrs.times.ctime_nsec = st.st_ctime_nsec as u32;
                    }
                    #[cfg(target_os = "macos")]
                    {
                        attrs.times.atime = st.st_atime;
                        attrs.times.atime_nsec = st.st_atime_nsec as u32;
                        attrs.times.mtime = st.st_mtime;
                        attrs.times.mtime_nsec = st.st_mtime_nsec as u32;
                        attrs.times.ctime = st.st_ctime;
                        attrs.times.ctime_nsec = st.st_ctime_nsec as u32;
                    }
                    return;
                }
                // fstat failed — fall through to the path-walk
                // fallback (e.g. fd was somehow closed under us).
            }
        }

        let is_passthrough_file = {
            let nodes = self.nodes.lock().unwrap();
            nodes
                .get(nscope, &node_id)
                .map(|node| matches!(&node.kind, NodeKind::File { streams } if streams.is_empty()))
                .unwrap_or(false)
        };
        if !is_passthrough_file {
            return;
        }
        let Some(lower_fs) = &self.lower_fs else {
            if let Some(upper_path) = self.backstore_path_for_workspace_path(host_path) {
                if let Ok(upper_attrs) = std::fs::symlink_metadata(&upper_path)
                    .map(|m| Self::attributes_from_host_metadata(&m))
                {
                    attrs.len = upper_attrs.len;
                    attrs.times = upper_attrs.times;
                }
            }
            return;
        };
        // The upper's copy, when there is one, is the object (a copy-up for
        // a write or a metadata change lands there, never on the lower
        // copy, which is the baseline); the lower copy otherwise.
        if let Some(upper_path) = self.backstore_path_for_workspace_path(host_path) {
            if let Ok(upper_attrs) = std::fs::symlink_metadata(&upper_path)
                .map(|m| Self::attributes_from_host_metadata(&m))
            {
                attrs.len = upper_attrs.len;
                attrs.times = upper_attrs.times;
                return;
            }
        }
        if let Ok(lower_path) = self.lower_lookup_path_for_stat(host_path) {
            if let Ok(lower_attrs) = lower_fs.stat(&lower_path) {
                attrs.len = lower_attrs.len;
                attrs.times = lower_attrs.times;
            }
        }
    }

    /// Get file status (lstat) for a path - does not follow symlinks
    pub fn lstat(&self, pid: &PID, path: &Path) -> FsResult<StatData> {
        // Links in the branch are followed before classification (M2).
        let expanded = self.expand_links_for(pid, path, false)?;
        self.lstat_expanded(pid, &expanded)
    }

    /// [`Self::lstat`] with what a Windows open of the object reports of
    /// it ([`Self::interposed_object_metadata`]: attributes, size,
    /// allocation size, times), from one walk of the path — what an
    /// interposed by-name query (`GetFileAttributes{,Ex}W`,
    /// `NtQuery{,Full}AttributesFile`) reports.
    pub fn lstat_with_object_metadata(
        &self,
        pid: &PID,
        path: &Path,
    ) -> FsResult<(StatData, Option<ObjectMetadata>)> {
        let expanded = self.expand_links_for(pid, path, false)?;
        let mut stat = self.lstat_expanded(pid, &expanded)?;
        let metadata = self.interposed_object_metadata_expanded(pid, &expanded);
        // One record: the POSIX answer says what the open says too. The
        // overlay's node does not see a write through the forwarded handle
        // (the size it reported was the lower file's, or 0).
        if let Some(m) = metadata {
            let kind = stat.st_mode & 0o170000;
            if kind != 0o040000 && kind != 0o120000 {
                stat.st_size = m.size;
                stat.st_blocks = m.allocation_size.div_ceil(512);
            }
            for (time, (secs, nsec)) in [
                (
                    m.last_access_time,
                    (&mut stat.st_atime, &mut stat.st_atime_nsec),
                ),
                (
                    m.last_write_time,
                    (&mut stat.st_mtime, &mut stat.st_mtime_nsec),
                ),
                (m.change_time, (&mut stat.st_ctime, &mut stat.st_ctime_nsec)),
            ] {
                if let Some(since_epoch) = filetime_to_unix(time) {
                    (*secs, *nsec) = since_epoch;
                }
            }
        }
        Ok((stat, metadata))
    }

    /// [`Self::lstat`] with the object's Windows attributes: those of
    /// [`Self::lstat_with_object_metadata`].
    pub fn lstat_with_file_attributes(
        &self,
        pid: &PID,
        path: &Path,
    ) -> FsResult<(StatData, Option<u32>)> {
        self.lstat_with_object_metadata(pid, path)
            .map(|(stat, metadata)| (stat, metadata.map(|m| m.attributes)))
    }

    /// The body of [`Self::lstat`], on a path whose branch links but a final
    /// one are already followed.
    fn lstat_expanded(&self, pid: &PID, path: &Path) -> FsResult<StatData> {
        let nscope = self.branch_for_process(pid);
        // Path classification is only used in interpose mode where paths come from
        // real syscalls and may be outside the workspace. In non-interpose (FUSE) mode,
        // all paths are VFS paths within the virtual filesystem.
        if self.interposed() {
            let branch_id = self.branch_for_process(pid);
            let category = self.classify_path(branch_id, path);

            match category {
                PathCategory::Blacklisted => {
                    return Err(FsError::AccessDenied);
                }
                PathCategory::OverlayBackedCache => {
                    // Spec §5.2 row 2: session upper wins if present,
                    // otherwise fall through to the host cache entry.
                    if let Some(bs) = &self.backstore {
                        if !bs.root_path().as_os_str().is_empty() {
                            let rel =
                                path.strip_prefix(std::path::MAIN_SEPARATOR_STR).unwrap_or(path);
                            let up = bs.root_path().join(rel);
                            if up.symlink_metadata().is_ok() {
                                return self.stat_from_host_filesystem(&up, false);
                            }
                        }
                    }
                    return self.stat_from_host_filesystem(path, false);
                }
                PathCategory::WritableCarveout | PathCategory::ReadOnlyPassthrough => {
                    // Paths outside workspace - passthrough to host filesystem
                    return self.stat_from_host_filesystem(path, false);
                }
                PathCategory::Workspace => {
                    // Fall through to normal VFS handling below
                }
            }
        }

        // Normal VFS path handling (non-interpose mode or workspace paths in interpose mode)
        // For lstat, we need to check if it's a symlink without following it
        match self.resolve_path(pid, path) {
            Ok((node_id, _)) => {
                // Check if it's a symlink and get symlink attrs if so.
                // We must release the lock before calling get_node_attributes to avoid deadlock,
                // since get_node_attributes also acquires the nodes lock.
                let symlink_attrs = {
                    let nodes = self.nodes.lock().unwrap();
                    let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
                    if let NodeKind::Symlink { target, .. } = &node.kind {
                        // For symlinks, return symlink-specific attributes
                        Some(Attributes {
                            len: target.len() as u64,
                            times: node.times,
                            uid: node.uid,
                            gid: node.gid,
                            is_dir: false,
                            is_symlink: true,
                            special_kind: node.special_kind.clone(),
                            nlink: node.nlink,
                            mode_user: FileMode {
                                read: (node.mode & platform::S_IRUSR) != 0,
                                write: (node.mode & platform::S_IWUSR) != 0,
                                exec: (node.mode & platform::S_IXUSR) != 0,
                            },
                            mode_group: FileMode {
                                read: (node.mode & platform::S_IRGRP) != 0,
                                write: (node.mode & platform::S_IWGRP) != 0,
                                exec: (node.mode & platform::S_IXGRP) != 0,
                            },
                            mode_other: FileMode {
                                read: (node.mode & platform::S_IROTH) != 0,
                                write: (node.mode & platform::S_IWOTH) != 0,
                                exec: (node.mode & platform::S_IXOTH) != 0,
                            },
                            mode_bits: node.mode,
                        })
                    } else {
                        None
                    }
                }; // nodes lock released here

                if let Some(attrs) = symlink_attrs {
                    return self.attributes_to_stat_data(nscope, attrs, Some(node_id), Some(path));
                }

                // Not a symlink, get regular attributes
                let mut attrs = self.get_node_attributes(nscope, node_id)?;
                self.overlay_workspace_size_if_passthrough(nscope, node_id, path, &mut attrs);
                self.attributes_to_stat_data(nscope, attrs, Some(node_id), Some(path))
            }
            Err(FsError::NotFound) => {
                // Mirror the stat() fallback chain: lower layer, then
                // backstore reconciliation for entries created via an
                // unhooked NT path (see
                // `try_reconcile_unhooked_backstore_entry`).
                if self.lower_visible(pid, path) {
                    if let Some(lower_fs) = &self.lower_fs {
                        let lower_path = self.lower_lookup_path_for_stat(path)?;
                        if let Ok(attrs) = lower_fs.stat(&lower_path) {
                            return self.attributes_to_stat_data(nscope, attrs, None, Some(path));
                        }
                    }
                }
                if let Some(attrs) = self.try_reconcile_unhooked_backstore_entry(pid, path) {
                    return self.attributes_to_stat_data(nscope, attrs, None, Some(path));
                }
                Err(FsError::NotFound)
            }
            Err(e) => Err(e),
        }
    }

    /// Get file status (fstat) for an open file descriptor
    pub fn fstat(&self, pid: &PID, handle_id: HandleId) -> FsResult<StatData> {
        let nscope = self.handle_branch(handle_id)?;
        let node_id = self.get_node_id_for_handle(pid, handle_id)?;
        let attrs = self.get_node_attributes(nscope, node_id)?;
        // For fstat, we don't have a path, so we'll use a dummy path
        self.attributes_to_stat_data(nscope, attrs, Some(node_id), None)
    }

    /// The node of the object the open `handle_id` was made on — the
    /// object itself, which keeps it whatever is done to its names — or
    /// `None` for a handle of a directory only the lower layer has, which
    /// the open made no node for ([`Self::opendir_in_branch`]).
    fn handle_node(&self, handle_id: HandleId) -> FsResult<Option<NodeId>> {
        let node_id = self.lookup_node_for_handle(handle_id)?;
        Ok((node_id != NodeId(0)).then_some(node_id))
    }

    /// The attributes of the object the open `handle_id` of `branch` was
    /// made on — opened at `opened_at` — whatever name it has now and
    /// whether or not it has one.
    ///
    /// A program that queries an open queries the object it opened: on
    /// Windows by handle (`GetFileInformationByHandle`,
    /// `NtQueryInformationFile`), which an object whose name another open
    /// took with a POSIX-semantics delete or a rename still answers on the
    /// host
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>).
    /// Looking `opened_at` up again — what the WinFsp adapter did until
    /// 2026-10-09 — fails for an object that lost its name and answers for
    /// another object once something else has it. A lower-layer directory
    /// the open made no node for is looked up at `opened_at`.
    pub fn getattr_by_handle(
        &self,
        branch: BranchId,
        pid: &PID,
        handle_id: HandleId,
        opened_at: &Path,
    ) -> FsResult<Attributes> {
        match self.handle_node(handle_id)? {
            Some(node_id) => {
                self.refresh_node_backing_size_if_passthrough(branch, node_id);
                self.get_node_attributes(branch, node_id)
            }
            None => self.getattr_in_branch(branch, pid, opened_at),
        }
    }

    /// Set the times of the object the open `handle_id` of `branch` was made
    /// on — opened at `opened_at` — whatever name it has now and whether or
    /// not it has one ([`Self::getattr_by_handle`]).
    pub fn set_times_by_handle(
        &self,
        branch: BranchId,
        pid: &PID,
        handle_id: HandleId,
        opened_at: &Path,
        times: FileTimes,
    ) -> FsResult<()> {
        match self.handle_node(handle_id)? {
            Some(node_id) => {
                self.update_node_times(branch, node_id, times);
                Ok(())
            }
            None => self.set_times_in_branch(branch, pid, opened_at, times),
        }
    }

    /// The name the object the open `handle_id` of `branch` was made on —
    /// opened at `opened_at` — has in the branch now, or `None` when it has
    /// none (another open removed it, or renamed another object onto its
    /// name). `opened_at` when it still names the object, which is the
    /// usual case and costs one lookup; otherwise the branch's tree is
    /// searched for the object ([`Self::node_path_in_branch`]).
    pub fn handle_path_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        handle_id: HandleId,
        opened_at: &Path,
    ) -> FsResult<Option<PathBuf>> {
        Ok(match self.handle_node(handle_id)? {
            Some(node_id) => self.node_path_in_branch(branch, pid, node_id, opened_at),
            None => Some(opened_at.to_path_buf()),
        })
    }

    /// The name `node_id` has in `branch` now: `last_known` when that still
    /// names it, else the first name a walk of the branch's tree finds for
    /// it; `None` when no name in the branch leads to it.
    fn node_path_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        node_id: NodeId,
        last_known: &Path,
    ) -> Option<PathBuf> {
        let user_opt = self.user_for_process(pid);
        if matches!(
            self.resolve_path_impl(branch, last_known, user_opt),
            Ok((found, _)) if found == node_id
        ) {
            return Some(last_known.to_path_buf());
        }
        let root = self.branches.lock().unwrap().get(&branch)?.root_id;
        let root_path = PathBuf::from("/");
        if root == node_id {
            return Some(root_path);
        }
        let nodes = self.nodes.lock().unwrap();
        let mut pending = vec![(root, root_path)];
        while let Some((dir_id, dir_path)) = pending.pop() {
            let Some(NodeKind::Directory { children }) =
                nodes.get(branch, &dir_id).map(|n| &n.kind)
            else {
                continue;
            };
            for (name, &child) in children {
                let child_path = dir_path.join(name);
                if child == node_id {
                    return Some(child_path);
                }
                pending.push((child, child_path));
            }
        }
        None
    }

    /// Get file status (fstatat) relative to a directory file descriptor
    pub fn fstatat(&self, pid: &PID, path: &Path, flags: u32) -> FsResult<StatData> {
        // Now that path resolution is done client-side, this just calls stat/lstat with resolved path
        if flags & platform::AT_SYMLINK_NOFOLLOW != 0 {
            self.lstat(pid, path)
        } else {
            self.stat(pid, path)
        }
    }

    /// Get file status from the host filesystem (passthrough for paths outside workspace)
    ///
    /// This is used when a path is outside the overlay workspace - we proxy the read
    /// to the real filesystem while maintaining sandbox isolation (reads allowed, writes blocked).
    #[cfg(unix)]
    fn stat_from_host_filesystem(&self, path: &Path, follow_symlinks: bool) -> FsResult<StatData> {
        use std::os::unix::fs::MetadataExt;

        let metadata = if follow_symlinks {
            std::fs::metadata(path)
        } else {
            std::fs::symlink_metadata(path)
        };

        let metadata = metadata.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                FsError::NotFound
            } else if e.kind() == std::io::ErrorKind::PermissionDenied {
                FsError::AccessDenied
            } else {
                FsError::Io(e)
            }
        })?;

        Ok(StatData {
            st_dev: metadata.dev(),
            st_ino: metadata.ino(),
            st_mode: metadata.mode(),
            st_nlink: metadata.nlink() as u32,
            st_uid: metadata.uid(),
            st_gid: metadata.gid(),
            st_rdev: metadata.rdev(),
            st_size: metadata.size(),
            st_blksize: metadata.blksize() as u32,
            st_blocks: metadata.blocks(),
            st_atime: metadata.atime() as u64,
            st_atime_nsec: metadata.atime_nsec() as u32,
            st_mtime: metadata.mtime() as u64,
            st_mtime_nsec: metadata.mtime_nsec() as u32,
            st_ctime: metadata.ctime() as u64,
            st_ctime_nsec: metadata.ctime_nsec() as u32,
        })
    }

    /// Get file status from the host filesystem - non-Unix stub.
    #[cfg(not(unix))]
    fn stat_from_host_filesystem(&self, path: &Path, follow_symlinks: bool) -> FsResult<StatData> {
        let metadata = if follow_symlinks {
            std::fs::metadata(path)
        } else {
            std::fs::symlink_metadata(path)
        };

        let metadata = metadata.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                FsError::NotFound
            } else if e.kind() == std::io::ErrorKind::PermissionDenied {
                FsError::AccessDenied
            } else {
                FsError::Io(e)
            }
        })?;

        // Determine file type mode bits
        let file_type = metadata.file_type();
        let type_mode = if file_type.is_dir() {
            platform::S_IFDIR
        } else if file_type.is_symlink() {
            platform::S_IFLNK
        } else {
            platform::S_IFREG
        };

        // Default permission bits (rw for user/group/other on non-Unix)
        let perm_mode = if metadata.permissions().readonly() {
            0o444
        } else {
            0o666
        };

        let modified = metadata
            .modified()
            .map(|t| t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs())
            .unwrap_or(0);

        Ok(StatData {
            st_dev: 0,
            st_ino: 0,
            st_mode: type_mode | perm_mode,
            st_nlink: 1,
            st_uid: 0,
            st_gid: 0,
            st_rdev: 0,
            st_size: metadata.len(),
            st_blksize: 4096,
            st_blocks: metadata.len().div_ceil(512),
            st_atime: modified,
            st_atime_nsec: 0,
            st_mtime: modified,
            st_mtime_nsec: 0,
            st_ctime: modified,
            st_ctime_nsec: 0,
        })
    }

    /// Read directory entries from the host filesystem
    ///
    /// This is used when a path is outside the overlay workspace - we proxy the read
    /// to the real filesystem while maintaining sandbox isolation (reads allowed, writes blocked).
    fn readdir_from_host_filesystem(&self, path: &Path) -> FsResult<Vec<DirEntry>> {
        let read_dir = std::fs::read_dir(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                FsError::NotFound
            } else if e.kind() == std::io::ErrorKind::PermissionDenied {
                FsError::AccessDenied
            } else {
                FsError::Io(e)
            }
        })?;

        let mut entries = Vec::new();
        for entry_result in read_dir {
            let entry = entry_result.map_err(FsError::Io)?;
            let file_type = entry.file_type().map_err(FsError::Io)?;
            let metadata = entry.metadata().map_err(FsError::Io)?;

            let name = entry.file_name().to_string_lossy().to_string();

            let is_dir = file_type.is_dir();
            let is_symlink = file_type.is_symlink();
            // Use len() which is cross-platform (unlike size() from MetadataExt)
            let len = if is_dir || is_symlink {
                0
            } else {
                metadata.len()
            };

            entries.push(DirEntry {
                name,
                is_dir,
                is_symlink,
                len,
                link_kind: LinkKind::of_host_file_type(&file_type),
            });
        }

        Ok(entries)
    }

    /// Change file mode (fchmod) for an open file descriptor
    pub fn fchmod(&self, pid: &PID, handle_id: HandleId, mode: u32) -> FsResult<()> {
        let nscope = self.handle_branch(handle_id)?;
        let node_id = self.get_node_id_for_handle(pid, handle_id)?;
        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
        let new_mode = self.sanitize_mode_change(pid, node, mode)?;
        let old_mode = node.mode;
        node.mode = new_mode;
        if self.permissions_log_enabled() {
            let branch_id = self.branch_for_process(pid);
            debug!(
                target: "agentharborfs::permissions",
                event = "fchmod_applied",
                handle_id = handle_id.0,
                branch = %branch_id,
                pid = pid.as_u32(),
                node_id = node_id.0,
                previous_mode = format_args!("{:#o}", old_mode),
                new_mode = format_args!("{:#o}", new_mode),
                node_uid = node.uid,
                node_gid = node.gid,
                node_ctime = node.times.ctime,
                node_ctime_nsec = node.times.ctime_nsec
            );
        }
        // ctime changes on metadata change
        let (sec, nsec) = FsCore::current_time_components();
        node.times.ctime = sec;
        node.times.ctime_nsec = nsec;
        Ok(())
    }

    /// Change file mode (fchmodat) relative to a directory file descriptor
    pub fn fchmodat(&self, pid: &PID, path: &Path, mode: u32, flags: u32) -> FsResult<()> {
        // Now that path resolution is done client-side, this just calls set_mode with resolved path
        let _ = flags; // unused in simplified version
        self.set_mode(pid, path, mode)
    }

    /// Change file owner (fchown) for an open file descriptor
    pub fn fchown(&self, pid: &PID, handle_id: HandleId, uid: u32, gid: u32) -> FsResult<()> {
        let node_id = self.get_node_id_for_handle(pid, handle_id)?;
        self.set_node_owner(node_id, pid, uid, gid)
    }

    /// Change file owner (fchownat) relative to a directory file descriptor
    pub fn fchownat(&self, pid: &PID, path: &Path, uid: u32, gid: u32, flags: u32) -> FsResult<()> {
        // Now that path resolution is done client-side, this just calls set_owner with resolved path
        let _ = flags; // unused in simplified version
        self.set_owner(pid, path, uid, gid)
    }

    /// Change file timestamps (futimes) for an open file descriptor
    pub fn futimes(
        &self,
        pid: &PID,
        handle_id: HandleId,
        times: Option<(TimespecData, TimespecData)>,
    ) -> FsResult<()> {
        let node_id = self.get_node_id_for_handle(pid, handle_id)?;
        self.update_node_times_with_specs(pid, node_id, times)
    }

    /// Change file timestamps (futimens) for an open file descriptor (nanosecond precision)
    pub fn futimens(
        &self,
        pid: &PID,
        handle_id: HandleId,
        times: Option<(TimespecData, TimespecData)>,
    ) -> FsResult<()> {
        // For now, implement as futimes - full implementation would use nanosecond precision
        self.futimes(pid, handle_id, times)
    }

    /// Change file timestamps (utimensat) relative to a directory file descriptor
    pub fn utimensat(
        &self,
        pid: &PID,
        path: &Path,
        times: Option<(TimespecData, TimespecData)>,
        flags: u32,
    ) -> FsResult<()> {
        // Read only by the Unix on-disk propagation below.
        #[cfg(unix)]
        let nscope = self.branch_for_process(pid);
        let nofollow = (flags & crate::platform::AT_SYMLINK_NOFOLLOW) != 0;
        let node_id = if nofollow {
            let (nid, _) = self.resolve_path(pid, path)?;
            nid
        } else {
            self.resolve_following_symlinks(pid, path, 0)?
        };
        // Snapshot `times` for the on-disk propagation that runs
        // *after* the VFS update consumed it.
        #[cfg(unix)]
        let times_for_disk = times.clone();
        self.update_node_times_with_specs(pid, node_id, times)?;
        // Also propagate to the on-disk file when running in interpose
        // mode — the `lstat`/`stat` paths overlay times from
        // `MetadataOnlyFd::fstat` (cached fd, for files created via
        // interpose fd_open) or `lower_fs.stat` (path-walk fallback for
        // pre-existing lower-layer files), and both of those return the
        // kernel's "real" inode times, not the upper-VFS values we just
        // set. Without this propagation the VFS update is silently
        // overwritten on the next stat.
        //
        // Propagation strategy:
        //   1. If the node has a cached `passthrough_fd`, prefer
        //      `futimens(2)` on it.  The cached fd points at the upper
        //      backstore inode that was just created (see `fd_open`
        //      create branch), so this hits exactly the same inode that
        //      `MetadataOnlyFd::fstat` will read from on the next stat
        //      — regardless of whether the caller-visible host path
        //      matches the backstore path (it usually doesn't:
        //      `backstore.root_path = $temp/backstore`, caller-visible
        //      path = `$workspace/file`).  This is the case for files
        //      created via interpose; without it,
        //      `propagate_times_to_disk(path, ...)` below would target
        //      the workspace path which simply doesn't exist on disk
        //      and would fail with ENOENT, leaving the next
        //      `MetadataOnlyFd::fstat` to report the kernel's
        //      auto-updated wall-clock time.
        //   2. Otherwise (no cached fd, or `AT_SYMLINK_NOFOLLOW` so we
        //      must operate on the symlink rather than the cached fd's
        //      target inode), the upper's copy, made now from the lower
        //      layer when the object has none (`interpose_upper_copy`),
        //      never the workspace path, which is the baseline.
        //
        // `utimensat` failures here are non-fatal: a daemon-restart
        // between create and update, an EACCES against a read-only
        // workspace, or a path that exists only in the VFS (no disk
        // mirror) are all acceptable degradations — the VFS-side
        // update still recorded the intent, and the next time the file
        // materialises on disk we'll re-sync there.
        #[cfg(unix)]
        if self.interpose_upper() {
            let mut handled_via_cached_fd = false;
            if !nofollow {
                let cached = {
                    let nodes = self.nodes.lock().unwrap();
                    nodes
                        .get(nscope, &node_id)
                        .and_then(|node| node.passthrough_fd.as_ref().cloned())
                };
                if let Some(fd) = cached {
                    let ts = Self::times_to_kernel_timespec(times_for_disk.as_ref());
                    if fd.futimens(&ts).is_ok() {
                        handled_via_cached_fd = true;
                    }
                    // If futimens(2) failed (e.g. cached fd was closed
                    // out from under us), fall through to the path-walk
                    // fallback below.
                }
            }
            // Without a cached fd, the upper's copy (made now if the object
            // has none), never the workspace path, which is the baseline
            // (see `interpose_upper_copy`).
            if !handled_via_cached_fd {
                if let Some(upper_path) = self.interpose_upper_copy(path) {
                    self.propagate_times_to_disk(&upper_path, times_for_disk, flags);
                }
            }
        }
        Ok(())
    }

    /// Convert a `(atime, mtime)` `TimespecData` pair (the daemon-wire
    /// format) into kernel `libc::timespec` slots, or default to
    /// `UTIME_NOW` for both when `times` is `None`.  Preserves the
    /// `UTIME_NOW` / `UTIME_OMIT` sentinels the daemon already encoded
    /// in `tv_nsec`.
    #[cfg(unix)]
    fn times_to_kernel_timespec(
        times: Option<&(TimespecData, TimespecData)>,
    ) -> [libc::timespec; 2] {
        // Map a wire `TimespecData` slot to a kernel `libc::timespec`.
        // The daemon-wire format stores `tv_nsec` as a `u32`, so the
        // macOS sentinels `UTIME_NOW`/`UTIME_OMIT` (which are `-1`/`-2`
        // in a *signed* `tv_nsec`) arrive here as `0xFFFFFFFF` /
        // `0xFFFFFFFE`.  A naive `as i64` widening turns those into
        // `4294967295` / `4294967294`, which the kernel does *not*
        // recognise as the NOW/OMIT sentinels — it would instead treat
        // them as a literal (out-of-range) nanosecond count and store a
        // bogus ~4 second timestamp.  Re-resolve the sentinels to the
        // kernel's own `libc::UTIME_NOW` / `libc::UTIME_OMIT` values so
        // the on-disk `utimensat(2)` honours them.
        let to_kernel = |spec: &TimespecData| -> libc::timespec {
            let tv_nsec = if spec.tv_nsec == platform::UTIME_NOW as u32 {
                libc::UTIME_NOW
            } else if spec.tv_nsec == platform::UTIME_OMIT as u32 {
                libc::UTIME_OMIT
            } else {
                spec.tv_nsec as i64
            };
            libc::timespec {
                tv_sec: spec.tv_sec as libc::time_t,
                tv_nsec,
            }
        };
        match times {
            Some((at, mt)) => [to_kernel(at), to_kernel(mt)],
            None => [
                libc::timespec {
                    tv_sec: 0,
                    tv_nsec: libc::UTIME_NOW,
                },
                libc::timespec {
                    tv_sec: 0,
                    tv_nsec: libc::UTIME_NOW,
                },
            ],
        }
    }

    /// Apply `times` to the on-disk file at `host_path` via
    /// `libc::utimensat(AT_FDCWD, …)`. Honours `AT_SYMLINK_NOFOLLOW` by
    /// passing the flag through to the kernel. Best-effort: errors are
    /// swallowed, see the call site in `utimensat` for the rationale.
    #[cfg(unix)]
    fn propagate_times_to_disk(
        &self,
        host_path: &Path,
        times: Option<(TimespecData, TimespecData)>,
        flags: u32,
    ) {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = std::ffi::CString::new(host_path.as_os_str().as_bytes()) else {
            return;
        };
        let ts = Self::times_to_kernel_timespec(times.as_ref());
        let kernel_flags = if (flags & crate::platform::AT_SYMLINK_NOFOLLOW) != 0 {
            libc::AT_SYMLINK_NOFOLLOW
        } else {
            0
        };
        unsafe {
            libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), ts.as_ptr(), kernel_flags);
        }
    }

    /// Truncate file by path (truncate syscall).
    ///
    /// Resolves the path to a node and truncates it to the given length.
    /// This is the path-based variant of `ftruncate`, used by FSKit's
    /// `setAttributes(.size)` which doesn't have an open file handle.
    pub fn truncate(&self, pid: &PID, path: &Path, length: u64) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // Overlay: copy-up lower-only files before mutation
        self.ensure_overlay_copy_up(pid, path)?;
        let (node_id, _) = self.resolve_path(pid, path)?;

        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;

        match &mut node.kind {
            NodeKind::File { streams } => {
                if let Some(stream) = streams.get_mut("") {
                    if self.is_content_shared(stream) {
                        let new_content_id = self.storage.clone_cow(stream.content_id)?;
                        stream.content_id = new_content_id;
                        stream.mark_dirty();
                    }
                    if length != stream.size {
                        self.storage.truncate(stream.content_id, length)?;
                        stream.size = length;
                    }
                } else if length > 0 {
                    // Allocate an empty stream and set the metadata size.
                    // The backstore file (if any) holds the actual sparse data on disk;
                    // the VFS only needs to track the logical size without allocating
                    // potentially huge amounts of memory for zero-fill.
                    let content_id = self.storage.allocate(&[])?;
                    streams.insert("".to_string(), StreamState::new(content_id, length));
                } else {
                    let content_id = self.storage.allocate(&[])?;
                    streams.insert("".to_string(), StreamState::new(content_id, 0));
                }
            }
            _ => return Err(FsError::InvalidArgument),
        }

        let (sec, nsec) = FsCore::current_time_components();
        node.times.ctime = sec;
        node.times.ctime_nsec = nsec;
        node.times.mtime = sec;
        node.times.mtime_nsec = nsec;

        #[cfg(feature = "events")]
        {
            let event_path = path.to_string_lossy().to_string();
            drop(nodes);
            self.emit_event(EventKind::Modified { path: event_path });
        }

        Ok(())
    }

    /// Truncate file (ftruncate) for an open file descriptor
    pub fn ftruncate(&self, _pid: &PID, handle_id: HandleId, length: u64) -> FsResult<()> {
        let nscope = self.handle_branch(handle_id)?;
        let handles = self.handles.lock().unwrap();
        let handle = handles.get(&handle_id).ok_or(FsError::InvalidArgument)?;

        // Fix 6: Check that the handle was opened with write permission
        // POSIX specifies EINVAL (or EBADF) for ftruncate on a read-only fd
        match &handle.kind {
            HandleType::File { options, .. } => {
                if !options.write {
                    return Err(FsError::InvalidArgument);
                }
            }
            HandleType::Directory { .. } => return Err(FsError::InvalidArgument),
        }

        let node_id = handle.node_id;
        let handle_path = handle.path.clone();
        drop(handles);

        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;

        match &mut node.kind {
            NodeKind::File { streams } => {
                // Truncate the default (unnamed) stream
                if let Some(stream) = streams.get_mut("") {
                    if self.is_content_shared(stream) {
                        let new_content_id = self.storage.clone_cow(stream.content_id)?;
                        stream.content_id = new_content_id;
                        stream.mark_dirty();
                    }
                    if length < stream.size {
                        // Truncate: use the storage backend's truncate method
                        self.storage.truncate(stream.content_id, length)?;
                        stream.size = length;
                    } else if length > stream.size {
                        // Extend by zero-filling via the backend truncation
                        self.storage.truncate(stream.content_id, length)?;
                        stream.size = length;
                    }
                    // length == current_size: no-op
                } else {
                    // No default stream, create one
                    if length > 0 {
                        let content = vec![0u8; length as usize];
                        let content_id = self.storage.allocate(&content)?;
                        streams.insert("".to_string(), StreamState::new(content_id, length));
                    } else {
                        // Empty file
                        let content_id = self.storage.allocate(&[])?;
                        streams.insert("".to_string(), StreamState::new(content_id, 0));
                    }
                }
            }
            _ => return Err(FsError::InvalidArgument), // Can only truncate files
        }

        // Update ctime on truncate
        let (sec, nsec) = FsCore::current_time_components();
        node.times.ctime = sec;
        node.times.ctime_nsec = nsec;
        node.times.mtime = sec;
        node.times.mtime_nsec = nsec;

        // Emit Modified event for file content change
        #[cfg(feature = "events")]
        {
            drop(nodes); // Release lock before emitting event
            self.emit_event(EventKind::Modified {
                path: handle_path.to_string_lossy().to_string(),
            });
        }

        Ok(())
    }

    /// Get filesystem statistics (statfs) for a path
    pub fn statfs(&self, pid: &PID, path: &Path) -> FsResult<StatfsData> {
        let _ = pid; // unused in simplified implementation
        let _ = path; // unused in simplified implementation

        // Report the capacity the storage backend actually ENFORCES, falling
        // back to the configured memory policy and then to a generous default
        // so large self-hosting builds (e.g. agent-harbor's own cargo
        // workspace) don't trip on `df`-style capacity checks.
        //
        // Asking the backend first matters because the capacity can be set
        // after construction (`StorageBackend::set_capacity_bytes`): the FSKit
        // adapter only learns its block device's geometry in `loadResource`.
        // Reading `config` alone reported the stale construction-time value,
        // so `df` and the allocator disagreed.
        const DEFAULT_TOTAL_BYTES: u64 = 64 * 1024 * 1024 * 1024; // 64 GiB
        let total_bytes = self.capacity_bytes().unwrap_or(DEFAULT_TOTAL_BYTES);

        let block_size: u32 = 4096;
        let total_blocks = total_bytes / block_size as u64;

        let used_bytes = self.storage.usage_bytes().unwrap_or(0);
        let used_blocks = used_bytes.div_ceil(block_size as u64).min(total_blocks);
        let free_blocks = total_blocks.saturating_sub(used_blocks);

        // Inode accounting scales loosely with capacity (one inode per ~16KB).
        let total_inodes = (total_bytes / (16 * 1024)).max(100_000);
        let free_inodes = (total_inodes * 95) / 100;

        Ok(StatfsData {
            f_bsize: block_size,
            f_frsize: block_size,
            f_blocks: total_blocks,
            f_bfree: free_blocks,
            f_bavail: free_blocks,
            f_files: total_inodes,
            f_ffree: free_inodes,
            f_favail: free_inodes,
            f_fsid: 0x12345678,
            f_flag: 0,
            f_namemax: 255,
        })
    }

    /// Get filesystem statistics (fstatfs) for an open file descriptor
    pub fn fstatfs(&self, pid: &PID, handle_id: HandleId) -> FsResult<StatfsData> {
        let _ = pid; // unused in simplified implementation
        let _ = handle_id; // unused in simplified implementation
        // For now, same as statfs - in a full implementation, this might be different
        self.statfs(pid, Path::new(""))
    }

    fn lookup_node_for_handle(&self, handle_id: HandleId) -> FsResult<NodeId> {
        let handles = self.handles.lock().unwrap();
        let handle = handles.get(&handle_id).ok_or(FsError::BadFileDescriptor)?;
        Ok(handle.node_id)
    }

    /// Helper method to get node ID for a handle
    fn get_node_id_for_handle(&self, pid: &PID, handle_id: HandleId) -> FsResult<NodeId> {
        // Check if the process can access this handle (simplified check)
        let _ = pid; // In full implementation, check process ownership
        self.lookup_node_for_handle(handle_id)
    }

    /// Inspect the node backing a handle without requiring process context.
    pub fn describe_handle_node(&self, handle_id: HandleId) -> FsResult<u64> {
        self.lookup_node_for_handle(handle_id).map(|node_id| node_id.0)
    }

    /// Helper method to set node owner with permission checking
    fn set_node_owner(&self, node_id: NodeId, pid: &PID, uid: u32, gid: u32) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
        let (new_uid, new_gid, changed_uid, changed_gid) =
            self.evaluate_owner_change(pid, node, uid, gid)?;
        node.uid = new_uid;
        node.gid = new_gid;
        if changed_uid || changed_gid {
            node.mode &= !0o6000;
        }
        // ctime changes on metadata change
        let (sec, nsec) = FsCore::current_time_components();
        node.times.ctime = sec;
        node.times.ctime_nsec = nsec;
        Ok(())
    }

    fn evaluate_owner_change(
        &self,
        pid: &PID,
        node: &Node,
        uid: u32,
        gid: u32,
    ) -> FsResult<(u32, u32, bool, bool)> {
        let uid_specified = uid != u32::MAX;
        let gid_specified = gid != u32::MAX;
        let new_uid = if uid_specified { uid } else { node.uid };
        let new_gid = if gid_specified { gid } else { node.gid };
        let changing_uid = uid_specified && new_uid != node.uid;
        let changing_gid = gid_specified && new_gid != node.gid;

        if !self.config.security.enforce_posix_permissions {
            return Ok((new_uid, new_gid, changing_uid, changing_gid));
        }

        let Some(user) = self.user_for_process(pid) else {
            debug!(
                target: "agentharborfs::metadata",
                pid = pid.as_u32(),
                requested_uid = uid,
                requested_gid = gid,
                node_uid = node.uid,
                node_gid = node.gid,
                "ownership change allowed without registered process identity"
            );
            return Ok((new_uid, new_gid, changing_uid, changing_gid));
        };

        if self.config.security.root_bypass_permissions && user.uid == 0 {
            debug!(
                target: "agentharborfs::metadata",
                pid = pid.as_u32(),
                caller_uid = user.uid,
                caller_gid = user.gid,
                requested_uid = uid,
                requested_gid = gid,
                node_uid = node.uid,
                node_gid = node.gid,
                "ownership change allowed via root bypass"
            );
            return Ok((new_uid, new_gid, changing_uid, changing_gid));
        }

        if changing_uid && user.uid != 0 {
            warn!(
                target: "agentharborfs::metadata",
                pid = pid.as_u32(),
                caller_uid = user.uid,
                caller_gid = user.gid,
                requested_uid = uid,
                requested_gid = gid,
                node_uid = node.uid,
                node_gid = node.gid,
                "denying uid change: non-root caller"
            );
            return Err(FsError::OperationNotPermitted);
        }

        if gid_specified && user.uid != 0 {
            if user.uid != node.uid {
                warn!(
                    target: "agentharborfs::metadata",
                    pid = pid.as_u32(),
                    caller_uid = user.uid,
                    caller_gid = user.gid,
                    requested_uid = uid,
                    requested_gid = gid,
                    node_uid = node.uid,
                    node_gid = node.gid,
                    "denying gid change: caller not file owner"
                );
                return Err(FsError::OperationNotPermitted);
            }
            if !self.has_group(&user, new_gid) {
                warn!(
                    target: "agentharborfs::metadata",
                    pid = pid.as_u32(),
                    caller_uid = user.uid,
                    caller_gid = user.gid,
                    requested_uid = uid,
                    requested_gid = gid,
                    node_uid = node.uid,
                    node_gid = node.gid,
                    groups = ?user.groups,
                    "denying gid change: caller missing requested group"
                );
                return Err(FsError::OperationNotPermitted);
            }
        }

        if user.uid != 0 && user.uid != node.uid && (uid_specified || gid_specified) {
            warn!(
                target: "agentharborfs::metadata",
                pid = pid.as_u32(),
                caller_uid = user.uid,
                caller_gid = user.gid,
                requested_uid = uid,
                requested_gid = gid,
                new_uid,
                new_gid,
                node_uid = node.uid,
                node_gid = node.gid,
                changing_uid,
                changing_gid,
                groups = ?user.groups,
                "non-owner ownership change permitted"
            );
        }

        Ok((new_uid, new_gid, changing_uid, changing_gid))
    }

    fn sanitize_mode_change(&self, pid: &PID, node: &Node, requested: u32) -> FsResult<u32> {
        let mut mode = requested & 0o7777;

        if !self.config.security.enforce_posix_permissions {
            return Ok(mode);
        }

        let Some(user) = self.user_for_process(pid) else {
            return Ok(mode);
        };

        if self.config.security.root_bypass_permissions && user.uid == 0 {
            return Ok(mode);
        }

        if user.uid != 0 && user.uid != node.uid {
            return Err(FsError::OperationNotPermitted);
        }

        if user.uid != 0
            && (mode & platform::S_ISGID) != 0
            && !self.has_group(&user, node.gid)
            && matches!(node.kind, NodeKind::File { .. })
        {
            mode &= !platform::S_ISGID;
        }

        Ok(mode)
    }

    /// Helper method to set node times
    #[cfg(test)]
    fn set_node_times(&self, nscope: BranchId, node_id: NodeId, times: FileTimes) -> FsResult<()> {
        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
        node.times = times;
        Ok(())
    }

    fn update_node_times_with_specs(
        &self,
        pid: &PID,
        node_id: NodeId,
        times: Option<(TimespecData, TimespecData)>,
    ) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        let (atime_spec, mtime_spec) = times.unwrap_or_else(|| {
            let now_spec = TimespecData {
                tv_sec: 0,
                tv_nsec: platform::UTIME_NOW as u32,
            };
            (now_spec.clone(), now_spec)
        });

        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
        let now = FsCore::current_time_components();
        let current_at = (node.times.atime, node.times.atime_nsec);
        let current_mt = (node.times.mtime, node.times.mtime_nsec);
        let (at_intent, at_value) = Self::interpret_timespec(&atime_spec, now, current_at);
        let (mt_intent, mt_value) = Self::interpret_timespec(&mtime_spec, now, current_mt);
        self.check_timestamp_permissions(pid, node, (at_intent, mt_intent))?;

        let mut changed = false;
        if matches!(at_intent, TimestampIntent::Now | TimestampIntent::Specific) {
            node.times.atime = at_value.0;
            node.times.atime_nsec = at_value.1;
            changed = true;
        }
        if matches!(mt_intent, TimestampIntent::Now | TimestampIntent::Specific) {
            node.times.mtime = mt_value.0;
            node.times.mtime_nsec = mt_value.1;
            changed = true;
        }
        if changed {
            node.times.ctime = now.0;
            node.times.ctime_nsec = now.1;
        }
        drop(nodes);
        if changed {
            self.settle_blob_mtime(nscope, node_id);
        }

        // On-disk propagation for interpose-mode workspace files is
        // handled by the public `utimensat()` entry point, which has
        // the host path. Path-less callers (`futimes` via handle id)
        // are pure VFS today; that's acceptable since the cached fd's
        // `fstat` then reflects writes the SCM_RIGHTS twin made (size
        // changes), not future VFS time updates — and writes touching
        // the file regenerate `ctime`/`mtime` on disk anyway.

        Ok(())
    }

    fn interpret_timespec(
        spec: &TimespecData,
        now: (i64, u32),
        current: (i64, u32),
    ) -> (TimestampIntent, (i64, u32)) {
        match spec.tv_nsec {
            nanos if nanos == platform::UTIME_NOW as u32 => (TimestampIntent::Now, now),
            nanos if nanos == platform::UTIME_OMIT as u32 => (TimestampIntent::Omit, current),
            _ => (
                TimestampIntent::Specific,
                (spec.tv_sec as i64, spec.tv_nsec),
            ),
        }
    }

    fn check_timestamp_permissions(
        &self,
        pid: &PID,
        node: &Node,
        intents: (TimestampIntent, TimestampIntent),
    ) -> FsResult<()> {
        let (at_intent, mt_intent) = intents;
        let mut needs_owner = false;
        let mut needs_write = false;

        for intent in [at_intent, mt_intent] {
            match intent {
                TimestampIntent::Specific => needs_owner = true,
                TimestampIntent::Now => needs_write = true,
                TimestampIntent::Omit => {}
            }
        }

        if !needs_owner && !needs_write {
            return Ok(());
        }

        if !self.config.security.enforce_posix_permissions {
            return Ok(());
        }

        let Some(user) = self.user_for_process(pid) else {
            return Ok(());
        };

        if self.config.security.root_bypass_permissions && user.uid == 0 {
            return Ok(());
        }

        if needs_owner && user.uid != 0 && user.uid != node.uid {
            return Err(FsError::OperationNotPermitted);
        }

        if needs_write
            && user.uid != 0
            && user.uid != node.uid
            && !self.allowed_for_user(node, &user, false, true, false)
        {
            return Err(FsError::AccessDenied);
        }

        Ok(())
    }

    /// Helper method to convert Attributes to StatData
    fn attributes_to_stat_data(
        &self,
        nscope: impl Into<crate::node_tables::Scope> + Copy,
        attrs: Attributes,
        node_id_hint: Option<NodeId>,
        path_hint: Option<&Path>,
    ) -> FsResult<StatData> {
        // Inode selection, in priority order:
        //  1. A node's pinned `stable_ino`, if set. Nodes copied up from
        //     the lower layer carry the path-derived inode the
        //     lower-fallback `lstat`/`stat` reported before copy-up, so
        //     the inode does not change across the copy-up boundary (the
        //     `cp -r` "replaced while being copied" regression).
        //  2. The node id, for nodes created fresh in the upper layer.
        //  3. A path hash, for lower-only entries that have no upper node
        //     yet (must match what (1) pins at copy-up time).
        let stable_ino = node_id_hint.and_then(|id| {
            let nodes = self.nodes.lock().unwrap();
            nodes.get(nscope, &id).and_then(|node| node.stable_ino)
        });
        let inode = stable_ino
            .or_else(|| node_id_hint.map(|id| id.0))
            .or_else(|| path_hint.map(|path| self.simple_inode_from_path(path)))
            .unwrap_or(0);

        Ok(StatData {
            st_dev: 1, // Dummy device ID
            st_ino: inode,
            st_mode: attrs.mode(),
            st_nlink: attrs.nlink,
            st_uid: attrs.uid,
            st_gid: attrs.gid,
            st_rdev: attrs.rdev(),
            st_size: attrs.len,
            st_blksize: 4096,                   // 4KB block size
            st_blocks: attrs.len.div_ceil(512), // Number of 512-byte blocks
            st_atime: attrs.times.atime as u64,
            st_atime_nsec: attrs.times.atime_nsec,
            st_mtime: attrs.times.mtime as u64,
            st_mtime_nsec: attrs.times.mtime_nsec,
            st_ctime: attrs.times.ctime as u64,
            st_ctime_nsec: attrs.times.ctime_nsec,
        })
    }

    /// Simple inode calculation from path (for testing)
    fn simple_inode_from_path(&self, path: &Path) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut hasher = DefaultHasher::new();
        path.hash(&mut hasher);
        hasher.finish()
    }

    fn path_ends_with_dot_component(path: &Path) -> bool {
        let bytes = path.as_os_str().as_encoded_bytes();
        let mut end = bytes.len();
        while end > 0 && Self::is_raw_path_separator(bytes[end - 1]) {
            end -= 1;
        }
        if end == 0 {
            return false;
        }

        let start = bytes[..end]
            .iter()
            .rposition(|byte| Self::is_raw_path_separator(*byte))
            .map_or(0, |index| index + 1);
        matches!(&bytes[start..end], b"." | b"..")
    }

    fn is_raw_path_separator(byte: u8) -> bool {
        byte == b'/' || (cfg!(windows) && byte == b'\\')
    }

    /// Rename a node from old path to new path, replacing an object at the
    /// new path as POSIX `rename(2)` does ([`RenameReplace::Posix`]).
    pub fn rename(&self, pid: &PID, old: &Path, new: &Path) -> FsResult<()> {
        self.rename_with(pid, old, new, RenameReplace::Posix)
    }

    /// Rename a node from old path to new path, replacing an object at the
    /// new path only as `how` allows ([`RenameReplace`]): a Windows rename
    /// replaces only when asked, and then by NTFS's rules.
    pub fn rename_with(
        &self,
        pid: &PID,
        old: &Path,
        new: &Path,
        how: RenameReplace,
    ) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // Links in the branch are followed before classification (M2).
        let (old_expanded, new_expanded) = (
            self.expand_links_for(pid, old, false)?,
            self.expand_links_for(pid, new, false)?,
        );
        let (old, new): (&Path, &Path) = (&old_expanded, &new_expanded);
        if Self::path_ends_with_dot_component(old) || Self::path_ends_with_dot_component(new) {
            return Err(FsError::InvalidArgument);
        }

        // Validate PATH_MAX early before any path resolution to ensure ENAMETOOLONG
        // is returned rather than NotFound from intermediate directory resolution.
        #[cfg(target_os = "macos")]
        const PATH_MAX: usize = 1024;
        #[cfg(not(target_os = "macos"))]
        const PATH_MAX: usize = 4096;
        if old.as_os_str().len() > PATH_MAX || new.as_os_str().len() > PATH_MAX {
            return Err(FsError::NameTooLong);
        }

        if old == new {
            return Ok(());
        }

        // Copy-up source and destination parents from lower layer if needed.
        // The source is copied up the way the branch serves it (in an
        // interpose session, at its backstore path, which the renamed
        // backstore entry carries to the new name).
        if self.is_overlay_enabled()
            && matches!(self.resolve_path(pid, old), Err(FsError::NotFound))
        {
            let branch = self.branch_for_process(pid);
            if self.lower_stat_in_branch(branch, old).is_ok() {
                self.copy_up_for_move(branch, pid, old)?;
            }
        }
        self.ensure_overlay_copy_up(pid, old)?;
        let new_parent_path = new.parent().ok_or(FsError::InvalidArgument)?;
        self.ensure_overlay_copy_up(pid, new_parent_path)?;

        let (src_id, src_parent_info) = self.resolve_path(pid, old)?;
        let Some((src_parent_id, src_name)) = src_parent_info else {
            return Err(FsError::InvalidArgument);
        };
        let src_node = self.get_node_clone(nscope, src_id)?;

        let new_name = new
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(FsError::InvalidName)?
            .to_string();
        let (dst_parent_id, _) = self.resolve_path(pid, new_parent_path)?;

        if src_parent_id == dst_parent_id && src_name == new_name {
            return Ok(());
        }

        if matches!(src_node.kind, NodeKind::Directory { .. }) && new.starts_with(old) {
            return Err(FsError::InvalidArgument);
        }

        // A *case-change* rename: same directory, same entry, different
        // spelling (`git mv README.md Readme.md`).  Under
        // `CaseSensitivity::InsensitivePreserving` the destination resolves
        // to the source node, and the `id == src_id` arm below would take
        // that for a self-rename and silently do nothing.  But "preserving"
        // means the stored spelling is user-visible, so a case-only rename
        // has to actually rewrite it — that is the entire point of the
        // mode.  There is also nothing to displace: by construction the
        // directory cannot already hold a second entry that folds to the
        // same name.
        let case_only_rename = src_parent_id == dst_parent_id
            && src_name != new_name
            && crate::casefold::names_equal(&src_name, &new_name, self.case_sensitivity());

        let (_dest_id, dest_node) = if case_only_rename {
            (None, None)
        } else {
            match self.resolve_path(pid, new) {
                Ok((id, _)) => {
                    if id == src_id {
                        return Ok(());
                    }
                    (Some(id), Some(self.get_node_clone(nscope, id)?))
                }
                Err(FsError::NotFound) => (None, None),
                Err(e) => return Err(e),
            }
        };

        let branch = self.branch_for_process(pid);
        let src_is_dir = matches!(src_node.kind, NodeKind::Directory { .. });
        if let RenameReplace::Windows { .. } = how {
            if case_only_rename && self.case_only_windows_rename_collides(how) {
                return Err(FsError::AlreadyExists);
            }
            if !case_only_rename {
                let lookup = WindowsRenameTarget {
                    branch,
                    path: new,
                    node: dest_node.as_ref(),
                    attributes: || self.interposed_file_attributes(pid, new),
                };
                self.check_windows_rename_target(src_is_dir, lookup, how)?;
                self.check_windows_rename_target_open(new, dest_node.as_ref(), how)?;
            }
        } else if let Some(dest_node) = &dest_node {
            match (&src_node.kind, &dest_node.kind) {
                (NodeKind::Directory { .. }, NodeKind::Directory { children }) => {
                    // Empty in the branch's merged view, as `rmdir` judges
                    // it: the renamed directory is opaque at its new name,
                    // and would hide what the lower layer still shows there.
                    if self.branch_directory_has_entries(branch, new, Some(children))? {
                        return Err(FsError::Busy);
                    }
                }
                (NodeKind::Directory { .. }, _) => return Err(FsError::NotADirectory),
                (_, NodeKind::Directory { .. }) => return Err(FsError::IsADirectory),
                _ => {}
            }
        } else if !case_only_rename {
            self.check_rename_onto_lower_object(branch, src_is_dir, new)?;
        }

        self.check_dir_permissions(
            self.branch_for_process(pid),
            pid,
            src_parent_id,
            Some(&src_node),
        )?;
        if dst_parent_id != src_parent_id {
            if let NodeKind::Directory { .. } = src_node.kind {
                if let Some(user) = self.user_for_process(pid) {
                    if let Ok(dir_node) = self.get_node_clone(nscope, src_parent_id) {
                        let extra = self.path_for_node(pid, dst_parent_id).map(|path| {
                            format!(
                                "dst_parent_id={} dst_path={}",
                                dst_parent_id.0,
                                path.to_string_lossy()
                            )
                        });
                        self.log_sticky_event(
                            pid,
                            src_parent_id,
                            &dir_node,
                            Some(EntryOwner::of_node(&src_node)),
                            user.uid,
                            "cross_parent_probe",
                            extra,
                        );
                    }
                }
                self.check_dir_cross_parent_permissions(pid, src_parent_id, &src_node)?;
            }
        }
        if dst_parent_id != src_parent_id || dest_node.is_some() {
            self.check_dir_permissions(
                self.branch_for_process(pid),
                pid,
                dst_parent_id,
                dest_node.as_ref(),
            )?;
        }

        // A directory takes everything its view holds: what it still reads
        // from the lower layer becomes the branch's first.
        if src_is_dir {
            self.materialize_lower_tree(branch, pid, old)?;
        }

        // Single-lock atomic move that also handles overwrite-by-rename:
        // previously the rename helper rejected an occupied destination, so
        // this site had to `unlink`/`rmdir` the destination first.  That
        // intermediate state — destination temporarily absent, source still
        // present — let a concurrent `lookup`/`open` of the destination see
        // `ENOENT`, which is exactly the POSIX violation that surfaces as
        // `E0463: can't find crate` when cargo+rustc publishes an rmeta via
        // `rename(tmp, final)` while a sibling rustc is reading `final`.
        //
        // `move_child_atomically` now swaps the destination's children entry
        // in one operation under the nodes lock and returns the displaced
        // node id (if any) so we can complete the unlink bookkeeping after
        // the atomic step.  See `move_child_atomically` for the full
        // contract.
        let displaced = self.move_child_atomically(
            nscope,
            src_parent_id,
            &src_name,
            dst_parent_id,
            &new_name,
            src_id,
        )?;
        if let Some(displaced_id) = displaced {
            self.unlink_displaced_after_rename(nscope, displaced_id);
        }

        // If using a host filesystem backstore, also rename the physical file.
        // This ensures that fd_open can find the file at its new path.
        if self.interpose_upper() {
            if let (Some(old_upper), Some(new_upper)) = (
                self.interpose_upper_path(old)?,
                self.interpose_upper_path(new)?,
            ) {
                // Only rename if the old path exists in the backstore
                if old_upper.exists() {
                    // The directory the copy is renamed into gets its copy
                    // as a copy-up gives it — the host directory's times —
                    // before the rename moves them, as on the host
                    // (`copy_up_directory_chain`).
                    if let Some(new_parent) = self
                        .effective_vfs_path(new)
                        .ok()
                        .and_then(|v| v.parent().map(Path::to_path_buf))
                    {
                        let _ =
                            self.copy_up_directory_chain(self.branch_for_process(pid), &new_parent);
                    }
                    if let Some(parent) = new_upper.parent() {
                        let _ = make_dir_all(parent);
                    }
                    // On Windows the copy is renamed as the session's rename
                    // was judged: in one call that replaces what is at the
                    // new name — an open file too, which its opens keep
                    // reading, as on the host — and keeps the object when
                    // only the case of its name changes.
                    #[cfg(windows)]
                    let renamed = Self::rename_backstore_copy(&old_upper, &new_upper);
                    #[cfg(not(windows))]
                    let renamed = false;
                    // Windows std::fs::rename does not replace an existing
                    // destination.  POSIX rename does, and Git's lockfile
                    // protocol relies on `config.lock -> config` replacing
                    // the previous config atomically enough for later opens
                    // to see the new path. A case-only rename names the
                    // source itself at `new_upper` on a case-insensitive
                    // backstore, which must not be removed.
                    if !renamed {
                        if old_upper != new_upper
                            && !Self::backstore_names_one_object(&old_upper, &new_upper)
                        {
                            if let Err(e) = Self::remove_existing_backstore_entry(&new_upper) {
                                tracing::warn!(
                                    "Failed to remove destination backstore file before rename {:?}: {}",
                                    new_upper,
                                    e
                                );
                            }
                        }
                        // Rename the physical file
                        if let Err(e) = std::fs::rename(&old_upper, &new_upper) {
                            tracing::warn!(
                                "Failed to rename backstore file from {:?} to {:?}: {}",
                                old_upper,
                                new_upper,
                                e
                            );
                        }
                    }
                }
            }
        }

        // The old name is gone — a lower object of that name stays hidden —
        // and the new one names the moved object alone.
        self.branch_object_left(branch, old, Some(new));
        self.branch_moved_object_to(branch, new, src_is_dir);

        {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(node) = nodes.get_mut(nscope, &src_id) {
                let now = FsCore::current_timestamp();
                node.times.ctime = now;
            }
        }

        #[cfg(feature = "events")]
        self.emit_event(EventKind::Renamed {
            from: old.to_string_lossy().to_string(),
            to: new.to_string_lossy().to_string(),
        });

        Ok(())
    }

    /// Create a symbolic link
    pub fn symlink(&self, pid: &PID, target: &str, linkpath: &Path) -> FsResult<()> {
        self.create_link_node_at(pid, target, linkpath, LinkKind::Symlink)
    }

    /// Store a Windows link — symbolic link, directory symbolic link or
    /// junction — as a link node in the caller's branch
    /// (Windows-Sandbox-Transparency M2, `Local-Sandboxing-on-Windows.md`
    /// § 1.2).  Nothing is materialised as a reparse point in the backstore:
    /// the node is the link, and following it is `expand_branch_links`.
    ///
    /// `target` is stored as given — for a reparse buffer that is its
    /// SubstituteName (`\??\C:\dir` or a relative path) — so that
    /// [`Self::link_query`] can report it back unchanged.
    ///
    /// With `on_existing` the link is set on an object that already exists,
    /// which is what `FSCTL_SET_REPARSE_POINT` does (`mklink /J` creates an
    /// empty directory, then sets a mount point on it).  NTFS's rules apply:
    /// a directory must be empty (`DirectoryNotEmpty`), a junction cannot be
    /// set on a file (`NotADirectory`), and a link can only be replaced by
    /// one with the same reparse tag (`InvalidArgument`).  A symbolic link
    /// set on a directory is a directory symbolic link.
    pub fn create_link(
        &self,
        pid: &PID,
        linkpath: &Path,
        target: &str,
        kind: LinkKind,
        on_existing: bool,
    ) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // A Windows link always names something: NTFS rejects an empty
        // SubstituteName, and `CreateSymbolicLinkW` an empty target.
        if target.is_empty() {
            return Err(FsError::InvalidArgument);
        }
        if !on_existing {
            return self.create_link_node_at(pid, target, linkpath, kind);
        }
        let linkpath = self.expand_links_for(pid, linkpath, false)?;
        if self.interposed() {
            let branch_id = self.branch_for_process(pid);
            match self.classify_path(branch_id, &linkpath) {
                PathCategory::Workspace => {}
                // A link set on a host object would be a real reparse point
                // the kernel follows; only the branch can hold one.
                _ => return Err(FsError::AccessDenied),
            }
        }
        // An object that exists only in the lower layer becomes a node first.
        self.ensure_overlay_copy_up(pid, &linkpath)?;
        let (node_id, parent) = self.resolve_path(pid, &linkpath)?;
        if parent.is_none() {
            return Err(FsError::Busy); // the branch root cannot become a link
        }
        let is_directory = {
            let nodes = self.nodes.lock().unwrap();
            matches!(
                nodes.get(nscope, &node_id).map(|n| &n.kind),
                Some(NodeKind::Directory { .. })
            )
        };
        if is_directory && !self.readdir_plus(pid, &linkpath)?.is_empty() {
            return Err(FsError::DirectoryNotEmpty);
        }
        self.set_link_on_node(nscope, node_id, target, kind)
    }

    /// Turn the existing node `node_id` into a link node of `kind` with
    /// `target`, with NTFS's rules for `FSCTL_SET_REPARSE_POINT`: a directory
    /// must be empty (`DirectoryNotEmpty`), a junction cannot be set on a file
    /// (`NotADirectory`), a link can only be replaced by one with the same
    /// reparse tag (`InvalidArgument`), and a symbolic link set on a
    /// directory is a directory symbolic link.  Shared by [`Self::create_link`]
    /// and [`Self::set_link_in_branch`].
    fn set_link_on_node(
        &self,
        nscope: BranchId,
        node_id: NodeId,
        target: &str,
        kind: LinkKind,
    ) -> FsResult<()> {
        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
        let new_kind = match (&node.kind, kind) {
            (NodeKind::Directory { children }, requested) => {
                if !children.is_empty() {
                    return Err(FsError::DirectoryNotEmpty);
                }
                if requested == LinkKind::Junction {
                    LinkKind::Junction
                } else {
                    LinkKind::DirectorySymlink
                }
            }
            (NodeKind::File { .. }, LinkKind::Junction) => return Err(FsError::NotADirectory),
            (NodeKind::File { .. }, _) => LinkKind::Symlink,
            (NodeKind::Symlink { kind: existing, .. }, requested) => {
                if existing.reparse_tag() != requested.reparse_tag() {
                    return Err(FsError::InvalidArgument);
                }
                *existing
            }
        };
        node.kind = NodeKind::Symlink {
            target: target.to_string(),
            kind: new_kind,
        };
        node.times.ctime = Self::current_timestamp();
        self.link_nodes_exist.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// The stored target and kind of the link at `path`, which is not
    /// followed (links in the middle of it are): what
    /// `FSCTL_GET_REPARSE_POINT` and the reparse-point attribute report.
    /// `InvalidArgument` when `path` exists but is not a link.
    pub fn link_query(&self, pid: &PID, path: &Path) -> FsResult<(String, LinkKind)> {
        let nscope = self.branch_for_process(pid);
        let path = self.expand_links_for(pid, path, false)?;
        match self.resolve_path(pid, &path) {
            Ok((node_id, _)) => {
                let nodes = self.nodes.lock().unwrap();
                match nodes.get(nscope, &node_id).map(|n| &n.kind) {
                    Some(NodeKind::Symlink { target, kind }) => Ok((target.clone(), *kind)),
                    Some(_) => Err(FsError::InvalidArgument),
                    None => Err(FsError::NotFound),
                }
            }
            // Not in the branch: a lower-layer object (the host workspace at
            // the same path) unless whited out, or an out-of-workspace one.
            Err(FsError::NotFound) if self.lower_visible(pid, &path) => Self::host_link_info(&path),
            Err(FsError::PathOutsideWorkspace) => Self::host_link_info(&path),
            Err(e) => Err(e),
        }
    }

    /// Remove the reparse data of the link at `path`, which is not followed
    /// (links in the middle of it are): what `FSCTL_DELETE_REPARSE_POINT`
    /// does on NTFS (Windows-Sandbox-Transparency M3).  The object stays: a
    /// directory symbolic link or junction becomes an empty directory, a file
    /// symbolic link an empty file
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ifs/fsctl-delete-reparse-point>:
    /// "does not delete the file or directory").  Returns the kind the link
    /// had.  `InvalidArgument` when `path` is not a link — the shim answers
    /// that as `STATUS_NOT_A_REPARSE_POINT`.
    ///
    /// In interpose mode the backstore object the caller's handle names (the
    /// empty placeholder an `O_NOFOLLOW` open of the link was served on) is
    /// created if it is missing, so the node and its backstore copy agree.
    pub fn delete_link(&self, pid: &PID, path: &Path) -> FsResult<LinkKind> {
        let nscope = self.branch_for_process(pid);
        let path = self.expand_links_for(pid, path, false)?;
        if self.interposed() {
            let branch_id = self.branch_for_process(pid);
            if self.classify_path(branch_id, &path) != PathCategory::Workspace {
                // Only the branch holds link nodes; a host link is the host's.
                return Err(FsError::AccessDenied);
            }
        }
        // A link that exists only in the lower layer becomes a node first.
        self.ensure_overlay_copy_up(pid, &path)?;
        let (node_id, _) = self.resolve_path(pid, &path)?;
        let kind = self.clear_link_on_node(nscope, node_id)?;
        if self.interpose_upper() {
            if let Some(backstore) = self.backstore.as_ref() {
                let root = backstore.root_path();
                if !root.as_os_str().is_empty() {
                    let vfs_path = self.effective_vfs_path(&path)?;
                    let upper = root.join(vfs_path.strip_prefix("/").unwrap_or(&vfs_path));
                    if let Some(parent) = upper.parent() {
                        make_dir_all(parent).map_err(FsError::Io)?;
                    }
                    if kind.is_directory() {
                        make_dir_all(&upper).map_err(FsError::Io)?;
                    } else if std::fs::symlink_metadata(&upper).is_err() {
                        std::fs::File::create(&upper).map_err(FsError::Io)?;
                    }
                }
            }
        }
        Ok(kind)
    }

    /// Remove the link data of the link node `node_id`: a directory link
    /// becomes an empty directory, a file symbolic link an empty file, as
    /// `FSCTL_DELETE_REPARSE_POINT` leaves them on NTFS.  Returns the kind
    /// the link had; `InvalidArgument` when the node is no link.  Shared by
    /// [`Self::delete_link`] and [`Self::delete_link_in_branch`].
    fn clear_link_on_node(&self, nscope: BranchId, node_id: NodeId) -> FsResult<LinkKind> {
        let kind = {
            let nodes = self.nodes.lock().unwrap();
            match nodes.get(nscope, &node_id).map(|n| &n.kind) {
                Some(NodeKind::Symlink { kind, .. }) => *kind,
                Some(_) => return Err(FsError::InvalidArgument),
                None => return Err(FsError::NotFound),
            }
        };
        // Allocated before the node lock is taken again: storage has its own.
        let content_id = if kind.is_directory() {
            None
        } else {
            Some(self.storage.allocate(&[])?)
        };
        {
            let mut nodes = self.nodes.lock().unwrap();
            let node = nodes.get_mut(nscope, &node_id).ok_or(FsError::NotFound)?;
            if !matches!(node.kind, NodeKind::Symlink { .. }) {
                return Err(FsError::InvalidArgument);
            }
            match content_id {
                None => {
                    node.kind = NodeKind::Directory {
                        children: HashMap::new(),
                    };
                    node.mode = 0o755;
                    node.nlink = 2;
                }
                Some(content_id) => {
                    let mut streams = HashMap::new();
                    streams.insert(String::new(), StreamState::new(content_id, 0));
                    node.kind = NodeKind::File { streams };
                    node.mode = 0o644;
                }
            }
            node.times.ctime = Self::current_timestamp();
        }
        Ok(kind)
    }

    /// Which `LinkKind` the lower-layer link at VFS path `lower_path` is
    /// ([`LowerFs::lookup`]: a junction is a junction).
    fn lower_link_kind(&self, lower_path: &Path) -> LinkKind {
        match self.lower_fs.as_ref().map(|lower| lower.lookup(lower_path)) {
            Some(Ok(crate::LowerObject::Link { kind, .. })) => kind,
            _ => LinkKind::default(),
        }
    }

    /// Create a new link node of `kind` at `linkpath`.
    fn create_link_node_at(
        &self,
        pid: &PID,
        target: &str,
        linkpath: &Path,
        kind: LinkKind,
    ) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        Self::validate_symlink_target(target)?;
        let linkpath = &self.expand_links_for(pid, linkpath, false)?;

        // Check if the link path already exists
        if self.path_exists(pid, linkpath)? {
            return Err(FsError::AlreadyExists);
        }

        // Resolve parent directory
        let parent_path = linkpath.parent().ok_or(FsError::InvalidArgument)?;
        let link_name = linkpath
            .file_name()
            .ok_or(FsError::InvalidArgument)?
            .to_string_lossy()
            .to_string();

        // Copy-up parent directory from lower layer if needed
        self.ensure_overlay_copy_up(pid, parent_path)?;

        let (parent_id, _) = self.resolve_path(pid, parent_path)?;
        let nodes = self.nodes.lock().unwrap();

        // Check that parent is a directory
        if let Some(parent_node) = nodes.get(nscope, &parent_id) {
            match &parent_node.kind {
                NodeKind::Directory { children } => {
                    if crate::casefold::contains_key(children, &link_name, self.case_sensitivity())
                    {
                        return Err(FsError::AlreadyExists);
                    }
                }
                _ => return Err(FsError::NotADirectory),
            }
        } else {
            return Err(FsError::NotFound);
        }
        drop(nodes);

        // Create symlink node
        let symlink_node_id = self.create_symlink_node(nscope, target.to_string(), kind)?;

        self.link_child_into_parent(nscope, parent_id, &link_name, symlink_node_id)?;

        // Emit event (lazy).
        #[cfg(feature = "events")]
        self.emit_event_lazy(|| EventKind::Created {
            path: linkpath.to_string_lossy().to_string(),
        });

        Ok(())
    }

    /// Create a hard link
    pub fn link(&self, pid: &PID, old_path: &Path, new_path: &Path) -> FsResult<()> {
        let nscope = self.branch_for_process(pid);
        // A hard link needs a real upper inode both names can share, and the
        // lower layer is read-only, so copy a lower-only source up first (as
        // overlayfs copies up on link). Without this the source node lookup
        // below finds nothing for a not-yet-copied-up lower file and the link
        // fails ENOENT.
        self.ensure_overlay_copy_up(pid, old_path)?;
        // Fix 4: Detect cross-device link - if source resolves but destination parent is outside workspace
        let source_result = self.resolve_path(pid, old_path);
        let (node_id, _) = match source_result {
            Ok(r) => r,
            Err(FsError::PathOutsideWorkspace) => return Err(FsError::CrossDeviceLink),
            Err(e) => return Err(e),
        };
        let nodes = self.nodes.lock().unwrap();
        let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;

        // Cannot hard link directories
        if let NodeKind::Directory { .. } = &node.kind {
            return Err(FsError::IsADirectory);
        }
        drop(nodes);

        // Check if the link path already exists
        match self.path_exists(pid, new_path) {
            Ok(true) => return Err(FsError::AlreadyExists),
            Ok(false) => {}
            Err(FsError::PathOutsideWorkspace) => return Err(FsError::CrossDeviceLink),
            Err(e) => return Err(e),
        }

        // Get parent directory of new path
        let parent_path = new_path.parent().ok_or(FsError::InvalidArgument)?;
        let link_name = new_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(FsError::InvalidName)?
            .to_string();

        // Copy-up parent directory from lower layer if needed
        self.ensure_overlay_copy_up(pid, parent_path)?;

        let (parent_id, _) = match self.resolve_path(pid, parent_path) {
            Ok(r) => r,
            Err(FsError::PathOutsideWorkspace) => return Err(FsError::CrossDeviceLink),
            Err(e) => return Err(e),
        };

        // Permission checks
        if self.config.security.enforce_posix_permissions {
            if let Some(user) = self.user_for_process(pid) {
                let nodes = self.nodes.lock().unwrap();
                let parent_node = nodes.get(nscope, &parent_id).ok_or(FsError::NotFound)?;
                let source_node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;

                // Check write access to parent directory
                if !self.allowed_for_user(parent_node, &user, false, true, true) {
                    return Err(FsError::AccessDenied);
                }

                // Check read access to source file
                if !self.allowed_for_user(source_node, &user, true, false, false) {
                    return Err(FsError::AccessDenied);
                }
            }
        }

        self.link_child_into_parent(nscope, parent_id, &link_name, node_id)?;
        self.increment_link_count(nscope, node_id);

        {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(node) = nodes.get_mut(nscope, &node_id) {
                node.times.ctime = Self::current_timestamp();
            }
        }

        // Link the copy in the backstore (the path-mirrored upper) so
        // fd_open finds the file at the new path. Never the workspace path:
        // the daemon runs outside any sandbox's mount namespace, so a
        // `hard_link(old_path, new_path)` there links the baseline's own
        // file into the baseline, where a later write through either name
        // changes the baseline (`AgentHarborFS.md` § Interpose Mode:
        // Critical Requirements, "Read-only baseline").
        //
        // git's index-pack does `link(tmp_pack_XXX, pack-HASH.pack)` then
        // `unlink(tmp_pack_XXX)`; the backstore link below keeps the
        // content reachable at the new name. Not for a backstore with no
        // root on disk (InMemory), whose joined paths would be relative.
        if let Some(backstore) =
            self.backstore.as_ref().filter(|b| !b.root_path().as_os_str().is_empty())
        {
            let to_backstore = |p: &Path| -> PathBuf {
                let vfs_path = if self.interposed() {
                    if let Some(ref lower_root) = self.config.overlay.lower_root {
                        if let Ok(relative) = p.strip_prefix(lower_root) {
                            PathBuf::from("/").join(relative)
                        } else {
                            p.to_path_buf()
                        }
                    } else {
                        p.to_path_buf()
                    }
                } else {
                    p.to_path_buf()
                };
                backstore.root_path().join(vfs_path.strip_prefix("/").unwrap_or(&vfs_path))
            };
            // A file only the lower layer has is copied up first, so both
            // names share the upper's inode: a write through either name is
            // seen through the other, as for any hard link, and the new name
            // has content to open (`interpose_upper_copy`).
            #[cfg(unix)]
            let _ = self.interpose_upper_copy(old_path);
            let old_bs = to_backstore(old_path);
            let new_bs = to_backstore(new_path);
            if old_bs.exists() {
                if let Some(parent) = new_bs.parent() {
                    let _ = make_dir_all(parent);
                }
                let _ = std::fs::hard_link(&old_bs, &new_bs);
            }
        }

        // Emit event (lazy).
        #[cfg(feature = "events")]
        self.emit_event_lazy(|| EventKind::Created {
            path: new_path.to_string_lossy().to_string(),
        });

        Ok(())
    }

    /// Create a hard link with dirfd (relative to directory)
    pub fn linkat(&self, pid: &PID, old_path: &Path, new_path: &Path, _flags: u32) -> FsResult<()> {
        // Now that path resolution is done client-side, this just calls link with resolved paths
        self.link(pid, old_path, new_path)
    }

    /// Create a symbolic link with dirfd (relative to directory)
    pub fn symlinkat(&self, pid: &PID, target: &str, linkpath: &Path) -> FsResult<()> {
        // Now that path resolution is done client-side, this just calls symlink with resolved linkpath
        self.symlink(pid, target, linkpath)
    }

    /// Rename with dirfd (relative to directory)
    pub fn renameat(
        &self,
        pid: &PID,
        old_dirfd: u32,
        old_path: &Path,
        new_dirfd: u32,
        new_path: &Path,
    ) -> FsResult<()> {
        // For now, implement basic version - full implementation would need to handle AT_FDCWD
        let old_full_path = if old_dirfd == platform::AT_FDCWD as u32 {
            old_path.to_path_buf()
        } else {
            // TODO: Implement proper dirfd resolution
            return Err(FsError::NotImplemented);
        };

        let new_full_path = if new_dirfd == platform::AT_FDCWD as u32 {
            new_path.to_path_buf()
        } else {
            // TODO: Implement proper dirfd resolution
            return Err(FsError::NotImplemented);
        };

        self.rename(pid, &old_full_path, &new_full_path)
    }

    /// macOS-specific rename with extended flags
    pub fn renameatx_np(
        &self,
        pid: &PID,
        old_dirfd: u32,
        old_path: &Path,
        new_dirfd: u32,
        new_path: &Path,
        _flags: u32,
    ) -> FsResult<()> {
        // For now, implement as regular rename - full implementation would handle macOS-specific flags
        self.renameat(pid, old_dirfd, old_path, new_dirfd, new_path)
    }

    /// Unlink with dirfd (relative to directory)
    pub fn unlinkat(&self, pid: &PID, path: &Path, _flags: u32) -> FsResult<()> {
        // Now that path resolution is done client-side, this just calls unlink with resolved path
        self.unlink(pid, path)
    }

    /// Remove (alias for unlink)
    pub fn remove(&self, pid: &PID, path: &Path) -> FsResult<()> {
        self.unlink(pid, path)
    }

    /// Create directory with dirfd (relative to directory)
    pub fn mkdirat(&self, pid: &PID, path: &Path, mode: u32) -> FsResult<()> {
        // Now that path resolution is done client-side, this just calls mkdir with resolved path
        self.mkdir(pid, path, mode)
    }

    /// Read a symbolic link
    pub fn readlink(&self, pid: &PID, path: &Path) -> FsResult<String> {
        let nscope = self.branch_for_process(pid);
        // Links in the branch are followed before classification (M2).
        let expanded = self.expand_links_for(pid, path, false)?;
        let path: &Path = &expanded;
        // POSIX readlink demands a strict distinction between
        // "not a symlink" (EINVAL) and "no such file" (ENOENT).
        // Returning the wrong errno breaks consumers like libc
        // `realpath()` (walks each component with `lstat`+`readlink`;
        // EINVAL means "regular entry, keep going", ENOENT aborts)
        // and git lockfile.c (its real-path probe of
        // `.git/config.lock` uses readlink; the wrong errno makes
        // it skip the cleanup of the empty lock file, so subsequent
        // `open(O_CREAT|O_EXCL)` calls fail with EEXIST — bench-nim's
        // koch-boot hit, surfacing as
        // `fatal: could not set 'core.repositoryformatversion'`).
        //
        // Probe the host filesystem (via `std::fs::symlink_metadata` for
        // outside-workspace paths, via `lower_fs.stat` for workspace
        // paths that are only on the lower) so the
        // exists-but-not-a-symlink case always surfaces as
        // InvalidArgument (→ EINVAL) instead of NotFound (→ ENOENT)
        // or PathOutsideWorkspace (→ ENOTSUP/EACCES).
        let lower_lookup = |this: &Self| -> Option<FsResult<String>> {
            if let Some(lower_fs) = &this.lower_fs {
                match lower_fs.stat(path) {
                    Ok(attrs) if attrs.is_symlink => {
                        return lower_fs
                            .readlink(path)
                            .ok()
                            .map(|t| Ok(t.to_string_lossy().into_owned()));
                    }
                    Ok(_) => return Some(Err(FsError::InvalidArgument)),
                    Err(_) => {}
                }
            }
            None
        };
        let host_lookup = || -> FsResult<String> {
            match std::fs::symlink_metadata(path) {
                Ok(meta) if meta.is_symlink() => match std::fs::read_link(path) {
                    Ok(t) => Ok(t.to_string_lossy().into_owned()),
                    Err(_) => Err(FsError::Io(std::io::Error::other("readlink failed"))),
                },
                Ok(_) => Err(FsError::InvalidArgument),
                Err(e) => match e.kind() {
                    std::io::ErrorKind::NotFound => Err(FsError::NotFound),
                    std::io::ErrorKind::PermissionDenied => Err(FsError::AccessDenied),
                    _ => Err(FsError::Io(e)),
                },
            }
        };

        match self.resolve_path(pid, path) {
            Ok((node_id, _)) => {
                let nodes = self.nodes.lock().unwrap();
                let node = nodes.get(nscope, &node_id).ok_or(FsError::NotFound)?;
                match &node.kind {
                    NodeKind::Symlink { target, .. } => Ok(target.clone()),
                    _ => Err(FsError::InvalidArgument), // Not a symlink
                }
            }
            Err(FsError::NotFound) => {
                if self.lower_visible(pid, path) {
                    if let Some(res) = lower_lookup(self) {
                        return res;
                    }
                }
                Err(FsError::NotFound)
            }
            Err(FsError::PathOutsideWorkspace) => {
                // Path is outside the workspace entirely. Probe the host
                // filesystem directly so we return correct readlink
                // semantics for paths like `/home/.../dist/checksums/.git/...`
                // that the daemon classifies as outside the workspace
                // root.
                host_lookup()
            }
            Err(e) => Err(e),
        }
    }

    /// Create a symlink node
    fn create_symlink_node(
        &self,
        nscope: BranchId,
        target: String,
        kind: LinkKind,
    ) -> FsResult<NodeId> {
        let (now_sec, now_nsec) = Self::current_time_components();
        let node_id = self.allocate_node_id();
        self.link_nodes_exist.store(true, std::sync::atomic::Ordering::Relaxed);

        let node = Node {
            id: node_id,
            kind: NodeKind::Symlink { target, kind },
            times: FileTimes {
                atime: now_sec,
                atime_nsec: now_nsec,
                mtime: now_sec,
                mtime_nsec: now_nsec,
                ctime: now_sec,
                ctime_nsec: now_nsec,
                birthtime: now_sec,
                birthtime_nsec: now_nsec,
            },
            mode: 0o777, // Symlinks typically have full permissions
            uid: self.config.security.default_uid,
            gid: self.config.security.default_gid,
            special_kind: None,
            xattrs: HashMap::new(),
            acls: HashMap::new(),
            flags: 0,
            nlink: 1,
            stable_ino: None,
            host_identity: None,
            #[cfg(unix)]
            passthrough_fd: None,
        };

        let mut nodes = self.nodes.lock().unwrap();
        nodes.insert(nscope, node_id, node);

        Ok(node_id)
    }

    // M3: Branch Directory Architecture - _in_branch API variants
    // These methods allow operations on specific branches without binding the process

    /// Would [`FsCore::rmdir_in_branch`] remove the directory `path` of
    /// `branch` now? Answers exactly what it would — see
    /// [`FsCore::check_rmdir`] for why a caller asks first. It changes
    /// nothing, except that a directory only the lower layer has is copied
    /// up when it may be removed, as `rmdir_in_branch` copies it up
    /// ([`Self::copy_up_lower_dir_to_remove_in_branch`]).
    pub fn check_rmdir_in_branch(&self, branch: BranchId, pid: &PID, path: &Path) -> FsResult<()> {
        self.copy_up_lower_dir_to_remove_in_branch(branch, pid, path)?;
        self.plan_rmdir_in_branch(branch, pid, path).map(|_| ())
    }

    /// Remove a directory in a specific branch
    pub fn rmdir_in_branch(&self, branch: BranchId, pid: &PID, path: &Path) -> FsResult<()> {
        self.copy_up_lower_dir_to_remove_in_branch(branch, pid, path)?;
        let (node_id, parent_id, name) = self.plan_rmdir_in_branch(branch, pid, path)?;
        self.unlink_child_from_parent(branch, parent_id, &name);
        // A directory held open stays the object of the opens that hold it
        // (its node goes with the last of them, `Self::close`): until
        // 2026-10-09 its node was dropped here, and every query and listing
        // through such an open failed `NotFound`.
        if self.mark_handles_deleted(node_id) {
            if let Some(node) = self.nodes.lock().unwrap().get_mut(branch, &node_id) {
                node.nlink = 0;
            }
        } else {
            self.nodes.lock().unwrap().remove(branch, &node_id);
        }
        self.branch_object_left(branch, path, None);

        #[cfg(feature = "events")]
        self.emit_event(EventKind::Removed {
            path: path.to_string_lossy().to_string(),
        });

        Ok(())
    }

    /// Give `branch` a node for the directory `path` when only the lower
    /// layer has it, so [`FsCore::rmdir_in_branch`] removes it as a
    /// directory of the branch — the opens on it take the node and keep
    /// their object ([`Self::copy_up_lower_object_in_branch`]) — but only
    /// once it may: first refused, with nothing copied, as `rmdir` refuses
    /// it ([`Self::plan_rmdir`]) when it is not a directory, when it is not
    /// empty in the branch's view, or when the caller may not remove it
    /// from the directory that holds it
    /// ([`Self::check_lower_object_removal`]). Nothing for a directory the
    /// branch has a node for, or a name nothing is at: the plan judges it
    /// ([`Self::plan_rmdir_in_branch`]).
    ///
    /// Until 2026-12-12 the directory was copied up first, and the copy
    /// judged. Outside an interpose session a copy-up hands the copy, and
    /// each directory above it that it copies too, to the caller
    /// ([`Self::copy_up_from_lower_in_branch`]): the caller passed as the
    /// owner of the directory holding it, and so could remove an empty
    /// directory from another user's directory, sticky or not — through a
    /// FUSE host's `/branches/<id>/` — and a refusal left the copies.
    fn copy_up_lower_dir_to_remove_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> FsResult<()> {
        if !matches!(
            self.resolve_path_impl(branch, path, self.user_for_process(pid)),
            Err(FsError::NotFound)
        ) {
            return Ok(());
        }
        let Ok(attrs) = self.lower_stat_in_branch(branch, path) else {
            return Ok(());
        };
        if !attrs.is_dir || attrs.is_symlink {
            return Err(FsError::NotADirectory);
        }
        if self.branch_directory_has_entries(branch, path, None)? {
            return Err(FsError::DirectoryNotEmpty);
        }
        self.check_lower_object_removal(branch, pid, path, &attrs)?;
        self.copy_up_lower_object_in_branch(branch, pid, path)
    }

    /// The node [`FsCore::rmdir_in_branch`] removes — with its parent and
    /// its name there — or why it refuses. Changes nothing.
    fn plan_rmdir_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> FsResult<(NodeId, NodeId, String)> {
        let user_opt = self.user_for_process(pid);
        let (node_id, parent_info) = self.resolve_path_impl(branch, path, user_opt)?;

        let Some((parent_id, name)) = parent_info else {
            return Err(FsError::Busy); // Can't rmdir the root / mount point
        };

        let node = {
            let nodes = self.nodes.lock().unwrap();
            nodes.get(branch, &node_id).cloned().ok_or(FsError::NotFound)?
        };

        match &node.kind {
            // Empty in the branch's merged view, as `rmdir` judges it.
            NodeKind::Directory { children } => {
                if self.branch_directory_has_entries(branch, path, Some(children))? {
                    return Err(FsError::DirectoryNotEmpty);
                }
            }
            _ => return Err(FsError::NotADirectory),
        }

        self.check_dir_permissions(branch, pid, parent_id, Some(&node))?;
        Ok((node_id, parent_id, name))
    }

    /// Unlink a file in a specific branch
    pub fn unlink_in_branch(&self, branch: BranchId, pid: &PID, path: &Path) -> FsResult<()> {
        let user_opt = self.user_for_process(pid);
        let (node_id, parent_info) = match self.resolve_path_impl(branch, path, user_opt) {
            // A file only the lower layer has: the branch takes the name
            // (a whiteout), and the lower object is left as the host has it.
            // Until 2026-10-09 this was `NotFound`.
            Err(FsError::NotFound) if self.lower_visible_in_branch(branch, path) => {
                let attrs = self.lower_stat_in_branch(branch, path)?;
                if attrs.is_dir && !attrs.is_symlink {
                    return Err(FsError::IsADirectory);
                }
                self.check_lower_object_removal(branch, pid, path, &attrs)?;
                self.branch_object_left(branch, path, None);
                #[cfg(feature = "events")]
                self.emit_event(EventKind::Removed {
                    path: path.to_string_lossy().to_string(),
                });
                return Ok(());
            }
            other => other?,
        };

        let Some((parent_id, name)) = parent_info else {
            return Err(FsError::InvalidArgument); // Can't unlink root
        };

        let node = {
            let nodes = self.nodes.lock().unwrap();
            nodes.get(branch, &node_id).cloned().ok_or(FsError::NotFound)?
        };

        if let NodeKind::Directory { .. } = &node.kind {
            return Err(FsError::IsADirectory);
        }
        self.check_dir_permissions(branch, pid, parent_id, Some(&node))?;

        let has_open_handles = self.mark_handles_deleted(node_id);
        let remaining_links = self.decrement_link_count(branch, node_id);

        let (sec, nsec) = FsCore::current_time_components();
        {
            let mut nodes = self.nodes.lock().unwrap();
            if let Some(node) = nodes.get_mut(branch, &node_id) {
                node.times.ctime = sec;
                node.times.ctime_nsec = nsec;
            }
            if remaining_links == 0 && !has_open_handles {
                nodes.remove(branch, &node_id);
            }
        }

        self.unlink_child_from_parent(branch, parent_id, &name);
        // The lower layer's object at the name is gone from the branch too,
        // as `rmdir_in_branch` and a rename leave it: until 2026-10-09 a file
        // of the lower layer removed through the WinFsp volume read as
        // present again once its copy's node was unlinked.
        self.branch_object_left(branch, path, None);

        #[cfg(feature = "events")]
        self.emit_event(EventKind::Removed {
            path: path.to_string_lossy().to_string(),
        });

        Ok(())
    }

    /// May `pid` remove from `branch`'s view the lower layer's object at
    /// `path`, which the branch has no node for and the lower layer
    /// describes as `attrs`? The check a removal of the branch's own object
    /// makes ([`Self::check_dir_permissions`]): search on every directory
    /// above it, write and search on the one that holds its name, and in a
    /// sticky directory, that the caller owns the object or the directory
    /// (POSIX `unlink(2)` and `rmdir(2)`, `EACCES`/`EPERM`:
    /// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/unlink.html>,
    /// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/rmdir.html>).
    ///
    /// Each directory is judged by what the branch serves for it: its node
    /// when the branch has one, else the owner, group and mode the lower
    /// layer gives it, the ones `stat` reports for it — as
    /// [`Self::check_path_access`] judges an object only the lower layer
    /// has, and as `AgentHarborFS.md` § "Metadata Initialization in Overlay
    /// Mode" has it: "Access checks on unmodified paths use lower
    /// metadata". The sticky rule takes the object's owner from `attrs`
    /// ([`EntryOwner::of_lower`]).
    ///
    /// Nothing is copied up, whatever the answer: the removal leaves a
    /// whiteout, which needs no node for the directory. Outside an
    /// interpose session a copy-up hands the copy to the caller
    /// ([`Self::copy_up_from_lower_in_branch`]), and the first version of
    /// this check, of 2026-12-12 too, copied the directory up and judged
    /// the copy: the caller passed as the directory's owner, so it could
    /// remove what another user's directory held, sticky or not, and a
    /// refusal left the caller's copy behind.
    ///
    /// Until 2026-12-12 [`Self::unlink`], [`Self::unlink_in_branch`] and
    /// [`Self::rmdir`] whited such an object out with no check at all: a
    /// process could remove a workspace file or directory from its view,
    /// and from what its branch hands back, in a directory it may not write
    /// or search, or in a sticky one from another user.
    fn check_lower_object_removal(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        attrs: &Attributes,
    ) -> FsResult<()> {
        if !self.config.security.enforce_posix_permissions {
            return Ok(());
        }
        let object = EntryOwner::of_lower(attrs);
        let user_opt = self.user_for_process(pid);
        let path = Self::lexically_normalize_path(path);
        let parent = path.parent().ok_or(FsError::InvalidArgument)?;
        // The walk checks search on each directory it passes through
        // (`Self::resolve_path_impl`): every one above the directory when
        // the branch has a node for it, else every one down to the deepest
        // above it that the branch has a node for.
        match self.resolve_path_impl(branch, parent, user_opt.clone()) {
            Ok((parent_id, _)) => {
                return self.check_dir_permissions_for(branch, pid, parent_id, Some(object));
            }
            Err(FsError::NotFound) => {}
            Err(err) => return Err(err),
        }
        let Some(user) = user_opt else {
            return Err(FsError::AccessDenied);
        };
        // The branch has no node for the directory, nor for those between
        // it and that deepest one: only the lower layer has them. The
        // branch root always has a node, so the walk up ends there at the
        // latest: the workspace root, for the path of an interposed process.
        let search = RequestedAccess {
            read: false,
            write: false,
            execute: true,
        };
        for dir in parent.ancestors().skip(1) {
            match self.resolve_path_impl(branch, dir, Some(user.clone())) {
                Ok(_) => break,
                Err(FsError::NotFound) => {
                    let mode = self.lower_posix_mode_in_branch(branch, dir)?;
                    if !self.mode_allowed_for_user(mode, &user, search) {
                        return Err(FsError::AccessDenied);
                    }
                }
                Err(err) => return Err(err),
            }
        }
        let dir = self.lower_posix_mode_in_branch(branch, parent)?;
        let write_and_search = RequestedAccess {
            write: true,
            ..search
        };
        if !self.mode_allowed_for_user(dir, &user, write_and_search)
            || Self::sticky_rule_denies(dir.bits, dir.owner_uid, &user, object)
        {
            return Err(FsError::AccessDenied);
        }
        Ok(())
    }

    /// Give `branch` a node of its own for the lower-layer object at `path`
    /// when it has none — a directory the branch has not changed, which an
    /// open of it does not copy up ([`Self::opendir_in_branch`]) — so it can
    /// be removed or renamed; nothing when the branch has a node there or
    /// no object at all. The handles opened on the directory before it had a
    /// node take the node ([`Self::adopt_lower_dir_handles`]), so they keep
    /// their object through what follows.
    ///
    /// Until 2026-10-09 removing or renaming such a directory through the
    /// WinFsp volume failed `NotFound`.
    fn copy_up_lower_object_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> FsResult<()> {
        let user_opt = self.user_for_process(pid);
        match self.resolve_path_impl(branch, path, user_opt.clone()) {
            Err(FsError::NotFound)
                if self.lower_visible_in_branch(branch, path)
                    && self.lower_stat_in_branch(branch, path).is_ok() =>
            {
                self.copy_up_for_move(branch, pid, path)?;
                let (node_id, _) = self.resolve_path_impl(branch, path, user_opt)?;
                self.adopt_lower_dir_handles(branch, path, node_id);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Resolve `dir`, a directory a branch-explicit call is about to make a
    /// name in, copying it up first when only the lower layer has it.
    ///
    /// The plain entry points copy the parent up before they make anything
    /// in it ([`Self::ensure_overlay_copy_up`]); the `*_in_branch` ones
    /// resolved it in the branch's own nodes only, so on an overlay a create,
    /// `mkdir`, link or rename into a directory the branch had not copied up
    /// failed `NotFound` (`ENOENT` through a FUSE host's `/branches/<id>/`,
    /// which every host started without `--config` overlays). The copy-up
    /// runs only after the branch's own lookup failed, so a directory the
    /// branch already has costs no second walk.
    fn resolve_dir_for_new_name_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        dir: &Path,
        user_opt: Option<User>,
    ) -> FsResult<NodeId> {
        match self.resolve_path_impl(branch, dir, user_opt.clone()) {
            Ok((node_id, _)) => Ok(node_id),
            Err(FsError::NotFound) => {
                self.copy_up_lower_object_in_branch(branch, pid, dir)?;
                self.resolve_path_impl(branch, dir, user_opt).map(|(node_id, _)| node_id)
            }
            Err(err) => Err(err),
        }
    }

    /// Bind every handle of `branch` opened on the lower-layer directory at
    /// `path` while the branch had no node for it ([`NodeId`] 0) to
    /// `node_id`, the node the branch now has for it.
    fn adopt_lower_dir_handles(&self, branch: BranchId, path: &Path, node_id: NodeId) {
        let key = self.whiteout_key(path);
        let mut handles = self.handles.lock().unwrap();
        for handle in handles.values_mut().filter(|h| h.node_id == NodeId(0)) {
            if let HandleType::Directory {
                listed: Some((listed_branch, listed_path)),
                ..
            } = &handle.kind
            {
                if *listed_branch == branch && self.whiteout_key(listed_path) == key {
                    handle.node_id = node_id;
                }
            }
        }
    }

    /// Mark every open handle of `node_id` as holding an object that lost a
    /// name ([`HandleType::deleted`]), so the last of them to close removes
    /// the node when no name is left ([`Self::close`]); whether any handle
    /// holds it. A removed object stays the object of every open that holds
    /// it, as on POSIX file systems and on NTFS with POSIX-semantics deletes
    /// (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex>):
    /// those opens read, write and query it until they close.
    fn mark_handles_deleted(&self, node_id: NodeId) -> bool {
        let mut handles = self.handles.lock().unwrap();
        let mut held = false;
        for handle in handles.values_mut().filter(|h| h.node_id == node_id) {
            held = true;
            match &mut handle.kind {
                HandleType::File { deleted, .. } | HandleType::Directory { deleted, .. } => {
                    *deleted = true;
                }
            }
        }
        held
    }

    /// Rename a file/directory in a specific branch
    pub fn rename_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        old: &Path,
        new: &Path,
    ) -> FsResult<()> {
        self.rename_in_branch_with(branch, pid, old, new, RenameReplace::Posix)
    }

    /// [`Self::rename_in_branch`], replacing an object at `new` only as `how`
    /// allows ([`RenameReplace`]).
    pub fn rename_in_branch_with(
        &self,
        branch: BranchId,
        pid: &PID,
        old: &Path,
        new: &Path,
        how: RenameReplace,
    ) -> FsResult<()> {
        self.copy_up_lower_object_in_branch(branch, pid, old)?;
        let user_opt = self.user_for_process(pid);
        let (old_node_id, old_parent_info) =
            self.resolve_path_impl(branch, old, user_opt.clone())?;

        let Some((old_parent_id, old_name)) = old_parent_info else {
            return Err(FsError::InvalidArgument); // Can't rename root
        };

        let new_parent_path = new.parent().ok_or(FsError::InvalidArgument)?;
        let new_name = new.file_name().and_then(|n| n.to_str()).ok_or(FsError::InvalidName)?;

        let new_parent_id = self.resolve_dir_for_new_name_in_branch(
            branch,
            pid,
            new_parent_path,
            user_opt.clone(),
        )?;

        // Permission checks
        self.check_dir_permissions(branch, pid, old_parent_id, None)?;
        self.check_dir_permissions(branch, pid, new_parent_id, None)?;

        let old_is_dir = matches!(
            self.nodes.lock().unwrap().get(branch, &old_node_id).map(|n| &n.kind),
            Some(NodeKind::Directory { .. })
        );

        // A Windows rename replaces only as NTFS would; a case-only rename
        // of the object replaces nothing.
        if let RenameReplace::Windows { .. } = how {
            let case_only = old_parent_id == new_parent_id
                && old_name != new_name
                && crate::casefold::names_equal(&old_name, new_name, self.case_sensitivity());
            if case_only && self.case_only_windows_rename_collides(how) {
                return Err(FsError::AlreadyExists);
            }
            if !case_only {
                let dest_node = match self.resolve_path_impl(branch, new, user_opt.clone()) {
                    Ok((id, _)) if id == old_node_id => return Ok(()),
                    Ok((id, _)) => Some(self.get_node_clone(branch, id)?),
                    Err(FsError::NotFound) => None,
                    Err(e) => return Err(e),
                };
                let target = WindowsRenameTarget {
                    branch,
                    path: new,
                    node: dest_node.as_ref(),
                    attributes: || self.file_attributes_in_branch(branch, pid, new),
                };
                self.check_windows_rename_target(old_is_dir, target, how)?;
            }
        }

        // Check if destination exists, and if so, validate type
        // compatibility before letting `move_child_atomically` perform an
        // atomic swap.  Empty-directory-replaces-empty-directory is OK; a
        // destination directory that is not empty in the branch's merged
        // view is `Busy`.  A Windows rename was judged above.
        let posix_target = match how {
            RenameReplace::Posix => self.resolve_path_impl(branch, new, user_opt),
            RenameReplace::Windows { .. } => Err(FsError::InvalidArgument),
        };
        match posix_target {
            Ok((new_node_id, _)) => {
                let children = {
                    let nodes = self.nodes.lock().unwrap();
                    let new_node = nodes.get(branch, &new_node_id).ok_or(FsError::NotFound)?;
                    match &new_node.kind {
                        NodeKind::Directory { children } => Some(children.clone()),
                        _ => None,
                    }
                };
                if let Some(children) = children {
                    if self.branch_directory_has_entries(branch, new, Some(&children))? {
                        return Err(FsError::Busy);
                    }
                }
            }
            Err(FsError::NotFound) => {
                self.check_rename_onto_lower_object(branch, old_is_dir, new)?;
            }
            Err(_) => {}
        }

        // A directory takes everything its view holds with it.
        if old_is_dir {
            self.materialize_lower_tree(branch, pid, old)?;
        }

        // Atomic move (with overwrite) under a single `self.nodes` lock —
        // see `move_child_atomically` for the full contract.  Prior to this
        // refactor we did a separate `unlink_child_from_parent` + `nodes.remove`
        // before the move, which exposed a window where the destination was
        // briefly absent from its parent's children map.
        let displaced = self.move_child_atomically(
            branch,
            old_parent_id,
            &old_name,
            new_parent_id,
            new_name,
            old_node_id,
        )?;
        if let Some(displaced_id) = displaced {
            self.unlink_displaced_after_rename(branch, displaced_id);
        }
        self.branch_object_left(branch, old, Some(new));
        self.branch_moved_object_to(branch, new, old_is_dir);

        Ok(())
    }

    /// Create a symlink in a specific branch
    pub fn symlink_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        target: &Path,
        link: &Path,
    ) -> FsResult<()> {
        let target_str = target.to_str().ok_or(FsError::InvalidName)?;
        self.create_link_in_branch(branch, pid, target_str, link, LinkKind::Symlink)
    }

    /// Create a link node of `kind` in a specific branch — what
    /// [`Self::symlink_in_branch`] does for a POSIX symbolic link, for any
    /// Windows link kind (an archive import restores each link as the kind
    /// it was exported as; Windows-Sandbox-Transparency M3).
    pub fn create_link_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        target_str: &str,
        link: &Path,
        kind: LinkKind,
    ) -> FsResult<()> {
        Self::validate_symlink_target(target_str)?;

        let user_opt = self.user_for_process(pid);
        if self.resolve_path_impl(branch, link, user_opt.clone()).is_ok() {
            return Err(FsError::AlreadyExists);
        }

        let parent_path = link.parent().ok_or(FsError::InvalidArgument)?;
        let link_name = link.file_name().and_then(|n| n.to_str()).ok_or(FsError::InvalidName)?;

        let parent_id =
            self.resolve_dir_for_new_name_in_branch(branch, pid, parent_path, user_opt.clone())?;
        self.check_dir_permissions(branch, pid, parent_id, None)?;

        let node_id = self.allocate_node_id();
        let (now_sec, now_nsec) = Self::current_time_components();

        self.link_nodes_exist.store(true, std::sync::atomic::Ordering::Relaxed);
        let node = Node {
            id: node_id,
            kind: NodeKind::Symlink {
                target: target_str.to_string(),
                kind,
            },
            times: FileTimes {
                atime: now_sec,
                atime_nsec: now_nsec,
                mtime: now_sec,
                mtime_nsec: now_nsec,
                ctime: now_sec,
                ctime_nsec: now_nsec,
                birthtime: now_sec,
                birthtime_nsec: now_nsec,
            },
            mode: 0o777,
            uid: user_opt.as_ref().map(|u| u.uid).unwrap_or(self.config.security.default_uid),
            gid: user_opt.as_ref().map(|u| u.gid).unwrap_or(self.config.security.default_gid),
            special_kind: None,
            xattrs: HashMap::new(),
            acls: HashMap::new(),
            flags: 0,
            nlink: 1,
            stable_ino: None,
            host_identity: None,
            #[cfg(unix)]
            passthrough_fd: None,
        };

        self.nodes.lock().unwrap().insert(branch, node_id, node);
        self.link_child_into_parent(branch, parent_id, link_name, node_id)?;

        #[cfg(feature = "events")]
        self.emit_event(EventKind::Created {
            path: link.to_string_lossy().to_string(),
        });

        Ok(())
    }

    /// Read a symlink in a specific branch
    pub fn readlink_in_branch(&self, branch: BranchId, pid: &PID, path: &Path) -> FsResult<String> {
        let user_opt = self.user_for_process(pid);
        match self.resolve_path_impl(branch, path, user_opt) {
            Ok((node_id, _)) => {
                let nodes = self.nodes.lock().unwrap();
                let node = nodes.get(branch, &node_id).ok_or(FsError::NotFound)?;
                match &node.kind {
                    NodeKind::Symlink { target, .. } => Ok(target.clone()),
                    _ => Err(FsError::InvalidArgument),
                }
            }
            // A symlink that was in the workspace before the session has no
            // node in the branch, so `resolve_path_impl` reports NotFound. It
            // is still a symlink on the lower layer, and `readlink(2)` must
            // return its target — `getattr_in_branch` already falls through to
            // the lower here, so a branch-relative `.git` (the `repro`/`.repo`
            // gitlink every repo in the workspace carries) reports as a symlink
            // under `lstat` yet failed `readlink` with ENOENT, which breaks git
            // and every `realpath()` walk of a lower-only link. Mirror
            // `getattr_in_branch`'s fallback (gated on lower visibility, which
            // honours whiteouts, rather than on the Windows-only
            // `lower_links_followed`).
            Err(FsError::NotFound) if self.lower_visible_in_branch(branch, path) => {
                let lower = self.lower_fs.as_ref().ok_or(FsError::NotFound)?;
                match lower.lookup(path)? {
                    crate::LowerObject::Link { target, .. } => Ok(target),
                    // Exists on the lower but is not a link: readlink(2) says
                    // EINVAL, not ENOENT.
                    _ => Err(FsError::InvalidArgument),
                }
            }
            Err(e) => Err(e),
        }
    }

    /// The stored target and kind of the link node at `path` in `branch`
    /// (not followed) — what the WinFsp adapter reports for
    /// `FSCTL_GET_REPARSE_POINT` and the reparse-point attribute of a link in
    /// the branch (Windows-Sandbox-Transparency M4).  `InvalidArgument` when
    /// the node is no link, `NotFound` when nothing is there.
    ///
    /// A name the branch has no node for is the lower layer's: a link there
    /// (one already in the workspace before the session) is reported as the
    /// host stores it ([`LowerFs::lookup`]) — M4 left it reported as a plain
    /// object.
    ///
    /// No link in `path` is followed: WinFsp hands its file system paths
    /// whose links it has already resolved (`ResolveReparsePoints`), which is
    /// why the branch-explicit entry points do no `expand_branch_links`.
    pub fn link_query_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> FsResult<(String, LinkKind)> {
        let user_opt = self.user_for_process(pid);
        let node_id = match self.resolve_path_impl(branch, path, user_opt) {
            Ok((node_id, _)) => node_id,
            Err(FsError::NotFound)
                if self.lower_links_followed(branch)
                    && self.lower_visible_in_branch(branch, path) =>
            {
                let lower = self.lower_fs.as_ref().ok_or(FsError::NotFound)?;
                return match lower.lookup(path)? {
                    crate::LowerObject::Link { target, kind } => Ok((target, kind)),
                    _ => Err(FsError::InvalidArgument),
                };
            }
            Err(e) => return Err(e),
        };
        let nodes = self.nodes.lock().unwrap();
        match nodes.get(branch, &node_id).map(|n| &n.kind) {
            Some(NodeKind::Symlink { target, kind }) => Ok((target.clone(), *kind)),
            Some(_) => Err(FsError::InvalidArgument),
            None => Err(FsError::NotFound),
        }
    }

    /// `FSCTL_SET_REPARSE_POINT` on the existing node at `path` in `branch`:
    /// the node becomes a link node of `kind` with `target` (its
    /// SubstituteName, stored as given), with NTFS's rules — see
    /// [`Self::create_link`], whose `on_existing` form this is for the WinFsp
    /// adapter (Windows-Sandbox-Transparency M4).  The branch root cannot
    /// become a link (`Busy`).
    pub fn set_link_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        target: &str,
        kind: LinkKind,
    ) -> FsResult<()> {
        // A Windows link always names something: NTFS rejects an empty
        // SubstituteName.
        if target.is_empty() {
            return Err(FsError::InvalidArgument);
        }
        let user_opt = self.user_for_process(pid);
        let (node_id, parent) = self.resolve_path_impl(branch, path, user_opt)?;
        if parent.is_none() {
            return Err(FsError::Busy);
        }
        self.set_link_on_node(branch, node_id, target, kind)
    }

    /// `FSCTL_DELETE_REPARSE_POINT` on the link node at `path` in `branch`:
    /// see [`Self::delete_link`].  Returns the kind the link had.
    pub fn delete_link_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> FsResult<LinkKind> {
        let user_opt = self.user_for_process(pid);
        let (node_id, _) = self.resolve_path_impl(branch, path, user_opt)?;
        self.clear_link_on_node(branch, node_id)
    }

    /// Does `path` in `branch` pass THROUGH a link — a link node, or a link of
    /// the lower layer where the branch has no node ([`Self::lower_link_at`])
    /// — at any component but the last?  Free (no lookup) until some link
    /// node exists or the branch has a lower layer whose links are followed.
    ///
    /// The WinFsp adapter answers `STATUS_REPARSE` for such a path so WinFsp
    /// resolves the link before the access (`GetSecurityByName`, winfsp.h:
    /// "STATUS_REPARSE should be returned by file systems that support
    /// reparse points when they encounter a FileName that contains reparse
    /// points anywhere but the final path component").
    pub fn branch_path_crosses_link(&self, branch: BranchId, path: &Path) -> bool {
        use std::path::Component;
        let lower_links = self.lower_links_followed(branch);
        if !lower_links && !self.link_nodes_exist.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        let names: Vec<String> = path
            .components()
            .filter_map(|c| match c {
                Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        let Some((_, intermediate)) = names.split_last() else {
            return false;
        };
        let root_id = {
            let branches = self.branches.lock().unwrap();
            match branches.get(&branch) {
                Some(b) => b.root_id,
                None => return false,
            }
        };
        let cs = self.case_sensitivity();
        let left_branch_at = {
            let nodes = self.nodes.lock().unwrap();
            let mut node_id = root_id;
            let mut left_branch_at = None;
            for (index, name) in intermediate.iter().enumerate() {
                let Some(NodeKind::Directory { children }) =
                    nodes.get(branch, &node_id).map(|n| &n.kind)
                else {
                    return false;
                };
                let Some(child_id) = crate::casefold::get(children, name, cs) else {
                    left_branch_at = Some(index);
                    break;
                };
                match nodes.get(branch, child_id).map(|n| &n.kind) {
                    Some(NodeKind::Symlink { .. }) => return true,
                    Some(_) => node_id = *child_id,
                    None => return false,
                }
            }
            left_branch_at
        };
        match left_branch_at {
            Some(from) if lower_links => self
                .lower_link_at(branch, Path::new("/"), &names, from, intermediate.len())
                .is_ok_and(|link| link.is_some()),
            _ => false,
        }
    }

    /// Set file times in a specific branch
    pub fn set_times_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        times: FileTimes,
    ) -> FsResult<()> {
        let user_opt = self.user_for_process(pid);
        let (node_id, _) = self.resolve_path_impl(branch, path, user_opt)?;
        self.update_node_times(branch, node_id, times);
        Ok(())
    }

    /// Set file times in a specific branch using TimespecData pairs.
    ///
    /// This mirrors `utimensat()` but routes through branch-specific path resolution.
    /// It correctly handles UTIME_NOW and UTIME_OMIT semantics in the nsec field.
    pub fn utimensat_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        times: Option<(TimespecData, TimespecData)>,
    ) -> FsResult<()> {
        let user_opt = self.user_for_process(pid);
        let (node_id, _) = self.resolve_path_impl(branch, path, user_opt)?;
        self.update_node_times_with_specs(pid, node_id, times)
    }

    /// Set file owner in a specific branch
    pub fn set_owner_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        uid: u32,
        gid: u32,
    ) -> FsResult<()> {
        // Overlay: copy a lower-only file up into this branch before mutating
        // its metadata, as the process-branch `set_owner` does.
        self.ensure_overlay_copy_up_in_branch(branch, pid, path)?;
        let user_opt = self.user_for_process(pid);
        let (node_id, _) = self.resolve_path_impl(branch, path, user_opt)?;

        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(branch, &node_id).ok_or(FsError::NotFound)?;

        if self.config.security.enforce_posix_permissions {
            if let Some(user) = self.user_for_process(pid) {
                if user.uid != 0 {
                    return Err(FsError::AccessDenied);
                }
            } else {
                return Err(FsError::AccessDenied);
            }
        }

        node.uid = uid;
        node.gid = gid;

        let (sec, nsec) = FsCore::current_time_components();
        node.times.ctime = sec;
        node.times.ctime_nsec = nsec;

        Ok(())
    }

    /// Set file mode in a specific branch
    pub fn set_mode_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        mode: u32,
    ) -> FsResult<()> {
        // Overlay: copy a lower-only file up into this branch before mutating
        // its metadata, as the process-branch `set_mode` does.
        self.ensure_overlay_copy_up_in_branch(branch, pid, path)?;
        let user_opt = self.user_for_process(pid);
        let (node_id, _) = self.resolve_path_impl(branch, path, user_opt)?;
        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(branch, &node_id).ok_or(FsError::NotFound)?;
        let new_mode = self.sanitize_mode_change(pid, node, mode)?;
        node.mode = new_mode;

        let (sec, nsec) = FsCore::current_time_components();
        node.times.ctime = sec;
        node.times.ctime_nsec = nsec;

        #[cfg(feature = "events")]
        drop(nodes);
        #[cfg(feature = "events")]
        self.emit_event(EventKind::Modified {
            path: path.to_string_lossy().to_string(),
        });

        Ok(())
    }

    /// Truncate file by path in a specific branch.
    ///
    /// Used by the FSKit extension's `setAttributes(.size)` handler.
    pub fn truncate_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        length: u64,
    ) -> FsResult<()> {
        // Copy a lower-only file up into the operated branch before truncating,
        // as the process-branch `truncate` does. Otherwise the node lookup
        // below fails NotFound for a not-yet-copied-up lower file.
        self.ensure_overlay_copy_up_in_branch(branch, pid, path)?;
        let user_opt = self.user_for_process(pid);
        let (node_id, _) = self.resolve_path_impl(branch, path, user_opt)?;

        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(branch, &node_id).ok_or(FsError::NotFound)?;

        match &mut node.kind {
            NodeKind::File { streams } => {
                if let Some(stream) = streams.get_mut("") {
                    if self.is_content_shared(stream) {
                        let new_content_id = self.storage.clone_cow(stream.content_id)?;
                        stream.content_id = new_content_id;
                        stream.mark_dirty();
                    }
                    if length != stream.size {
                        self.storage.truncate(stream.content_id, length)?;
                        stream.size = length;
                    }
                } else if length > 0 {
                    // Allocate an empty stream and set the metadata size.
                    // The backstore file (if any) holds the actual sparse data on disk;
                    // the VFS only needs to track the logical size without allocating
                    // potentially huge amounts of memory for zero-fill.
                    let content_id = self.storage.allocate(&[])?;
                    streams.insert("".to_string(), StreamState::new(content_id, length));
                } else {
                    let content_id = self.storage.allocate(&[])?;
                    streams.insert("".to_string(), StreamState::new(content_id, 0));
                }
            }
            _ => return Err(FsError::InvalidArgument),
        }

        let (sec, nsec) = FsCore::current_time_components();
        node.times.ctime = sec;
        node.times.ctime_nsec = nsec;
        node.times.mtime = sec;
        node.times.mtime_nsec = nsec;

        #[cfg(feature = "events")]
        {
            let event_path = path.to_string_lossy().to_string();
            drop(nodes);
            self.emit_event(EventKind::Modified { path: event_path });
        }

        Ok(())
    }

    /// Create a hard link in a specific branch
    pub fn link_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        old: &Path,
        new: &Path,
    ) -> FsResult<()> {
        // Copy a lower-only source up into the operated branch first, so both
        // names can share one real upper inode (as the process-branch `link`
        // does). Otherwise the source node lookup below fails NotFound.
        self.ensure_overlay_copy_up_in_branch(branch, pid, old)?;
        let user_opt = self.user_for_process(pid);
        let (old_node_id, _) = self.resolve_path_impl(branch, old, user_opt.clone())?;

        {
            let nodes = self.nodes.lock().unwrap();
            let node = nodes.get(branch, &old_node_id).ok_or(FsError::NotFound)?;
            if matches!(node.kind, NodeKind::Directory { .. }) {
                return Err(FsError::IsADirectory);
            }
        }

        if self.resolve_path_impl(branch, new, user_opt.clone()).is_ok() {
            return Err(FsError::AlreadyExists);
        }

        let new_parent_path = new.parent().ok_or(FsError::InvalidArgument)?;
        let new_name = new.file_name().and_then(|n| n.to_str()).ok_or(FsError::InvalidName)?;

        let new_parent_id =
            self.resolve_dir_for_new_name_in_branch(branch, pid, new_parent_path, user_opt)?;
        self.check_dir_permissions(branch, pid, new_parent_id, None)?;
        self.link_child_into_parent(branch, new_parent_id, new_name, old_node_id)?;
        self.increment_link_count(branch, old_node_id);

        Ok(())
    }

    /// Get filesystem statistics in a specific branch
    pub fn statfs_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> FsResult<StatfsData> {
        let user_opt = self.user_for_process(pid);
        let _ = self.resolve_path_impl(branch, path, user_opt)?;
        // Per-branch statfs reuses the global capacity computation; CoW
        // overlays don't have an independent quota.
        self.statfs(pid, path)
    }

    /// Check path access in a specific branch
    pub fn check_path_access_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        r: bool,
        w: bool,
        x: bool,
    ) -> FsResult<()> {
        let user_opt = self.user_for_process(pid);

        if self.config.security.enforce_posix_permissions {
            let Some(user) = user_opt else {
                return Err(FsError::AccessDenied);
            };
            let allowed = match self.resolve_path_impl(branch, path, Some(user.clone())) {
                Ok((node_id, _)) => {
                    let nodes = self.nodes.lock().unwrap();
                    let node = nodes.get(branch, &node_id).ok_or(FsError::NotFound)?;
                    self.allowed_for_user(node, &user, r, w, x)
                }
                Err(FsError::NotFound) if self.lower_visible_in_branch(branch, path) => {
                    let attributes = self.lower_fs.as_ref().ok_or(FsError::NotFound)?.stat(path)?;
                    self.mode_allowed_for_user(
                        PosixMode {
                            owner_uid: attributes.uid,
                            owner_gid: attributes.gid,
                            bits: attributes.mode(),
                        },
                        &user,
                        RequestedAccess {
                            read: r,
                            write: w,
                            execute: x,
                        },
                    )
                }
                Err(err) => return Err(err),
            };
            if !allowed {
                return Err(FsError::AccessDenied);
            }
        } else {
            match self.resolve_path_impl(branch, path, user_opt) {
                Ok(_) => {}
                Err(FsError::NotFound)
                    if self.lower_visible_in_branch(branch, path)
                        && self.lower_fs.as_ref().is_some_and(|lower| lower.stat(path).is_ok()) => {
                }
                Err(err) => return Err(err),
            }
        }

        Ok(())
    }

    /// Get extended attribute in a specific branch
    pub fn xattr_get_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        name: &str,
    ) -> FsResult<Vec<u8>> {
        let user_opt = self.user_for_process(pid);
        let (node_id, _) = self.resolve_path_impl(branch, path, user_opt)?;
        let nodes = self.nodes.lock().unwrap();
        let node = nodes.get(branch, &node_id).ok_or(FsError::NotFound)?;
        node.xattrs.get(name).cloned().ok_or(FsError::NotFound)
    }

    /// Set extended attribute in a specific branch
    pub fn xattr_set_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        name: &str,
        value: &[u8],
    ) -> FsResult<()> {
        // Copy a lower-only file up before recording an xattr on it, as the
        // process-branch `xattr_set` does; otherwise the node lookup fails
        // NotFound for a not-yet-copied-up lower file.
        self.ensure_overlay_copy_up_in_branch(branch, pid, path)?;
        let user_opt = self.user_for_process(pid);
        let (node_id, _) = self.resolve_path_impl(branch, path, user_opt)?;
        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(branch, &node_id).ok_or(FsError::NotFound)?;
        node.xattrs.insert(name.to_string(), value.to_vec());

        let (sec, nsec) = FsCore::current_time_components();
        node.times.ctime = sec;
        node.times.ctime_nsec = nsec;

        Ok(())
    }

    /// List extended attributes in a specific branch
    pub fn xattr_list_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> FsResult<Vec<String>> {
        let user_opt = self.user_for_process(pid);
        let (node_id, _) = self.resolve_path_impl(branch, path, user_opt)?;
        let nodes = self.nodes.lock().unwrap();
        let node = nodes.get(branch, &node_id).ok_or(FsError::NotFound)?;
        Ok(node.xattrs.keys().cloned().collect())
    }

    /// Remove extended attribute in a specific branch
    pub fn xattr_remove_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
        name: &str,
    ) -> FsResult<()> {
        // Copy a lower-only file up first (as the process-branch `xattr_remove`
        // does), so this resolves the file and reports "no such attribute"
        // rather than failing ENOENT on a pristine workspace file.
        self.ensure_overlay_copy_up_in_branch(branch, pid, path)?;
        let user_opt = self.user_for_process(pid);
        let (node_id, _) = self.resolve_path_impl(branch, path, user_opt)?;
        let mut nodes = self.nodes.lock().unwrap();
        let node = nodes.get_mut(branch, &node_id).ok_or(FsError::NotFound)?;
        node.xattrs.remove(name).ok_or(FsError::NotFound)?;

        let (sec, nsec) = FsCore::current_time_components();
        node.times.ctime = sec;
        node.times.ctime_nsec = nsec;

        Ok(())
    }

    /// Open a directory in a specific branch
    pub fn opendir_in_branch(
        &self,
        branch: BranchId,
        pid: &PID,
        path: &Path,
    ) -> FsResult<HandleId> {
        let user_opt = self.user_for_process(pid);

        // What the open finds out, without listing anything: the entries are
        // listed at the first read of the handle (`DirListing`,
        // `Self::list_branch_dir`).  The upper layer's directory is
        // permission-checked here; a directory only the lower layer has (a
        // fresh branch with no writes yet) must be one there.
        let node_id = match self.resolve_path_impl(branch, path, user_opt) {
            Ok((node_id, _)) => {
                let nodes = self.nodes.lock().unwrap();
                let node = nodes.get(branch, &node_id).ok_or(FsError::NotFound)?;
                if !matches!(node.kind, NodeKind::Directory { .. }) {
                    return Err(FsError::NotADirectory);
                }

                if self.config.security.enforce_posix_permissions {
                    if let Some(user) = self.user_for_process(pid) {
                        if !self.allowed_for_user(node, &user, true, false, false) {
                            return Err(FsError::AccessDenied);
                        }
                    }
                }
                node_id
            }
            Err(FsError::NotFound) => {
                if self.lower_visible_in_branch(branch, path) && self.lower_fs.is_some() {
                    self.check_lower_dir_listable(path)?;
                    // No upper node, use a sentinel node id (matches what
                    // opendir() does for lower-only directory handles).
                    NodeId(0)
                } else {
                    return Err(FsError::NotFound);
                }
            }
            Err(e) => return Err(e),
        };

        let handle_id = self.allocate_handle_id();
        let handle = Handle {
            id: handle_id,
            owner: pid.0,
            branch,
            node_id,
            path: self.handle_path_for_events(path),
            kind: HandleType::Directory {
                position: 0,
                listing: DirListing::Deferred(DirListingSource::Branch {
                    branch,
                    pid: *pid,
                    path: path.to_path_buf(),
                }),
                listed: Some((branch, path.to_path_buf())),
                deleted: false,
            },
        };

        self.insert_handle(handle)?;
        Ok(handle_id)
    }

    /// The entries of the directory `path` of `branch`, listed now — the
    /// listing of a handle [`Self::opendir_in_branch`] opened. Two arms:
    ///
    /// 1. Upper layer has the directory.  If the branch is unsealed and
    ///    overlay is enabled, merge upper children with the lower-layer
    ///    entries via the same shape as `readdir_plus_overlay`.  When the
    ///    branch is sealed (Eager materialization at branch creation time)
    ///    only the upper entries are listed — that's the snapshotted
    ///    point-in-time view.
    ///
    /// 2. Upper layer doesn't have the directory.  This is the case for a
    ///    fresh branch with no writes yet, where the lower workspace is the
    ///    only source.  Fall through to `lower_fs.readdir(path)`, filtering
    ///    whiteouts.  Without this arm the WinFSP cwd `\branches\<id>\`
    ///    showed up as empty because the bare branch root has no upper-layer
    ///    entries — this is exactly the "WinFSP sandbox sees an empty
    ///    workspace" regression the fs-snapshots harness's canary tests
    ///    would have caught.
    fn list_branch_dir(&self, branch: BranchId, pid: &PID, path: &Path) -> FsResult<Vec<DirEntry>> {
        let user_opt = self.user_for_process(pid);
        match self.resolve_path_impl(branch, path, user_opt) {
            Ok((node_id, _)) => {
                let nodes = self.nodes.lock().unwrap();
                let node = nodes.get(branch, &node_id).ok_or(FsError::NotFound)?;
                let children = match &node.kind {
                    NodeKind::Directory { children } => children.clone(),
                    _ => return Err(FsError::NotADirectory),
                };
                let plus = if self.should_fallback_to_lower_for_branch(branch) {
                    self.readdir_plus_overlay_for_branch(
                        branch,
                        path,
                        &children,
                        nodes.table(branch).ok_or(FsError::NotFound)?,
                    )?
                } else {
                    self.readdir_plus_upper_only(
                        &children,
                        nodes.table(branch).ok_or(FsError::NotFound)?,
                    )?
                };
                Ok(plus.into_iter().map(|(entry, _)| entry).collect())
            }
            Err(FsError::NotFound)
                if self.lower_visible_in_branch(branch, path) && self.lower_fs.is_some() =>
            {
                self.lower_entries_in_branch(branch, path)
            }
            Err(FsError::NotFound) => Err(FsError::NotFound),
            Err(e) => Err(e),
        }
    }

    /// Branch-aware analogue of `readdir_plus_overlay`.
    ///
    /// The pid-scoped version (`readdir_plus_overlay`) reads `is_whiteout(pid, …)`
    /// which resolves whiteouts against the branch the *process* is bound to;
    /// the WinFSP host doesn't bind processes to branches (it dispatches per
    /// path, since each call carries the branch id in the URL) so the
    /// resolution has to be explicit.  Same semantics otherwise: union
    /// lower (workspace) + upper (branch CoW) entries, upper wins on name
    /// collisions, whiteouts hide a lower entry.
    fn readdir_plus_overlay_for_branch(
        &self,
        branch: BranchId,
        path: &Path,
        upper_children: &HashMap<String, NodeId>,
        nodes: &crate::node_tables::NodeMap,
    ) -> FsResult<Vec<(DirEntry, Attributes)>> {
        // Keyed by `casefold::fold_key`, NOT by the raw name: "upper shadows
        // lower" has to hold under the configured case policy.  With an
        // exact-name key under `InsensitivePreserving`, a `config` in the
        // lower layer and a `CoNfIg` written into the upper layer both
        // survive the merge and the directory lists one file twice — the
        // `git init` symptom.  Each value keeps the winning entry's own
        // `DirEntry.name`, which is the case-*preserving* half.
        let cs = self.case_sensitivity();
        let mut entries: HashMap<String, (DirEntry, Attributes)> = HashMap::new();

        if let Some(lower_fs) = &self.lower_fs {
            if let Ok(lower_dir_entries) = self.lower_entries_in_branch(branch, path) {
                for entry in lower_dir_entries {
                    let entry_path = path.join(&entry.name);
                    if let Ok(attrs) = lower_fs.stat(&entry_path) {
                        entries.insert(crate::casefold::fold_key(&entry.name, cs), (entry, attrs));
                    }
                }
            }
        }

        for (name, child_id) in upper_children {
            if let Some(child_node) = nodes.get(child_id) {
                let (is_dir, is_symlink, len) = match &child_node.kind {
                    NodeKind::Directory { .. } => (true, false, 0),
                    NodeKind::File { streams } => {
                        let size = streams.get("").map(|stream| stream.size).unwrap_or(0);
                        (false, false, size)
                    }
                    NodeKind::Symlink { target, .. } => (false, true, target.len() as u64),
                };
                let dir_entry = DirEntry {
                    name: name.clone(),
                    is_dir,
                    is_symlink,
                    len,
                    link_kind: Self::node_link_kind(child_node),
                };
                let perm_bits = child_node.mode & 0o777;
                let attributes = Attributes {
                    len,
                    times: child_node.times,
                    uid: child_node.uid,
                    gid: child_node.gid,
                    is_dir,
                    is_symlink,
                    special_kind: child_node.special_kind.clone(),
                    nlink: child_node.nlink,
                    mode_user: FileMode {
                        read: (perm_bits & 0o400) != 0,
                        write: (perm_bits & 0o200) != 0,
                        exec: (perm_bits & 0o100) != 0,
                    },
                    mode_group: FileMode {
                        read: (perm_bits & 0o040) != 0,
                        write: (perm_bits & 0o020) != 0,
                        exec: (perm_bits & 0o010) != 0,
                    },
                    mode_other: FileMode {
                        read: (perm_bits & 0o004) != 0,
                        write: (perm_bits & 0o002) != 0,
                        exec: (perm_bits & 0o001) != 0,
                    },
                    mode_bits: child_node.mode,
                };
                entries.insert(crate::casefold::fold_key(name, cs), (dir_entry, attributes));
            }
        }

        let mut result: Vec<_> = entries.into_values().collect();
        result.sort_by(|a, b| a.0.name.cmp(&b.0.name));
        Ok(result)
    }

    /// Clean up process entries - removes stale process information
    pub fn process_cleanup(&self, pid: u32) -> FsResult<()> {
        let mut process_branches = self.process_branches.lock().unwrap();
        process_branches.remove(&pid);
        drop(process_branches);

        let mut process_identities = self.process_identities.lock().unwrap();
        process_identities.remove(&pid);
        drop(process_identities);

        let mut process_children = self.process_children.lock().unwrap();
        process_children.remove(&pid);
        drop(process_children);

        let mut process_parents = self.process_parents.lock().unwrap();
        process_parents.remove(&pid);
        drop(process_parents);

        let mut process_dirfd_mappings = self.process_dirfd_mappings.lock().unwrap();
        process_dirfd_mappings.remove(&pid);
        drop(process_dirfd_mappings);

        Ok(())
    }
}

/// Synthesise default `Attributes` for a newly-created empty file.
/// Used by `fd_open_windows_resolve` to register the file in the VFS
/// metadata tree after creating it on the backstore.  Without this
/// registration, subsequent `resolve_path` calls from other processes
/// (or even the same process after close+reopen) return `NotFound`,
/// breaking the write-then-read invariant across the interpose pipeline.
fn synthesize_new_file_attrs() -> crate::types::Attributes {
    use crate::types::{Attributes, FileMode, FileTimes};
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let times = FileTimes {
        atime: now_secs,
        atime_nsec: 0,
        mtime: now_secs,
        mtime_nsec: 0,
        ctime: now_secs,
        ctime_nsec: 0,
        birthtime: now_secs,
        birthtime_nsec: 0,
    };
    Attributes {
        len: 0,
        times,
        uid: 0,
        gid: 0,
        is_dir: false,
        is_symlink: false,
        special_kind: None,
        nlink: 1,
        mode_user: FileMode {
            read: true,
            write: true,
            exec: false,
        },
        mode_group: FileMode {
            read: true,
            write: false,
            exec: false,
        },
        mode_other: FileMode {
            read: true,
            write: false,
            exec: false,
        },
        mode_bits: 0o644,
    }
}

fn create_bump_backing_tempfile() -> std::io::Result<tempfile::NamedTempFile> {
    match std::env::var_os(ENV_BUMP_BACKING_DIR) {
        Some(value) if !value.is_empty() => create_bump_backing_tempfile_in(Path::new(&value)),
        _ => tempfile::Builder::new().prefix("agentharborfs-bump-").suffix(".raw").tempfile(),
    }
}

fn create_bump_backing_tempfile_in(backing_dir: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    fs::create_dir_all(backing_dir)?;
    tempfile::Builder::new()
        .prefix("agentharborfs-bump-")
        .suffix(".raw")
        .tempfile_in(backing_dir)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimestampIntent {
    Now,
    Specific,
    Omit,
}

/// The object a Windows rename finds at its new name, as
/// [`FsCore::check_windows_rename_target`] asks about it: the branch's node
/// there, if any, and how to read its `FILE_ATTRIBUTE_*` bits.
struct WindowsRenameTarget<'a, F: FnOnce() -> Option<u32>> {
    branch: BranchId,
    path: &'a Path,
    node: Option<&'a Node>,
    attributes: F,
}

/// Who makes the backstore copy of a FILE an interposed open creates
/// ([`FsCore::fd_open_windows_resolve_target_for_open`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewFile {
    /// The resolver makes it, with the attributes the open names, before it
    /// returns.
    Here,
    /// The caller's own open of the returned path makes it
    /// ([`WindowsOpenTarget::create_pending`]).
    CallersOpen,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::Path;

    struct EnvVarGuard {
        name: &'static str,
        previous: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(name: &'static str, value: &Path) -> Self {
            let previous = std::env::var_os(name);
            std::env::set_var(name, value);
            Self { name, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.name, value),
                None => std::env::remove_var(self.name),
            }
        }
    }

    fn create_test_fs() -> FsCore {
        create_test_fs_with_security(crate::config::SecurityPolicy::default())
    }

    fn create_test_fs_with_security(security: crate::config::SecurityPolicy) -> FsCore {
        // Use the same config as the main lib.rs tests
        let config = crate::FsConfig {
            case_sensitivity: crate::CaseSensitivity::Sensitive,
            memory: crate::MemoryPolicy {
                max_bytes_in_memory: Some(1024 * 1024),
                spill_directory: None,
            },
            limits: crate::FsLimits {
                max_open_handles: 1000,
                max_branches: 100,
                max_snapshots: 1000,
            },
            cache: crate::CachePolicy {
                attr_ttl_ms: 1000,
                entry_ttl_ms: 1000,
                negative_ttl_ms: 1000,
                enable_readdir_plus: true,
                auto_cache: true,
                writeback_cache: false,
                direct_io: false,
                enable_passthrough: true,
            },
            enable_xattrs: true,
            enable_ads: false,
            track_events: true,
            security,
            backstore: crate::config::BackstoreMode::InMemory,
            overlay: crate::config::OverlayConfig::default(),
            interpose: crate::config::InterposeConfig::default(),
        };
        FsCore::new(config).unwrap()
    }

    fn create_test_pid(fs: &FsCore) -> PID {
        fs.register_process(12345, 12345, 1000, 1000)
    }

    /// SDS1: a writable carve-out strictly inside a blacklisted directory (a
    /// session's own `recordings/<id>/artifacts`) stays reachable, while the
    /// rest of the blacklisted directory, and a carve-out that tries to
    /// re-open the blacklisted directory itself, stay denied.
    #[test]
    fn nested_carveout_is_an_exception_to_its_blacklisted_ancestor() {
        let root = if cfg!(windows) {
            PathBuf::from(r"C:\fx")
        } else {
            PathBuf::from("/fx")
        };
        let recordings = root.join("state").join("recordings");
        let artifacts = recordings.join("s1").join("artifacts");
        let policy = crate::config::PathPolicyConfig {
            writable_carveouts: vec![artifacts.clone(), root.join("vault")],
            blacklisted_paths: vec![recordings.clone(), root.join("vault")],
            ..crate::config::PathPolicyConfig::default()
        };
        assert!(!FsCore::blacklist_covers(&policy, &artifacts));
        assert!(!FsCore::blacklist_covers(
            &policy,
            &artifacts.join("report.md")
        ));
        assert!(FsCore::blacklist_covers(
            &policy,
            &recordings.join("s2").join("recording.ahr")
        ));
        assert!(FsCore::blacklist_covers(
            &policy,
            &recordings.join("s1").join("recording.ahr")
        ));
        assert!(FsCore::blacklist_covers(&policy, &recordings));
        assert!(
            FsCore::blacklist_covers(&policy, &root.join("vault").join("umk.json")),
            "a carve-out equal to the blacklisted path does not un-hide it"
        );
        assert!(!FsCore::blacklist_covers(&policy, &root.join("elsewhere")));
    }

    /// SECURITY regression: in interpose mode the blacklist must cover
    /// symlink TARGETS, not just the link path the agent named. An agent
    /// that creates `link -> <blacklisted host file>` inside its workspace
    /// and then reads `link` must be denied, because in interpose mode the
    /// kernel resolves the link against the real host FS.
    ///
    /// Symlink semantics differ on Windows (privileged operation without
    /// developer mode, no unix `symlink` primitive on `std::fs`), so this
    /// probe is Unix-only. The equivalent Windows guarantee is covered by
    /// the WinFsp-host blacklist path in `agentharborfs-winfsp-host` E2E tests.
    #[cfg(unix)]
    #[test]
    fn interpose_symlink_to_blacklisted_target_is_denied() {
        let tmp = tempfile::tempdir().expect("tempdir");
        // The "blacklisted host path" — a real file outside the workspace.
        let secret_dir = tmp.path().join("secret");
        std::fs::create_dir_all(&secret_dir).unwrap();
        let secret_file = secret_dir.join("passwd");
        std::fs::write(&secret_file, b"root:x:0:0").unwrap();

        // A workspace area the agent controls, containing a symlink that
        // points at the blacklisted target.
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let link = work.join("link");
        std::os::unix::fs::symlink(&secret_file, &link).unwrap();

        // Build an interpose-mode FsCore whose blacklist names the secret
        // directory by its real path.
        let mut config = crate::FsConfig {
            case_sensitivity: crate::CaseSensitivity::Sensitive,
            memory: crate::MemoryPolicy {
                max_bytes_in_memory: Some(1024 * 1024),
                spill_directory: None,
            },
            limits: crate::FsLimits {
                max_open_handles: 1000,
                max_branches: 100,
                max_snapshots: 1000,
            },
            cache: crate::CachePolicy {
                attr_ttl_ms: 1000,
                entry_ttl_ms: 1000,
                negative_ttl_ms: 1000,
                enable_readdir_plus: true,
                auto_cache: true,
                writeback_cache: false,
                direct_io: false,
                enable_passthrough: true,
            },
            enable_xattrs: true,
            enable_ads: false,
            track_events: true,
            security: crate::config::SecurityPolicy::default(),
            backstore: crate::config::BackstoreMode::InMemory,
            overlay: crate::config::OverlayConfig::default(),
            interpose: crate::config::InterposeConfig::default(),
        };
        config.interpose.enabled = true;
        // Canonicalize the blacklist entry so it matches the realpath the
        // classifier computes.
        let canon_secret = std::fs::canonicalize(&secret_dir).unwrap();
        config.overlay.path_policy.blacklisted_paths = vec![canon_secret];
        config.overlay.path_policy.workspace_roots = vec![std::fs::canonicalize(&work).unwrap()];

        let fs = FsCore::new(config).unwrap();

        // The symlink path itself is NOT lexically blacklisted (it lives in
        // the workspace), but its resolved target IS — so the classifier
        // must return Blacklisted.
        let category = fs.classify_path(BranchId::DEFAULT, &link);
        assert_eq!(
            category,
            PathCategory::Blacklisted,
            "symlink to blacklisted host target must classify as Blacklisted in interpose mode"
        );

        // A non-symlink workspace file must still be classified normally.
        let normal = work.join("normal.txt");
        std::fs::write(&normal, b"ok").unwrap();
        let normal_cat = fs.classify_path(BranchId::DEFAULT, &normal);
        assert_ne!(
            normal_cat,
            PathCategory::Blacklisted,
            "a regular workspace file must not be blacklisted"
        );
    }

    /// Windows counterpart of [`interpose_symlink_to_blacklisted_target_is_denied`]
    /// for § 5.11 "junctions / mount points / directory symlinks onto the
    /// workspace volume": in interpose mode a reparse point the kernel follows
    /// is classified by its RESOLVED target.  A directory junction placed
    /// OUTSIDE the workspace that points into a blacklisted directory must
    /// classify as `Blacklisted`, and one that points into the workspace as
    /// `Workspace` (so the access goes through the overlay, not the host).
    ///
    /// The policy roots are given in their plain drive-letter spelling on
    /// purpose: `std::fs::canonicalize` returns a `\\?\` verbatim path on
    /// Windows, and before `strip_verbatim_prefix` the realpath comparison
    /// could never match such a root — so this also pins that the realpath
    /// check works on Windows at all.  Junctions (`mklink /J`) need no
    /// privilege, unlike symlinks.
    #[cfg(windows)]
    #[test]
    fn interpose_junction_is_classified_by_its_resolved_target_on_windows() {
        fn mklink_junction(link: &Path, target: &Path) -> bool {
            use ah_process_output::ReliableOutput;
            std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .reliable_output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let secret_dir = tmp.path().join("secret");
        std::fs::create_dir_all(&secret_dir).unwrap();
        std::fs::write(secret_dir.join("key.txt"), b"secret").unwrap();
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("README.md"), b"readme").unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let junc_bl = outside.join("to-secret");
        let junc_ws = outside.join("to-work");
        assert!(
            mklink_junction(&junc_bl, &secret_dir) && mklink_junction(&junc_ws, &work),
            "could not create a directory junction with `mklink /J`"
        );

        let mut config = crate::FsConfig::default();
        config.interpose.enabled = true;
        config.overlay.path_policy.blacklisted_paths = vec![secret_dir.clone()];
        config.overlay.path_policy.workspace_roots = vec![work.clone()];
        let fs = FsCore::new(config).unwrap();

        assert_eq!(
            fs.classify_path(BranchId::DEFAULT, &junc_bl.join("key.txt")),
            PathCategory::Blacklisted,
            "a junction from outside into a blacklisted directory must classify by its target"
        );
        assert_eq!(
            fs.classify_path(BranchId::DEFAULT, &junc_ws.join("README.md")),
            PathCategory::Workspace,
            "a junction from outside into the workspace must route through the overlay"
        );
        // Non-vacuity: an ordinary outside path is untouched.
        std::fs::write(outside.join("plain.txt"), b"x").unwrap();
        assert_eq!(
            fs.classify_path(BranchId::DEFAULT, &outside.join("plain.txt")),
            PathCategory::ReadOnlyPassthrough,
        );
    }

    fn rw_create() -> crate::OpenOptions {
        crate::OpenOptions {
            read: true,
            write: true,
            create: true,
            truncate: true,
            append: false,
            share: vec![crate::ShareMode::Read, crate::ShareMode::Write],
            stream: None,
        }
    }

    fn default_stream_content_id(fs: &FsCore, pid: &PID, path: &Path) -> ContentId {
        let nscope = fs.branch_for_process(pid);
        let (node_id, _) = fs.resolve_path(pid, path).expect("resolve path");
        let nodes = fs.nodes.lock().unwrap();
        match &nodes.get(nscope, &node_id).expect("node exists").kind {
            NodeKind::File { streams } => streams.get("").expect("stream exists").content_id,
            _ => panic!("expected file node"),
        }
    }

    /// Verifies capacity-mode BumpAllocator backstores honor the test-suite
    /// backing directory override instead of leaking sparse files into the
    /// process-global temp directory.
    #[test]
    fn create_backstore_bump_allocator_uses_configured_backing_dir() {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let backing_dir = temp_dir.path().join("agentharborfs-bump-backstores");
        let _guard = EnvVarGuard::set(ENV_BUMP_BACKING_DIR, &backing_dir);

        let mut fs = create_test_fs();
        fs.create_backstore_bump_allocator(4096, 4096)
            .expect("create bump allocator backstore");

        let crate::config::BackstoreMode::BumpAllocator { device_path, .. } = &fs.config.backstore
        else {
            panic!("expected BumpAllocator backstore");
        };
        assert!(
            device_path.starts_with(&backing_dir),
            "backing file should be created under {} but was {}",
            backing_dir.display(),
            device_path.display()
        );
        assert!(device_path.exists(), "backing file should exist");
    }

    /// Verifies the explicit-directory BumpAllocator API used by FSKit xattr
    /// handling does not fall back to the extension process temp directory.
    #[test]
    fn create_backstore_bump_allocator_in_dir_uses_explicit_backing_dir() {
        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let backing_dir = temp_dir.path().join("explicit-agentharborfs-bump-backstores");

        let mut fs = create_test_fs();
        fs.create_backstore_bump_allocator_in_dir(4096, 4096, &backing_dir)
            .expect("create bump allocator backstore in explicit directory");

        let crate::config::BackstoreMode::BumpAllocator { device_path, .. } = &fs.config.backstore
        else {
            panic!("expected BumpAllocator backstore");
        };
        assert!(
            device_path.starts_with(&backing_dir),
            "explicit backing file should be created under {} but was {}",
            backing_dir.display(),
            device_path.display()
        );
        assert!(device_path.exists(), "backing file should exist");
    }

    /// Tests stat returns correct attributes for regular files.
    #[test]
    fn test_stat_regular_file() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a file using the correct API
        let handle = fs
            .create(&pid, "/test.txt".as_ref(), &rw_create())
            .expect("Failed to create file");

        let content = b"Hello, World!";
        fs.write(&pid, handle, 0, content).expect("Failed to write content");
        fs.close(&pid, handle).expect("Failed to close handle");

        // Test stat using getattr
        let stat_data = fs.getattr(&pid, "/test.txt".as_ref()).expect("getattr should succeed");

        assert_eq!(stat_data.len, content.len() as u64);
        assert_eq!(stat_data.mode() & 0o777, 0o644);
        assert_eq!(stat_data.uid, 1000);
        assert_eq!(stat_data.gid, 1000);
    }

    /// Tests stat returns correct attributes for directories.
    #[test]
    fn test_stat_directory() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Test stat on root directory
        let stat_data = fs.getattr(&pid, "/".as_ref()).expect("getattr should succeed");

        assert_eq!(stat_data.mode() & platform::S_IFMT, platform::S_IFDIR);
        // Root directory uses default security policy (uid=0, gid=0)
        assert_eq!(stat_data.uid, 0);
        assert_eq!(stat_data.gid, 0);
    }

    /// Verifies symlink node creation succeeds.
    #[test]
    fn test_lstat_symlink() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a directory first
        fs.mkdir(&pid, "/dir".as_ref(), 0o755).expect("Failed to create directory");

        // Create a symlink using the internal API
        let target = "/target".to_string();
        let node_id = fs.create_symlink_node(BranchId::DEFAULT, target, LinkKind::Symlink).unwrap();

        // For now, just test that we can create a symlink node
        // (The path-based symlink creation might need more work)
        assert!(node_id.0 > 0);
    }

    /// Tests set_mode changes file permissions correctly.
    #[test]
    fn test_chmod() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a file
        let handle = fs
            .create(&pid, "/test.txt".as_ref(), &rw_create())
            .expect("Failed to create file");
        fs.close(&pid, handle).expect("Failed to close handle");

        // Change permissions using set_mode
        fs.set_mode(&pid, "/test.txt".as_ref(), 0o755).expect("set_mode should succeed");

        // Verify permissions changed
        let stat_data = fs.getattr(&pid, "/test.txt".as_ref()).expect("getattr should succeed");
        assert_eq!(stat_data.mode() & 0o777, 0o755);
    }

    /// Tests chmod preserves requested directory search bits exactly.
    #[test]
    fn test_chmod_directory_can_remove_search_permissions() {
        let fs = create_test_fs_with_security(crate::config::SecurityPolicy {
            enforce_posix_permissions: true,
            root_bypass_permissions: false,
            ..Default::default()
        });
        let root = fs.register_process(3000, 3000, 0, 0);

        fs.mkdir(&root, "/dir".as_ref(), 0o755).expect("mkdir dir");
        fs.set_mode(&root, "/dir".as_ref(), 0o644).expect("chmod dir");

        let stat_data = fs.getattr(&root, "/dir".as_ref()).expect("getattr dir");
        assert_eq!(stat_data.mode() & 0o777, 0o644);
    }

    /// Tests set_owner changes uid/gid correctly.
    #[test]
    fn test_chown() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a file
        let handle = fs
            .create(&pid, "/test.txt".as_ref(), &rw_create())
            .expect("Failed to create file");
        fs.close(&pid, handle).expect("Failed to close handle");

        // Change ownership
        fs.set_owner(&pid, "/test.txt".as_ref(), 2000, 2000)
            .expect("set_owner should succeed");

        // Verify ownership changed
        let stat_data = fs.getattr(&pid, "/test.txt".as_ref()).expect("getattr should succeed");
        assert_eq!(stat_data.uid, 2000);
        assert_eq!(stat_data.gid, 2000);
    }

    /// Tests ftruncate reduces file size and content correctly.
    #[test]
    fn test_truncate() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a file with content
        let handle = fs
            .create(&pid, "/test.txt".as_ref(), &rw_create())
            .expect("Failed to create file");

        let content = b"Hello, World! This is a longer test.";
        fs.write(&pid, handle, 0, content).expect("Failed to write content");

        // Verify initial size
        let stat_data = fs.getattr(&pid, "/test.txt".as_ref()).expect("getattr should succeed");
        assert_eq!(stat_data.len, content.len() as u64);

        // Truncate to smaller size using ftruncate
        fs.ftruncate(&pid, handle, 13).expect("ftruncate should succeed");

        // Verify size changed
        let stat_data = fs.getattr(&pid, "/test.txt".as_ref()).expect("getattr should succeed");
        assert_eq!(stat_data.len, 13);

        // Verify content was truncated by reading it back
        let mut buffer = vec![0u8; 13];
        let bytes_read = fs.read(&pid, handle, 0, &mut buffer).expect("Failed to read content");
        assert_eq!(bytes_read, 13);
        assert_eq!(&buffer[..], &content[..13]);

        fs.close(&pid, handle).expect("Failed to close handle");
    }

    /// Verifies CoW clones stream once on first write after snapshot.
    #[test]
    fn test_snapshot_write_only_clones_once_per_stream() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        let handle = fs.create(&pid, "/cow.txt".as_ref(), &rw_create()).expect("create cow file");
        fs.write(&pid, handle, 0, b"seed").expect("seed write");

        let before_snapshot = default_stream_content_id(&fs, &pid, "/cow.txt".as_ref());
        fs.snapshot_create_for_pid(&pid, Some("snap")).expect("snapshot");
        let after_snapshot = default_stream_content_id(&fs, &pid, "/cow.txt".as_ref());
        assert_eq!(
            before_snapshot, after_snapshot,
            "snapshot should not eagerly clone stream content"
        );

        fs.write(&pid, handle, 0, b"alpha").expect("first write");
        let after_first_write = default_stream_content_id(&fs, &pid, "/cow.txt".as_ref());
        assert_ne!(
            after_snapshot, after_first_write,
            "first write after snapshot must clone stream"
        );

        fs.write(&pid, handle, 5, b"beta").expect("second write");
        let after_second_write = default_stream_content_id(&fs, &pid, "/cow.txt".as_ref());
        assert_eq!(
            after_first_write, after_second_write,
            "subsequent writes should stay on the cloned stream"
        );

        fs.close(&pid, handle).expect("close cow handle");
    }

    /// Tests statfs returns valid filesystem statistics.
    #[test]
    fn test_statfs() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Test statfs - this should work with the new implementation
        let statfs_data = fs.statfs(&pid, "/".as_ref()).expect("statfs should succeed");

        // Verify basic filesystem stats (these will be dummy values for now)
        assert!(statfs_data.f_bsize > 0);
        assert!(statfs_data.f_blocks > 0);
    }

    /// Verifies mkfifo creates FIFO special file with correct mode.
    #[test]
    fn test_mkfifo_sets_fifo_type() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        fs.mkfifo(&pid, "/pipe".as_ref(), 0o640).expect("mkfifo should succeed");

        let attrs = fs.getattr(&pid, "/pipe".as_ref()).expect("getattr should succeed");
        assert_eq!(attrs.mode() & platform::S_IFMT, platform::S_IFIFO);
        assert_eq!(attrs.mode() & 0o777, 0o640);
    }

    /// Tests mknod creates character device with correct rdev.
    #[test]
    fn test_mknod_char_device_records_rdev() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        let dev: u64 = 0x1234;
        fs.mknod(&pid, "/ttyX".as_ref(), platform::S_IFCHR | 0o660, dev)
            .expect("mknod should succeed");

        let attrs = fs.getattr(&pid, "/ttyX".as_ref()).expect("getattr should succeed");
        assert_eq!(attrs.mode() & platform::S_IFMT, platform::S_IFCHR);
        assert_eq!(attrs.mode() & 0o777, 0o660);
        assert_eq!(attrs.rdev(), dev);
    }

    /// Tests mknod creates Unix socket special file.
    #[test]
    fn test_mknod_socket_creates_special_file() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        fs.mknod(&pid, "/sock".as_ref(), platform::S_IFSOCK | 0o644, 0)
            .expect("mknod should support sockets");

        let attrs = fs.getattr(&pid, "/sock".as_ref()).expect("getattr should succeed");
        assert_eq!(attrs.mode() & platform::S_IFMT, platform::S_IFSOCK);
        assert_eq!(attrs.mode() & 0o777, 0o644);
        assert_eq!(attrs.special_kind, Some(SpecialNodeKind::Socket));
    }

    /// Verifies unlinked names can be reused for different file types.
    #[test]
    fn test_unlink_allows_recreate_same_name() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create then unlink a regular file
        let handle = fs.create(&pid, "/foo".as_ref(), &rw_create()).expect("create foo");
        fs.close(&pid, handle).expect("close foo");
        fs.unlink(&pid, "/foo".as_ref()).expect("unlink foo");

        // Recreate as fifo should succeed
        fs.mkfifo(&pid, "/foo".as_ref(), 0o600).expect("mkfifo after unlink");

        fs.unlink(&pid, "/foo".as_ref()).expect("unlink fifo");

        // Create as socket
        fs.mknod(&pid, "/foo".as_ref(), platform::S_IFSOCK | 0o600, 0)
            .expect("mknod socket after unlink");
    }

    /// Tests unlink updates ctime on remaining hard links.
    #[test]
    fn test_unlink_updates_ctime_for_remaining_links() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        fs.create(&pid, "/file".as_ref(), &rw_create()).expect("create file");
        fs.link(&pid, "/file".as_ref(), "/file_link".as_ref()).expect("link file");

        // Force a predictable baseline for ctime.
        let (node_id, _) = fs.resolve_path(&pid, "/file".as_ref()).expect("resolve file");
        let baseline = FileTimes {
            atime: 1,
            atime_nsec: 0,
            mtime: 1,
            mtime_nsec: 0,
            ctime: 5,
            ctime_nsec: 0,
            birthtime: 1,
            birthtime_nsec: 0,
        };
        fs.set_node_times(fs.branch_for_process(&pid), node_id, baseline)
            .expect("set custom times");

        let before = fs.getattr(&pid, "/file".as_ref()).expect("stat before");
        fs.unlink(&pid, "/file_link".as_ref()).expect("unlink link");
        let after = fs.getattr(&pid, "/file".as_ref()).expect("stat after");

        assert!(after.times.ctime > before.times.ctime);
    }

    /// Verifies fstat shows nlink=0 after unlink with open handle.
    #[test]
    fn test_unlink_sets_nlink_zero_for_open_handle() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        let handle = fs.create(&pid, "/ghost".as_ref(), &rw_create()).expect("create ghost");
        fs.unlink(&pid, "/ghost".as_ref()).expect("unlink ghost");

        let stat = fs.fstat(&pid, handle).expect("fstat handle");
        assert_eq!(stat.st_nlink, 0);

        fs.close(&pid, handle).expect("close ghost");
    }

    /// Tests fstatfs returns valid filesystem stats for file handle.
    #[test]
    fn test_fstatfs() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a file and get handle
        let handle = fs
            .create(&pid, "/test.txt".as_ref(), &rw_create())
            .expect("Failed to create file");

        // Test fstatfs
        let statfs_data = fs.fstatfs(&pid, handle).expect("fstatfs should succeed");

        // Verify basic filesystem stats
        assert!(statfs_data.f_bsize > 0);
        assert!(statfs_data.f_blocks > 0);

        fs.close(&pid, handle).expect("Failed to close handle");
    }

    /// Verifies metadata operations update ctime appropriately.
    #[test]
    fn test_metadata_operations_update_timestamps() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a file
        let handle = fs
            .create(&pid, "/test.txt".as_ref(), &rw_create())
            .expect("Failed to create file");
        fs.close(&pid, handle).expect("Failed to close handle");

        // Get initial timestamps
        let before = fs.getattr(&pid, "/test.txt".as_ref()).expect("getattr should succeed");

        // Change permissions (should update ctime)
        std::thread::sleep(std::time::Duration::from_millis(10)); // Ensure time difference
        fs.set_mode(&pid, "/test.txt".as_ref(), 0o755).expect("set_mode should succeed");

        // Verify ctime was updated
        let after = fs.getattr(&pid, "/test.txt".as_ref()).expect("getattr should succeed");
        assert!(after.times.ctime >= before.times.ctime);
    }

    /// Tests set_owner fails without parent directory search permission.
    #[test]
    fn test_set_owner_requires_parent_search_permission() {
        let fs = create_test_fs_with_security(crate::config::SecurityPolicy {
            enforce_posix_permissions: true,
            root_bypass_permissions: false,
            ..Default::default()
        });
        let root = fs.register_process(2000, 2000, 0, 0);
        let unpriv = fs.register_process(4242, 4242, 65534, 65534);

        fs.mkdir(&root, "/dir".as_ref(), 0o755).expect("mkdir dir");
        let handle = fs.create(&root, "/dir/file".as_ref(), &rw_create()).expect("create file");
        fs.close(&root, handle).expect("close file");
        fs.set_owner(&root, "/dir".as_ref(), 65534, 65534).expect("chown dir");
        fs.set_owner(&root, "/dir/file".as_ref(), 65534, 65534).expect("chown file");
        fs.set_mode(&root, "/dir".as_ref(), 0o644).expect("chmod dir");

        let err = fs
            .set_owner(&unpriv, "/dir/file".as_ref(), u32::MAX, 65534)
            .expect_err("non root chown should fail when search denied");
        assert!(matches!(err, FsError::AccessDenied));
    }

    // M24.g - Extended attributes, ACLs, and flags unit tests

    /// Tests xattr set, get, list, remove operations.
    #[test]
    fn test_xattr_operations() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a test file
        let handle = fs
            .create(&pid, "/test_xattr.txt".as_ref(), &rw_create())
            .expect("Failed to create file");
        fs.close(&pid, handle).expect("Failed to close handle");

        // Test setting xattr
        let name = "user.test_attr";
        let value = b"test_value";
        fs.xattr_set(&pid, "/test_xattr.txt".as_ref(), name, value)
            .expect("xattr_set should succeed");

        // Test getting xattr
        let retrieved = fs
            .xattr_get(&pid, "/test_xattr.txt".as_ref(), name)
            .expect("xattr_get should succeed");
        assert_eq!(retrieved, value);

        // Test listing xattrs
        let attrs = fs
            .xattr_list(&pid, "/test_xattr.txt".as_ref())
            .expect("xattr_list should succeed");
        assert!(attrs.contains(&name.to_string()));

        // Test removing xattr
        fs.xattr_remove(&pid, "/test_xattr.txt".as_ref(), name)
            .expect("xattr_remove should succeed");

        // Verify it's gone
        assert!(fs.xattr_get(&pid, "/test_xattr.txt".as_ref(), name).is_err());
    }

    /// Tests file-descriptor based xattr operations.
    #[test]
    fn test_xattr_fd_operations() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a test file and keep handle open
        let handle = fs
            .create(&pid, "/test_xattr_fd.txt".as_ref(), &rw_create())
            .expect("Failed to create file");

        let name = "user.test_fd_attr";
        let value = b"fd_test_value";

        // Test fd-based operations
        fs.fsetxattr(&pid, handle, name, value).expect("fsetxattr should succeed");

        let retrieved = fs.fgetxattr(&pid, handle, name).expect("fgetxattr should succeed");
        assert_eq!(retrieved, value);

        let attrs = fs.flistxattr(&pid, handle).expect("flistxattr should succeed");
        assert!(attrs.contains(&name.to_string()));

        fs.fremovexattr(&pid, handle, name).expect("fremovexattr should succeed");

        fs.close(&pid, handle).expect("Failed to close handle");
    }

    /// Tests ACL set, get, delete operations on files.
    #[test]
    fn test_acl_operations() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a test file
        let handle = fs
            .create(&pid, "/test_acl.txt".as_ref(), &rw_create())
            .expect("Failed to create file");
        fs.close(&pid, handle).expect("Failed to close handle");

        // Test setting ACL
        let acl_type = 0x00000004; // ACL_TYPE_EXTENDED
        let acl_data = vec![1, 2, 3, 4]; // Dummy ACL data
        fs.acl_set_file(&pid, "/test_acl.txt".as_ref(), acl_type, &acl_data)
            .expect("acl_set_file should succeed");

        // Test getting ACL
        let retrieved = fs
            .acl_get_file(&pid, "/test_acl.txt".as_ref(), acl_type)
            .expect("acl_get_file should succeed");
        assert_eq!(retrieved, acl_data);

        // Test deleting default ACL
        fs.acl_delete_def_file(&pid, "/test_acl.txt".as_ref())
            .expect("acl_delete_def_file should succeed");
    }

    /// Tests file-descriptor based ACL operations.
    #[test]
    fn test_acl_fd_operations() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a test file and keep handle open
        let handle = fs
            .create(&pid, "/test_acl_fd.txt".as_ref(), &rw_create())
            .expect("Failed to create file");

        let acl_type = 0x00000004; // ACL_TYPE_EXTENDED
        let acl_data = vec![5, 6, 7, 8]; // Dummy ACL data

        // Test fd-based ACL operations
        fs.acl_set_fd(&pid, handle, acl_type, &acl_data)
            .expect("acl_set_fd should succeed");

        let retrieved = fs.acl_get_fd(&pid, handle, acl_type).expect("acl_get_fd should succeed");
        assert_eq!(retrieved, acl_data);

        fs.close(&pid, handle).expect("Failed to close handle");
    }

    /// Tests chflags and lchflags set file flags correctly.
    #[test]
    fn test_file_flags_operations() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a test file
        let handle = fs
            .create(&pid, "/test_flags.txt".as_ref(), &rw_create())
            .expect("Failed to create file");
        fs.close(&pid, handle).expect("Failed to close handle");

        // Test setting flags
        let test_flags = 0x00000001; // UF_NODUMP
        fs.chflags(&pid, "/test_flags.txt".as_ref(), test_flags)
            .expect("chflags should succeed");

        // Test lchflags (should work the same for regular files)
        fs.lchflags(&pid, "/test_flags.txt".as_ref(), test_flags | 0x00000002)
            .expect("lchflags should succeed");
    }

    /// Tests fchflags sets file flags via file descriptor.
    #[test]
    fn test_file_flags_fd_operations() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a test file and keep handle open
        let handle = fs
            .create(&pid, "/test_flags_fd.txt".as_ref(), &rw_create())
            .expect("Failed to create file");

        let test_flags = 0x00000004; // UF_IMMUTABLE

        // Test fd-based flags operation
        fs.fchflags(&pid, handle, test_flags).expect("fchflags should succeed");

        fs.close(&pid, handle).expect("Failed to close handle");
    }

    /// Tests getattrlist and setattrlist macOS attribute operations.
    #[test]
    fn test_getattrlist_operations() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a test file
        let file_handle = fs
            .create(&pid, "/test_attrlist.txt".as_ref(), &rw_create())
            .expect("Failed to create file");
        fs.close(&pid, file_handle).expect("Failed to close file handle");

        // Test getattrlist (returns basic file attributes)
        let result = fs.getattrlist(&pid, "/test_attrlist.txt".as_ref(), &[], 0);
        assert!(result.is_ok()); // Should return success with attribute data
        let attrs = result.unwrap();
        assert!(!attrs.is_empty()); // Should contain some attribute data

        // Test setattrlist (sets file attributes)
        let result = fs.setattrlist(&pid, "/test_attrlist.txt".as_ref(), &[], &[], 0);
        assert!(result.is_ok()); // Should return success

        // Create a test directory for getattrlistbulk
        fs.mkdir(&pid, "/test_dir".as_ref(), 0o755).expect("Failed to create directory");
        let dir_handle = fs.opendir(&pid, "/test_dir".as_ref()).expect("Failed to open directory");

        // Test getattrlistbulk (returns attributes for directory entries)
        let result = fs.getattrlistbulk(&pid, dir_handle, &[], 0);
        assert!(result.is_ok()); // Should return success with empty list (no entries)
        assert_eq!(result.unwrap(), Vec::<Vec<u8>>::new());

        fs.close(&pid, dir_handle).expect("Failed to close directory handle");
    }

    /// Tests copyfile and clonefile create file copies.
    #[test]
    fn test_copyfile_clonefile_operations() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create a source file
        let src_handle = fs
            .create(&pid, "/source.txt".as_ref(), &rw_create())
            .expect("Failed to create source file");

        let content = b"Test content for copy/clone operations";
        fs.write(&pid, src_handle, 0, content).expect("Failed to write content");
        fs.close(&pid, src_handle).expect("Failed to close source handle");

        // Test copyfile (should work now that it's implemented)
        let result = fs.copyfile(
            &pid,
            "/source.txt".as_ref(),
            "/dest_copy.txt".as_ref(),
            &[],
            0,
        );
        assert!(result.is_ok()); // Should succeed

        // Test clonefile (should work now that it's implemented)
        let result = fs.clonefile(&pid, "/source.txt".as_ref(), "/dest_clone.txt".as_ref(), 0);
        assert!(result.is_ok()); // Should succeed
    }

    /// Tests fcopyfile copies content between file descriptors.
    #[test]
    fn test_copyfile_fd_operations() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Create source and destination files
        let src_handle = fs
            .create(&pid, "/source_fd.txt".as_ref(), &rw_create())
            .expect("Failed to create source file");

        let dst_handle = fs
            .create(&pid, "/dest_fd.txt".as_ref(), &rw_create())
            .expect("Failed to create dest file");

        // Test fcopyfile (should work now that it's implemented)
        let result = fs.fcopyfile(&pid, src_handle, dst_handle, &[], 0);
        assert!(result.is_ok()); // Should succeed

        // Test fclonefileat (placeholder implementation - should fail for now)
        let result = fs.fclonefileat(
            &pid,
            src_handle,
            "/source_fd.txt".as_ref(),
            dst_handle,
            "/dest_clone_fd.txt".as_ref(),
            0,
        );
        assert!(result.is_err()); // Placeholder implementation doesn't handle directory-relative paths properly

        fs.close(&pid, src_handle).expect("Failed to close source handle");
        fs.close(&pid, dst_handle).expect("Failed to close dest handle");
    }

    /// Tests xattr error handling for non-existent files and attributes.
    #[test]
    fn test_xattr_error_handling() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Test operations on non-existent file
        assert!(fs.xattr_get(&pid, "/nonexistent.txt".as_ref(), "user.test").is_err());
        assert!(fs.xattr_set(&pid, "/nonexistent.txt".as_ref(), "user.test", b"value").is_err());
        assert!(fs.xattr_list(&pid, "/nonexistent.txt".as_ref()).is_err());
        assert!(fs.xattr_remove(&pid, "/nonexistent.txt".as_ref(), "user.test").is_err());

        // Create a file and test non-existent xattr
        let handle = fs
            .create(&pid, "/test_errors.txt".as_ref(), &rw_create())
            .expect("Failed to create file");
        fs.close(&pid, handle).expect("Failed to close handle");

        // Test getting non-existent xattr
        assert!(fs.xattr_get(&pid, "/test_errors.txt".as_ref(), "user.nonexistent").is_err());

        // Test removing non-existent xattr
        assert!(fs.xattr_remove(&pid, "/test_errors.txt".as_ref(), "user.nonexistent").is_err());
    }

    /// Tests ACL error handling for non-existent files.
    #[test]
    fn test_acl_error_handling() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Test operations on non-existent file
        assert!(fs.acl_get_file(&pid, "/nonexistent.txt".as_ref(), 0x00000004).is_err());
        assert!(
            fs.acl_set_file(&pid, "/nonexistent.txt".as_ref(), 0x00000004, &[1, 2, 3])
                .is_err()
        );
        assert!(fs.acl_delete_def_file(&pid, "/nonexistent.txt".as_ref()).is_err());

        // Create a file and test operations
        let handle = fs
            .create(&pid, "/test_acl_errors.txt".as_ref(), &rw_create())
            .expect("Failed to create file");
        fs.close(&pid, handle).expect("Failed to close handle");

        // Test getting non-existent ACL type
        let result = fs.acl_get_file(&pid, "/test_acl_errors.txt".as_ref(), 0x00000010); // Invalid ACL type
        // This might succeed or fail depending on implementation - just ensure it doesn't panic
        let _ = result;
    }

    /// Tests flags error handling for non-existent files.
    #[test]
    fn test_flags_error_handling() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Test operations on non-existent file
        assert!(fs.chflags(&pid, "/nonexistent.txt".as_ref(), 0x00000001).is_err());
        assert!(fs.lchflags(&pid, "/nonexistent.txt".as_ref(), 0x00000001).is_err());
    }

    /// Tests error handling for invalid file handles.
    #[test]
    fn test_fd_error_handling() {
        let fs = create_test_fs();
        let pid = create_test_pid(&fs);

        // Test operations with invalid handle
        let invalid_handle = HandleId(99999);
        assert!(fs.fgetxattr(&pid, invalid_handle, "user.test").is_err());
        assert!(fs.fsetxattr(&pid, invalid_handle, "user.test", b"value").is_err());
        assert!(fs.flistxattr(&pid, invalid_handle).is_err());
        assert!(fs.fremovexattr(&pid, invalid_handle, "user.test").is_err());

        assert!(fs.acl_get_fd(&pid, invalid_handle, 0x00000004).is_err());
        assert!(fs.acl_set_fd(&pid, invalid_handle, 0x00000004, &[1, 2, 3]).is_err());

        assert!(fs.fchflags(&pid, invalid_handle, 0x00000001).is_err());
    }

    // --- Per-process handle reaping -----------------------------------------

    /// `create_test_fs` with a caller-chosen handle cap.
    fn create_test_fs_with_handle_cap(max_open_handles: u32) -> FsCore {
        let config = crate::FsConfig {
            case_sensitivity: crate::CaseSensitivity::Sensitive,
            memory: crate::MemoryPolicy {
                max_bytes_in_memory: Some(1024 * 1024),
                spill_directory: None,
            },
            limits: crate::FsLimits {
                max_open_handles,
                max_branches: 100,
                max_snapshots: 1000,
            },
            cache: crate::CachePolicy {
                attr_ttl_ms: 1000,
                entry_ttl_ms: 1000,
                negative_ttl_ms: 1000,
                enable_readdir_plus: true,
                auto_cache: true,
                writeback_cache: false,
                direct_io: false,
                enable_passthrough: true,
            },
            enable_xattrs: true,
            enable_ads: false,
            track_events: true,
            security: crate::config::SecurityPolicy::default(),
            backstore: crate::config::BackstoreMode::InMemory,
            overlay: crate::config::OverlayConfig::default(),
            interpose: crate::config::InterposeConfig::default(),
        };
        FsCore::new(config).unwrap()
    }

    fn reap_rw_create_opts() -> OpenOptions {
        OpenOptions {
            read: true,
            write: true,
            create: true,
            truncate: false,
            append: false,
            share: vec![ShareMode::Read, ShareMode::Write],
            stream: None,
        }
    }

    fn reap_read_opts() -> OpenOptions {
        OpenOptions {
            read: true,
            write: false,
            create: false,
            truncate: false,
            append: false,
            share: vec![ShareMode::Read, ShareMode::Write],
            stream: None,
        }
    }

    /// Handles held by a process that goes away must be released, so the table
    /// returns to its baseline instead of growing once per process lifetime.
    ///
    /// This is the invariant whose absence produced the `bench-nim` failure.
    /// A sandboxed process that exits while holding handles never sends a
    /// `close`: on Windows the kernel reaps its HANDLEs directly and the
    /// interpose shim's `NtClose` hook never runs, and on any platform a killed
    /// process cannot clean up after itself. `koch boot` spawns thousands of
    /// short-lived gcc/cc1/as/ld processes, so the table climbed to
    /// `FsLimits::max_open_handles` (10000) partway through the matrix and
    /// every later `opendir` returned `TooManyOpenFiles` - surfacing to the
    /// user as `unable to open object pack directory: .git/objects/pack: Too
    /// many open files`.
    ///
    /// Deliberately asserts the count returns to *baseline* rather than merely
    /// "stops growing": a reaper that released only some of a process's
    /// handles would still leak without bound, just more slowly.
    #[test]
    fn handles_of_a_departed_process_are_released() {
        let fs = create_test_fs();
        let doomed = fs.register_process(4242, 1, 1000, 1000);
        let survivor = fs.register_process(4243, 1, 1000, 1000);

        let h = fs
            .create(&doomed, Path::new("/doomed.txt"), &reap_rw_create_opts())
            .expect("seed doomed file");
        fs.close(&doomed, h).expect("close seed handle");
        let h = fs
            .create(
                &survivor,
                Path::new("/survivor.txt"),
                &reap_rw_create_opts(),
            )
            .expect("seed survivor file");
        fs.close(&survivor, h).expect("close seed handle");

        let baseline = fs.open_handle_count();

        // The survivor holds one handle for the whole test.
        let keep = fs
            .open(&survivor, Path::new("/survivor.txt"), &reap_read_opts())
            .expect("survivor open");

        // The doomed process opens a batch and then "exits" without closing.
        const LEAKED: usize = 64;
        for i in 0..LEAKED {
            fs.open(&doomed, Path::new("/doomed.txt"), &reap_read_opts())
                .unwrap_or_else(|e| panic!("doomed open #{i} failed: {e:?}"));
        }

        assert_eq!(
            fs.open_handle_count(),
            baseline + 1 + LEAKED,
            "expected the survivor's handle plus {LEAKED} leaked handles on top \
             of the baseline"
        );

        // The client's connection goes away: everything it held is released.
        let released = fs.close_handles_for_pid(&doomed);
        assert_eq!(
            released, LEAKED,
            "close_handles_for_pid must release exactly the departed process's \
             handles"
        );
        assert_eq!(
            fs.open_handle_count(),
            baseline + 1,
            "the handle table must return to baseline (plus the survivor's own \
             still-open handle) after the departed process is reaped.  If it \
             does not, every process that exits while holding handles leaks \
             them for the daemon's lifetime and the table eventually hits \
             max_open_handles, after which every open fails with \
             TooManyOpenFiles."
        );

        // The survivor's handle must be untouched - reaping is per process.
        fs.close(&survivor, keep)
            .expect("the survivor's handle must survive another process being reaped");
        assert_eq!(fs.open_handle_count(), baseline);
    }

    /// The cap is reachable, and reaping makes room again.
    ///
    /// Pins the actual failure mode end to end: fill the table to
    /// `max_open_handles` from one process, confirm the next open fails with
    /// `TooManyOpenFiles` (the error git rendered as "Too many open files"),
    /// then reap that process and confirm opens succeed again.
    #[test]
    fn reaping_a_departed_process_clears_a_full_handle_table() {
        // Small cap keeps the test fast; the mechanism does not depend on the
        // magnitude.
        const CAP: usize = 16;
        let fs = create_test_fs_with_handle_cap(CAP as u32);
        let hog = fs.register_process(5150, 1, 1000, 1000);

        let h = fs.create(&hog, Path::new("/hog.txt"), &reap_rw_create_opts()).expect("seed");
        fs.close(&hog, h).expect("close seed handle");

        let mut opened = 0usize;
        while fs.open(&hog, Path::new("/hog.txt"), &reap_read_opts()).is_ok() {
            opened += 1;
            assert!(opened <= CAP, "opened more handles than the cap allows");
        }
        assert_eq!(
            fs.open_handle_count(),
            CAP,
            "the table should be exactly full once opens start failing"
        );
        assert!(
            matches!(
                fs.open(&hog, Path::new("/hog.txt"), &reap_read_opts()),
                Err(FsError::TooManyOpenFiles)
            ),
            "a full table must report TooManyOpenFiles - this is the error that \
             reached git as \"unable to open object pack directory: \
             .git/objects/pack: Too many open files\""
        );

        // The process goes away; the table must become usable again.
        assert_eq!(fs.close_handles_for_pid(&hog), CAP);
        assert_eq!(fs.open_handle_count(), 0);
        fs.open(&hog, Path::new("/hog.txt"), &reap_read_opts())
            .expect("after reaping the departed process, opens must work again");
    }
}
