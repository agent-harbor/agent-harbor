### Overview

This document tracks the implementation status and plan for Local Sandboxing on macOS and serves as the single source of truth for milestones, automated success criteria, and cross‑team integration points.

Goal: deliver a production‑ready macOS sandbox for agents with an FSKit‑backed AgentHarborFS overlay filesystem, process‑scoped branch binding, chroot+Seatbelt hardening, and Endpoint Security (ES)‑based interactive file/network approvals, surfaced via the AH CLI and supervisor.

Total estimated timeline: 6–8 months (phased with parallel tracks)

### Current Status Summary (as of 2026-03-12)

**Production-ready baseline achieved**: Daemon-based chroot + Seatbelt + PTY forwarding approach is complete and functional.

**Completed (Phase 0)**:

- ✅ Privileged daemon with chroot + setuid/setgid privilege drop (M0.1)
- ✅ PTY forwarding via SCM_RIGHTS for interactive terminal sessions (M0.2)
- ✅ Session socket server with multi-follower support (M0.2)
- ✅ Timeout handling and lifecycle management (M0.3)
- ✅ Chroot environment preparation with sandbox-tools binaries (M0.4)
- ✅ Comprehensive E2E test suite (6/6 tests passing) and critical bug fixes (M0.5)
- ✅ Seatbelt SBPL profiles with programmatic builder (M3)
- ✅ CLI integration with daemon for sandbox execution (M8, partial)

**In Progress / Partially Complete**:

- ⚠️ AgentHarborFS FSKit integration: Standalone FSKit works; daemon integration pending (M2)

**Not Started (Future Milestones)**:

- ❌ Endpoint Security filesystem gating (AUTH_OPEN/EXEC) (M4)
- ❌ Endpoint Security process controls (AUTH_SIGNAL) (M5)
- ❌ Endpoint Security network gating (AUTH_SOCKET_CONNECT) (M6)
- ❌ Supervisor UI with policy persistence and prompts (M7)
- ❌ Networking strategies (fail/rewire-device/rewire-port) (M10)
- ❌ Security review, performance testing, stress testing (M9)
- ❌ Code signing and entitlements for production (M11)

**Current capabilities**:

- Filesystem isolation via Seatbelt SBPL profiles with explicit allow-lists
- Network isolation via Seatbelt (loopback-only by default, opt-in egress)
- Process isolation via chroot and basic Seatbelt restrictions
- Interactive terminal sessions with PTY forwarding
- Multi-follower session monitoring via session socket
- Configurable inactivity timeouts
- Clean teardown and chroot cleanup

**Next priorities for complete implementation**:

1. FSKit integration with daemon (M2 outstanding work)
2. Endpoint Security system extension scaffolding (M4-M6)
3. Supervisor UI for dynamic approval flow (M7)

### Components

- FSKit adapter and XPC control service: `adapters/macos/xcode/AgentHarborFSKitExtension/` (filesystem and control plane)
- Host app for extension registration: `apps/macos/AgentHarbor/`
- AgentHarborFS Rust core and FFI: `crates/agentharborfs-core/`, `crates/agentharborfs-ffi/`, `crates/agentharborfs-proto/`
- Sandbox launcher (macOS): new target to orchestrate FSKit mount → chroot → Seatbelt → `exec(2)`
- Endpoint Security system extension: new target providing file/process/network authorization
- Supervisor UI/daemon: prompts, policy store, and audit, integrated with AH CLI

### Key design clarifications (macOS)

- FSKit‑based AgentHarborFS provides a per‑process mount overlay covering the entire system view. AgentHarborFS enforces read/write policy and branch isolation. ES is used to block the agent thread while awaiting user approval for out‑of‑policy file accesses (dynamic allow‑list).
- Entry into AgentHarborFS is performed via a chroot. Seatbelt (custom SBPL profile) is applied to ensure the launched process cannot touch anything outside the AgentHarborFS view. Seatbelt rules remain in effect inside the AgentHarborFS mount namespace.
- Endpoint Security is the primary enforcement hook for dynamic approvals (filesystem reads/exec, signals, network connects), auditing, and defense‑in‑depth where it helps.

### Parallel development tracks

- AgentHarborFS/FSKit track: FSKit adapter, XPC control, per‑process binding; chroot handoff flows.
- Endpoint Security track: authorization clients for file open/exec, signal, and connect; supervisor prompt; policy cache.
- Seatbelt/profile track: SBPL authoring, launcher integration, and code signing.
- Supervisor/UX track: prompts, policy persistence, audit, AH CLI.
- Test/acceptance track: macOS specific harnesses (simulator where possible), reproducible E2E runs.

### Milestones (with automated success criteria)

Phase 0: Privileged Daemon Infrastructure (COMPLETED)

M0.1 Privileged daemon with chroot + setuid/setgid ✅ COMPLETED

- Deliverables:
  - Long-lived daemon (`ah-fs-snapshots-daemon`) running as `root`, listening on Unix domain socket.
  - Launch request protocol: CLI sends PTY slave FD via `SCM_RIGHTS`, daemon receives and manages workload stdio.
  - Daemon performs: chroot environment preparation → `chroot(2)` → `setuid(2)`/`setgid(2)` privilege drop → Seatbelt application → `exec(2)` of workload.
  - One-time passwordless sudo setup via `/etc/sudoers.d/agent-harbor-dev` for development iteration.
  - Rapid iteration scripts: `just restart-daemon-dev`, `just logs-daemon-dev`, `just stop-daemon-dev`.
- Verification:
  - [x] Daemon starts as root, accepts connections on Unix socket.
  - [x] PTY slave FD received via `SCM_RIGHTS` and used for workload stdio.
  - [x] Chroot environment created with sandbox-tools binaries at `/bin`, `/usr/bin`.
  - [x] Privilege drop to user UID/GID verified via workload's `id` command output.
  - [x] Seatbelt profile applied successfully before workload exec.
  - [x] Passwordless sudo setup works for daemon start/stop/restart.
- Implementation details:
  - `crates/ah-fs-snapshots-daemon/src/server.rs`: Daemon server with Unix socket listener, `recvmsg()` for FD reception, chroot + privilege drop + Seatbelt + exec flow.
  - `crates/ah-fs-snapshots-daemon/src/client.rs`: Client library with `sendmsg()` for FD transmission via `SCM_RIGHTS`.
  - `scripts/dev/setup-daemon-dev-sudo.sh`: One-time sudoers configuration.
  - `scripts/dev/restart-daemon-sudo.sh`: Stop → Build → Start → Verify workflow.
  - `docs/development/daemon-development.md`: Developer guide for rapid iteration.

M0.2 PTY forwarding and session socket server ✅ COMPLETED

- Deliverables:
  - CLI creates PTY pair (master/slave), sends slave FD to daemon, retains master for I/O forwarding.
  - Session socket server using `TaskManagerMessage` protocol for multi-follower support.
  - Three-thread architecture: PTY master → socket relay, stdin → PTY master forwarding, follower accept loop.
  - Backlog and broadcast support for late-joining followers.
- Verification:
  - [x] PTY pair created, slave sent to daemon, master retained by CLI.
  - [x] Session socket accepts multiple followers, broadcasts output to all.
  - [x] Stdin forwarding works: user input reaches workload via PTY master.
  - [x] Late-joining followers receive backlog and live output.
  - [x] PTY resize signals forwarded correctly.
- Implementation details:
  - `crates/ah-cli/src/sandbox.rs`: PTY pair creation (`ah_recorder::pty_utils::create_pty_pair`), FD transmission, `PassthroughRecorder` integration.
  - `crates/ah-recorder/src/pty_utils.rs`: `create_pty_pair()` utility function.
  - `crates/ah-fs-snapshots-daemon/src/server.rs`: PTY slave handling (stdio_mode=3), session socket relay tasks.

M0.3 Timeout handling and lifecycle management ✅ COMPLETED

- Deliverables:
  - Configurable inactivity timeout via `AH_SANDBOX_TIMEOUT_SECS` environment variable (default 300s).
  - Atomic I/O activity tracking with lock-free timestamps; timeout checker task kills workload with `SIGKILL` on inactivity.
  - `ActiveSessions` structure for tracking active PIDs and chroot paths; background cleanup of chroot directories.
  - Enhanced telemetry: session start logging, millisecond-precision spawn duration, exit logging with total session duration.
- Verification:
  - [x] Timeout configuration via environment variable works.
  - [x] Workload killed after inactivity period exceeds timeout.
  - [x] I/O activity resets timeout timer correctly.
  - [x] Chroot directories cleaned up after session exit.
  - [x] Telemetry logs include all expected details (session ID, PID, duration, exit status).
- Implementation details:
  - `crates/ah-fs-snapshots-daemon/src/server.rs`: Timeout checker task, `ActiveSessions` structure, enhanced logging.
  - `crates/ah-fs-snapshots-daemon/Cargo.toml`: Added `chrono` dependency for timestamp formatting.

M0.4 Chroot environment preparation and mirroring ✅ COMPLETED

- Deliverables:
  - Chroot environment with sandbox-tools binaries at `/bin` and `/usr/bin`.
  - Runtime mirroring of workspace paths and AgentHarborFS interpose socket into chroot.
  - macOS compatibility: `/var` → `private/var` symlink for macOS path conventions.
- Verification:
  - [x] Sandbox-tools binaries accessible at standard paths within chroot.
  - [x] Workspace paths mirrored correctly (bind mounts or copies).
  - [x] AgentHarborFS interpose socket accessible within chroot.
  - [x] macOS symlink compatibility verified.
- Implementation details:
  - `crates/ah-cli/src/sandbox.rs`: Chroot environment preparation, workspace mirroring, socket mirroring, macOS symlink creation.

M0.5 E2E test suite and critical bug fixes ✅ COMPLETED

- Deliverables:
  - Comprehensive E2E test suite with 6 tests: basic execution, environment variables, working directory, path resolution, signal handling, pipelines.
  - Critical Seatbelt bug fix: network allowance logic (was enabling full network when unix sockets present).
  - All test failures resolved: daemon socket path, restart script arguments, test crashes.
- Verification:
  - [x] All 6/6 E2E tests passing (100%).
  - [x] 34/34 total tests passing (28 daemon unit tests + 6 E2E tests).
  - [x] Seatbelt network allowance logic fixed and verified.
- Implementation details:
  - `scripts/test-macos-interpose-e2e.sh`: E2E test suite.
  - `crates/ah-macos-launcher/src/lib.rs`: Seatbelt network allowance bug fix.
  - `crates/ah-fs-snapshots-daemon/src/server.rs`: Applied same fix in daemon.

Phase 1: Foundations (2–3 weeks)

M1. Project bootstrap (macOS sandbox) ✅ COMPLETED (1–2d)

- Deliverables:
  - Scaffolding for ES client (system extension target), FSKit host app+extension linkage, and sandbox launcher.
  - CI lanes for macOS build/lints; lint‑specs for documentation.
- Verification:
  - `xcodebuild` builds ES extension, FSKit extension, and host app (without signing) on CI.
  - `cargo check --workspace` succeeds for AgentHarborFS crates.
- Implementation details:
  - Established Xcode targets and Rust build glue per [AgentHarborFS status](AgentHarborFS/AgentHarborFS.md).
  - Added initial SBPL profile template and launcher stub.

M2. AgentHarborFS mount + chroot handoff (FSKit) ⚠️ PARTIALLY COMPLETED (see [AgentHarborFS status](AgentHarborFS/AgentHarborFS.md))

- Deliverables:
  - FSKit volume mounts AgentHarborFS; process‑scoped branch binding; XPC control plane. ✅ COMPLETED (standalone)
  - Daemon integration: daemon mounts FSKit volume, chroots to mount point, ensures correct file ownership after privilege drop. ❌ NOT STARTED
  - Launcher: spawn workload in AgentHarborFS branch, enter chroot to AgentHarborFS root, pass environment and cwd. ✅ COMPLETED (with AgentHarborFS interpose via chroot)
- Verification:
  - [x] Smoke: create/open/read/write/unlink under AgentHarborFS succeeds; host paths outside AgentHarborFS not visible after chroot. (AgentHarborFS interpose)
  - [x] Branch binding shows divergent views for two processes. (AgentHarborFS interpose)
  - [ ] FSKit mount created by daemon with correct user ownership of files.
  - [ ] Daemon chroots to FSKit mount point and execs workload.
  - [ ] Files created in FSKit overlay owned by user, not root.

Outstanding work for M2:

- [ ] Integrate FSKit mount creation with daemon:
  - Daemon creates FSKit mount on behalf of user (or delegates to user-space helper).
  - Ensure file ownership is correct: files created after privilege drop via `setuid(2)`/`setgid(2)` must be owned by user.
  - Test that files in FSKit overlay have correct ownership (user UID/GID, not root).
- [ ] Daemon chroots to FSKit mount point instead of static chroot directory.
- [ ] E2E tests with FSKit + daemon: verify isolation, branch binding, file ownership.
- [ ] Performance testing: FSKit mount creation latency, file operation overhead.

Phase 2: macOS sandbox policy (3–4 weeks)

M3. Seatbelt profile hardening (SBPL) ✅ COMPLETED (3–5d)

- Deliverables:
  - Custom SBPL profile enforcing: deny default; allow file‑read/write only within AgentHarborFS mounts; deny Apple Events, debug/inspection of outside processes, and sensitive services; allow needed system calls for normal dev tools inside AgentHarborFS.
  - Launcher applies Seatbelt to target after chroot, before `exec(2)`.
- Verification:
  - E2E: writes outside AgentHarborFS return EPERM/EACCESS under `sandbox-exec`/libsandbox.
  - E2E: process‑info to others denied; Apple Events/XPC to unknown services denied.
  - Static analyzer check for profile syntax; golden snapshot of SBPL shipped.

— Implementation details —

- Implemented macOS Seatbelt support as reusable Rust crate `crates/ah-sandbox-macos/`:
  - `SbplBuilder`: programmatic SBPL construction with deny‑by‑default, `(subpath "…")` read/write/exec allow‑lists, optional loopback‑only network, process‑info hardening, signal restriction to same‑group, denials for Apple Events/Mach lookup, and explicit `process-fork` allowances so workloads can spawn helpers per Apple's Seatbelt rules.
  - `apply_profile` and `apply_builder`: safe wrappers over `libsandbox` (`sandbox_init`/`sandbox_free_error`).
- Added thin launcher `crates/ah-macos-launcher/` that performs optional `chroot` → `chdir` → apply Seatbelt → `exec(2)` of the workload.
- Workspace wiring in `Cargo.toml`; builds on non‑macOS via stubs.
- Defaults aligned with cross‑strategy requirements:
  - Network egress is OFF by default (egress‑off baseline); enable explicitly via `--allow-network`.
- Filesystem writes are denied by default except for explicitly allowed sub-paths (e.g., `/tmp`).
- Process hardening (process‑info restrictions and signal policy) is optional and disabled by default; fine‑grained rules will be enforced in ES milestones (M5).
- Launcher CLI parsing expects the workload after `--` (e.g., `ah-macos-launcher ... -- sh -c 'echo hi'`).

— Key source files —

- `crates/ah-sandbox-macos/src/lib.rs` — SBPL builder and libsandbox FFI.
- `crates/ah-macos-launcher/src/main.rs` — chroot + Seatbelt + exec launcher.

— Verification status —

- [x] Workspace compiles with new crates added.
- [x] SBPL builder snapshot test (macOS) validates key rules are emitted.
- [x] macOS E2E: deny writes outside allowed paths via `ah-macos-launcher`; test asserts that a file under `$HOME` is not created while writes under `/tmp` remain allowed (`tests/sandbox-integration`).

M4. Endpoint Security: filesystem gating (AUTH_OPEN/EXEC) ❌ NOT STARTED (estimated 5–7d)

- Status: Future work. Current implementation uses Seatbelt for filesystem restrictions; ES will add dynamic approval flow.
- Deliverables:
  - ES system extension subscribes to AUTH_OPEN, AUTH_EXEC, NOTIFY_CLOSE, NOTIFY_RENAME.
  - Authorization flow: block thread, canonicalize path within AgentHarborFS root, consult policy cache, prompt via supervisor, return allow/deny; audit log.
  - Policy cache with TTL and scope (session/user/project/org).
- Verification:
  - E2E: first read of a non‑allowed path blocks until approval; approve unblocks without relaunch; deny returns EACCES.
  - Unit: correct path resolution across symlinks relative to AgentHarborFS root.
  - Load/perf: prompt coalescing works for directory scopes; LRU cache hit rate measured.
- Dependencies:
  - Requires ES system extension scaffolding (M1 has initial template).
  - Requires supervisor UI for prompts (M7).
  - Requires FSKit + daemon integration (M2 outstanding work) for chroot path canonicalization.

M5. Endpoint Security: process and debugging controls ❌ NOT STARTED (estimated 3–5d)

- Status: Future work. Current implementation uses Seatbelt for basic process restrictions; ES will add fine-grained signal gating.
- Deliverables:
  - ES gate for `signal` (AUTH_SIGNAL) to enforce "inside→inside only"; deny signals to outside processes.
  - Debugging policy: allow LLDB/ptrace only within sandbox cohort; deny attach to outside.
- Verification:
  - E2E: `killall`/`kill` against outside PIDs denied; same‑cohort signals allowed.
  - E2E: lldb attach to in‑sandbox child works in debug mode; attach to host process denied.
- Dependencies:
  - Requires ES system extension (M1, M4).
  - Requires cohort/session registry in daemon to classify processes.

M6. Endpoint Security: network gating (AUTH_SOCKET_CONNECT) ❌ NOT STARTED (estimated 4–6d)

- Status: Future work. Current implementation uses Seatbelt for network restrictions; ES will add dynamic approval flow.
- Deliverables:
  - ES authorization for outbound connects: default deny; allow loopback; supervisor‑mediated approvals with domain/IP caching; optional DNS guard.
  - Optional NE DNS proxy/control integration stub for future fine‑grained domain policy.
- Verification:
  - E2E: outbound to internet blocked by default; localhost permitted; approved domains work after prompt.
  - Unit: decision cache honors TTL and scope; audit includes {pid, exe, dest}.
- Dependencies:
  - Requires ES system extension (M1, M4).
  - Requires supervisor UI for prompts (M7).

Phase 3: Integration & UX (2–3 weeks)

M7. Supervisor integration + policy persistence ❌ NOT STARTED (estimated 3–5d)

- Status: Future work. Basic daemon telemetry exists; ES-integrated supervisor with UI prompts not yet implemented.
- Deliverables:
  - Prompt UI (menubar or lightweight app) with decision, scope, and remember options.
  - Policy stores merged (org → project → user → session overrides) with deterministic precedence.
  - Append‑only audit logs with rotation.
  - Integration with ES system extension for dynamic approval flow.
- Verification:
  - Golden tests for policy serialization; audit snapshots.
  - E2E: policy persists across sessions; non‑interactive mode defaults to deny.

M8. AH CLI integration & acceptance suite ⚠️ PARTIALLY COMPLETED (3–5d)

- Deliverables:
  - `ah sandbox` orchestration with daemon: CLI → daemon → chroot → Seatbelt → exec workload. ✅ COMPLETED
  - `ah sandbox` orchestration with FSKit: create AgentHarborFS branch → mount FSKit → chroot → apply Seatbelt → exec workload. ❌ NOT STARTED (pending M2 outstanding work)
  - ES integration: dynamic approval flow active during sandbox execution. ❌ NOT STARTED (pending M4-M7)
  - `ah session audit` shows ES/FS decisions; config keys wired. ❌ NOT STARTED (pending M4-M7)
- Verification (current daemon-based implementation):
  - [x] Filesystem isolation: writes outside approved areas denied via Seatbelt.
  - [x] Network isolation: egress controlled via Seatbelt `--allow-network` flag.
  - [x] Process isolation: basic Seatbelt restrictions applied; fine-grained ES gating pending (M5).
  - [x] CLI E2E: run, exit status forwarding, PTY I/O, signal forwarding, teardown with no residue.
  - [ ] Acceptance: dynamic filesystem gating (pending M4), network prompts (pending M6), process cohort isolation (pending M5).
  - [ ] Approval/deny/persist flow (pending M4-M7).

— Implementation details (daemon-based approach) —

- Integrated macOS sandbox support into `ah-cli` crate with platform-specific conditional compilation.
- Added `ah-sandbox-macos` dependency for macOS builds in `crates/ah-cli/Cargo.toml`.
- Implemented `create_sandbox_from_args()` function for macOS that builds SBPL profiles with default deny, explicit write allowances, and configurable network access.
- CLI integration with privileged daemon:
  - `crates/ah-cli/src/sandbox.rs`: PTY pair creation, daemon launch request via Unix socket, PTY slave FD transmission via `SCM_RIGHTS`, session socket I/O forwarding.
  - `PassthroughRecorder` integration for multi-follower support and backlog.
- Extended `ah agent start --sandbox` command to support macOS sandboxing in mock agent execution.
- Updated error messages to reflect that sandboxing is now available on both Linux and macOS.
- Modified test assertions to expect macOS support alongside Linux support.

— Key source files —

- `crates/ah-cli/Cargo.toml` — Added macOS-specific dependencies
- `crates/ah-cli/src/sandbox.rs` — Added macOS conditional compilation, daemon integration, PTY forwarding
- `crates/ah-cli/src/agent/start.rs` — Added macOS sandbox support for agent execution

— Verification status (daemon-based approach) —

- [x] macOS builds compile with new sandbox dependencies added.
- [x] `ah agent sandbox` command executes via daemon with chroot + Seatbelt isolation.
- [x] `ah agent start --sandbox` command configures macOS sandbox for mock agent execution.
- [x] Error messages updated to reflect Linux and macOS support.
- [x] CLI integration tests pass on macOS platforms.
- [x] E2E tests pass (6/6): basic execution, environment variables, working directory, path resolution, signals, pipelines.

— Outstanding work for M8 —

- [ ] Integrate FSKit mount creation into CLI/daemon flow (depends on M2 outstanding work).
- [ ] Add ES integration for dynamic approval flow (depends on M4-M7).
- [ ] Implement `ah session audit` command to show ES/FS decisions and audit logs.
- [ ] Add acceptance tests for dynamic approval/deny/persist workflows.

Phase 4: Hardening & Ops (2–3 weeks)

M9. Security review, performance, and fault injection ❌ NOT STARTED (estimated 4–6d)

- Status: Future work. Current daemon-based implementation is functional but not security-reviewed.
- Deliverables:
  - Stress tests for daemon resilience: high concurrent session load, rapid create/destroy cycles, resource exhaustion scenarios.
  - Stress tests for ES decision rates (when implemented): denial storms; supervisor crashes (failsafe default‑deny).
  - Profile minimization; least privilege review; code signing/hardening runtime settings for daemon and launcher.
  - Daemon security review: socket permissions, FD passing validation, chroot escape prevention, privilege drop correctness.
  - Seatbelt profile review: ensure minimal allow-list, no unintended escapes.
- Verification:
  - No publicly known escape vectors in configuration; updated to latest macOS with patches.
  - Throughput targets met for common dev workloads: daemon startup latency < 100ms, session creation latency < 200ms.
  - Stress tests pass: 100+ concurrent sessions, 1000+ rapid create/destroy cycles without leaks.
- Dependencies:
  - Requires FSKit + ES integration (M2, M4-M7) for complete security posture review.

### Additional Milestones (Future Work)

M10. Networking strategies implementation ❌ NOT STARTED (estimated 5–7d)

- Status: Future work. Spec defines three strategies (fail/rewire-device/rewire-port); none implemented yet.
- Deliverables:
  - Strategy A (fail with error): ES authorization denies bind() outside allowed port window; daemon assigns port ranges to sessions.
  - Strategy B (rewrite to alternative loopback device): Interpose library rewrites localhost to configured device (e.g., 127.0.0.2).
  - Strategy C (rewrite to alternative port): Interpose library + shared memory port map; daemon manages port allocations.
  - CLI flags: `--network-strategy`, `--listening-base-port`, `--listening-port-count`, `--listening-loopback`.
- Verification:
  - E2E: Each strategy tested with bind/connect operations; isolation verified across concurrent sessions.
  - Port conflict prevention: multiple sessions do not collide.
- Dependencies:
  - Requires ES network gating (M6) for Strategy A enforcement.
  - Strategies B/C can be implemented with daemon + interpose library (no ES required).

M11. Code signing and entitlements ❌ NOT STARTED (estimated 3–5d)

- Status: Future work. Development uses ad-hoc signing; production requires proper signing.
- Deliverables:
  - Daemon binary signed with hardened runtime and appropriate entitlements.
  - ES system extension signed and notarized (when implemented).
  - FSKit extension signed and notarized (when implemented).
  - Interpose library signed for production use.
  - Developer provisioning profiles for development iteration.
- Verification:
  - Signed binaries load and execute correctly on non-development machines.
  - ES extension loads without approval warnings (production).
  - FSKit extension mounts without errors (production).
- Dependencies:
  - Requires Apple Developer Program membership and certificates.

### Test strategy & tooling

- Unit: ES client authorization handlers, path canonicalization (relative to AgentHarborFS root), policy cache.
- Integration: FSKit mount + chroot + Seatbelt flow; ES gating end‑to‑end prompts; network/signal gating.
- Acceptance: scripted workflows covering dynamic approvals, static RO policy, debugging constraints, and teardown cleanliness.
- Performance: prompt coalescing, decision cache hit rates, worst‑case denial latency.

### Deliverables

- FSKit AgentHarborFS mount flow with chroot handoff and per‑process binding.
- ES system extension implementing file/process/network authorization gates with supervisor prompts.
- Seatbelt SBPL profile and launcher integration.
- Supervisor app with policy stores and audit.
- AH CLI orchestration and acceptance suite.

### Risks & mitigations

- ES/NE entitlements and approval flow: plan for developer provisioning profiles; fallback to reduced functionality without signing.
- Performance of ES gating: use directory‑granularity approvals, pre‑seed standard toolchain paths, and cache decisions with TTL.
- Seatbelt fragility: keep minimal allow‑list; comprehensive tests; ship diagnostics for profile failures.
- FSKit maturity: rely on AgentHarborFS per‑process binding and integration milestones; incremental rollout.

### Parallelization notes

- M3 (Seatbelt), M4/M5/M6 (ES), and M7 (Supervisor) can proceed in parallel once M2 (AgentHarborFS mount+chroot) is stable.
- CLI (M8) follows after ES and Supervisor provide stable APIs.

### References

- [AgentHarborFS status](AgentHarborFS/AgentHarborFS.md)
- [Sandboxing Strategies](../../../specs/Sandboxing/Agent-Harbor-Sandboxing-Strategies.md)
- [Local Sandboxing on Linux (status)](Sandboxing/Local-Sandboxing-on-Linux.md)


---

Archived milestone status record. See the [Org successor](../../../milestones/Sandbox-Profiles.milestones.org) and the [migration inventory](README.md).
