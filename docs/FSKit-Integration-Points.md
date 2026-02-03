# FSKit Transport Integration Points

## Overview

This document identifies all locations in the codebase where FSKit needs to be integrated as a third transport option alongside Interpose and FUSE.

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

## Daemon Layer

### 4. Daemon Request Types (`crates/ah-fs-snapshots-daemon/src/types.rs`)

**Current State:**

```rust
pub enum Request {
    MountAgentfsFuse(AgentfsFuseMountRequest),
    UnmountAgentfsFuse(Vec<u8>),
    StatusAgentfsFuse(Vec<u8>),
    MountAgentfsInterpose(AgentfsInterposeMountRequest),
    UnmountAgentfsInterpose(Vec<u8>),
    StatusAgentfsInterpose(Vec<u8>),
    // ...
}

pub enum Response {
    AgentfsFuseStatus(AgentfsFuseStatusData),
    AgentfsInterposeStatus(AgentfsInterposeStatusData),
    // ...
}
```

**Required Changes:**

- Add FSKit mount/unmount/status requests
- Add FSKit status response type
- Define `AgentfsFskitMountRequest` struct
- Define `AgentfsFskitStatusData` struct

**New Types:**

```rust
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentfsFskitMountRequest {
    pub mount_point: Vec<u8>,  // Desired mount path
    pub image_size_mb: u32,     // Backing disk image size
    pub volume_name: Vec<u8>,   // Volume name (optional)
}

#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct AgentfsFskitStatusData {
    pub mounted: bool,
    pub mount_point: Vec<u8>,
    pub disk_device: Vec<u8>,   // e.g., "/dev/disk4"
    pub image_path: Vec<u8>,
}
```

### 5. FSKit Manager (`crates/ah-fs-snapshots-daemon/src/fskit_manager.rs`)

**Current State:** Does not exist

**Required Changes:**

- Create new file following pattern of `fuse_manager.rs` and `interpose_manager.rs`
- Implement mount/unmount/status operations
- Handle disk image lifecycle
- Integrate with daemon server

**Structure:**

```rust
pub struct FSKitManager {
    mounts: Arc<Mutex<HashMap<String, FSKitMount>>>,
}

struct FSKitMount {
    mount_point: PathBuf,
    disk_device: String,      // e.g., "/dev/disk4"
    image_path: PathBuf,
    pid: Option<u32>,         // Extension process PID (if trackable)
}

impl FSKitManager {
    pub async fn mount(&self, req: AgentfsFskitMountRequest) -> Result<String>;
    pub async fn unmount(&self, mount_point: &str) -> Result<()>;
    pub async fn status(&self, mount_point: &str) -> Result<AgentfsFskitStatusData>;
}
```

### 6. Daemon Server Integration (`crates/ah-fs-snapshots-daemon/src/server.rs`)

**Integration Point:** Request handler (around line 100-200)

**Required Changes:**

```rust
match request {
    Request::MountAgentfsFuse(req) => {
        // existing FUSE handling
    }
    Request::MountAgentfsInterpose(req) => {
        // existing Interpose handling
    }
    Request::MountAgentfsFskit(req) => {
        // NEW: FSKit handling
        let manager = self.fskit_manager.lock().await;
        let mount_point = manager.mount(req).await?;
        Response::SuccessWithMountpoint(mount_point.into_bytes())
    }
    // ... unmount and status cases
}
```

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

### 10. CLI Transport Selection (`crates/ah-cli/src/transport.rs`)

**Current State:**
Limited transport selection for CLI commands

**Required Changes:**

- Add `--transport fskit` flag support
- Update transport resolution logic
- Add FSKit to help text

### 11. Sandbox Command (`crates/ah-cli/src/sandbox.rs`)

**Integration Points (line ~1387, ~1446):**

```rust
let provider = match transport {
    Transport::Fuse => {
        ah_fs_snapshots::AgentFsProvider::with_mode(
            ah_fs_snapshots::AgentFsMode::Fuse
        )
    }
    Transport::Interpose => {
        ah_fs_snapshots::AgentFsProvider::with_mode(
            ah_fs_snapshots::AgentFsMode::Interpose
        )
    }
    Transport::FSKit => {
        ah_fs_snapshots::AgentFsProvider::with_mode(
            ah_fs_snapshots::AgentFsMode::FSKit
        )
    }
};
```

## Documentation

### 12. Documentation Files

**Files to Update:**

- `crates/agentfs/README.md` - Add FSKit to transport options
- `crates/agentfs-e2e-tests/README.md` - Add FSKit test examples
- `tests/fs-snapshots-test-harness/README.md` - Add FSKit usage
- `crates/ah-fs-snapshots-daemon/README.md` - Add FSKit manager docs
- `apps/docs.agent-harbor.com/app/agentfs/page.mdx` - Add FSKit section
- `apps/docs.agent-harbor.com/app/cli/global-flags/page.mdx` - Add --transport fskit

### 13. Specification Files

**Files to Update:**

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
test-agentfs-fskit:
    AGENTFS_TRANSPORT=fskit cargo nextest run -p agentfs --test shared_fs_tests

# Run all AgentFS transports
test-agentfs-all-transports:
    just test-agentfs-interpose
    just test-agentfs-fuse
    just test-agentfs-fskit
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
2. `crates/ah-fs-snapshots-daemon/src/fskit_manager.rs` - FSKit manager
3. Test files for FSKit-specific scenarios

### Files to Modify

1. `crates/agentfs/src/transport.rs` - Add FSKit variant
2. `crates/agentfs/src/modes/mod.rs` - Export FSKitMode
3. `crates/agentfs/src/lib.rs` - Re-export FSKitMode
4. `crates/ah-fs-snapshots/src/agentfs.rs` - Add FSKit mode
5. `crates/ah-fs-snapshots-daemon/src/types.rs` - Add FSKit requests
6. `crates/ah-fs-snapshots-daemon/src/server.rs` - Handle FSKit requests
7. `crates/ah-fs-snapshots-daemon/src/operations.rs` - FSKit operations
8. `crates/ah-cli/src/sandbox.rs` - FSKit transport support
9. `crates/ah-cli/src/transport.rs` - FSKit flag handling
10. Test files across `tests/`, `crates/agentfs/tests/`, etc.
11. Documentation files (READMEs, specs, docs.agent-harbor.com)
12. `Justfile` - FSKit test targets

### Key Design Decisions

1. **FSKit only on macOS 15.4+**: Requires platform version check
2. **Extension activation check**: Must verify AgentFSKitExtension is activated before mounting
3. **Disk image lifecycle**: FSKitMode owns the backing disk image creation and cleanup
4. **No special env vars**: Unlike Interpose, FSKit doesn't need DYLD_INSERT_LIBRARIES
5. **Similar to FUSE**: FSKit behaves more like FUSE (mounted FS) than Interpose (injection)
6. **Capability support**: FSKit supports most capabilities except potentially some edge cases

### Testing Strategy

1. Unit tests for Transport enum and FSKitMode
2. Integration tests for FSKit mount/unmount lifecycle
3. Shared tests across all three transports
4. macOS-specific tests with version guards
5. Fallback tests when FSKit unavailable
6. Performance comparison between transports
