### Overview

This document tracks the implementation status of the [Local-Sandboxing-on-Windows](../../../../specs/Sandboxing/Local-Sandboxing-on-Windows.md) functionality.
Please also read [Sandboxing Strategies](../../../../specs/Sandboxing/Agent-Harbor-Sandboxing-Strategies.md) for a wider context.

Goal: deliver a Windows local sandbox with two operational modes (interpose-first, AppContainer opt-in), dynamic read allow-list, static RO/overlay mode, network isolation, resource limits, and developer-friendly UX with automated policy enforcement.

### Dual-Mode Architecture

> **Axis note.** Every "interpose" in this section is the **sandbox isolation
> mode** (`--sandbox-mode interpose`), not the AgentHarborFS **filesystem
> transport** (`--fs-snapshots agentharborfs-interpose`). The two are
> orthogonal, and the default Windows session is `--sandbox-mode interpose`
> _with the WinFsp filesystem transport_. See
> [Local-Sandboxing-on-Windows.md § 1.1](../../../../specs/Sandboxing/Local-Sandboxing-on-Windows.md#11-two-orthogonal-axes-sandbox-mode-vs-filesystem-transport).

The Windows sandbox supports two isolation modes:

- **Interpose mode** (default): Detours-based DLL injection hooks FS/net/process APIs. Job Objects provide containment and resource limits. Drive substitution maps a virtual drive to the AgentHarborFS overlay. Best compatibility with dev tools.
- **AppContainer mode** (opt-in): Adds a per-session AppContainer kernel boundary, restricted token, low integrity, process DACLs, and WFP rules. Hooks still provide the developer illusion; the kernel enforces the security backstop.

Both modes share the interpose shim, Job Object lifecycle, and AgentHarborFS overlay. Interpose **sandbox** mode ships first; AppContainer mode is added as a hardening layer. (Again: this is the `--sandbox-mode` axis. It is not a statement that the interpose _filesystem transport_ ships — on Windows that is WinFsp.)

### Implementation Crates

| Crate                       | Purpose                                                                | Status           |
| --------------------------- | ---------------------------------------------------------------------- | ---------------- |
| `ah-sandbox-windows`        | Launcher, Job Objects, drive substitution, session lifecycle           | Implemented (M0) |
| `ah-sandbox-interpose-shim` | Detours DLL with FS/net/process hooks, path rewriting, cohort tracking | Implemented (M0) |
| `vendor/detours-rs`         | Pre-built Microsoft Detours library for DLL injection                  | Vendored         |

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

#### M3: AgentHarborFS Path Mediation and Dynamic Approvals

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
- [ ] Wire AgentHarborFS session branch creation into sandbox launch
- [ ] Add fixtures for UNC, long-path, and drive-relative path variants

---

#### M4: Network Isolation and Localhost Strategies

**Status: complete**

##### Deliverables (all done)

- [x] Port window config: `AH_SANDBOX_PORT_BASE` and `AH_SANDBOX_PORT_COUNT` env vars for session-local port ranges
- [x] Port rewriting in bind/connect/WSAConnect hooks: ports outside the window rewritten via `base + (port % count)`, port 0 (wildcard) preserved
- [x] Loopback connect destination port rewriting for client→server within sandbox
- [x] `PortWindow` global state with `check_port_allowed()` and `rewrite_port()` functions
- [x] WFP module skeleton (`wfp.rs`): `WfpRuleSet`, `WfpPolicy`, `WfpError` types with stub `install()` (requires privileged daemon)
- [x] `bind-port` subcommand in `sandbox_test_helper` for e2e testing

##### Verification

- test_name: e2e_windows_bind_inside_window_allowed — **passing**
- test_name: e2e_windows_bind_outside_window_rewritten — **passing**
- test_name: e2e_windows_bind_port_zero_wildcard — **passing**
- test_name: e2e_windows_bind_no_port_window — **passing**
- Plus 13 port window unit tests and 7 WFP unit tests — all **passing**

##### Outstanding Tasks

- [ ] Implement WFP rule installation via privileged daemon for kernel-level filtering
- [ ] Add `--allow-network` CLI flag to launcher
- [ ] Implement loopback-alias strategy as alternative to port rewriting
- [ ] Add IPv6 / dual-stack support for port rewriting

---

#### M5: Resource Governance, Teardown Hardening, and Failure Recovery

**Status: complete**

##### Deliverables (all done)

- [x] `CpuRateLimit` enum (`HardCap(u32)`, `Weight(u32)`) in `JobObjectConfig` with `JOBOBJECT_CPU_RATE_CONTROL_INFORMATION` (class 15)
- [x] `JobMetrics` struct with `query_metrics()` — active/total processes, user/kernel CPU time, read/write I/O ops and bytes, peak memory
- [x] ConPTY module (`conpty.rs`): `ConPtySession` wrapping `CreatePseudoConsole`/`ResizePseudoConsole`/`ClosePseudoConsole` with RAII cleanup
- [x] Session registry (`session_registry.rs`): JSON-based at `%LOCALAPPDATA%\AgentHarbor\sandbox-sessions.json` with `LockFileEx`/`UnlockFileEx` file locking
- [x] Orphan cleanup (`orphan_cleanup.rs`): discovers stale sessions by checking launcher PID, removes drive substitution, deletes AppContainer profiles, deregisters
- [x] Enhanced 5-step teardown: kill job, wait empty, remove drive subst, delete AppContainer, deregister session
- [x] Test helper subcommands: `cpu-spin`, `write-file`

##### Verification

- test_name: e2e_windows_cpu_rate_limit_applied — **passing**
- test_name: e2e_windows_cpu_rate_weight_applied — **passing**
- test_name: e2e_windows_job_metrics_after_process — **passing**
- test_name: e2e_windows_job_metrics_io_tracking — **passing**
- test_name: e2e_windows_orphan_cleanup_after_launcher_crash — **passing**
- test_name: e2e_windows_session_registry_persistence — **passing**
- Plus 6 cross-platform unit tests and 6 module-level unit tests — all **passing**

##### Outstanding Tasks

- [ ] Integrate ConPTY into launcher `launch_process*` methods via `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`
- [ ] Add rapid launch/teardown stress tests
- [ ] Test ConPTY stdin/stdout roundtrip with interactive processes
- [ ] Add kernel-level I/O rate control when privileged daemon is available

---

#### M6: Package Managers, Caches, Containers, and VMs

**Status: complete**

##### Deliverables (all done)

- [x] Cache path database (`cache_paths.rs`): 14 known Windows package manager cache locations with env var override support and `%VAR%` expansion
- [x] Machine-scope installer blacklist: 5 paths (Chocolatey, winget/WindowsApps, MSI service, VS Package Cache)
- [x] Path classifier (`path_classifier.rs`): `PathCategory` enum with case-insensitive prefix matching (blacklist > cache > persistent > unknown)
- [x] Virtualization config (`virtualization.rs`): `ContainerMode` and `VmMode` enums; Docker/Containerd pipe auto-blacklisting when containers disabled
- [x] `env_vars_with_defaults()` auto-populates `AH_SANDBOX_PRE_APPROVED` with resolved cache paths and `AH_SANDBOX_BLACKLIST` with machine-scope paths
- [x] `check-access` test helper subcommand

##### Verification

- test_name: e2e_windows_cache_path_pre_approved — **passing**
- test_name: e2e_windows_machine_scope_denied — **passing**
- test_name: e2e_windows_container_pipes_classification — **passing**
- test_name: e2e_windows_resolve_real_cache_paths — **passing**
- test_name: e2e_windows_resolve_real_blacklist_paths — **passing**
- Plus 31 unit tests (cache paths, path classifier, virtualization) — all **passing**

##### Outstanding Tasks

- [ ] Implement brokered container runtime (WSL2 or Windows Containers) behind `--containers` toggle
- [ ] Implement brokered VM support behind `--vm` toggle with user-mode networking
- [ ] Add `--allow-hyperv` opt-in for Hyper-V acceleration
- [ ] Implement persistent carve-out mode for daemon-mediated stores
- [ ] Add user-facing warnings for persistent carve-outs and virtualization toggles

---

#### M7: Cross-Cutting Test Harness and CI Coverage

**Status: complete**

##### Deliverables (all done)

- [x] Three tiered `just` targets: `test-windows-sandbox-smoke` (fast), `test-windows-sandbox-integration` (comprehensive), `test-windows-sandbox-stress` (extended with `--include-ignored`)
- [x] Test fixtures isolated with `tempfile` — no persistent state between runs
- [x] Regression matrix: 13 path bypass unit tests (dot-dot, case variants, forward slashes, extended-length, NT native, UNC admin shares, device paths) + 6 e2e regression tests (traversal containment, write isolation, long paths, concurrent hooks)
- [x] Post-suite residue scanner: 5 tests checking drive substitutions, named pipes, session registry, temp dirs, AppContainer profiles
- [x] Test helper subcommands: `traverse-dotdot`, `long-path`, `concurrent-io`

##### Verification

- test_name: just test-windows-sandbox-smoke — **passing** (10 tests)
- test_name: just test-windows-sandbox-integration — **passing** (208 tests)
- test_name: verify_no_sandbox_drive_substitutions — **passing**
- test_name: verify_no_sandbox_named_pipes — **passing**
- test_name: verify_no_sandbox_session_registry_entries — **passing**
- test_name: verify_no_sandbox_temp_dirs — **passing**
- test_name: verify_no_sandbox_appcontainer_profiles — **passing**

##### Test Tier Documentation

| Tier        | Target                             | Tests | Time | Requirements          |
| ----------- | ---------------------------------- | ----- | ---- | --------------------- |
| Smoke       | `test-windows-sandbox-smoke`       | 10    | ~1s  | Windows, no elevation |
| Integration | `test-windows-sandbox-integration` | 208   | ~10s | Windows, no elevation |
| Stress      | `test-windows-sandbox-stress`      | 208+  | ~30s | Windows, no elevation |

All tiers are safe for developer machines and CI. No elevation or admin privileges required.

##### Outstanding Tasks

- [ ] Add Windows version matrix testing (Win10 vs Win11) in CI
- [ ] Add documentation for manual testing procedures
- [ ] Integrate sandbox tests into the CI sharding strategy


---

Archived milestone status record. See the [Org successor](../../../../milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org) and the [migration inventory](../README.md).
