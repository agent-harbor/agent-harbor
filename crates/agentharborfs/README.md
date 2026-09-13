# agentharborfs

High-level AgentHarborFS client library with transport abstraction.

## Overview

This crate provides a unified interface for interacting with AgentHarborFS,
abstracting over different transport backends:

- **Interpose mode**: DYLD_INSERT_LIBRARIES injection on macOS to intercept
  filesystem syscalls and redirect them to the AgentHarborFS daemon
- **FUSE mode**: User-space filesystem on Linux and macOS (macFUSE/FUSE-T)

## Key Concepts

### AgentHarborFsMode Trait

The main abstraction is the `AgentHarborFsMode` trait, which defines the contract
for transport backends:

```rust
use agentharborfs::{AgentHarborFsMode, ModeConfig, Transport, requested_transport};
use agentharborfs::modes::{InterposeMode, FuseMode};

// Select transport based on environment variable or platform default
let transport = requested_transport();

let mode: Box<dyn AgentHarborFsMode> = match transport {
    Transport::Interpose => Box::new(InterposeMode::new()),
    Transport::Fuse => Box::new(FuseMode::new()),
};

let config = ModeConfig::default();
let result = mode.setup(&config).await?;
let output = mode.execute_command("ls", &["-la"], &result.working_dir).await?;
mode.teardown().await?;
```

### Capabilities

Use `mode.supports()` to check for capability support. In practice, the only
capability that varies between modes is `Ioctl`:

```rust
use agentharborfs::Capability;

if mode.supports(Capability::Ioctl) {
    // Run ioctl-based operations
}
```

- **InterposeMode**: Supports all capabilities (native syscall interception)
- **FuseMode with macFUSE**: Supports all capabilities including `Ioctl`
- **FuseMode with FUSE-T**: Supports all capabilities except `Ioctl`

### Configuration

The `ModeConfig` struct controls mode setup:

```rust
use agentharborfs::config::{ModeConfig, BackstoreSpec};
use std::time::Duration;

let config = ModeConfig {
    // Storage backend: InMemory, HostFs, or RamDisk
    backstore: BackstoreSpec::InMemory,

    // Base directory for overlay (lower layer)
    base_dir: Some(PathBuf::from("/path/to/base")),

    // Timeout for setup operations
    timeout: Duration::from_secs(30),

    // FUSE-specific: run standalone (spawn process) vs daemon mode
    fuse_standalone: true,

    ..Default::default()
};
```

## Platform Support

| Platform | Interpose | FUSE                    |
| -------- | --------- | ----------------------- |
| macOS    | Yes       | Yes (macFUSE or FUSE-T) |
| Linux    | No        | Yes (libfuse)           |
| Windows  | No        | Planned (WinFSP)        |

## Environment Variables

- `AGENTHARBORFS_TRANSPORT`: Override transport selection (`interpose` or `fuse`)

## Testing

The shared filesystem tests run as part of the regular test suite. They automatically
skip when the required infrastructure is not available:

```bash
# Run all tests including shared filesystem tests
cargo test -p agentharborfs

# Or via Justfile (runs all tests)
just test-rust
```

When FUSE or interpose infrastructure is missing, tests emit a skip message and pass.
This allows the test suite to succeed on systems without full transport support.

## Related Crates

- `agentharborfs-core` - Core filesystem implementation (VFS, CoW, snapshots)
- `agentharborfs-proto` - Control plane protocol types
- `agentharborfs-client` - Daemon client for handshake and control RPCs
- `agentharborfs-fuse-host` - FUSE host binary
- `agentharborfs-e2e-tests` - End-to-end test suite with test helper commands
