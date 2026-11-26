# Test Filesystem Architecture

<!-- cspell:ignore userprop -->

## Purpose

Agent Harbor tests exercise multiple working-copy modes (`in_place`,
`git_worktree`, `cow_overlay`) and multiple snapshot backends (ZFS, Btrfs,
AgentHarborFS). Several of these require filesystem-level infrastructure that does not
exist on a stock developer machine:

- **CoW snapshot backends** (ZFS, Btrfs, APFS) need dedicated pools, images, or
  subvolumes created ahead of time.
- **Overlay mode** (AgentHarborFS) requires the test source directory to reside
  _inside_ an AgentHarborFS mount point. The AgentHarborFS snapshot provider discovers its
  control endpoint by probing upward from the source path looking for
  `.agentharborfs/control`. Without a mount, overlay mode is unavailable.

The remaining modes (`in_place`, `git_worktree`) work on any filesystem and
require no special setup.

This document describes how the test filesystem is set up, discovered, and used
on each platform.

## Platform Matrix

| Platform | Snapshot Backends         | Overlay Provider               | Mount Mechanism                      | Daemon / Host                         | Discovery                                              |
| -------- | ------------------------- | ------------------------------ | ------------------------------------ | ------------------------------------- | ------------------------------------------------------ |
| Linux    | ZFS pool, Btrfs subvolume | AgentHarborFS FUSE             | `agentharborfs-fuse-host` via daemon | `ah-fs-snapshots-daemon` (sudo)       | Unix socket at `DaemonPaths::socket_path()`            |
| macOS    | APFS image, FSKit volume  | AgentHarborFS Interpose / FUSE | interpose or FUSE via daemon         | `ah-fs-snapshots-daemon` (sudo)       | Unix socket at `DaemonPaths::socket_path()`            |
| Windows  | --                        | AgentHarborFS WinFsp           | `agentharborfs-winfsp-host.exe`      | `agentharborfs-winfsp-host` (no sudo) | PID file + mount point at `DaemonPaths::mount_point()` |

## Concepts

### Backing store vs. overlay

These are two distinct layers that must not be conflated:

- **Backing store** -- The storage layer where AgentHarborFS persists its internal
  data (file contents, metadata, snapshot manifests). This is _not_ visible to
  tests; it is an implementation detail of the AgentHarborFS host process. Options:

  | Mode        | Description                                        | Persistence              | Use Case                                             |
  | ----------- | -------------------------------------------------- | ------------------------ | ---------------------------------------------------- |
  | `in-memory` | All data in RAM                                    | Lost on process exit     | Default; fastest for CI                              |
  | `hostfs`    | Data in a regular directory on the host filesystem | Persists across restarts | Dev workflow; current default for Windows test setup |
  | `ramdisk`   | Data on a RAM disk of configurable size            | Lost on unmount          | Fast with configurable size cap                      |

  For test setup, `hostfs` with a worktree-local root is recommended so data
  persists across test runs but stays isolated per worktree. The Windows test
  config uses `hostfs` with a 512 MB in-memory cap (`max_bytes_in_memory`);
  files exceeding the cap spill to the `spill_directory` on disk.

- **Overlay (mount point)** -- A directory (Linux/macOS) or drive letter
  (Windows) where AgentHarborFS exposes its virtual filesystem to user-space
  processes. This is the layer that tests interact with. It presents a
  POSIX-like namespace with:
  - The **default workspace** at the mount root -- an initially empty directory
    where tests create files, repositories, seed data, etc.
  - `branches/<branch-id>/` -- CoW branches, each containing a copy-on-write
    view of the workspace at the time a snapshot was taken.
  - `.agentharborfs/control` -- the control endpoint used by the snapshot provider
    to discover and communicate with the AgentHarborFS host.

The `create-test-filesystems` script is responsible for both: it creates the
backing directory and launches the AgentHarborFS host, which in turn exposes the
overlay at the configured mount point.

### Workspace / snapshot / branch lifecycle

This is the core mechanism that enables CoW-overlay isolation:

1. **Workspace** -- The mount root (e.g. `T:\` on Windows, `/run/user/1000/agentharborfs`
   on Linux) starts as an empty default workspace. Tests create source
   directories and seed files here. These operations go through the AgentHarborFS
   host to the FsCore default-workspace APIs (`core.create()`, `core.mkdir()`,
   etc.).

2. **Snapshot** -- A point-in-time capture of the workspace state. Snapshots are
   immutable and lightweight (metadata-only, no data copying). Created via the
   control endpoint: `snapshot_create(label, branch_id)`.

3. **Branch** -- A CoW fork created from a snapshot. The branch initially shares
   all data with the snapshot but has its own write layer. Any writes to the
   branch are isolated; reads for unmodified files fall through to the
   underlying snapshot data.

4. **Exec path** -- The agent process runs with its working directory set to the
   branch-scoped path: `<mount>/branches/<branch-id>/<source-subdir>/`. From
   the agent's perspective, this looks like a normal directory tree. Writes
   create private copies in the branch; reads of unmodified files return the
   original workspace data.

5. **Verification** -- After the agent completes, tests verify isolation:
   - **Write isolation**: marker files created by the agent exist in the branch
     but NOT in the original workspace source directory.
   - **Read-through**: seed files from the workspace are readable from the
     branch (they fall through the CoW layer).
   - **Cleanup**: branch resources are released when the session ends.

### Snapshot backends

Platform-native CoW filesystems (ZFS, Btrfs, APFS) that support point-in-time
snapshots. These require dedicated filesystem setup
(`just create-test-filesystems`) and are only available on their respective
platforms.

## Worktree Isolation

### Linux / macOS

When `AH_DEV_MODE=1`, `DaemonPaths`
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
  `/run/user/1000/agentharborfsd/main-583df8bb/ah-fs-snapshots-daemon`
- **FUSE mount point** -- e.g.
  `/run/user/1000/agentharborfs-main-583df8bb`

This prevents conflicts when different worktrees contain incompatible daemon
modifications. The worktree's daemon is the test daemon: only the test entry
points set `AH_DEV_MODE=1` (the test runner, the nextest guard, `cargo test`
through `dev-bin/cargo`, the test-daemon scripts); the dev shell does not, so
an `ah` started there outside a test reaches the production daemon
([FS-Snapshots-Overview.md § Development Mode](FS-Snapshots/FS-Snapshots-Overview.md#development-mode-worktree-isolation)). The daemon runs with `sudo` and the suffix is computed before
privilege escalation (since the root user cannot detect the git worktree
context).

The suffix separates worktrees from each other, not a test from the
developer: a namespace of the real user's own state root sits beside that
user's configuration. An `ah` daemon under the test harness is therefore
refused in one
([Auto-Daemonization.md § Test-run binding](Auto-Daemonization.md#test-run-binding),
"Never the real user's locations, namespaced or not"); a test gives its daemon
an `AH_HOME` of its own.

### Windows

Isolation is achieved at the shell level. Each dev shell (`env.ps1` +
MSYS bash) launches its own WinFsp host as a child process mounted at `T:` (the
well-known test drive letter, overridable via `AH_WIN_TEST_DRIVE`). Because the
host is a child of the shell process, it dies when the shell exits, so `T:` is
naturally isolated per-shell. The backing directory
(`<worktree>/tmp/agentharborfs-hostfs`) is already per-worktree by construction.

No daemon socket is involved on Windows. Tests detect the mount by checking
whether `T:\.agentharborfs\control` exists.

## Linux / macOS Setup Flow

```bash
just create-test-filesystems        # provision backing images and pools
just start-ah-fs-snapshots-daemon   # start privileged daemon, mount FUSE/interpose
```

### What `create-test-filesystems` provisions

| Filesystem                       | Backing Store                                              | Size   | Mount Point                                                              |
| -------------------------------- | ---------------------------------------------------------- | ------ | ------------------------------------------------------------------------ |
| ZFS pool `AH_test_zfs`           | `~/.cache/agent-harbor/zfs_backing.img`                    | 2 GB   | `/<pool>/test_dataset` (Linux) or `/Volumes/<pool>/test_dataset` (macOS) |
| Btrfs subvolume (Linux only)     | `~/.cache/agent-harbor/btrfs_backing.img` on `/dev/loop99` | 2 GB   | `~/.cache/agent-harbor/btrfs_mount/test_subvol`                          |
| APFS sparse image (macOS only)   | `~/.cache/agent-harbor/apfs_backing.sparseimage`           | 2 GB   | `/Volumes/AH_test_apfs`                                                  |
| FSKit/AgentHarborFS (macOS only) | `~/.cache/agent-harbor/fskit_backing.dmg`                  | 100 MB | `~/.cache/agent-harbor/fskit_mount`                                      |

The ZFS test dataset delegates
`snapshot,clone,create,destroy,mount,mountpoint,userprop` to the invoking user.
`clone` is required for ZFS CoW and branch starting points. `userprop` is
required because the snapshot lifecycle records `ah:*` user properties
atomically with `zfs snapshot -o` and `zfs clone -o`. Re-running `just
create-test-filesystems` checks every required permission on existing native
and file-backed datasets and reapplies the complete delegation when any
permission is missing.

### Daemon startup

`just start-ah-fs-snapshots-daemon`:

1. Builds `ah-fs-snapshots-daemon`, `ah-fs-snapshots-daemonctl`, and
   `agentharborfs-fuse-host` (release mode).
2. Computes worktree-specific socket path via `daemonctl print-socket-path`.
3. Launches daemon with `sudo` in background.
4. Requests FUSE mount at `DaemonPaths::mount_point()` (default:
   `/run/user/<uid>/agentharborfs` on Linux, `/tmp/agentharborfs-fuse` on macOS).
5. Waits for `.agentharborfs/control` to appear at the mount point.

### Detection chain (tests)

1. Daemon socket exists (`ah-fs-snapshots-daemonctl print-socket-path`) -->
   `daemon_available`.
2. `get_default_mount_point()/.agentharborfs/control` exists --> `agentharborfs_mount`.
3. `agentharborfs_mount.is_some()` --> overlay mode available.

ZFS and Btrfs readiness additionally requires tool binaries on `PATH` and either
root privileges or a reachable daemon socket.

### Real-ZFS tests stay on the test dataset

A test that allocates a ZFS workspace (`ah sandbox --fs-snapshots zfs`,
`ah branch create --fs-snapshots zfs`) snapshots whichever dataset holds its
fixture, through whichever daemon its socket names. Such a test therefore:

- puts its fixtures on the ZFS test dataset, never in `CARGO_TARGET_TMPDIR`
  or another directory on the developer's own datasets;
- passes the worktree's own daemon socket (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`, or
  the dev-mode path above) to every `ah` it runs, and refuses to run when that
  socket resolves to the machine-wide `/run/agentharborfsd`, whose daemon may
  snapshot the host's datasets;
- ends by checking that no `ah_snapshot_branch` snapshot appeared outside the
  test dataset and its clones;
- fails rather than skips when the test dataset or the daemon is missing.

`crates/ah-cli/tests/common/host_zfs_isolation.rs` implements these checks for
the `ah-cli` suites.

## Windows Setup Flow

```bash
just create-test-filesystems
```

### What happens

1. **WinFsp check** -- verifies the WinFsp driver is installed (the DIY
   toolchain sync installs it via MSI).
2. **Stop old host** -- if a previous host is running (detected via
   `T:\.agentharborfs\control`), kills it before building so `cargo` can overwrite
   the exe.
3. **Build** -- always rebuilds `agentharborfs-winfsp-host.exe` to pick up the
   latest code.
4. **Backing directory** -- creates `<worktree>/tmp/agentharborfs-hostfs` as the
   `hostfs` backing store root. This is the _backing store_ directory, not the
   overlay; see [Backing store vs. overlay](#backing-store-vs-overlay).
5. **Copy binary** -- copies the built exe to the backing directory so the
   running host process never locks the cargo output path, allowing future
   rebuilds without stopping the host.
6. **Config** -- writes `~/.cache/agent-harbor/winfsp-config.json` with
   `spill_directory` pointing to the backing directory.
7. **Launch** -- starts the copied binary as
   `agentharborfs-winfsp-host.exe T: --config <config.json>` via
   `powershell.exe Start-Process` (MSYS fork+exec cannot resolve API-set DLLs
   for native Windows binaries).
8. **Wait** -- polls for up to 30 seconds until `T:\.agentharborfs\control` appears.

After launch, `T:\` is an empty AgentHarborFS workspace — the overlay root. Tests
create source directories and files inside `T:\`; these go to the default
workspace via the WinFSP host. When a branch is created, the agent runs
inside `T:\branches\<branch-id>\<source-subdir>\` — a CoW view of the
workspace at snapshot time.

### Lifecycle

- The WinFsp host PID is saved to `~/.cache/agent-harbor/winfsp-host.pid`.
- Re-running `just create-test-filesystems` kills the old host, rebuilds,
  and launches a fresh instance.
- `just cleanup-test-filesystems` uses `taskkill /f /t /pid` to stop the host.
- No sudo is needed at any point.

### Detection chain (tests)

1. Set `AGENTHARBORFS_FUSE_MOUNT_POINT=T:\` so `get_default_mount_point()` returns
   `T:\`.
2. Set `AH_ENABLE_AGENTHARBORFS_PROVIDER=1` so the AgentHarborFS provider is active.
3. Detection checks `T:\.agentharborfs\control` --> `agentharborfs_mount = Some(T:\)`.
4. Overlay mode becomes available.
5. No daemon socket is checked on Windows.

### Windows-specific caveats

- **No git on WinFSP mounts** -- `git init` fails inside the AgentHarborFS overlay
  because the WinFSP host does not support all FS operations git requires
  (e.g. symlinks). Overlay mode does not need git; the test runner skips
  `git init` for overlay cells and relies on AgentHarborFS snapshots instead.
- **Path canonicalization** -- `dunce::canonicalize()` fails on WinFSP volumes
  with `ERROR_UNRECOGNIZED_VOLUME` (OS error 1005) because
  `GetFinalPathNameByHandleW` is not supported by user-mode filesystems. The
  REST server falls back to manual path normalization.

## Environment Variables

| Variable                           | Default                                         | Description                                              |
| ---------------------------------- | ----------------------------------------------- | -------------------------------------------------------- |
| `AGENTHARBORFS_FUSE_MOUNT_POINT`   | Platform-specific via `DaemonPaths`             | Override mount point for AgentHarborFS                   |
| `AH_ENABLE_AGENTHARBORFS_PROVIDER` | `0`                                             | Set to `1` to enable the AgentHarborFS snapshot provider |
| `AH_TEST_FILESYSTEM_ROOT`          | ZFS mount point if available                    | Override test filesystem root (for ZFS/Btrfs tests)      |
| `AH_FS_SNAPSHOTS_DAEMON_SOCKET`    | Computed via `DaemonPaths`                      | Override daemon socket path                              |
| `AH_WIN_TEST_DRIVE`                | `T:`                                            | Drive letter for WinFsp mount on Windows                 |
| `AH_DEV_MODE`                      | unset (set by the test entry points)            | Enable worktree-specific path isolation                  |
| `AH_BTRFS_TEST_PATH`               | `~/.cache/agent-harbor/btrfs_mount/test_subvol` | Override the Btrfs test subvolume path                   |
| `E2E_SKIP_REAL_AGENTS`             | unset                                           | Set to `1` to restrict E2E matrix to MockAgent only      |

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
- **Windows dev shell**: `env.ps1`
- **Daemon path logic**: `crates/ah-domain-types/src/workspace.rs`
  (`DaemonPaths`)
- **Test detection**:
  `tests/e2e-tests/acp-client-runs-scenario/src/test_filesystem_detection.rs`
  (`TestFilesystemCapabilities`)
- **E2E test specs**: see `specs/E2E-Tests/` for test matrix
  documentation
- [FS-Snapshots-Overview](FS-Snapshots/FS-Snapshots-Overview.md) -- Snapshot
  provider abstraction and provider matrix
- [AgentHarborFS-WinFsp-Adapter](AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md) -- WinFsp
  operation mapping to AgentHarborFS Core
- [Local-Sandboxing-on-Windows](Sandboxing/Local-Sandboxing-on-Windows.md) --
  Drive substitution for namespace isolation
