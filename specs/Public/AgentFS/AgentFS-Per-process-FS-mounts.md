# Per-Process Filesystem Isolation via Branch Directories

## Overview and Motivation

AgentFS gives every launched process a **per-process view of the filesystem**: each branch is a complete overlaid filesystem, and a worldview-swap mechanism at process-launch time makes the process see one specific branch as its root. Different processes can therefore operate on different versions of the filesystem concurrently without interfering with each other's view.

The same two-piece abstraction (overlay + worldview-swap) applies on every supported OS — the **mechanisms** differ but the conceptual model and CLI surface do not. See [AgentFS.md § Conceptual Model](AgentFS.md) for the cross-platform table; this document covers the per-platform mechanism details (user namespaces on Linux, `chroot(2)` on macOS, `subst` / `DefineDosDevice` on Windows).

Linux happens to provide the worldview-swap primitive natively via **mount namespaces**[\[1\]](https://man7.org/linux/man-pages/man7/mount_namespaces.7.html); macOS and Windows do not, so agent-harbor uses each OS's nearest equivalent. The result is a uniform agent-harbor surface (`ah agent fs branch enter`, REST endpoints, sandbox launchers) regardless of host.

> **Related Specifications:**
>
> - [AgentFS.md](AgentFS.md) — High-level overview, conceptual model table, I/O modes, materialization modes, performance targets
> - [AgentFS-Core.md](AgentFS-Core.md) — Rust API, configuration structures, path policies
> - [Branch-Directory-Architecture.md](Branch-Directory-Architecture.md) — Complete technical specification for branch directories
> - [Auto-Daemonization.md](../Auto-Daemonization.md) — How the user-mode filesystem host (FUSE/FSKit/WinFsp) is launched on demand by the unified daemon

## Branch Directory Architecture

AgentFS implements per-process isolation through **branch directories** rather than PID-based lookup:

```
/mnt/agentfs/
├── branches/
│   ├── 0000000000000000/     # Default branch (BranchId as 16 hex chars)
│   │   └── <overlaid filesystem view>
│   ├── 01936f8a2b3c4d5e/     # User-created branch
│   │   └── <overlaid filesystem view>
│   └── .../
└── .agentfs/
    └── control               # Control plane endpoint
```

### Why Branch Directories (Not PID-Based Lookup)

The branch directory model solves **Linux kernel VFS caching issues** that occur with PID-based branching:

1. **Kernel caches ignore PID**: The dentry cache, page cache, and inode cache are all keyed by path/inode, not by calling process. If two processes access `/mnt/agentfs/foo.txt` and the FUSE adapter returns different content based on PID, the kernel may serve stale cached data.

2. **Path-prefix resolution**: With branch directories, different branches have genuinely different paths (`/branches/aaa.../foo` vs `/branches/bbb.../foo`), so kernel caching works correctly.

3. **Inode uniqueness**: Each branch generates distinct inodes, preventing cross-branch cache pollution.

See [Branch-Directory-Architecture.md](Branch-Directory-Architecture.md) for the complete technical specification including inode generation algorithms and path resolution details.

### Path-Prefix Branch Resolution

The FUSE/FSKit/WinFsp adapter determines the branch from the path prefix rather than looking up the calling process's PID:

1. Parse incoming path: `/branches/<branch-id>/path/to/file`
2. Extract `BranchId` from the 16-character hex prefix
3. Call `FsCore::*_in_branch(branch_id, stripped_path, ...)` variants
4. Return result with branch-specific inode

## Overlay Semantics

AgentFS provides an in-memory overlay on top of the native filesystem. For detailed semantics, see:

- **Copy-on-write behavior**: [AgentFS.md § Copy-up Triggers & Whiteouts](AgentFS.md)
- **Materialization modes** (Lazy/Eager/CloneEager): [AgentFS.md § Overlay Materialization Modes](AgentFS.md)
- **Branch isolation guarantees**: [AgentFS.md § Branch Isolation Guarantees](AgentFS.md)
- **Upper/lower layer configuration**: [AgentFS-Core.md § OverlayConfig](AgentFS-Core.md)

Key point for this document: The overlay's initial state mirrors the real filesystem's content. With branch directories, each branch at `/mnt/agentfs/branches/<branch-id>/` provides a complete overlaid view of the baseline filesystem.

## Process Isolation via Sandboxing

Rather than the FS recording PID-to-branch mappings, process isolation is achieved by launching processes within a **sandbox** that confines them to a specific branch directory.

### Enter Branch Operation

The `ah agent fs branch enter` command:

1. Validates the target branch exists
2. Invokes the platform's sandbox infrastructure
3. Configures the sandbox to see `/mnt/agentfs/branches/<branch-id>/` as its root
4. Executes the specified command within that sandbox

From the sandboxed process's perspective, it sees only its branch's content as the root filesystem. The sandbox prevents access to other branches or the mount structure itself.

### Branch Lifecycle

- **Create**: `ah agent fs branch create --from-snapshot <id>` — atomic, O(1) for Lazy mode
- **Enter**: `ah agent fs branch enter <branch-id> -- <command>` — launches sandboxed process
- **List**: `ah agent fs branch list` — enumerate branches with metadata
- **Delete**: Reclaims resources; disallowed while processes are using the branch

See [AgentFS-CLI.md](AgentFS-CLI.md) for complete CLI documentation.

## Platform Integration

This section details **platform-specific isolation mechanisms** — the unique value of this document.

### Linux

Linux provides native isolation primitives that the Agent Harbor sandbox infrastructure leverages:

- **User namespaces**: Unprivileged isolation without root
- **Mount namespaces**: Private mount tree per process
- **Bind mounts**: Branch directory mounted as process root
- **Seccomp filtering**: Restrict system calls

See [Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md) for complete details on:

- User namespace setup for unprivileged isolation
- Mount namespace configuration with read-only sealing
- Writable carve-outs for branch directories
- Capability management

**Alternative approach**: Launch a process with `unshare -m`, then mount the FUSE filesystem with a specific branch as root within that namespace. This yields true per-namespace mount isolation but is less portable.

### macOS

macOS does not have mount namespaces. Process isolation options:

| Mechanism        | Privileges    | Isolation Strength | Notes                                                      |
| ---------------- | ------------- | ------------------ | ---------------------------------------------------------- |
| **chroot**       | Root required | Medium             | Confines process to branch directory; escapable by root    |
| **App Sandbox**  | None          | Strong             | System-managed via container profiles; limited flexibility |
| **sandbox-exec** | None          | Medium             | Profile-based; deprecated but still functional             |

The AgentFS FSKit adapter exposes branches as directories that can serve as sandbox roots. See [Local-Sandboxing-on-macOS.md](../Sandboxing/Local-Sandboxing-on-macOS.md) for implementation details.

### Windows

Windows does not have mount namespaces. Process isolation options:

| Mechanism                | Privileges | Isolation Strength | Notes                                                  |
| ------------------------ | ---------- | ------------------ | ------------------------------------------------------ |
| **Drive letter mapping** | Admin      | Weak               | Mount each branch as separate drive (e.g., `S:`, `T:`) |
| **Windows Containers**   | Admin      | Strong             | Full container isolation with branch as volume         |
| **Junction points**      | User       | Weak               | NTFS junctions redirect paths; no true isolation       |
| **AppContainer**         | User       | Medium             | UWP-style sandboxing; limited FS access                |

The WinFsp adapter can expose branches as:

- Subdirectories under a single mount: `X:\branches\<id>\`
- Separate drive letters per branch (stronger isolation)
- Volume mount points for container integration

## Workflow Example

```bash
# 1. Create a branch from a clean snapshot
ah agent fs branch create --name "feature-x" --from-snapshot clean
# Returns: branch_id = 01936f8a2b3c4d5e

# 2. Launch process in the branch (sandboxed)
ah agent fs branch enter 01936f8a2b3c4d5e -- /bin/bash
# Process is now sandboxed with /mnt/agentfs/branches/01936f8a2b3c4d5e/ as root

# 3. Inside the sandboxed shell:
ls /                              # Shows branch content, not real root
echo "test" > /workspace/file.txt # Writes to branch overlay
cat /etc/passwd                   # Reads from lower layer (if Lazy mode)

# 4. Changes are branch-isolated:
# - Other processes in different branches cannot see file.txt
# - The real filesystem is unchanged (writes go to overlay upper layer)
# - With Eager mode, even /etc/passwd would be branch-specific
```

## Security Considerations

### Sandbox Escape Vectors

| Vector            | Risk   | Mitigation                                          |
| ----------------- | ------ | --------------------------------------------------- |
| Symlink following | High   | Sandbox restricts symlink resolution to branch root |
| `/proc` access    | Medium | Mount private `/proc` or restrict access            |
| Device files      | High   | Don't expose `/dev` or use devpts                   |
| Hardlinks         | Medium | Prevent hardlinks across branch boundaries          |
| `ptrace`          | High   | Seccomp filter or disable ptrace capability         |

### Privilege Requirements

| Platform | Branch Create | Branch Enter                        | Notes                                          |
| -------- | ------------- | ----------------------------------- | ---------------------------------------------- |
| Linux    | User          | User                                | User namespaces enable unprivileged sandboxing |
| macOS    | User          | Root (chroot) or User (App Sandbox) | chroot requires root                           |
| Windows  | Admin         | Varies                              | Drive letter mapping requires elevation        |

## Implementation Status

See [Branch-Directory-Architecture.plan.org](Branch-Directory-Architecture.plan.org) for implementation progress tracking.

## References

- [\[1\]](https://man7.org/linux/man-pages/man7/mount_namespaces.7.html) mount_namespaces(7) - Linux manual page
- [OverlayFS documentation](https://docs.kernel.org/filesystems/overlayfs.html)
- [WinFsp documentation](https://winfsp.dev/doc/)
- [Apple sandbox-exec](https://reverse.put.as/wp-content/uploads/2011/09/Apple-Sandbox-Guide-v1.0.pdf)
