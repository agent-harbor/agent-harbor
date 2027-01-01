# AgentHarborFS — Cross-Platform Filesystem Snapshots and Per-Process Mounting

## Purpose

AgentHarborFS implements snapshot, branching, and per-process filesystem isolation as a **single conceptual model**, applied uniformly on Linux, macOS, and Windows. Native OS support for these capabilities differs widely across platforms (Linux has mount namespaces and ZFS/Btrfs/OverlayFS; macOS/Windows have no equivalent), but agent-harbor presents one abstraction regardless of host.

## Conceptual Model (Cross-Platform)

The same two-piece abstraction underlies every supported OS:

1. **A copy-on-write overlay covering the entire filesystem.** Branches and snapshots are different views into this overlay. Each view is inspectable from the host filesystem as a directory (for tooling, diffing, and debugging — see [AgentHarborFS-Snapshots-and-Branching.md](AgentHarborFS-Snapshots-and-Branching.md)).

2. **A per-process worldview-swap that points the launched process at a specific branch.** The process sees the branch's overlay as its filesystem; the swap is invisible to the workload (paths, drive letters, configs, and caches resolve at their usual locations).

The overlay-implementation and the worldview-swap mechanism are both OS-specific, but interchangeable within the conceptual model:

| OS      | Overlay (kernel-level) implementation           | Worldview-swap mechanism      | Spec                                                                                                                                               |
| ------- | ----------------------------------------------- | ----------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| Linux   | FUSE                                            | User + mount namespaces       | [AgentHarborFS-FUSE-Adapter.md](AgentHarborFS-FUSE-Adapter.md), [Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md)         |
| macOS   | FSKit (FUSE experimental, used only when named) | `chroot(2)` (root-privileged) | [AgentHarborFS-FsKit-Adapter.md](AgentHarborFS-FsKit-Adapter.md), [Local-Sandboxing-on-macOS.md](../Sandboxing/Local-Sandboxing-on-macOS.md)       |
| Windows | WinFsp                                          | `subst` / `DefineDosDevice`   | [AgentHarborFS-WinFsp-Adapter.md](AgentHarborFS-WinFsp-Adapter.md), [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) |

**Implication for callers and benchmarks:** the source repository being launched into AgentHarborFS does not need to "live inside" any platform's mount. The launcher applies the worldview-swap so the process sees the same path it would on the host, served by the branch overlay. See [AgentHarborFS-Per-process-FS-mounts.md](AgentHarborFS-Per-process-FS-mounts.md) for the per-platform mechanism details and [Auto-Daemonization.md](../Auto-Daemonization.md) for how the user-mode filesystem host (FUSE/FSKit/WinFsp) is launched on demand.

<!-- Replaced by G6 v5 N4 (D7″, D10, D11′); approved by Zahary Karadjov, 2026-11-21. -->

**In-VM coverage.** The same conceptual model applies to agent processes in a
VM guest or a devcontainer. Which transport serves them is set by
[CLI-FS-Snapshot-Provider-Selection.md](../CLI-FS-Snapshot-Provider-Selection.md):

- **In a devcontainer**, `agentharborfs-daemon` runs from container start on a
  persistent store and serves the **interpose** transport without a branch
  view. It backs the branch commands always, and a session's workspace when
  fs-snapshots are requested.
- **In a VM guest**, the image's configured provider serves: FUSE on Linux
  (when AgentHarborFS is named; `auto` selects Btrfs or ZFS there), WinFsp on
  Windows and FSKit on macOS. Interpose only when named.

`InVmLocalServices::execute_agent` prepares the selected provider per session
and pivots the agent's cwd to the branch. When a requested or `auto`-selected
provider cannot be prepared, the launch fails with the provider's notes; the
dispatcher never runs the agent on the unprepared checkout.

An optional **Interpose Mode** replaces the kernel-level overlay with user-mode API hooking when the host system can't run a filesystem driver (e.g. WinFsp is uninstalled), and it is the instrument used to measure `FsCore`'s cost separately from a transport's. It is **not** the product path on Windows: the adapter-mounted (WinFsp) transport is what ships to end users there, and the CLI actively steers away from Windows interpose on per-syscall-cost grounds. See [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 1.1 for the two axes the word "interpose" spans, and note that "zero-overhead **data** path" below refers specifically to bulk read/write/mmap on an already-forwarded handle — interpose's _path-level_ operations are measurably more expensive than the adapter's. See [Interpose Mode: Critical Requirements](#interpose-mode-critical-requirements) and platform hook specs ([Windows-FS-Hooks.md](Windows-FS-Hooks.md), [macOS-FS-Hooks.md](macOS-FS-Hooks.md)). The conceptual model (overlay + worldview-swap) is unchanged; only the implementation mechanism differs.

## Key Capabilities

### Filesystem Snapshots

- **Copy-on-Write (CoW) Snapshots**: Create point-in-time snapshots of the entire filesystem state without duplicating data
- **Writable Branches**: Create independent, diverging versions (branches) from any snapshot
- **Memory-Efficient Storage**: Primarily in-memory with transparent disk spillover for large files
- **Cross-Platform Implementation**: Core Rust library with platform-specific glue layers
- **Overlay Mode (LowerFS + Copy-Up)**: When mounted over an existing workspace, AgentHarborFS behaves as an overlay:
  - **Pass-through reads** from the underlying ("lower") filesystem until a path is modified in a branch.
  - **Copy-up on first write or metadata-mutation**, creating an upper entry in the branch's overlay with metadata initialized from the lower object.
  - **Whiteouts** for deletes: upper entries that mask lower files/dirs without altering the lower layer.
  - **LowerFS Provider**: a pluggable platform component used by adapters for stat/readdir/readlink/open-for-read on unmodified paths.
  - **Consistency**: The branch/snapshot model remains authoritative; lower content is read-only input for branches that have not diverged at a path.
  - **Performance**: Reads of unmodified paths are pass-through (potentially kernel-fast on Linux via FUSE passthrough fd); only changed paths incur upper-layer I/O.
- **Kernel-Backstore Proxy (KBP)**: Adapters maintain hidden **host-FS handles** to files living under a configured **backstore root** (e.g., RAM disk).
  - **Read path**: If a path has **no upper entry**, the adapter opens a **read-only lower handle** and services reads directly from the underlying filesystem (no branch state is created by reads).
  - **Write path**: On first data mutation or metadata change that must persist, the core performs **copy-up**; the adapter opens an **upper backstore handle** and all subsequent I/O goes through the host kernel's fast paths.
  - **Integrity**: Permissions/ownership initialize from lower on copy-up; deletes are **whiteouts**; branch and snapshot rules are authoritative. The backstore path is **never visible** to applications.
- **Interpose Mode (optional, zero-overhead data path)**: For selected processes, AgentHarborFS may run without a visible mount by using **API interposition** (e.g., `DYLD_INSERT_LIBRARIES` / Windows hooks).
  - The injected shim requests file opens from the AgentHarborFS server and receives **real OS handles** (SCM_RIGHTS / DuplicateHandle). Data I/O bypasses the adapter entirely; path-level ops still route to AgentHarborFS for overlay semantics.
  - **Eager Upperization**: When FD-forwarding is enabled, the system **always returns an upper handle**. If the path has not yet been copied-up, the core **creates the upper via reflink/clone** when available or by bounded copy subject to `interpose-max-copy-bytes`. If not feasible, the server declines FD-forwarding **for that one open** and the shim fails that open; there is no mounted volume in interpose mode — see [AgentHarborFS-Core-Testing.md](AgentHarborFS-Core-Testing.md) T8.
  - **Full-filesystem overlay (interpose mode):** When interpose mode is used, the AgentHarborFS core **must be instantiated with the overlay root at the filesystem root** (`/` on Unix, or encompassing all relevant drive letters on Windows). This matches the semantics of the chroot-based FsKit implementation and ensures complete mediation of all filesystem operations. The interposed process sees a unified namespace where every path is governed by AgentHarborFS policy. See [Interpose Mode: Critical Requirements](#interpose-mode-critical-requirements) for invariants.
  - Intended for controlled developer workflows where maximum throughput is required; not universal due to platform hardening policies.
  - **Implementation details:** See [macOS-FS-Hooks.md](macOS-FS-Hooks.md) and [Windows-FS-Hooks.md](Windows-FS-Hooks.md) for complete hook specifications.
- **Windows open-redirect (experimental)**: An optional **open-redirect** path may return STATUS_REPARSE to a backstore path for certain opens, handing the handle to NTFS. This bypasses adapter I/O but has caveats (handle-based rename/delete, share modes) and is disabled by default.

### Per-Process Mounting (Branch Directory Model)

- **Branch Directories**: Branches are exposed as directory subtrees under the mount root (`/branches/<branch-id>/`)
- **Path-Based Resolution**: The adapter determines branch from path prefix, not PID lookup
- **Process Isolation via Sandboxing**: Processes are confined to their branch through OS-native sandboxing:
  - **Linux**: Via sandbox infrastructure with user namespaces (see [Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md))
  - **macOS**: Via sandbox infrastructure (see [Local-Sandboxing-on-macOS.md](../Sandboxing/Local-Sandboxing-on-macOS.md))
  - **Windows**: Drive letter mapping, container isolation, or junction points
- **Kernel Cache Correctness**: Different branch paths have different inodes, avoiding VFS cache pollution

See [Branch-Directory-Architecture.md](Branch-Directory-Architecture.md) for the complete specification.

## Implementation Architecture

- **Core Library**: Rust-based filesystem logic with comprehensive operations support and branch directory routing
- **Backstore Manager (NEW)**: a core subsystem that provisions and owns a backing filesystem (ramdisk or host FS directory) used by the overlay's **upper** layer. It provides opaque handles to adapters and supports snapshot/export primitives when the native FS offers them.
- **LowerFS Provider Trait (Core/Adapter boundary)**:
  ```rust
  trait LowerFs {
      fn stat(&self, abs_path: &Path) -> Result<Metadata>;
      fn open_ro(&self, abs_path: &Path) -> Result<Box<dyn Read + Send>>;
      fn readdir(&self, abs_dir: &Path) -> Result<Vec<DirEntry>>;
      fn readlink(&self, abs_path: &Path) -> Result<PathBuf>;
      fn getxattr(&self, abs_path: &Path, name: &str) -> Result<Vec<u8>>;
      fn listxattr(&self, abs_path: &Path) -> Result<Vec<String>>;
  }
  ```
  The adapter implements `LowerFs` to talk to the host filesystem at a configured **lower root**. The core asks for lower metadata/content only when a path has no upper entry in the active branch. LowerFS handles are adapter-owned and must support concurrent access.
- **Platform-specific LowerFs Implementations**: Platform-specific modules implemetning the LowerFs trait are developed for each targetter platform.
- **Platform Glue Layers**:
  - Linux: FUSE integration with ioctl-based control plane
  - Windows: WinFsp integration with DeviceIoControl control plane
  - macOS: FSKit Unary File System extension with XPC control service
- **Snapshot Model**: CoW mechanism ensuring efficient storage and fast snapshot creation
- **Branch Isolation**: Branch directory model allows different processes to see different filesystem branches concurrently via path-based routing

### Overlay & Pass-through (clarified)

- AgentHarborFS operates as an **overlay**: unmodified paths are served from the **lower** (real) filesystem via **pass-through reads**; on first mutation AgentHarborFS performs **copy-up** into the **upper** backstore.
- **Pass-through reads are platform-optimized** but semantically identical across OS's. The adapter must not materialize an upper object for pure reads.
- On the first upper object materialization, **permissions/ownership/ACLs are initialized from the lower** (with policy knobs for umask/override).

### Copy-up Triggers & Whiteouts

- **Data writes** (`write`, `truncate>0`, `fallocate(punch)`) trigger **copy-up**:
  1. materialize an upper node with **metadata initialized from lower** (owner, group, mode, times, xattrs);
  2. allocate backing storage per `FsConfig.backstore`; and
  3. perform the write against the new upper data stream.
- **Metadata-only changes** (chmod/chown/utimens/xattr set) create a **metadata overlay** entry without copying file data. Subsequent reads of file data continue to pass through to lower until the first data write occurs.
- **Deletes** create a **whiteout** upper marker that hides the lower entry. Unlink/rename-over follow POSIX rules; open-unlinked handles remain valid until close. The whiteout hides the entry from **every** route that looks for a lower object by name — lookups, `stat`, listings, and opens, which would otherwise copy the entry up again — through one check, `FsCore::lower_visible_in_branch` (read through `FsCore::lower_stat_in_branch` and, for listings, `FsCore::lower_entries_in_branch`; the Windows interpose open, which serves both Windows transports, ignored it until 2026-10-07: a removed lower directory or deleted lower file opened again, was removed a second time, and an exclusive create of its name failed as taken). A whiteout hides everything **below** its name too: nothing is below a removed object, though the host still has what was there. Creating the name again (`O_CREAT`, `mkdir`) clears the whiteout and makes a new object; nothing of the lower entry comes back with it.
- **Opaque directories.** A directory the branch makes where it took the name from the lower layer — a whited-out name: a removed directory, file or link, or a name renamed away — is **opaque**: nothing the lower layer has at or below its name is part of the branch's view, so it is new and empty, as on the host (`Branch::opaque_dirs`; overlayfs's opaque directory, <https://docs.kernel.org/filesystems/overlayfs.html#whiteouts-and-opaque-directories>). A directory made where the branch took nothing is not opaque, and merges with what the lower layer has or gains there. Until 2026-10-07 a whiteout hid only its exact name and nothing marked such a directory: one made where a host junction was removed listed the junction target's entries and could not be removed (`ENOTEMPTY`).
- **Renames** move the branch's object. The old name is whited out when the lower layer has (or an opaque directory there hid) an object of that name, so it does not come back; the new name's whiteout goes. A directory takes everything its view holds: before it moves, what it still reads from the lower layer is copied up into the branch at every depth (a clone where the backstore can make one; in an interpose session at the backstore paths the session's opens are served from), and the moved directory is opaque at its new name, so nothing the lower layer has there merges into it. A directory replaces only a directory that is empty in the merged view (`EBUSY` otherwise), a file only a file (`FsCore::rename`, `rename_in_branch`, `materialize_lower_tree`). This is overlayfs's behaviour without `redirect_dir`, where the rename fails `EXDEV` and `mv` copies (<https://docs.kernel.org/filesystems/overlayfs.html#renaming-directories>), except that the copy is made here — `MoveFileExW` and `rename(2)` callers do not fall back to one. Trade-off: the first rename of a workspace directory costs its subtree's bytes (metadata only on a clone-capable backstore); a redirect would cost nothing then but every lower read below the new name would follow it. Until 2026-10-07 a rename recorded no whiteout and moved a bare copied-up node: a renamed workspace directory stayed at its old name while its new name was empty, and a renamed workspace file stayed readable at its old name only.
- **Removing a directory** follows `rmdir(2)` in the branch's **merged view**: a directory is removed only when that view of it is empty — every lower entry whited out and no upper entry left (in an interpose session, no backstore entry either). Otherwise it fails `ENOTEMPTY` (`ERROR_DIR_NOT_EMPTY` on Windows) and nothing is hidden. This holds for a directory only the lower layer has as for an upper directory over a lower one; once removed, the lower directory is whited out so it does not reappear. A directory _link_ is removed itself, whatever its target holds. (`FsCore::rmdir`, `rmdir_in_branch`; until 2026-10-06 a lower-only directory was whited out without this check, hiding its whole subtree.) A caller that must answer before the removal happens asks the same rule without removing anything — `FsCore::check_rmdir` / `check_rmdir_in_branch` (and `check_host_rmdir` for a host directory a carve-out removal reaches) answer exactly what the removal would: a Windows delete disposition on a directory handle is refused at the set call, while the removal runs at the last close, which cannot fail.

### Branch Isolation Guarantees

- **Intra-branch isolation:** Changes in one branch are never visible in any other branch unless explicitly merged or rebased.
- **Base layer visibility (default lazy mode):** When using the default `Lazy` materialization mode, files that have not been overridden in a branch are read directly from the lower layer. This means **concurrent modifications to the base filesystem after branch creation may be visible** to processes that haven't yet accessed those files. Once a file is read or written in a branch, subsequent accesses use the branched copy.
- **Overlay rule:** When a path has no upper entry in the active branch, lookups/stat/readdir/readlink read **directly from the lower layer** via the LowerFS provider. No branch state is created by reads alone.

### Overlay Materialization Modes

AgentHarborFS supports multiple materialization strategies that trade off between performance and isolation strength. The choice is configured via `FsConfig.overlay.materialization` (see [AgentHarborFS-Core.md](AgentHarborFS-Core.md)):

| Mode               | Isolation                                            | Branch Creation Cost                                      | Storage Overhead                            | When to Use                                                                                  |
| ------------------ | ---------------------------------------------------- | --------------------------------------------------------- | ------------------------------------------- | -------------------------------------------------------------------------------------------- |
| **Lazy** (default) | Conditional: base changes visible until first access | O(1)                                                      | Minimal                                     | Controlled environments (CI, containers, dedicated runners)                                  |
| **Eager**          | Strong: ZFS-like snapshot semantics                  | O(n) metadata ops with reflink; O(n) full copy without it | Minimal with reflink; full copy as fallback | User machines where user or background activity may lead to modifications to the lower layer |

**Lazy mode** provides classic overlay filesystem behavior: reads pass through to the lower layer, and only writes trigger copy-up. This is fast and memory-efficient but means that if the underlying host filesystem changes after a branch is created, those changes may become visible to sandbox processes that haven't yet accessed the affected files.

**Eager mode** materializes all files from the lower layer into the upper layer at branch creation time, providing true point-in-time snapshot semantics equivalent to ZFS or Btrfs: the sandbox sees a frozen view of the filesystem as it existed when the branch was created, completely immune to subsequent base layer modifications. When the backstore filesystem supports it, Eager mode automatically uses filesystem-native block cloning (APFS `clonefile()`, Btrfs/XFS reflink, ReFS `FSCTL_DUPLICATE_EXTENTS_TO_FILE`) so that unmodified blocks are shared at the filesystem level with minimal storage overhead. On filesystems without reflink support (e.g., ext4, NTFS without ReFS), Eager mode silently falls back to byte-copy. Set `OverlayConfig.require_reflink = true` to fail loudly instead of degrading to byte-copy when reflink is unavailable.

**Choosing a mode:**

- **Lazy mode is ideal for production/controlled environments** such as CI runners, containerized workloads, and dedicated build machines where the base layer is stable and not subject to concurrent modifications. The performance benefits (instant branch creation, minimal memory overhead) make it the best choice when the environment is controlled.

- **Eager mode is recommended for user machines** where user or background activity (file sync services, IDE indexing, package managers, antivirus scanners) may modify the base layer while the sandbox is running. This eliminates the risk of user activity causing non-deterministic sandbox behavior.

**Note:** On filesystems with proper native snapshot support (ZFS, Btrfs, APFS), the underlying filesystem itself provides strong isolation guarantees, making the materialization mode less critical. The materialization mode primarily matters when AgentHarborFS operates as an overlay atop a filesystem without native snapshot support (e.g., ext4, NTFS without ReFS).

### Kernel-Backstore Proxy (KBP) vs Interpose modes

> **This section compares two mechanisms, not two products.** KBP is the shipping transport on Windows (WinFsp) and macOS (FSKit). Interpose is a measurement instrument and parity vehicle. The rows below rank _bulk data-I/O overhead only_; on path-level and metadata operations the ordering is reversed, which is why the CLI prefers `agentharborfs-winfsp` on Windows. See [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 1.1.

- **KBP (default, portable, and the shipping transport):** adapters service read/write/mmap callbacks but fulfill them using hidden **host-FS handles** into the backstore, leveraging kernel cache and readahead. Heavy I/O still crosses the adapter on cache miss/write-back.
- **Interpose / FD-Forwarding (optional; zero-overhead for bulk _data_ I/O only):** a per-process shim asks AgentHarborFS to **open** and then receives a **real OS handle/FD** (SCM*RIGHTS / DuplicateHandle). Data I/O bypasses the adapter entirely; path-level ops still route to AgentHarborFS for overlay semantics — and each of those is an IPC round-trip, so metadata-heavy workloads are \_slower* here than under KBP.
- **Windows open-redirect (experimental):** for eligible opens, the WinFsp adapter may return **STATUS_REPARSE** to a backstore path so the I/O manager completes the open directly on NTFS. Guarded by policy; semantics caveats documented below.

### Interpose Mode: Critical Requirements

When AgentHarborFS operates in interpose mode, the following invariants **must** be maintained to ensure correct sandbox semantics (see [Agent-Harbor-Sandboxing-Strategies.md](../Sandboxing/Agent-Harbor-Sandboxing-Strategies.md) for the overarching security requirements):

1. **Full-filesystem overlay:** The AgentHarborFS core **must be instantiated with the overlay root at the filesystem root** (`/` on Unix, or encompassing all relevant drive letters on Windows). This ensures that every filesystem operation performed by the interposed process is mediated by AgentHarborFS, with no paths escaping policy enforcement. This matches the semantics of the chroot-based FsKit/FSKit adapter, which also creates an overlay over the entire filesystem.

2. **No fallback to real syscalls:** The interpose shim implementation **must not provide any fallbacks to real (unhooked) syscalls** for operations that are within its hook scope. If the shim were to fall back to the real `open()`, `stat()`, `rename()`, etc. when AgentHarborFS communication fails or for certain paths, this would **break the sandbox semantics** by allowing:
   - Reads from files that should be blocked (blacklisted paths like `~/.ssh`)
   - Writes to the real filesystem that should be captured in the overlay
   - Access to paths that should require interactive approval

   **Acceptable fallback behavior:**
   - If the AgentHarborFS server is unreachable or returns an error, the shim **must fail the operation** with an appropriate error code (e.g., `EIO`, `EACCES`), not silently fall back to the real filesystem.

3. **Complete path mediation:** All path-based operations (open, stat, readdir, rename, unlink, etc.) must be routed through AgentHarborFS. The only operations that bypass AgentHarborFS are data I/O on already-opened file descriptors that were obtained from AgentHarborFS (this is the "zero-overhead data path" benefit of interpose mode).

4. **No launch outside the branch:** A launch starts its program on an interpose branch only when a mount or a device map shows the branch at the workspace path, or when the program is bound to the branch, as `ah branch exec` binds it. `ah` refuses the other combinations it can recognise, before the branch is made wherever the choice already tells: a provider or a snapshot that names interpose, a folder in the daemon's branch view, a missing interpose library, and an agent that a daemon starts through `sudo`, which does not pass the library on. The message says what is refused and what to use instead, and for a named provider where the choice comes from. An automatic choice of provider for a launch never takes interpose: on macOS it takes FSKit, or the next provider when FSKit is unavailable, and says so. An FSKit that reports itself available and then fails ends the launch with its error.

**Rationale:** These requirements derive from the Agent Harbor sandboxing strategy's core principles:

- **Read-only baseline:** The host filesystem must be treated as read-only; all writes go to the overlay.
- **Sensitive areas shielded:** Paths like credentials directories must be blocked, not bypassed.
- **Dynamic read allow-list:** First access to non-allowed paths should block for approval, which requires all accesses to be mediated.

Implementations that violate these invariants may appear to work but will have security holes that defeat the purpose of the sandbox.

### Capability negotiation

At mount time AgentHarborFS detects and records:
`cap.backstore={none|hostfs|ramdisk(native-snapshots|none)}`
`cap.fd_forwarding={off|shim|shim+reparse(win)}`
Adapters consult these to choose optimal paths; correctness is invariant to capability.

### Backstore

`FsConfig.backstore`: `{ mode: "InMemory" | "HostFs" | "RamDisk", root?: "<absolute host path>", prefer_native_snapshots: bool, size_mb?: <u32> }`

**Platform-specific RamDisk implementations:**

- **Linux**: RamDisk mode creates a tmpfs mount (temporary filesystem backed by RAM)
- **macOS**: RamDisk mode creates APFS volumes on RAM disks using system utilities
- **Windows**: RamDisk mode creates RAM disks with NTFS filesystem

- When `HostFs`, adapters use **KBP** against `root`. The core still governs overlay/branch/snapshot semantics.
- When `RamDisk`, adapters create a RAM-backed filesystem mount point and use **KBP** against it.

### Interpose

`InterposeConfig` (optional component): handshake sockets, policy (allowlist of pids/bundles), PID-to-branch binding for interpose mode. Disabled by default. Note: PID-based branch binding is only used in interpose mode; FUSE/FSKit/WinFsp modes use path-prefix branch resolution.

A process is bound to a branch in one of two ways. A **launcher** binds the
process it starts: the shim reads the branch from its environment and binds
its own process when it connects, before the process's first filesystem call.
Every other process **inherits**: when the daemon registers a process it has
not seen, it binds the process to its nearest bound ancestor's branch. A child
therefore always runs in its parent's branch. A binding is never defaulted. A
shim whose bind fails, or whose branch the daemon does not hold, fails the
process's filesystem calls. It does not serve them from the default branch or
the host (§ Interpose Mode: Critical Requirements, item 2). A bound process
cannot start an image the shim cannot load into. A bound process may create
branches. They are children of its branch, and it may bind its own
descendants down into them, never up or sideways
([Control Messages § Bound control channels](AgentHarborFS-Control-Messages.md#bound-control-channels)).
A branch outlives the processes bound to it and is removed only when it is
reclaimed; its child branches stay
([AgentHarborFS-Snapshots-and-Branching.md](AgentHarborFS-Snapshots-and-Branching.md),
"Branch Identification"). The `ah`-level operation is
[`ah branch exec`](../CLI/snapshot.md#branches-isolated-by-process-interposition).
On every platform the daemon is a local, long-lived process. It is not a
mounted filesystem, and interpose mode mounts none.

### Path Policies

AgentHarborFS supports configurable path policies to handle paths outside the primary workspace:

- **Workspace paths**: Full overlay semantics with upper layer for writes. In interpose mode with FD forwarding, eager upperization is performed even on reads to maintain intra-branch coherence.

- **Writable carve-outs**: Paths like package manager caches (`~/.cargo/registry`, `~/.cache/pip`, `~/.npm/_cacache`) that are outside the workspace but should be writable. Reads and writes go directly to the host filesystem—no overlay, no upperization.

- **Read-only passthrough**: All other paths outside the workspace. Reads access the host filesystem directly; writes are denied with `EROFS`.

- **Blacklisted paths**: Sensitive directories (`~/.ssh`, `~/.gnupg`, `~/.aws`) where all access is denied with `EACCES`.

Path policies are configured at session/branch creation time via `PathPolicyConfig`. See [AgentHarborFS-Core.md](AgentHarborFS-Core.md#path-categories-and-access-policies) for detailed semantics and FD forwarding interaction.

## Current Implementation Approach

AgentHarborFS implements **branch isolation through the branch directory model**, and can operate **as an overlay** atop a host workspace using the LowerFS provider. This approach provides:

- **Branch Directories**: Each branch is exposed as a distinct directory subtree (`/branches/<branch-id>/`)
- **Path-Based Resolution**: The adapter determines branch from path prefix, avoiding kernel cache pollution
- **Cross-Platform Consistency**: Same branch directory layout works across all supported platforms
- **Efficient Resource Usage**: Single mount point serves all branches; processes isolated via sandboxing
- **Kernel Cache Correctness**: Different branch paths have different inodes, eliminating VFS cache issues

## Functional Requirements

- **Pass-through read-only lower access:** Reads **must** be serviced from the lower layer until copy-up is required. Copy-up triggers upper creation, initializing metadata (mode, uid/gid, ACL/xattrs) from lower.
- **Backstore**:
  - **Creation:** core can create a ramdisk+FS (platform-specific helper) or attach to a host directory. Failure to provision falls back to in-memory upper.
  - **Snapshot/export:** if the backstore FS supports **native snapshots** (e.g., APFS/Btrfs/ZFS), the core can invoke them; otherwise, AgentHarborFS performs **selective file copy** for active upper entries at snapshot time.
- **Interpose/FD forwarding:** if enabled for a process, bulk I/O to handles obtained via AgentHarborFS **must not** traverse AgentHarborFS data callbacks; only control-plane ops (rename/unlink/metadata/snapshot) do.
- **Windows reparse fast-path (experimental):** may be used for open() when policy allows; handle-based rename/delete semantics risks are documented; disabled by default.

## Security and Access Control

On copy-up, initial **mode/owner/ACLs** are cloned from the lower entry. Policy can alter:

- `copyup.mode_strategy={clone|clone&umask|fixed}`
- `copyup.acl_strategy={clone|drop|map-basic}`
  Interpose mode inherits kernel enforcement for the returned OS handle; AgentHarborFS still validates path-level ops in the control plane.

### Metadata Initialization in Overlay Mode

- When an upper entry is created by **copy-up**, AgentHarborFS initializes:
  - `owner_uid`, `owner_gid`, `mode`, all timestamps, and selected xattrs **from the lower object** (subject to platform mapping), then applies the operation's requested changes (e.g., chmod target, utimens values).
- For **newly created** paths (no lower entry), initialize `owner_uid/gid` from the caller identity and `mode` from `(create_mode & ~umask)`.
- **Access checks** on unmodified paths use **lower metadata**. Once a metadata overlay (chmod/chown/utimens/xattr set) exists, checks consult the **upper metadata** even if data still passes through from lower.

### Platform Notes

- **Windows**: On copy-up, attempt to synthesize a Security Descriptor from lower (owner SID + DACL) or map to POSIX bits when `enable_windows_acl_compat=false`. Later changes via SetSecurity are stored in the upper entry and enforced by the adapter.

## Performance

### Performance Targets

| Scenario                        | Target                      | Notes                                 |
| ------------------------------- | --------------------------- | ------------------------------------- |
| **KBP (cache-warm sequential)** | ≥90% of direct host-FS      | Kernel cache serves most requests     |
| **Interpose mode data I/O**     | ≈native                     | Direct FD I/O bypasses adapter        |
| **Metadata operations**         | Within 10–20% overhead      | Context switch cost                   |
| **Snapshot (≤5k active files)** | ≤300ms native, ≤2s fallback | Depends on backstore snapshot support |

### I/O Mode Deep Dive

AgentHarborFS provides three data path modes with different performance characteristics and use cases. Understanding these modes is critical for achieving optimal performance.

#### 1. KBP (Kernel-Backstore Proxy) Mode

**What it is:** The default mode where the FUSE/FSKit/WinFsp adapter mediates all I/O, but uses hidden kernel file handles to the backstore for actual data operations.

**Data path:**

```
App → Kernel VFS → FUSE/FSKit → Adapter → read(backstore_handle) → Adapter → FUSE/FSKit → App
```

**Why it exists:** KBP's primary benefit is **memory efficiency**, not raw throughput:

1. **Memory management**: Without KBP, the adapter would need to hold all modified file contents in heap memory. With 10GB of modified files, that's 10GB of daemon memory. KBP stores data in the backstore filesystem, allowing the kernel's page cache to manage caching and eviction.

2. **Shared page cache**: When multiple processes read the same file via AgentHarborFS, the kernel caches the backstore file once. Without KBP, each FUSE response would copy data separately.

3. **Persistence**: a persistent store's content and metadata survive the hosting process; a restart reopens every snapshot and branch ([AgentHarborFS-Persistence.md](AgentHarborFS-Persistence.md)). Scratch backstores are not persistent.

4. **Native snapshots**: KBP on APFS/Btrfs/ZFS can use `clonefile()`/reflink for O(1) snapshots.

**Performance reality:** A naive KBP implementation involves **3 data copies** per read:

1. Kernel → Adapter buffer (FUSE callback delivers request)
2. Backstore file → Adapter buffer (adapter reads from backstore handle)
3. Adapter buffer → Kernel → App (FUSE response)

This is actually **slower** than pure in-memory storage (2 copies). The "≥90% of native" target assumes cache-warm workloads where the kernel page cache dominates.

#### 2. FUSE Splice Optimization (Linux) — Not Currently Implemented

**What it is:** Linux libfuse supports `splice()` to move data between kernel buffers without copying through user space. This is enabled via `write_buf`/`read_buf` handlers in the C libfuse API.

**How it works in libfuse (C):**

```c
// read_buf: Return FD instead of copying data
src->buf[0].flags = FUSE_BUF_IS_FD | FUSE_BUF_FD_SEEK;
src->buf[0].fd = backing_file_fd;
src->buf[0].pos = offset;
// Kernel splices directly from backing_file_fd to application

// write_buf: Splice from pipe to backing file
dst.buf[0].flags = FUSE_BUF_IS_FD | FUSE_BUF_FD_SEEK;
dst.buf[0].fd = backing_file_fd;
fuse_buf_copy(&dst, buf, FUSE_BUF_SPLICE_NONBLOCK);
```

**Data path with splice:**

```
App → Kernel → FUSE → Kernel pipe ←splice→ Backstore file
                              ↑
                    No user-space copy!
```

**Why AgentHarborFS doesn't use splice:**

The Rust `fuser` crate (v0.16) does **not** implement `write_buf`/`read_buf` methods. The `fuser::Filesystem` trait only provides traditional `read(&[u8])` and `write(&[u8])` methods that require data to pass through user-space buffers. This is a limitation of the Rust FUSE ecosystem, not a design choice.

To enable splice, one would need to:

1. Contribute `write_buf`/`read_buf` support to the upstream `fuser` crate, OR
2. Use raw libfuse C bindings via `libfuse-sys`, OR
3. Implement direct `/dev/fuse` handling with splice support

**Theoretical benefit:** Splice would reduce KBP from 3 copies to 2 kernel-to-kernel copies, potentially improving throughput by 20-50% for large I/O. However, **FUSE passthrough mode provides a much larger improvement** (25-40x) by completely removing the daemon from the data path, making splice optimization lower priority.

**Platform limitations:**

- Only available on Linux with kernel splice support
- Only activates for I/O larger than 4KB (single page)
- **Not available on FSKit or WinFsp** — these platforms have no equivalent mechanism

#### 3. FUSE Passthrough Mode (Linux 6.9+)

**What it is:** The kernel forwards read/write/mmap operations **directly** to the backing file, completely bypassing the FUSE daemon for data I/O. The daemon only handles metadata and control operations.

**Data path:**

```
App → Kernel VFS → Backing file (direct!)
         ↓
   FUSE daemon only sees: open, stat, rename, unlink, etc.
```

**How it works:**

1. During FUSE_INIT, daemon negotiates `FUSE_PASSTHROUGH` capability
2. Daemon registers backing files via `FUSE_DEV_IOC_BACKING_OPEN` ioctl
3. On file open, daemon includes `backing_id` and sets `FOPEN_PASSTHROUGH`
4. Kernel routes data I/O directly to backing file

**Requirements:**

- Linux kernel 6.9+
- `CAP_SYS_ADMIN` on the FUSE connection (for security reasons)
- `CONFIG_FUSE_PASSTHROUGH` enabled in kernel

**Performance:** Reports show improvements from 60-90MB/s to 2-2.5GB/s for streaming I/O—a 25-40x improvement.

**Implementation status:** AgentHarborFS FUSE adapter implements passthrough. Enable with `AGENTHARBORFS_FUSE_PASSTHROUGH=1` environment variable. The adapter:

- Negotiates `FUSE_PASSTHROUGH` capability at init
- Registers backing files when available
- Falls back to standard KBP when passthrough fails (permission denied, no backing path)
- Tracks passthrough metrics for monitoring

See `try_passthrough_open()` in `crates/agentharborfs-fuse-host/src/adapter.rs:1389`.

#### 4. Interpose Mode (FD Forwarding)

**What it is:** For selected processes, AgentHarborFS injects a syscall interposition shim (via `DYLD_INSERT_LIBRARIES` on macOS, `LD_PRELOAD` on Linux). The shim redirects filesystem calls to the AgentHarborFS daemon, which returns **real OS file descriptors** for data I/O.

**Data path:**

```
App calls open("/workspace/file.txt")
    ↓
Shim intercepts, sends request to daemon
    ↓
Daemon: creates/opens backstore file, sends FD via SCM_RIGHTS
    ↓
Shim: receives real FD, returns to app
    ↓
App calls read(fd, buf, size) → goes directly to kernel!
```

**Why it achieves native performance:**

- Path operations (open, stat, rename) go through daemon for overlay semantics
- Data operations (read, write, mmap) go directly to kernel on the forwarded FD
- The daemon is completely out of the data path

**Implementation:** See `crates/agentharborfs-interpose-shim/src/macos/mod.rs` for the macOS implementation.

### Performance Comparison Table

| Mode             | Data Copies | Daemon in Data Path | Memory Efficiency     | Requirements              | Status                             |
| ---------------- | ----------- | ------------------- | --------------------- | ------------------------- | ---------------------------------- |
| Pure in-memory   | 2           | Yes                 | Poor (holds all data) | None                      | Supported                          |
| KBP (current)    | 3           | Yes                 | Good                  | Backstore directory       | **Default**                        |
| KBP + Splice     | 2 (kernel)  | Orchestrates        | Good                  | Linux, libfuse C API      | Not implemented (fuser limitation) |
| FUSE Passthrough | 0 (direct)  | No                  | Good                  | Linux 6.9+, CAP_SYS_ADMIN | **Implemented**                    |
| Interpose Mode   | 0 (direct)  | No                  | Good                  | Process injection         | **Implemented**                    |

### When to Use Each Mode

| Use Case                   | Recommended Mode                                                                    | Rationale                                                                                                                                                                                                                                                                                                                                                   |
| -------------------------- | ----------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| CI/containers (Linux 6.9+) | KBP + Passthrough                                                                   | Best of both worlds                                                                                                                                                                                                                                                                                                                                         |
| macOS developer machines   | Interpose                                                                           | No kernel support for passthrough                                                                                                                                                                                                                                                                                                                           |
| Windows                    | **KBP via WinFsp — the transport that ships to end users** (+ experimental reparse) | Interpose limited and **not recommended**: materially higher per-syscall cost than WinFsp, and it exists as a measurement instrument (pricing `FsCore` with no transport in the data path) and parity vehicle rather than a product path. Passthrough unavailable. See [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md) § 1.1 |
| Large datasets (10GB+)     | KBP mandatory                                                                       | Memory efficiency                                                                                                                                                                                                                                                                                                                                           |
| Maximum throughput         | Interpose or Passthrough                                                            | Bypasses adapter                                                                                                                                                                                                                                                                                                                                            |
| Compatibility priority     | KBP                                                                                 | Works everywhere                                                                                                                                                                                                                                                                                                                                            |

## Limitations

- **FUSE splice (KBP optimization)**: The Rust `fuser` crate does not implement `write_buf`/`read_buf`, so splice-based zero-copy is unavailable. This is a Rust ecosystem limitation; the C libfuse library supports splice via these methods. The workaround is to use FUSE passthrough mode instead, which provides even better performance.
- **FSKit/WinFsp**: Do **not** support splice or passthrough; KBP always receives read/write callbacks. Performance depends heavily on adapter efficiency and kernel caching.
- **FUSE Passthrough**: Requires `CAP_SYS_ADMIN` and Linux 6.9+. Falls back to standard KBP when unavailable.
- **Interpose mode**: Requires ability to inject libraries (`DYLD_INSERT_LIBRARIES`, `LD_PRELOAD`). SIP-protected binaries on macOS and some hardened processes cannot be interposed.
- **Windows reparse open-redirect**: May expose **handle-based** rename/delete that bypasses overlay policy unless combined with interposition shim; disabled by default.

## Use Cases

- **Isolated Agent Execution**: Each AI agent runs in its own filesystem branch
- **Multi-Version Testing**: Test applications against different filesystem states
- **Development Sandboxes**: Create isolated development environments
- **Cross-Platform Consistency**: Uniform filesystem behavior across all supported platforms
- **Overlay over user workspaces**: Fast, zero-copy reads from the real workspace until a branch mutates a path.

## Files in This Directory

- [AgentHarborFS: Per-process FS mounts](AgentHarborFS-Per-process-FS-mounts.md): Detailed specification for per-process mount namespace simulation
- [AgentHarborFS: Snapshots and Branching](AgentHarborFS-Snapshots-and-Branching.md): Comprehensive specification for snapshot and branching functionality

Implementation Status: See [AgentHarborFS plan](../../milestones/AgentHarborFS/Adapter-Thinning.milestones.org) for current milestones, tasks, and success criteria.
