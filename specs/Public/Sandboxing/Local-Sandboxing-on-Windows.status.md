### Overview

This document tracks the implementation status of the [Local-Sandboxing-on-Windows](Local-Sandboxing-on-Windows.md) functionality.
Please also read [Sandboxing Strategies](Agent-Harbor-Sandboxing-Strategies.md) for a wider context.

Goal: deliver a Windows local sandbox with two operational modes (interpose-first, AppContainer opt-in), dynamic read allow-list, static RO/overlay mode, network isolation, resource limits, and developer-friendly UX with automated policy enforcement.

### Dual-Mode Architecture

The Windows sandbox supports two isolation modes:

- **Interpose mode** (default): Detours-based DLL injection hooks FS/net/process APIs. Job Objects provide containment and resource limits. Drive substitution maps a virtual drive to the AgentFS overlay. Best compatibility with dev tools.
- **AppContainer mode** (opt-in): Adds a per-session AppContainer kernel boundary, restricted token, low integrity, process DACLs, and WFP rules. Hooks still provide the developer illusion; the kernel enforces the security backstop.

Both modes share the interpose shim, Job Object lifecycle, and AgentFS overlay. Interpose mode ships first; AppContainer mode is added as a hardening layer.

### Implementation Crates

| Crate | Purpose | Status |
| --- | --- | --- |
| `ah-sandbox-windows` | Launcher, Job Objects, drive substitution, session lifecycle | Implemented (M0) |
| `ah-sandbox-interpose-shim` | Detours DLL with FS/net/process hooks, path rewriting, cohort tracking | Implemented (M0) |
| `vendor/detours-rs` | Pre-built Microsoft Detours library for DLL injection | Vendored |

### Current Hook Coverage (Interpose Shim)

**Filesystem (16 hooks):**
- `CreateFileW`, `CreateFile2` — file open/create with handle tracking
- `NtCreateFile`, `NtOpenFile` — NT-layer open with OBJECT_ATTRIBUTES rewriting
- `FindFirstFileW`, `FindFirstFileExW` — directory enumeration
- `GetFileAttributesW`, `GetFileAttributesExW`, `SetFileAttributesW` — metadata
- `MoveFileExW` — rename (both source and destination rewritten)
- `DeleteFileW`, `RemoveDirectoryW`, `CreateDirectoryW` — mutation ops
- `SetCurrentDirectoryW`, `GetCurrentDirectoryW` — CWD with reverse translation
- `GetFullPathNameW` — path resolution with reverse translation
- `GetFinalPathNameByHandleW` — handle-based path reporting with reverse translation
- `SetFileInformationByHandle` — embedded rename path in FILE_RENAME_INFO

**Network (6 hooks):**
- `connect`, `WSAConnect` — outbound connection enforcement
- `bind` — listen address enforcement (loopback/any/block)
- `sendto` — UDP destination enforcement
- `getaddrinfo`, `GetAddrInfoW` — DNS resolution gating

**Process (6 hooks):**
- `OpenProcess` — cross-session access denied
- `TerminateProcess` — cross-session kill blocked
- `Process32FirstW`, `Process32NextW` — enumeration filtered to cohort
- `NtQuerySystemInformation` — SystemProcessInformation linked-list filtering
- `CreateProcessW` — child PID added to cohort (priority 100, after auto-propagation)

### Milestones

#### M0: Interpose Shim and Launcher Foundation
**Status: complete**

##### Deliverables (all done)
- [x] `ah-sandbox-windows` crate with `SandboxProvider` trait implementation
- [x] `JobObjectContainer` with `KILL_ON_JOB_CLOSE`, active-process limit, per-process memory limit
- [x] `JobObjectBasicProcessIdList` query for PID enumeration
- [x] Drive substitution via `DefineDosDevice` (`create_drive_substitution`, `remove_drive_substitution`, `find_available_subst_drive`)
- [x] `SandboxSession` lifecycle: setup → env_vars → assign_process → teardown
- [x] `LaunchedProcess` with `DetourCreateProcessWithDllsW`, wait, and cleanup
- [x] Environment block builder with sorted key=value pairs
- [x] `ah-sandbox-interpose-shim` cdylib with `ctor`-based DLL initialization
- [x] `PathRewriter` with forward/reverse translation, `\\?\`, `\??\`, NT device path, UNC bypass
- [x] `RewriteBypass` thread-local guard for re-entrance prevention
- [x] `HandleMap` for HANDLE → PathInfo tracking
- [x] `Cohort` PID tracker with init/add/remove/contains/list
- [x] 16 filesystem API hooks (Win32 + NT layer)
- [x] 6 network hooks (Winsock + DNS)
- [x] 6 process hooks (enumeration, access control, cohort tracking)
- [x] `SandboxConfig` from environment variables (`AH_SANDBOX_OVERLAY_DRIVE`, `_SESSION_ID`, `_IPC_PIPE`, `_NET_POLICY`, `_COHORT_PIDS`, `_LOG`)
- [x] Auto-propagation enabled via `stackable_hooks::enable_auto_propagation()`
- [x] Vendored `detours-rs` with pre-built `detours.lib`

##### Key source files
- `crates/ah-sandbox-windows/src/lib.rs` — provider and architecture
- `crates/ah-sandbox-windows/src/job_object.rs` — Job Object container
- `crates/ah-sandbox-windows/src/drive_subst.rs` — drive substitution
- `crates/ah-sandbox-windows/src/launcher.rs` — session lifecycle, DLL injection, process launch
- `crates/ah-sandbox-interpose-shim/src/lib.rs` — DLL entry point
- `crates/ah-sandbox-interpose-shim/src/path_rewrite.rs` — path translation engine
- `crates/ah-sandbox-interpose-shim/src/hooks_fs.rs` — filesystem hooks
- `crates/ah-sandbox-interpose-shim/src/hooks_net.rs` — network hooks
- `crates/ah-sandbox-interpose-shim/src/hooks_proc.rs` — process hooks
- `crates/ah-sandbox-interpose-shim/src/cohort.rs` — PID cohort tracker
- `crates/ah-sandbox-interpose-shim/src/handle_map.rs` — handle-to-path map
- `crates/ah-sandbox-interpose-shim/src/config.rs` — env-var config

##### Unit tests passing
- `path_rewrite::tests` — 14 tests covering drive rewrite, prefix handling, reverse, bypass, roundtrip
- `handle_map::tests` — 3 tests covering insert/lookup, remove, missing handle
- `cohort::tests` — 1 integration test covering init, add, remove, list, self-PID
- `config::tests` — 1 test for default net policy

---

#### M1: End-to-End Smoke Tests and Hook Validation
**Status: complete**

##### Deliverables (all done)
- [x] `sandbox_test_helper` binary with 9 subcommands (`createfile`, `getfinalpath`, `ntcreatefile`, `enum-processes`, `openprocess`, `connect`, `sleep`, `echo`, `token-info`)
- [x] `ah-sandbox-windows-e2e-tests` crate with test infrastructure (`find_shim_dll_path`, `find_helper_path`, `create_overlay_dir`, `place_overlay_file`, `inject::launch_with_dll`, `inject::launch_plain`)
- [x] 10 smoke tests covering all hooks: FS rewriting, path reverse translation, NT paths, process enumeration, cross-boundary OpenProcess, network loopback/block-all, Job Object lifecycle, drive substitution teardown

##### Verification
- test_name: smoke_windows_launch_and_job_assignment — **passing**
- test_name: smoke_windows_createfile_rewrite — **passing**
- test_name: smoke_windows_getfinalpathname_reverse — **passing**
- test_name: smoke_windows_ntcreatefile_rewrite — **passing**
- test_name: smoke_windows_process_enumeration_hides_host — **passing**
- test_name: smoke_windows_openprocess_denied_cross_boundary — **passing**
- test_name: smoke_windows_network_loopback_only — **passing** (accepts WSAEACCES or PROVIDER_INIT_FAILED for Win11 24H2+)
- test_name: smoke_windows_network_block_all — **passing** (accepts WSAEACCES or PROVIDER_INIT_FAILED)
- test_name: smoke_windows_job_kill_on_close — **passing**
- test_name: smoke_windows_teardown_removes_drive — **passing**

##### Design Decisions
- Single binary with subcommands (not multiple binaries)
- Stub overlay directory via `tempfile::TempDir` (no WinFsp mount needed for tests)
- `serial_test::serial` annotations for tests using shared system resources (drive letters)

---

#### M2: Token Hardening and AppContainer Integration
**Status: complete**

##### Deliverables (all done)
- [x] `token.rs`: `CreateRestrictedToken` with `DISABLE_MAX_PRIVILEGE` removing 8 dangerous privileges, low-integrity label via `SetTokenInformation`, privilege querying, `OwnedHandle` RAII wrapper
- [x] `appcontainer.rs`: Per-session AppContainer profile lifecycle (`CreateAppContainerProfile`/`DeleteAppContainerProfile`), SID derivation via `DeriveAppContainerSidFromAppContainerName`, idempotent cleanup
- [x] `process_security.rs`: Restrictive process object DACLs via `SetSecurityInfo` (SYSTEM full, allowed SIDs get QUERY_LIMITED + SYNCHRONIZE + TERMINATE only)
- [x] `launcher.rs`: Two new launch methods — `launch_process_hardened()` for restricted-token interpose mode, `launch_process_appcontainer()` for SECURITY_CAPABILITIES + UpdateProcThreadAttribute AppContainer launch with Detours DLL injection

##### Verification
- test_name: test_windows_restricted_token_no_dangerous_privs — **passing**
- test_name: test_windows_low_integrity_label — **passing**
- test_name: smoke_windows_appcontainer_launch_smoke — **passing**
- test_name: test_windows_appcontainer_profile_cleanup — **passing**
- test_name: test_windows_process_dacl_cross_session_denied — **passing**

##### Outstanding Tasks
- [ ] Evaluate AppContainer compatibility with common dev tools (cargo, node, python, git, debuggers)
- [ ] Decide whether restricted token is enabled by default in interpose mode or only when explicitly requested
- [ ] Wire `--sandbox-mode interpose|appcontainer` CLI flag to launcher

---

#### M3: AgentFS Path Mediation and Dynamic Approvals
**Status: complete**

##### Deliverables (all done)
- [x] `ah-sandbox-supervisor-proto` crate: Shared IPC protocol types (`AccessRequest`, `AccessResponse`, `Decision`, `FsOperation`, `PolicyScope`) with newline-delimited JSON serialization
- [x] `policy.rs`: Layered policy store with 4 priority layers (session > user > project > org), case-insensitive matching, directory-prefix matching (longest-prefix-wins), JSON persistence for user-scope policies
- [x] `supervisor.rs`: Named pipe server with `run()` (production loop) and `run_for()` (bounded test mode with overlapped I/O timeouts)
- [x] `supervisor_client.rs`: Named pipe client with local policy cache, pre-approved/blacklisted paths, fail-closed error handling, overlapped I/O with real timeouts
- [x] All 16+ FS hooks now check supervisor access before path rewriting, returning ERROR_ACCESS_DENIED / STATUS_ACCESS_DENIED on deny
- [x] `RewriteBypass` upgraded to `Cell<u32>` counter for correct nesting
- [x] New env vars: `AH_SANDBOX_APPROVAL_TIMEOUT`, `AH_SANDBOX_PRE_APPROVED`, `AH_SANDBOX_BLACKLIST`
- [x] Non-interactive default-deny behavior

##### Verification
- test_name: e2e_windows_first_read_blocks_until_approved — **passing**
- test_name: e2e_windows_first_read_deny_returns_access_denied — **passing**
- test_name: e2e_windows_supervisor_round_trip — **passing**
- test_name: e2e_windows_policy_persistence_user_scope — **passing**
- test_name: e2e_windows_noninteractive_defaults_to_deny — **passing**
- test_name: e2e_windows_denied_path_no_real_syscall_fallthrough — **passing**
- test_name: e2e_windows_getfinalpathname_overlay_translation — **passing**
- Plus 4 cross-platform unit tests (policy layered evaluation, case insensitivity, persistence roundtrip, protocol serialization)

##### Outstanding Tasks
- [ ] Finalize the on-disk format for persisted approvals
- [ ] Implement prompt coalescing at directory granularity
- [ ] Wire AgentFS session branch creation into sandbox launch
- [ ] Add fixtures for UNC, long-path, and drive-relative path variants

---

#### M4: Network Isolation and Localhost Strategies
**Status: pending**

##### Deliverables
- [ ] Per-session WFP rule installation/removal (via privileged service) keyed to AppContainer SID (AppContainer mode) or process token (interpose mode)
- [ ] Default no-egress/no-inbound WFP policy
- [ ] `--allow-network` enables outbound, still subject to policy and auditing
- [ ] Localhost fail mode with session port windows (`LISTENING_BASE_PORT`, `LISTENING_PORT_COUNT`)
- [ ] Port-rewrite localhost strategy (hook-based `bind`/`connect` rewriting with protected port map)
- [ ] Optional loopback-alias strategy (privileged helper pre-allocates alias per session)

##### Verification
- test_name: e2e_windows_default_network_blocked
  description: Verifies a default sandbox cannot connect outbound or receive inbound.
  status: pending

- test_name: e2e_windows_allow_network_enables_outbound_only
  description: Verifies allow-network enables outbound without opening inbound.
  status: pending

- test_name: e2e_windows_bind_outside_window_denied
  description: Verifies binds outside the assigned localhost port window fail.
  status: pending

- test_name: e2e_windows_localhost_rewrite_port_strategy
  description: Verifies the port-rewrite strategy allows localhost workflows without collisions.
  status: pending

- test_name: test_windows_wfp_rules_scoped_to_session
  description: Verifies WFP rules affect only the intended session, not other sessions or the host.
  status: pending

- test_name: test_windows_network_teardown_removes_rules
  description: Verifies session teardown removes all WFP rules and loopback configuration.
  status: pending

##### Outstanding Tasks
- [ ] Decide the initial IPC format for the port map shared state
- [ ] Choose whether the first implementation supports IPv4 only or dual-stack
- [ ] Design the WFP rule management for interpose mode (scoped to process token rather than AppContainer SID)

---

#### M5: Resource Governance, Teardown Hardening, and Failure Recovery
**Status: pending**

##### Deliverables
- [ ] Job Object CPU rate or weight control
- [ ] Job Object I/O rate control or supervisor backpressure
- [ ] ConPTY or equivalent interactive terminal plumbing
- [ ] Crash recovery and orphan cleanup for launcher/service failures
- [ ] Deterministic teardown: hidden mounts, AppContainer profiles, temp roots, WFP rules, drive substitutions, session objects
- [ ] Rapid launch/teardown stress tests

##### Verification
- test_name: e2e_windows_cpu_rate_limit_enforced
  description: Verifies CPU rate controls throttle a CPU-bound workload.
  status: pending

- test_name: e2e_windows_io_limit_or_backpressure_enforced
  description: Verifies I/O-heavy workloads are constrained.
  status: pending

- test_name: e2e_windows_teardown_removes_all_artifacts
  description: Verifies normal teardown removes all session artifacts (mounts, profiles, drives, state).
  status: pending

- test_name: e2e_windows_orphan_cleanup_after_launcher_crash
  description: Verifies a restarted supervisor can discover and clean up orphaned session residue.
  status: pending

- test_name: test_windows_conpty_roundtrip
  description: Verifies interactive stdin/stdout round-trips through ConPTY plumbing.
  status: pending

##### Outstanding Tasks
- [ ] Decide the persistent session-registry format for orphan cleanup
- [ ] Decide whether I/O limits use Job APIs directly or supervisor backpressure
- [ ] Evaluate CPU rate control granularity on different Windows versions

---

#### M6: Package Managers, Caches, Containers, and VMs
**Status: planned**

##### Deliverables
- [ ] Overlay-backed cache roots for common Windows package-manager caches (NuGet, npm, Cargo, pip, Scoop)
- [ ] Explicit persistent carve-out mode for daemon-mediated stores
- [ ] Default denial for machine-scope installers (MSI, winget, Chocolatey)
- [ ] Brokered container support behind `--containers` toggle
- [ ] Brokered VM support behind `--vm` toggle
- [ ] `--allow-hyperv` opt-in for Hyper-V acceleration

##### Verification
- test_name: e2e_windows_cache_overlay_reads_host_writes_discarded
  description: Verifies host cache contents readable, sandbox writes discarded on teardown.
  status: pending

- test_name: e2e_windows_machine_scope_installer_denied
  description: Verifies machine-scope installer flows fail without host mutation.
  status: pending

- test_name: e2e_windows_container_mode_no_host_pipe
  description: Verifies container mode does not expose host Docker/Containerd control pipe.
  status: pending

- test_name: e2e_windows_vm_mode_user_networking_only
  description: Verifies VM mode uses user-mode networking by default.
  status: pending

##### Outstanding Tasks
- [ ] Decide the first supported Windows package-manager/cache fixtures
- [ ] Decide whether containers are brokered through WSL2, Windows Containers, or deferred
- [ ] Define user-facing warnings for persistent carve-outs and virtualization toggles

---

#### M7: Cross-Cutting Test Harness and CI Coverage
**Status: planned**

##### Deliverables
- [ ] Test suite split into smoke, unit, integration, and destructive tiers
- [ ] Per-milestone `just` targets for Windows sandbox testing
- [ ] Test fixtures isolated for repeatable runs on dev machines and CI
- [ ] Regression matrix covering Win32-path, Nt-path, and shim-bypass attempts
- [ ] Post-suite residue scanner (AppContainer profiles, WFP filters, mounts, drives, session dirs)
- [ ] Documentation for required privileges and environment assumptions per test tier

##### Verification
- test_name: just test-windows-sandbox-smoke
  description: Runs the fast smoke suite for launch, hooks, and teardown.
  status: pending

- test_name: just test-windows-sandbox-integration
  description: Runs the full FS/net/process integration suite.
  status: pending

- test_name: just test-windows-sandbox-stress
  description: Runs repeated launch/teardown and orphan-cleanup stress scenarios.
  status: pending

- test_name: verify_windows_sandbox_no_residue_after_suite
  description: Verifies the full suite leaves no leftover profiles, rules, mounts, or dirs.
  status: pending

##### Outstanding Tasks
- [ ] Decide which tests are safe for every developer machine vs dedicated CI runners
- [ ] Define the minimal CI matrix for supported Windows versions
- [ ] Add documentation for manual testing procedures
