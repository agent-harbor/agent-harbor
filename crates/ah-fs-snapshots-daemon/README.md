# AH Filesystem Snapshots Daemon

The AH Filesystem Snapshots Daemon is a privileged service that provides filesystem snapshot and mount operations for Agent Harbor. It eliminates the need for users to run `sudo` directly by handling privileged filesystem operations (ZFS snapshots, Btrfs subvolumes, and AgentHarborFS mounts) on behalf of client applications.

The daemon implements the filesystem snapshot provider matrix described in [FS-Snapshots-Overview.md](../../specs/Public/FS-Snapshots/FS-Snapshots-Overview.md), providing unified abstractions for cross-platform filesystem isolation and time-travel capabilities.

## Architecture

The daemon provides a Unix socket interface for privileged filesystem operations that implement the `FsSnapshotProvider` trait from the FS-Snapshots specification:

### Filesystem Providers

- **ZFS**: Creates snapshots, clones, and manages ZFS datasets with automatic mountpoint detection
- **Btrfs**: Creates subvolume snapshots and manages Btrfs filesystem operations
- **AgentHarborFS**: Manages FUSE mounts on Linux and interposition mounts on macOS

### Core Operations

- **Filesystem snapshots**: Create point-in-time snapshots for time-travel functionality
- **Workspace preparation**: Set up isolated working copies using CoW (copy-on-write) semantics
- **Mount management**: Handle FUSE and interposition mounts with proper lifecycle management
- **Privilege escalation**: Execute privileged commands (zfs, btrfs, mount) using sudo when not running as root

### Security Model

The daemon is designed to run with elevated privileges and provides controlled access to filesystem operations. In production deployments, socket access should be restricted to users belonging to the `agentharborfs` group, ensuring only authorized applications can create mounts and snapshots.

## Usage

### Starting the Daemon

```bash
# Basic startup
./ah-fs-snapshots-daemon

# With custom socket path
./ah-fs-snapshots-daemon --socket-path /tmp/custom.sock

# With debug logging
./ah-fs-snapshots-daemon --log-level debug --log-to-file
```

### Client Communication

Clients communicate with the daemon using SSZ-encoded messages over Unix domain sockets:

```rust
use ah_fs_snapshots_daemon::client::DaemonClient;

let client = DaemonClient::new()?;
let status = client.mount_agentharborfs_interpose(request).await?;
```

## Configuration

### Command Line Options

- `--socket-path <path>`: Unix socket path for client connections (default: `/tmp/agent-harbor/ah-fs-snapshots-daemon`)
- `--log-level <level>`: Logging verbosity (`error`, `warn`, `info`, `debug`, `trace`)
- `--log-to-file`: Write logs to file instead of console

### Logging

The daemon supports configurable logging that is inherited by spawned AgentHarborFS daemons:

```bash
# Console logging (default)
./ah-fs-snapshots-daemon --log-level info

# File logging with debug level
./ah-fs-snapshots-daemon --log-level debug --log-to-file
```

When `--log-to-file` is enabled, logs are written to `~/Library/Logs/ah-fs-snapshots-daemon.log` on macOS or the platform-standard location on other systems.

## AgentHarborFS Daemon Integration

When handling interpose mount requests, the daemon spawns `agentharborfs-daemon` processes with matching logging configuration:

```bash
# Daemon spawns with inherited logging:
agentharborfs-daemon /tmp/agentharborfs-interpose/agentharborfs.sock \
  --lower-dir /path/to/repo \
  --owner-uid 501 \
  --owner-gid 20 \
  --log-level debug \
  --log-dir /tmp/agentharborfs-interpose \
  --log-file agentharborfs-daemon.log
```

The AgentHarborFS daemon logging options are:

- `--log-level`: Matches the main daemon's log level
- `--log-dir`: Set to the AgentHarborFS runtime directory
- `--log-file`: Set to `agentharborfs-daemon.log`

## Protocol

The daemon uses SSZ-encoded messages for type-safe client communication over Unix domain sockets:

### ZFS Operations

- `ListZfsSnapshots`: List all snapshots for a ZFS dataset
- `SnapshotZfs`: Create a new ZFS snapshot from a dataset
- `CloneZfs`: Create a ZFS clone from an existing snapshot
- `DeleteZfs`: Delete a ZFS dataset (snapshot or clone)

### Btrfs Operations

- `SnapshotBtrfs`: Create a Btrfs subvolume snapshot (clone)
- `CloneBtrfs`: Create a Btrfs subvolume snapshot (alias for snapshot)
- `DeleteBtrfs`: Delete a Btrfs subvolume

### AgentHarborFS Operations

- `MountAgentHarborFsFuse`: Mount a FUSE filesystem on Linux
- `MountAgentHarborFsInterpose`: Mount an interposition filesystem on macOS
- `MountAgentHarborFsInterposeWithHints`: Mount with explicit socket/runtime paths
- `UnmountAgentHarborFsFuse`: Unmount a FUSE filesystem
- `UnmountAgentHarborFsInterpose`: Unmount an interposition filesystem
- `StatusAgentHarborFsFuse`: Get FUSE mount status
- `StatusAgentHarborFsInterpose`: Get interposition mount status

### Utility

- `Ping`: Health check request

### Responses

- `Success`: Operation completed successfully
- `SuccessWithMountpoint`: Success with ZFS mountpoint information
- `SuccessWithPath`: Success with filesystem path information
- `SuccessWithList`: Success with JSON-encoded list (e.g., snapshot names)
- `Error`: Operation failed with error message
- `AgentHarborFsFuseStatus`: Detailed FUSE mount status
- `AgentHarborFsInterposeStatus`: Detailed interposition mount status

## Privilege Escalation and Security

The daemon's primary purpose is to eliminate the need for users to run `sudo` directly when performing filesystem operations. When not running as root, it automatically prefixes privileged commands with `sudo -n` to execute them without interactive password prompts.

### Production Deployment

In production environments, the daemon should be configured with restricted socket access:

1. **Group-based access control**: Only users belonging to the `agentharborfs` group should be able to connect to the daemon socket
2. **Socket permissions**: The Unix socket should have appropriate permissions (e.g., `srwxrwx---` with group ownership set to `agentharborfs`)
3. **Process isolation**: The daemon should run as a dedicated system user with minimal privileges beyond filesystem operations

This model ensures that Agent Harbor applications can create isolated workspaces and snapshots without requiring end users to have sudo privileges.

## Error Handling

The daemon provides comprehensive error reporting:

- Filesystem operation failures include detailed error messages from underlying tools (zfs, btrfs)
- Mount failures include process spawn details and timeout information
- Socket connection issues are logged with retry information
- Validation errors for non-existent datasets/subvolumes are clearly reported

## Implementation of FS-Snapshots Specification

This daemon implements the filesystem snapshot provider matrix defined in [FS-Snapshots-Overview.md](../../specs/Public/FS-Snapshots/FS-Snapshots-Overview.md). It provides concrete implementations for:

- **ZFS Provider**: Native CoW snapshots with automatic mountpoint detection
- **Btrfs Provider**: Subvolume snapshots with ownership preservation
- **AgentHarborFS Provider**: Cross-platform user-space filesystem with FUSE (Linux) and interposition (macOS) support

The daemon enables the `CowOverlay` working copy mode on Linux through privileged mount operations, while providing `Worktree` and `InPlace` modes as fallbacks.

## Dependencies

- `ah-logging`: Unified logging infrastructure with file/console output support
- `agentharborfs-core`: Core filesystem functionality for AgentHarborFS operations
- `tokio`: Async runtime for concurrent client handling
- `ssz`: Ethereum SSZ serialization for type-safe network messages
- `libc`: Low-level system calls for privilege detection

## Development

### Building

```bash
cargo build --package ah-fs-snapshots-daemon --bins
```

### Testing

```bash
# Unit tests
cargo test -p ah-fs-snapshots-daemon

# Integration tests
cargo test -p ah-fs-snapshots
```

### Logging in Tests

For debugging test failures, enable verbose logging:

```bash
# Run daemon with debug logging during tests
RUST_LOG=debug cargo test -p ah-fs-snapshots --test agentharborfs_provider
```

## Troubleshooting

### Daemon disappears unexpectedly

If the daemon stops without an explicit `just stop-ah-fs-snapshots-daemon`,
check the following:

**1. Check the log file for the shutdown reason:**

```bash
tail -30 /run/user/$(id -u)/agentharborfsd/*/logs/ah-fs-snapshots-daemon.log
```

Look for the last entries — a graceful shutdown always logs
`Received SIGTERM, shutting down` or `Received SIGINT, shutting down`.
If neither is present, the daemon was killed by SIGKILL or crashed.

**2. Check if the PID file is stale:**

```bash
cat /run/user/$(id -u)/agentharborfsd/*/ah-fs-snapshots-daemon.pid
# Compare with:
pgrep -f ah-fs-snapshots-daemon
```

If the PID file exists but the process doesn't, the daemon was killed
without a graceful shutdown (SIGKILL, OOM, or kernel kill).

**3. Common causes of unexpected SIGTERM:**

- **Killing benchmark/test processes**: Commands like `kill $(pgrep -f pattern)`
  can accidentally match the daemon if the pattern is too broad. The daemon
  now calls `setsid()` at startup to isolate itself from the parent shell's
  process group, which prevents `Ctrl-C` in the parent terminal from
  propagating. However, explicit `kill <pid>` will still terminate it.

- **Shell exit**: If the daemon was launched without `nohup` or `setsid`,
  closing the parent terminal sends SIGHUP. The daemon now ignores SIGHUP.

- **OOM killer**: Check `dmesg | grep -i oom` for kernel OOM events.

**4. Check for panics:**

The daemon installs a custom panic hook that logs panics before aborting.
Search the log for `DAEMON PANIC`:

```bash
grep -i panic /run/user/$(id -u)/agentharborfsd/*/logs/ah-fs-snapshots-daemon.log
```

If a panic is found, it includes the file:line location and payload —
this is a bug that should be reported.

**5. Verify the socket is accessible:**

```bash
# Check socket exists
ls -la /run/user/$(id -u)/agentharborfsd/*/ah-fs-snapshots-daemon

# Ping the daemon
ah-fs-snapshots-daemonctl ping
```

If the socket exists but ping fails, the daemon may be in a broken state
(process alive but not accepting connections). Kill and restart it:

```bash
just clean-restart-ah-fs-snapshots-daemon
```

### Daemon doesn't start

**1. Socket already in use:**

If a previous daemon instance didn't clean up its socket:

```bash
rm /run/user/$(id -u)/agentharborfsd/*/ah-fs-snapshots-daemon
just start-ah-fs-snapshots-daemon
```

**2. Permission issues:**

The daemon needs sudo for ZFS/Btrfs operations. Ensure password-less
sudo is configured or run the start script interactively to enter the
password:

```bash
just start-ah-fs-snapshots-daemon
```

### AgentHarborFS FUSE mount issues

```bash
# Check if FUSE mount is active
mount | grep agentharborfs

# Check FUSE host process
pgrep -a agentharborfs-fuse-host

# Check FUSE host log
cat /run/user/$(id -u)/agentharborfsd/*/fuse-runtime/agentharborfs-fuse-host.log
```

### AgentHarborFS interpose daemon issues

The interpose daemon is spawned by the supervisor (ah-fs-snapshots-daemon)
on demand. Check its status:

```bash
ah-fs-snapshots-daemonctl interpose status
```
