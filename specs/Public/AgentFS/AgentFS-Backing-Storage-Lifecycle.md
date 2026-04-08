<!-- cspell:ignore blockmap -->

# AgentFS — Backing Storage Lifecycle and Resource Pooling

## Purpose

Specify how AgentFS provisions, manages, and recycles backing storage resources across all platforms. This document covers:

- Per-branch backing storage allocation
- Memory-to-disk spillover
- Kernel-assisted I/O integration (FSKit, FUSE, WinFsp)
- Resource pooling for fast branch creation
- Branch data archival and pruning
- Mount lifecycle (who creates the mount, when, and how it is discovered)

## Related Specifications

- [AgentFS-Core.md](AgentFS-Core.md) — Backstore Manager API and overlay model
- [AgentFS-FsKit-Adapter.md](AgentFS-FsKit-Adapter.md) — FSKit adapter operations
- [AgentFS-Control-Messages.md](AgentFS-Control-Messages.md) — Control plane wire contract
- [FsKit-FUSE-WinFSP-Kernel-Assisted-IO.md](../../Research/AgentFS/FsKit-FUSE-WinFSP-Kernel-Assisted-IO.md) — Kernel I/O acceleration research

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

### FSKit (macOS)

When kernel-assisted I/O is enabled, AgentFS implements `FSVolumeKernelOffloadedIOOperations`:

- **Bump-pointer allocator**: Since AgentFS preserves all data (deleted files become history), a simple append-only allocator over the block device suffices. No space reclamation is needed within the device lifetime.
- **Tiered storage**: Per-branch, the allocator first writes to the RAM disk. If the RAM disk is exhausted, it switches to the sparse file-backed block device.
- **Block device sources**: Each branch gets its own RAM disk (`hdiutil attach -nomount ram://...`) and/or sparse file-backed device (`hdiutil attach -imagekey diskimage-class=CRawDiskImage -nomount <sparse-file>`).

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

All platforms: AgentFS serves all data from the in-memory FsCore instance. Reads and writes traverse the adapter (FUSE/FSKit/WinFsp user-space path). This is the simplest mode and requires no block devices or RAM disks.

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

| Resource            | Pool Contents                                           |
| ------------------- | ------------------------------------------------------- |
| RAM disks           | Attached but unmounted RAM disk devices (`/dev/diskN`)  |
| Sparse file devices | Sparse files created and attached as block devices      |
| FSKit mounts        | Mounted AgentFS filesystems with empty FsCore instances |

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

### Who Creates the AgentFS Mount?

The mount is created **lazily, on first use**. This avoids consuming system resources when AgentFS is not actively needed.

### FSKit Mount Lifecycle (macOS)

1. **First workspace request**: When `prepare_writable_workspace` is called and no active FSKit mount exists, AgentFS creates one:
   - Acquires a block device from the resource pool (or creates one if the pool is empty).
   - Runs `mount -F -t AgentHarborFS <device> <mount_point>`.
   - The kernel's `fskitd` spawns the `AgentFSKitExtension` process automatically.
   - The extension process remains alive as long as the mount exists.

2. **Subsequent workspace requests**: Reuse the existing mount. Create new branches via the control plane (xattr RPC: `snapshot.create` + `branch.create`). This is near-instant.

3. **Mount discovery**: The mount point is standardized per platform:
   - **Production**: `~/Library/Caches/agent-harbor/agentfs-mount` (or derived from the filesystem root being overlaid).
   - **Development/test**: `~/.cache/agent-harbor/fskit_mount` (as set up by `just create-test-filesystems`).
   - **Environment override**: `AGENTFS_FSKIT_MOUNT_POINT` env var.

4. **Teardown**: The mount is torn down when:
   - The last branch on the mount is cleaned up, or
   - The Agent Harbor app is quit, or
   - Explicit `ah agent fs unmount` command.

### FUSE Mount Lifecycle (Linux)

FUSE already supports mount reuse via the daemon socket discovery mechanism (`AGENTFS_FUSE_MOUNT_POINT`, socket files). No changes needed; the existing daemon-based lifecycle applies.

### Test Filesystem Integration

`just create-test-filesystems` pre-creates:

- An APFS filesystem (file-backed via `hdiutil`) for containing test data.
- An AgentFS FSKit mount over that filesystem.
- The mount point is at `~/.cache/agent-harbor/fskit_mount`.

Tests reuse this pre-existing mount. Workspace creation in tests is just branch creation on the already-mounted filesystem, which is near-instant and fits within the 5s performance budget.

---

## 5. Branch Data Archival

### Purpose

Before branch resources are discarded, branch data is written to a **portable archival format** that can be imported on a different machine or into a different AgentFS implementation (ZFS, interpose, etc.).

### Portable Data Interchange Format

The archival format is a compressed stream containing:

- All files and directories in the branch's upper layer (modifications relative to the snapshot).
- Whiteout entries (recording deletions).
- Branch metadata (name, parent snapshot ID, creation time, configuration).
- Snapshot metadata for the parent snapshot chain.

The format uses compression (e.g., zstd) and is self-contained — it does not reference the lower layer or any platform-specific resources.

### Import

An archived branch can be imported into any AgentFS instance on any platform:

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
[agentfs.backing_storage]
# Maximum memory for in-memory upper layer before disk spill (per branch)
# 0 = write directly to disk-backed storage
memory_budget_bytes = 268435456  # 256 MB

# Enable kernel-assisted I/O
kernel_assisted_io = true

# Maximum size of sparse file-backed block device (per branch)
sparse_device_size = "10G"

[agentfs.resource_pool]
# Target number of ready resources in the pool
pool_size = 4

# Populate pool at system boot (via launchd service)
pool_populate_on_boot = false

# Populate pool when ah binary / TUI / REST server launches
pool_populate_on_launch = true

[agentfs.archival]
# Pruning policy: "aggressive", "conservative", "disabled"
pruning_policy = "conservative"

# Compression algorithm
compression = "zstd"
```

---

## 7. Open Questions

1. **Per-branch backstore in FsCore**: The current `FsCore` uses a single `BackstoreMode` for all branches. Supporting per-branch backing storage requires refactoring the core to associate backstore instances with branch IDs. What is the migration path?

2. **Pool resource format**: Should pooled resources be bare block devices, or pre-mounted FSKit filesystems with empty FsCore instances? Pre-mounted saves the `mount -F` latency but consumes more system resources.

3. **Archival format details**: Should the portable format be based on an existing standard (e.g., tar, cpio, OCI image layers) or a custom format optimized for AgentFS semantics?

4. **Windows RAM disk equivalent**: Research is needed to determine if WinFsp or Windows has a mechanism equivalent to tmpfs/RAM disks for the `memory_budget_bytes` feature. Candidates: RAM disk drivers (e.g., ImDisk), memory-mapped files, or Windows sandbox mechanisms.

5. **FSKit mount per filesystem root vs. single global mount**: The spec assumes one FSKit mount per filesystem root being overlaid. For the common case (overlaying the system volume `/`), this means one mount. For test scenarios with isolated APFS volumes, each gets its own mount. Is this the right granularity?

6. **Bump-pointer allocator block size**: What block size should the bump-pointer allocator use for FSKit kernel-offloaded I/O? Must align with `FSBlockDeviceResource.BlockSize` (typically 512 bytes or 4096 bytes).
