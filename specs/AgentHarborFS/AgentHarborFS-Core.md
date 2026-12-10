## AgentHarborFS Core — Rust API Specification

### Purpose and Scope

- Provide a cross‑platform, in‑process filesystem core implementing snapshots, writable branches, and branch-as-directory isolation (AgentHarborFS) for macOS, Windows, and Linux. See [Branch-Directory-Architecture.md](Branch-Directory-Architecture.md) for the branch directory model.
- Expose a clean Rust API to embed in glue layers (FUSE/libfuse on Linux, WinFsp on Windows, FSKit on macOS) and a C ABI for Swift/C++ integrations.
- Ensure POSIX/NT semantics (configurable case sensitivity, xattrs/ADS, locking, share modes) with high concurrency and memory‑efficient CoW.

## Backstore Manager

The core exposes a `Backstore` abstraction with implementations:
`InMemoryUpper`, `HostFsUpper{root: Path}` (mostly platform-agnostic logic, but reliant on platform-specific setup), `RamdiskUpper{mount: Path, fs: FsKind, supports_native_snapshots: bool}` (platform-specific).
**Platform-specific RamDisk implementations:**

- **Linux**: Uses tmpfs (temporary filesystem backed by RAM) mounted with `mount -t tmpfs`
- **macOS**: Uses APFS volumes created on RAM disks via `hdiutil` and `diskutil` commands
- **Windows**: Uses RAM disks with NTFS filesystem (implementation TBD)

Responsibilities:

1. **Provisioning**: `create_ramdisk(cfg)`, `attach_hostfs(root)`, `fallback_inmem()`.
2. **Handles**: open RO **lower** and RW **upper** host handles used by adapters.
3. **Metadata seeding**: `seed_metadata_from_lower(lower_meta) -> UpperMetaInit`.
4. **Snapshot/export**: `snapshot_native(label)` if supported; else `snapshot_copy(active_set)`.

### Lower (read-through) path

`vfs.lookup(path)` returns a **lower view** unless an upper entry exists. `read(path, off, len)`:

1. If `upper.exists`: read via upper handle.
2. Else: read via **lower handle** (no upper materialization).

### Copy-up & metadata initialization

On first mutation (`create`, `write`, `setattr`, etc.), core:

1. Creates an upper node and copies data lazily/greedily per file policy.
2. Initializes mode/uid/gid/acl/xattrs from lower via `Backstore.seed_metadata_from_lower`.
3. Records whiteouts for deletes.

### Interpose / FD forwarding control-plane

> **Scope of this whole section.** Everything below describes the internals of
> the **interpose filesystem transport** (`--fs-snapshots agentharborfs-interpose`).
> None of it ranks that transport against the mounted-adapter (KBP) transport —
> on Windows the mounted WinFsp transport is the one that ships to end users,
> and interpose is a measurement instrument and parity vehicle. In particular
> interpose never uses a mounted volume, not even for one file: a declined
> forward fails closed (T8). See
> [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md)
> § 1.1.

**Full-filesystem overlay requirement:** When interpose mode is used, the AgentHarborFS core **must be instantiated with the overlay root at the filesystem root** (`/` on Unix, or encompassing all relevant drive letters on Windows). This ensures every filesystem operation is mediated by AgentHarborFS with no paths escaping policy enforcement. This matches the semantics of the chroot-based FSKit implementation. See [AgentHarborFS.md: Interpose Mode Critical Requirements](AgentHarborFS.md#interpose-mode-critical-requirements).

Core provides `fd_open(req)` which **always materializes an upper entry** for interposed processes:

- On first interposed open of a path—even if O_RDONLY—AgentHarborFS creates an upper entry via:
  - **reflink/clone** (O(metadata) cost) when supported by the backstore filesystem
  - **bounded copy** (up to `interpose-max-copy-bytes`) when reflink unavailable but file size ≤ threshold
  - **decline forwarding** with `FORWARDING_UNAVAILABLE` when size exceeds threshold and no reflink available
- Returns a **transferable upper handle** descriptor:
  - Unix: sent via `SCM_RIGHTS` to shim.
  - Windows: duplicated via `DuplicateHandle` to shim process.
- **A declined forward fails closed (never real syscalls)**: When forwarding is declined for **one particular file** — the bounded case above, and the only case — the open fails closed with `FORWARDING_UNAVAILABLE` surfaced as `EFBIG`/`ERROR_NOT_SUPPORTED`; interpose mounts no volume (see [AgentHarborFS-Core-Testing.md](AgentHarborFS-Core-Testing.md) T8). On Windows the mounted (WinFsp) transport is a separate transport, the one intended for end users — see [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 1.1. **Critical:** The shim must **never** fall back to real (unhooked) syscalls, as this would break sandbox isolation. If the AgentHarborFS server is unreachable, the shim must fail the operation with an error (e.g., `EIO`), not bypass to the real filesystem. See [AgentHarborFS.md: Interpose Mode Critical Requirements](AgentHarborFS.md#interpose-mode-critical-requirements) for the full invariants.
  Core maintains path ↔ handle bookkeeping for snapshots/branch isolation and validates path ops (`rename/unlink/chmod/...`) via control messages.
- **Windows file attributes live on the upper entry (2026-10-06).** On Windows the upper entry an interposed open materializes is a host file in the session backstore, and the branch keeps the object's `FILE_ATTRIBUTE_*` bits (read-only, hidden, system, archive, temporary, not-content-indexed, …) on it, as it keeps the object's data and times: the transferable handle is on that file, so the program reads and sets them there and the backstore's file system enforces them (a read-only entry refuses a data-write open). The copy-up gives the entry the lower object's attributes — clone and bounded copy alike, and a parent directory materialized on the way (`FsCore::copy_lower_attributes_to_upper`) — and an entry an open creates gets the ones the open names (`FsCore::fd_open_windows_resolve_target_with_attributes`; a read-only file's once its creating open has it, `WindowsOpenTarget::created`). Path queries and listings report the entry's, or the lower object's while nothing has copied it up (`FsCore::interposed_file_attributes`, `FsCore::listing_file_attributes`). There is no second record of them in the node, which would have to be kept in step with every change made through the handle. [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 5.8 "File attributes".

> **Implementation status (2026-09-17): the Windows ladder is implemented.**
> `FsCore::fd_open_windows_resolve` (`crates/agentharborfs-core/src/vfs.rs`)
> now runs the full ladder via `FsCore::fd_open_copy_up`: clone first and
> **size-independently** (its cost is O(metadata), so `interpose-max-copy-bytes`
> — a budget on copied _bytes_ — must not gate it), then bounded copy, then
> decline. The decline is `FsError::ForwardingUnavailable`, distinct from
> `FsError::Unsupported`, and travels on its own wire errno
> (`agentharborfs_proto::FORWARDING_UNAVAILABLE_ERRNO`), so the shim reports
> the decline as such: the open fails, naming the limit, and nothing is read
> from the host ([AgentHarborFS-Core-Testing.md](AgentHarborFS-Core-Testing.md)
> T8).
>
> Implementation status: until [WA3d](../../milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org), the Windows interpose launcher
> still mounts a WinFsp volume as the
> [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md)
> § 5.8 device-map target and the T8 fallback: the shim lets the _original_
> path through to the unhooked API, gated on an in-child `QueryDosDeviceW`
> check that the redirect is live (`windows::kbp_fallback`, pinned by
> `e2e_windows_sandbox_interpose_t8_declined_forwarding_falls_back_to_the_mount`).
> WA3d removes the fallback, and with it the decline on Windows: a read-only
> open of a lower-only file is forwarded a read-only handle to the lower file,
> and an open that may write is copied up in the daemon (block clone, or a
> streamed copy) with no size limit.
>
> The reflink rung was also unreachable on Windows for an independent reason
> that is now fixed: the backstore root was always placed on the user-profile
> volume while Windows block cloning is intra-volume, so any workspace on
> another volume could never clone regardless of filesystem support.
> `agentharborfs_core::config::backstore_placement_for_workspace` now prefers
> the **workspace's own volume** when that volume supports block cloning
> (ReFS, including a Windows 11 Dev Drive) and reports which it chose, so a
> fallback to a non-cloning volume is observable rather than silent. A third,
> subtler defect was found while proving the clone: `try_reflink_windows`
> reported success while consuming a full copy's worth of allocation, because
> on ReFS `SetEndOfFile` physically allocates the pre-sized destination and the
> FSCTL never returns it. The destination is now marked sparse before sizing.
> See `docs/AgentHarborFS-Overhead-Research-Log.md` (2026-09-17 entry).

**Why reads also require upperization in interpose mode**:

When FD forwarding is enabled, even read-only opens must receive an upper-layer handle rather than a lower-layer handle. Consider this scenario:

1. Sandbox process A opens file X for reading (gets a handle)
2. Sandbox process B opens file X for writing (triggers copy-up, creates upper entry)
3. Process B writes to file X

If process A received a lower-layer FD, it would never see process B's writes—the two processes would be reading/writing different files. By always materializing an upper entry on first interposed open (including reads), all subsequent opens within the same branch share the same upper file, preserving intra-branch coherence.

This is why `OverlayConfig.materialization` mode is less relevant for interpose workflows: FD forwarding inherently requires eager upperization to maintain correct semantics. The materialization mode primarily affects KBP (Kernel-Backstore Proxy) workflows where the FUSE/FSKit adapter can intercept each read/write individually.

### Path Categories and Access Policies

AgentHarborFS handles paths differently based on their location relative to the configured workspace. Paths are classified into four categories:

| Category                  | Description                                               | Read Access     | Write Access               | Upperization                  |
| ------------------------- | --------------------------------------------------------- | --------------- | -------------------------- | ----------------------------- |
| **Workspace**             | Paths inside the configured workspace root                | Full overlay    | Full overlay (upper layer) | Yes (eager in interpose mode) |
| **Writable Carve-out**    | Paths in configured carve-out list (e.g., package caches) | Direct host FS  | Direct host FS             | No                            |
| **Read-only Passthrough** | All other paths outside workspace                         | Direct host FS  | Denied (EROFS)             | No                            |
| **Blacklisted**           | Paths in configured blacklist (e.g., `~/.ssh`)            | Denied (EACCES) | Denied (EACCES)            | N/A                           |

**Path classification algorithm** (in order of priority):

1. Check if path matches any **blacklisted** pattern → deny all access
2. Check if path is inside **workspace** root → apply full overlay semantics
3. Check if path matches any **writable carve-out** pattern → direct passthrough with write
4. Default to **read-only passthrough** → direct passthrough, deny writes

#### FD Forwarding and Path Categories

When FD forwarding (interpose mode) is enabled:

- **Workspace paths**: Eager upperization on first open (even for reads) to maintain intra-branch coherence. Returns upper-layer FD via SCM_RIGHTS.

- **Writable carve-out paths**: Open the host file directly and return the host FD. No upperization needed since these paths are intentionally writable and changes persist to the real filesystem. Use case: package manager caches (`~/.cargo/registry`, `~/.cache/pip`, `~/.npm/_cacache`, etc.).

- **Read-only passthrough paths**: Open the host file directly (read-only) and return the host FD. No upperization needed since files cannot be modified. Writes are rejected with `EROFS`. These are typically system binaries, libraries, and other read-only content.

- **Blacklisted paths**: Return `EACCES`. No FD is returned.

**Host opens use the caller's identity (Linux):** the descriptor goes to the interposed process, so the kernel must check the caller's rights, not the daemon's. `fd_open` therefore makes its host opens outside the workspace (read-only passthrough, writable carve-outs including the existence check, and the host reads behind overlay-backed cache paths) with the identity registered for the calling process (`register_process`). When the daemon has root's rights and the caller is not root, the daemon thread's filesystem uid, filesystem gid and supplementary groups switch to the caller's around the open (per thread), and a switch that cannot be made refuses the open with `EACCES`. This is defence in depth: a root snapshots daemon already starts the daemon as the session user ([Privileged-Daemon.md § AgentHarborFS mount operations](../Sandboxing/Privileged-Daemon.md#agentharborfs-mount-operations)). macOS has no such switch; there the daemon's own identity is the control.

#### Configuration

Path policies are configured via `PathPolicyConfig`:

```rust
pub struct PathPolicyConfig {
    /// Directories that get full overlay semantics (workspace directories).
    /// Paths inside these directories are overlaid with upper layer for writes.
    /// In interpose mode with FD forwarding, eager upperization is performed.
    /// Multiple workspace roots can be specified to support multi-project scenarios.
    pub workspace_roots: Vec<PathBuf>,

    /// Paths that can be written to outside the workspace (package caches, etc.)
    /// Writes go directly to host filesystem, no overlay.
    pub writable_carveouts: Vec<PathBuf>,

    /// Paths that are completely blocked (sensitive directories like ~/.ssh, ~/.gnupg)
    pub blacklisted_paths: Vec<PathBuf>,

    /// Default policy for paths outside workspace: ReadOnly or Deny
    pub default_outside_policy: OutsideWorkspacePolicy,
}

pub enum OutsideWorkspacePolicy {
    /// Read-only passthrough to host filesystem (default)
    ReadOnly,
    /// Deny all access (strict sandbox)
    Deny,
}
```

**Multiple workspace roots**: The `workspace_roots` field accepts multiple directories, all of which receive full overlay semantics. This is useful for:

- Multi-project development where multiple repositories need to be writable
- Monorepo setups with separate workspace directories
- Projects with external dependencies that need to be modified during development

For backward compatibility, if `workspace_roots` is empty, `OverlayConfig.lower_root` is used as the single workspace root.

These policies are configured at session/branch creation time and apply to all subsequent operations within that branch.

#### Incremental Upperization

The daemon cannot upperize the entire filesystem at startup—this would be impractical. Instead, upperization happens incrementally:

1. Files are upperized on first access (open) in interpose mode
2. Only **workspace paths** require upperization; other categories use direct host FD
3. **Optimization**: For files opened read-only where the sandbox cannot modify them (e.g., files outside workspace, or files the process lacks write permission to), upperization can be skipped even within the workspace, since no coherence issue can arise if the file cannot be written

This incremental approach ensures fast sandbox startup while maintaining correctness.

### Snapshot semantics with backstore

If `supports_native_snapshots==true`, `snapshot_native(label)` maps branch roots to native snapshot IDs and records cross-mapping. Otherwise core computes the **active set** (upper objects/metadata) and materializes a copy in a snapshot store (efficient for typical small active sets).

#### Clonefile-based snapshot materialization

For interpose mode on filesystems supporting native block cloning (APFS `clonefile`, ReFS block cloning), snapshots can be **materialized on disk** using filesystem-native copy-on-write operations:

- **macOS APFS**: When `snapshot_create()` is called in interpose mode on APFS-backed storage, the core iterates through all upper layer files and calls `clonefile()` to create persistent clones in a snapshot directory. This leverages APFS's block-level copy-on-write: unmodified blocks are shared between the original and cloned files, while writes to either file allocate new blocks only for modified regions.

- **Windows ReFS**: Similar approach using `FSCTL_DUPLICATE_EXTENTS_TO_FILE` to create block-level clones. Constraints include same-volume requirements, cluster alignment, and ≤4GB per clone operation, but automatic block cloning is supported in copy operations as of Windows 11 24H2.

**Benefits:**

- **Persistence**: When backed by a directory (not a RamDisk), cloned files remain accessible even if AgentHarborFS process terminates.
- **Memory efficiency**: Large files don't consume RAM for snapshots.
- **Performance**: Filesystem handles CoW natively through the fast paths in the kernel.

**Implementation**: Snapshot directories contain `clonefile`/`block-clone` copies of upper layer files. Branch creation from such snapshots uses these cloned files as the baseline, with further modifications creating additional clones as needed.

### High‑Level Architecture

- Core modules (Rust crates/modules):
  - core: `FsCore`, primary entrypoint; orchestrates namespace, VFS, storage, locking, snapshots, events.
  - namespace: branch and snapshot management (`BranchId`, `SnapshotId`, `BranchManager`, branch directory routing).
  - vfs: virtual filesystem tree (directories, files, symlinks), filehandles, path resolution, metadata.
  - storage: content store with CoW, in‑memory primary storage plus disk spillover; pluggable `StorageBackend`.
  - metadata: attributes, times, permissions, optional ACL model.
  - streams: extended attributes and alternate data streams (ADS).
  - locking: byte‑range locks, Windows share modes, open handle tables.
  - snapshots: immutable tree roots with reference counting; writable clones as branches.
  - config: case sensitivity, limits, memory policy, feature flags.
  - events: change notifications and lifecycle hooks.
  - ffi: C ABI surface for glue layers.

### Core Types and IDs

- `SnapshotId`: opaque, stable identifier (ULID‑like) for read‑only points.
- `BranchId`: opaque identifier for writable branches (derived from a snapshot or current state).
- `HandleId`: opaque identifier for open file descriptors.
- `NodeId`: internal inode identifier (not exposed across ABI boundaries).

### Configuration

```rust
pub enum CaseSensitivity { Sensitive, InsensitivePreserving }

pub struct MemoryPolicy {
    pub max_bytes_in_memory: Option<u64>,
    pub spill_directory: Option<std::path::PathBuf>,
}

pub struct FsLimits {
    pub max_open_handles: u32,
    pub max_branches: u32,
    pub max_snapshots: u32,
}

pub struct CachePolicy {
    // Mirrors libfuse defaults and winfsp config patterns
    pub attr_ttl_ms: u32,          // attributes cache TTL
    pub entry_ttl_ms: u32,         // dentry cache TTL
    pub negative_ttl_ms: u32,      // negative dentry TTL
    pub enable_readdir_plus: bool, // return attrs alongside dir entries where supported
    pub auto_cache: bool,          // lower FS changes reflected immediately (passthrough patterns)
    pub writeback_cache: bool,     // allow kernel to buffer writes (requires robust fsync)
}

pub struct FsConfig {
    pub case_sensitivity: CaseSensitivity,
    pub memory: MemoryPolicy,
    pub limits: FsLimits,
    pub cache: CachePolicy,
    pub enable_xattrs: bool,
    pub enable_ads: bool,          // Windows
    pub track_events: bool,
    /// Overlay lower layer (optional)
    pub lower: Option<LowerConfig>,
    /// Backing store mode for upper data
    pub backstore: BackstoreConfig,
    /// Overlay materialization policy (controls snapshot isolation strength)
    pub overlay: OverlayConfig,
    /// Interpose/FD-forwarding configuration
    pub interpose: InterposeConfig,
}

pub struct InterposeConfig {
    /// Whether FD-forwarding is enabled
    pub forwarding: ForwardingMode,
    /// Maximum bytes to copy when creating upper entries for FD-forwarding
    pub max_copy_bytes: u64,
    /// Whether to require reflink/clone support for forwarding (fail if unavailable)
    pub require_reflink: bool,
}

pub enum ForwardingMode {
    /// FD-forwarding disabled
    Disabled,
    /// Eager upperization for all interposed opens
    EagerUpperize,
}

/// Controls when files from the lower layer are materialized into the upper layer.
/// This directly impacts snapshot isolation guarantees and memory/storage usage.
pub struct OverlayConfig {
    /// Materialization mode for upper layer entries
    pub materialization: MaterializationMode,
    /// Require filesystem reflink support for `Eager` mode: when true,
    /// branch creation fails with an actionable error if the backstore
    /// filesystem doesn't support reflink/clonefile/block-clone.
    /// Default: false (silently degrade to byte-copy).
    pub require_reflink: bool,
}

/// Determines how and when files are copied from the lower layer to the upper layer.
///
/// Two modes only.  An earlier draft of this spec had a third variant
/// `CloneEager` for "reflink-based eager"; it was folded into `Eager`
/// because the reflink-or-fallback-to-copy behavior is the natural
/// implementation of `Eager` and there is no useful semantic
/// distinction between them.  `Eager` now uses reflink/clonefile/
/// block-clone when the backstore filesystem supports it and falls
/// back to byte-copy otherwise; `require_reflink` lets callers force
/// a hard failure instead of the silent fallback.
///
/// The choice of mode affects both performance and isolation:
/// - **Isolation**: `Eager` provides ZFS-like snapshot semantics where
///   the sandbox sees a frozen view of the filesystem at branch-creation
///   time, immune to concurrent changes in the base layer.
/// - **Performance**: `Lazy` avoids upfront copying costs but may expose
///   sandbox processes to base-layer changes that occur after branch
///   creation.
pub enum MaterializationMode {
    /// **Lazy (Copy-on-Write)**: Files remain in the lower layer until
    /// first write; reads pass through to the lower layer.  Concurrent
    /// modifications to the base layer after branch creation MAY be
    /// visible to sandbox processes that haven't yet read the affected
    /// files.  This matches classic OverlayFS behavior.
    ///
    /// **Best for**: Controlled environments (CI runners, containers,
    /// dedicated build machines) where the base layer is stable and not
    /// subject to concurrent modifications.  This is the right default
    /// for CI admins.
    ///
    /// **Trade-offs**: Minimal memory/storage overhead, instant branch
    /// creation; requires a stable base layer for deterministic results.
    Lazy,

    /// **Eager (Snapshot at branch creation, reflink-accelerated)**:
    /// At branch/snapshot creation time, every file in the lower layer
    /// is materialized into the upper layer.  This provides ZFS-like
    /// snapshot semantics: the sandbox sees a frozen view that is
    /// completely independent of subsequent base-layer changes.
    ///
    /// **Uses reflink/clonefile/block-clone when the backstore
    /// filesystem supports it** (APFS `clonefile`, Btrfs/XFS reflink,
    /// ReFS `FSCTL_DUPLICATE_EXTENTS_TO_FILE`), so per-file
    /// materialization is metadata-only — branch creation is
    /// O(file-count) syscalls, not O(bytes).  On a non-reflink
    /// filesystem the per-file path falls back to byte-copy, which
    /// makes branch creation O(bytes); set `require_reflink=true` to
    /// fail loudly instead of degrading silently.
    ///
    /// **Best for**: End-user workstations where background activity
    /// (file sync, IDE indexing, package managers) may modify the base
    /// layer during sandbox execution.  When the backstore lives on a
    /// reflink-capable filesystem this is both fast and strongly
    /// isolating; this is the user-facing default selected by
    /// `FsConfig::for_workspace`.
    ///
    /// **Trade-offs**: Strong isolation with minimal storage overhead
    /// on reflink-capable filesystems; degrades to full byte-copy
    /// elsewhere.
    Eager,
}

pub struct LowerConfig {
    /// Absolute host path used as the lower root (read-only view)
    pub root: std::path::PathBuf,
}

pub enum BackstoreMode {
    InMemory,
    HostFs,
    RamDisk { size_mb: u32 }
}

pub struct BackstoreConfig {
    pub mode: BackstoreMode,
    /// Host path for upper files when `HostFs` (e.g., a RAM disk mount)
    pub root: Option<std::path::PathBuf>,
    /// Try to use native snapshots when supported by the host filesystem
    pub prefer_native_snapshots: bool,
}
```

### Error Model

```rust
#[derive(thiserror::Error, Debug)]
pub enum FsError {
    #[error("not found")] NotFound,
    #[error("already exists")] AlreadyExists,
    #[error("access denied")] AccessDenied,
    #[error("invalid argument")] InvalidArgument,
    #[error("name not allowed")] InvalidName,
    #[error("not a directory")] NotADirectory,
    #[error("is a directory")] IsADirectory,
    #[error("busy")] Busy,
    #[error("too many open files")] TooManyOpenFiles,
    #[error("no space left")] NoSpace,
    #[error("io error: {0}")] Io(std::io::Error),
    #[error("unsupported")] Unsupported,
}

pub type FsResult<T> = Result<T, FsError>;
```

### Storage Backend (Copy‑on‑Write)

```rust
pub trait StorageBackend: Send + Sync {
    fn read(&self, id: ContentId, offset: u64, buf: &mut [u8]) -> FsResult<usize>;
    fn write(&self, id: ContentId, offset: u64, data: &[u8]) -> FsResult<usize>;
    fn truncate(&self, id: ContentId, new_len: u64) -> FsResult<()>;
    fn allocate(&self, initial: &[u8]) -> FsResult<ContentId>;
    fn clone_cow(&self, base: ContentId) -> FsResult<ContentId>;
    fn seal(&self, id: ContentId) -> FsResult<()>; // for snapshot immutability
}

pub struct InMemoryBackend { /* ... */ }
pub struct TempFileBackend { /* ... */ }
```

### Metadata, Streams, and Xattrs

```rust
#[derive(Clone, Copy)]
pub struct FileTimes { pub atime: i64, pub mtime: i64, pub ctime: i64, pub birthtime: i64 }

#[derive(Clone)]
pub struct FileMode { pub read: bool, pub write: bool, pub exec: bool }

#[derive(Clone)]
pub struct Attributes {
    pub len: u64,
    pub times: FileTimes,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub mode_user: FileMode,
    pub mode_group: FileMode,
    pub mode_other: FileMode,
}

pub struct XattrEntry { pub name: String, pub value: Vec<u8> }
pub struct StreamSpec { pub name: String }
```

### Locking and Share Modes

```rust
#[derive(Clone, Copy)]
pub enum ShareMode { Read, Write, Delete }

#[derive(Clone, Copy)]
pub enum LockKind { Shared, Exclusive }

pub struct LockRange { pub offset: u64, pub len: u64, pub kind: LockKind }
```

### Branching and Branch Directory Model

```rust
pub struct BranchInfo { pub id: BranchId, pub parent: Option<SnapshotId>, pub parent_branch: Option<BranchId>, pub name: Option<String> }

pub trait BranchManager: Send + Sync {
    fn create_branch(&self, from: impl Into<SnapshotRef>, name: Option<&str>) -> FsResult<BranchId>;
    fn list_branches(&self) -> Vec<BranchInfo>;
    fn delete_branch(&self, id: BranchId) -> FsResult<()>;
    fn branch_exists(&self, id: BranchId) -> bool;
}

/// Process identity registration for permission checks.
/// Note: Branch resolution uses path prefixes (see Branch-Directory-Architecture.md),
/// not PID-based lookup. This trait only handles permission identity (uid/gid/groups).
pub trait ProcessIdentity: Send + Sync {
    /// Register a process's identity for permission checks
    fn register_process(&self, pid: u32, user: User) -> FsResult<()>;
    /// Look up the User identity for a process (used for POSIX permission checks)
    fn user_for_process(&self, pid: u32) -> Option<User>;
    /// Unregister a process when it exits
    fn unregister_process(&self, pid: u32);
}
```

### Core VFS API (Path‑based façade)

```rust
pub struct OpenOptions {
    pub read: bool,
    pub write: bool,
    pub create: bool,
    pub truncate: bool,
    pub append: bool,
    pub share: Vec<ShareMode>,
    pub stream: Option<String>, // Windows ADS; None = unnamed data
}

pub struct DirEntry { pub name: String, pub is_dir: bool, pub is_symlink: bool, pub len: u64 }

pub struct FsCore { /* fields hidden */ }

impl FsCore {
    pub fn new(cfg: FsConfig) -> FsResult<Self>;

    // Snapshots & branches
    pub fn snapshot_create(&self, name: Option<&str>) -> FsResult<SnapshotId>;
    pub fn branch_create_from_snapshot(&self, snap: SnapshotId, name: Option<&str>) -> FsResult<BranchId>;
    pub fn branch_create_from_current(&self, name: Option<&str>) -> FsResult<BranchId>;
    pub fn branch_list(&self) -> Vec<BranchInfo>;
    pub fn snapshot_list(&self) -> Vec<(SnapshotId, Option<String>)>;
    pub fn snapshot_delete(&self, snap: SnapshotId) -> FsResult<()>;

    // Branch directory model: operations take explicit branch parameter
    // See Branch-Directory-Architecture.md for the path-prefix based model

    // Branch-explicit operations for FUSE/FSKit/WinFsp adapters
    // These are called after parsing `/branches/<branch-id>/...` path prefixes
    pub fn open_in_branch(&self, branch: BranchId, path: &std::path::Path, opts: &OpenOptions) -> FsResult<HandleId>;
    pub fn create_in_branch(&self, branch: BranchId, path: &std::path::Path, opts: &OpenOptions) -> FsResult<HandleId>;
    pub fn getattr_in_branch(&self, branch: BranchId, path: &std::path::Path) -> FsResult<Attributes>;
    pub fn mkdir_in_branch(&self, branch: BranchId, path: &std::path::Path, mode: u32) -> FsResult<()>;
    pub fn readdir_in_branch(&self, branch: BranchId, path: &std::path::Path) -> FsResult<Vec<DirEntry>>;
    // ... (all path-based operations have _in_branch variants)

    // Process identity for permission checks (PID→User mapping)
    pub fn register_process(&self, pid: u32, user: User) -> FsResult<()>;
    pub fn user_for_process(&self, pid: u32) -> Option<User>;
    pub fn unregister_process(&self, pid: u32);

    // Legacy PID-based branch binding (interpose mode only)
    // In FUSE/FSKit/WinFsp modes, branch is determined by path prefix, not PID
    pub fn bind_process_to_branch_for_interpose(&self, pid: u32, branch: BranchId) -> FsResult<()>;
    pub fn branch_for_process(&self, pid: u32) -> Option<BranchId>;

    // Files & directories (path‑based façade expected by glue layers)
    pub fn mkdir(&self, path: &std::path::Path, mode: u32) -> FsResult<()>;
    pub fn rmdir(&self, path: &std::path::Path) -> FsResult<()>;
    pub fn create(&self, path: &std::path::Path, opts: &OpenOptions) -> FsResult<HandleId>;
    pub fn open(&self, path: &std::path::Path, opts: &OpenOptions) -> FsResult<HandleId>;
    pub fn getattr(&self, path: &std::path::Path) -> FsResult<Attributes>;
    pub fn set_times(&self, path: &std::path::Path, times: FileTimes) -> FsResult<()>;
    pub fn symlink(&self, target: &std::path::Path, link_path: &std::path::Path) -> FsResult<()>;
    pub fn readlink(&self, link_path: &std::path::Path) -> FsResult<std::path::PathBuf>;
    pub fn link(&self, existing: &std::path::Path, new_link: &std::path::Path) -> FsResult<()>;
    pub fn rename(&self, from: &std::path::Path, to: &std::path::Path, replace: bool) -> FsResult<()>;
    pub fn unlink(&self, path: &std::path::Path) -> FsResult<()>;
    pub fn readdir(&self, path: &std::path::Path) -> FsResult<Vec<DirEntry>>;
    // Optional readdir+ that includes attributes without extra getattr calls (libfuse pattern)
    pub fn readdir_plus(&self, path: &std::path::Path) -> FsResult<Vec<(DirEntry, Attributes)>>;

    // File handle I/O
    pub fn read(&self, h: HandleId, offset: u64, buf: &mut [u8]) -> FsResult<usize>;
    pub fn write(&self, h: HandleId, offset: u64, data: &[u8]) -> FsResult<usize>;
    pub fn truncate(&self, h: HandleId, new_len: u64) -> FsResult<()>;
    pub fn flush(&self, h: HandleId) -> FsResult<()>;
    pub fn fsync(&self, h: HandleId, data_only: bool) -> FsResult<()>;
    pub fn close(&self, h: HandleId) -> FsResult<()>;

    // Locks & share modes
    pub fn lock(&self, h: HandleId, range: LockRange) -> FsResult<()>;
    pub fn unlock(&self, h: HandleId, range: LockRange) -> FsResult<()>;

    // Advanced I/O helpers (optional)
    pub fn copy_file_range(&self, src: HandleId, src_off: u64, dst: HandleId, dst_off: u64, len: u64) -> FsResult<u64>;
    pub fn fallocate(&self, h: HandleId, mode: FallocateMode, offset: u64, len: u64) -> FsResult<()>;

    // Extended attributes & streams
    pub fn xattr_get(&self, path: &std::path::Path, name: &str) -> FsResult<Vec<u8>>;
    pub fn xattr_set(&self, path: &std::path::Path, name: &str, value: &[u8]) -> FsResult<()>;
    pub fn xattr_list(&self, path: &std::path::Path) -> FsResult<Vec<String>>;

    pub fn streams_list(&self, path: &std::path::Path) -> FsResult<Vec<StreamSpec>>;

    // Events and stats
    pub fn subscribe_events(&self, cb: Arc<dyn EventSink>) -> FsResult<SubscriptionId>;
    pub fn unsubscribe_events(&self, sub: SubscriptionId) -> FsResult<()>;
    pub fn stats(&self) -> FsStats;
}
```

### Events API

```rust
pub enum EventKind {
    Created { path: String },
    Removed { path: String },
    Modified { path: String },
    Renamed { from: String, to: String },
    BranchCreated { id: BranchId, name: Option<String> },
    SnapshotCreated { id: SnapshotId, name: Option<String> },
}

pub trait EventSink: Send + Sync {
    fn on_event(&self, evt: &EventKind);
}

pub struct FsStats {
    pub branches: u32,
    pub snapshots: u32,
    pub open_handles: u32,
    pub bytes_in_memory: u64,
    pub bytes_spilled: u64,
}
```

### Internal Design Notes

- Immutable directory trees (persistent data structures) per snapshot; branches point to a root; updates path‑copy nodes (copy‑on‑write) to preserve sharing.
- File content stored as chunks with reference counts; `clone_cow` when a branch first writes.
- Lookup layer implements case sensitivity per config; path normalization rules per platform are applied in glue, core uses UTF‑8 paths.
- Lock manager separates Windows share mode admission (at open) and POSIX record locks (runtime), tracked by `HandleId`.
- Provide optional inode‑oriented low‑level façade to align with libfuse low‑level (future): `InodeId`, `lookup()`, `forget()`, `readdir_ll()` with cookies; keeps core portable while enabling higher performance glue when needed.
- Cache policy mirrors libfuse configuration (`attr_ttl`, `entry_ttl`, `negative_ttl`, `auto_cache`) and WinFsp change notification expectations; readdir+ minimizes getattr round‑trips.
- Delete‑on‑close behavior is modeled: unlink hides entries immediately; actual storage reclamation occurs on last handle close (Windows semantics via share‑modes/deferred delete).

### C ABI (FFI) Surface (subset)

```c
// Error codes map to POSIX errno or NTSTATUS translated to canonical errors.
typedef struct AfFs AfFs;
typedef struct { uint8_t bytes[16]; } AfSnapshotId;
typedef struct { uint8_t bytes[16]; } AfBranchId;
typedef uint64_t AfHandleId;

typedef enum {
  AF_OK = 0,
  AF_ERR_NOT_FOUND = 2,
  AF_ERR_EXISTS = 17,
  AF_ERR_ACCES = 13,
  AF_ERR_NOSPC = 28,
  AF_ERR_INVAL = 22,
  AF_ERR_BUSY = 16,
  AF_ERR_UNSUPPORTED = 95
} AfResult;

// Lifecycle
AfResult af_fs_create(const char *config_json, AfFs **out_fs);
AfResult af_fs_destroy(AfFs *fs);

// Snapshots / branches
AfResult af_snapshot_create(AfFs *fs, const char *name, AfSnapshotId *out_id);
AfResult af_branch_create_from_snapshot(AfFs *fs, AfSnapshotId snap, const char *name, AfBranchId *out_id);
AfResult af_branch_exists(AfFs *fs, AfBranchId branch, bool *out_exists);

// Process identity for permission checks (PID→User, not branch binding)
AfResult af_register_process(AfFs *fs, uint32_t pid, uint32_t uid, uint32_t gid);

// Interpose mode only: PID-based branch binding (not used by FUSE/FSKit/WinFsp)
AfResult af_bind_process_to_branch_for_interpose(AfFs *fs, uint32_t pid, AfBranchId branch);

// File ops (UTF‑8 paths)
AfResult af_mkdir(AfFs *fs, const char *path, unsigned mode);
AfResult af_open(AfFs *fs, const char *path, const char *options_json, AfHandleId *out_h);
AfResult af_read(AfFs *fs, AfHandleId h, uint64_t off, void *buf, uint32_t len, uint32_t *out_read);
AfResult af_write(AfFs *fs, AfHandleId h, uint64_t off, const void *buf, uint32_t len, uint32_t *out_written);
AfResult af_close(AfFs *fs, AfHandleId h);
```

Notes:

- JSON for configuration/options keeps ABI surface small and forwards‑compatible (glue can parse/validate).
- Glue layers translate platform specifics (e.g., security descriptors, Finder resource forks) to core concepts.

### Usage Sketch (Rust)

```rust
let core = FsCore::new(FsConfig {
    case_sensitivity: CaseSensitivity::InsensitivePreserving,
    memory: MemoryPolicy { max_bytes_in_memory: Some(512<<20), spill_directory: Some("/tmp/agentharborfs".into()) },
    limits: FsLimits { max_open_handles: 65536, max_branches: 256, max_snapshots: 4096 },
    cache: CachePolicy { attr_ttl_ms: 0, entry_ttl_ms: 0, negative_ttl_ms: 0, enable_readdir_plus: true, auto_cache: true, writeback_cache: true },
    enable_xattrs: true,
    enable_ads: true,
    track_events: true,
})?;

let snap = core.snapshot_create(Some("clean"))?;
let b1 = core.branch_create_from_snapshot(snap, Some("task‑123"))?;

// Branch directory model: branch is specified explicitly via path prefix or parameter
// The FUSE adapter parses /branches/<branch-id>/... and calls _in_branch variants
// Agent processes are sandboxed with /mount/branches/<branch-id>/ as root

// Direct _in_branch API usage (used by adapters after parsing path prefix):
core.mkdir_in_branch(b1, "/project".as_ref(), 0o755)?;
let h = core.create_in_branch(b1, "/project/README.md".as_ref(), &OpenOptions{ read:true, write:true, create:true, truncate:true, append:false, share:vec![], stream:None })?;
core.write(h, 0, b"Hello AgentHarborFS")?;
core.close(h)?;
```

### Invariants and Guarantees

- Snapshot immutability: once created, a snapshot’s tree and file contents are never modified.
- Branch isolation: changes in one branch are not visible in any other branch unless explicitly copied.
- Handle stability: a `HandleId` references a node version within the branch context that opened it; switching process bindings does not retarget existing handles.
- Crash safety: operations are linearizable at API boundaries. With a persistent store, a restart after any termination reopens the state of the last committed transaction, with every snapshot and branch it contains ([AgentHarborFS-Persistence.md](AgentHarborFS-Persistence.md)); a scratch core starts empty.

### Extensibility Hooks

- Storage plug‑ins implementing `StorageBackend` (e.g., memory‑only, temp‑file, chunked dedupe).
- Event sinks for glue to forward change notifications to platform facilities (WinFsp change notify, FSKit events, inotify bridges).
- Optional policy module for egress/egress‑free sandboxes (outside core filesystem semantics).

### Design Influences from Reference Projects

- WinFsp: API shape separates admission (share modes) from runtime I/O; explicit delete‑on‑close; change notifications bridged via event sinks; FSCTL‑style control channel is mirrored by our event/FFI control functions.
- libfuse: cache knobs (`attr_timeout`, `entry_timeout`, `negative_timeout`), readdir+ optimization, direct I/O vs writeback cache; our cache policy maps cleanly to these.
- sandboxfs: path mapping and reconfiguration patterns inform our process/branch binding and overlay whiteout handling; concurrent threadpool patterns guide internal locking layout; explicit error model and mapping.
- FSKit: case‑insensitive‑preserving default on macOS; extended attributes are frequently used (quarantine, FinderInfo); our xattr support is first‑class and orthogonal.
