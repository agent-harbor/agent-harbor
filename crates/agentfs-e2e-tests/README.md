# AgentFS E2E Tests

End-to-end integration tests for AgentFS. This crate provides test commands that exercise
filesystem operations against both interpose and FUSE transport backends.

## Architecture

This crate was renamed from `agentfs-interpose-e2e-tests` to `agentfs-e2e-tests` to reflect
its expanded scope supporting multiple transport modes.

### Crate Structure

- **`lib.rs`**: Test utilities, daemon path resolution, and interpose harness
- **`src/bin/test_helper.rs`**: Test command dispatcher binary (`agentfs-e2e-test-helper`)
- **`src/mac/test_helper_macos.rs`**: macOS-specific test command implementations
- **`src/macos/tests.rs`**: macOS-specific test functions (interpose, FSEvents, kqueue)

### Related Crates

- **`agentfs`**: High-level transport abstraction (`AgentFsMode` trait)
- **`agentfs-test-helper`**: Filesystem-agnostic test functions (used by this crate)
- **`agentfs-daemon`**: AgentFS daemon for interpose mode
- **`agentfs-fuse-host`**: FUSE host binary for FUSE mode

## Test Commands

The `agentfs-e2e-test-helper` binary provides these test commands:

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
just test-rust-single agentfs_provider_matrix_runs_successfully

# Run FUSE transport tests
just test-agentfs-fuse

# Run shared tests (both transports)
just test-agentfs-shared
```

### Direct cargo commands

```bash
# Build test helper binary
cargo build -p agentfs-e2e-tests --bin agentfs-e2e-test-helper

# Run interpose tests (macOS only)
cargo test -p agentfs-e2e-tests

# Run shared transport tests
cargo test -p agentfs --test shared_fs_tests -- --ignored
```

### Environment Variables

- `AGENTFS_TRANSPORT`: Select transport (`interpose` or `fuse`)
- `AGENTFS_BACKSTORE_MATRIX`: Select backstore (`InMemory`, `HostFs`, `RamDisk`)

## Building Dependencies

```bash
# Build all required binaries
cargo build -p agentfs-daemon
cargo build -p agentfs-fuse-host --features fuse
cargo build -p agentfs-e2e-tests --bin agentfs-e2e-test-helper

# Or via Justfile
just build-fuse-test-binaries
```

## Transport Modes

### Interpose Mode (macOS)

Uses `DYLD_INSERT_LIBRARIES` injection to intercept filesystem syscalls and redirect
them to the `agentfs-daemon`. This mode requires:

- `agentfs-daemon` binary
- `libagentfs_interpose_shim.dylib` library

### FUSE Mode (macOS/Linux)

Mounts a user-space filesystem via `agentfs-fuse-host`. This mode requires:

- `agentfs-fuse-host` binary (built with `--features fuse`)
- macFUSE or FUSE-T on macOS, libfuse on Linux

## Dependencies

- `agentfs`: Transport abstraction and mode implementations
- `agentfs-test-helper`: Filesystem-agnostic test functions
- `agentfs-daemon`: Daemon library (for handshake types)
- `agentfs-core`: Core filesystem functionality
- `agentfs-proto`: Protocol definitions
