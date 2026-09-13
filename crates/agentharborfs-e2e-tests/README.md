# AgentHarborFS E2E Tests

End-to-end integration tests for AgentHarborFS. This crate provides test commands that exercise
filesystem operations against both interpose and FUSE transport backends.

## Architecture

This crate was renamed from `agentharborfs-interpose-e2e-tests` to `agentharborfs-e2e-tests` to reflect
its expanded scope supporting multiple transport modes.

### Crate Structure

- **`lib.rs`**: Test utilities, daemon path resolution, and interpose harness
- **`src/bin/test_helper.rs`**: Test command dispatcher binary (`agentharborfs-e2e-test-helper`)
- **`src/mac/test_helper_macos.rs`**: macOS-specific test command implementations
- **`src/macos/tests.rs`**: macOS-specific test functions (interpose, FSEvents, kqueue)

### Related Crates

- **`agentharborfs`**: High-level transport abstraction (`AgentHarborFsMode` trait)
- **`agentharborfs-test-helper`**: Filesystem-agnostic test functions (used by this crate)
- **`agentharborfs-daemon`**: AgentHarborFS daemon for interpose mode
- **`agentharborfs-fuse-host`**: FUSE host binary for FUSE mode

## Test Commands

The `agentharborfs-e2e-test-helper` binary provides these test commands:

### Filesystem-Agnostic (work with both transports)

| Command          | Description                                  |
| ---------------- | -------------------------------------------- |
| `basic-open`     | Basic file open/read/write/close operations  |
| `large-file`     | Large file I/O operations                    |
| `multiple-files` | Multiple file handling                       |
| `inode64-test`   | 64-bit inode number handling                 |
| `fopen-test`     | C stdio file open/close operations           |
| `directory-ops`  | Directory creation, listing, and removal     |
| `readlink-test`  | Symbolic link reading                        |
| `metadata-ops`   | File metadata operations (stat, chmod, etc.) |
| `namespace-ops`  | Link, symlink, rename, and unlink operations |

### macOS-Specific (interpose mode only)

| Command                   | Description                             |
| ------------------------- | --------------------------------------- |
| `kqueue-doorbell-test`    | kqueue notification testing             |
| `kevent-test`             | kevent hook injection testing           |
| `fsevents-test`           | FSEvents interposition testing          |
| `test-xattr-roundtrip`    | Extended attributes round-trip          |
| `test-acl-operations`     | ACL operations                          |
| `test-file-flags`         | File flags (chflags)                    |
| `test-copyfile-clonefile` | copyfile/clonefile operations           |
| `test-getattrlist`        | getattrlist operations                  |
| `--test-t25-*`            | Directory file descriptor (dirfd) tests |

## Running Tests

### Via Justfile (recommended)

```bash
# Run interpose transport tests
just test-rust-single agentharborfs_provider_matrix_runs_successfully

# Run FUSE transport tests
just test-agentharborfs-fuse

# Run shared tests (both transports)
just test-agentharborfs-shared
```

### Direct cargo commands

```bash
# Build test helper binary
cargo build -p agentharborfs-e2e-tests --bin agentharborfs-e2e-test-helper

# Run interpose tests (macOS only)
cargo test -p agentharborfs-e2e-tests

# Run shared transport tests
cargo test -p agentharborfs --test shared_fs_tests -- --ignored
```

### Environment Variables

- `AGENTHARBORFS_TRANSPORT`: Select transport (`interpose` or `fuse`)
- `AGENTHARBORFS_BACKSTORE_MATRIX`: Select backstore (`InMemory`, `HostFs`, `RamDisk`)

## Building Dependencies

```bash
# Build all required binaries
cargo build -p agentharborfs-daemon
cargo build -p agentharborfs-fuse-host --features fuse
cargo build -p agentharborfs-e2e-tests --bin agentharborfs-e2e-test-helper

# Or via Justfile
just build-fuse-test-binaries
```

## Transport Modes

### Interpose Mode (macOS)

Uses `DYLD_INSERT_LIBRARIES` injection to intercept filesystem syscalls and redirect
them to the `agentharborfs-daemon`. This mode requires:

- `agentharborfs-daemon` binary
- `libagentharborfs_interpose_shim.dylib` library

### FUSE Mode (macOS/Linux)

Mounts a user-space filesystem via `agentharborfs-fuse-host`. This mode requires:

- `agentharborfs-fuse-host` binary (built with `--features fuse`)
- macFUSE or FUSE-T on macOS, libfuse on Linux

## Dependencies

- `agentharborfs`: Transport abstraction and mode implementations
- `agentharborfs-test-helper`: Filesystem-agnostic test functions
- `agentharborfs-daemon`: Daemon library (for handshake types)
- `agentharborfs-core`: Core filesystem functionality
- `agentharborfs-proto`: Protocol definitions
