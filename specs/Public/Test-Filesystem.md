## Test Filesystem Architecture

### Purpose

Several test modes require special filesystem infrastructure beyond a normal directory:

- **CoW overlay mode** (AgentFS): The test source repository must reside inside an AgentFS mount point. The snapshot provider discovers its control endpoint by walking up the directory tree from the source looking for `.agentfs/control`. Without a mount, overlay mode is unavailable.

- **Snapshot mode** (ZFS/Btrfs): The test source repository must reside on a filesystem that supports native CoW snapshots. ZFS snapshots operate on datasets within a ZFS pool; Btrfs snapshots require the source to be on a Btrfs filesystem.

The remaining modes (`in_place`, `git_worktree`) work on any filesystem and require no special setup.

This document describes how the test filesystem is set up, discovered, and used on each platform.

### Platform Matrix

| Platform | Snapshot Backends | Overlay Provider | Mount Mechanism | Host Process | Discovery | Privileges |
|----------|------------------|-----------------|-----------------|-------------|-----------|------------|
| Linux | ZFS pool, Btrfs subvolume | AgentFS FUSE | `agentfs-fuse-host` via daemon | `ah-fs-snapshots-daemon` | Unix socket via `DaemonPaths::socket_path()` | sudo required |
| macOS | APFS image, FSKit volume | AgentFS Interpose/FUSE | interpose or FUSE via daemon | `ah-fs-snapshots-daemon` | Unix socket via `DaemonPaths::socket_path()` | sudo required |
| Windows | — | AgentFS WinFsp | `agentfs-winfsp-host.exe` | `agentfs-winfsp-host` | PID file + mount point check | no sudo |

### Concepts

**AgentFS mount point** — A directory (Linux/macOS) or drive letter (Windows) where AgentFS exposes its virtual filesystem. Contains `\branches\<branch-id>\` for CoW branches and `.agentfs\control` for the control endpoint. Tests create source repositories inside this mount so the provider can discover the control endpoint.

**Backing store** — Where AgentFS stores its internal data. Three options:
- `in-memory`: All data in RAM. Fast, lost on process exit.
- `hostfs`: Data in a regular directory on the host filesystem. Persists across restarts.
- `ramdisk`: Data on a RAM disk of configurable size. Fast, lost on unmount.

For test setup, `hostfs` with a worktree-local root is recommended so data persists across test runs but stays isolated per worktree.

**Snapshot backends** — Platform-native CoW filesystems (ZFS, Btrfs, APFS) that support point-in-time snapshots. These require dedicated filesystem setup (`just create-test-filesystems`) and are only available on their respective platforms.

### Linux Setup

1. **Create test filesystems** (`just create-test-filesystems`):
   - Creates a 2 GB ZFS backing file and pool (`AH_test_zfs`) with a test dataset
   - Creates a 2 GB Btrfs backing file, loop device, and mount with test subvolume
   - Delegates ZFS permissions to the invoking user

2. **Start daemon** (`just start-ah-fs-snapshots-daemon`):
   - Builds `ah-fs-snapshots-daemon`, `ah-fs-snapshots-daemonctl`, and `agentfs-fuse-host` (release mode)
   - Computes worktree-specific socket path via `daemonctl print-socket-path`
   - Launches daemon with `sudo` in background
   - Requests FUSE mount at `DaemonPaths::mount_point()` (default: `/run/user/<uid>/agentfs`)
   - Waits for `.agentfs/control` to appear at mount point

3. **Test detection** (`TestFilesystemCapabilities::detect()`):
   - Checks daemon socket existence → `daemon_available`
   - Checks `get_default_mount_point()/.agentfs/control` → `agentfs_mount`
   - `agentfs_mount.is_some()` → overlay mode available

### macOS Setup

1. **Create test filesystems** (`just create-test-filesystems`):
   - Creates APFS sparse image and attaches it
   - Creates FSKit backing image and mounts via `mount -F`

2. **Start daemon** (`just start-ah-fs-snapshots-daemon`):
   - Same daemon binary as Linux
   - On macOS, requests interpose mount (or FUSE mount) via `daemonctl`
   - Socket at `$HOME/Library/Caches/agent-harbor/run/agentfsd/ah-fs-snapshots-daemon`

3. **Test detection**: Same as Linux

### Windows Setup

1. **Create test filesystems** (`just create-test-filesystems`):
   - Verifies WinFsp driver is installed
   - Builds `agentfs-winfsp-host.exe`
   - Creates worktree-local backing directory at `<worktree>/tmp/agentfs-hostfs`
   - Writes config JSON with `spill_directory` pointing to the backing directory
   - Launches `agentfs-winfsp-host.exe T: --config <config.json>` in background
   - Waits for `T:\.agentfs\control` to appear

2. **No separate daemon step**: The WinFsp host IS the filesystem provider. It runs as a child process of the current shell — when the shell exits, the host dies and `T:` disappears. No `sudo` is needed.

3. **Test detection**:
   - Set `AGENTFS_FUSE_MOUNT_POINT=T:\` so `get_default_mount_point()` returns `T:\`
   - Detection checks `T:\.agentfs\control` → `agentfs_mount = Some(T:\)`
   - Overlay mode becomes available

### Worktree Isolation

#### Linux/macOS

When `AH_DEV_MODE=1` (set automatically by the nix dev shell), `DaemonPaths` includes a worktree-specific suffix derived from the git worktree root:

```
Format: {dirname}-{hash}
Example: release-management-583df8bb
```

Each worktree gets its own daemon socket and mount point, preventing conflicts when different worktrees contain incompatible daemon modifications. The daemon runs with `sudo` and the suffix is computed before privilege escalation (since the root user can't detect the git worktree context).

#### Windows

Isolation is achieved at the shell level. Each dev shell launches its own WinFsp host as a child process. The host mounts at `T:` (a fixed, well-known drive letter). Since each shell is tied to one worktree and owns its host process, `T:` is naturally isolated per-shell. The backing directory (`<worktree>/tmp/agentfs-hostfs`) is already per-worktree by construction.

### Environment Variables

| Variable | Purpose | Default |
|----------|---------|---------|
| `AGENTFS_FUSE_MOUNT_POINT` | Override mount point for AgentFS | Platform-specific via `DaemonPaths` |
| `AH_TEST_FILESYSTEM_ROOT` | Override test filesystem root (for ZFS/Btrfs tests) | ZFS mount point if available |
| `AH_FS_SNAPSHOTS_DAEMON_SOCKET` | Override daemon socket path | Computed via `DaemonPaths` |
| `AH_WIN_TEST_DRIVE` | Drive letter for WinFsp mount on Windows | `T:` |
| `AH_DEV_MODE` | Enable worktree-specific path isolation | `0` (set by nix dev shell) |

### Cleanup

- **Linux/macOS**: `just stop-ah-fs-snapshots-daemon` stops the daemon. `just cleanup-test-filesystems` destroys ZFS pools, unmounts Btrfs, detaches APFS images.
- **Windows**: `just cleanup-test-filesystems` kills the WinFsp host process via saved PID file. The `T:` mount disappears immediately.

### Related Specifications

- [FS-Snapshots-Overview](FS-Snapshots/FS-Snapshots-Overview.md) — Snapshot provider abstraction and provider matrix
- [AgentFS-WinFsp-Adapter](AgentFS/AgentFS-WinFsp-Adapter.md) — WinFsp operation mapping to AgentFS Core
- [Local-Sandboxing-on-Windows](Sandboxing/Local-Sandboxing-on-Windows.md) — Drive substitution for namespace isolation
