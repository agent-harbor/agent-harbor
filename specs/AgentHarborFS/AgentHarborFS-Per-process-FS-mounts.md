# Per-Process Filesystem Isolation via Branch Directories

## Overview and Motivation

AgentHarborFS gives every launched process a **per-process view of the filesystem**: each branch is a complete overlaid filesystem, and a worldview-swap mechanism at process-launch time makes the process see one specific branch as its root. Different processes can therefore operate on different versions of the filesystem concurrently without interfering with each other's view.

The same two-piece abstraction (overlay + worldview-swap) applies on every supported OS — the **mechanisms** differ but the conceptual model and CLI surface do not. See [AgentHarborFS.md § Conceptual Model](AgentHarborFS.md) for the cross-platform table; this document covers the per-platform mechanism details (user namespaces on Linux, `chroot(2)` on macOS, `subst` / `DefineDosDevice` on Windows).

Linux happens to provide the worldview-swap primitive natively via **mount namespaces**[\[1\]](https://man7.org/linux/man-pages/man7/mount_namespaces.7.html); macOS and Windows do not, so agent-harbor uses each OS's nearest equivalent. The result is a uniform agent-harbor surface (REST endpoints, sandbox launchers) regardless of host.

> **Related Specifications:**
>
> - [AgentHarborFS.md](AgentHarborFS.md) — High-level overview, conceptual model table, I/O modes, materialization modes, performance targets
> - [AgentHarborFS-Core.md](AgentHarborFS-Core.md) — Rust API, configuration structures, path policies
> - [Branch-Directory-Architecture.md](Branch-Directory-Architecture.md) — Complete technical specification for branch directories
> - [Auto-Daemonization.md](../Auto-Daemonization.md) — How the user-mode filesystem host (FUSE/FSKit/WinFsp) is launched on demand by the unified daemon

## Branch Directory Architecture

AgentHarborFS implements per-process isolation through **branch directories** rather than PID-based lookup:

```
/mnt/agentharborfs/
├── branches/
│   ├── 0000000000000000/     # Default branch (BranchId as 16 hex chars)
│   │   └── <overlaid filesystem view>
│   ├── 01936f8a2b3c4d5e/     # User-created branch
│   │   └── <overlaid filesystem view>
│   └── .../
└── .agentharborfs/
    └── control               # Control plane endpoint
```

### Why Branch Directories (Not PID-Based Lookup)

The branch directory model solves **Linux kernel VFS caching issues** that occur with PID-based branching:

1. **Kernel caches ignore PID**: The dentry cache, page cache, and inode cache are all keyed by path/inode, not by calling process. If two processes access `/mnt/agentharborfs/foo.txt` and the FUSE adapter returns different content based on PID, the kernel may serve stale cached data.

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

AgentHarborFS provides an in-memory overlay on top of the native filesystem. For detailed semantics, see:

- **Copy-on-write behavior**: [AgentHarborFS.md § Copy-up Triggers & Whiteouts](AgentHarborFS.md)
- **Materialization modes** (Lazy/Eager): [AgentHarborFS.md § Overlay Materialization Modes](AgentHarborFS.md)
- **Branch isolation guarantees**: [AgentHarborFS.md § Branch Isolation Guarantees](AgentHarborFS.md)
- **Upper/lower layer configuration**: [AgentHarborFS-Core.md § OverlayConfig](AgentHarborFS-Core.md)

Key point for this document: The overlay's initial state mirrors the real filesystem's content. With branch directories, each branch at `/mnt/agentharborfs/branches/<branch-id>/` provides a complete overlaid view of the baseline filesystem.

## Process Isolation via Sandboxing

Rather than the FS recording PID-to-branch mappings, process isolation is achieved by launching processes within a **sandbox** that confines them to a specific branch directory.

### Enter Branch Operation

The `ah agent fs branch enter` command:

1. Validates the target branch exists
2. Executes the specified command with `/mnt/agentharborfs/branches/<branch-id>/` as its working directory

Relative paths name the branch's files; an absolute path is not looked up below that directory. It is no protection against untrusted code: run that with `ah agent start` or `ah sandbox`. The command runs on Linux; on another platform it ends with exit code 2 and nothing is run.

### Branch Lifecycle

- **Create**: `ah agent fs branch create --from-snapshot <id>` — atomic, O(1) for Lazy mode
- **Enter**: `ah agent fs branch enter <branch-id> -- <command>` — runs a command in the branch's directory
- **List**: `ah agent fs branch list` — enumerate branches with metadata
- **Delete**: Reclaims resources; disallowed while processes are using the branch

See [AgentHarborFS-CLI.md](AgentHarborFS-CLI.md) for complete CLI documentation.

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

The AgentHarborFS FSKit adapter exposes branches as directories that can serve as sandbox roots. See [Local-Sandboxing-on-macOS.md](../Sandboxing/Local-Sandboxing-on-macOS.md) for implementation details.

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

#### Drive-Shaped Branch Layout (per-process device map)

The implementation today uses the **per-process DOS device map** mechanism
(`NtSetInformationProcess(ProcessDeviceMap)`) to redirect the workspace's
original drive letter inside the launched sandbox child, so the child
sees its CWD at the **same path it had outside the sandbox** while every
I/O routes through the AgentHarborFS overlay.

Each branch records its workspace's drive-relative POSIX prefix at
creation time (e.g. `D:\ah\dev\agent-harbor` → `/ah/dev/agent-harbor`).
The WinFsp host uses this prefix to expose the branch contents at
their drive-shaped path:

| `<mount>` path                                         | Resolves to (in branch VFS)             |
| ------------------------------------------------------ | --------------------------------------- |
| `<mount>\branches\<id>\`                               | Ghost directory: lists `[ah]`           |
| `<mount>\branches\<id>\ah\`                            | Ghost directory: lists `[dev]`          |
| `<mount>\branches\<id>\ah\dev\`                        | Ghost directory: lists `[agent-harbor]` |
| `<mount>\branches\<id>\ah\dev\agent-harbor\`           | Workspace root (real overlay)           |
| `<mount>\branches\<id>\ah\dev\agent-harbor\Cargo.toml` | Workspace file                          |

The sandbox launcher then installs a per-process device map that
redirects the workspace's drive letter to the branch root in NT-object
form (e.g. `D:` → `\??\<mount>\branches\<id>`), and sets the child's
CWD to `D:\ah\dev\agent-harbor`. The chain:

```
Child opens   D:\ah\dev\agent-harbor\Cargo.toml
   │
   ├── per-process device map     D: → \??\<mount>\branches\<id>
   ├── NTFS / WinFsp path         <mount>\branches\<id>\ah\dev\agent-harbor\Cargo.toml
   ├── resolve_winfsp_path        prefix walk → BranchPath(id, /Cargo.toml)
   └── AgentHarborFS overlay            branch's CoW view of Cargo.toml
```

Each branch carries its OWN prefix, so a single shared WinFsp host
process can serve overlays for many different workspaces concurrently
without the per-host-prefix limitation that an earlier design hit.

Off the prefix chain, a path under `<mount>\branches\<id>\` is the host
object at the same drive-relative path on the **workspace's** drive,
passed through under the branch's path policy
(`Local-Sandboxing-on-Windows.md` § 5.2). A session whose policy roots
(`--mount-rw`, `--overlay`, `--blacklist`) are on other drives has those
drives redirected as well, each to the branch's view of that drive:

| `<mount>` path                            | Resolves to                                     |
| ----------------------------------------- | ----------------------------------------------- |
| `<mount>\branches\<id>@C\`                | `C:\`, passed through under the branch's policy |
| `<mount>\branches\<id>@C\Windows\…\x.dll` | `C:\Windows\…\x.dll`, read-only passthrough     |

The launcher points `C:` at `<mount>\branches\<id>@C`, never at the
branch root: the branch root passes through to the workspace's drive,
so `C:\Windows\System32\…` would become `D:\Windows\System32\…` and no
process could start (the defect before 2026-10-03). `@` cannot occur in
a branch id, so the two kinds of names never collide; a view of the
workspace's own drive, or of a branch that does not exist, resolves to
nothing. The name is composed and parsed by
`agentharborfs_core::config::other_drive_view_name` /
`parse_other_drive_view_name`.

##### The device map must be bound per process, not per sandbox

`NtSetInformationProcess(ProcessDeviceMap)` binds the map to **exactly one
process and is not inherited by its children** — _"This is only used when the
lookup is occurring within the same process, no other process on the system
see the new DosDevices map"_
([Project Zero, "Windows Drivers are True'ly Tricky"](https://projectzero.google/2015/10/windows-drivers-are-truely-tricky.html);
reproduced on Windows 11 26200).

This matters more in WinFsp mode than anywhere else, because here the device
map **is** the isolation mechanism: the kernel routes I/O through the WinFsp
overlay only for paths that resolve through the redirected drive letter. A
sandbox that binds only the process it launches gives that redirection to the
shell and to nothing the shell runs — so every compiler, linker and `git`
invocation in the workload resolves `D:\…` to the real host volume and reads
and writes the workspace directly. That is an isolation failure, not a
degradation.

Coverage is obtained by having every process in the sandbox bind the map to
itself:

1. the launcher publishes the private directory's **absolute** NT object path
   (`\Sessions\0\DosDevices\<logon-id>\ah-sandbox-<session-id>`) in
   `AGENTHARBORFS_DEVICE_MAP_DIRECTORY`. It must be the absolute path, not the
   `\??\…` form: `\??` is rewritten by the object manager against the
   _reader's_ device map, so a `\??\…` name does not resolve in a process that
   is already bound;
2. the AgentHarborFS interpose shim — injected in WinFsp mode as well as in
   interpose mode, and propagated by Detours into every descendant — opens
   that directory with `DIRECTORY_TRAVERSE` and binds it to itself from its
   DLL entry point, i.e. before any of the new process's own code runs.

Binding from the DLL entry point is what makes this race-free. Re-binding from
outside — on a job-object new-process notification, say — cannot be: by the
time an external watcher learns a process exists, it has already resolved
paths.

The NT primitive is `crates/ah-win-device-map`
(`bind_current_process_to_device_map`), whose module documentation carries the
measurements, including why the private directory must not have a shadow
directory. Regression coverage lives in
`crates/ah-sandbox-windows/tests/device_map_lifetime.rs`:
`per_process_device_map_does_not_reach_descendants_without_a_rebind` pins the
OS behaviour the design rests on,
`descendants_see_the_redirected_drive_after_rebinding` proves three process
levels deep coverage, and
`interpose_shim_binds_the_device_map_in_its_dll_entry_point` pins the shim's
half of the contract.

The branch creation API surface: `Request::branch_create_with_prefix`
on the control protocol; `FsCore::branch_create_from_snapshot_with_prefix`
on the core; `WinFspOverlayDeviceMap` + `run_in_job_object_with_dlls_and_winfsp_overlay`
on the sandbox launcher.

## Workflow Example

```bash
# 1. Create a branch from a clean snapshot
ah agent fs branch create --name "feature-x" --from-snapshot clean
# Returns: branch_id = 01936f8a2b3c4d5e

# 2. Run a shell in the branch's directory
ah agent fs branch enter 01936f8a2b3c4d5e -- /bin/bash
# Its working directory is /mnt/agentharborfs/branches/01936f8a2b3c4d5e/

# 3. Inside the shell, relative paths name the branch's files:
ls .                             # Shows branch content
echo "test" > workspace/file.txt # Writes to branch overlay
cat etc/passwd                   # Reads from lower layer (if Lazy mode)

# 4. Changes are branch-isolated:
# - Other processes in different branches cannot see file.txt
# - Writes below that directory leave the real filesystem unchanged (they go to the overlay upper layer)
# - With Eager mode, even etc/passwd would be branch-specific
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

| Platform | Branch Create | Branch as root                      | Notes                                          |
| -------- | ------------- | ----------------------------------- | ---------------------------------------------- |
| Linux    | User          | User                                | User namespaces enable unprivileged sandboxing |
| macOS    | User          | Root (chroot) or User (App Sandbox) | chroot requires root                           |
| Windows  | Admin         | Varies                              | Drive letter mapping requires elevation        |

## Implementation Status

See [Branch-Directory-Architecture.plan.org](../../milestones/AgentHarborFS/Branch-Directory-Architecture.plan.org) for implementation progress tracking.

## References

- [\[1\]](https://man7.org/linux/man-pages/man7/mount_namespaces.7.html) mount_namespaces(7) - Linux manual page
- [OverlayFS documentation](https://docs.kernel.org/filesystems/overlayfs.html)
- [WinFsp documentation](https://winfsp.dev/doc/)
- [Apple sandbox-exec](https://reverse.put.as/wp-content/uploads/2011/09/Apple-Sandbox-Guide-v1.0.pdf)
