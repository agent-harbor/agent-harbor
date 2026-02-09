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
  - Generated JSON Schema for `RunEverywhereRequest` via helper binary and committed to `specs/Public/Multi-OS-Domain.schema.json` for CLI/REST validation.
  - Added SSZ wire equivalents (bytes + codes) with union `RunEverywhereFrame` under the `ssz` feature; conversions bridge to JSON/chrono structs.
  - Added focused tests and fixtures covering serde round-trips, selector precedence, schema validation, and SSZ frame round-trips.
- **Key Source Files**
  - `crates/ah-domain-types/src/multi_os.rs`
  - `crates/ah-domain-types/tests/multi_os_types_tests.rs`
  - `specs/Public/Multi-OS-Domain.schema.json`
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

## M4 — Simulation Harness (Containers: incus/docker) 🚧

- **Deliverables**
  - Shared container runtime crate (`ah-container-runtime`) abstracting Docker/Podman/Incus image management, network/volume planning, resource limits, and exposing handles for exec/copy/logs to support both test harnesses and future sandbox/devcontainer profiles.
  - Crate `ah-harness-containers` that launches access point + followers in Docker (Incus scaffolding in place) using the shared runtime; configures bridge networking and mounts host build artifacts into containers.
  - Path-mapping seeds and mounts that mirror eventual sandbox profile needs (binaries + repo bind into containers; `/nix/store` RO passthrough when available).
- **Verification**
  - [x] Container scenario (Docker): build base images, create `harbor0` bridge, enroll two followers, `fleetctl exec --all echo ok` returns two host results.
  - [ ] Network failure test: stop one follower mid-run → per-host failure, aggregate non-zero, others succeed.
  - [ ] Restart test: follower restart triggers re-enroll and refreshed inventory within timeout.
- **Implementation Details**
  - Implemented `ah-container-runtime` with Docker backend (Podman-compatible CLI) plus Incus type stubs; supports image ensure, bridge ensure, container start/stop, bind/tmpfs mounts, port publishing, and `/nix/store` passthrough detection.
  - `ah-harness-containers` now copies `ah-access-pointd`, `ah-followerd`, and `ah-fleetctl` into a temp `artifacts/` dir, bind-mounts it at `/artifacts`, and bind-mounts the harness workdir at `/repo` so `.agents/config.toml` is visible to the access point.
  - Robust NDJSON parsing skips structured log lines when reading enrollment, inventory, and exec outcomes; helper tolerates extra logging noise from the drivers.
  - Docker test harness builds images from `tests/fleet-container-harness/docker/`, provisions the shared `harbor0` bridge, launches one AP + two followers, enrolls both, and asserts run-everywhere results; gated by `AH_CONTAINER_TESTS=1`.
- **Key Source Files**
  - `crates/ah-container-runtime/src/lib.rs`
  - `crates/ah-harness-containers/src/lib.rs`
  - `tests/fleet-container-harness/docker/Dockerfile`
  - `tests/fleet-container-harness` (fixtures and context)
- **Outstanding Tasks**
  - [ ] Incus backend: image import, profile/bridge creation, cloud-init for host keys; parity with Docker path.
  - [ ] Failure/restart scenarios and log-per-test wiring for container harness tests.
  - [ ] Path-mapping configuration for upcoming sync/sandbox profiles (align with `Sandbox-Profiles.md`).
  - [ ] Container cleanup/GC utilities to avoid harbor0 congestion across repeated runs.

## M5A–M5H — Existing VM Fleet Setup ✅

**Design Document**: See [`Existing-VM-Fleet-Setup.md`](Existing-VM-Fleet-Setup.md) for the full architecture covering four orthogonal concerns: SSH remote execution, VM provisioning recipes, source sync + remote build, and fleet orchestration.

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
  - SSH ControlMaster lifecycle management: `start_control_master()` / `stop_control_master()` for persistent multiplexed connections, following the [Multi-OS Testing](Multi-OS-Testing.md) session preflight pattern.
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

**Implementation Plan**: See [`VM-Recipes-for-Multi-OS-Testing.md`](VM-Recipes-for-Multi-OS-Testing.md) for detailed design and [`VM-Recipes-for-Multi-OS-Testing.status.md`](VM-Recipes-for-Multi-OS-Testing.status.md) for milestone tracking (25 atomic milestones with automated verification).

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

## M6 — Mutagen Project Skeleton (mock flush)

- **Deliverables**
  - Crate `ah-mutagen-project` generating per-session `mutagen.yml` with sync entries per follower and ignores; start/flush/terminate mocked via harness hook emitting fence events.
  - Integration with drivers to call mock flush before exec.
- **Verification**
  - Unit tests: generated YAML matches snapshots for sample fleets (linux-only, mixed OS); ignores list honored.
  - Harness test: fence event emitted and observed before exec; fence timeout produces defined error path.
  - Config override test: repo-specific ignores override defaults.

## M7 — run-everywhere Scheduler (mock exec)

- **Deliverables**
  - Crate `ah-run-everywhere` that shards multiple `--command` entries across followers (per-OS once, per-host concurrency=1); aggregates stdout/stderr/log handles and exit codes; plugs into adapters.
  - Adapter selection hooks (per-OS) stubbed but invoked.
- **Verification**
  - Sharding test: commands distributed round-robin across OS sets; each command runs on exactly one follower per OS.
  - Concurrency guard test: attempts to oversubscribe a follower are queued; event timeline shows serialized execution.
  - Partial failure test: one host returns non-zero → aggregate non-zero; per-host results preserved.

## M8 — Real SSH + Mutagen Sync + FsSnapshot Fence

- **Deliverables**
  - Upgrade `ah-ssh-bridge` to real ControlMaster SSH; extend `ah-mutagen-project` to run real `mutagen project start/flush`; integrate with FsSnapshot provider selection.
  - Selector options preserved across crates and drivers.
  - Cleanup hooks for Mutagen terminate and snapshot cleanup tokens.
- **Verification**
  - End-to-end test (Linux-only): edit file, run fence+exec, followers receive updated file via Mutagen, command sees change, aggregate success.
  - Cross-OS smoke: macOS/Windows followers with path mapping run a real no-op command via SSH; fence completes before exec.
  - Failure injections: fence timeout surfaces actionable error; sync divergence induces rescan; cleanup idempotency after forced process kill.

## M9 — Observability & REST Surfacing

- **Deliverables**
  - REST endpoints `/api/v1/sessions/{id}/info` and SSE stream relaying `fence*`, `host*`, `connect.path.*` events; per-host log/artifact metadata for run-everywhere.
  - Server built on Axum/Tokio with rustls TLS, tower-http middleware (CORS/trace/compression), jsonwebtoken auth where enabled; OpenAPI surfaced via utoipa + Swagger UI.
  - CLI/TUI wiring to display fence status and per-host summaries (read-only for this milestone).
- **Verification**
  - API contract tests: JSON schema validation of responses with sample fleets; SSE ordering guaranteed (monotonic timestamps).
  - TLS/auth test: rustls-served endpoint accepts valid JWT, rejects expired/invalid; requires rustls feature (no OpenSSL).
  - Harness test: running a scenario produces expected REST info payload; SSE stream includes path fixation and fence events in order; reqwest client (rustls-tls) consumes SSE.
  - Mocking test: wiremock-based regression catches breaking changes to response shape and required headers.
  - Backpressure test: SSE client disconnect/reconnect resumes without losing subsequent events.

## M10 — Status Maintenance

- **Deliverables**
  - This file kept in sync: completed milestones annotated with Implementation Details, Key Source Files, Outstanding Tasks, and `[x]` verification checkboxes.
  - CI check to ensure `lint-specs` passes for updates to this file.
- **Verification**
  - `just lint-specs` includes this file and passes.
  - Review hook: PR template requires verification checkboxes per milestone touched.
