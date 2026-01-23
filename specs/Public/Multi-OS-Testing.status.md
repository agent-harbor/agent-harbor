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
