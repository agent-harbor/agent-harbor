# agentharborfs-interpose-shim

Minimal DYLD interposer shim for macOS that bootstraps AgentHarborFS interpose sessions.

## Overview

The AgentHarborFS interpose shim is a dynamic library that intercepts filesystem operations in macOS processes. It is designed to be loaded via `DYLD_INSERT_LIBRARIES` and provides a mechanism for supervisor processes (like the AH CLI) to transparently overlay filesystem operations with AgentHarborFS semantics.

### Intended Usage Pattern

1. **Supervisor Setup**: A supervisor process (e.g., AH CLI) sets up environment variables and spawns child processes with `DYLD_INSERT_LIBRARIES` pointing to this shim.

2. **Automatic Handshake**: When a child process loads the shim, it automatically connects to the AgentHarborFS daemon socket and performs a handshake.

3. **Process Binding**: If `AGENTHARBORFS_BRANCH_ID` is set, the shim automatically binds the process to the specified AgentHarborFS branch.

4. **Transparent Interception**: All filesystem operations in the child process are intercepted and routed through the AgentHarborFS daemon, enabling features like copy-on-write overlays, snapshots, and branch isolation.

## Features

- Loads via `DYLD_INSERT_LIBRARIES` environment variable.
- Performs a guarded handshake with the AgentHarborFS control socket.
- Optional allow-list to restrict which executables activate the shim (development safety).
- Automatic process-to-branch binding based on environment configuration.
- Graceful degradation when the daemon is unavailable.

## Environment Variables

The shim is configured entirely through environment variables, which must be set by the supervisor process before spawning child processes.

| Variable                            | Description                                                                                                                                                                                                                                               | Default   | Required |
| ----------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------- | -------- |
| `AGENTHARBORFS_INTERPOSE_ENABLED`   | Enable (`1`/`true`) or disable (`0`/`false`) the shim.                                                                                                                                                                                                    | `true`    | No       |
| `AGENTHARBORFS_INTERPOSE_SOCKET`    | Path to the AgentHarborFS control UNIX-domain socket. Required for handshake.                                                                                                                                                                             | _(unset)_ | **Yes**  |
| `AGENTHARBORFS_INTERPOSE_ALLOWLIST` | Comma-separated allow-list of executable basenames or path fragments. `*` allows all.                                                                                                                                                                     | `*`       | No       |
| `AGENTHARBORFS_INTERPOSE_LOG`       | When set to `0`/`false`, suppress shim diagnostics. Any other value keeps logging enabled.                                                                                                                                                                | `true`    | No       |
| `AGENTHARBORFS_INTERPOSE_LOG_DIR`   | Windows only. Directory (must already exist) for **per-process** log files, one `agentharborfs-shim-<image>-<pid>.log` per shimmed process; also implies logging is enabled. Prefer a directory on a drive the sandbox does not redirect (e.g. `%TEMP%`). | _(unset)_ | No       |
| `AGENTHARBORFS_INTERPOSE_FAIL_FAST` | When set to `1`/`true`, terminate the process immediately on handshake failure. Otherwise, degrade gracefully.                                                                                                                                            | `false`   | No       |
| `AGENTHARBORFS_BRANCH_ID`           | Branch ID string for automatic process-to-branch binding. If set, the shim binds the process to this branch.                                                                                                                                              | _(unset)_ | No       |

### Supervisor Process Setup Example

```bash
# Set up environment for child process
export DYLD_INSERT_LIBRARIES="/path/to/libagentharborfs_interpose_shim.dylib"
export AGENTHARBORFS_INTERPOSE_SOCKET="/tmp/agentharborfs-daemon.sock"
export AGENTHARBORFS_BRANCH_ID="branch-abc123"
export AGENTHARBORFS_INTERPOSE_ALLOWLIST="myapp,otherapp"

# Spawn child process with interception enabled
/path/to/child/process --args
```

## Handshake Protocol

On initialization, the shim:

1. **Checks Allow-list**: Verifies the current executable is allowed to load the shim.
2. **Connects to Daemon**: Establishes a connection to the AgentHarborFS daemon via the UNIX socket specified in `AGENTHARBORFS_INTERPOSE_SOCKET`.
3. **Performs Handshake**: Sends a structured handshake message containing process metadata, shim version, and configuration details.
4. **Receives Acknowledgment**: Waits for daemon acknowledgment (simple "OK\n" response).
5. **Binds to Branch**: If `AGENTHARBORFS_BRANCH_ID` is set, automatically binds the current process to the specified branch.
6. **Starts Interception**: Begins intercepting filesystem operations and forwarding them to the daemon.

The connection is kept alive for the lifetime of the process to enable ongoing coordination. If handshake fails and `AGENTHARBORFS_INTERPOSE_FAIL_FAST` is set, the process terminates immediately. Otherwise, the shim degrades gracefully and allows the process to continue without interception.

## Error Handling

- **Socket Unavailable**: If the daemon socket doesn't exist or is unreachable, the shim either terminates (fail-fast mode) or continues without interception.
- **Handshake Failure**: Similar to socket issues, either terminates or degrades gracefully.
- **Branch Binding Failure**: Logged as a warning but doesn't prevent interception from working.
- **Allow-list Rejection**: Process continues normally without loading the shim.

## Development and Testing

```bash
cargo test -p agentharborfs-interpose-shim
```

The unit tests verify allow-list logic and basic functionality. Integration testing requires:

1. Building the shim as a dynamic library (`cargo build --release`)
2. Setting up a mock AgentHarborFS daemon (see `tests/fixtures/mock_daemon.rs`)
3. Launching test processes with `DYLD_INSERT_LIBRARIES` pointing to the shim
4. Verifying that filesystem operations are properly intercepted and forwarded

### Test Environment Setup

```bash
# Build the shim
cargo build --release -p agentharborfs-interpose-shim

# Start mock daemon
cargo run --bin mock_daemon /tmp/test-agentharborfs.sock

# In another terminal, test with interception
DYLD_INSERT_LIBRARIES=./"${CARGO_TARGET_DIR:-target}"/release/libagentharborfs_interpose_shim.dylib \
AGENTHARBORFS_INTERPOSE_SOCKET=/tmp/test-agentharborfs.sock \
./"${CARGO_TARGET_DIR:-target}"/release/test_helper basic-open /some/test/file
```
