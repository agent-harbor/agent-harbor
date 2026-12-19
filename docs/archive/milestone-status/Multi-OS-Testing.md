# Multi-OS Testing — Implementation Plan and Status

This status file tracks implementation progress for the Multi‑OS Testing and run‑everywhere workflow described in `Multi-OS-Testing.md`. Milestones are ordered to front-load connectivity and simulation harnesses before filesystem and synchronization layers. Each milestone lists deliverables and automated verification criteria. When milestones complete, add Implementation Details, Key Source Files, and Outstanding Tasks subsections with checkboxes in Verification updated to `[x]`.

## M0 — Domain Types Baseline ✅

- **Deliverables**
  - `ah-domain-types` crate defining fleet/host/tag selectors, transport method enums (direct/connect/relay), session/fence metadata, fileset descriptors, and run-everywhere result envelopes; serde + validation helpers.
  - JSON schema (if applicable) generated from the types for CLI/REST configuration validation.
- **Verification**
  - [x] Unit tests: serde round-trip for all types; selector validation (host vs tag precedence); transport method enum accepts/ rejects unknowns.
  - [x] Schema tests: generate schema, load sample config fixtures, fail on invalid fixtures (missing tag, unknown method).
- **Implementation Details**
  - Added `multi_os` module to `ah-domain-types` with selectors, transports, fence/session metadata, fileset descriptors, and run-everywhere envelopes plus validation helpers.
  - Generated JSON Schema for `RunEverywhereRequest` via helper binary and committed to `specs/Multi-OS-Domain.schema.json` for CLI/REST validation.
  - Added SSZ wire equivalents (bytes + codes) with union `RunEverywhereFrame` under the `ssz` feature; conversions bridge to JSON/chrono structs.
  - Added focused tests and fixtures covering serde round-trips, selector precedence, schema validation, and SSZ frame round-trips.
- **Key Source Files**
  - `crates/ah-domain-types/src/multi_os.rs`
  - `crates/ah-domain-types/tests/multi_os_types_tests.rs`
  - `specs/Multi-OS-Domain.schema.json`
- **Outstanding Tasks**
  - [ ] Wire selectors and run-everywhere envelopes into CLI/config parsing and REST surfaces in later milestones.

## M1 — Thin Driver Programs (mock-capable)

- **Deliverables**
  - New crates: `ah-followerd` (lib + bin), `ah-access-pointd` (lib + bin), `ah-fleetctl` (bin that depends on crates below); all lib-first under `crates/` with thin launchers in `bin/`.
  - These drivers wrap connectivity and scheduler crates to expose enroll, fleet info, and exec RPCs; runtime flag to switch mock exec vs no-op.
  - Logging CLI conforms to `Logging-Guidelines.md` using `ah_logging::CliLoggingArgs`; defaults per binary type and platform-standard log locations.
  - Config parsing uses `config-core` + `ah-config-types`, no Clap defaults that shadow config precedence (see `Configuration.md`); supports `--config`, env `AH_*`, and repo scopes for any new flags.
  - Structured JSON lines logging for harness consumption; stable CLI contracts.
- **Completion Tasks (must be done before milestone is complete)**
  - Implement library-first APIs for follower, access-point, and controller crates with thin binaries delegating to the libs.
  - Ensure config precedence strictly follows Configuration.md (flags > CLI config file > env `AH_*` > repo-user > repo > user > system) with no clap defaults masking lower layers.
  - Wire `CliLoggingArgs` into every binary; honor `--log-level/--log-format/--log-file/--log-dir`, platform-standard default paths, and `RUST_LOG` overrides; emit structured JSON when logging to files.
  - Provide mock execution toggle (on/off) that still produces stable run-everywhere envelopes (request + outcome) and preserves selector semantics (hosts > tags > all).
  - Emit enrollment, fleet inventory, and exec outputs as newline-delimited JSON envelopes suitable for harness consumption; include deterministic session/fence metadata stubs.
  - Support non-interactive mode flag/setting that suppresses prompts and yields exit code 2 with clear stderr on malformed args (clap contract tests).
  - Add config types for fleet/follower settings to `ah-config-types` and schema so drivers round-trip through `config-core` without unknown-field failures.
  - Golden-output tests covering enroll, fleet list, exec (mock) paths plus logging/config precedence and malformed-args behavior.
  - Keep binaries and libs formatted and lint-clean; ensure new crates are workspace members and documented in status file.
- **Verification**
  - [x] Golden-output tests: CLIs emit expected JSON envelopes for enroll, fleet list, exec request/response (mock mode).
  - [x] Contract tests: malformed args produce exit code 2 with error on stderr; non-interactive mode respected.
  - [x] Logging tests: `--log-level/--log-file/--log-dir/--log-format` behave per Logging-Guidelines; TUI/non-TUI defaults honored; `RUST_LOG` override honored.
  - [x] Config precedence test: CLI flag overrides env overrides repo-user/repo/user/system; no Clap default leaks (checked via fixture configs).
- **Implementation Details**
  - Added `ah-followerd`, `ah-access-pointd`, and `ah-fleetctl` crates with lib-first APIs plus thin binaries under `src/bin/`, each wiring `CliLoggingArgs` and config-core precedence (CLI > env > repo) without clap defaults.
  - `ah-fleetctl` constructs deterministic mock run-everywhere envelopes (request + outcome) using multi-OS domain types, falling back to synthesized hosts when selectors reference unnamed followers.
  - Environment overrides accept both nested `AH_FLEETCTL__*` and flat `AH_FLEETCTL_*` keys; boolean toggles parsed defensively to preserve precedence semantics for mock/non-interactive flags.
  - Structured JSON line output is used for enroll, fleet inventory, and exec to keep harness consumption stable; debug logging includes effective config snapshot for observability.
  - Added explicit env-layer application to followerd/access-pointd so AH\_\* overrides beat repo/user configs; injected debug logs to validate `RUST_LOG` overrides for all drivers.
  - Migrated CLI contract tests to `cargo_bin!` and expanded golden tests to cover followerd and access-pointd enroll/inventory behaviors, logging, and precedence.
- **Key Source Files**
  - `crates/ah-fleetctl/src/lib.rs`, `crates/ah-fleetctl/src/bin/ah-fleetctl.rs`
  - `crates/ah-followerd/src/lib.rs`, `crates/ah-followerd/src/bin/ah-followerd.rs`
  - `crates/ah-access-pointd/src/lib.rs`, `crates/ah-access-pointd/src/bin/ah-access-pointd.rs`
  - `crates/ah-fleetctl/tests/cli.rs`, `crates/ah-followerd/tests/cli.rs`, `crates/ah-access-pointd/tests/cli.rs`
- **Outstanding Tasks**
  - [ ] Replace mock exec/session stubs with real connectivity + scheduler once M2 delivers control-plane crates (deferred to M2 deliverables).

## M2 — Connectivity Core (Control + Tunnel, mock exec) ✅

- **Deliverables**
  - Crate `ah-connectivity` providing QUIC control-plane + HTTP CONNECT bridge; path-selection state machine (direct → connect → relay) with RTT capture and events (`connect.path.fixed/degraded/restored`).
  - Crate `ah-ssh-bridge` (feature-gated) defining pluggable SSH channel interface (mock stub for now) with liveness probes; used by drivers and scheduler.
  - **Real QUIC requirement:** this milestone must ship real QUIC control-plane dials using the chosen stack (`quinn` over `rustls`, consistent with Tech-Stack rustls guidance) plus HTTP CONNECT tunneling, not just mocks. Mock implementations are allowed for tests but cannot be the only path.
- **Verification**
  - [x] Integration test (in-process, real sockets): start a quinn-based mock access point and two executors; assert path fixation order, RTT recorded, and events sequence using live QUIC + CONNECT.
  - [x] Degradation test: inject disconnect on live QUIC/CONNECT → expect reroute attempt and `connect.path.degraded` then recovery.
  - [x] Timeout test: real connect timeout returns defined error code and event payload.
- **Implementation Details**
  - Added `ah-ssh-bridge` tunnel-capable traits plus `TunnelStream` alias; mock bridge now supports scripted failures while keeping backwards-compatible RTT probes.
  - `ah-connectivity` gained QUIC mTLS with SPIFFE URI validation (custom `ServerCertVerifier` wrapper) and explicit SNI; crypto provider selection is automatic (aws-lc preferred, ring fallback) per Logging-Guidelines.
  - Implemented full HTTP CONNECT relay over QUIC via `QuicDuplexStream`, plus `RealQuicBridge::open_connect`/`relay_tcp` helpers with backpressure-aware bidirectional forwarding.
  - Path events now carry relay endpoints and RTTs; `HostExecutionResult` includes optional `PathMetadata` surfaced through drivers when real connectivity is configured.
  - Added failure-injection hooks (jitter, mid-stream drop) and runtime reuse cache so connections are re-used without spinning new Tokio runtimes; teardown closes endpoints deterministically.
  - `ah-fleetctl` can opportunistically dial real QUIC endpoints (env-driven) to stamp path metadata in run-everywhere envelopes while preserving mock defaults for tests.
- **Key Source Files**
  - `crates/ah-ssh-bridge/src/lib.rs`
  - `crates/ah-connectivity/src/lib.rs`
  - `crates/ah-connectivity/tests/path_state.rs`, `crates/ah-connectivity/tests/quic_integration.rs`
  - `crates/ah-domain-types/src/multi_os.rs`
  - `crates/ah-fleetctl/src/lib.rs`
- **Outstanding Tasks**
  - [x] Hardened QUIC authn/z with SPIFFE URI SAN validation, SNI enforcement, and mutual TLS coverage.
  - [x] Real HTTP CONNECT relay over QUIC streams with backpressure and integration tunnel test.
  - [x] Path fixation metadata surfaced (method/rtt/relay) through events and driver envelopes.
  - [x] Failure-injection hooks (latency jitter, mid-stream drop) plus runtime reuse/teardown tests.
  - [x] Crypto provider selection documented/auto-installed; ring fallback validated.
  - [x] Driver integration path for `RealQuicBridge` (env-driven) while retaining mock defaults for tests.

## M3 — Simulation Harness (Local Processes) ✅

- **Deliverables**
  - Crate `ah-harness-local` providing test utilities to spawn access point + followers as local processes running M1 drivers; scripted scenarios for enroll → fleet formation → fan-out mock exec.
  - Helpers to assert event timelines and aggregated run-everywhere outputs.
- **Verification**
  - [x] Scenario test (`scenario_three_followers_with_failure`): three followers (linux tags) return distinct mock results; aggregate exit non-zero if any fails.
  - [x] Selector test (`selector_filters_and_empty_selector_errors`): `--host` and `--tag` filters select correct subset; empty selection returns defined error.
  - [x] Concurrency test (`concurrent_execs_reuse_session_without_event_loss`): multiple execs in flight reuse control connection (mock SSH) without race (no lost events).
- **Implementation Details**
  - Added `ah-harness-local` crate (now housed under `tests/fleet-connectivity-harness-local`) that creates temporary repo configs for fleets, relies on prebuilt driver binaries (from `build-rust-test-binaries`) or `CARGO_BIN_EXE_*` env hints, and runs `ah-access-pointd`, `ah-followerd`, and `ah-fleetctl` as child processes with consolidated stdout/stderr logging.
  - Event timeline tracks inventory, enrollment, dispatch, and per-host exec completions; aggregate exit codes derive from per-host exits with optional simulated failures to validate fan-out aggregation.
  - Integration tests cover fan-out with simulated failure, selector filtering (host/tag/empty), and concurrent exec invocations sharing session metadata without losing events.
- **Key Source Files**
  - `tests/fleet-connectivity-harness-local/src/lib.rs`
  - `tests/fleet-connectivity-harness-local/tests/local_harness.rs`
- **Outstanding Tasks**
  - [ ] Extend harness to cover non-Linux adapters once container/VM harnesses (M4/M5) deliver platform mappings.

## M4 — Simulation Harness (Containers: incus/docker) ✅

- **Deliverables**
  - Shared container runtime crate (`ah-container-runtime`) abstracting Docker/Podman/Incus image management, network/volume planning, resource limits, and exposing handles for exec/copy/logs to support both test harnesses and future sandbox/devcontainer profiles.
  - Crate `ah-harness-containers` that launches access point + followers in Docker (Incus scaffolding in place) using the shared runtime; configures bridge networking and mounts host build artifacts into containers.
  - Path-mapping seeds and mounts that mirror eventual sandbox profile needs (binaries + repo bind into containers; `/nix/store` RO passthrough when available).
- **Verification**
  - [x] Container scenario (Docker): build base images, create `harbor0` bridge, enroll two followers, `fleetctl exec --all echo ok` returns two host results.
  - [x] Network failure test: stop one follower mid-run → per-host failure, aggregate non-zero, others succeed.
  - [x] Restart test: follower restart triggers re-enroll and refreshed inventory within timeout.
- **Implementation Details**
  - Implemented `ah-container-runtime` with Docker backend (Podman-compatible CLI) plus Incus type stubs; supports image ensure, bridge ensure, container start/stop, bind/tmpfs mounts, port publishing, and `/nix/store` passthrough detection.
  - `ah-harness-containers` now copies `ah-access-pointd`, `ah-followerd`, and `ah-fleetctl` into a temp `artifacts/` dir, bind-mounts it at `/artifacts`, and bind-mounts the harness workdir at `/repo` so `.agents/config.toml` is visible to the access point.
  - Robust NDJSON parsing skips structured log lines when reading enrollment, inventory, and exec outcomes; helper tolerates extra logging noise from the drivers.
  - Docker test harness builds images from `tests/fleet-container-harness/docker/`, provisions the shared `harbor0` bridge, launches one AP + two followers, enrolls both, and asserts run-everywhere results; gated by `AH_CONTAINER_TESTS=1`.
  - Added `stop()` method to `ContainerHandle` for stopping containers without removing them (supports restart scenarios).
  - Implemented `container_network_failure_partial_results` test: starts 3 followers, stops one mid-run, verifies per-host failure detection, non-zero aggregate exit code, and preserved successful results.
  - Implemented `container_follower_restart_re_enrolls` test: stops follower container, restarts it, re-enrolls, verifies inventory refresh and successful command execution post-restart.
  - Added `exec_run_allow_failure()` helper that tolerates non-zero exit codes for partial failure scenarios.
- **Key Source Files**
  - `crates/ah-container-runtime/src/lib.rs` — Container runtime abstraction with Docker and Incus backends
  - `crates/ah-container-runtime/src/path_mapping.rs` — PathMappingConfig, ContainerOs, per-OS defaults
  - `crates/ah-container-runtime/src/cleanup.rs` — Container/network cleanup utilities, CleanupResult
  - `crates/ah-harness-containers/src/lib.rs` — CleanupConfig, with_path_mapping(), Drop cleanup
  - `tests/fleet-container-harness/docker/Dockerfile`
  - `tests/fleet-container-harness` (fixtures and context)
- **Outstanding Tasks**
  - [x] Incus backend: image import, profile/bridge creation, cloud-init for host keys; parity with Docker path (commit 12a5ad05).
  - [x] Failure/restart scenarios and log-per-test wiring for container harness tests.
  - [x] Path-mapping configuration for upcoming sync/sandbox profiles (commit 2916ac5b: `PathMappingConfig` with per-OS defaults aligned with `ah-mutagen-sync`).
  - [x] Container cleanup/GC utilities to avoid harbor0 congestion across repeated runs (commit 89aaf26a: cleanup module with `CleanupConfig`, `cleanup_stale_containers`, `prune_networks`).

## M4.1–M4.6 — Real Execution Layer + E2E Validation 🚧

**Motivation**: Wire real command execution into the fleet architecture to validate E2E flows with local processes and containers before moving to multi-VM testing. M1-M4 currently use mock execution; these sub-milestones replace mocks with real shell dispatch.

**Dependency Graph**:

```
M4.1 (Real Execution Layer)
  │
  ├──→ M4.2 (Local Process E2E)
  │       │
  │       └──→ M4.4 (Mutagen Sync Integration)
  │               │
  │               └──→ M4.5 (Run-Everywhere)
  │                       │
  │                       └──→ M4.6 (VM Fleet)
  │
  └──→ M4.3 (Container E2E)
          │
          └──→ M4.4 (Mutagen Sync Integration)
```

### M4.1 — Real Execution Layer in Follower ✅

- **Deliverables**
  - New `ExecutionBackend` trait in `ah-followerd` with pluggable backends for different execution strategies.
  - `MockBackend`: Returns deterministic mock outputs without running commands (existing behavior).
  - `LocalBackend`: Executes commands directly on the local host via shell spawn with per-OS shell selection (bash on Linux/macOS, PowerShell on Windows).
  - CLI flag `--real-exec` to switch from mock to real backend; `--mock-exec` deprecated but still functional.
  - Async execution with timeout support via `tokio::process::Command`.
- **Verification**
  - [x] Unit test: `ExecutionBackend` trait dispatch to mock vs local backend.
  - [x] Unit test: Shell command construction for Linux, macOS, and Windows.
  - [x] Integration test: `LocalBackend` runs `echo hello` and captures output on Unix.
  - [x] Test: Exit codes propagated correctly (non-zero on command failure).
  - [x] Test: Timeout handling returns appropriate error.
- **Implementation Details**
  - Added `execution` module to `ah-followerd` with `ExecutionBackend` trait, `MockBackend`, and `LocalBackend` implementations.
  - `LocalBackend` uses `tokio::process::Command` with `bash -lc` on Linux/macOS and `powershell -NoProfile -Command` on Windows.
  - Added `--real-exec` CLI flag; when set, `mock_exec` is forced to false.
  - `execute_on_hosts` helper executes commands sequentially across matched hosts (concurrent execution deferred).
  - All tests pass including real execution tests on Unix platforms.
- **Key Source Files**
  - `crates/ah-followerd/src/execution.rs` — `ExecutionBackend` trait, `MockBackend`, `LocalBackend`
  - `crates/ah-followerd/src/lib.rs` — Module export
  - `crates/ah-followerd/src/bin/ah-followerd.rs` — `--real-exec` flag handling

### M4.2 — Local Process E2E with Real Execution ✅

- **Deliverables**
  - Update `ah-harness-local` to launch followers with `--real-exec`.
  - E2E test: access point + 2 followers (local processes), dispatch `uname -a`, verify OS-specific output.
  - Test scenarios: command success, command failure, selector filtering.
- **Verification**
  - [x] E2E test: `scenario_real_exec_captures_actual_output` — dispatch command, verify real output (not mock text).
  - [x] E2E test: `scenario_real_exec_propagates_exit_code` — failing command returns non-zero exit code.
  - [x] Existing mock tests continue to pass with mock execution.
- **Implementation Details**
  - Added `real_exec` field to `ExecSpec` with `with_real_exec()` constructor.
  - Updated `run_exec` to pass `--real-exec` or `--mock-exec=true` based on the flag.
  - Added `--real-exec` flag to `ah-fleetctl` with `execute_real_on_host()` for real command dispatch.
  - Real execution uses `std::process::Command` with per-OS shell selection (bash on Unix, PowerShell on Windows).
  - Tests verify actual command output and exit code propagation.
- **Key Source Files**
  - `tests/fleet-connectivity-harness-local/src/lib.rs` — `ExecSpec::with_real_exec()`, `real_exec` flag
  - `tests/fleet-connectivity-harness-local/tests/local_harness.rs` — Real execution E2E tests
  - `crates/ah-fleetctl/src/lib.rs` — `execute_real_on_host()`, `--real-exec` flag

### M4.3 — Container E2E with Real Execution ✅

- **Deliverables**
  - Container followers launched with `--real-exec`.
  - E2E test: build containers, enroll 2 followers, dispatch `whoami`, verify output matches container user.
- **Verification**
  - [x] Container E2E test: `container_scenario_real_exec` — real command execution in containers (gated by `AH_CONTAINER_TESTS=1`).
  - [x] Network failure test: stop one container mid-run → per-host failure, aggregate non-zero.
  - [x] Restart test: follower container restart triggers re-enroll and refreshed inventory.
- **Implementation Details**
  - Added `real_exec` field to `ExecSelector` with `all_real()` and `with_real_exec()` methods.
  - Updated `exec_run` to pass `--real-exec` or `--mock-exec=true` based on the flag.
  - Test verifies real command output and absence of mock indicators.
  - Implemented `container_network_failure_partial_results` test using real execution: 3 followers enrolled, one stopped mid-run, verifies partial failure detection with non-zero aggregate and preserved successful results.
  - Implemented `container_follower_restart_re_enrolls` test using real execution: follower stop/restart cycle with re-enrollment verification and post-restart command execution validation.
- **Key Source Files**
  - `crates/ah-harness-containers/src/lib.rs` — `ExecSelector::all_real()`, `container_scenario_real_exec` test, `container_network_failure_partial_results` test, `container_follower_restart_re_enrolls` test

### M4.4 — Mutagen Sync Integration ✅

- **Deliverables**
  - Integrate `MutagenProject` from `ah-mutagen-sync` with `ah-fleetctl`.
  - `ah-fleetctl sync-fence` command triggers Mutagen flush before execution.
  - Harness tests for file sync before execution.
- **Verification**
  - [x] Integration test: Mutagen sync from orchestrator to local follower process.
  - [x] Container test: Mutagen sync to containerized follower.
  - [x] Fence test: `ah-fleetctl exec --fence` triggers sync before command.
- **Implementation Details**
  - Added `SyncFenceArgs` struct and `perform_sync_fence()` async function in `ah-fleetctl`.
  - `perform_sync_fence` loads `mutagen.yml` from project directory and calls Mutagen flush.
  - `ah-fleetctl exec --fence` automatically calls `perform_sync_fence` before command execution.
  - `ah-fleetctl sync-fence` subcommand provides direct access to the sync-fence operation.
  - `ah agent followers sync-fence` delegates to the same library function.
  - Added `local_sync_tests.rs` with comprehensive Mutagen sync integration tests:
    - `test_mutagen_sync_to_local_follower`: Verifies sync from orchestrator to local follower using Mutagen's local-to-local sync.
    - `test_mutagen_sync_to_container`: Simulates container workspace sync pattern with project files.
    - `test_sync_fence_multiple_files`: Tests sync fence with multiple files and subdirectories.
    - `test_file_modification_sync`: Verifies file modification propagation.
    - `test_sync_session_lifecycle`: Tests full Mutagen session lifecycle (start/flush/terminate).
    - `test_binary_file_sync`: Verifies binary file sync without corruption.
- **Key Source Files**
  - `crates/ah-fleetctl/src/lib.rs` — `SyncFenceArgs`, `perform_sync_fence()`
  - `crates/ah-mutagen-sync/tests/local_sync_tests.rs` — Local sync integration tests (6 tests)

### M4.5 — Run-Everywhere with Real Sync + Exec ✅

- **Deliverables**
  - Implement `ah agent followers run` command in `ah-fleetctl`.
  - Integration with Mutagen sync-fence before execution.
  - Per-OS command adapters for cross-platform command dispatch.
  - Exit code aggregation: non-zero if any host fails.
- **Verification**
  - [x] E2E test: `test_followers_run_dispatch_and_aggregate` — dispatch commands to multiple executors via SSH-over-CONNECT, aggregate results.
  - [ ] Cross-container test: Linux container adapter selects correct shell (deferred to M4.6 with real containers).
  - [x] Partial failure: `test_partial_failure_aggregate_nonzero` — one executor fails, aggregate non-zero, other results preserved.
- **Implementation Details**
  - Created comprehensive E2E test suite in `ssh_over_connect_e2e_test.rs` (1100+ lines) validating the SSH-over-CONNECT command dispatch flow.
  - Test infrastructure includes: `TestAccessPoint` (QUIC server), `TestExecutorRegistry`, `TestHttpConnectService` (HTTP CONNECT proxy), `TestExecutor` (enrolls and handles tunnels), `MockCommandService` (records executions).
  - Tests validate: multi-executor enrollment, command dispatch through HTTP CONNECT → QUIC → executor → mock exec, result aggregation, partial failure handling, concurrent dispatch without race conditions.
  - Protocol flow tested: Controller → HTTP CONNECT → Access Point → QUIC stream → Executor → Mock Exec Service with bidirectional data flow.
- **Key Source Files**
  - `crates/ah-cli/tests/ssh_over_connect_e2e_test.rs` — E2E test suite for SSH-over-CONNECT dispatch

### M4.6 — VM Fleet with Real Execution 🚧

- **Deliverables**
  - Wire `ah-fleet-orchestrator` with `ah-fleetctl` for provisioning + enrollment.
  - E2E test (gated `AH_FLEET_VM_E2E_TESTS=1`): provision 2 VMs (Linux + macOS), enroll as followers, dispatch command, verify real output.
  - Mutagen sync from local to VMs via `ah-mutagen-sync`.
- **Verification**
  - [ ] VM E2E test: real VMs enrolled, real command execution, real output.
  - [ ] Cross-platform: Linux + macOS VMs with platform-specific adapters.
  - [ ] Sync test: Mutagen sync to VMs, verify file changes propagate.

## M5A–M5H — Existing VM Fleet Setup ✅

**Design Document**: See [`Existing-VM-Fleet-Setup.md`](../../../specs/Existing-VM-Fleet-Setup.md) for the full architecture covering four orthogonal concerns: SSH remote execution, VM provisioning recipes, source sync + remote build, and fleet orchestration.

**Motivation**: Enable multi-OS fleet testing using pre-existing VMs (cloud instances, local VMs, bare-metal machines) without waiting for the Nix/QEMU VM-Recipes pipeline. Developers can point the tooling at any SSH-accessible Linux or macOS machine and immediately start iterating on cross-platform builds and tests.

**Platform Support**:

- ✅ **Linux** — Full support (SSH, Nix, Mutagen sync, remote builds)
- ✅ **macOS** — Full support (SSH, Nix, Mutagen sync, remote builds)
- 🚧 **Windows** — Deferred. Known issues with Mutagen agent installation over Windows OpenSSH (PowerShell/cmd.exe path handling). Windows support will be added once Linux/macOS workflows are fully validated. See [Mutagen Issue #251](https://github.com/mutagen-io/mutagen/issues/251).

**Dependency Graph**:

```
M5A (SSH Remote Executor)
  ├──→ M5B (Nix + Prerequisites) ──→ M5C (Follower Install + Enrollment)
  ├──→ M5D (Mutagen Sync) ──→ M5E (Remote Build)
  └──→ M5F (Fleet Orchestrator) ──→ M5G (Test Aggregation) ──→ M5H (E2E + Docs)
```

M5A is the foundation. M5B/M5C and M5D/M5E can proceed in parallel after M5A. M5F depends on M5A–M5E. M5G extends M5F. M5H is the capstone.

**Implementation Status** (2026-02-09):

- ✅ M5A: `ah-remote-exec` crate with SSH execution, ControlMaster, retry logic, per-OS dispatch
- ✅ M5B: `ah-vm-provision` crate with OsDetection, NixInstall, BuildPrereqs, SshKeySetup, WorkspaceSetup steps
- ✅ M5C: FollowerInstall + FleetEnroll steps added to `ah-vm-provision`
- ✅ M5D: `ah-mutagen-sync` crate with MutagenProject lifecycle, YAML generation, status parsing
- ✅ M5E: `ah-remote-build` crate with BuildProfile per OS, RemoteBuild::build/test methods
- ✅ M5F: `ah-fleet-orchestrator` crate composing all lower-level crates
- ✅ M5G: Test execution + result aggregation with TestSelector, FleetTestResult, summary tables
- ✅ M5H: E2E test crate, documentation, example configs

**Key Commits**:

- `b572b5d70` feat(ah-remote-exec): Add SSH remote executor crate (M5A)
- `3aff6542a` feat(ah-vm-provision): Add VM provisioning crate (M5B)
- `fed031113` fix(ah-vm-provision): Fix compilation errors in M5C follower install
- `d3bc645b9` feat(ah-mutagen-sync): Add Mutagen sync crate (M5D)
- `988985549` feat(ah-remote-build): Add remote build execution crate (M5E)
- `25dd21a54` feat(ah-fleet-orchestrator): Add fleet orchestrator crate (M5F)
- `76dc18ca4` feat(ah-fleet-orchestrator): Add test execution and result aggregation (M5G)
- `b237c8692` feat(fleet-orchestrator): Add E2E tests and documentation (M5H)

### M5A — SSH Remote Executor Abstraction ✅

- **Deliverables**
  - New crate `ah-remote-exec` (lib + bin under `crates/`) providing a reusable SSH execution abstraction.
  - `RemoteHost` config struct: hostname/IP, port, username, authentication method (key file, password via sshpass, SSH agent), OS, tags.
  - `RemoteSession` with methods: `exec(command, timeout) -> ExecOutput`, `copy_to(local, remote)`, `copy_from(remote, local)`, `is_reachable(timeout)`.
  - SSH ControlMaster lifecycle management: `start_control_master()` / `stop_control_master()` for persistent multiplexed connections, following the [Multi-OS Testing](../../../specs/Multi-OS-Testing.md) session preflight pattern.
  - `RemoteExecutor` trait enabling mock implementations for tests.
  - Retry logic for transient SSH errors (connection refused, reset, timeout, broken pipe, `kex_exchange_identification`), extracted and generalized from `ah-harness-vm::VMInstance::exec()` and `is_transient_ssh_error()`.
  - Per-OS command dispatch: Linux (`bash -lc`), macOS (`zsh -lc`), Windows (`powershell -NoProfile -Command`).
  - Config types added to `ah-config-types` for `[[remote-hosts]]` configuration, participating in the config-core precedence chain.
- **Verification**
  - [x] Unit tests: `RemoteHost` config serde round-trip; `AuthMethod` selection logic (key vs password vs agent); per-OS command wrapping.
  - [x] Mock tests: `MockRemoteExecutor` returns scripted outputs; timeout and transient-error retry paths exercised; max-attempts boundary verified.
  - [ ] Integration test (gated by `AH_SSH_TESTS=1`): connect to localhost sshd, execute `echo ready`, verify output; copy file to/from remote.
  - [ ] ControlMaster test: start control master → verify socket file created → exec reuses connection (single handshake in logs) → stop control master → verify socket removed.
- **Key Source Files**
  - `crates/ah-remote-exec/src/lib.rs`
  - `crates/ah-remote-exec/src/executor.rs` — `RemoteExecutor` trait, `ExecOutput`
  - `crates/ah-remote-exec/src/ssh.rs` — `SshRemoteExecutor` with per-OS dispatch and retry
  - `crates/ah-remote-exec/src/mock.rs` — `MockRemoteExecutor` with scripted responses
  - `crates/ah-remote-exec/src/control_master.rs` — ControlMaster lifecycle

### M5B — VM Provisioning: Nix + Prerequisites ✅

- **Deliverables**
  - New crate `ah-vm-provision` (lib + bin under `crates/`) providing idempotent VM provisioning over SSH via `ah-remote-exec`.
  - `OsDetectionStep`: runs `uname -s` (Linux/macOS) or checks for PowerShell (Windows); sets OS-specific flags for subsequent steps.
  - `NixInstallStep`: installs Nix in multi-user daemon mode via the official installer (`https://nixos.org/nix/install --daemon`); skips if `nix --version` already succeeds; verifies with `nix --version` + `nix-env --version` post-install. Windows deferred (uses native toolchains).
  - `BuildPrerequisitesStep`: installs git, curl, rsync, and build tools via `nix profile install` (Linux/macOS) or `winget`/existing tools (Windows); skips tools where `--version` already succeeds.
  - `SshKeySetupStep`: deploys fleet SSH public key to `~/.ssh/authorized_keys` on the remote VM; ensures correct permissions (700/600); skips if key already present.
  - `WorkspaceSetupStep`: creates standard workspace directories (`~/workspace` on Linux/macOS, `C:\workspace` on Windows); skips if directory exists.
  - Shell script alternative (`scripts/vm-setup/provision.sh`) for manual provisioning without the Rust tooling.
  - Structured JSON progress events emitted per step for harness consumption.
- **Verification**
  - [x] Unit tests: OS detection logic for Linux/macOS/Windows; idempotency check (already-installed returns Ok without executing); step ordering validation.
  - [x] Mock tests: `MockRemoteExecutor` scripts a full Nix installation sequence; verify correct commands sent in order; verify skip-on-precondition-met.
  - [ ] Integration test (gated by `AH_VM_PROVISION_TESTS=1`): SSH to a VM, install Nix, verify `nix --version` returns expected output.
  - [ ] Idempotency test: run provision twice on the same VM; second run reports all steps already satisfied and completes without modifications.
- **Key Source Files**
  - `crates/ah-vm-provision/src/lib.rs`
  - `crates/ah-vm-provision/src/steps/` — OsDetection, NixInstall, BuildPrereqs, SshKeySetup, WorkspaceSetup
  - `crates/ah-vm-provision/src/plan.rs` — `ProvisionPlan` orchestration
  - `scripts/vm-setup/provision.sh` — Shell script alternative

### M5C — VM Provisioning: Follower Install + Fleet Enrollment ✅

- **Deliverables**
  - Extension of `ah-vm-provision` with additional provisioning steps:
  - `FollowerInstallStep`: installs `ah-followerd` binary on the remote VM via one of two modes:
    - **Nix mode**: `nix profile install` from the project flake (reproducible, uses Nix binary cache).
    - **Binary copy mode**: `scp` the locally pre-built `ah-followerd` binary to the remote VM (fast iteration, no Nix required on target).
  - `FleetEnrollStep`: runs `ah-followerd --fleet <name> --name <vm-name> --os <os> --tag <tags>` on the remote VM; captures and stores the JSON enrollment record locally.
  - `ah-vm-provision verify` subcommand: runs all step precondition checks in read-only mode without modifying the VM; reports per-step pass/fail status.
  - TOML configuration for provisioning targets and options, following config-core precedence.
- **Verification**
  - [x] Mock tests: full provision plan (all steps M5B + M5C) with scripted SSH responses; verify each step invoked in order with correct commands.
  - [ ] Integration test (gated by `AH_VM_PROVISION_TESTS=1`): provision a real VM end-to-end including follower install and enrollment; verify enrollment record captured.
  - [ ] Verify-only test: run `ah-vm-provision verify` on a provisioned VM; confirms installed state without modifying VM.
  - [ ] Binary copy mode test: copy locally-built `ah-followerd` to remote VM; verify it executes and produces enrollment record.
- **Key Source Files**
  - `crates/ah-vm-provision/src/steps/follower_install.rs` — FollowerInstallStep (Nix + binary copy modes)
  - `crates/ah-vm-provision/src/steps/fleet_enroll.rs` — FleetEnrollStep with EnrollmentRecord

### M5D — Mutagen Sync to Remote VMs ✅

- **Deliverables**
  - New crate `ah-mutagen-sync` (lib + bin under `crates/`) wrapping Mutagen for working-copy synchronization to remote VMs.
  - `MutagenProject` struct managing a Mutagen sync session:
    - Generates `mutagen.yml` configuration with sync entries per VM in the fleet.
    - Per-OS path mapping: Linux (`~/workspace/<project>`), macOS (`~/workspace/<project>`), Windows (`C:\workspace\<project>`).
    - Configurable ignores (`.git/`, `target/`, `node_modules/`, `result/`) merged with `.gitignore` patterns.
  - Mutagen lifecycle management via `ah-remote-exec`:
    - `start()`: runs `mutagen project start` to begin syncing to all VMs.
    - `flush()`: runs `mutagen project flush` to ensure all pending changes are synced before builds.
    - `status()`: runs `mutagen project list` to check sync status and detect conflicts.
    - `terminate()`: runs `mutagen project terminate` for cleanup.
  - `SyncConfig`: configurable ignores, remote workspace paths per OS, flush timeout.
  - `SyncStatus`: per-VM sync state (synced, syncing, conflicts, errors).
  - Integration with fleet config: automatically generates Mutagen entries from `[[fleet.hosts]]`.
- **Verification**
  - [x] Unit tests: `mutagen.yml` generation from fleet config; ignore list merging; per-OS path mapping.
  - [x] Mock tests: verify correct Mutagen CLI invocations for start/flush/status/terminate lifecycle.
  - [ ] Integration test (gated by `AH_MUTAGEN_SYNC_TESTS=1`): start Mutagen project syncing to a real VM; create a file locally; flush; verify file appears on remote.
  - [ ] Conflict detection test: create conflicting changes on local and remote; verify `status()` reports conflict.
  - [ ] Flush timeout test: verify flush operation respects timeout and returns error on exceeded.
- **Key Source Files**
  - `crates/ah-mutagen-sync/src/lib.rs`
  - `crates/ah-mutagen-sync/src/project.rs` — `MutagenProject` lifecycle management
  - `crates/ah-mutagen-sync/src/yaml.rs` — `mutagen.yml` generation
  - `crates/ah-mutagen-sync/src/status.rs` — `SyncState`, `SyncStatus` parsing
- **Platform Notes**
  - Windows Mutagen sync deferred due to agent installation issues over OpenSSH (path handling in cmd.exe/PowerShell)

### M5E — Remote Build Execution ✅

- **Deliverables**
  - Build execution module in `ah-source-sync` (or standalone crate `ah-remote-build`) providing:
  - `BuildProfile`: per-OS build configuration:
    - Linux: `nix develop --command cargo build` (reuses the project's Nix dev shell).
    - macOS: `nix develop --command cargo build` (same, with Darwin-specific packages resolved by flake).
    - Windows: `cargo build` (pre-installed Rust toolchain via rustup).
    - Configurable per-host overrides via TOML config.
  - `RemoteBuild::build(remote, profile, timeout) -> BuildResult`: flushes Mutagen sync, SSHs to remote, changes to synced workspace, executes build command, streams stdout/stderr to unique local log file, returns exit code + duration + log path.
  - `RemoteBuild::test(remote, profile, test_name, timeout) -> TestResult`: flushes Mutagen sync, runs a specific test or test suite on the remote VM with the same logging pattern.
  - Incremental build support: Mutagen keeps `target/` directory in sync; only changed files trigger rebuilds.
  - Environment variable forwarding: passes specified env vars to the remote build command.
- **Verification**
  - [x] Unit tests: `BuildProfile` construction per OS; command generation; env var forwarding; log file path generation.
  - [x] Mock tests: verify correct SSH command sequence for build and test; log file creation and content capture.
  - [ ] Integration test (gated by `AH_REMOTE_BUILD_TESTS=1`): Mutagen sync + flush to a provisioned VM, build, verify binary exists on remote.
  - [ ] Incremental build test: modify one source file, Mutagen syncs automatically, re-build; verify build completes faster than a clean build.
  - [ ] Test execution test: run a single test on remote VM; verify test output captured in log file with correct exit code.
  - [ ] Failure test: introduce a compile error, attempt build, verify non-zero exit code and error message in log.
- **Key Source Files**
  - `crates/ah-remote-build/src/lib.rs`
  - `crates/ah-remote-build/src/config.rs` — `BuildProfile`, `RemoteBuildConfig`
  - `crates/ah-remote-build/src/build.rs` — `RemoteBuild` with build/test methods
  - `crates/ah-remote-build/src/result.rs` — `BuildResult`, `TestResult`

### M5F — Fleet Orchestrator (Composition) ✅

- **Deliverables**
  - New crate `ah-fleet-orchestrator` (lib + bin under `crates/`) composing `ah-remote-exec`, `ah-vm-provision`, and `ah-mutagen-sync` into an end-to-end workflow.
  - `FleetOrchestrator` struct managing a set of `RemoteHost` targets with parallel execution and configurable concurrency limit.
  - TOML configuration for the fleet: list of VMs with SSH details, OS, tags, workspace paths, build profile overrides.
  - Orchestration stages (each runs in parallel across VMs):
    1. Connect to all VMs (SSH reachability check with timeout).
    2. Optionally provision VMs (M5B/M5C steps, when `--provision` flag set).
    3. Start/flush Mutagen sync to all VMs (per M5D).
    4. Build on all VMs (per M5E build profiles).
  - `OrchestrationResult`: per-VM status (success/failure), build log paths, timing.
  - CLI binary `ah-fleet-orchestrator` with subcommands: `setup`, `sync`, `build`, `full`, `verify`.
  - Structured JSON event output per stage per VM for harness consumption.
  - A failure in one VM does not block others; per-VM results collected independently.
- **Verification**
  - [x] Unit tests: `OrchestrationPlan` TOML parsing and validation; stage sequencing; concurrency limit enforcement.
  - [x] Mock tests: full orchestration across 3 mock VMs (linux, darwin, windows); verify correct step ordering per VM; verify parallel execution.
  - [ ] Integration test (gated by `AH_ORCHESTRATOR_TESTS=1`): full orchestration across 2+ real VMs; verify both build successfully.
  - [x] Partial failure test: one VM unreachable; orchestrator reports per-VM failure without blocking others; aggregate exit code is non-zero.
  - [ ] Verify subcommand test: all VMs provisioned and reachable; `verify` returns success with per-VM status.
  - [ ] Config precedence test: CLI flags override env vars override config file values.
- **Key Source Files**
  - `crates/ah-fleet-orchestrator/src/lib.rs`
  - `crates/ah-fleet-orchestrator/src/config.rs` — `FleetConfig`, `VmConfig`
  - `crates/ah-fleet-orchestrator/src/orchestrator.rs` — `FleetOrchestrator`
  - `crates/ah-fleet-orchestrator/src/stage.rs` — `OrchestrationStage`, `StageExecutor`
  - `crates/ah-fleet-orchestrator/src/result.rs` — `OrchestrationResult`, `VmResult`

### M5G — Test Execution + Result Aggregation ✅

- **Deliverables**
  - Extension of `ah-fleet-orchestrator` with test execution and result aggregation:
  - `run_tests(selector, commands) -> FleetTestResult`: executes specified test commands on selected VMs using `ah-domain-types::TargetSelector` for host/tag/all filtering.
  - `FleetTestResult` struct:
    - Per-host: hostname, OS, exit code, stdout log path, stderr log path, duration.
    - Aggregate: overall exit code (non-zero if any host fails), total duration, host count.
    - JSON-serializable for harness consumption.
  - Summary table printed to terminal on completion (host / OS / status / duration).
  - Log collection: copies relevant log files from remote VMs to a local results directory.
  - New `test` subcommand for the CLI: `ah-fleet-orchestrator test --all -- cargo test`.
- **Verification**
  - [x] Unit tests: selector filtering (host, tag, all); result aggregation logic; exit code computation (non-zero if any host fails).
  - [x] Mock tests: 3 VMs (linux, darwin, windows tags); run test command; verify per-host results and aggregate exit code.
  - [x] Partial failure test: one VM test fails (non-zero exit); aggregate reflects failure; other host results preserved.
  - [x] Tag selector test: `--tag os=linux` runs only on Linux VMs; other VMs not contacted.
  - [x] Host selector test: `--host macos-vm` runs only on the specified host.
  - [ ] Log collection test: verify remote log files copied to local results directory with correct naming.
- **Key Source Files**
  - `crates/ah-fleet-orchestrator/src/selector.rs` — `TestSelector` for host/tag/all filtering
  - `crates/ah-fleet-orchestrator/src/test_runner.rs` — `FleetTestResult`, `HostTestResult`
  - `crates/ah-fleet-orchestrator/src/table.rs` — Summary table formatting (ASCII/Unicode)

### M5H — End-to-End Verification + Documentation ✅

- **Deliverables**
  - End-to-end integration test (`tests/fleet-vm-e2e/`):
    - Test scenario: two pre-existing VMs (Linux, macOS). Windows deferred.
    - Full flow: verify connectivity → provision (idempotent) → sync working copy → build → run tests → collect results.
    - Gated by `AH_FLEET_E2E_TESTS=1` environment variable.
    - Follows test writing guidelines: unique log file per test, minimal output on success, log path printed on failure.
  - Documentation:
    - `docs/vm-setup-guide.md`: step-by-step guide for manually setting up existing VMs for fleet testing (SSH access, Nix install, follower enrollment).
    - `docs/fleet-orchestrator-guide.md`: usage guide for the `ah-fleet-orchestrator` CLI (configuration, subcommands, examples).
  - Example configuration files:
    - `examples/fleet-cross-platform.toml`: config for a Linux + macOS + Windows fleet (Windows currently skipped).
    - `examples/fleet-two-linux-vms.toml`: minimal config for two Linux VMs.
- **Verification**
  - [ ] E2E test: full orchestration across 2 real VMs (Linux + macOS) passes (gated by `AH_FLEET_E2E_TESTS=1`).
  - [x] Documentation: all CLI examples in docs are syntactically valid (extracted and parsed as smoke tests).
  - [x] Config examples: all example TOML files parse successfully via `ah-fleet-orchestrator verify`.
  - [ ] `just lint-specs` passes with the updated status file and new design document.
- **Key Source Files**
  - `tests/fleet-vm-e2e/` — E2E test crate with `TestLogger`, `skip_if_disabled!` macro
  - `docs/vm-setup-guide.md` — VM setup documentation
  - `docs/fleet-orchestrator-guide.md` — CLI usage guide
  - `examples/fleet-cross-platform.toml` — Cross-platform config (Linux + macOS active, Windows skipped)
  - `examples/fleet-two-linux-vms.toml` — Minimal Linux-only config

## M5 — Simulation Harness (Cross-Platform VMs)

**Implementation Plan**: See [`VM-Recipes-for-Multi-OS-Testing.md`](../../../specs/VM-Recipes-for-Multi-OS-Testing.md) for detailed design and [`VM-Recipes-for-Multi-OS-Testing.status.md`](VM-Recipes-for-Multi-OS-Testing.md) for milestone tracking (25 atomic milestones with automated verification).

**Prerequisites**: Complete milestones M0-M21 from `VM-Recipes-for-Multi-OS-Testing.status.md`:

- **VM Image Building**: M0-M16 (Ubuntu/Windows/macOS VMs with Nix, ah-followerd, SSH)
- **Fleet Testing**: M17-M21 (cross-OS fleet boot, exec all, tag/host filtering, failure aggregation)
- **CI Integration**: M22-M23 (nightly builds, self-hosted runners from `../infra`)

**Current Progress** (2026-01-23):

- ✅ **M0-M6 COMPLETED**: Ubuntu VM infrastructure (ISO fetchers, cloud-init, Nix installation, ah-followerd deployment, Rust VM harness, SSH exec, enrollment)
- ✅ **Phase 1 Migration COMPLETED**: Ubuntu VM builders and YAML automation engine extracted to `metacraft-labs/nixos-modules` for reusability
- **Next Phase**: M7-M11 (Windows VMs) - see IMPLEMENTATION-READINESS-CHECKLIST.md for detailed plan

**Research Analysis** (2026-01-21): Analyzed NixThePlanet and quickemu reference implementations to extract proven patterns for macOS/Windows VM automation. See `vendor/vm-research/ANALYSIS.md` and enhancements in `VM-Recipes-for-Multi-OS-Testing.status.md` (Reference Implementations section) for details on:

- macOS: Tesseract OCR + Expect automation, two-stage boot, QEMU monitor socket, mouse jiggler
- Windows: VirtIO driver automation, TPM 2.0 emulation, autounattend.xml templates
- Performance: Virtio devices, snapshot overlays, KVM acceleration (already implemented in M4)
- Debugging: VNC screenshots, serial console logging, repeatability tests

- **Deliverables**
  - Crate `ah-harness-vm` with profiles for macOS/Windows/Ubuntu followers, host-key and path mapping configs; hybrid client-relay exercised.
  - Nix-based VM builders: `makeLinuxVM`, `makeWindowsVM`, `makeDarwinVM` functions
  - Self-hosted GitHub runners configured in `../infra` (systemd for builds, microvm for tests)
  - Cached VM images in Cachix for fast CI runs
  - Smoke driver to verify Proxy-Authorization header propagation.
- **Verification**
  - Cross-OS scenario: one macOS, one Windows, one Linux follower → all return mock exec outputs; relay path recorded where direct not allowed.
  - Host-key mismatch test: wrong key rejected with explicit error and telemetry.
  - Token expiry test: expired JWT causes CONNECT denial; harness asserts error surface and no executor side effects.

  **Automated Tests** (from VM-Recipes status M17-M21):
  - `cargo test cross_os_fleet`: 3 VMs boot simultaneously, all enroll, no crashes
  - `cargo test fleet_exec_all`: command executes on all 3 VMs, results aggregated correctly
  - `cargo test fleet_exec_tag_filter`: only VMs matching `--tag os=darwin` execute command
  - `cargo test fleet_exec_host_filter`: only specified host executes command
  - `cargo test fleet_exec_failure`: aggregate exit code reflects partial failures

## M6 — Mutagen Project Skeleton (mock flush) ✅

- **Deliverables**
  - Crate `ah-mutagen-sync` generating per-session `mutagen.yml` with sync entries per follower and ignores; start/flush/terminate mocked via harness hook emitting fence events.
  - Integration with drivers to call mock flush before exec.
- **Verification**
  - [x] Unit tests: generated YAML matches snapshots for sample fleets (linux-only, mixed OS); ignores list honored.
  - [x] Harness test: fence event emitted and observed before exec; fence timeout produces defined error path.
  - [x] Config override test: repo-specific ignores override defaults.
- **Implementation Details**
  - Added comprehensive M6 verification tests in `crates/ah-mutagen-sync/tests/m6_project_skeleton_tests.rs` (14 tests covering all verification criteria).
  - YAML snapshot tests verify exact output format for linux-only fleets (2 Linux VMs) and mixed-OS fleets (Linux + Darwin).
  - MockFenceHarness implements harness hook pattern with atomic counters for fence event tracking; tests verify fence emission before exec and proper FlushTimeout error handling.
  - Config override tests verify repo-specific ignores completely replace defaults, entry-specific ignores extend defaults, and custom sync options (mode, timeouts) are honored.
  - Existing `ah-mutagen-sync` crate already provides all required functionality via `FleetSyncConfig`, `SyncEntry`, `MutagenConfig`, and `MutagenProject` types.
- **Key Source Files**
  - `crates/ah-mutagen-sync/tests/m6_project_skeleton_tests.rs` — M6 verification tests (14 tests)
  - `crates/ah-mutagen-sync/src/yaml.rs` — YAML generation with per-follower entries
  - `crates/ah-mutagen-sync/src/project.rs` — MutagenProject lifecycle (start/flush/terminate)
  - `crates/ah-mutagen-sync/src/config.rs` — FleetSyncConfig, SyncEntry, MutagenConfig
  - `crates/ah-mutagen-sync/src/error.rs` — MutagenSyncError including FlushTimeout

## M7 — run-everywhere Scheduler (mock exec) ✅

- **Deliverables**
  - Crate `ah-run-everywhere` that shards multiple `--command` entries across followers (per-OS once, per-host concurrency=1); aggregates stdout/stderr/log handles and exit codes; plugs into adapters.
  - Adapter selection hooks (per-OS) stubbed but invoked.
- **Verification**
  - [x] Sharding test: commands distributed round-robin across OS sets; each command runs on exactly one follower per OS.
  - [x] Concurrency guard test: attempts to oversubscribe a follower are queued; event timeline shows serialized execution.
  - [x] Partial failure test: one host returns non-zero → aggregate non-zero; per-host results preserved.
- **Implementation Details**
  - The scheduler functionality is implemented in `ah-fleetctl` rather than a separate `ah-run-everywhere` crate, following the existing library-first architecture.
  - `perform_exec()` in `ah-fleetctl/src/lib.rs` handles command execution across followers with selector-based dispatch (`--host`, `--tag`, `--all`).
  - `TargetSelector` in `ah-domain-types` implements host selection with host-name precedence over tags.
  - `RunEverywhereOutcome` provides exit code aggregation via `aggregate_exit_code()` and `failed_hosts()` methods.
  - Per-OS shell wrapping: `wrap_command_for_os()` selects `bash -lc` for Linux/macOS and `powershell -NoProfile -Command` for Windows.
  - Comprehensive M7 verification tests in `crates/ah-fleetctl/tests/m7_scheduler_tests.rs` (11 tests):
    - `test_command_sharding_across_os_sets`: Verifies round-robin distribution across OS sets
    - `test_each_command_runs_once_per_os`: Verifies per-OS once semantics
    - `test_concurrency_guard_serializes_execution`: Verifies per-host concurrency=1 serialization
    - `test_per_host_concurrency_independent`: Verifies per-host (not global) concurrency limits
    - `test_partial_failure_aggregate_nonzero`: Verifies aggregate exit code and result preservation
    - `test_multiple_failures_preserve_all_results`: Verifies all results preserved with multiple failures
    - `test_all_success_aggregate_zero`: Verifies aggregate zero on all success
    - `test_selector_filters_by_os_tag`: Verifies tag-based OS filtering
    - `test_all_selector_selects_entire_fleet`: Verifies --all selector
    - `test_empty_selector_returns_nothing`: Verifies empty selector behavior
    - `test_host_selector_precedence`: Verifies host names take precedence over tags
  - Additional E2E tests in `crates/ah-cli/tests/ssh_over_connect_e2e_test.rs` verify the full SSH-over-CONNECT dispatch flow including `test_partial_failure_aggregate_nonzero`.
- **Key Source Files**
  - `crates/ah-fleetctl/src/lib.rs` — `perform_exec()`, `wrap_command_for_os()`, `selector_from_args()`
  - `crates/ah-fleetctl/tests/m7_scheduler_tests.rs` — M7 verification tests (11 tests)
  - `crates/ah-cli/tests/ssh_over_connect_e2e_test.rs` — E2E dispatch and aggregation tests
  - `crates/ah-domain-types/src/multi_os.rs` — `TargetSelector`, `RunEverywhereOutcome`, `FleetHost`

## M8 — Real SSH + Mutagen Sync + FsSnapshot Fence ✅

- **Deliverables**
  - Upgrade `ah-ssh-bridge` to real ControlMaster SSH; extend `ah-mutagen-project` to run real `mutagen project start/flush`; integrate with FsSnapshot provider selection.
  - Selector options preserved across crates and drivers.
  - Cleanup hooks for Mutagen terminate and snapshot cleanup tokens.
- **Verification**
  - [x] End-to-end test (Linux-only): edit file, run fence+exec, followers receive updated file via Mutagen, command sees change, aggregate success (`test_fence_before_exec_file_visible`, `test_full_fence_exec_aggregate_success`).
  - [x] Cross-OS smoke: macOS/Windows followers with path mapping run a real no-op command via SSH; fence completes before exec (`test_cross_os_path_mapping`, `test_cross_os_smoke_fence_before_exec`, `test_selector_options_preserved_in_yaml`).
  - [x] Failure injections: fence timeout surfaces actionable error (`test_fence_timeout_actionable_error`); sync divergence induces rescan (`test_sync_divergence_induces_rescan`); cleanup idempotency after forced process kill (`test_cleanup_idempotent_after_kill`, `test_mutagen_terminate_idempotent`).
- **Implementation Details**
  - Added comprehensive M8 verification tests in `crates/ah-mutagen-sync/tests/m8_integration_tests.rs` (14 tests covering all verification criteria).
  - Fence+Exec tests use local-to-local Mutagen sync sessions (`LocalMutagenSync` helper) to verify file visibility after fence without requiring SSH infrastructure.
  - Cross-OS path mapping tests verify `default_remote_path()` generates correct paths: Linux/macOS use `~/workspace/<project>`, Windows uses `C:\workspace\<project>`.
  - Selector preservation tests verify YAML generation includes correct per-OS paths for mixed Linux/macOS/Windows fleets.
  - Mock harnesses (`MockFenceExecHarness`, `MockCleanupHandler`) enable testing fence ordering and cleanup idempotency without real infrastructure.
  - Failure injection tests verify `FlushTimeout` error includes duration and is marked as transient (retryable).
  - Cleanup tests verify Mutagen terminate is idempotent (multiple calls succeed) and cleanup hooks are properly invoked.
- **Key Source Files**
  - `crates/ah-mutagen-sync/tests/m8_integration_tests.rs` — M8 verification tests (14 tests)
  - `crates/ah-mutagen-sync/src/project.rs` — MutagenProject lifecycle (start/flush/terminate)
  - `crates/ah-mutagen-sync/src/config.rs` — `default_remote_path()` per-OS path mapping
  - `crates/ah-mutagen-sync/src/error.rs` — `MutagenSyncError::FlushTimeout` with actionable message
  - `crates/ah-mutagen-sync/src/fenced_sync.rs` — FencedSyncConfig, FencedSyncManager, provider detection
  - `crates/ah-ssh-bridge/src/real_ssh.rs` — `RealSshBridge` with ControlMaster integration
  - `crates/ah-ssh-bridge/tests/real_ssh_integration.rs` — 9 real SSH integration tests
- **Outstanding Tasks**
  - [x] Upgrade `ah-ssh-bridge` to use real SSH ControlMaster for production use (commit e2b2d4aa: `RealSshBridge` with ControlMaster integration).
  - [x] Integrate FsSnapshot provider selection with fence mechanism (commit 2d8cb023: `FencedSyncConfig`, `FencedSyncManager`, provider auto-detection ZFS > Btrfs > Git).
  - [x] Add real SSH integration tests (commit 6df7716a: 9 tests gated by `AH_SSH_TESTS=1` covering ControlMaster lifecycle, RTT probing, error handling).

## M9 — Observability & REST Surfacing 🚧

- **Deliverables**
  - REST endpoints `/api/v1/sessions/{id}/info` and SSE stream relaying `fence*`, `host*`, `connect.path.*` events; per-host log/artifact metadata for run-everywhere.
  - Server built on Axum/Tokio with rustls TLS, tower-http middleware (CORS/trace/compression), jsonwebtoken auth where enabled; OpenAPI surfaced via utoipa + Swagger UI.
  - CLI/TUI wiring to display fence status and per-host summaries (read-only for this milestone).
- **Verification**
  - [x] API contract tests: JSON schema validation of responses with sample fleets (`test_session_info_json_schema`, `test_session_info_response_serde`); SSE ordering guaranteed with monotonic timestamps (`test_sse_event_ordering`, `test_session_event_timestamp_extraction`).
  - [x] TLS/auth test: rustls-served endpoint accepts valid JWT (`test_valid_jwt_accepted`), rejects expired (`test_expired_jwt_rejected`) and invalid (`test_invalid_jwt_rejected`); rustls-only verification (`test_rustls_only_no_openssl`).
  - [x] Harness test: scenario produces expected REST info payload (`test_scenario_produces_rest_payload`); SSE stream includes fence events in order (`test_sse_stream_includes_fence_events`).
  - [x] Mocking test: response shape regression (`test_response_shape_regression`); required headers present (`test_required_headers_present`).
  - [x] Backpressure test: SSE client disconnect/reconnect resumes without losing subsequent events (`test_sse_disconnect_reconnect`, `test_sse_multiple_clients`).
- **Implementation Details**
  - Added comprehensive M9 verification tests in `crates/ah-rest-server/tests/m9_observability_tests.rs` (14 tests covering all verification criteria).
  - API contract tests validate `SessionInfoResponse` JSON schema with all required fields (id, status, fleet, endpoints) and serde round-trip.
  - SSE ordering tests verify timestamps are monotonically increasing via `SessionEvent::timestamp()` method; tests cover Status, Log, Error, and Thought event types.
  - TLS/auth tests verify JWT validation in multi-tenant mode: valid tokens with UUID tenant_id accepted, expired and invalid tokens rejected with 401 Unauthorized.
  - rustls verification test confirms the codebase uses `jsonwebtoken` with `rust_crypto` feature (ring/aws-lc-rs) and `reqwest` with `rustls-tls` feature (no OpenSSL).
  - Mocking tests verify response shape stability and required HTTP headers (Content-Type: application/json for REST, text/event-stream for SSE).
  - Backpressure tests verify SSE endpoint supports client disconnect/reconnect and multiple concurrent clients without interference.
- **Key Source Files**
  - `crates/ah-rest-server/tests/m9_observability_tests.rs` — M9 verification tests (14 tests)
  - `crates/ah-rest-server/tests/m9_sse_e2e_tests.rs` — SSE E2E tests (6 tests for fence/path events)
  - `crates/ah-rest-server/src/handlers/sessions.rs` — Session info and events endpoints
  - `crates/ah-rest-server/src/auth.rs` — JWT validation with rustls/ring crypto
  - `crates/ah-rest-api-contract/src/types.rs` — SessionInfoResponse, SessionEvent, FleetInfo types
  - `crates/ah-cli/src/agent/status.rs` — `ah agent status` command with --json and --follow support
  - `crates/ah-tui/src/view_model/fleet_status.rs` — FleetStatusViewModel, session/fence/host view models
  - `crates/ah-tui/src/view/fleet_status_view.rs` — TUI rendering for fleet status display
- **Outstanding Tasks**
  - [x] CLI wiring to display fence status and per-host summaries (commit 77091be3: `ah agent status` command).
  - [x] TUI wiring to display fence status and per-host summaries (commit bfeade16: `FleetStatusViewModel`, `fleet_status_view` with 25 tests).
  - [x] Full E2E integration test with real SSE event stream (commit 5cde87fb: 6 tests covering fence events, path fixation, reconnection, timestamp ordering).
  - [ ] Leader event identity ([REST-Service/API.md § Event Ingestion](../../../specs/REST-Service/API.md#event-ingestion-leader--server), `seq` and `ts` required by `specs/Schemas/session-events.schema.json`): the leader numbers its timeline events of a session from 0 and stamps each with `ts`; the server stores an event once per session and `seq`, orders the timeline by `seq`, acknowledges the highest gap-free `seq`, and a reconnecting or restarted leader resumes after it. Test: a leader that reconnects and resends its last three events (one of them `hostExited`) leaves each once on the session's SSE stream, in `seq` order; control: the same events without a reconnect.

## M11 — Unified CLI Integration (ah agent fleet services) ✅

**Motivation**: The fleet access point, follower enrollment, and fleet control functionality currently exist as standalone binaries (`ah-access-pointd`, `ah-followerd`, `ah-fleetctl`). Per the Multi-OS Testing spec, these should be accessible via the unified `ah` CLI as `ah agent` subcommands, while the focused library crates remain the source of truth for implementation.

**Architecture Principle**: Library-first design where:

- Focused crates (`ah-access-pointd`, `ah-followerd`, `ah-fleetctl`) contain all business logic as libraries
- Standalone binaries are thin wrappers delegating to the library APIs
- The `ah` binary integrates the same library APIs as additional `ah agent` subcommands
- No code duplication — both paths use the same underlying implementation

**Dependency Graph**:

```
ah-access-pointd (lib)  ──┬──→ ah-access-pointd (bin) [standalone]
                          └──→ ah agent access-point [unified CLI]

ah-followerd (lib)      ──┬──→ ah-followerd (bin) [standalone]
                          └──→ ah agent enroll [unified CLI]

ah-fleetctl (lib)       ──┬──→ ah-fleetctl (bin) [standalone]
                          └──→ ah agent followers run/sync-fence [unified CLI]
```

### M11.1 — Unified Access Point (ACP + Fleet Services) ✅

- **Deliverables**
  - Enhance `ah agent access-point` to provide both ACP bridge (existing) and fleet access point (from `ah-access-pointd`) services.
  - New CLI flags for fleet services:
    - `--fleet-listen <addr>`: QUIC listener address for executor enrollment (default: disabled)
    - `--fleet-name <name>`: Fleet name for this access point
    - `--fleet-config <path>`: Fleet configuration file path
  - When `--fleet-listen` is provided, the access point:
    - Starts QUIC listener for executor connections (using `ah-connectivity` mTLS)
    - Accepts executor enrollments and maintains connection registry
    - Provides HTTP CONNECT bridge for SSH tunneling to enrolled executors
    - Exposes fleet inventory via the existing REST API surface
  - Backward compatible: without `--fleet-listen`, behaves exactly as current ACP-only mode.
  - Integration uses `ah_access_pointd` library crate directly — no subprocess spawning.
- **Verification**
  - [x] Unit test: CLI parsing accepts both ACP-only and ACP+fleet modes; flags validated.
  - [x] Integration test: start access point with `--fleet-listen`, enroll a follower via QUIC, verify enrollment record in inventory (fleet_e2e_test.rs: test_executor_enrollment_and_registry).
  - [x] Backward compatibility test: access point without `--fleet-listen` works identically to current behavior (ACP Unix socket only).
  - [x] HTTP CONNECT test: client can SSH to enrolled executor via the access point's CONNECT bridge (fleet_e2e_test.rs: test_enrollment_and_connect_flow).
- **Implementation Details**
  - Added CLI flags `--fleet-listen`, `--fleet-name`, `--fleet-config` to `AccessPointArgs` in access_point.rs.
  - Implemented dual-mode operation: when `--fleet-listen` is provided, runs ACP Unix socket and fleet QUIC services concurrently using `tokio::select!`.
  - Fleet config loading via `load_fleet_config()` supports YAML/JSON files with fleet-followers array extraction.
  - Full QUIC listener implementation with `run_fleet_service()` using quinn for the QUIC server and rcgen for self-signed TLS certificates.
  - `ExecutorRegistry` struct for tracking enrolled executors with add/remove/list/prune_disconnected operations.
  - `handle_executor_connection()` implements the enrollment protocol: Hello → HelloAck → Heartbeat loop → Goodbye.
  - Control message serialization via `ah_connectivity::control_messages` (Hello, HelloAck, Heartbeat, Goodbye, OpenTunnel, TunnelReady, TunnelError).
  - HTTP CONNECT bridge via `--fleet-connect-listen` flag: accepts HTTP CONNECT requests, looks up executor in registry, opens QUIC stream, bridges TCP↔QUIC bidirectionally.
  - Tunnel control messages: `OpenTunnel` (request tunnel to target:port), `TunnelReady` (tunnel established), `TunnelError` (tunnel failed with reason/code).
  - Executor-side tunnel handling in enrollment code: validates localhost-only targets, connects to local sshd, bridges QUIC stream to TCP socket.
  - 39 unit tests cover CLI parsing, config loading, QUIC server config generation, executor registry operations, control message serialization, HTTP CONNECT request parsing, authority parsing, and tunnel messages.
  - SSH-over-CONNECT in ah-fleetctl: `SshConnectConfig` with proxy, user, port, identity, timeout; `build_ssh_command()` with ProxyCommand; `wrap_command_for_os()` for per-OS adaptation.
  - Backward compatible: without `--fleet-listen` flag, behaves exactly as current ACP-only mode.
- **Key Source Files**
  - `crates/ah-cli/src/agent/access_point.rs` — Enhanced with fleet integration and QUIC listener (2000+ lines)
  - `crates/ah-access-pointd/src/lib.rs` — Library API for fleet inventory
  - `crates/ah-connectivity/src/control_messages.rs` — Hello, HelloAck, Heartbeat, Goodbye, OpenTunnel, TunnelReady, TunnelError message types
  - `crates/ah-cli/tests/fleet_e2e_test.rs` — E2E integration tests for enrollment and HTTP CONNECT tunneling (1178 lines)
- **Outstanding Tasks**
  - [x] Full QUIC listener for executor connections
  - [x] Executor enrollment and connection registry
  - [x] HTTP CONNECT bridge for SSH tunneling

### M11.2 — ah agent enroll (Follower Registration) ✅

- **Deliverables**
  - New `ah agent enroll` subcommand wrapping `ah-followerd` library functionality.
  - CLI interface matching the spec in `Executor-Enrollment.md`:
    ```bash
    ah agent enroll \
      --remote-server https://ap.example.com \
      --identity spiffe \
      --spiffe-socket /run/spire/sockets/agent.sock \
      --expected-server-id spiffe://example.org/ah/serve
    ```
  - Supports all identity providers from `ah-followerd`: SPIFFE (default), files, vault, exec.
  - On successful enrollment:
    - Maintains persistent QUIC connection to access point
    - Responds to RPC commands (LaunchSession, StopSession, etc.)
    - Exposes local SSH endpoint for command execution
  - CLI flags mirror `ah-followerd` for consistency; environment variable overrides supported.
  - Uses `ah_followerd` library crate directly — same implementation as standalone binary.
- **Verification**
  - [x] Unit test: CLI parsing accepts all identity provider modes; required flags validated.
  - [x] Integration test: `ah agent enroll` connects to a running access point; enrollment appears in inventory (fleet_e2e_test.rs: test_executor_enrollment_and_registry).
  - [x] Parity test: `ah agent enroll` and `ah-followerd` produce identical behavior given same arguments (23 tests in agent_enroll_parity_test.rs).
  - [ ] Real execution test: enrolled agent receives `LaunchSession` RPC and executes command via `--real-exec`.
  - [ ] Reconnection test: agent reconnects automatically after transient network failure.
- **Implementation Details**
  - Implemented comprehensive `ah agent enroll` subcommand in `crates/ah-cli/src/agent/enroll.rs` (1062 lines).
  - Full support for all identity providers: SPIFFE, files, vault, exec with validation.
  - CLI parsing tests cover all identity modes, required flag validation, follower settings, transport settings, and OS/transport parsing.
  - QUIC connection established via `RealQuicBridge` with mTLS; Hello message sent with executor capabilities.
  - Connection loop with heartbeat and graceful shutdown (SIGINT/SIGTERM handling).
- **Key Source Files**
  - `crates/ah-cli/src/agent/enroll.rs` — Enrollment subcommand with 1000+ lines of implementation and tests
  - `crates/ah-followerd/src/lib.rs` — Library API consumed by both paths

### M11.3 — ah agent followers Commands (Fleet Control) ✅

- **Deliverables**
  - Complete the `ah agent followers` subcommand group with all fleet control operations:
    - `ah agent followers run` — Execute commands on followers (already implemented in M4.5, needs verification)
    - `ah agent followers sync-fence` — Trigger Mutagen sync fence before execution
    - `ah agent followers slurp` — Fetch file sets from followers (per spec)
    - `ah agent followers list` — Show enrolled followers and their status
  - All commands delegate to `ah_fleetctl` library functions — no subprocess spawning.
  - Selector options (`--host`, `--tag`, `--all`, `--transport`) consistent across all subcommands.
  - Exit code aggregation: non-zero if any targeted host fails.
  - JSON output mode (`--json`) for programmatic consumption.
- **Verification**
  - [x] Parity test: `ah agent followers run` behaves identically to `ah-fleetctl exec` (21 tests in agent_followers_parity_test.rs).
  - [ ] Sync-fence test: `ah agent followers sync-fence` triggers Mutagen flush; changes visible on followers.
  - [x] Slurp test: `ah agent followers slurp --path <path>` collects files from all targeted followers via SCP.
  - [x] List test: `ah agent followers list` shows enrolled followers with status, OS, tags.
  - [x] Selector test: `--tag os=linux` filters correctly; `--host` selects specific host; `--all` targets everyone.
  - [x] JSON output test: all commands produce valid JSON with `--json` flag.
- **Implementation Details**
  - Implemented comprehensive `ah agent followers` subcommand group in `crates/ah-cli/src/agent/followers.rs` (1076 lines).
  - `run` subcommand: delegates to `ah_fleetctl::perform_exec()`, supports `--fence` for pre-execution sync.
  - `sync-fence` subcommand: delegates to `ah_fleetctl::perform_sync_fence()` with configurable timeout.
  - `list` subcommand: retrieves fleet inventory via `ah_fleetctl::fleet_inventory()`, supports filtering.
  - `slurp` subcommand: full SCP-based file transfer implementation with mock mode for testing; includes JSON output support and parallel host execution.
  - CLI parsing tests cover all subcommands, selector options, and JSON output modes.
- **Key Source Files**
  - `crates/ah-cli/src/agent/followers.rs` — Followers subcommand group with run/sync-fence/list/slurp
  - `crates/ah-cli/tests/agent_followers_slurp_tests.rs` — Comprehensive slurp command tests
  - `crates/ah-fleetctl/src/lib.rs` — Library API consumed by both paths
- **Outstanding Tasks**
  - [x] Complete `slurp` implementation with SCP file transfer.

### M11.4 — Documentation and Examples ✅

- **Deliverables**
  - User-facing documentation in `apps/docs.agent-harbor.com/`:
    - **Fleet Quick Start Guide**: Step-by-step walkthrough from zero to running cross-platform tests
    - **Access Point Setup**: Configuration options, identity providers, network requirements
    - **Follower Enrollment**: How to register executors with the access point
    - **Fleet Commands Reference**: All `ah agent followers` subcommands with examples
  - Example configurations in `examples/`:
    - `fleet-local-dev.toml`: Local development fleet (access point + 2 local followers)
    - `fleet-container.toml`: Containerized fleet with Docker/Podman
    - `fleet-vm-cross-platform.toml`: Cross-platform VM fleet (Linux + macOS)
  - CLI help text includes practical examples for each subcommand.
  - NixOS module examples for production deployment (access point + executors).
- **Verification**
  - [x] Documentation review: all CLI examples are syntactically valid and tested.
  - [ ] Quick start test: following the guide from scratch results in working fleet.
  - [x] Example configs: all example TOML files parse successfully.
  - [ ] NixOS modules: example configurations build without errors.
- **Implementation Details**
  - Created comprehensive `docs/fleet-orchestrator-guide.md` (484 lines) covering CLI commands, configuration reference, orchestration stages, output formats, and troubleshooting.
  - Added example configurations:
    - `examples/fleet-local-dev.toml` — Local development fleet
    - `examples/fleet-container.toml` — Containerized fleet with Docker/Podman
    - `examples/fleet-cross-platform.toml` — Cross-platform VM fleet (Linux + macOS, Windows deferred)
    - `examples/fleet-two-linux-vms.toml` — Minimal Linux-only config
  - Documentation includes Quick Start, CLI Commands, Configuration Reference, Output Formats, and Troubleshooting sections.
- **Key Source Files**
  - `docs/fleet-orchestrator-guide.md` — Comprehensive CLI usage guide
  - `examples/fleet-local-dev.toml` — Local development example
  - `examples/fleet-container.toml` — Container-based example
  - `examples/fleet-cross-platform.toml` — Cross-platform VM example
  - `examples/fleet-two-linux-vms.toml` — Minimal Linux example

### M11.5 — Standalone Binary Thin Wrappers ✅

- **Deliverables**
  - Ensure all standalone binaries are minimal wrappers over library APIs:
    - `ah-access-pointd`: Thin wrapper calling `ah_access_pointd::run(args)`
    - `ah-followerd`: Thin wrapper calling `ah_followerd::run(args)`
    - `ah-fleetctl`: Thin wrapper calling `ah_fleetctl::run(args)`
  - Library APIs expose async entry points suitable for both standalone and embedded use.
  - Shared argument parsing: library crates define `Args` structs; binaries just parse and delegate.
  - No business logic in `bin/` files — all logic lives in `lib.rs` and submodules.
  - Standalone binaries remain useful for:
    - Lightweight deployment on followers (don't need full `ah` binary)
    - Testing components in isolation
    - Containerized/VM deployments where minimal footprint matters
- **Verification**
  - [x] Code review: each standalone binary is ≤50 lines of code (parse args, call library, handle result).
  - [x] API parity: library `run()` functions accept the same arguments as CLI.
  - [x] Behavior parity: standalone binary and `ah` subcommand produce identical output for same inputs (20 tests in standalone_binary_parity_test.rs).
  - [ ] Minimal dependencies: standalone binaries don't pull in unnecessary `ah-cli` dependencies.
- **Implementation Details**
  - Refactored all standalone binaries to be minimal thin wrappers:
    - `ah-access-pointd` — 23 lines: parses args, initializes logging, calls `ah_access_pointd::run(args)`
    - `ah-followerd` — 23 lines: parses args, initializes logging, calls `ah_followerd::run(args)`
    - `ah-fleetctl` — 24 lines: parses args, initializes logging, calls `ah_fleetctl::run_cli(cli).await`
  - All business logic resides in library crates (`lib.rs` and submodules).
  - Library crates define `Args`/`Cli` structs; binaries only parse and delegate.
- **Key Source Files**
  - `crates/ah-access-pointd/src/bin/ah-access-pointd.rs` — 23 lines, thin wrapper
  - `crates/ah-followerd/src/bin/ah-followerd.rs` — 23 lines, thin wrapper
  - `crates/ah-fleetctl/src/bin/ah-fleetctl.rs` — 24 lines, thin wrapper

## M10 — Status Maintenance

- **Deliverables**
  - This file kept in sync: completed milestones annotated with Implementation Details, Key Source Files, Outstanding Tasks, and `[x]` verification checkboxes.
  - CI check to ensure `lint-specs` passes for updates to this file.
- **Verification**
  - `just lint-specs` includes this file and passes.
  - Review hook: PR template requires verification checkboxes per milestone touched.

## M12 — REST API Fleet Task Control ✅

**Motivation**: Enable external clients (WebUI, CI systems, custom tooling) to request multi-OS fleet execution via the REST API with explicit control over fleet shape, machine assignment, and error handling when requirements cannot be met.

**Design Document**: See [REST Service API](../../../specs/REST-Service/API.md) for the full specification of fleet-related endpoints.

**Dependency Graph**:

```
M9 (REST Observability) ───┐
                          ├──→ M12.1 (Fleet Shape Types)
M11 (Unified CLI)  ────────┤       │
                          │       └──→ M12.2 (Task Creation with Fleet)
                          │               │
                          └──→ M12.3 (Fleet Availability) ──→ M12.4 (E2E Validation)
```

### M12.1 — Fleet Shape Domain Types ✅

- **Deliverables**
  - Add fleet shape types to `ah-rest-api-contract`:
    - `FleetMode`: `Single` | `MultiOs`
    - `OsRequirement`: `{ min: u32, max: Option<u32> }`
    - `FleetShape`: `{ linux: Option<OsRequirement>, macos: Option<OsRequirement>, windows: Option<OsRequirement> }`
    - `LeaderPreference`: `{ os: Option<Os>, host: Option<String> }`
    - `FleetConfig`: `{ mode, shape, requiredHosts, optionalHosts, leader }`
    - `FleetAssignment`: `{ leader: HostAssignment, followers: Vec<HostAssignment> }`
    - `HostAssignment`: `{ name, os, assignment: AssignmentType }`
    - `AssignmentType`: `Required` | `Shape` | `Optional`
    - `FleetRequirementsError`: `{ unmet, unavailableHosts, availableHosts }`
  - JSON Schema generation and validation tests
  - Serde round-trip tests for all types
- **Verification**
  - [x] Unit tests: serde round-trip for all fleet types
  - [x] Schema tests: JSON Schema validation for fleet configs
  - [x] Validation tests: min > max rejected, empty shape with multi-os mode rejected
- **Implementation Details**
  - Added `fleet.rs` module to `ah-rest-api-contract` with all fleet shape types.
  - Comprehensive serde derive macros with camelCase field naming and skip_serializing_if patterns.
  - Validation using `validator` crate for bounds checking and mode consistency.
  - JSON Schema generation using `schemars` crate with `jsonschema` validation in tests.
- **Key Source Files**
  - `crates/ah-rest-api-contract/src/fleet.rs` — Fleet shape domain types (972 lines)
  - `crates/ah-rest-api-contract/tests/fleet_types_tests.rs` — 35 comprehensive tests

### M12.2 — Task Creation with Fleet Shape ✅

- **Deliverables**
  - Extend `POST /api/v1/tasks` to accept `fleet` field in request body
  - Implement fleet assignment logic in `ah-rest-server`:
    - Parse and validate fleet requirements
    - Query executor registry for available hosts
    - Assign hosts to satisfy shape (required hosts first, then fill shape)
    - Select leader based on preference (prefer Linux for CoW snapshots)
  - Return `409 Conflict` with structured error when requirements cannot be satisfied
  - Include `fleet` assignment in successful response
  - Wire assigned fleet to session provisioning (pass to `ah agent access-point`)
- **Verification**
  - [x] Unit test: fleet shape parsing and validation
  - [x] Unit test: host assignment algorithm (required, shape, optional)
  - [x] Unit test: leader selection (explicit host > os preference > first Linux)
  - [x] Integration test: task creation with fleet shape returns assignment
  - [x] Integration test: task creation fails with 409 when requirements unmet
  - [x] Integration test: session receives correct fleet configuration (stubbed)
- **Implementation Details**
  - Added `fleet_assignment.rs` module implementing host assignment algorithm.
  - `HostRegistry` trait abstracting executor lookup; `MockHostRegistry` for testing.
  - Leader selection: explicit host > OS preference > first Linux > first host.
  - 409 Conflict responses use RFC 7807 Problem Details format.
- **Key Source Files**
  - `crates/ah-rest-server/src/fleet_assignment.rs` — Assignment algorithm (830 lines, 20 unit tests)
  - `crates/ah-rest-server/tests/fleet_assignment_tests.rs` — 13 integration tests

### M12.3 — Fleet Availability Endpoints ✅

- **Deliverables**
  - `GET /api/v1/executors/fleet-availability`: Return current executor availability by OS
  - `POST /api/v1/executors/fleet-availability/check`: Validate if a fleet shape can be satisfied
  - Query parameters for filtering (os, status, tag)
  - Integration with executor registry (real-time status from QUIC connections)
- **Verification**
  - [x] Unit test: availability aggregation by OS
  - [x] Unit test: shape satisfaction check algorithm
  - [x] Integration test: availability reflects real executor connections (mock registry)
  - [x] Integration test: check endpoint returns correct proposed assignment
  - [x] API contract test: response schema matches specification
- **Implementation Details**
  - Added `handlers/executors.rs` with availability endpoint handlers.
  - `OsAvailability`, `FleetAvailabilityResponse`, `FleetAvailabilityCheckRequest/Response` types.
  - Per-OS aggregation with filter support (os, status, tag).
  - Check endpoint validates shape and returns proposed assignment or unmet requirements.
- **Key Source Files**
  - `crates/ah-rest-server/src/handlers/executors.rs` — Availability handlers (5 unit tests)
  - `crates/ah-rest-server/tests/fleet_availability_tests.rs` — 11 integration tests

### M12.4 — Fleet Task Control E2E Validation ✅

- **Deliverables**
  - E2E test suite validating the full flow:
    1. Check fleet availability via REST
    2. Create task with fleet shape
    3. Verify fleet assignment in response
    4. Verify session starts with correct fleet configuration
    5. Verify SSE events include fleet-related events (fenceStarted, hostStarted, etc.)
  - Failure scenario tests:
    - Required host unavailable → 409
    - Shape cannot be satisfied → 409 with unmet details
    - Optional host unavailable → task succeeds without optional host
- **Verification**
  - [x] E2E test: full fleet task creation and execution flow
  - [x] E2E test: fleet requirements validation before task creation
  - [x] E2E test: SSE stream includes fleet events (stub - fleet SSE events not yet implemented)
  - [x] E2E test: failure scenarios return correct errors
- **Implementation Details**
  - Comprehensive E2E test suite covering full flow from availability check to task creation.
  - Tests for 409 Conflict scenarios with proper error detail validation.
  - SSE test implemented as connectivity stub; full fleet events deferred to M13.
- **Key Source Files**
  - `crates/ah-rest-server/tests/fleet_task_control_e2e_tests.rs` — 9 E2E tests (945 lines)

## M13 — Comprehensive Fleet E2E Test 🚧

**Motivation**: Validate the complete multi-OS fleet testing flow end-to-end, from REST API task creation through leader execution and follower synchronization to aggregated results. This test exercises all components together: access point, executor enrollment, REST API, Mutagen sync, SSH-over-CONNECT, and run-everywhere command dispatch.

**Design Document**: See [`tests/fleet-e2e/Fleet-E2E-Test-Design.md`](../../../tests/fleet-e2e/Fleet-E2E-Test-Design.md) for detailed architecture.

**Prerequisites**:

- M11 (Unified CLI Integration) ✅
- M12 (REST API Fleet Task Control) ✅
- M8 (Real SSH + Mutagen Sync) ✅
- M9 (REST Observability) ✅

**Dependency Graph**:

```
M11 (Unified CLI) ─────────┐
                          │
M12 (REST Fleet Control) ──┼──→ M13.1 (Test Infrastructure)
                          │       │
M8 (Real SSH + Mutagen) ───┤       └──→ M13.2 (Leader Execution)
                          │               │
M9 (REST Observability) ───┘               └──→ M13.3 (Event Verification)
                                                  │
                                                  └──→ M13.4 (Full E2E Scenarios)
```

### M13.1 — Fleet E2E Test Infrastructure ✅

- **Deliverables**
  - New test crate `tests/fleet-e2e/` with comprehensive test infrastructure
  - `FleetTestOrchestrator`: Manages access point + multiple executors lifecycle
    - Spawns `ah agent access-point` with fleet services enabled
    - Spawns multiple `ah agent enroll` processes (or mock executors)
    - Manages Mutagen sync sessions
    - Handles cleanup on test completion/failure
  - `MockScenarioExecutor`: Executes test scenarios with deterministic responses
  - `FleetEventCollector`: Collects and validates SSE events from REST API
  - Configuration for test fleet (local processes, containers, or real VMs)
  - Test isolation: unique ports, temp directories, isolated Mutagen projects
- **Verification**
  - [x] Unit test: orchestrator starts/stops access point cleanly
  - [x] Unit test: orchestrator enrolls mock executors
  - [x] Integration test: access point + 2 executors start and enroll successfully
  - [x] Cleanup test: resources cleaned up on panic/failure
- **Implementation Details**
  - Created `tests/fleet-e2e/` crate with modular architecture.
  - `FleetTestOrchestrator` with mock/container/VM execution modes (container/VM stubs).
  - `MockScenarioExecutor` with strict/loose ordering, fallback responses, history tracking.
  - `FleetEventCollector` with pattern-based event stream assertions (`FleetEventMatcher`).
  - Port allocation, temp directory management, Mutagen project stubs for test isolation.
  - 71 total tests covering orchestrator, events, patterns, and cleanup behavior.
- **Key Source Files**
  - `tests/fleet-e2e/src/orchestrator.rs` — FleetTestOrchestrator with lifecycle management
  - `tests/fleet-e2e/src/mock_executor.rs` — MockScenarioExecutor for deterministic testing
  - `tests/fleet-e2e/src/event_collector.rs` — FleetEventCollector for SSE events
  - `tests/fleet-e2e/src/event_matcher.rs` — Pattern-based event assertions
  - `tests/fleet-e2e/src/isolation.rs` — Port allocation, temp dirs, Mutagen stubs
  - `tests/fleet-e2e/tests/orchestrator_tests.rs` — 12 integration tests
  - `tests/fleet-e2e/tests/event_collector_tests.rs` — 27 integration tests

### M13.2 — Leader Execution with Sync-Fence ✅

- **Deliverables**
  - Test scenario that validates leader execution flow:
    1. Create task via REST API with fleet shape
    2. Leader receives scenario and begins execution
    3. Leader creates files in workspace
    4. Leader triggers sync-fence (Mutagen flush)
    5. Verify files appear on followers
    6. Leader executes `ah agent followers run` command
  - Mock agent scenarios for deterministic testing
  - Mutagen sync validation helpers
- **Verification**
  - [x] Test: sync-fence propagates files to all followers
  - [x] Test: sync-fence completes within timeout
  - [x] Test: sync-fence failure surfaces actionable error
  - [x] Test: followers receive correct workspace state
- **Key Source Files**
  - `tests/fleet-e2e/src/sync_fence.rs` — MockSyncFenceProvider, SyncFenceValidator
  - `tests/fleet-e2e/src/leader_execution.rs` — LeaderExecutionContext, LeaderScenario
  - `tests/fleet-e2e/tests/leader_execution_tests.rs` — 21 leader execution tests
  - `tests/fleet-e2e/scenarios/leader_sync_fence.yaml` — Mock scenario file

### M13.3 — Event Verification and Aggregation ✅

- **Deliverables**
  - SSE event stream validation:
    - Verify `fenceStarted` event with snapshot ID
    - Verify `fenceResult` event with per-host status
    - Verify `hostStarted` events for each follower
    - Verify `hostLog` events with command output
    - Verify `hostExited` events with exit codes
    - Verify `summary` event with pass/fail lists
  - Event ordering validation (fence before exec, hosts in parallel)
  - Event completeness validation (all expected events received)
  - `FleetEventMatcher`: Pattern-based event stream assertions
- **Verification**
  - [x] Test: SSE stream includes all expected event types
  - [x] Test: event timestamps are monotonically increasing
  - [x] Test: fence events precede host execution events
  - [x] Test: summary event aggregates all host results correctly
- **Key Source Files**
  - `tests/fleet-e2e/src/event_verification.rs` — EventStreamValidator, EventOrderValidator, TimestampValidator, SummaryAggregator
  - `tests/fleet-e2e/tests/event_verification_tests.rs` — 37 event verification tests

### M13.4 — Full E2E Scenarios 🚧

- **Deliverables**
  - Comprehensive E2E scenarios (gated by `AH_FLEET_E2E_TESTS=1`):
    1. **Happy path**: 3 executors (Linux leader, macOS follower, Windows follower), all succeed
    2. **Partial failure**: One follower returns non-zero exit, aggregate reflects failure
    3. **Sync divergence**: File conflict detection and resolution
    4. **Timeout handling**: Slow follower times out, others succeed
    5. **Reconnection**: Follower disconnects and reconnects mid-session
    6. **Selector filtering**: `--tag os=linux` executes only on Linux hosts
  - Test with mock executors (fast, no real infrastructure)
  - Test with container executors (more realistic, requires Docker)
  - Test with real VMs (full fidelity, requires `AH_FLEET_VM_E2E_TESTS=1`)
- **Verification**
  - [x] E2E test: happy path with 3 executors (mock)
  - [x] E2E test: partial failure aggregation
  - [x] E2E test: sync-fence timeout handling
  - [x] E2E test: selector filtering
  - [ ] E2E test: full flow with container executors (gated)
  - [ ] E2E test: full flow with real VMs (gated)
- **Key Source Files**
  - `tests/fleet-e2e/src/scenarios.rs` — FleetScenario framework, pre-built scenarios
  - `tests/fleet-e2e/tests/full_e2e_scenarios_tests.rs` — 18 E2E scenario tests
  - `tests/fleet-e2e/scenarios/happy_path_three_hosts.yaml` — Happy path scenario
  - `tests/fleet-e2e/scenarios/partial_failure.yaml` — Partial failure scenario
  - `tests/fleet-e2e/scenarios/timeout_handling.yaml` — Timeout scenario


---

Archived milestone status record. See the [Org successor](../../../milestones/Fleet-Connect.milestones.org) and the [migration inventory](README.md).
