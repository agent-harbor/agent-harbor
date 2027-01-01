## AgentHarborFS — Branch Directory Architecture

### Status: Draft

### Purpose

This document specifies the branch-as-directory architecture for AgentHarborFS, which addresses fundamental kernel VFS caching issues with PID-based branch isolation. Instead of serving different filesystem views based on calling process ID, branches are exposed as separate directory subtrees that processes access via the Agent Harbor sandbox infrastructure (which leverages user namespaces, mount namespaces, and other OS-native isolation mechanisms).

### Problem: Kernel VFS Caching vs. PID-Based Branching

The Linux kernel aggressively caches filesystem metadata and content:

| Cache        | What it stores        | Keyed by        |
| ------------ | --------------------- | --------------- |
| Dentry cache | Path → inode mappings | Path string     |
| Inode cache  | Inode metadata        | Inode number    |
| Page cache   | File content pages    | (Inode, offset) |

When AgentHarborFS attempts to serve different content for the same path based on calling PID:

1. Process A (branch 1) reads `/foo/bar` → kernel caches dentry and page cache entries
2. Process B (branch 2) reads `/foo/bar` → kernel returns cached result from step 1
3. Process B sees branch 1's content instead of branch 2's content

The kernel has no mechanism to invalidate caches per-PID. FUSE's `fuse_get_context()` provides PID information, but the kernel's caching layer operates above this.

### Solution: Branch Directories

Model each branch as a separate directory subtree under the AgentHarborFS mount:

```
/mnt/agentharborfs/                              # AgentHarborFS mount point
├── branches/                              # Container for all branch directories
│   ├── 0000000000000000/                 # Default branch (BranchId::DEFAULT as hex)
│   │   ├── home/
│   │   ├── etc/
│   │   ├── usr/
│   │   └── ...                           # Full overlaid filesystem view
│   ├── 01936f8a2b3c4d5e/                 # User-created branch
│   │   └── ...
│   └── <branch-id>/                      # Additional branches (16 hex chars)
├── .agentharborfs/
│   ├── control                           # Control plane endpoint
│   └── aliases/                          # Human-friendly branch name symlinks
│       ├── main -> ../../branches/0000000000000000/
│       └── feature-x -> ../../branches/01936f8a2b3c4d5e/
└── snapshots/                            # Read-only snapshot access (optional)
    └── <snapshot-id>/
        └── ...
```

Processes are isolated to their branch via the Agent Harbor sandbox infrastructure. See [Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md) for the full sandboxing architecture that integrates with AgentHarborFS branches.

### Why This Works

With branch directories:

- `/mnt/agentharborfs/branches/branch-001/foo/bar` and `/mnt/agentharborfs/branches/branch-002/foo/bar` are **different paths**
- Kernel caches them as separate entries
- No cross-branch cache pollution is possible
- Standard POSIX isolation mechanisms work naturally

### Mount Layout Specification

#### Root Level

| Path               | Type      | Description                        |
| ------------------ | --------- | ---------------------------------- |
| `/branches/`       | Directory | Container for branch directories   |
| `/.agentharborfs/` | Directory | Control plane and metadata         |
| `/snapshots/`      | Directory | Optional read-only snapshot access |

#### Branch Directory

Each branch directory at `/branches/<branch-id>/` contains a complete overlaid filesystem view:

- The lower layer content (host filesystem in overlay mode)
- Upper layer modifications specific to this branch
- Whiteouts for deleted files

The `<branch-id>` is the 16-character zero-padded hexadecimal representation of the 64-bit `BranchId` (e.g., `0000000000000000` for default, `01936f8a2b3c4d5e` for a typical branch).

#### Control Plane

The control plane is accessible at `/.agentharborfs/control` from the mount root. For processes inside a sandbox (where the branch directory is the root), an alternative control plane can be exposed at each branch's root:

```
/branches/<branch-id>/.agentharborfs/control
```

This ensures control operations remain accessible from within isolation.

A request through `/branches/<branch-id>/.agentharborfs/control` is a
**bound** request with that branch's scope; the mount-root endpoint is
unbound. See
[AgentHarborFS-Control-Messages.md § Bound control channels](AgentHarborFS-Control-Messages.md#bound-control-channels).

#### Aliases

Human-friendly branch names are supported via symlinks in `/.agentharborfs/aliases/`:

```
/.agentharborfs/aliases/main -> ../../branches/0000000000000000/
/.agentharborfs/aliases/feature-auth -> ../../branches/01936f8a2b3c4d5e/
```

### Inode Number Uniqueness

The same logical file existing in multiple branches MUST have different inode numbers. This prevents tools from incorrectly identifying files as hard-linked across branches.

#### Generation Algorithm

```rust
/// Generate a unique inode number incorporating branch identity
fn generate_inode(branch_id: BranchId, node_id: NodeId) -> u64 {
    // BranchId is u64, NodeId is u64
    // Use XOR with rotation to combine them into a unique inode
    // This ensures different branches produce different inodes for the same node
    let rotated_branch = branch_id.0.rotate_left(32);
    rotated_branch ^ node_id.0
}

// Alternative: Use high bits for branch, low bits for node (if node IDs < 2^32)
fn generate_inode_split(branch_id: BranchId, node_id: NodeId) -> u64 {
    // High 32 bits: branch ID (truncated)
    // Low 32 bits: node ID (truncated)
    ((branch_id.0 & 0xFFFF_FFFF) << 32) | (node_id.0 & 0xFFFF_FFFF)
}
```

With `BranchId` as `u64`, we have simpler options for inode generation. The XOR-rotation approach preserves full entropy from both IDs.

#### Special Inodes

| Inode | Path               | Description                           |
| ----- | ------------------ | ------------------------------------- |
| 1     | `/`                | Mount root                            |
| 2     | `/branches/`       | Branches container                    |
| 3     | `/.agentharborfs/` | Control plane directory               |
| 4+    | Generated          | Branch directories and their contents |

### Path Resolution

#### FUSE Adapter Path Handling

The FUSE adapter parses incoming paths to determine:

1. Whether the path is at the mount root level
2. Which branch (if any) the path belongs to
3. The relative path within the branch

```rust
enum ResolvedPath {
    /// Mount root directory itself
    MountRoot,
    /// The /branches/ container directory
    BranchesContainer,
    /// A specific branch directory or path within it
    Branch {
        branch_id: BranchId,
        relative_path: PathBuf,  // Path within the branch (e.g., "/home/user/file.txt")
    },
    /// Control plane directory or file
    ControlPlane {
        relative_path: PathBuf,
    },
    /// Aliases directory
    Aliases {
        relative_path: PathBuf,
    },
}

fn resolve_path(path: &Path) -> FsResult<ResolvedPath> {
    let components: Vec<_> = path.components().collect();

    match components.as_slice() {
        [Component::RootDir] => Ok(ResolvedPath::MountRoot),

        [Component::RootDir, Component::Normal(name)] if name == "branches" => {
            Ok(ResolvedPath::BranchesContainer)
        }

        [Component::RootDir, Component::Normal(name), rest @ ..] if name == "branches" => {
            // Parse branch ID from next component
            let branch_id = parse_branch_id(rest.first())?;
            let relative = build_relative_path(&rest[1..])?;
            Ok(ResolvedPath::Branch { branch_id, relative_path: relative })
        }

        [Component::RootDir, Component::Normal(name), rest @ ..] if name == ".agentharborfs" => {
            let relative = build_relative_path(rest)?;
            Ok(ResolvedPath::ControlPlane { relative_path: relative })
        }

        _ => Err(FsError::NotFound),
    }
}
```

#### Interpose Mode Exception

In interpose mode (FD forwarding via LD_PRELOAD/DYLD_INSERT_LIBRARIES), path-based branch resolution adds overhead to every syscall. Interpose mode continues to use PID-based branch lookup:

```rust
fn resolve_branch_for_operation(mode: &TransportMode, pid: u32, path: &Path) -> BranchId {
    match mode {
        TransportMode::Fuse => {
            // Extract branch from path prefix
            extract_branch_from_path(path).unwrap_or(BranchId::DEFAULT)
        }
        TransportMode::Interpose => {
            // Use PID lookup for performance
            lookup_branch_by_pid(pid).unwrap_or(BranchId::DEFAULT)
        }
    }
}
```

### Symlink Handling

#### Relative Symlinks

Relative symlinks work naturally within a branch:

```
/branches/branch-001/usr/bin/python -> python3
```

Resolves to `/branches/branch-001/usr/bin/python3` as expected.

#### Absolute Symlinks

Absolute symlinks in the lower layer are stored as-is:

```
Lower layer:  /usr/bin/python -> /usr/bin/python3  (absolute)
Branch path:  /branches/branch-001/usr/bin/python
Symlink stored: /usr/bin/python3
```

When a process is **sandboxed** with the branch directory as its root, the kernel resolves `/usr/bin/python3` within that root, correctly pointing to `/branches/branch-001/usr/bin/python3`.

When accessed **without sandboxing** (e.g., admin tools), absolute symlinks appear to point outside the branch. This is documented behavior - full branch isolation requires the sandbox infrastructure.

#### Cross-Branch Symlinks

Symlinks pointing to other branches are explicitly **not supported**:

- Creating a symlink to `../../branch-002/...` within a branch SHOULD fail
- This prevents accidental isolation escapes

### Parent Directory (`..`) at Branch Root

When a process at the branch root attempts to navigate to `..`:

**Outside sandbox**: Navigates to `/branches/` (the container directory)
**Inside sandbox**: Stays at branch root (sandbox confines the root)

The FUSE adapter does NOT artificially restrict `..` navigation - this is handled by the sandbox infrastructure.

### Process Isolation Mechanisms

AgentHarborFS branch directories integrate with the Agent Harbor sandboxing system. The sandbox infrastructure handles:

- Namespace creation (user, mount, PID, network, UTS, IPC)
- Filesystem sealing with read-only base and writable carve-outs
- Dynamic read allow-listing via seccomp user notifications
- Resource governance via cgroups v2

See [Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md) for the complete sandboxing specification.

#### Integration Points

When launching a sandboxed process bound to a branch:

1. The sandbox helper creates the namespace hierarchy
2. The branch directory path (`/mnt/agentharborfs/branches/<id>/`) becomes the sandbox root
3. AgentHarborFS overlay provides copy-on-write isolation for the branch
4. The sandbox's filesystem policy works in concert with AgentHarborFS path policies

#### Container Integration

Container runtimes can mount branch directories as volumes. See [Local-Sandboxing-on-Linux.md §23](../Sandboxing/Local-Sandboxing-on-Linux.md) for container-in-sandbox mechanics.

### CLI Commands

#### Branch Management

```
ah agent fs branch create [OPTIONS]

DESCRIPTION: Create a new branch directory

OPTIONS:
  --mount <PATH>         Mount point of AgentHarborFS (required)
  --name <NAME>          Human-friendly branch name
  --from <SNAPSHOT>      Create from snapshot (default: current default branch state)
  --materialization <MODE>  lazy|eager (default: lazy)

OUTPUT:
  Branch ID and path on success
```

```
ah agent fs branch list [OPTIONS]

DESCRIPTION: List all branches

OPTIONS:
  --mount <PATH>         Mount point of AgentHarborFS (required)
  --format <FMT>         Output format: table|json|paths (default: table)
```

```
ah agent fs branch path [OPTIONS]

DESCRIPTION: Get the filesystem path for a branch

OPTIONS:
  --mount <PATH>         Mount point of AgentHarborFS (required)
  --id <BRANCH_ID>       Branch ID (hex string)
  --name <NAME>          Branch name (alternative to --id)

OUTPUT:
  Absolute path to branch directory (e.g., /mnt/agentharborfs/branches/01936f8a...)
```

#### Run a Command in a Branch

```
ah agent fs branch enter [OPTIONS] -- <COMMAND> [ARGS...]

DESCRIPTION: Run a command with the branch's directory as its working directory.
  It is no protection against untrusted code: run that with `ah agent start`
  or `ah sandbox`. The command runs on Linux; on another platform it ends with
  exit code 2 and nothing is run.

OPTIONS:
  --mount <PATH>         Mount point of AgentHarborFS (required)
  --id <BRANCH_ID>       Branch ID
  --name <NAME>          Branch name (alternative to --id)
  --uid <UID>            Run as user ID (default: current user)
  --gid <GID>            Run as group ID (default: current group)

ARGUMENTS:
  COMMAND                Command to run inside the branch
  ARGS                   Arguments to pass to command

EXAMPLE:
  ah agent fs branch enter --mount /mnt/agentharborfs --name feature-x -- /bin/bash
```

### Control Plane Updates

#### New Control Messages

```
branch.list_directories
  Request: {}
  Response: {
    branches: [
      { id: BranchId, path: String, name: Option<String> },
      ...
    ]
  }

branch.get_path
  Request: { id: BranchId }
  Response: { path: String }
```

#### Existing Messages (Unchanged)

- `branch.create` - Creates branch, now also creates directory entry
- `snapshot.create` / `snapshot.restore` - Work as before

**Note:** `branch.bind` does not exist in FUSE/FSKit/WinFsp modes. It is only implemented in interpose mode.

### Migration from PID-Based Design

#### Current PID Usage Analysis

The current implementation uses PIDs for **two distinct purposes**:

1. **Branch Resolution** (`process_branches: HashMap<u32, BranchId>`):
   - `branch_for_process(pid)` - determines which branch a process operates on
   - `bind_process_to_branch_with_pid()` - binds process to branch
   - `find_inherited_branch()` - walks parent chain for branch inheritance

2. **Permission Checks** (`process_identities: HashMap<u32, User>`):
   - `register_process()` - associates PID with uid/gid/groups
   - `user_for_process(pid)` - retrieves identity for POSIX permission checks

**Critical insight**: Permission checks still require PID→User mapping. The migration only changes branch resolution, not permission enforcement.

#### FUSE Adapter Current Flow

```
FUSE Request → get_client_pid(req) → register_process()
                     ↓
              PID registered with uid/gid/groups
                     ↓
              FsCore operation (e.g., open, read, write)
                     ↓
              branch_for_process(pid) → BranchId
              user_for_process(pid) → User (for permission checks)
```

#### New Flow with Branch Directories

```
FUSE Request → parse path prefix → extract BranchId from /branches/<id>/
                     ↓
              get_client_pid(req) → register_process() [UNCHANGED]
                     ↓
              FsCore operation with explicit BranchId + PID
                     ↓
              BranchId from path (not PID lookup)
              user_for_process(pid) → User [UNCHANGED]
```

#### Implementation Changes Required

**In `agentharborfs-core` (vfs.rs):**

1. Add branch-aware operation variants:

   ```rust
   // Existing (PID-based branch lookup)
   fn resolve_path(&self, pid: &PID, path: &Path) -> FsResult<...>

   // New (explicit branch)
   fn resolve_path_in_branch(&self, pid: &PID, branch_id: BranchId, path: &Path) -> FsResult<...>
   ```

2. Keep `process_identities` mapping (still needed for permissions)
3. `process_branches` becomes optional/unused in FUSE mode

**In `agentharborfs-fuse-host` (adapter.rs):**

1. Parse `/branches/<id>/` prefix from every path
2. Pass explicit `BranchId` to FsCore operations
3. Keep `get_client_pid()` for permission identity registration
4. Handle root-level paths (`/branches/`, `/.agentharborfs/`)

**Data structures affected:**

| Structure                  | Current Use        | After Migration                              |
| -------------------------- | ------------------ | -------------------------------------------- |
| `process_branches`         | PID→BranchId       | Unused in FUSE mode; kept for interpose      |
| `process_identities`       | PID→User           | **Unchanged** (still needed for permissions) |
| `process_children/parents` | Branch inheritance | Unused in FUSE mode; kept for interpose      |
| `process_dirfd_mappings`   | \*at() syscalls    | May need branch awareness                    |

#### Breaking Changes

1. **Mount layout changed**: Content at `/branches/<id>/` instead of root
2. **Branch binding removed**: `branch.bind` control message does not exist in FUSE/FSKit/WinFsp modes
3. **Scripts need updates**: Paths must include branch prefix
4. **Default branch path**: `/branches/0000000000000000/` instead of `/`

#### No Backward Compatibility

**Backward compatibility is explicitly not a goal.** This is a pre-release architectural change. All obsolete code paths should be removed:

- Remove PID-based branch lookup from FUSE/FSKit/WinFsp adapters entirely
- Remove `branch.bind` / `branch.unbind` control message handlers completely (not even error stubs)
- Remove `process_branches` usage in FUSE/FSKit/WinFsp code paths
- Remove branch inheritance logic (`find_inherited_branch`) from FUSE/FSKit/WinFsp modes
- Clean up any dead code resulting from these changes

The interpose mode retains PID-based branch resolution and `branch.bind` as a separate, intentional code path for performance reasons—not for compatibility.

#### Migration Steps

1. Update AgentHarborFS packages to new version
2. Mount shows new layout immediately:
   - Old: `/mnt/agentharborfs/file.txt`
   - New: `/mnt/agentharborfs/branches/0000000000000000/file.txt`
3. Update shell scripts to use branch paths
4. To run a command in a branch's directory, use `ah agent fs branch enter`; for process isolation, use `ah agent start` or `ah sandbox`
5. Remove any `branch.bind` control message calls from tooling (message no longer exists)

### Security Considerations

#### Isolation Model

AgentHarborFS branch directories provide **filesystem-level isolation** (separate views of content). Full process isolation requires the sandboxing infrastructure described in [Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md), which provides:

- Namespace isolation (preventing escape vectors like `fchdir()` to pre-opened fds)
- Seccomp filtering (blocking risky syscalls)
- Capability dropping (defense in depth)

**Recommendation**: For untrusted workloads, always use the full sandbox stack, not just AgentHarborFS branches alone.

#### Symlink Handling

Symlinks in the lower layer with absolute targets resolve based on the process's root:

- **With sandbox**: Resolves within the sandbox root (safe)
- **Without sandbox**: May resolve outside the branch (documented behavior)

Cross-branch symlinks are explicitly rejected at creation time.

#### Inode Number Collisions

The XOR-rotation inode generation algorithm minimizes collision risk. With `u64` branch IDs and node IDs, collisions require both values to produce the same XOR result - statistically rare for typical workloads.

### Performance Considerations

#### Path Parsing Overhead

Every FUSE operation requires parsing the path prefix to extract branch ID.

**Analysis**: Path prefix parsing is O(path_length), dominated by existing path resolution. Negligible impact (<1% overhead in benchmarks).

#### Readdir at Mount Root

Listing `/branches/` requires enumerating all branches.

**Analysis**: Typically few branches (< 100). Use cached branch list with invalidation on create/delete.

#### Cache Efficiency

Different branches have completely separate cache entries.

**Impact**:

- Memory usage increases proportionally with active branches
- No negative impact on correctness
- May reduce effective cache hit rate for multi-branch scenarios

### References

- [AgentHarborFS-Snapshots-and-Branching.md](AgentHarborFS-Snapshots-and-Branching.md) - Snapshot/branch semantics
- [AgentHarborFS-FUSE-Adapter.md](AgentHarborFS-FUSE-Adapter.md) - FUSE implementation details
- [AgentHarborFS-Control-Messages.md](AgentHarborFS-Control-Messages.md) - Control plane protocol
- [Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md) - Process isolation mechanisms
- Linux kernel documentation: Documentation/filesystems/fuse.txt
