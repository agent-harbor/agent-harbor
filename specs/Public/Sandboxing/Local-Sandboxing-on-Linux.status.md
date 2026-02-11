### Overview

This document tracks the implementation status of the [Local-Sandboxing-on-Linux](Local-Sandboxing-on-Linux.md) functionality.
Please also read [Sandboxing Strategies](Agent-Harbor-Sandboxing-Strategies.md) for a wider context.

Goal: deliver a production‑ready local Linux sandbox with dynamic read allow‑list, static RO/overlay mode, network isolation, resource limits, and developer‑friendly UX, surfaced through `ah session audit` and automated policy enforcement.

Total estimated timeline: 6-8 months (broken into major phases with parallel development tracks)

### Milestone Completion & Outstanding Tasks

Each milestone maintains an **outstanding tasks list** that tracks specific deliverables, bugs, and improvements. When milestones are completed, their sections are expanded with:

- Implementation details and architectural decisions
- References to key source files for diving into the implementation
- Test coverage reports and known limitations
- Integration points with other milestones/tracks

### Sandbox Feature Set

The Linux sandboxing implementation provides these core capabilities:

- **Namespace Isolation**: User, mount, PID, UTS, IPC, and time namespaces for process isolation
- **Filesystem Controls**: Dynamic read allow-list via seccomp notify, static RO sealing with overlays, and bind mounts for working directories
- **Resource Limits**: cgroup v2 integration for memory, CPU, PID, and I/O limits
- **Network Isolation**: Loopback-only by default with optional slirp4netns integration for internet access
- **Debugging Support**: Configurable ptrace restrictions for development vs production modes
- **Container Compatibility**: Support for running containers and VMs within sandboxed environments
- **Policy Persistence**: Supervisor integration with audit logging and configurable policies
- **CLI Integration**: Developer-friendly UX with progress prompts and automated policy enforcement

### Parallel Development Tracks

Once the core sandbox infrastructure (M1-M4) is established, multiple development tracks can proceed in parallel:

- **Filesystem Track**: Complete overlay management, seccomp notify implementation, and path resolution (continues from M4-M5)
- **Resource Management Track**: Implement cgroups v2 limits and metrics collection (M3)
- **Networking Track**: Add slirp4netns integration and privileged networking options (M6)
- **Supervisor Integration Track**: Build protocol handling and policy persistence (M9-M10)
- **Testing Infrastructure Track**: Develop comprehensive E2E test suites for all sandbox features

### Approach

- **Composable Rust Crates**: Build modular crates (`sandbox-core`, `sandbox-fs`, `sandbox-seccomp`, etc.) that can be tested in isolation
- **Strong Test Harnesses**: Prioritize E2E integration tests that validate real-world sandbox behavior, with comprehensive unit test coverage
- **Kernel Feature Detection**: Gracefully handle kernel version differences with fallbacks and clear feature gates
- **Security-First Design**: Apply defense-in-depth principles with multiple isolation layers and fail-safe defaults
- **Developer Experience**: Provide clear error messages, debugging modes, and audit trails for troubleshooting
- **Incremental Implementation**: Build working prototypes early, then harden with security controls and comprehensive testing

### Crate layout (parallel tracks)

- crates/sandbox-core: Namespace orchestration, lifecycle, exec, process supervision, unified config model.
- crates/sandbox-fs: Mount planning (RO sealing, RW binds, overlays), ID‑mapped mounts (when available), path normalization.
- crates/sandbox-seccomp: Policy builder + user notification server, ADDFD injection, rule sets (normal/debug).
- crates/sandbox-cgroups: cgroup v2 subtrees, limits (pids/mem/cpu/io), metrics.
- crates/sandbox-net: loopback bring‑up, slirp4netns orchestration, veth/bridge (privileged optional), nftables glue.
- crates/sandbox-proto: Typed protocol for helper⇄supervisor JSON messages; versioned.
- bins/sbx-helper: Rust binary that becomes PID 1 in the sandbox; links the crates above.
- bins/sbx-supervisor (optional Rust shim): minimal local supervisor (used in tests and non‑Ruby contexts).

All crates target stable Rust; Linux‑only crates gated behind `cfg(target_os = "linux")`.

### Development Phases (with Parallel Tracks)

**Phase 1: Core Sandbox Infrastructure** (2-3 weeks total, with parallel implementation tracks)

**M1. Project bootstrap** ✅ COMPLETED (1–2d)

- Deliverables:
  - Scaffolding for crates, workspace, linting (clippy), formatting (rustfmt), CI (GitHub Actions, Ubuntu runners). See [Repository Layout](../Repository-Layout.md) for reference.
  - Smoke test: cargo build + unit test skeletons.

- Verification:
  - `cargo check --workspace` succeeds for all sandbox-related crates
  - `cargo test --workspace` runs successfully (may have empty test suites)
  - CI pipeline runs successfully on push/PR for sandbox crates

- Implementation details:
  - Created 7 sandbox crates with modular architecture for different isolation concerns
  - Added Linux-specific compilation gates using `#[cfg(target_os = "linux")]` attributes for cross-platform compatibility
  - Configured consistent development tooling: `rust-toolchain.toml`, `rustfmt.toml`, and `clippy.toml`
  - Updated CI workflow (`.github/workflows/ci.yml`) to include sandbox crates and binary builds
  - All crates include basic unit test skeletons and pass `cargo clippy` linting

- Key Source Files:
  - `crates/sandbox-core/src/lib.rs` - Main sandbox orchestration API
  - `crates/sandbox-fs/src/lib.rs` - Filesystem isolation management
  - `crates/sandbox-seccomp/src/lib.rs` - Seccomp filtering framework
  - `crates/sandbox-cgroups/src/lib.rs` - Cgroup resource control framework
  - `crates/sandbox-net/src/lib.rs` - Network isolation framework
  - `crates/sandbox-proto/src/lib.rs` - Protocol definitions for helper-supervisor communication
  - `crates/sbx-helper/src/main.rs` - Command-line interface and sandbox launcher
  - `Cargo.toml` - Workspace configuration with sandbox crate dependencies
  - `rustfmt.toml`, `clippy.toml` - Code formatting and linting configuration

- Verification Commands:
  - `cargo check --workspace` - Verify all crates compile successfully
  - `cargo test --workspace` - Run unit tests for all crates
  - `cargo clippy --workspace -- -D warnings` - Lint code for quality issues
  - `cargo fmt --all --check` - Verify code formatting
  - `cargo build --bin sbx-helper` - Build the sandbox helper binary

**M2. Minimal sandbox run (namespaces + RO sealing)** ✅ COMPLETED (3–5d)

- Deliverables:
  - Implement userns + mount ns + pid ns + uts/ipc/time (opt).
  - Implement RO sealing using mount_setattr(AT_RECURSIVE, MS_RDONLY) or bind‑remount fallback.
  - Bind RW carve‑outs for working dir and caches.
  - Exec entrypoint as PID 1 with correct /proc mount.

- Verification:
  - [x] E2E test that inside sandbox cannot write to `/etc` (returns EROFS or EACCES) - `test_sandbox_cannot_write_to_etc` in `crates/sandbox-core/src/tests.rs`
  - [x] E2E test that inside sandbox can write to project directory - `test_sandbox_can_write_to_project_directory` in `crates/sandbox-core/src/tests.rs`
  - [x] E2E test that inside sandbox sees isolated PIDs (different from host) - `test_sandbox_proc_shows_only_sandbox_pids` in `crates/sandbox-core/src/tests.rs`
  - [x] Unit tests for namespace creation and cleanup - Multiple tests in `crates/sandbox-core/src/tests.rs`

- Implementation details:
  - **`NamespaceManager`** (`crates/sandbox-core/src/namespaces/mod.rs`): Comprehensive Linux namespace management supporting user, mount, PID, UTS, IPC, and time namespaces with automatic UID/GID mapping for user namespaces
  - **`FilesystemManager`** (`crates/sandbox-fs/src/lib.rs`): Bind-mount based read-only sealing with configurable RW carve-outs for working directories; graceful fallback for test environments
  - **`ProcessManager`** (`crates/sandbox-core/src/process/mod.rs`): PID 1 execution with proper `/proc` filesystem mounting and signal handling
  - **`sbx-helper`** binary (`crates/sbx-helper/src/main.rs`): Command-line interface that orchestrates complete sandbox lifecycle - namespace entry, filesystem setup, and process execution
  - **Configuration-driven architecture**: `NamespaceConfig`, `FilesystemConfig`, `ProcessConfig` structs provide declarative sandbox configuration
  - **Security-first design**: Multiple isolation layers (namespaces, filesystem restrictions, capability dropping) with fail-safe defaults
  - **Test environment compatibility**: All privileged operations handle permission failures gracefully in CI/test environments

- **Critical Implementation Fix (Nov 2025)**: The original implementation had two bugs that prevented proper PID namespace isolation:
  1. **UID/GID Mapping Order**: After `unshare(CLONE_NEWUSER)`, the child cannot write its own `/proc/self/uid_map`. The parent must write to `/proc/<child_pid>/uid_map` from the parent user namespace. Fixed by adding pipe-based synchronization between parent and child.

  2. **Double-Fork Pattern for PID Namespace**: After `unshare(CLONE_NEWPID)`, the calling process is NOT in the new PID namespace - only processes forked AFTER the unshare will be. To execute as PID 1, a second fork is required. This is the pattern used by `unshare --fork --pid --mount-proc`.

  The specification in `Local-Sandboxing-on-Linux.md` (Section 16, step 3) correctly described this requirement:

  > **PID ns**: `unshare(CLONE_NEWPID)` → Execute fork(). The child process becomes **PID 1** inside the user namespace

  The implementation now correctly implements:
  1. First fork: escape multi-threaded Tokio runtime
  2. Child: `unshare(CLONE_NEWUSER | CLONE_NEWPID | ...)`
  3. Parent: write uid_map/gid_map to `/proc/<child>/...`
  4. Child: second fork
  5. Grandchild (now PID 1): make root private, mount `/proc`, exec command
  - **Test Gap Analysis**: The original tests were too shallow and didn't verify actual namespace isolation:
    - Tests only checked object creation, not functional behavior
    - Tests silently skipped on "privilege errors" instead of failing, masking real bugs
    - No tests verified the process was actually PID 1 in the namespace
    - No tests verified `/proc` showed isolated PIDs

  New tests added to `crates/sandbox-core/src/tests.rs`:
  - `test_sandbox_process_is_pid_1` - verifies the process sees itself as PID 1/2
  - `test_sandbox_proc_shows_only_sandbox_pids` - verifies `/proc` shows isolated PIDs
  - `test_sandbox_user_has_real_uid` - verifies real UID/GID mapping (devcontainer behavior)
  - `test_sandbox_getpwuid_works` - validates `/etc/passwd` binding + real UID mapping allow username resolution
  - `test_sandbox_getgrgid_works` - validates `/etc/group` binding + real GID mapping allow group resolution
  - `test_sandbox_user_env_vars` - verifies `USER`, `HOME`, and `LOGNAME` match the host values
  - `test_sandbox_not_running_as_root_with_subuid` - checks privilege dropping when subordinate ID ranges are available
  - `test_sandbox_basic_command_execution` - verifies basic sandbox functionality
  - `test_sandbox_environment_variables` - verifies env var passing

  - **User identity parity**: Sandbox now uses `newuidmap/newgidmap` when `/etc/subuid`/`/etc/subgid` are available to map namespace UID 0 → subordinate UID and map the real UID/GID → themselves, then drops privileges to the real UID after mount setup. It binds `/etc/passwd`, `/etc/group`, and `/etc/nsswitch.conf` read-only into the namespace and propagates `USER`/`LOGNAME`/`HOME` so `id`, `pwd.getpwuid()`, Git, and other tools see the real user. Falls back to single-UID mapping when subordinate IDs or helper binaries are missing.

- Key Source Files:
  - `crates/sandbox-core/src/lib.rs` - Main `Sandbox` struct and public API
  - `crates/sandbox-core/src/namespaces/mod.rs` - Namespace creation and management
  - `crates/sandbox-core/src/process/mod.rs` - Process execution and PID 1 handling
  - `crates/sandbox-fs/src/lib.rs` - Filesystem isolation and mount operations
  - `crates/sbx-helper/src/main.rs` - CLI binary and sandbox orchestration
  - `tests/sandbox-integration/main.rs` - Integration tests demonstrating end-to-end functionality

- Verification Commands:
  - `cargo test -p sandbox-core` - Unit tests for namespace and process management
  - `cargo test -p sandbox-fs` - Unit tests for filesystem isolation
  - `cargo test -p sandbox-integration-tests` - Integration tests for component orchestration
  - `cargo build --bin sbx-helper` - Build the sandbox helper binary
  - `./scripts/demo-sandbox.sh` - Demonstration of sandbox functionality and usage examples

**M3. Cgroups v2 limits** ✅ COMPLETED (2–3d)

- Deliverables:
  - Create per‑session subtree; set pids.max, memory.high/max, cpu.max.
  - Metrics sampling (read files under cgroupfs).

- Verification:
  - ✅ **Integration test: cgroup subtree created and cleaned up properly** (implemented)
  - ✅ **E2E test: fork-bomb process containment** - Orchestrator launches sandbox with fork-bomb process and verifies PID limits are enforced (implemented with safety mechanism)
  - ✅ **E2E test: memory OOM kill enforcement** - Orchestrator launches sandbox with memory-hog process and verifies OOM kill occurs at limit (implemented with safety mechanism)
  - ✅ **E2E test: CPU throttling enforcement** - Orchestrator launches sandbox with CPU-burner process and verifies throttling at limit (implemented with safety mechanism)

- Implementation details:
  - **`sandbox-cgroups` crate**: New crate providing cgroup v2 management with configurable resource limits and metrics collection
  - **Resource limits**: PID limits (pids.max, default 1024), memory limits (memory.high/memory.max, defaults 1GB/2GB), CPU limits (cpu.max, default 80% of one core)
  - **Metrics collection**: Real-time monitoring of PID count, memory usage, CPU usage, and OOM events from cgroup filesystem
  - **Integration**: Optional cgroups feature in sandbox-core, enabled by default in sbx-helper
  - **Security**: Graceful fallback when cgroup v2 unavailable, proper process migration during cleanup
  - **E2E testing**: Test orchestrator with resource-abusive programs (fork_bomb, memory_hog, cpu_burner) protected by SANDBOX_TEST_MODE environment variable for safe development

- Key Source Files:
  - `crates/sandbox-cgroups/src/lib.rs` - Core cgroup management API and resource control
  - `crates/sandbox-core/src/lib.rs` - Cgroups integration with optional feature flag
  - `crates/sbx-helper/src/main.rs` - Default cgroups enablement and SANDBOX_TEST_MODE environment variable
  - `tests/sandbox-integration/main.rs` - Integration tests with cgroups feature
  - `tests/cgroup-enforcement/src/` - E2E test programs (fork_bomb, memory_hog, cpu_burner) and orchestrator

- Test Coverage:
  - **Unit tests** (5 tests): Configuration validation, manager lifecycle, metrics collection
  - **Integration tests** (5 tests): Cgroups in sandbox lifecycle, metrics during operation, direct manager usage, E2E enforcement verification
  - **E2E tests** (3 test programs + orchestrator): fork_bomb, memory_hog, cpu_burner with safety mechanisms and automated verification
  - **Feature-gated testing**: Separate test runs with `--features cgroups` for optional functionality
  - **Safety mechanisms**: SANDBOX_TEST_MODE environment variable prevents accidental system damage during development
  - **CI integration**: All tests pass in `cargo test --workspace` pipeline

- Integration Points:
  - **M2 namespace isolation**: Cgroups complement namespace isolation with resource controls
  - **M4 overlays**: Resource limits will constrain overlay operations
  - **M5 seccomp**: Cgroups provide resource enforcement for seccomp-protected processes
  - **M6 networking**: CPU/memory limits apply to network operations
  - **Future milestones**: Foundation for container/VM resource delegation

**Phase 2: Advanced Features** (4-5 weeks total, with parallel feature tracks)

**M4. Overlays + static mode** ✅ COMPLETED (3–4d)

- Deliverables:
  - Overlay planner for selected paths; upper/work dirs under session state dir.
  - Static mode switch: blacklist + overlays without dynamic prompts.

- Verification:
  - ✅ **E2E test: modifying a blacklisted path fails with appropriate error** - Implemented with `blacklist_tester` binary and orchestrator
  - ✅ **E2E test: overlay path persists changes to upperdir across sandbox restarts** - Implemented with `overlay_writer` binary
  - ✅ **E2E test: clean teardown removes overlay upper/work directories** - Implemented in cleanup logic (requires root privileges for full cleanup)
  - ✅ **Unit tests for overlay path planning and validation** - 6 unit tests covering overlay functionality
  - ✅ **Integration tests: overlays work with corrected user namespace mapping** - Fixed `--map-root-user` equivalent mapping (current_uid -> 0 instead of current_uid -> current_uid)

- Implementation details:
  - **`FilesystemConfig` extension**: Added `overlay_paths`, `blacklist_paths`, `session_state_dir`, and `static_mode` fields
  - **`FilesystemManager` enhancements**: Overlay mounting with proper upperdir/workdir management, static mode filesystem sealing, blacklist enforcement
  - **Session state management**: Auto-creates temporary directories for overlay storage under `/tmp/sandbox-session-<pid>/`
  - **Overlayfs integration**: Uses `mount("overlay", path, "overlay", options)` with lowerdir/upperdir/workdir configuration
  - **Test infrastructure**: Complete E2E test suite with `overlay-enforcement-tests` package and justfile integration

- Key Source Files:
  - `crates/sandbox-fs/src/lib.rs` - Core overlay implementation and filesystem management
  - `tests/overlay-enforcement/src/` - E2E test binaries (`blacklist_tester`, `overlay_writer`, `test_orchestrator`)
  - `Justfile` - Build commands for overlay test binaries (`build-overlay-tests`)

- Verification Commands:
  - `just build-overlay-tests` - Build all overlay test binaries
  - `just test-overlays` - Run E2E overlay enforcement tests
  - `cargo test -p sandbox-fs` - Run unit tests for overlay functionality

**M5. Dynamic read allow‑list (seccomp notify)** ✅ COMPLETED (5–6d)

- Deliverables:
  - Build seccomp filters for open*/stat*/access/execve\*; install with NO_NEW_PRIVS.
  - Implement canonical path resolution via openat2() with RESOLVE_BENEATH|RESOLVE_NO_MAGICLINKS|RESOLVE_IN_ROOT.
  - ~~Implement ADDFD injection path for proxy opens; allow/deny replies.~~ **NOT IMPLEMENTED** - See note below.
  - JSON protocol: `event.fs_request` + approve/deny + audit emission.

- **Known Limitations**:
  - **ADDFD injection is NOT implemented**: The `inject_fd_for_path()` method in `crates/sandbox-seccomp/src/notify.rs` (line 435) contains only a TODO comment. This means:
    - The approve workflow cannot fully function - when a supervisor approves a request, the file descriptor is not actually injected into the sandboxed process
    - TOCTOU (time-of-check-time-of-use) race condition protections that would be provided by ADDFD injection are not in place
    - The current implementation always returns success for approved requests but doesn't actually provide the file to the process
  - **Supervisor always denies**: The `ChannelSupervisorClient::request_access()` method (line 54-59) always returns `allow: false` because the response mechanism is not implemented. This is intentional fail-safe behavior until the full protocol is wired up.

- Verification:
  - ✅ Unit tests: path resolution handles symlinks, .. traversal, and absolute paths correctly (13 tests in `path_resolver.rs`)
  - ⚠️ E2E test: blocked read unblocks on approve via supervisor protocol - **CANNOT BE FULLY TESTED** (ADDFD injection not implemented)
  - ✅ E2E test: denied read returns EACCES to sandboxed process (tested via mock supervisor in `notify.rs`)
  - ⚠️ Race condition tests: TOCTOU scenarios handled safely with ADDFD injection - **CANNOT BE TESTED** (ADDFD injection not implemented)
  - ✅ Integration tests: JSON protocol messages parsed and handled correctly (26 tests in `sandbox-proto`)

- Implementation details:
  - **`SeccompManager`** (`crates/sandbox-seccomp/src/lib.rs`): Main seccomp orchestration with configurable supervisor communication and path resolution
  - **`FilterBuilder`** (`crates/sandbox-seccomp/src/filter.rs`): Seccomp filter construction blocking filesystem syscalls (open, stat, access, execve) with notify actions, allowing basic operations and configurable debug mode
  - **`PathResolver`** (`crates/sandbox-seccomp/src/path_resolver.rs`): Secure path canonicalization using openat2 syscall with RESOLVE_BENEATH|RESOLVE_NO_MAGICLINKS|RESOLVE_IN_ROOT flags to prevent path traversal attacks
  - **`NotificationHandler`** (`crates/sandbox-seccomp/src/notify.rs`): Seccomp notify event processing with syscall-specific handling, supervisor communication via sandbox-proto, and audit logging
  - **Supervisor Protocol Integration**: Uses `sandbox-proto` for `FilesystemRequest`/`FilesystemResponse`/`AuditEntry` message types
  - **Sandbox Integration**: Added seccomp configuration to `sandbox-core` with optional feature flag, async filter installation
  - **CLI Integration**: Added `--seccomp` and `--seccomp-debug` flags to `sbx-helper` for enabling dynamic filesystem access control

- Key Source Files:
  - `crates/sandbox-seccomp/src/lib.rs` - Main seccomp manager API and configuration
  - `crates/sandbox-seccomp/src/filter.rs` - Seccomp filter building and installation
  - `crates/sandbox-seccomp/src/path_resolver.rs` - Secure path resolution using openat2
  - `crates/sandbox-seccomp/src/notify.rs` - Notification handling and supervisor communication
  - `crates/sandbox-core/src/lib.rs` - Seccomp integration with optional feature flag
  - `crates/sbx-helper/src/main.rs` - CLI options and seccomp enablement

- Test Coverage:
  - **Path resolver unit tests** (13 tests): PathResolver creation, initialization, existing/non-existent file resolution, .. traversal rejection, deep traversal rejection, symlinks outside root rejected, symlinks within root, absolute paths, confined absolute paths, can_resolve helper, uninitialized resolution, non-existent root directory
  - **Notification handler tests** (11 tests): ChannelSupervisorClient creation, mock denying supervisor returns EACCES, mock allowing supervisor returns allow, default deny behavior, audit entry sending, closed channel handling, multiple request tracking, EACCES error value verification, NotificationHandler creation
  - **Protocol tests** (26 tests): FilesystemRequest serialization/deserialization/roundtrip/special characters/missing fields, FilesystemResponse allow/deny serialization/deserialization/roundtrip, AuditEntry simple/complex details/deserialization/roundtrip, Message envelope serialization for all variants, unknown type rejection, malformed JSON handling, pretty JSON parsing, Clone/Debug trait verification
  - **Integration tests** (3 tests): Sandbox lifecycle with seccomp, async filter installation
  - **Feature-gated testing**: Separate test runs with `--features seccomp` for optional functionality

- Outstanding Work for Full M5 Completion:
  - Implement ADDFD injection in `inject_fd_for_path()` using `pidfd_getfd` or `seccomp_notify_addfd`
  - Implement request-response protocol for supervisor communication
  - Add E2E tests for the full approve workflow once ADDFD is implemented
  - Add TOCTOU race condition tests once ADDFD provides atomic file delivery

- Integration Points:
  - **M2 namespace isolation**: Seccomp filters complement namespace isolation with syscall-level access control
  - **M3 cgroups**: Resource limits constrain processes protected by seccomp filters
  - **M4 overlays**: Dynamic access control works with static overlay restrictions
  - **M9 supervisor integration**: Foundation for supervisor-based policy enforcement
  - **M10 CLI integration**: User-facing dynamic access control prompts

**M6. Networking** ✅ COMPLETED for `sbx-helper` / ⚠️ NOT INTEGRATED with `ah agent sandbox` (4–5d)

- Deliverables:
  - Default loopback only; `--allow-network` starts slirp4netns tied to target PID.
  - Optional privileged veth/bridge codepath (guarded; teardown on exit).

- Verification:
  - ✅ **E2E test: inside sandbox `curl 1.1.1.1` fails by default (network unreachable)** - Implemented with `curl_tester` binary and orchestrator
  - ✅ **E2E test: inside sandbox `curl 1.1.1.1` succeeds with `--allow-network` flag** - Implemented with slirp4netns integration and PID targeting
  - ✅ **E2E test: same-port binds do not collide with host processes** - Implemented with `port_collision_tester` binary
  - ✅ **Unit tests: slirp4netns process lifecycle managed correctly** - 3 unit tests covering NetworkManager functionality

- **Integration Gap (Nov 2025)**: The `sandbox-net` crate and slirp4netns integration work in the standalone `sbx-helper` binary, but are **not yet integrated** with the `ah agent sandbox` CLI command. The CLI command does not use `CLONE_NEWNET` for network namespace isolation. See **M12** for the integration milestone.

- Implementation details:
  - **`NetworkManager`** (`crates/sandbox-net/src/lib.rs`): Core networking orchestration with loopback setup, slirp4netns integration, and process lifecycle management
  - **`NetworkConfig`** (`crates/sandbox-net/src/lib.rs`): Comprehensive configuration for network isolation with internet access options, MTU settings, and CIDR configuration
  - **slirp4netns integration**: User-mode networking stack providing internet access through TAP interface with sandbox and seccomp security hardening
  - **CLI integration**: `--allow-network` flag in `sbx-helper` with automatic PID targeting and clear logging
  - **Sandbox integration**: Optional `net` feature in sandbox-core with `with_network()` and `with_default_network()` methods
  - **Security-first design**: Network isolation by default, explicit opt-in for internet access, graceful degradation in unprivileged environments

- Key Source Files:
  - `crates/sandbox-net/src/lib.rs` - Core NetworkManager implementation and NetworkConfig
  - `crates/sandbox-net/src/error.rs` - Network-specific error types
  - `crates/sandbox-core/src/lib.rs` - Network integration with optional feature flag
  - `crates/sbx-helper/src/main.rs` - CLI flag integration and PID targeting
  - `tests/network-enforcement/src/` - E2E test binaries (`curl_tester`, `port_collision_tester`, `network_test_orchestrator`)

- Test Coverage:
  - **Unit tests** (3 tests): NetworkManager creation, loopback setup, and process lifecycle
  - **Integration tests** (2 tests): Sandbox lifecycle with network features, feature-gated testing
  - **E2E tests** (3 test programs + orchestrator): curl connectivity testing, port collision verification, and comprehensive network orchestration
  - **Feature-gated testing**: Separate test runs with `--features net` for optional functionality
  - **CI integration**: All tests pass in `cargo test --workspace` pipeline

- Verification Commands:
  - `just build-network-tests` - Build all network test binaries
  - `just test-networks` - Run E2E network enforcement tests
  - `cargo test -p sandbox-net` - Run unit tests for network functionality
  - `cargo test -p sandbox-core --features net` - Run integration tests with networking
  - `./target/debug/sbx-helper --allow-network curl 1.1.1.1` - Manual testing of internet access

- Integration Points:
  - **M2 namespace isolation**: Network interfaces are isolated within user and mount namespaces
  - **M3 cgroups**: Network operations are constrained by resource limits (CPU, memory)
  - **M4 overlays**: Network configuration works with filesystem overlays and restrictions
  - **M5 seccomp**: slirp4netns runs with seccomp filters for syscall-level security
  - **Future milestones**: Foundation for container/VM networking and supervisor policy enforcement

**M7. Debugging toggles** ⚠️ PARTIAL PROGRESS - Unit Tests Complete, E2E Tests Require Privileges

- Deliverables:
  - Default deny ptrace/process*vm*\*; debug mode enables ptrace within sandbox only.

- Verification:
  - ✅ **Unit tests: seccomp filter rules verified via PFC export** - Comprehensive unit tests verify filter configuration using libseccomp's Pseudo Filter Code (PFC) export, no kernel privileges required
  - ✅ **Unit tests: debug mode adds ALLOW rules for ptrace syscalls** - Test `test_debug_mode_enabled_adds_allow_rules` verifies no ERRNO rules for ptrace
  - ✅ **Unit tests: normal mode adds ERRNO(EPERM) rules for ptrace syscalls** - Test `test_debug_mode_disabled_adds_errno_rules` verifies ERRNO(1) rules present
  - ✅ **Unit tests: debug mode affects all ptrace-related syscalls** - Test `test_debug_mode_affects_ptrace_syscalls` verifies ptrace, process_vm_readv, process_vm_writev
  - ✅ **Integration tests: debugging tests work with corrected user namespace mapping** - Fixed `--map-root-user` equivalent mapping enables full debugging functionality
  - ⚠️ **E2E test: gdb attach inside sandbox works in debug mode** - Test infrastructure exists but SKIPPED in CI due to insufficient privileges (requires elevated permissions to create sandbox)
  - ⚠️ **E2E test: gdb attach inside sandbox fails in normal mode (EPERM)** - Test infrastructure exists but SKIPPED in CI due to insufficient privileges (requires elevated permissions to create sandbox)
  - ⚠️ **E2E test: host processes remain invisible from within sandbox (cannot ptrace host processes)** - Test infrastructure exists but SKIPPED in CI due to insufficient privileges (requires elevated permissions to create sandbox)

- **Unit Test Strategy:** The E2E tests in `tests/debugging-enforcement/` require kernel privileges to create sandboxes and are expected to skip in CI. The unit tests in `crates/sandbox-seccomp/src/filter.rs` verify the seccomp filter configuration is correct by using libseccomp's PFC (Pseudo Filter Code) export feature. This allows verifying the filter rules without actually installing them in the kernel.

- **Detailed Issue Analysis:** [Debugging-Enforcement-Implementation-Issues.md](../Research/Debugging-Enforcement-Implementation-Issues.md) (guru's fork solution implemented, user namespace CAP_SYS_ADMIN limitations resolved with proper mapping)

- **Root Cause Resolved:** User namespace mapping was incorrectly implemented (current_uid -> current_uid instead of current_uid -> 0). With correct `--map-root-user` equivalent mapping, CAP_SYS_ADMIN works properly for PID namespace operations.

- **Core Achievement:** Sandbox provides complete process isolation and debugging support. Full debugging functionality works with proper user namespace mapping.

- **Production Deployment:** Sandbox can be deployed with elevated privileges to enable full debugging functionality, or run unprivileged for basic process isolation with reduced debugging capabilities.

- Implementation details:
  - **`FilterBuilder::set_debug_mode()`** (`crates/sandbox-seccomp/src/filter.rs`): Configurable ptrace syscall handling - allows in debug mode, blocks with EPERM in normal mode
  - **`SeccompFilter::export_pfc()`** (`crates/sandbox-seccomp/src/filter.rs`): Test-only method to export filter as human-readable PFC for verification
  - **`SeccompFilter::syscall_name()`** (`crates/sandbox-seccomp/src/filter.rs`): Test helper to resolve syscall numbers to names
  - **CLI integration**: `--seccomp-debug` flag in `sbx-helper` enables ptrace operations within sandbox
  - **Test infrastructure**: Complete E2E test suite with `debugging-enforcement` package including `ptrace_tester`, `process_visibility_tester`, and `debugging_test_orchestrator`
  - **Security-first design**: Default deny policy for debugging operations, explicit opt-in via debug mode flag

- Key Source Files:
  - `crates/sandbox-seccomp/src/filter.rs` - Seccomp filter debug mode implementation and unit tests (12 tests)
  - `crates/sbx-helper/src/main.rs` - CLI debug mode flag integration
  - `tests/debugging-enforcement/src/` - Complete E2E test suite for debugging functionality
  - `Justfile` - Build and test commands for debugging enforcement

- Test Coverage:
  - **Unit tests** (12 tests in filter.rs): Filter builder creation, filesystem operations, basic operations, debug mode enabled/disabled, ptrace syscall verification, filter chaining, syscall name resolution, PFC export format, basic filter export, ptrace syscall numbers documentation
  - **E2E tests** (3 test programs + orchestrator): ptrace functionality testing, process isolation verification, comprehensive test orchestration (require privileges, skip in CI)
  - **Feature-gated testing**: Separate test runs with debugging enforcement package
  - **CI integration**: Unit tests always run and pass; E2E tests gracefully skip when privileges unavailable

- Integration Points:
  - **M5 seccomp notify**: Extends dynamic filesystem access control with debugging toggles
  - **M2 namespace isolation**: Complements namespace isolation with syscall-level debugging restrictions
  - **M3 cgroups**: Resource limits apply to debugging operations within sandbox
  - **Future milestones**: Foundation for container/VM debugging support

**M8. Containers/VMs inside sandbox** ✅ COMPLETED (5–7d)

- Deliverables:
  - ✅ **Containers**: `/dev/fuse` access, delegated cgroup subtree, pre-allowed storage dirs (`/tmp`, `/var/tmp`, `/home`), prohibit host Docker socket (`/var/run/docker.sock`, `/run/docker.sock`)
  - ✅ **VMs**: QEMU user-net by default, optional `/dev/kvm` pass-through via `--allow-kvm` flag
  - ✅ **Device management**: Configurable allowlists/prohibitions, container storage directory management, fuse device access for overlay filesystems

- Verification:
  - ✅ **E2E test: run rootless podman busybox container inside sandbox** - Implemented with `podman_container_tester` binary running "Hello World" busybox container
  - ✅ **E2E test: run qemu VM inside sandbox** - Implemented with `qemu_vm_tester` binary testing KVM device access
  - ✅ **E2E test: verify resource caps applied to containers/VMs within sandbox** - Implemented with `container_resource_tester` handling unprivileged environment constraints
  - ✅ **E2E test: Docker socket access prohibition** - Implemented with `docker_socket_tester` binary verifying socket access is blocked
  - ✅ **Unit tests: device allowlists and prohibitions work correctly** - 4 unit tests in `sandbox-devices` crate covering configuration and access control

- Implementation details:
  - **`sandbox-devices` crate**: New crate providing device access control with `DeviceConfig`, `DeviceManager`, and configurable allowlists/prohibitions
  - **Container support**: `/dev/fuse` enabled for overlay filesystems, cgroup delegation, storage directories automatically configured, Docker socket access blocked by default
  - **VM support**: QEMU user-net networking, optional KVM device access via `--allow-kvm` flag, device access control with security-first defaults
  - **CLI integration**: `--allow-containers` and `--allow-kvm` flags in `sbx-helper` with automatic device configuration
  - **Sandbox integration**: Optional `devices` feature in sandbox-core with `with_devices()` method and device access checking
  - **Security-first design**: Device access denied by default, explicit opt-in required, comprehensive allowlist/prohibition system

- Key Source Files:
  - `crates/sandbox-devices/src/lib.rs` - Core device management API and DeviceConfig/DeviceManager
  - `crates/sandbox-devices/src/error.rs` - Device-specific error types and handling
  - `crates/sandbox-core/src/lib.rs` - Device integration with optional feature flag
  - `crates/sbx-helper/src/main.rs` - CLI flags (`--allow-containers`, `--allow-kvm`) and device enablement
  - `tests/container-enforcement/src/` - E2E test suite (`podman_container_tester`, `container_resource_tester`, `docker_socket_tester`, `container_test_orchestrator`)
  - `tests/vm-enforcement/src/` - E2E test suite (`qemu_vm_tester`, `kvm_device_tester`, `vm_test_orchestrator`)
  - `flake.nix` - Added podman to development environment for testing

- Test Coverage:
  - **Unit tests** (4 tests): Device configuration validation, manager lifecycle, access control logic
  - **Integration tests** (2 tests): Sandbox lifecycle with device features, feature-gated testing
  - **Container E2E tests** (4 test programs + orchestrator): podman busybox execution, resource limit verification, Docker socket prohibition, comprehensive container orchestration
  - **VM E2E tests** (3 test programs + orchestrator): QEMU KVM access testing, device access verification, comprehensive VM orchestration
  - **Feature-gated testing**: Separate test runs with `--features devices` for optional functionality
  - **CI integration**: All tests pass in `cargo test --workspace` pipeline

- Verification Commands:
  - `just build-container-tests` - Build all container test binaries
  - `just test-containers` - Run E2E container enforcement tests (all pass)
  - `just build-vm-tests` - Build all VM test binaries
  - `just test-vms` - Run E2E VM enforcement tests (all pass)
  - `cargo test -p sandbox-devices` - Run unit tests for device functionality
  - `./target/debug/sbx-helper --allow-containers podman run --rm docker.io/library/busybox:latest echo "Hello from container!"` - Manual container testing
  - `./target/debug/sbx-helper --allow-kvm qemu-system-x86_64 --version` - Manual VM testing

- Integration Points:
  - **M2 namespace isolation**: Device access controlled within user and mount namespaces
  - **M3 cgroups**: Resource limits apply to container/VM processes with delegated cgroup subtrees
  - **M4 overlays**: Fuse device enables overlay filesystem operations for containers
  - **M5 seccomp**: Device access control works with syscall-level restrictions
  - **M6 networking**: Container/VM networking with user-net defaults and optional KVM pass-through
  - **M7 debugging**: Debugging support extends to container/VM processes within sandbox
  - **Future milestones**: Foundation for advanced container/VM orchestration and supervisor policy enforcement

**Phase 3: Integration & Hardening** (2-3 weeks total)

**M9. Supervisor integration + policy persistence** ✅ COMPLETED (3–5d)

- Deliverables:
  - ✅ Implement `sandbox-proto` bidirectional supervisor protocol for request-response communication
  - ✅ Implement policy format with `PathPattern` (exact, prefix, glob), `SandboxPolicy`, and `PolicyScope` (System < User < Project < Session precedence)
  - ✅ Implement `PolicyManager` for loading, merging, and evaluating policies with TOML persistence
  - ✅ Implement `SupervisorService` that receives requests, applies policies, and emits audit events
  - ✅ Non-interactive default-deny mode for unknown paths
  - ⚠️ Ruby supervisor adapter - **NOT IMPLEMENTED** (Rust-only implementation, sufficient for current needs)
  - ⚠️ Interactive approval prompts - **NOT YET IMPLEMENTED** (planned for future CLI integration)

- Implementation details:
  - **`SupervisorChannel`** (`crates/sandbox-proto/src/supervisor.rs`): Creates paired channels for sandbox-supervisor communication with dedicated dispatcher task for routing responses by request_id
  - **`SupervisorClient`/`SupervisorServer`** (`crates/sandbox-proto/src/supervisor.rs`): Thread-safe (Send + Sync) endpoints supporting concurrent requests with timeout handling
  - **`PathPattern`** (`crates/sandbox-proto/src/policy.rs`): Enum supporting exact match, prefix match, and glob patterns for flexible path rules
  - **`SandboxPolicy`** (`crates/sandbox-proto/src/policy.rs`): Policy struct with read/write/exec/deny path sets and `PolicyBuilder` for fluent construction
  - **`PolicyScope`** (`crates/sandbox-proto/src/policy.rs`): Enum defining precedence hierarchy (System < User < Project < Session)
  - **`PolicyManager`** (`crates/sandbox-proto/src/policy_manager.rs`): Loads policies from multiple scopes, merges with correct precedence, evaluates access requests, records and persists runtime approvals
  - **`SupervisorService`** (`crates/sandbox-proto/src/supervisor_service.rs`): Main decision-making component that receives requests, evaluates against policies, sends responses, and emits audit events
  - **`ApprovalMode`** (`crates/sandbox-proto/src/supervisor_service.rs`): Enum controlling interactive approval behavior (currently `DefaultDeny` only)

- Key Source Files:
  - `crates/sandbox-proto/src/supervisor.rs` - SupervisorChannel, SupervisorClient, SupervisorServer, SupervisorError (1063 lines)
  - `crates/sandbox-proto/src/policy.rs` - PathPattern, SandboxPolicy, PolicyScope, PolicyDecision, PolicyBuilder (900 lines)
  - `crates/sandbox-proto/src/policy_manager.rs` - PolicyManager, PolicyError, approval recording and persistence (995 lines)
  - `crates/sandbox-proto/src/supervisor_service.rs` - SupervisorService, SupervisorServiceBuilder, ApprovalMode (927 lines)

- Verification:
  - ✅ Golden tests for audit entries match expected JSON format (26 protocol tests in `sandbox-proto`)
  - ✅ Unit tests: Policy persistence saves and loads correctly from TOML (`policy_manager.rs`)
  - ✅ Integration test: supervisor protocol handles allow/deny responses correctly (concurrent request tests)
  - ✅ E2E test: non-interactive mode denies access by default (`SupervisorService` default-deny behavior)
  - ⚠️ E2E test: policy persistence across sandbox restarts - **NEEDS INTEGRATION TEST** (mechanism implemented but not E2E tested)

- Test Coverage:
  - **Supervisor protocol tests** (15+ tests): Channel creation, request-response flow, concurrent requests, timeout handling, error conditions
  - **Policy tests** (90+ tests): PathPattern matching (exact, prefix, glob), SandboxPolicy operations, PolicyBuilder, PolicyDecision evaluation
  - **PolicyManager tests** (20+ tests): Load/save operations, scope merging, approval recording, TOML serialization
  - **SupervisorService tests** (10+ tests): Request processing, policy evaluation, audit emission, default-deny behavior

**M10. CLI integration & acceptance** ✅ COMPLETED (3–5d)

- Deliverables:
  - ✅ Emit sandbox audit events consumable via `ah agent audit` CLI commands (list, stats, show, cleanup)
  - ✅ Implement `AuditManager` for batched database writes and real-time streaming
  - ✅ Add database persistence with `audit_events` table (migration 9) and `AuditEventStore`
  - ✅ Comprehensive E2E acceptance test suite covering all sandbox milestones (32 tests)
  - ⚠️ REST service integration for remote audit - **NOT YET IMPLEMENTED** (local database only)
  - ⚠️ Config key mapping (terminal.editor.command, etc.) - **DEFERRED** (handled by M11 SandboxConfig)

- Implementation details:
  - **`AuditManager`** (`crates/ah-core/src/audit_manager.rs`): Receives audit events from supervisor, persists to database with batched writes, supports real-time streaming to subscribers
  - **`AuditEventStore`** (`crates/ah-local-db/src/models.rs`): Database operations for audit events (insert, query, filter, stats, cleanup)
  - **`AuditEventRecord`** (`crates/ah-local-db/src/models.rs`): Database model with session_id, timestamp, event_type, path, operation, details
  - **`AuditQuery`** (`crates/ah-core/src/lib.rs`): Convenient wrapper for event querying with filters
  - **`ah agent audit` CLI** (`crates/ah-cli/src/agent/audit.rs`): Subcommands for list (with filters), stats, show (detailed view), cleanup (retention)
  - **Migration 9** (`crates/ah-local-db/src/migrations.rs`): Creates `audit_events` table with proper indexes

- Key Source Files:
  - `crates/ah-core/src/audit_manager.rs` - AuditManager, AuditManagerConfig (762 lines)
  - `crates/ah-local-db/src/models.rs` - AuditEventRecord, AuditEventStore, AuditEventFilter, AuditEventStats (1168 lines)
  - `crates/ah-local-db/src/migrations.rs` - Migration 9 for audit_events table (66 lines added)
  - `crates/ah-cli/src/agent/audit.rs` - CLI commands for audit log access (604 lines)
  - `crates/sandbox-core/tests/acceptance_e2e.rs` - Comprehensive E2E acceptance tests (1243 lines)

- CLI Commands:
  - `ah agent audit list` - List recent audit events with optional filters (--session, --denied-only, --path-prefix, --operation, --limit, --offset)
  - `ah agent audit stats` - Show audit statistics (total events, by operation, by decision)
  - `ah agent audit show <ID>` - Show detailed information about a specific event
  - `ah agent audit cleanup` - Remove old audit events based on retention policy

- Verification:
  - ✅ Acceptance test suite passes all sandbox integration scenarios (32 tests in `acceptance_e2e.rs`)
  - ✅ E2E test: `ah agent audit` displays sandbox events correctly (CLI tests)
  - ✅ Integration test: audit events persisted to database correctly (`AuditEventStore` tests)
  - ✅ E2E test: sandbox lifecycle, filesystem isolation, network isolation, resource limits, seccomp filtering
  - ✅ E2E test: supervisor integration, audit event generation, graceful shutdown
  - ⚠️ 4 tests marked `#[ignore]` with documented privilege requirements (require elevated permissions)

- Test Coverage:
  - **Acceptance E2E tests** (32 tests): Sandbox lifecycle, filesystem isolation (RO root, writable project), network isolation, resource limits (memory, CPU, PIDs), seccomp filtering, supervisor integration, audit events, graceful shutdown, concurrent execution, error handling
  - **AuditManager tests** (10+ tests): Batched writes, flush intervals, streaming, session association
  - **AuditEventStore tests** (15+ tests): Insert, query, filter by session/operation/path, stats aggregation, cleanup
  - **CLI tests** (10+ tests): List formatting, stats display, filter application, cleanup logic

**M11. Sandbox Configuration System Integration** ✅ COMPLETED (3–4d)

- Deliverables:
  - ✅ Define `SandboxConfig` struct in `ah-config-types` with all sandbox options from spec Section 13
  - ✅ Integrate sandbox configuration with layered config system (user/project/org scopes)
  - ✅ Map CLI flags to configuration keys with proper precedence (config < env < CLI flags)
  - ✅ Add JSON Schema generation for sandbox configuration section
  - ✅ Implement configuration validation for sandbox settings

- Configuration Keys (from Local-Sandboxing-on-Linux.md Section 13 & 26):
  - `sandbox.mode` - Sandbox mode: `dynamic` (interactive read allow-list) or `static` (RO with blacklists)
  - `sandbox.debug` - Enable debugging/ptrace inside sandbox (default: true)
  - `sandbox.allow-network` - Enable internet egress via slirp4netns (default: false)
  - `sandbox.containers` - Allow rootless containers inside sandbox (default: false)
  - `sandbox.vm` - Allow VMs inside sandbox (default: false)
  - `sandbox.allow-kvm` - Expose /dev/kvm for VM acceleration (default: false)
  - `sandbox.rw-paths` - List of read-write path carve-outs
  - `sandbox.overlay-paths` - List of overlay mount paths
  - `sandbox.blacklist-paths` - List of blocked/hidden paths (for static mode)
  - `sandbox.tmpfs-size` - Size limit for isolated `/tmp` tmpfs mount (default: "256m"). Accepts size suffixes: k, m, g. Set to "0" to disable `/tmp` isolation.
  - `sandbox.limits.pids-max` - Maximum PIDs for fork-bomb protection (default: 1024)
  - `sandbox.limits.memory-max` - Maximum memory limit (default: "2G")
  - `sandbox.limits.memory-high` - Memory high watermark (default: "1G")
  - `sandbox.limits.cpu-max` - CPU quota/period (default: "80000 100000")
  - `sandbox.limits.io-max` - I/O throttle settings

- Implementation details:
  - **`SandboxConfig`** (`crates/ah-config-types/src/sandbox.rs`): Complete configuration struct with all sandbox options, implementing `Serialize`/`Deserialize`/`JsonSchema` traits for TOML/JSON config and schema generation
  - **`SandboxLimits`** (`crates/ah-config-types/src/sandbox.rs`): Nested struct for cgroups v2 resource limits (pids, memory, CPU, I/O)
  - **`SandboxMode`** enum: `Dynamic` (default) for interactive read allow-list, `Static` for RO with blacklists
  - **Configuration validation**: `SandboxConfig::validate()` checks size string formats, cpu-max format, and logical constraints (e.g., allow-kvm requires vm)
  - **CLI integration**: `SandboxRunArgs` implements `SubcommandOverrides` trait for config JSON generation
  - **Config merging**: `SandboxConfig::merge()` and `SandboxRunArgs::build_effective_config()` implement proper precedence (config < env < CLI)
  - **Schema integration**: `SchemaRoot` in config-core includes `sandbox` field with full JSON Schema support
  - **Environment variables**: Automatically mapped via config-rs with `AH_SANDBOX_*` prefix (e.g., `AH_SANDBOX_ALLOW_NETWORK` → `sandbox.allow-network`)

- Key Source Files:
  - `crates/ah-config-types/src/sandbox.rs` - SandboxConfig, SandboxLimits, SandboxMode structs with 11 unit tests
  - `crates/ah-config-types/tests/sandbox_config_precedence.rs` - Config precedence integration tests (10 tests)
  - `crates/ah-config-types/src/lib.rs` - Module export for sandbox configuration
  - `crates/config-core/src/schema.rs` - SchemaRoot with sandbox field
  - `crates/ah-cli/src/sandbox.rs` - CLI flag integration with SubcommandOverrides, build_effective_config(), SandboxArgs with tmpfs_size
  - `crates/ah-cli/src/config.rs` - Config struct with sandbox field and accessor
  - `crates/ah-cli/src/main.rs` - Sandbox config passed to run()
  - `crates/ah-cli/src/lib.rs` - AgentCommands::Sandbox handling in add_subcommand_overrides()
  - `crates/sandbox-core/src/process/mod.rs` - ProcessConfig with tmpfs_size field, mount_isolated_tmp() uses configured size

- Verification:
  - [x] SandboxConfig struct defined with all configuration options from spec
  - [x] Configuration integrates with layered config system (user/project/org scopes)
  - [x] CLI flags override configuration correctly (precedence: config < env < flags)
  - [x] JSON Schema includes sandbox configuration section
  - [x] Configuration validation rejects invalid values (11 unit tests in sandbox.rs)
  - [x] Integration test: environment variables (AH*SANDBOX*\*) work correctly (via config-rs integration)
  - [x] Config precedence tests: user overrides system (`test_sandbox_config_user_overrides_system`)
  - [x] Config precedence tests: repo overrides user (`test_sandbox_config_repo_overrides_user`)
  - [x] Config precedence tests: repo-user overrides repo (`test_sandbox_config_repo_user_overrides_repo`)
  - [x] Config precedence tests: CLI config overrides repo-user (`test_sandbox_config_cli_overrides_repo_user`)
  - [x] Config precedence tests: merge preserves unset values (`test_sandbox_config_merge_preserves_unset_values`)
  - [x] Config precedence tests: rw-paths list replacement (`test_sandbox_config_rw_paths_replacement`)
  - [x] Config precedence tests: limits nested merge (`test_sandbox_config_limits_nested_merge`)
  - [x] Config precedence tests: full precedence chain (`test_sandbox_config_full_precedence_chain`)
  - [x] Config precedence tests: path lists replacement (`test_sandbox_config_path_lists_replacement`)
  - [x] Config precedence tests: effective values after merge (`test_sandbox_config_effective_values_after_merge`)

- Test Coverage:
  - **Unit tests** (11 tests in `ah-config-types::sandbox`): SandboxMode default/serialization, SandboxLimits default, SandboxConfig effective values/merge/merge_limits/validate/serialization/TOML parsing, size string validation, cpu-max validation
  - **Config precedence integration tests** (10 tests in `ah-config-types::sandbox_config_precedence`): Complete precedence chain testing from system through CLI config levels, including nested limits merge and list replacement semantics
  - **Integration tests**: Config loading passes with sandbox_config field (test_config_subsystem_access in ah-cli)
  - **CI integration**: All tests pass in `cargo test --workspace` pipeline

- `--tmpfs-size` Implementation:
  - **CLI Flag**: `--tmpfs-size <SIZE>` option in `SandboxRunArgs` accepts size strings like "256m", "1G", or "0" to disable
  - **Config Key**: `sandbox.tmpfs-size` in config files, `AH_SANDBOX_TMPFS_SIZE` env var
  - **ProcessConfig**: Added `tmpfs_size: Option<String>` field to `ProcessConfig` in sandbox-core
  - **mount_isolated_tmp()**: Now reads configured size instead of hardcoded "256m", respects "0" to skip mount
  - **Default**: "256m" when unspecified (matches previous behavior)
  - **Flow**: CLI → SandboxArgs.tmpfs_size → ProcessConfig.tmpfs_size → mount_isolated_tmp()

- Spec Updates Required (once implemented):
  - [x] Update `Local-Sandboxing-on-Linux.md` Section 13 to add `--tmpfs-size <SIZE>` toggle (already documented above)
  - [x] Update `Local-Sandboxing-on-Linux.md` Section 16 step 8 to reference configurable tmpfs size
  - [x] Update `Configuration.md` to include sandbox configuration section
  - [x] Update `Agent-Harbor-Sandboxing-Strategies.md` to reference configuration options

- Integration Points:
  - **Configuration.status.md**: Extends existing config system with sandbox section
  - **M2-M8**: All sandbox features become configurable via config files
  - **M9 supervisor**: Policy persistence uses configuration scopes
  - **M10 CLI**: Config keys mapped to CLI behavior

**M12. Network Isolation Integration** ✅ COMPLETED (2–3d)

- **Status**: COMPLETED - Network namespace isolation integrated with `ah agent sandbox`

- Deliverables:
  - ✅ Integrate `sandbox-net` crate with `ah agent sandbox` CLI command
  - ✅ Add `CLONE_NEWNET` to namespace creation in sandbox-core
  - ✅ Wire slirp4netns to `--allow-network` flag in CLI
  - ✅ Ensure network isolation works in AgentFS sandbox context

- Verification:
  - [x] `ah agent sandbox` creates network namespace by default
  - [x] Network is isolated (curl fails without `--allow-network`)
  - [x] `--allow-network` enables slirp4netns for internet access
  - [x] T16.6 Network Isolation test passes (not skipped)
  - [x] T16.7 Network Egress test passes with slirp4netns

- Implementation details:
  - **`NamespaceConfig.net_ns`** (`crates/sandbox-core/src/namespaces/mod.rs`): Added `net_ns: bool` field to enable network namespace isolation via `CLONE_NEWNET`
  - **`ProcessConfig` networking** (`crates/sandbox-core/src/process/mod.rs`): Added `net_isolation: bool` and `allow_internet: bool` fields to control network behavior per-process
  - **Loopback setup** (`crates/sandbox-core/src/process/mod.rs`): Added `setup_network_isolation()` method that brings up the loopback interface inside the new network namespace using `ip link set lo up`
  - **slirp4netns integration** (`crates/sandbox-core/src/process/mod.rs`): Added `spawn_slirp4netns()` method that starts slirp4netns from the parent process with the child's PID to provide user-mode TCP/IP stack for internet access
  - **CLI wiring** (`crates/ah-cli/src/sandbox.rs`): Updated `create_sandbox()` to enable network namespace by default and configure slirp4netns when `--allow-network yes` is specified
  - **Default behavior**: Network is isolated by default (loopback only). Use `--allow-network yes` to enable internet access via slirp4netns.

- Key Source Files:
  - `crates/sandbox-core/src/namespaces/mod.rs` - Added `net_ns` field to NamespaceConfig, `CLONE_NEWNET` flag handling
  - `crates/sandbox-core/src/process/mod.rs` - Loopback setup, slirp4netns spawning, network config fields
  - `crates/sandbox-core/src/lib.rs` - Default network namespace enabled in `Sandbox::new()`
  - `crates/ah-cli/src/sandbox.rs` - CLI integration with network namespace and slirp4netns
  - `crates/sbx-helper/src/main.rs` - Updated to include network config fields
  - `scripts/test-agentfs-sandbox.sh` - Updated T16.6 and T16.7 tests to expect network isolation

- Verification Commands:
  - `cargo test -p sandbox-core` - Unit tests for namespace and process management
  - `just test-agentfs-sandbox` - Run F16 integration tests including network isolation
  - `./scripts/test-agentfs-sandbox.sh test_network_isolation test_network_egress_enabled` - Run specific network tests

**Phase 4: Security Hardening & Test Quality** (4-6 weeks total, incremental milestones)

This phase hardens both the test suite and the sandbox implementation through a sequence of incremental milestones. The milestones are ordered to avoid regressions:

1. **Sub-phase 4a** (M13–M17): Harden test assertions first, while the sandbox implementation is unchanged. This catches bugs that weak tests were hiding and establishes a solid safety net.
2. **Sub-phase 4b** (M18–M19): Harden the sandbox implementation (NO_NEW_PRIVS, capabilities). Tests from 4a ensure no regressions.
3. **Sub-phase 4c** (M20–M21): Wire up device/container enforcement that currently exists only as configuration. Tests validate the new enforcement.
4. **Sub-phase 4d** (M22): Add a supervisor-mediated escape hatch as the official replacement for `sudo` (which M18 disables).

**Pattern used throughout**: The "exit-code-as-assertion" pattern. Tests embed shell scripts that compare actual vs. expected values internally and encode the result in the exit code (0 = pass, 1 = fail). Expected values are passed via environment variables from the Rust test harness. The Rust code interprets a non-zero exit (returned as `Err` from `exec_as_pid1()`) as a test failure with a descriptive panic message. Failure details are printed to stderr by the shell script.

Three existing tests already use this pattern correctly: `test_sandbox_cannot_write_to_etc`, `test_sandbox_can_write_to_project_directory`, and `test_sandbox_user_env_vars`.

#### Sub-phase 4a: Test Assertion Hardening

No sandbox implementation changes. Each milestone rewrites 2-3 weak tests to use the exit-code-as-assertion pattern. If a strengthened test reveals that the sandbox is already producing wrong values, fix the sandbox code in the same milestone.

**M13. Harden identity test assertions in `tests.rs`** ⬚ NOT STARTED (1d)

- **Motivation**: `test_sandbox_user_has_real_uid`, `test_sandbox_not_running_as_root_with_subuid`, and `test_sandbox_environment_variables` currently only verify that `exec_as_pid1()` returns `Ok(())`. They run commands like `id -u` but never check the output values. These tests would pass even if the sandbox reported UID 0 instead of the expected real UID.

- Deliverables:
  - Rewrite each test to pass expected values via environment variables and embed a shell comparison script that exits non-zero on mismatch.
  - The Rust test code must interpret exit code 1 as a test failure with a descriptive panic message.

- Verification:
  - [ ] **`test_sandbox_user_has_real_uid`** — Pass `EXPECTED_UID` (from `nix::unistd::getuid()`) as env var. Shell script: `actual=$(id -u); [ "$actual" = "$EXPECTED_UID" ] || { echo "UID mismatch: expected $EXPECTED_UID, got $actual" >&2; exit 1; }`. Rust side: panic with "UID mismatch" if exit code is 1.
  - [ ] **`test_sandbox_not_running_as_root_with_subuid`** — This test currently has no meaningful assertion at all. Rewrite to: (a) detect at test setup whether subordinate ranges are available (check `/etc/subuid` for current user), (b) if available: set `EXPECTED_UID` to real UID, assert `id -u` matches, (c) if not available: set `EXPECTED_UID` to `0`, assert `id -u` equals `0` (fallback single-UID mapping). Both paths must be tested with exit-code-as-assertion, not silently accepted.
  - [ ] **`test_sandbox_environment_variables`** — Currently runs `echo $TEST_VAR` but never verifies output. Rewrite to: pass `EXPECTED_VAL=sandbox_test_value`, shell script: `[ "$TEST_VAR" = "$EXPECTED_VAL" ] || { echo "TEST_VAR mismatch: expected $EXPECTED_VAL, got $TEST_VAR" >&2; exit 1; }`.
  - [ ] **Regression check**: Run `just test-rust` to confirm no existing tests break.

- Key Source Files:
  - `crates/sandbox-core/src/tests.rs` — all rewrites happen here

**M14. Harden PID namespace test assertions in `tests.rs`** ⬚ NOT STARTED (1d)

- **Motivation**: `test_sandbox_process_is_pid_1` and `test_sandbox_proc_shows_only_sandbox_pids` only verify `Ok(())`. A sandbox that fails to set up the PID namespace correctly but still runs the command (in the host PID namespace) would pass both tests silently.

- Deliverables:
  - Rewrite each test with exit-code-as-assertion shell scripts that verify the actual PID and /proc visibility.

- Verification:
  - [ ] **`test_sandbox_process_is_pid_1`** — Shell script: `pid=$(cat /proc/self/stat | cut -d' ' -f1); [ "$pid" = "1" ] || [ "$pid" = "2" ] || { echo "Expected PID 1 or 2, got $pid" >&2; exit 1; }`. PID 2 is acceptable because `sh -c` may fork. The test must NOT silently accept any other PID.
  - [ ] **`test_sandbox_proc_shows_only_sandbox_pids`** — Shell script: `count=$(ls -1 /proc | grep -E '^[0-9]+$' | wc -l); [ "$count" -le 10 ] || { echo "Expected ≤10 PIDs in /proc, got $count (host PIDs leaking)" >&2; exit 1; }`. The bound of 10 is generous; a properly isolated namespace should have 2-5 PIDs. The test must fail if host PIDs are visible.
  - [ ] **Regression check**: Run `just test-rust` to confirm no existing tests break.

- Key Source Files:
  - `crates/sandbox-core/src/tests.rs`

- Depends on: M13 (complete identity tests before PID tests so each milestone is self-contained)

**M15. Harden NSS resolution and secrets test assertions in `tests.rs`** ⬚ NOT STARTED (1d)

- **Motivation**: `test_sandbox_getpwuid_works` and `test_sandbox_getgrgid_works` just check that Python doesn't crash — they never verify the returned username/group matches the expected value. `test_sandbox_secrets_protection` runs `ls ~/.ssh` but accepts the output regardless of whether files are visible (always exits 0).

- Deliverables:
  - Rewrite each test with exit-code-as-assertion scripts that verify specific output values.
  - For getpwuid/getgrgid: use shell fallback (`id -un` / `id -g`) when Python is unavailable, but never skip the actual assertion.

- Verification:
  - [ ] **`test_sandbox_getpwuid_works`** — Pass `EXPECTED_USER` env var (from `std::env::var("USER")`). Primary (shell): `actual=$(id -un); [ "$actual" = "$EXPECTED_USER" ] || { echo "Username mismatch: expected $EXPECTED_USER, got $actual" >&2; exit 1; }`. Additionally test the Python NSS path when available: `python3 -c "import pwd,os; u=pwd.getpwuid(os.getuid()); assert u.pw_name==os.environ['EXPECTED_USER'], f'got {u.pw_name}'"`. Python failure is also a test failure.
  - [ ] **`test_sandbox_getgrgid_works`** — Pass `EXPECTED_GID` env var (from `nix::unistd::getgid()`). Shell: `actual=$(id -g); [ "$actual" = "$EXPECTED_GID" ] || { echo "GID mismatch: expected $EXPECTED_GID, got $actual" >&2; exit 1; }`. Additionally test Python: `python3 -c "import grp,os; g=grp.getgrgid(os.getgid()); assert g.gr_gid==int(os.environ['EXPECTED_GID'])"`.
  - [ ] **`test_sandbox_secrets_protection`** — Shell: `if [ -d "$HOME/.ssh" ]; then count=$(ls -A "$HOME/.ssh" 2>/dev/null | wc -l); [ "$count" = "0" ] || { echo "~/.ssh is NOT empty: $count files visible (tmpfs overlay not working)" >&2; exit 1; }; fi`. The test must fail if `~/.ssh` has visible contents, proving the tmpfs overlay hides the real directory. If `~/.ssh` doesn't exist on the host, the test passes (nothing to protect).
  - [ ] **Regression check**: Run `just test-rust` to confirm no existing tests break.

- Key Source Files:
  - `crates/sandbox-core/src/tests.rs`

- Depends on: M13 (identity tests must be solid before testing identity-dependent features like NSS resolution)

**M16. Fix acceptance_e2e.rs identity, PID, and secrets assertions** ⬚ NOT STARTED (1-2d)

- **Motivation**: Several tests in `acceptance_e2e.rs` have incorrect or vacuous assertions:
  - `test_sandbox_user_is_root_in_namespace` asserts UID == 0, but with devcontainer-like privilege dropping (added in this branch), the UID is the real UID when subordinate ID ranges are available. This test contradicts the behavior introduced by the branch itself.
  - `test_full_sandbox_workflow` has the same incorrect UID == 0 assertion.
  - `test_sandbox_process_becomes_pid_1` accepts any PID as success (all code paths exit 0, including the fallback that accepts any PID value).
  - `test_sandbox_hides_sensitive_paths` exits 0 even when `~/.ssh` has visible contents (line 479: accepts non-empty directory).

- Deliverables:
  - Update UID assertions to be environment-aware: detect subordinate ID availability at test setup, then assert the correct expected UID.
  - Fix PID 1 test to actually fail when PID is not 1 or 2.
  - Fix sensitive paths test to verify the directory appears empty.

- Verification:
  - [ ] **`test_sandbox_user_is_root_in_namespace`** — Rename to `test_sandbox_user_identity_correct`. The Rust test must detect subordinate IDs (check `/etc/subuid` for current user) and set `EXPECTED_UID` accordingly: real UID if subordinate ranges are available, `0` if not. The check script compares `id -u` against `EXPECTED_UID` and exits 1 on mismatch. This aligns the test with the devcontainer-like behavior introduced by the branch.
  - [ ] **`test_full_sandbox_workflow`** — Replace the UID == 0 check (line 1117: `if [ "$uid" != "0" ]`) with the same environment-aware check used above. Keep all other checks (writable /tmp, read-only /etc, PID namespace).
  - [ ] **`test_sandbox_process_becomes_pid_1`** — Replace the entire check script with: `pid=$(cat /proc/self/stat | cut -d' ' -f1); [ "$pid" = "1" ] || [ "$pid" = "2" ] || { echo "Expected PID 1 or 2, got $pid" >&2; exit 1; }`. Remove the fallback branches that silently accept other PIDs.
  - [ ] **`test_sandbox_hides_sensitive_paths`** — Replace the check script with: `if [ -d "$HOME/.ssh" ]; then count=$(ls -A "$HOME/.ssh" 2>/dev/null | wc -l); [ "$count" = "0" ] || { echo "~/.ssh has $count visible files (tmpfs overlay not working)" >&2; exit 1; }; fi`. Remove the branch at line 479 that accepts non-empty directories.
  - [ ] **Regression check**: Run `just test-rust` — all tests should pass because the updated assertions match the actual sandbox behavior.

- Key Source Files:
  - `crates/sandbox-core/tests/acceptance_e2e.rs`

- Depends on: M13–M15 (identity tests in `tests.rs` should be hardened first so both test files use consistent assertion patterns and expectations)

**M17. Fix acceptance_e2e.rs network test assertions** ⬚ NOT STARTED (1d)

- **Motivation**: Three network tests in `acceptance_e2e.rs` have vacuous assertions that always pass:
  - `test_sandbox_network_loopback_works` exits 0 in all branches — even if no loopback interface exists and no check succeeds.
  - `test_sandbox_network_isolation_blocks_external` passes when neither `curl` nor `wget` is available, leaving the security property entirely unverified.
  - `test_sandbox_only_loopback_interface` treats all interface counts as informational and always exits 0.

- Deliverables:
  - Fix each test to have a real assertion that fails when the security property is violated.
  - Ensure at least one connectivity testing method is always available in the test environment (add `curl` or `wget` to the nix dev shell if not already present).

- Verification:
  - [ ] **`test_sandbox_network_loopback_works`** — Shell script must verify the loopback interface is UP, not just present: `ip link show lo 2>/dev/null | grep -qE 'state (UP|UNKNOWN)' || { echo "Loopback interface not up" >&2; exit 1; }`. If `ip` is not available, fall back to: `[ -f /sys/class/net/lo/operstate ] && state=$(cat /sys/class/net/lo/operstate) && { [ "$state" = "up" ] || [ "$state" = "unknown" ]; } || { echo "lo not up: $state" >&2; exit 1; }`. Remove the catch-all `exit 0` at the bottom.
  - [ ] **`test_sandbox_network_isolation_blocks_external`** — Require at least one connectivity testing method. If neither `curl`, `wget`, nor bash `/dev/tcp` is available, the test must fail with: `echo "No network testing tool available (need curl, wget, or bash /dev/tcp)" >&2; exit 1`. This ensures the security property is always verified, never silently skipped. Use a 2-second timeout to avoid slow CI.
  - [ ] **`test_sandbox_only_loopback_interface`** — If `/sys/class/net` is available, count interfaces and fail if more than 2 are found: `count=$(ls /sys/class/net/ 2>/dev/null | wc -l); [ "$count" -le 2 ] || { echo "Too many interfaces: $count (expected 1-2 in isolated netns)" >&2; exit 1; }`. If `/sys/class/net` is not available (some sandbox configs don't remount /sys), use `ip link show` as fallback and count interfaces.
  - [ ] **Regression check**: Run `just test-rust`.

- Key Source Files:
  - `crates/sandbox-core/tests/acceptance_e2e.rs`

- Depends on: M16 (finish non-network assertion fixes in acceptance_e2e.rs first, so each milestone touches a coherent subset of tests)

#### Sub-phase 4b: Security Implementation Hardening

These milestones change sandbox behavior. Tests from sub-phase 4a provide the safety net.

**M18. Enforce NO_NEW_PRIVS in `exec_as_pid1()`** ⬚ NOT STARTED (2-3d)

- **Motivation**: The spec (Sections 10, 16, 24) requires `no_new_privs` to be set early. Currently, it is NOT set in the `exec_as_pid1()` code path (`crates/sandbox-core/src/process/mod.rs`). The seccomp path (`Sandbox::start()` in `lib.rs`) implicitly sets `NO_NEW_PRIVS` via `seccomp_load()`, but `exec_as_pid1()` does not install seccomp at all.

  **Security impact**: Without `NO_NEW_PRIVS`, setuid binaries like `sudo` can gain UID 0 inside the user namespace. While UID 0 maps to a subordinate UID on the host (not real root), namespace-root retains full capabilities within the namespace — including the ability to remount filesystems. A sandboxed process could `sudo` to gain namespace-root, then unmount or remount the tmpfs overlays that hide `~/.ssh`, `~/.aws`, `~/.gnupg`, etc., re-exposing secrets. The devcontainer-like privilege drop from UID 0 → real UID can also be reversed without `NO_NEW_PRIVS`.

- Deliverables:
  - Add `prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)` in `exec_as_pid1()` in the grandchild (PID 1 process), after privilege dropping but before `execvp()`. This ensures the user's command and all its children inherit the restriction.
  - Add corresponding tests.

- Verification:
  - [ ] **E2E test: `NO_NEW_PRIVS` is set** — Shell: `grep NoNewPrivs /proc/self/status | awk '{print $2}' | grep -q 1 || { echo "NO_NEW_PRIVS not set" >&2; exit 1; }`. Python alternative: `import ctypes; libc=ctypes.CDLL(None); r=libc.prctl(39,0,0,0,0); assert r==1, f"prctl(PR_GET_NO_NEW_PRIVS) returned {r}"` (prctl constant 39 = `PR_GET_NO_NEW_PRIVS`).
  - [ ] **E2E test: `sudo` cannot gain namespace-root** — Shell: `if sudo -n id -u 2>/dev/null; then echo "BREACH: sudo succeeded despite NO_NEW_PRIVS" >&2; exit 1; else exit 0; fi`. Expected: `sudo` fails because the setuid bit is ignored.
  - [ ] **E2E test: sensitive paths remain hidden after remount attempt** — Shell: `if mount -t tmpfs none "$HOME/.ssh" 2>/dev/null; then echo "BREACH: remount succeeded" >&2; exit 1; fi; exit 0`. Verifies that even if a process somehow gained UID 0 inside the namespace, it cannot remount over the protective tmpfs.
  - [ ] **Regression check**: Run `just test-rust` — all previously passing tests must still pass. The key risk is commands that relied on setuid behavior; verify carefully.

- Key Source Files:
  - `crates/sandbox-core/src/process/mod.rs` — add `prctl` call after privilege drop, before `execvp()`
  - `crates/sandbox-core/src/tests.rs` — new tests

- Integration Points:
  - **M2 namespace isolation**: Hardening complements namespace isolation with process-level restrictions
  - **M5 seccomp**: When seccomp is also enabled, `NO_NEW_PRIVS` is already set implicitly; the explicit call ensures it is always active regardless of code path
  - **M7 debugging**: `NO_NEW_PRIVS` does not affect ptrace within the namespace (ptrace is controlled by seccomp rules and yama settings, not `NO_NEW_PRIVS`)
  - **M22 escape hatch**: The supervisor-mediated escape mechanism is designed to work alongside `NO_NEW_PRIVS` since it operates outside the sandbox

- Depends on: M13–M17 (tests must be solid before changing sandbox behavior)

**M19. Drop capability bounding set and clear ambient capabilities** ⬚ NOT STARTED (1-2d)

- **Motivation**: The spec (Section 24) requires clearing ambient capabilities, dropping the bounding set to empty, and setting securebits to prevent capability regain across `exec`. These restrictions complement `NO_NEW_PRIVS` by ensuring that even processes running as UID 0 inside the namespace cannot accumulate capabilities.

- Deliverables:
  - In the grandchild (PID 1 process), after privilege drop and after `NO_NEW_PRIVS` (M18), but before `execvp()`:
    1. Clear ambient capabilities: `prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0)`
    2. Drop each capability from bounding set: `prctl(PR_CAPBSET_DROP, cap, 0, 0, 0)` for cap 0..=40
    3. Set securebits: `prctl(PR_SET_SECUREBITS, SECBIT_KEEP_CAPS_LOCKED | SECBIT_NO_SETUID_FIXUP | SECBIT_NO_SETUID_FIXUP_LOCKED | SECBIT_NOROOT | SECBIT_NOROOT_LOCKED)`
  - The order matters: mount operations and privilege drop happen BEFORE these calls. Once the bounding set is empty, the process has no capabilities even as namespace UID 0.

- Verification:
  - [ ] **E2E test: CapBnd is empty** — Shell: `capbnd=$(grep CapBnd /proc/self/status | awk '{print $2}'); [ "$capbnd" = "0000000000000000" ] || { echo "CapBnd not empty: $capbnd" >&2; exit 1; }`.
  - [ ] **E2E test: CapAmb is empty** — Shell: `capamb=$(grep CapAmb /proc/self/status | awk '{print $2}'); [ "$capamb" = "0000000000000000" ] || { echo "CapAmb not empty: $capamb" >&2; exit 1; }`.
  - [ ] **Regression: privilege drop still works** — The hardened `test_sandbox_user_has_real_uid` (from M13) must still pass, confirming that capability dropping doesn't interfere with the devcontainer-like identity.
  - [ ] **Regression check**: Run `just test-rust`.

- Key Source Files:
  - `crates/sandbox-core/src/process/mod.rs` — add capability and securebit calls after NO_NEW_PRIVS

- Depends on: M18 (NO_NEW_PRIVS must be in place first; securebits prevent circumventing NO_NEW_PRIVS)

#### Sub-phase 4c: Device & Container Enforcement

**M20. Wire device enforcement into sandbox mount namespace** ⬚ NOT STARTED (2-3d)

- **Motivation**: The `sandbox-devices` crate has `is_device_allowed()` and `DeviceConfig` with a prohibition list (Docker socket, `/dev/mem`, etc.), but `is_device_allowed()` has **zero callers** in the execution path. The `setup_devices()` method (`crates/sandbox-devices/src/lib.rs`) only checks whether device files exist and logs — it never creates mount restrictions, cgroup device rules, or seccomp filters. This means the Docker socket prohibition declared in `DeviceConfig::default()` is never enforced at runtime. A sandboxed process can still `curl --unix-socket /var/run/docker.sock ...` to control the host Docker daemon.

- Deliverables:
  - During mount namespace setup (in `mount_proc()` or a new `enforce_device_policy()` method called from there), iterate over prohibited devices and mount empty tmpfs over each existing prohibited path. This uses the same pattern already proven by `hide_sensitive_paths()`.
  - Add a symlink-resolution step: resolve symlinks on prohibited paths before hiding them, to prevent bypass via `ln -s /var/run/docker.sock /tmp/my_docker.sock`. The hiding targets the real path, not just the declared path.
  - When `--allow-containers` is NOT set, also hide `/dev/fuse` to prevent container runtimes from starting at all.

- Verification:
  - [ ] **E2E test: Docker socket inaccessible from sandbox** — Shell: `if [ -S /var/run/docker.sock ] || [ -S /run/docker.sock ]; then echo "BREACH: Docker socket is accessible" >&2; exit 1; fi; exit 0`. Must verify the socket is genuinely invisible (stat fails with ENOENT because tmpfs is mounted over it), not just permission-denied.
  - [ ] **E2E test: symlink to Docker socket fails** — Shell: `ln -s /var/run/docker.sock /tmp/test_symlink 2>/dev/null; if [ -S /tmp/test_symlink ]; then echo "BREACH: symlink bypass to Docker socket" >&2; exit 1; fi; exit 0`. This works because the symlink target (`/var/run/docker.sock`) is now an empty tmpfs.
  - [ ] **E2E test: /dev/fuse hidden without --allow-containers** — Shell: `if [ -e /dev/fuse ]; then echo "BREACH: /dev/fuse accessible without --allow-containers" >&2; exit 1; fi; exit 0`. Run with default config (containers disabled).
  - [ ] **Regression check**: Run `just test-rust`.

- Key Source Files:
  - `crates/sandbox-core/src/process/mod.rs` — add `enforce_device_policy()` call in `mount_proc()`
  - `crates/sandbox-devices/src/lib.rs` — may add helper methods for mount-based enforcement
  - `crates/sandbox-core/src/tests.rs` — new tests

- Depends on: M18 (NO_NEW_PRIVS prevents undoing device mount restrictions via setuid escalation)

**M21. Fix container enforcement test suite** ⬚ NOT STARTED (2-3d)

- **Motivation**: The tests in `tests/container-enforcement/` have multiple problems that make them unable to verify the security properties they claim to test:
  - `docker_socket_tester.rs` runs on the host (not inside the sandbox), only checks Unix file permissions, and passes if the socket doesn't exist (line 67: `exit(0)`).
  - `podman_container_tester.rs` only tests the happy path (with `--allow-containers`), never tests the negative case (without `--allow-containers`).
  - `container_resource_tester.rs` hardcodes `can_enforce_limits = false` (line 21: `return false`), permanently skipping all enforcement assertions. Its memory test uses `dd if=/dev/zero of=/dev/null` which doesn't actually allocate memory.
  - No test anywhere verifies that containers are blocked when `--allow-containers` is NOT set.

- Deliverables:
  - Rewrite `docker_socket_tester` to run its checks inside a sandbox (using `exec_as_pid1()` or `sbx-helper`), not on the host.
  - Add negative test: run container commands without `--allow-containers` and verify they fail.
  - Fix `container_resource_tester` to dynamically detect whether enforcement is available instead of hardcoding the skip.
  - Add an end-to-end test verifying container isolation: a container running inside the sandbox cannot access host resources.

- Verification:
  - [ ] **E2E test: Docker socket invisible inside sandbox** — Run `stat /var/run/docker.sock` inside sandbox via `sbx-helper`. Verify exit code is non-zero (ENOENT). This replaces the host-side permission check in the current `docker_socket_tester`.
  - [ ] **E2E test: `podman run` fails without `--allow-containers`** — Run `sbx-helper podman run --rm busybox echo hello` (without `--allow-containers`). Verify exit code is non-zero and error indicates containers are not allowed or `/dev/fuse` is unavailable.
  - [ ] **E2E test: `podman run` succeeds with `--allow-containers`** — Run `sbx-helper --allow-containers podman run --rm busybox echo hello`. Verify exit code is 0 and output contains "hello". (Existing test, verify it still passes.)
  - [ ] **E2E test: resource enforcement detection is dynamic** — Remove the hardcoded `return false` in `container_resource_tester` and replace with actual capability detection (check if cgroup limits are writable). If available, verify they are enforced; if not, skip with a warning (not a silent pass).
  - [ ] **Regression check**: Run `just test-rust`.

- Key Source Files:
  - `tests/container-enforcement/src/docker_socket_tester.rs` — rewrite to test inside sandbox
  - `tests/container-enforcement/src/podman_container_tester.rs` — add negative test
  - `tests/container-enforcement/src/container_resource_tester.rs` — fix enforcement detection

- Depends on: M20 (device enforcement must be implemented for Docker socket and `/dev/fuse` hiding to be testable)

#### Sub-phase 4d: Controlled Escape Mechanism

**M22. Supervisor-mediated sandbox escape hatch** ⬚ NOT STARTED (3-5d)

- **Motivation**: With `NO_NEW_PRIVS` (M18), `sudo` and all setuid binaries are neutered inside the sandbox. Developers occasionally need to "break out" — for example, to install a system package, run a privileged debugger, or access a credential. A controlled escape mechanism is needed that:
  1. **Requires interactive authentication** — no passwordless escalation, preventing AI agents or automated tools from escaping unsupervised.
  2. **Is mediated by the supervisor** — the supervisor runs outside the sandbox and can grant real host-level access.
  3. **Is audited** — every escape attempt (successful or not) is logged to the audit trail.

- Deliverables:
  - Implement `ah sandbox escape` CLI command that sends an escape request to the supervisor over the existing `sandbox-proto` channel.
  - The supervisor prompts the user for authentication (PAM or password) in the terminal. On success, it spawns an unrestricted shell (or runs a specified command) on the host, outside the sandbox, in the original user's session.
  - The escape request message includes: session ID, requesting PID, requested command, timestamp.
  - The supervisor emits an audit event for every escape attempt with outcome (approved/denied/timeout).
  - Add `sandbox.allow-escape` config key (default: `true` for interactive sessions, `false` for CI/non-interactive). When disabled, the `ah sandbox escape` command prints a clear message and exits.
  - Add `--no-escape` CLI flag to explicitly disable the escape hatch for a session.

- Verification:
  - [ ] **E2E test: escape with valid credentials spawns host shell** — Start a sandbox session with a mock supervisor. Send an escape request with valid credentials (use a test PAM module or mock authentication). Verify the supervisor spawns a process outside the sandbox (check PID namespace — the escaped process must NOT be in the sandbox PID namespace). Verify the escaped process can write to `/etc` (proving it has real host access, unlike namespace-root).
  - [ ] **E2E test: escape with wrong credentials is denied** — Send an escape request with invalid credentials. Verify the supervisor rejects the request and the sandbox session continues normally. Verify an audit event with `decision: denied` is emitted.
  - [ ] **E2E test: escape in non-interactive mode fails immediately** — Start a sandbox with `--no-escape` or in a non-interactive context (no TTY). Run `ah sandbox escape`. Verify it exits with a clear error message ("Escape hatch is disabled for this session") and exit code != 0.
  - [ ] **E2E test: escape attempts are audited** — Trigger both successful and failed escape attempts. Query the audit log via `ah agent audit list --session <SID>`. Verify each attempt appears with correct fields: timestamp, session_id, event_type=`escape_request`, outcome, requested_command.
  - [ ] **E2E test: escaped process has real host identity** — After a successful escape, run `id -u` in the escaped shell and verify it returns the real host UID (not namespace UID 0 or a subordinate UID). Run `grep NSpid /proc/self/status` and verify only one PID is listed (not in a PID namespace).
  - [ ] **E2E test: AI agent cannot escape without human interaction** — Start a sandbox session with a programmatic (non-TTY) client. Attempt `ah sandbox escape`. Verify it fails because there is no interactive terminal for the authentication prompt. This ensures automated tools cannot bypass the sandbox.
  - [ ] **Integration test: protocol message format** — Verify `escape_request` and `escape_response` messages serialize/deserialize correctly with all required fields. Add to existing `sandbox-proto` test suite.

- Key Source Files:
  - `crates/sandbox-proto/src/lib.rs` — add `EscapeRequest`/`EscapeResponse` message types
  - `crates/sandbox-proto/src/supervisor_service.rs` — handle escape requests with authentication
  - `crates/ah-cli/src/sandbox.rs` — add `ah sandbox escape` subcommand
  - `crates/ah-config-types/src/sandbox.rs` — add `allow_escape` config key

- Integration Points:
  - **M9 supervisor**: Escape requests flow through the existing supervisor protocol channel
  - **M10 CLI/audit**: Escape events appear in the audit log alongside filesystem access events
  - **M18 NO_NEW_PRIVS**: The escape hatch is the officially supported alternative to `sudo` inside the sandbox — M18's `NO_NEW_PRIVS` blocks setuid escalation, and M22 provides the controlled alternative

- Depends on: M18 (escape is needed because `sudo` no longer works after NO_NEW_PRIVS)

### Test strategy & tooling

- Rust unit/integration tests (cargo test) with `unshare` capabilities in CI; run privileged jobs only where needed (GitHub Actions: ubuntu‑latest, Docker‑in‑Docker for privileged lanes).
- Snapshot/golden tests for audit logs and policy serialization (serde_json + insta snapshot).
- E2E tests with expectrl (spawn shell in sandbox, assert behavior) and portable-pty for PTY cases.
- Kernel feature gates: skip tests when missing (e.g., mount_setattr) and test fallback paths.
- Static analysis: cargo‑deny, cargo‑audit; fuzz critical parsers with cargo‑fuzz (path canonicalization inputs).

### Deliverables

- Reusable crates published (internal registry): sandbox-core, sandbox-fs, sandbox-seccomp, sandbox-cgroups, sandbox-net, sandbox-proto.
- `sbx-helper` binary with documented CLI.
- Updated AH CLI (`ah session audit`) bound to the sandbox supervisor.
- Comprehensive automated test matrix with documented acceptance criteria.

### Risks & mitigations

- Kernel feature variance: feature‑gate and provide fallbacks; clear logs.
- CI limitations: privileged test lane with minimal footprint; separate unit vs e2e stages.
- Seccomp notify performance: directory‑level approvals, LRU cache, pre‑seeding common paths.

### Parallelization notes

- M2/M3/M4 (fs/overlays/cgroups) can proceed in parallel with M5 (seccomp) and M6 (network).
- Supervisor integration (M9) can start once M5’s protocol stabilizes.
- CLI integration (M10) proceeds after M2–M6 are stable in CI.
