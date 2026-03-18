# Test Filesystem Architecture

## Purpose

Agent Harbor tests exercise multiple working-copy modes (`in_place`,
`git_worktree`, `cow_overlay`) and multiple snapshot backends (ZFS, Btrfs,
AgentFS). Several of these require filesystem-level infrastructure that does not
exist on a stock developer machine:

- **CoW snapshot backends** (ZFS, Btrfs, APFS) need dedicated pools, images, or
  subvolumes created ahead of time.
- **Overlay mode** (AgentFS) requires the test source directory to reside
  *inside* an AgentFS mount point. The AgentFS snapshot provider discovers its
  control endpoint by probing upward from the source path looking for
  `.agentfs/control`. Without a mount, overlay mode is unavailable.

The remaining modes (`in_place`, `git_worktree`) work on any filesystem and
require no special setup.

This document describes how the test filesystem is set up, discovered, and used
on each platform.

## Platform Matrix

| Platform | Snapshot Backends | Overlay Provider | Mount Mechanism | Daemon / Host | Discovery |
|----------|-------------------|------------------|-----------------|---------------|-----------|
| Linux | ZFS pool, Btrfs subvolume | AgentFS FUSE | `agentfs-fuse-host` via daemon | `ah-fs-snapshots-daemon` (sudo) | Unix socket at `DaemonPaths::socket_path()` |
| macOS | APFS image, FSKit volume | AgentFS Interpose / FUSE | interpose or FUSE via daemon | `ah-fs-snapshots-daemon` (sudo) | Unix socket at `DaemonPaths::socket_path()` |
| Windows | -- | AgentFS WinFsp | `agentfs-winfsp-host.exe` | `agentfs-winfsp-host` (no sudo) | PID file + mount point at `DaemonPaths::mount_point()` |

## Concepts

**AgentFS mount point** -- A directory (Linux/macOS) or drive letter (Windows)
where AgentFS exposes its virtual filesystem. Contains
`\branches\<branch-id>\` for CoW branches and `.agentfs\control` for the
control endpoint. Tests create source repositories inside this mount so the
provider can discover the control endpoint.

**Backing store** -- Where AgentFS stores its internal data. Three options:

| Mode | Description | Persistence | Use Case |
|------|-------------|-------------|----------|
| `in-memory` | All data in RAM | Lost on process exit | Default; fastest for CI |
| `hostfs` | Data in a regular directory on the host filesystem | Persists across restarts | Dev workflow; current default for Windows test setup |
| `ramdisk` | Data on a RAM disk of configurable size | Lost on unmount | Fast with configurable size cap |

For test setup, `hostfs` with a worktree-local root is recommended so data
persists across test runs but stays isolated per worktree. The Windows test
config uses `hostfs` with a 512 MB in-memory cap (`max_bytes_in_memory`); files
exceeding the cap spill to the `spill_directory` on disk.

**Snapshot backends** -- Platform-native CoW filesystems (ZFS, Btrfs, APFS) that
support point-in-time snapshots. These require dedicated filesystem setup
(`just create-test-filesystems`) and are only available on their respective
platforms.

## Worktree Isolation

### Linux / macOS

When `AH_DEV_MODE=1` (set automatically by the nix dev shell), `DaemonPaths`
appends a worktree-specific suffix derived from the git worktree root path:

```
Format:  {dirname}-{hash}
Example: release-management-583df8bb
```

The suffix is computed by `workspace_identifier()` (Rust) and
`ah_workspace_identifier()` (shell), which hash the worktree path with `cksum`
and take the first 8 hex characters.

Each worktree gets its own:

- **Daemon socket** -- e.g.
  `/run/user/1000/agentfsd/main-583df8bb/ah-fs-snapshots-daemon`
- **FUSE mount point** -- e.g.
  `/run/user/1000/agentfs-main-583df8bb`

This prevents conflicts when different worktrees contain incompatible daemon
modifications. The daemon runs with `sudo` and the suffix is computed before
privilege escalation (since the root user cannot detect the git worktree
context).

### Windows

Isolation is achieved at the shell level. Each dev shell (`scripts/env.ps1` +
MSYS bash) launches its own WinFsp host as a child process mounted at `T:` (the
well-known test drive letter, overridable via `AH_WIN_TEST_DRIVE`). Because the
host is a child of the shell process, it dies when the shell exits, so `T:` is
naturally isolated per-shell. The backing directory
(`<worktree>/tmp/agentfs-hostfs`) is already per-worktree by construction.

No daemon socket is involved on Windows. Tests detect the mount by checking
whether `T:\.agentfs\control` exists.

## Linux / macOS Setup Flow

```bash
just create-test-filesystems        # provision backing images and pools
just start-ah-fs-snapshots-daemon   # start privileged daemon, mount FUSE/interpose
```

### What `create-test-filesystems` provisions

| Filesystem | Backing Store | Size | Mount Point |
|------------|---------------|------|-------------|
| ZFS pool `AH_test_zfs` | `~/.cache/agent-harbor/zfs_backing.img` | 2 GB | `/<pool>/test_dataset` (Linux) or `/Volumes/<pool>/test_dataset` (macOS) |
| Btrfs subvolume (Linux only) | `~/.cache/agent-harbor/btrfs_backing.img` on `/dev/loop99` | 2 GB | `~/.cache/agent-harbor/btrfs_mount/test_subvol` |
| APFS sparse image (macOS only) | `~/.cache/agent-harbor/apfs_backing.sparseimage` | 2 GB | `/Volumes/AH_test_apfs` |
| FSKit/AgentFS (macOS only) | `~/.cache/agent-harbor/fskit_backing.dmg` | 100 MB | `~/.cache/agent-harbor/fskit_mount` |

### Daemon startup

`just start-ah-fs-snapshots-daemon`:

1. Builds `ah-fs-snapshots-daemon`, `ah-fs-snapshots-daemonctl`, and
   `agentfs-fuse-host` (release mode).
2. Computes worktree-specific socket path via `daemonctl print-socket-path`.
3. Launches daemon with `sudo` in background.
4. Requests FUSE mount at `DaemonPaths::mount_point()` (default:
   `/run/user/<uid>/agentfs` on Linux, `/tmp/agentfs-fuse` on macOS).
5. Waits for `.agentfs/control` to appear at the mount point.

### Detection chain (tests)

1. Daemon socket exists (`ah-fs-snapshots-daemonctl print-socket-path`) -->
   `daemon_available`.
2. `get_default_mount_point()/.agentfs/control` exists --> `agentfs_mount`.
3. `agentfs_mount.is_some()` --> overlay mode available.

ZFS and Btrfs readiness additionally requires tool binaries on `PATH` and either
root privileges or a reachable daemon socket.

## Windows Setup Flow

```bash
just create-test-filesystems
```

### What happens

1. **WinFsp check** -- verifies the WinFsp driver is installed (the DIY
   toolchain sync installs it via MSI).
2. **Build** -- builds `agentfs-winfsp-host.exe` if not already built.
3. **Backing directory** -- creates `<worktree>/tmp/agentfs-hostfs` as the
   `hostfs` backing store root.
4. **Config** -- writes `~/.cache/agent-harbor/winfsp-config.json` with
   `spill_directory` pointing to the backing directory.
5. **Launch** -- starts `agentfs-winfsp-host.exe T: --config <config.json>` via
   `powershell.exe Start-Process` (MSYS fork+exec cannot resolve API-set DLLs
   for native Windows binaries).
6. **Wait** -- polls for up to 30 seconds until `T:\.agentfs\control` appears.

### Lifecycle

- The WinFsp host PID is saved to `~/.cache/agent-harbor/winfsp-host.pid`.
- When the shell exits, the host process dies (child process relationship).
- `just cleanup-test-filesystems` uses `taskkill /f /t /pid` to stop the host.
- No sudo is needed at any point.

### Detection chain (tests)

1. Set `AGENTFS_FUSE_MOUNT_POINT=T:\` so `get_default_mount_point()` returns
   `T:\`.
2. Detection checks `T:\.agentfs\control` --> `agentfs_mount = Some(T:\)`.
3. Overlay mode becomes available.
4. No daemon socket is checked on Windows.

## Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `AGENTFS_FUSE_MOUNT_POINT` | Platform-specific via `DaemonPaths` | Override mount point for AgentFS |
| `AH_TEST_FILESYSTEM_ROOT` | ZFS mount point if available | Override test filesystem root (for ZFS/Btrfs tests) |
| `AH_FS_SNAPSHOTS_DAEMON_SOCKET` | Computed via `DaemonPaths` | Override daemon socket path |
| `AH_WIN_TEST_DRIVE` | `T:` | Drive letter for WinFsp mount on Windows |
| `AH_DEV_MODE` | `0` (set by nix dev shell) | Enable worktree-specific path isolation |
| `AH_BTRFS_TEST_PATH` | `~/.cache/agent-harbor/btrfs_mount/test_subvol` | Override the Btrfs test subvolume path |
| `E2E_SKIP_REAL_AGENTS` | unset | Set to `1` to restrict E2E matrix to MockAgent only |

## Cleanup

```bash
just cleanup-test-filesystems
```

- **Linux/macOS**: destroys ZFS pools, unmounts Btrfs loop devices, detaches
  APFS and FSKit images, removes all backing files under
  `~/.cache/agent-harbor`.
- **Windows**: kills the WinFsp host process via saved PID file; the `T:` mount
  disappears immediately. Removes `~/.cache/agent-harbor`.

Additionally, `just stop-ah-fs-snapshots-daemon` stops the daemon on
Linux/macOS without removing the filesystem backing stores.

## Reference

- **Setup scripts**: `scripts/create-test-filesystems.sh`,
  `scripts/test-filesystems-config.sh`, `scripts/cleanup-test-filesystems.sh`
- **Windows dev shell**: `scripts/env.ps1`
- **Daemon path logic**: `crates/ah-domain-types/src/workspace.rs`
  (`DaemonPaths`)
- **Test detection**:
  `tests/e2e-tests/acp-client-runs-scenario/src/test_filesystem_detection.rs`
  (`TestFilesystemCapabilities`)
- **E2E test specs**: see `specs/Public/E2E-Tests/` for test matrix
  documentation
- [FS-Snapshots-Overview](FS-Snapshots/FS-Snapshots-Overview.md) -- Snapshot
  provider abstraction and provider matrix
- [AgentFS-WinFsp-Adapter](AgentFS/AgentFS-WinFsp-Adapter.md) -- WinFsp
  operation mapping to AgentFS Core
- [Local-Sandboxing-on-Windows](Sandboxing/Local-Sandboxing-on-Windows.md) --
  Drive substitution for namespace isolation
