# FSKit Transport Integration Points

## Overview

This document identifies all locations in the codebase where FSKit needs to be integrated as a third transport option alongside Interpose and FUSE.

**Key Architectural Decision**: FSKit mounts are created by unprivileged users directly, bypassing daemon IPC. This makes FSKit similar to FUSE standalone mode - simpler, faster, and self-contained. The FSKitMode implementation handles the full mount lifecycle in-process.

## Transport Selection Architecture

AgentFS transport selection happens at multiple layers:

1. **CLI Layer** (`crates/ah-cli/`):
   - User-facing flag: `--fs-snapshots=agentfs-fskit`
   - Enum: `FsSnapshotsType::AgentfsFskit` (kebab-case serde)
   - Provider arg: `FsProviderArg::AgentfsFskit`
   - Example: `ah agent sandbox --fs-snapshots=agentfs-fskit -- bash`

2. **Provider Layer** (`crates/ah-fs-snapshots/`):
   - Enum: `AgentFsMode::FSKit`
   - Creates: `AgentFsProvider::with_mode(AgentFsMode::FSKit)`

3. **Core Layer** (`crates/agentfs/`):
   - Enum: `Transport::FSKit`
   - Environment variable: `AGENTFS_TRANSPORT=fskit` (for tests/internal use)
   - Implementation: `FSKitMode` struct implementing `AgentFsMode` trait

The `--fs-snapshots` flag is the primary user-facing interface. The `AGENTFS_TRANSPORT` environment variable is used internally by tests and the agentfs crate.

## Core Transport Layer

### 1. Transport Enum (`crates/agentfs/src/transport.rs`)

**Current State:**

```rust
pub enum Transport {
    Interpose,
    Fuse,
}
```

**Required Changes:**

- Add `FSKit` variant
- Update `name()` method to return "fskit"
- Update `requested_transport()` to parse "fskit" from `AGENTFS_TRANSPORT` env var
- Update `default_transport_for_platform()` to prefer FSKit on macOS 15.4+

**Usage:**

- Used by test harness to select transport mode
- Used by CLI to determine backend
- Used by daemon to route requests

### 2. AgentFsMode Trait (`crates/agentfs/src/mode.rs`)

**Current State:**
Trait with implementations:

- `InterposeMode` (crates/agentfs/src/modes/interpose.rs)
- `FuseMode` (crates/agentfs/src/modes/fuse.rs)

**Required Changes:**

- Create new `crates/agentfs/src/modes/fskit.rs`
- Implement `AgentFsMode` trait for `FSKitMode`
- Add to `crates/agentfs/src/modes/mod.rs` exports

**Methods to Implement:**

```rust
impl AgentFsMode for FSKitMode {
    fn name(&self) -> &'static str { "fskit" }

    async fn setup(&self, config: &ModeConfig) -> Result<SetupResult, AgentFsError> {
        // 1. Check extension activation via pluginkit
        // 2. Create backing disk image
        // 3. Attach as raw device via hdiutil
        // 4. Mount via mount -F -t AgentHarborFS
        // 5. Return SetupResult with mount_point
    }

    async fn execute_command(&self, cmd: &str, args: &[&str], wd: &Path)
        -> Result<CommandOutput, AgentFsError> {
        // Execute normally - no special env vars needed
    }

    async fn teardown(&self) -> Result<(), AgentFsError> {
        // 1. Unmount via umount
        // 2. Detach device via hdiutil
        // 3. Remove backing file
    }

    fn supports(&self, capability: Capability) -> bool {
        // FSKit supports most capabilities similar to FUSE
    }
}
```

### 3. AgentFS Provider Mode (`crates/ah-fs-snapshots/src/agentfs.rs`)

**Current State:**

```rust
pub enum AgentFsMode {
    Auto,
    Fuse,
    Interpose,
}
```

**Required Changes:**

- Add `FSKit` variant
- Update `effective_mode()` to return `FSKit` on macOS 15.4+ when `Auto` is selected
- Update `AgentFsProvider::with_mode()` to handle FSKit case

**Integration Points (lines 449-469):**

```rust
match self.effective_mode() {
    AgentFsMode::Fuse => {
        // FUSE mounting logic
    }
    AgentFsMode::Auto | AgentFsMode::Interpose => {
        // Interpose logic
    }
    AgentFsMode::FSKit => {
        // NEW: FSKit mounting logic
    }
}
```

## AgentFS Provider Layer (No Daemon IPC)

### 4. AgentFS Provider Mount Logic (`crates/ah-fs-snapshots/src/agentfs.rs`)

**Current State:**
Uses daemon IPC for FUSE and Interpose mounts

**Required Changes:**

- Add FSKit case that bypasses daemon IPC
- FSKit mounting happens in-process within AgentFsProvider
- Similar to how FUSE standalone mode works

**Integration Point (around lines 449-469):**

```rust
match self.effective_mode() {
    AgentFsMode::Fuse => {
        // FUSE: may use daemon or standalone
        // ...
    }
    AgentFsMode::Auto | AgentFsMode::Interpose => {
        // Interpose: uses daemon IPC
        // ...
    }
    AgentFsMode::FSKit => {
        // NEW: FSKit - direct in-process mounting, NO daemon IPC
        // 1. Create backing disk image
        // 2. Attach via hdiutil
        // 3. Mount via mount -F -t AgentHarborFS
        // 4. Return mount point
    }
}
```

**Why No Daemon?**

- FSKit mounts can be created by unprivileged users
- No need for root/sudo operations
- Simpler lifecycle management
- Faster (no IPC overhead)
- More similar to FUSE standalone mode

### 5. Mount Alternative Path

**Locations Where IPC Mount Requests Are Sent:**

Need to add FSKit checks before daemon IPC calls:

```rust
// Before (current):
if mode == Transport::Fuse || mode == Transport::Interpose {
    // Send IPC request to daemon
    daemon_client.mount(request).await?;
}

// After (with FSKit):
match mode {
    Transport::Interpose => {
        // Uses daemon IPC
        daemon_client.mount_interpose(request).await?;
    }
    Transport::Fuse => {
        // May use daemon or standalone
        if standalone {
            fuse_mode.mount_directly()?;
        } else {
            daemon_client.mount_fuse(request).await?;
        }
    }
    Transport::FSKit => {
        // NEW: Always in-process, never daemon
        fskit_mode.mount_directly()?;
    }
}
```

**Files to Check:**

- `crates/ah-cli/src/sandbox.rs` - CLI sandbox command
- `crates/ah-fs-snapshots/src/agentfs.rs` - Provider mount logic
- Any code that calls daemon mount operations

## Test Infrastructure

### 7. Test Harness (`tests/fs-snapshots-test-harness/`)

**Current Files:**

- `src/lib.rs` - Transport selection logic
- `src/agentfs.rs` - AgentFS test scenarios
- `src/scenarios.rs` - Test scenario definitions

**Integration Points:**

- Add FSKit to transport selection in test cases
- Update `#[test_case]` macros to include FSKit variants
- Add FSKit-specific capability checks

**Example:**

```rust
#[test_case(Transport::Interpose, BackstoreSpec::InMemory; "interpose_inmemory")]
#[test_case(Transport::Fuse, BackstoreSpec::InMemory; "fuse_inmemory")]
#[test_case(Transport::FSKit, BackstoreSpec::InMemory; "fskit_inmemory")]
#[cfg(target_os = "macos")]
async fn test_basic_operations(transport: Transport, backstore: BackstoreSpec) {
    let mode: Box<dyn AgentFsMode> = match transport {
        Transport::Interpose => Box::new(InterposeMode::new(backstore)),
        Transport::Fuse => Box::new(FuseMode::new(backstore)),
        Transport::FSKit => Box::new(FSKitMode::new(backstore)),
    };
    // ... test logic
}
```

### 8. Shared Tests (`crates/agentfs/tests/shared_fs_tests.rs`)

**Current State:**
Tests that run against both Interpose and FUSE transports

**Required Changes:**

- Add FSKit transport test cases
- Use `#[cfg(target_os = "macos")]` for FSKit-specific tests
- Add version check for macOS 15.4+

### 9. End-to-End Tests (`crates/agentfs-e2e-tests/`)

**Integration Points:**

- `src/macos/tests.rs` - macOS-specific tests
- `src/lib.rs` - Test harness utilities

**Required Tests:**

- FSKit mount/unmount lifecycle
- FSKit with snapshots and branches
- FSKit with concurrent access
- FSKit fallback when extension not activated

## CLI Layer

### 10. CLI Transport Selection (`--fs-snapshots` Flag)

**Current State:**
Transport selection via `--fs-snapshots` flag with values:

- `agentfs` - Auto-select best AgentFS mode for platform
- `agentfs-fuse` - Explicitly use FUSE transport
- `agentfs-interpose` - Explicitly use Interpose transport (macOS only)

**Required Changes:**

- Add `AgentfsFskit` variant to `FsSnapshotsType` enum in `crates/ah-cli/src/tui.rs`
- Add `AgentfsFskit` variant to `FsProviderArg` enum in `crates/ah-cli/src/sandbox.rs`
- Implement handler in `sandbox.rs` matching the `AgentfsFuse`/`AgentfsInterpose` pattern
- Update `agentfs` (auto) mode to prefer FSKit on macOS 15.4+
- Kebab-case serde will serialize `AgentfsFskit` → `"agentfs-fskit"`

### 11. Sandbox Command (`crates/ah-cli/src/sandbox.rs`)

**Integration Points (line ~1375, ~1435):**

Add handler for `FsProviderArg::AgentfsFskit` following the existing pattern:

```rust
FsProviderArg::AgentfsFskit => {
    #[cfg(all(feature = "agentfs", target_os = "macos"))]
    {
        let provider = ah_fs_snapshots::AgentFsProvider::with_mode(
            ah_fs_snapshots::AgentFsMode::FSKit
        );
        // Check capabilities, prepare workspace, etc.
        // Similar to AgentfsFuse and AgentfsInterpose handlers
    }
    #[cfg(all(feature = "agentfs", not(target_os = "macos")))]
    {
        return Err(anyhow::anyhow!(
            "AgentFS FSKit mode is only supported on macOS 15.4+. \
             Use --fs-snapshots=agentfs-fuse on Linux."
        ));
    }
}
```

## Documentation

### 12. Documentation Files

**Files to Update:**

- `crates/agentfs/README.md` - Add FSKit to transport options
- `crates/agentfs-e2e-tests/README.md` - Add FSKit test examples
- `tests/fs-snapshots-test-harness/README.md` - Add FSKit usage
- `crates/ah-fs-snapshots-daemon/README.md` - Document FSKit (no daemon integration)
- `apps/docs.agent-harbor.com/app/agentfs/page.mdx` - Add FSKit section
- `apps/docs.agent-harbor.com/app/cli/global-flags/page.mdx` - Document `--fs-snapshots=agentfs-fskit`
- `apps/docs.agent-harbor.com/app/cli/commands/agent-start/page.mdx` - Document FSKit option
- `apps/docs.agent-harbor.com/app/cli/commands/agent-sandbox/page.mdx` - Document FSKit option

### 13. Specification Files

**Files to Update:**

- `specs/Public/CLI.md` - Add `agentfs-fskit` to `--fs-snapshots` values
- `specs/Public/AgentFS/AgentFS.md` - Add FSKit overview
- `specs/Public/Repository-Layout.md` - Document FSKit components
- `specs/Public/AgentFS/AgentFS.status.md` - Update with FSKit progress

## Build and Configuration

### 14. Justfile

**Integration Points:**

- Test targets (add FSKit variants)
- Build targets (FSKit-specific builds if needed)
- Integration test targets

**Example Additions:**

```just
# Run shared FS tests with FSKit transport (macOS only)
# Note: Tests use AGENTFS_TRANSPORT env var for low-level transport selection
test-agentfs-fskit:
    AGENTFS_TRANSPORT=fskit cargo nextest run -p agentfs --test shared_fs_tests

# Run all AgentFS transports
test-agentfs-all-transports:
    just test-agentfs-interpose
    just test-agentfs-fuse
    just test-agentfs-fskit

# User-facing CLI uses --fs-snapshots flag instead:
# ah agent sandbox --fs-snapshots=agentfs-fskit -- bash
```

### 15. Test Filesystem Scripts (COMPLETED)

**Files:** (Already integrated in previous commits)

- ✅ `scripts/test-filesystems-config.sh` - FSKit config vars
- ✅ `scripts/create-test-filesystems.sh` - FSKit setup
- ✅ `scripts/check-test-filesystems.sh` - FSKit status check
- ✅ `scripts/cleanup-test-filesystems.sh` - FSKit cleanup

## Summary of Changes

### New Files to Create

1. `crates/agentfs/src/modes/fskit.rs` - FSKitMode implementation
2. Test files for FSKit-specific scenarios

**Note:** No daemon manager needed - FSKit handles mounting in-process

### Files to Modify

1. `crates/agentfs/src/transport.rs` - Add FSKit variant and update `requested_transport()`
2. `crates/agentfs/src/modes/mod.rs` - Export FSKitMode
3. `crates/agentfs/src/lib.rs` - Re-export FSKitMode
4. `crates/ah-fs-snapshots/src/agentfs.rs` - Add FSKit mode with in-process mounting
5. `crates/ah-cli/src/tui.rs` - Add `AgentfsFskit` to `FsSnapshotsType` enum
6. `crates/ah-cli/src/sandbox.rs` - Add `AgentfsFskit` to `FsProviderArg` and implement handler
7. `crates/ah-cli/src/transport.rs` - Add FSKit control transport (if different from FUSE ioctl)
8. Test files across `tests/`, `crates/agentfs/tests/`, etc.
9. Documentation files (READMEs, specs, docs.agent-harbor.com)
10. `Justfile` - FSKit test targets

**Removed from scope:**

- ❌ Daemon types (no FSKit IPC requests needed)
- ❌ FSKit manager in daemon
- ❌ Daemon server FSKit handling
- ❌ Daemon operations for FSKit

### Key Design Decisions

1. **No Daemon IPC**: FSKit mounts are created in-process by unprivileged users, bypassing daemon communication entirely
2. **FSKit only on macOS 15.4+**: Requires platform version check
3. **Extension activation check**: Must verify AgentFSKitExtension is activated before mounting
4. **Disk image lifecycle**: FSKitMode owns the backing disk image creation and cleanup
5. **No special env vars**: Unlike Interpose, FSKit doesn't need DYLD_INSERT_LIBRARIES
6. **Similar to FUSE standalone**: FSKit behaves like FUSE standalone mode (in-process mounting) rather than FUSE daemon mode
7. **Capability support**: FSKit supports most capabilities similar to FUSE

### Testing Strategy

1. Unit tests for Transport enum and FSKitMode
2. Integration tests for FSKit mount/unmount lifecycle
3. Shared tests across all three transports
4. macOS-specific tests with version guards
5. Fallback tests when FSKit unavailable
6. Performance comparison between transports
