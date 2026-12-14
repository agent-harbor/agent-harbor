<!-- cspell:ignore blockmap sufile -->

# AgentHarborFS — Backing Storage Lifecycle and Resource Pooling

## Purpose

Specify how AgentHarborFS provisions, manages, and recycles backing storage resources across all platforms. This document covers:

- Per-branch backing storage allocation
- Memory-to-disk spillover
- Kernel-assisted I/O integration (FSKit, FUSE, WinFsp)
- Resource pooling for fast branch creation
- Branch data archival and pruning
- Mount lifecycle (who creates the mount, when, and how it is discovered)
- HostFs session backstore lifecycle (when a backstore directory is removed, and how one whose owner died is reclaimed)

## Related Specifications

- [AgentHarborFS-Core.md](AgentHarborFS-Core.md) — Backstore Manager API and overlay model
- [AgentHarborFS-FsKit-Adapter.md](AgentHarborFS-FsKit-Adapter.md) — FSKit adapter operations
- [FsKit-Resource-Management.md](FsKit-Resource-Management.md) — FSKit resource lifecycle, leak prevention/detection, and the reboot-free `fskitd` reset
- [../Task-Resource-Management.md](../Task-Resource-Management.md) — the abstract task/branch resource-lifecycle model
- [AgentHarborFS-Control-Messages.md](AgentHarborFS-Control-Messages.md) — Control plane wire contract
- [FsKit-FUSE-WinFSP-Kernel-Assisted-IO.md](../../docs/research/AgentHarborFS/FsKit-FUSE-WinFSP-Kernel-Assisted-IO.md) — Kernel I/O acceleration research

---

## 1. Per-Branch Backing Storage

### Current State

`BackstoreMode` is a **global per-FsCore** setting. All branches share the same backing store. This must change.

### Target Architecture

Each branch receives its own isolated backing storage resources. This makes cleanup trivial: when a branch is discarded or merged, its associated resources (RAM disk, sparse file) are simply deleted or returned to the pool.

### Configuration Model

Per-branch backing storage is governed by the following settings, which can be specified at branch creation time and may have system-wide defaults:

| Setting               | Scope      | Description                                                                                                                 |
| --------------------- | ---------- | --------------------------------------------------------------------------------------------------------------------------- |
| `memory_budget_bytes` | per-branch | Maximum memory for in-memory upper layer before spilling to disk. When set to 0, writes go directly to disk-backed storage. |
| `kernel_assisted_io`  | per-branch | Whether to use kernel-assisted I/O (FSKit `blockmapFile`, FUSE `bmap`/passthrough, WinFsp handle forwarding).               |
| `sparse_device_size`  | per-branch | Maximum size of the FSKit-specific sparse file-backed block device.                                                         |

### Memory-to-Disk Spillover

When `memory_budget_bytes > 0` and kernel-assisted I/O is enabled:

1. Data is first written to the in-memory upper layer.
2. When the memory budget is exceeded, data spills to the disk-backed block device.
3. The transition is transparent to the branch consumer.

When `memory_budget_bytes == 0`:

- Writes go directly to the disk-backed storage (RAM disk or sparse file-backed block device).

---

## 2. Kernel-Assisted I/O

### FSKit (macOS) — NILFS-Inspired Device Allocator

When kernel-assisted I/O is enabled, AgentHarborFS implements `FSVolumeKernelOffloadedIOOperations` with a **log-structured, append-only device allocator** inspired by [NILFS2](https://docs.kernel.org/filesystems/nilfs2.html). The design is simplified relative to NILFS2 because per-task bump areas are discarded as a whole, eliminating the need for garbage collection.

#### Design Principles (NILFS2 parallels)

| NILFS2 Concept                          | AgentHarborFS Equivalent                                            | Rationale                           |
| --------------------------------------- | ------------------------------------------------------------------- | ----------------------------------- |
| Log-structured segments                 | Per-branch `BumpSegment` on block device                            | Sequential writes, no seeks         |
| Checkpoint = super-root at log position | Checkpoint = `(bump_offset, metadata_snapshot)`                     | Immutable history point             |
| B-tree per inode (logical block → VBN)  | `ExtentMap` per `ContentId` (logical offset → device offset)        | O(log n) read lookups               |
| DAT (Disk Address Translation)          | **Omitted** — no GC means no block relocation                       | Saves one B-tree traversal per read |
| Segment usage file (sufile)             | **Omitted** — bulk discard eliminates per-segment liveness tracking |                                     |
| GC / segment cleaner                    | **Omitted** — per-task areas discarded as a whole                   |                                     |
| Copy-on-write B-tree nodes              | `ContentDescriptor::Cow` (metadata-only, no data copy)              | O(1) snapshot creation              |

**Key advantage over NILFS2**: one fewer indirection per read. NILFS2 does `inode B-tree → VBN → DAT → physical`. AgentHarborFS does `ExtentMap → physical` directly because blocks are never relocated.

#### Architecture: Single Source of Truth in Rust

```
┌─────────────────────────────────────────────────────┐
│  Kernel (XNU)                                       │
│  DMA reads/writes block device at physical offsets  │
└───────────────┬─────────────────────────────────────┘
                │ blockmapFile → packs DeviceExtents
┌───────────────┼─────────────────────────────────────┐
│  Swift (AgentHarborFsVolumeOffloaded)                     │
│  Thin relay: calls Rust FFI, packs into packer      │
│  No extent bookkeeping of its own                   │
└───────────────┼─────────────────────────────────────┘
                │ FFI: af_blockmap_file / af_complete_io
┌───────────────┼─────────────────────────────────────┐
│  Rust VFS + DeviceAllocator                         │
│  • Authoritative extent maps (ContentDescriptor)    │
│  • Per-branch BumpSegments on block device          │
│  • COW chain resolution for reads                   │
│  • O(1) snapshot via segment freeze                 │
└───────────────┼─────────────────────────────────────┘
                │
┌───────────────┼─────────────────────────────────────┐
│  Block Device (sparse file via hdiutil)             │
│  [seg0: branch A frozen][seg1: branch A active]     │
│  [seg2: branch B active][............free........]  │
└─────────────────────────────────────────────────────┘
```

- **Rust VFS** = authoritative owner of all extent maps and metadata.
- **Swift** = thin relay: calls Rust FFI in `blockmapFile`, packs results into `FSExtentPacker`.
- **Block device** = sole data store. The Rust allocator tracks offsets but never touches data bytes — the kernel DMAs data directly.
- **No temp file** — the bump allocator is metadata-only. It advances a write pointer and records extents on the block device. Data is read/written by the kernel via offloaded I/O.

#### Data Structures

##### DeviceExtent — one contiguous region on the block device

```rust
pub struct DeviceExtent {
    pub device_offset: u64,  // Physical byte offset on block device
    pub file_offset: u64,    // Logical byte offset within the file
    pub length: u64,         // Length in bytes (block-aligned)
}
```

Analogous to a NILFS2 "block run" in a B-tree leaf, but storing physical addresses directly (no VBN indirection).

##### ExtentMap — per-file logical-to-physical mapping

```rust
pub struct ExtentMap {
    extents: Vec<DeviceExtent>,  // Sorted by file_offset, non-overlapping
}
```

Analogous to NILFS2's per-inode B-tree. Simplified to a sorted Vec since files typically have few extents. Binary search gives O(log n) lookups; for the common case (single extent for a sequentially written file), this is O(1).

Each write appends a new `DeviceExtent`. No reallocation of previous data — the file becomes logically fragmented but each extent is individually addressable. This matches NILFS2's behavior where each write creates new blocks in the log.

##### ContentDescriptor — COW-aware file content

```rust
pub enum ContentDescriptor {
    /// File owns its extent map exclusively. Writes append directly.
    Owned { extent_map: ExtentMap, logical_size: u64 },

    /// Copy-on-write: reads fall through to base for ranges not overridden.
    /// Created when branching from a snapshot (O(1), no data copy).
    Cow {
        base: ContentId,         // Base content to read from
        overrides: ExtentMap,    // New extents written in this branch
        logical_size: u64,
    },
}
```

NILFS2 parallel: in NILFS2, all files in a checkpoint share the same B-tree structure until modified. The `Cow` variant achieves the same sharing without B-tree node copying.

##### BumpSegment — per-branch write region

```rust
pub struct BumpSegment {
    pub base_offset: u64,    // Start of segment on device
    pub write_cursor: u64,   // Current bump pointer (monotonically advancing)
    pub capacity: u64,       // Segment capacity
    pub owner: BranchId,     // Owning branch
    pub frozen: bool,        // True after snapshot (no more writes)
}
```

NILFS2 parallel: analogous to NILFS2 segments. Unlike NILFS2, segments are never cleaned — they're discarded as a whole when the task/branch is deleted.

##### DeviceAllocator — unified allocator

Manages all segments and content descriptors. Key operations:

- `allocate_extent(branch_id, content_id, file_offset, length)` → advances bump pointer, appends `DeviceExtent`
- `resolve_extents(content_id, file_offset, length)` → walks COW chain, returns device extents
- `clone_cow(base)` → O(1) metadata operation creating a `Cow` descriptor
- `freeze_segment(branch_id)` → marks segment read-only (snapshot)
- `discard_branch_segments(branch_id)` → bulk reclaim (branch delete)

#### Read Path (optimized for current state)

```
resolve_path → ContentId → resolve_extents:
  Owned: binary search extent_map [O(log n), usually O(1)]
  Cow:   check overrides first, fall through to base [O(depth), typically 1 hop]
→ pack DeviceExtents into FSExtentPacker → kernel DMA
```

Performance: 1 HashMap lookup + 1 binary search. No indirection layer (no DAT).

#### Write Path

```
resolve_path → if Clean: clone_cow (O(1), no data copy) → mark Dirty
→ if existing extent covers range: return it (overwrite in place)
→ else: allocate_extent in branch's BumpSegment [O(1) bump]
→ pack DeviceExtent → kernel DMA → completeIO updates size
```

Each write bumps the pointer by exactly the write size (block-aligned). No pre-allocation waste.

#### Snapshot / Branch Lifecycle

1. **Snapshot** = freeze active `BumpSegment` + mark all streams `Clean`. O(1) per-segment, O(n) for stream marking.
2. **Branch from snapshot** = share `ContentId`s via `Cow` descriptors. No data copying.
3. **First write in branch** = create `Cow` override with new extent at the branch's bump pointer.
4. **Branch discard** = `discard_branch_segments` frees all segments owned by the branch.

#### Block Device Sources

- **Tiered storage**: Per-branch, the allocator first writes to a RAM disk (`hdiutil attach -nomount ram://...`). If exhausted, it switches to a sparse file-backed block device.
- **Block device sources**: Each branch gets its own RAM disk and/or sparse file-backed device (`hdiutil attach -imagekey diskimage-class=CRawDiskImage -nomount <sparse-file>`).

### FUSE (Linux)

When kernel-assisted I/O is enabled:

- Uses **FUSE passthrough** (file descriptor forwarding) for the lower-layer read path.
- When `memory_budget_bytes > 0` (RAM disk size specified), the initial set of files created in a branch is placed in a **tmpfs** filesystem. tmpfs is memory-backed and does not require `hdiutil` or block devices.
- Upper-layer files are opened and their FDs registered with the FUSE kernel module for passthrough I/O.

### WinFsp (Windows)

When kernel-assisted I/O is enabled:

- Uses **handle forwarding** through WinFsp's supported mechanisms (lower `HANDLE` kept in per-open `FileContext`, serviced via `ReadFile`/`WriteFile`).
- The `memory_budget_bytes` setting has **no effect** on Windows due to lack of a native tmpfs-equivalent mechanism. (TODO: research whether WinFsp or Windows has an alternative that can achieve equivalent behavior.)
- Writes always go to the host filesystem-backed upper layer.

### When Kernel-Assisted I/O is Disabled

All platforms: AgentHarborFS serves all data from the in-memory FsCore instance. Reads and writes traverse the adapter (FUSE/FSKit/WinFsp user-space path). This is the simplest mode and requires no block devices or RAM disks.

---

## 3. Resource Pooling

### Problem

Creating block device resources is slow:

- `hdiutil attach -nomount ram://...` — RAM disk creation takes measurable time.
- `hdiutil attach -imagekey diskimage-class=CRawDiskImage -nomount <file>` — sparse file attachment takes ~5s.
- FSKit `mount -F` — mount operation has overhead from fskitd extension spawning.

Branch creation must be near-instant for a good user experience.

### Solution: Pre-Provisioned Resource Pool

Maintain a pool of ready-to-use, pre-created resources:

| Resource            | Pool Contents                                                 |
| ------------------- | ------------------------------------------------------------- |
| RAM disks           | Attached but unmounted RAM disk devices (`/dev/diskN`)        |
| Sparse file devices | Sparse files created and attached as block devices            |
| FSKit mounts        | Mounted AgentHarborFS filesystems with empty FsCore instances |

### Pool Configuration

| Setting                   | Default | Description                                                                  |
| ------------------------- | ------- | ---------------------------------------------------------------------------- |
| `pool_size`               | 4       | Target number of ready resources in the pool                                 |
| `pool_populate_on_boot`   | false   | Whether the launchd service populates the pool at system startup             |
| `pool_populate_on_launch` | true    | Whether the `ah` binary / TUI / REST server populates the pool when launched |

### Pool Lifecycle

1. **Population**: When the Agent Harbor TUI, the `ah` REST server, or `ah agent start` launches, it checks the pool size. If below the target, it kicks off an **async background operation** to create additional resources.
2. **Consumption**: When a branch is created, it acquires a ready-to-use resource from the pool. The pool maintainer is **immediately notified** to create a replacement resource, maintaining the target pool size.
3. **Return/Cleanup**: When a branch is discarded (after archival, see section 5), its resources are either:
   - **Reset and returned** to the pool (if the resource type supports cheap reset), or
   - **Destroyed** and a fresh resource is created asynchronously to maintain pool size.
4. **System boot population** (optional): A launchd service can pre-populate the pool at boot time, so resources are available before the first `ah` invocation. This is controlled by the `pool_populate_on_boot` setting.

### Pool Discovery

Resources in the pool are tracked in a well-known location:

- **macOS**: `~/Library/Caches/agent-harbor/resource-pool/`
- **Linux**: `${XDG_RUNTIME_DIR:-/run/user/$UID}/agent-harbor/resource-pool/`

Each pool entry is a metadata file describing the resource (device path, mount point, creation time, state).

---

## 4. Mount Lifecycle

### Who Creates the AgentHarborFS Mount?

The mount is created **lazily, on first use**. This avoids consuming system resources when AgentHarborFS is not actively needed.

### FSKit Mount Lifecycle (macOS)

1. **First workspace request**: When `prepare_writable_workspace` is called and no active FSKit mount exists, AgentHarborFS creates one:
   - Acquires a block device from the resource pool (or creates one if the pool is empty).
   - Runs `mount -F -t AgentHarborFS <device> <mount_point>`.
   - The kernel's `fskitd` spawns the `AgentHarborFSKitExtension` process automatically.
   - The extension process remains alive as long as the mount exists.

2. **Subsequent workspace requests**: Reuse the existing mount. Create new branches via the control plane (xattr RPC: `snapshot.create` + `branch.create`). This is near-instant.

3. **Mount discovery**: The mount point is discovered per platform:
   - **Production**: a unique per-mount tempdir path (never a fixed path), or one derived from the filesystem root being overlaid.
   - **Development/test**: a **unique per-mount path** under `~/.cache/agent-harbor/fskit_mounts/mount-<discriminator>`, allocated fresh by `just create-test-filesystems` so a leaked phantom `livefsd` registration at a prior path can never collide with the new mount (see [FsKit-Resource-Management.md](FsKit-Resource-Management.md) §3.2). The current path is recorded in a **"current mount pointer" file** (`~/.cache/agent-harbor/fskit_mount.current`); tests and tooling resolve the pointer to find the live mount. A stale or missing pointer falls back to the legacy fixed path `~/.cache/agent-harbor/fskit_mount`, so pre-existing consumers keep working.
   - **Environment override**: `AGENTHARBORFS_FSKIT_MOUNT_POINT` env var (takes precedence over the pointer).
   - The pure resolver (`crates/ah-fs-snapshots/src/fskit_mount_paths.rs`, mirrored in `scripts/test-filesystems-config.sh`) implements this allocation + pointer discovery and is unit-tested without a live mount.

4. **Teardown**: The mount is torn down when:
   - The last branch on the mount is cleaned up, or
   - The Agent Harbor app is quit, or
   - Explicit `ah agent fs unmount` command.

   Teardown MUST use a clean `umount <mountpoint>` (which removes the `livefsd`
   registration) **before** `hdiutil detach`, and MUST NOT force-unmount
   (`umount -f` / `diskutil unmountDisk force`) — a forced unmount leaves a
   zombie registration that wedges future mounts and pins the backing device.
   See [FsKit-Resource-Management.md](FsKit-Resource-Management.md) for the full
   resource model, failure modes, and the reboot-free recovery.

### FUSE Mount Lifecycle (Linux)

FUSE already supports mount reuse via the daemon socket discovery mechanism (`AGENTHARBORFS_FUSE_MOUNT_POINT`, socket files). No changes needed; the existing daemon-based lifecycle applies.

### Test Filesystem Integration

`just create-test-filesystems` pre-creates:

- An APFS filesystem (file-backed via `hdiutil`) for containing test data.
- An AgentHarborFS FSKit mount over that filesystem.
- The mount lives at a unique per-run path under `~/.cache/agent-harbor/fskit_mounts/`, recorded in the `~/.cache/agent-harbor/fskit_mount.current` pointer file (see Mount discovery above).

Tests reuse this pre-existing mount by resolving the pointer (falling back to the legacy `~/.cache/agent-harbor/fskit_mount` path). Workspace creation in tests is just branch creation on the already-mounted filesystem, which is near-instant and fits within the 5s performance budget.

---

## 5. Branch Data Archival

### Purpose

Before branch resources are discarded, branch data is written to a **portable archival format** that can be imported on a different machine or into a different AgentHarborFS implementation (ZFS, interpose, etc.).

### Portable Data Interchange Format

The archival format is a compressed stream containing:

- All files and directories in the branch's upper layer (modifications relative to the snapshot).
- Whiteout entries (recording deletions).
- Branch metadata (name, parent snapshot ID, creation time, configuration).
- Snapshot metadata for the parent snapshot chain.

The format uses compression (e.g., zstd) and is self-contained — it does not reference the lower layer or any platform-specific resources.

### Import

An archived branch can be imported into any AgentHarborFS instance on any platform:

1. Create a new branch.
2. Apply the archived upper-layer entries.
3. Apply whiteout entries.
4. The lower layer is resolved from the target system's filesystem.

### Pruning Procedure

Before archival, a pruning step can reduce archive size:

1. **Identify unversioned files**: Files not tracked by version control (e.g., not in git) are candidates for pruning.
2. **Assumption**: Unversioned files can be regenerated from versioned files (build artifacts, caches, generated code).
3. **Pruning policy**: Configurable — aggressive (remove all unversioned), conservative (remove only known patterns like `node_modules/`, `target/`, `__pycache__/`), or disabled.
4. **Long-term value**: Pruned archives are typically more useful for review since they contain only meaningful changes.

---

## 6. Configuration Summary

### System-Wide Defaults

These defaults apply when per-branch overrides are not specified:

```toml
[agentharborfs.backing_storage]
# Maximum memory for in-memory upper layer before disk spill (per branch)
# 0 = write directly to disk-backed storage
memory_budget_bytes = 268435456  # 256 MB

# Enable kernel-assisted I/O
kernel_assisted_io = true

# Maximum size of sparse file-backed block device (per branch)
sparse_device_size = "10G"

[agentharborfs.resource_pool]
# Target number of ready resources in the pool
pool_size = 4

# Populate pool at system boot (via launchd service)
pool_populate_on_boot = false

# Populate pool when ah binary / TUI / REST server launches
pool_populate_on_launch = true

[agentharborfs.archival]
# Pruning policy: "aggressive", "conservative", "disabled"
pruning_policy = "conservative"

# Compression algorithm
compression = "zstd"
```

---

## 7. Session Backstore Lifecycle

### What a HostFs backstore is

A **scratch** HostFs backstore directory is **process-scoped state**, not durable storage. (A persistent store is different: it is reopened by its next owner and never swept; see [AgentHarborFS-Persistence.md](AgentHarborFS-Persistence.md). This section covers scratch backstores only.) `HostFsBackend` names content blobs from an in-memory counter that starts at 1 in every process, and every mapping from an overlay path to a blob lives in the owning `FsCore`'s memory. When the processes using a backstore are gone, nothing can read it again, and a second process pointed at the same directory would overwrite the first one's blobs. Two rules follow:

1. Every process that creates a HostFs backstore by default gets a **directory of its own** — never a fixed per-workspace path shared with, or inherited from, another process.
2. The directory must be removed when its last user is gone — including when that user was killed and ran no cleanup code.

Before this section existed, neither held on Windows: the interpose sandbox backstore was a `TempDir` whose `Drop` never runs for a killed `ah` and silently fails when a dying sandbox process still holds a file open without `FILE_SHARE_DELETE`, and the WinFsp host used a fixed `<base>/<workspace-leaf>-<hash>` directory it never removed (it is always stopped with `TerminateProcess`). `D:\AgentHarbor\agentharborfs-backstores` accumulated 17.5 GB in eleven days.

### Layout

```
<base>/<name>/        the backstore root handed to FsCore / agentharborfs-daemon
<base>/<name>.lease   its ownership lease
```

Inside the root, the core keeps three things apart, as a persistent store keeps its upper beside its blobs ([AgentHarborFS-Persistence.md § The store](AgentHarborFS-Persistence.md#the-store)):

```
<root>/upper/       the path-mirrored upper: copied-up files at their workspace paths
<root>/blobs/       content blobs (HostFsBackend)
<root>/snapshots/   snapshots materialized by reflink
```

A branch lists the upper, and a workspace path can be any name, so nothing else may live in it: a branch would list a `blobs` or `snapshots` entry it does not have, and a workspace directory of that name would share its place on disk with the core's own data. A process outside the core that names the upper (the interpose shim's `AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT` / `AGENTHARBORFS_INTERPOSE_BACKSTORE`, the Linux sandbox's bind) names `<root>/upper`, never the root (`agentharborfs_core::storage::path_mirrored_upper`).

`<base>` is chosen by `backstore_placement_for_workspace` ([AgentHarborFS-Core.md](AgentHarborFS-Core.md) placement rules; `AH_AGENTHARBORFS_BACKSTORE_BASE` overrides). Current owners:

| Owner                                                  | `<name>`                                                       |
| ------------------------------------------------------ | -------------------------------------------------------------- |
| `ah sandbox` on Windows (interpose daemon)             | `interpose-sessions/agentharborfs-interpose-backstore-<token>` |
| `agentharborfs-winfsp-host` without `--backstore-root` | `<workspace-leaf>-<hash>.host-<token>`                         |

An explicit `--backstore-root` (or `AH_AGENTHARBORFS_BACKSTORE_ROOT`) belongs to whoever supplied it: it is used verbatim, unleased, and never removed.

### The lease

Every process using `<name>/` holds `<name>.lease` open with a **shared advisory lock** (`LockFileEx` on Windows, `flock(2)` on Unix, via `std::fs::File::try_lock_shared`). The operating system releases such a lock when the holding handle closes, and closes every handle of a process that dies for any reason. "The lease can be locked exclusively" therefore means exactly "no process that attached to this backstore is alive". No process identifier is stored or compared, so the test cannot be fooled by PID reuse.

Implementation: `crates/agentharborfs-core/src/session_backstore.rs`.

- **Create.** The lease is created (`create_new`) and locked _before_ the directory exists; after locking, the creator re-checks that the lease name still exists (a sweep may have reclaimed the unlocked file in the instant between creation and locking) and only then creates the directory. A directory is never created without a live lease.
- **Attach.** Every other process that will use the backstore — `agentharborfs-daemon --backstore-lease <lease>` — takes its own shared lock and then verifies the directory still exists. It refuses to run if either step fails, so it can never recreate a directory a sweep has just removed.
- **Teardown.** The owner, after stopping every process it started against the backstore, releases its shared lock and takes the lease exclusively (retrying briefly, since lock release on process exit is asynchronous). Only if that succeeds is the directory removed, retrying for a bounded time through handles of just-terminated processes; the lease file is removed **last**, while still held exclusively. If the lease is still held by someone else, or removal cannot finish, the directory is left leased-but-unlocked for the next sweep.
- **Sweep.** For every `*.lease` in a directory whose stem passes the name rule below, a sweep takes the lock exclusively _without blocking_. Held: the backstore is live and is not touched. Acquired: the directory, then the lease, are removed, through the containment check and the no-follow removal below. A sweep never touches a directory that has no lease — it may belong to a build that predates leases and is still running.

### What a sweep may delete (audit-mgr SEC-639)

A sweep derives the directory it deletes from a lease file's **name**, and `<base>` is writable by more than the processes that own its sessions: on Windows the default `<volume>\AgentHarbor\agentharborfs-backstores` is created under the volume root and inherits its ACL, which by default lets every authenticated user create files there, and an interpose-mode sandbox runs with the user's own token (its confinement is the shim, [Local-Sandboxing-on-Windows.md § 2.1](../Sandboxing/Local-Sandboxing-on-Windows.md#21-interpose-mode-confinement-boundary-what-a-child-must-satisfy-and-the-known-gaps)). Before this rule a sweep rejected only an empty stem, so a planted `..lease` (stem `.`) removed `<base>` itself, every live session included, and `...lease` (stem `..`) removed `<base>`'s parent; `interpose-sessions.lease` in `<base>` removed every interpose session. Three checks now stand between a lease name and a delete.

1. **Name rule.** A sweep acts only on a stem that a creator can generate (`session_backstore::is_valid_session_name`): `agentharborfs-interpose-backstore-<token>` or `<leaf>-<hash>.host-<token>`, where `<token>` and `<hash>` are exactly 16 lowercase hex digits and `<leaf>` is 1 to 48 characters of `[A-Za-z0-9._-]` other than `.` and `..` — the alphabet and bound `config::backstore_leaf_for_workspace` produces. A leaf may start with `.` (a workspace named `.dotfiles`): the stem is still one path component that cannot be `.` or `..`. This refuses `.`, `..` and the empty name (also checked explicitly on the whole stem), separators (`/`, `\`), NUL, and every other name. A `*.lease` that fails the rule, is not valid UTF-8, or is not a regular file is skipped, logged, and listed in `SweepReport::rejected`; it is never opened, locked or removed. `SessionBackstore::create_in` refuses (`InvalidInput`) a prefix whose names the rule would reject, so creator and sweeper agree.
2. **A held parent, and containment.** A sweep opens the swept directory once, before listing it, and holds it to the end: on Unix an `O_DIRECTORY | O_NOFOLLOW` descriptor; on Windows a handle opened with `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT`, `FILE_LIST_DIRECTORY` access and **without** `FILE_SHARE_DELETE`. Sharing is checked only against data access, so it is the `FILE_LIST_DIRECTORY` access that makes a later open for `DELETE` — a rename or delete of the directory — fail while the handle is held. A parent that is a symbolic link, or on Windows a junction or other name-surrogate reparse point, is refused (listed in `rejected` under the parent's own path); other reparse points are directories like any other, for the parent as for a root. Its identity is recorded — `(st_dev, st_ino)`, or the volume serial number and the 128-bit file id of `FILE_ID_INFO` (unique on ReFS, where the 64-bit `GetFileInformationByHandle` index need not be; a file system that does not answer `FileIdInfo` falls back to the 64-bit index). Before any delete, and before every retry, the root is examined without following it: a symbolic link, a Windows name-surrogate reparse point (a junction or symbolic link, `IsReparseTagNameSurrogate`), a non-directory, or (Unix) a directory on another device than the parent is refused — not followed and not removed — and its lease is listed in `rejected` and left in place. On Unix a root replaced by another directory between its `fstatat` and its `openat` (its identity changed) is refused the same way, not retried, since a retry would examine the newcomer afresh and accept it. A refused root is never retried: every later sweep refuses and logs it again until a human looks. Then the root must be a direct child of the held parent: on Unix the root, opened `O_NOFOLLOW` relative to the parent's descriptor, must have a `..` with the parent's identity; on Windows the parent's path is first re-opened and must still have the recorded identity and not be a name surrogate, the root is examined through a handle kept open until its canonical path is shown to name that same object (same identity, same last component), and the canonical path's parent must have the recorded identity.
3. **No-follow removal.** On Unix _everything_ — the listing (`fdopendir` on a rewound duplicate), opening each lease (`openat(O_NOFOLLOW | O_NONBLOCK)`, then `fstat` must show a regular file, else the lease is rejected) and locking it, examining and removing each root, and removing the lease (`unlinkat`) — is done relative to the held descriptor, so replacing the parent's path, or any directory above it, by a link redirects nothing. The tree is removed with `fstatat(AT_SYMLINK_NOFOLLOW)`, `openat(O_DIRECTORY | O_NOFOLLOW)` and `unlinkat` relative to each directory's own descriptor: a link is unlinked as itself; a directory whose `st_dev` differs from the root's (a mount of another filesystem — a bind mount of the same filesystem has the same `st_dev` and is not detected), or nested more than 128 levels below the root, fails the removal (reported as failed, retried by the next sweep); a directory replaced between examination and opening is detected by its identity; a `readdir` error is told from the end of the listing by `errno`; `EINTR` is retried. On Windows `std::fs::remove_dir_all` is used on the canonical root: since Rust 1.58.1 (CVE-2022-21658) it opens every entry with `FILE_FLAG_OPEN_REPARSE_POINT` and removes a junction or symbolic link as itself, the root included. Windows leases and roots are still reached by path. The residual window there: a directory **above** the held parent renamed away and replaced by a junction between the last check and `remove_dir_all`'s open of the root redirects the delete. For the default base that directory is the volume root's `AgentHarbor`, which inherits the same "Authenticated Users: Modify" right as the base, so under the default ACL the window is reachable by another local user. The real fix is giving the base an owner-only ACL (a queued follow-up; operator item 141 confirms the inherited ACL); until then this is a race, not a closed hole.

The owner's teardown passes checks 2 and 3 as well. It has no sweep-held parent, so `SessionBackstore::create_in` records the parent's identity (and refuses a parent that is a link), and teardown opens `root.parent()` the same no-follow way and deletes only while it is still that directory. A refusal leaves the lease, unlocked, for the sweeps to report.

The retry budget, the "already gone is success" rule and the lease-last ordering are unchanged.

**Behaviour changes.** `SessionBackstore::create_in`, every sweep and every teardown refuse a parent directory whose last component is a symbolic link, or on Windows a junction or other name-surrogate reparse point — the primitive the attacks above use. A backstore base moved to another drive through a junction is affected as follows: `agentharborfs-winfsp-host`, which allocates directly in `<base>`, fails to allocate its session backstore; `ah sandbox` keeps working, because it allocates in `<base>\interpose-sessions` (the junction is not that path's last component), but its sweep of `<base>` itself is refused and the stale host-session backstores there are no longer reclaimed (the refusal goes to `SweepReport::rejected`, which `ah sandbox` does not log). The workaround is to set `AH_AGENTHARBORFS_BACKSTORE_BASE` to the directory the junction points at. Non-surrogate reparse points (ProjFS, cloud files) are accepted as before. A lease that is not one of the creators' names, a link, or anything but a regular file is now reported in `SweepReport::rejected` instead of being acted on or silently skipped; the callers (`ah sandbox`, the WinFsp host and `WinFspHost`'s drop) log only the counts of `reclaimed`, `live` and `failed` and do not yet surface `rejected`.

### Who sweeps

- every `ah sandbox` session start on Windows, before allocating its own backstore (`<base>` and `<base>/interpose-sessions`);
- every `agentharborfs-winfsp-host` start that allocates a session backstore;
- every drop of a private `ah_fs_snapshots::winfsp_host::WinFspHost`, after the host has exited — so tests and tools that start a private host leave nothing behind.

A killed session's backstore is therefore reclaimed by the next start, and a live one is never touched by any number of concurrent starts.

### Keeping the owner's processes from outliving it (Windows)

A lease held by an orphan is — correctly — never reclaimed, so the owner must not leave orphans: `ah` puts `agentharborfs-daemon` in a kill-on-close Job object it owns, and drains the sandbox job (waits for every member _process object_, which is signalled only after its handles are closed) before tearing the backstore down. See [Local-Sandboxing-on-Windows.md § 4.3 and § 10.3](../Sandboxing/Local-Sandboxing-on-Windows.md#103-session-backstore-lifecycle).

### Not yet covered

The Linux and macOS FUSE hosts (`agentharborfs-fuse`, `agentharborfs-fuse-host`) still default to the fixed `default_backstore_root(<workspace>)` directory and do not lease or sweep it. The lease module is portable; adopting it there is tracked as follow-up work.

---

## 8. Open Questions

1. **Per-branch backstore in FsCore**: The current `FsCore` uses a single `BackstoreMode` for all branches. Supporting per-branch backing storage requires refactoring the core to associate backstore instances with branch IDs. What is the migration path?

2. **Pool resource format**: Should pooled resources be bare block devices, or pre-mounted FSKit filesystems with empty FsCore instances? Pre-mounted saves the `mount -F` latency but consumes more system resources.

3. **Archival format details**: Should the portable format be based on an existing standard (e.g., tar, cpio, OCI image layers) or a custom format optimized for AgentHarborFS semantics?

4. **Windows RAM disk equivalent**: Research is needed to determine if WinFsp or Windows has a mechanism equivalent to tmpfs/RAM disks for the `memory_budget_bytes` feature. Candidates: RAM disk drivers (e.g., ImDisk), memory-mapped files, or Windows sandbox mechanisms.

5. **FSKit mount per filesystem root vs. single global mount**: The spec assumes one FSKit mount per filesystem root being overlaid. For the common case (overlaying the system volume `/`), this means one mount. For test scenarios with isolated APFS volumes, each gets its own mount. Is this the right granularity?

6. **Bump-pointer allocator block size**: What block size should the bump-pointer allocator use for FSKit kernel-offloaded I/O? Must align with `FSBlockDeviceResource.BlockSize` (typically 512 bytes or 4096 bytes).
