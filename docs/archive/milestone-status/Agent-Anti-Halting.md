# Stuck Commands Diagnostics — Implementation Status

## Overview

This specification tracks the implementation of anti-halting detection, diagnosis, and mitigation features for Agent Harbor as defined in [Long-Horizon-Task-Execution.md](../../../specs/Long-Horizon-Task-Execution.md). The system detects when agent-launched commands get stuck (deadlocks, interactive prompts, infinite loops, network timeouts) and provides diagnostic feedback to enable recovery.

**Design Philosophy**: Build modular, testable libraries from the bottom up. Each layer is thoroughly verified before integration. OS-specific implementations are separate milestones enabling parallel development. Final validation uses real third-party agents (Claude Code, Codex, etc.) with scenarios that force stuck states.

**Related Specifications**:

- [Long-Horizon-Task-Execution.md](../../../specs/Long-Horizon-Task-Execution.md) — Full feature specification
- [Command-Execution-Tracing.md](../../../specs/Command-Execution-Tracing.md) — Process tracing foundation
- [Scenario-Format.md](../../../specs/Scenario-Format.md) — Test scenario structure
- [3rd-Party-Agents/README.md](../../../specs/3rd-Party-Agents/README.md) — Agent integration details

### Dependency Status: Command Execution Tracing

Anti-halting detection can leverage [Command Execution Tracing](../../../specs/Command-Execution-Tracing.md) for process tree visibility and output pattern analysis. Current Command Tracing status:

| Milestone                       | Status         | Impact on Anti-Halting                                           |
| ------------------------------- | -------------- | ---------------------------------------------------------------- |
| M0: Shim Bootstrap              | ✅ Complete    | Shim loads and performs handshake                                |
| M1: Sub-Process Detection       | ✅ Complete    | Process tree enumeration available                               |
| M2: Stdout/Stderr Chunk Capture | ⚠️ In Progress | Output pattern analysis available but sequence numbering pending |
| M3+: Recorder Integration       | ❌ Not Started | Full PTY correlation not yet available                           |

**v1 Strategy**: Anti-halting v1 operates primarily via:

1. PTY-level output pattern matching (interactive prompts)
2. `/proc` inspection for blocked-on-what (Linux)
3. Resource stats sampling for progress scoring
4. Command Tracing subprocess detection (when available)

v1 does NOT require Command Tracing M2 (chunk capture) to be fully stable. Output-based stuck detection uses the PTY stream directly via the recorder, not CommandChunk events. Once M2 is solid with sequence numbering, anti-halting can upgrade to chunk-based analysis for better attribution.

## Execution Strategy

1. **Bottom-Up Library Development**: Create small, standalone crates for each diagnostic capability. Each crate has comprehensive unit tests before integration.
2. **Platform-Specific Milestones**: OS-specific implementations (Linux, macOS, Windows) are separate milestones that can be developed in parallel.
3. **Diagnostic Escalation Ladder**: Implement L0→L4 diagnostic levels incrementally, each testable in isolation.
4. **Scenario-Driven Integration Tests**: Create stuck-command scenarios that exercise every stuck type.
5. **Third-Party Agent Matrix**: Verify behavior across Claude Code, Codex, and other supported agents.
6. **LLM API Proxy Verification**: Confirm diagnostic information is correctly injected into agent context.

## Test Strategy

### Unit Tests

- Each new crate (`ah-proc-inspect`, `ah-proc-contain`, `ah-hang-diag`, etc.) has `tests/` with unit tests for:
  - Platform-specific API wrappers
  - Classification logic
  - Evidence bundle serialization
  - Redaction and security

### Integration Tests

- `crates/ah-hang-diag-e2e-tests/` contains tests that:
  - Launch real stuck processes (sleep, cat waiting for stdin, busyloop binaries)
  - Exercise the diagnostic pipeline
  - Validate evidence bundle contents

### Scenario Tests

- `tests/scenarios/stuck-commands/` contains scenarios that:
  - Force agents into each stuck category (interactive, deadlock, network, busyloop)
  - Verify anti-halting triggers and produces correct output
  - Confirm agent receives actionable diagnostic feedback

### Agent Matrix Tests

- `tests/agent-matrix/stuck-commands/` runs scenarios against real agents:
  - Claude Code (via claude CLI)
  - Codex (via codex CLI)
  - Future agents as they're added
- Verifies LLM API Proxy receives expected diagnostic injection

---

## Milestone Overview

| ID   | Milestone                                       | Platform       | Dependencies            |
| ---- | ----------------------------------------------- | -------------- | ----------------------- |
| M0   | Process Inspection — Core Traits & Types        | Cross-platform | —                       |
| M1   | Process Inspection — Linux                      | Linux          | M0                      |
| M2   | Process Inspection — macOS                      | macOS          | M0                      |
| M3   | Process Inspection — Windows                    | Windows        | M0                      |
| M4   | Process Containment — Core Traits & Types       | Cross-platform | M0                      |
| M5   | Process Containment — Linux cgroups v2          | Linux          | M4                      |
| M6   | Process Containment — Linux pidfd               | Linux          | M4                      |
| M7   | Process Containment — Windows Job Objects       | Windows        | M4                      |
| M8   | Process Containment — macOS Process Groups      | macOS          | M4                      |
| M9   | Blocked-On-What Detection — Core Classification | Cross-platform | M1, M2, M3              |
| M10  | Blocked-On-What Detection — Linux L0/L1         | Linux          | M9                      |
| M11  | Blocked-On-What Detection — Windows WCT         | Windows        | M9                      |
| M12  | Blocked-On-What Detection — macOS               | macOS          | M9                      |
| M13  | Stack Sampling — Core & Similarity              | Cross-platform | M9                      |
| M14  | Stack Sampling — Linux perf_event               | Linux          | M13                     |
| M15  | Stack Sampling — Windows StackWalk64            | Windows        | M13                     |
| M16  | Stack Sampling — macOS (degraded)               | macOS          | M13                     |
| M17  | Network Hang Diagnosis — Core                   | Cross-platform | M9                      |
| M18  | Network Hang Diagnosis — Linux sock_diag        | Linux          | M17                     |
| M19  | Network Hang Diagnosis — Windows TCP tables     | Windows        | M17                     |
| M20  | Network Hang Diagnosis — macOS libproc          | macOS          | M17                     |
| M21  | Runtime-Aware Hang Probes                       | Cross-platform | M9                      |
| M22  | Evidence Bundle & Remediation Templates         | Cross-platform | M9-M20                  |
| M23  | Output Guard                                    | Cross-platform | —                       |
| M24  | Interactive Background Management               | Cross-platform | M9, M22                 |
| M25a | Progress-Aware Timeouts — Scoring Model         | Cross-platform | M9                      |
| M25b | Progress-Aware Timeouts — Sampler Integration   | Cross-platform | M25a                    |
| M26  | Progress-Aware Timeouts — Linux Signals         | Linux          | M25b                    |
| M27  | Progress-Aware Timeouts — Windows Signals       | Windows        | M25b                    |
| M28  | Progress-Aware Timeouts — macOS Signals         | macOS          | M25b                    |
| M29  | Agent Loop Detector                             | Cross-platform | —                       |
| M30  | Agent Thinking Stall Detector                   | Cross-platform | —                       |
| M31  | **Test Fixtures & Calibration**                 | Cross-platform | M10, M14, M18           |
| M32  | Anti-Halting Monitor Integration                | Cross-platform | M5-M8, M10-M12, M22-M31 |
| M33  | Stuck Command Scenarios                         | Cross-platform | M32                     |
| M34  | Third-Party Agent Matrix — Claude Code          | Cross-platform | M33                     |
| M35  | Third-Party Agent Matrix — Codex                | Cross-platform | M33                     |
| M36  | LLM API Proxy Diagnostic Verification           | Cross-platform | M32                     |
| M37  | **v1 Acceptance Validation**                    | Cross-platform | M31-M36                 |

### Milestone Dependency Notes

1. **M25 split into M25a/M25b**: The original M25 combined scoring model definition with sampler integration. Split to enable testing the scoring model against mock samplers before platform integration.

2. **M31 (Test Fixtures) added**: Calibration against known hang fixtures is a prerequisite for reliable detection. This milestone produces the test binaries and calibration protocol used by M32+ verification.

3. **M37 (v1 Acceptance) added**: Final gate milestone that runs the complete acceptance checklist from the design spec. v1 is not safe to enable by default until M37 passes.

---

## Milestone 0: Process Inspection — Core Traits & Types

**Status**: Not Started

**Target Crate**: `crates/ah-proc-inspect`

Define the cross-platform abstraction layer for process inspection.

### Deliverables

- [ ] Create `ah-proc-inspect` crate with workspace membership
- [ ] Define `ProcessInfo` struct:
  ```rust
  pub struct ProcessInfo {
      pub pid: u32,
      pub ppid: u32,
      pub exe: PathBuf,
      pub cmdline: Vec<String>,
      pub state: ProcessState,
      pub cpu_percent: f32,
      pub rss_bytes: u64,
      pub start_time: SystemTime,
  }
  ```
- [ ] Define `ProcessState` enum: `Running`, `Sleeping`, `Stopped`, `Zombie`, `Unknown`
- [ ] Define `ThreadInfo` struct with tid, state, syscall info
- [ ] Define `FdInfo` struct with fd number, type, path/socket info
- [ ] Define `ProcessInspector` trait:
  ```rust
  pub trait ProcessInspector: Send + Sync {
      fn get_process_info(&self, pid: u32) -> Result<ProcessInfo, InspectError>;
      fn enumerate_threads(&self, pid: u32) -> Result<Vec<ThreadInfo>, InspectError>;
      fn enumerate_fds(&self, pid: u32) -> Result<Vec<FdInfo>, InspectError>;
      fn get_process_tree(&self, pid: u32) -> Result<Vec<ProcessInfo>, InspectError>;
  }
  ```
- [ ] Define `InspectError` enum with platform-agnostic error variants
- [ ] Define `FdType` enum: `File`, `Socket`, `Pipe`, `Tty`, `Unknown`
- [ ] Add `#![deny(clippy::unwrap_used, clippy::expect_used)]` for safety
- [ ] Implement mock inspector for testing

### Key Source Files

- `crates/ah-proc-inspect/src/lib.rs`
- `crates/ah-proc-inspect/src/types.rs`
- `crates/ah-proc-inspect/src/traits.rs`
- `crates/ah-proc-inspect/src/error.rs`
- `crates/ah-proc-inspect/src/mock.rs`

### Verification

- [ ] `cargo test -p ah-proc-inspect` — All unit tests pass
- [ ] `cargo test -p ah-proc-inspect test_process_info_serialization` — Serde round-trip works
- [ ] `cargo test -p ah-proc-inspect test_mock_inspector` — Mock returns expected values
- [ ] `cargo clippy -p ah-proc-inspect` — No warnings, unwrap/expect denied

---

## Milestone 1: Process Inspection — Linux

**Status**: Not Started

**Target Crate**: `crates/ah-proc-inspect` (Linux module)

**Dependencies**: M0

Implement Linux-specific process inspection via procfs.

### Deliverables

- [ ] Implement `LinuxProcessInspector` struct
- [ ] `/proc/<pid>/stat` parsing for process state, CPU, memory
- [ ] `/proc/<pid>/cmdline` parsing (null-separated)
- [ ] `/proc/<pid>/status` parsing for supplementary info
- [ ] `/proc/<pid>/syscall` parsing for current syscall + args
- [ ] `/proc/<pid>/wchan` reading for kernel wait channel
- [ ] `/proc/<pid>/fd/*` enumeration via readlink
- [ ] `/proc/<pid>/fdinfo/*` parsing for detailed FD info
- [ ] `/proc/<pid>/task/` enumeration for threads
- [ ] Socket inode to process correlation via `/proc/net/*`
- [ ] Graceful handling of permission denied (EPERM/EACCES)
- [ ] Graceful handling of process exit during inspection

### Implementation Notes

**procfs parsing references**:

- [/proc/pid/stat](https://www.man7.org/linux/man-pages/man5/proc_pid_stat.5.html) — Process status (state, CPU times, memory)
- [/proc/pid/syscall](https://www.man7.org/linux/man-pages/man5/proc_pid_syscall.5.html) — Current syscall number and arguments
- [/proc/pid/wchan](https://www.man7.org/linux/man-pages/man5/proc_pid_wchan.5.html) — Kernel wait channel name
- [/proc/pid/fdinfo](https://www.man7.org/linux/man-pages/man5/proc_pid_fdinfo.5.html) — Per-FD metadata

**Key syscall numbers** (from `/usr/include/asm/unistd_64.h`):

- `read` (0), `write` (1), `poll` (7), `select` (23)
- `connect` (42), `accept` (43), `recvfrom` (45), `sendto` (44)
- `futex` (202), `epoll_wait` (232), `epoll_pwait` (281)

### Key Source Files

- `crates/ah-proc-inspect/src/linux/mod.rs`
- `crates/ah-proc-inspect/src/linux/inspector.rs`
- `crates/ah-proc-inspect/src/linux/procfs/stat.rs`
- `crates/ah-proc-inspect/src/linux/procfs/syscall.rs`
- `crates/ah-proc-inspect/src/linux/procfs/wchan.rs`
- `crates/ah-proc-inspect/src/linux/procfs/fdinfo.rs`
- `crates/ah-proc-inspect/src/linux/procfs/task.rs`

### Verification

- [ ] `cargo test -p ah-proc-inspect --features linux` — All Linux tests pass
- [ ] `cargo test -p ah-proc-inspect test_linux_inspect_self` — Can inspect own process
- [ ] `cargo test -p ah-proc-inspect test_linux_stat_parsing` — Parses /proc/pid/stat correctly
- [ ] `cargo test -p ah-proc-inspect test_linux_syscall_sleeping` — Reads syscall for `sleep` process
- [ ] `cargo test -p ah-proc-inspect test_linux_wchan_sleeping` — Reads wchan for sleeping process
- [ ] `cargo test -p ah-proc-inspect test_linux_fd_enumeration` — Lists FDs including sockets
- [ ] `cargo test -p ah-proc-inspect test_linux_thread_enumeration` — Lists threads via /proc/pid/task
- [ ] `cargo test -p ah-proc-inspect test_linux_permission_denied` — Graceful EPERM handling
- [ ] `cargo test -p ah-proc-inspect test_linux_process_exited` — Graceful handling of dead process

---

## Milestone 2: Process Inspection — macOS

**Status**: Complete (Agent Notification Channel M10 phase 1; verified on macOS 26 / Apple Silicon)

**Target Crate**: `crates/ah-proc-inspect` (macOS module)

**Dependencies**: M0

Implement macOS-specific process inspection via libproc.

### Deliverables

- [x] Implement `MacosProcessInspector` struct (`ProcessInspector` impl, `crates/ah-proc-inspect/src/macos/inspector.rs`)
- [x] `proc_pidinfo(PROC_PIDTASKINFO)` for process stats (`PROC_PIDTASKALLINFO`: CPU with Mach-tick → ns conversion, RSS, BSD/Mach syscall counts, context switches, thread counts, controlling tty and its foreground group; plus `proc_pid_rusage(RUSAGE_INFO_V4)` for disk/logical I/O)
- [x] `proc_pidinfo(PROC_PIDLISTFDS)` for FD enumeration (bounded to `MAX_FDS_TO_INSPECT`; vnode paths via `PROC_PIDFDVNODEPATHINFO`, terminals recognised; pipes via `PROC_PIDFDPIPEINFO` with buffered bytes and peer handle)
- [x] `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)` for socket details (family, type, protocol, TCP state, both endpoints, receive/send queue bytes; Unix socket paths)
- [x] `proc_pidinfo(PROC_PIDLISTTHREADS)` for thread enumeration (`PROC_PIDLISTTHREADIDS` + `PROC_PIDTHREADID64INFO` so ids match `sample(1)`'s `Thread_<id>`, falling back to `PROC_PIDLISTTHREADS`; Mach run state, decayed CPU usage, CPU times, names)
- [x] `proc_name()` for executable name (`proc_pidpath` for the executable, `pbi_name` for the name, `sysctl(KERN_PROCARGS2)` for argv — never the environment)
- [x] Process tree enumeration via parent PID traversal (`proc_listchildpids`, breadth-first, bounded to 4096 processes)
- [x] Graceful handling without debugger entitlement (no `task_for_pid` anywhere; another user's process degrades to `PROC_PIDT_SHORTBSDINFO`, refused reads are `PermissionDenied`, zombies are `ProcessExited`)
- [x] Add [libproc crate](https://crates.io/crates/libproc) or [proc_pidinfo crate](https://crates.io/crates/proc_pidinfo) dependency — neither is in `Cargo.lock`; the `libc` crate's bindings are used, plus the few `<sys/proc_info.h>` structures `libc` lacks, declared in `macos/libproc/ffi.rs` with compile-time size/offset assertions against the SDK

### Implementation Notes

**libproc references**:

- [proc_pidinfo crate](https://github.com/mmastrac/proc_pidinfo) — Rust bindings for proc_pidinfo
- [libproc-rs](https://github.com/andrewdavidmackenzie/libproc-rs) — Alternative Rust bindings
- [Apple Developer Forums - proc_pidfdinfo](https://developer.apple.com/forums/thread/728731) — Socket inspection

**Key constants**:

- `PROC_PIDTASKINFO` — Task-level info (CPU, memory)
- `PROC_PIDLISTFDS` — List file descriptors
- `PROC_PIDFDSOCKETINFO` — Socket FD details
- `PROX_FDTYPE_SOCKET` (2) — Socket FD type

**Limitations**:

- No syscall-level inspection without `task_for_pid` (requires [debugger entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.cs.debugger))
- Thread state is basic (no registers/stack without entitlement)

### Key Source Files

- `crates/ah-proc-inspect/src/macos/mod.rs`
- `crates/ah-proc-inspect/src/macos/inspector.rs`
- `crates/ah-proc-inspect/src/macos/libproc/mod.rs`
- `crates/ah-proc-inspect/src/macos/libproc/ffi.rs`
- `crates/ah-proc-inspect/src/macos/libproc/task_info.rs`
- `crates/ah-proc-inspect/src/macos/libproc/thread_info.rs`
- `crates/ah-proc-inspect/src/macos/libproc/fd_info.rs`
- `crates/ah-proc-inspect/src/macos/libproc/socket_info.rs`
- `crates/ah-proc-inspect/src/macos/libproc/procargs.rs`
- `crates/ah-proc-inspect/src/macos/tests.rs`

### Verification

- [x] `cargo test -p ah-proc-inspect --features macos` — All macOS tests pass (`just test-rust-package ah-proc-inspect`: 42 passed)
- [x] `cargo test -p ah-proc-inspect test_macos_inspect_self` — Can inspect own process
- [x] `cargo test -p ah-proc-inspect test_macos_task_info` — Reads CPU/memory stats (CPU in ns, not Mach ticks; syscall counts)
- [x] `cargo test -p ah-proc-inspect test_macos_fd_enumeration` — Lists FDs (regular file, pipe with buffered bytes, pty slave as tty)
- [x] `cargo test -p ah-proc-inspect test_macos_socket_inspection` — Gets socket addresses (LISTEN/ESTABLISHED, endpoints, unread receive-queue bytes)
- [x] `cargo test -p ah-proc-inspect test_macos_process_tree` — Builds process tree
- [x] `cargo test -p ah-proc-inspect test_macos_no_entitlement_graceful` — Works without debugger entitlement (launchd described through the uid-free short info; refused reads are `PermissionDenied`)
- [x] `cargo test -p ah-proc-inspect test_macos_process_exited` / `test_macos_process_args_exclude_environment` — reaped vs zombie processes; argv without the environment, also when `argv[0]` is empty (`argv` is located by XNU's 8-byte padding after the executable path, never by skipping NULs, which would read the environment in place of each empty argument — `empty_arguments_do_not_shift_the_read_into_the_environment`)

---

## Milestone 3: Process Inspection — Windows

**Status**: Not Started

**Target Crate**: `crates/ah-proc-inspect` (Windows module)

**Dependencies**: M0

Implement Windows-specific process inspection via Win32 APIs.

### Deliverables

- [ ] Implement `WindowsProcessInspector` struct
- [ ] `OpenProcess` + `GetProcessTimes` for CPU usage
- [ ] `GetProcessMemoryInfo` for memory stats
- [ ] `QueryFullProcessImageNameW` for executable path
- [ ] `NtQueryInformationProcess` for command line (via `ProcessCommandLineInformation`)
- [ ] `CreateToolhelp32Snapshot` + `Thread32First/Next` for thread enumeration
- [ ] `GetThreadTimes` for per-thread CPU
- [ ] Process tree via `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)`
- [ ] Handle enumeration via `NtQuerySystemInformation(SystemHandleInformation)`
- [ ] Graceful handling of access denied

### Implementation Notes

**Win32 API references**:

- [GetProcessTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes)
- [GetProcessMemoryInfo](https://learn.microsoft.com/en-us/windows/win32/api/psapi/nf-psapi-getprocessmemoryinfo)
- [CreateToolhelp32Snapshot](https://learn.microsoft.com/en-us/windows/win32/api/tlhelp32/nf-tlhelp32-createtoolhelp32snapshot)
- [NtQueryInformationProcess](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntqueryinformationprocess)

**Rust crates**:

- `windows` crate for safe Win32 bindings
- `ntapi` crate for NT API access

### Key Source Files

- `crates/ah-proc-inspect/src/windows/mod.rs`
- `crates/ah-proc-inspect/src/windows/inspector.rs`
- `crates/ah-proc-inspect/src/windows/process_info.rs`
- `crates/ah-proc-inspect/src/windows/thread_info.rs`
- `crates/ah-proc-inspect/src/windows/handle_info.rs`

### Verification

- [ ] `cargo test -p ah-proc-inspect --features windows` — All Windows tests pass
- [ ] `cargo test -p ah-proc-inspect test_windows_inspect_self` — Can inspect own process
- [ ] `cargo test -p ah-proc-inspect test_windows_process_times` — Reads CPU times
- [ ] `cargo test -p ah-proc-inspect test_windows_memory_info` — Reads memory stats
- [ ] `cargo test -p ah-proc-inspect test_windows_cmdline` — Reads command line
- [ ] `cargo test -p ah-proc-inspect test_windows_thread_enumeration` — Lists threads
- [ ] `cargo test -p ah-proc-inspect test_windows_process_tree` — Builds process tree
- [ ] `cargo test -p ah-proc-inspect test_windows_access_denied` — Graceful handling

---

## Milestone 4: Process Containment — Core Traits & Types

**Status**: Not Started

**Target Crate**: `crates/ah-proc-contain`

**Dependencies**: M0

Define cross-platform abstraction for process containment and termination.

### Deliverables

- [ ] Create `ah-proc-contain` crate with workspace membership
- [ ] Define `ContainmentTier` enum:
  ```rust
  pub enum ContainmentTier {
      /// Full cgroup v2 or unrestricted Job Object - atomic operations
      FullContainment,
      /// Partial cgroup v2 or nested Job Object - must enumerate PIDs
      PartialContainment,
      /// Process groups only - escapable via setsid()
      ProcessGroupOnly,
  }
  ```
- [ ] Define `ProcessContainer` trait:

  ```rust
  pub trait ProcessContainer: Send + Sync {
      fn spawn(&self, cmd: &Command) -> Result<ContainedProcess, ContainError>;
      fn tier(&self) -> ContainmentTier;
  }

  pub trait ContainedProcess: Send + Sync {
      fn id(&self) -> ContainerId;
      fn list_pids(&self) -> Result<Vec<u32>, ContainError>;
      fn freeze(&self) -> Result<(), ContainError>;
      fn thaw(&self) -> Result<(), ContainError>;
      fn kill(&self) -> Result<(), ContainError>;
      fn wait_empty(&self, timeout: Duration) -> Result<bool, ContainError>;
  }
  ```

- [ ] Define `ContainError` enum with platform-agnostic variants
- [ ] Define `ContainerId` as opaque wrapper (cgroup path, job handle, pgid)
- [ ] Add `#![deny(clippy::unwrap_used, clippy::expect_used)]` for safety
- [ ] Implement timeout-bounded operations with wall-clock deadlines

### Key Source Files

- `crates/ah-proc-contain/src/lib.rs`
- `crates/ah-proc-contain/src/traits.rs`
- `crates/ah-proc-contain/src/tier.rs`
- `crates/ah-proc-contain/src/error.rs`
- `crates/ah-proc-contain/src/timeout.rs`

### Verification

- [ ] `cargo test -p ah-proc-contain` — All unit tests pass
- [ ] `cargo clippy -p ah-proc-contain` — No warnings, unwrap/expect denied

---

## Milestone 5: Process Containment — Linux cgroups v2

**Status**: Not Started

**Target Crate**: `crates/ah-proc-contain` (Linux cgroup module)

**Dependencies**: M4

Implement Linux cgroup v2-based process containment.

### Deliverables

- [ ] Implement `CgroupContainer` struct
- [ ] Detect cgroup v2 availability and capabilities at startup
- [ ] Implement `cgroup_v2_writable()` — check `/sys/fs/cgroup` is v2 and writable
- [ ] Implement `cgroup_freeze_available()` — check `cgroup.freeze` exists (kernel 5.2+)
- [ ] Implement `cgroup_kill_available()` — check `cgroup.kill` exists (kernel 5.14+)
- [ ] Race-free spawn via `clone3()` + `CLONE_INTO_CGROUP` (kernel 5.7+)
- [ ] Fallback: pre-exec shim (fork, child writes PID to cgroup.procs, exec)
- [ ] Implement `cgroup.freeze` for diagnostic capture
- [ ] Implement `cgroup.kill` for atomic termination
- [ ] Fallback kill: enumerate `cgroup.procs` and SIGKILL iteratively
- [ ] Cgroup cleanup on container drop
- [ ] Configurable cgroup root path (default: `/sys/fs/cgroup/ah`)

### Implementation Notes

**Kernel version requirements** ([cgroup v2 documentation](https://docs.kernel.org/admin-guide/cgroup-v2.html)):

| Feature                    | Minimum Kernel |
| -------------------------- | -------------- |
| cgroup v2 basic            | 4.5            |
| cgroup.freeze              | 5.2            |
| clone3 + CLONE_INTO_CGROUP | 5.7            |
| cgroup.kill                | 5.14           |

**Race-free spawn** (critical):

```rust
// Option 1: clone3 with CLONE_INTO_CGROUP (preferred)
let mut args = clone_args {
    flags: CLONE_INTO_CGROUP as u64,
    cgroup: cgroup_fd as u64,
    // ...
};
let pid = unsafe { clone3(&mut args, size_of::<clone_args>()) };

// Option 2: Pre-exec shim (fallback)
match unsafe { fork() } {
    Ok(ForkResult::Child) => {
        // Child writes own PID before exec
        fs::write(cgroup_path.join("cgroup.procs"), format!("{}", getpid()))?;
        execvp(&argv[0], &argv)?;
    }
    // ...
}
```

### Key Source Files

- `crates/ah-proc-contain/src/linux/mod.rs`
- `crates/ah-proc-contain/src/linux/cgroup/mod.rs`
- `crates/ah-proc-contain/src/linux/cgroup/detect.rs`
- `crates/ah-proc-contain/src/linux/cgroup/container.rs`
- `crates/ah-proc-contain/src/linux/cgroup/spawn.rs`
- `crates/ah-proc-contain/src/linux/cgroup/freeze.rs`
- `crates/ah-proc-contain/src/linux/cgroup/kill.rs`

### Verification

- [ ] `cargo test -p ah-proc-contain --features linux` — All Linux cgroup tests pass
- [ ] `cargo test -p ah-proc-contain test_cgroup_detection` — Correctly detects cgroup v2 and capabilities
- [ ] `cargo test -p ah-proc-contain test_cgroup_spawn_contained` — Process starts in cgroup
- [ ] `cargo test -p ah-proc-contain test_cgroup_child_inherits` — Fork stays in cgroup
- [ ] `cargo test -p ah-proc-contain test_cgroup_freeze_thaw` — Freeze/thaw works (skip if unavailable)
- [ ] `cargo test -p ah-proc-contain test_cgroup_atomic_kill` — cgroup.kill works (skip if unavailable)
- [ ] `cargo test -p ah-proc-contain test_cgroup_fallback_kill` — Iterative kill works
- [ ] `cargo test -p ah-proc-contain test_cgroup_cleanup` — Cgroup removed on drop
- [ ] Integration: Spawn process tree, kill container, verify all dead

---

## Milestone 6: Process Containment — Linux pidfd

**Status**: Not Started

**Target Crate**: `crates/ah-proc-contain` (Linux pidfd module)

**Dependencies**: M4

Implement Linux pidfd for race-free process signaling.

### Deliverables

- [ ] Implement `PidFd` wrapper struct
- [ ] Detect pidfd availability (kernel 5.3+)
- [ ] `pidfd_open()` wrapper for stable process handle
- [ ] `pidfd_send_signal()` wrapper for race-free signaling
- [ ] `poll()` on pidfd for process exit notification
- [ ] Integration with cgroup container for individual process control
- [ ] Fallback to regular `kill()` when pidfd unavailable

### Implementation Notes

**pidfd references**:

- [pidfd_open(2)](https://www.man7.org/linux/man-pages/man2/pidfd_open.2.html) — Create pidfd (kernel 5.3+)
- [pidfd_send_signal(2)](https://www.man7.org/linux/man-pages/man2/pidfd_send_signal.2.html) — Signal via pidfd (kernel 5.1+)

**Rust crates**:

- [async-pidfd](https://github.com/async-pidfd/async-pidfd) — Async pidfd support
- [rustix](https://docs.rs/rustix/latest/rustix/process/fn.pidfd_send_signal.html) — Low-level syscall wrappers

**Advantages over kill(pid)**:

- No PID reuse race — pidfd remains valid even if PID is reused
- Pollable — can wait for exit without SIGCHLD

### Key Source Files

- `crates/ah-proc-contain/src/linux/pidfd/mod.rs`
- `crates/ah-proc-contain/src/linux/pidfd/fd.rs`
- `crates/ah-proc-contain/src/linux/pidfd/signal.rs`
- `crates/ah-proc-contain/src/linux/pidfd/wait.rs`

### Verification

- [ ] `cargo test -p ah-proc-contain test_pidfd_open` — Creates pidfd for running process
- [ ] `cargo test -p ah-proc-contain test_pidfd_send_signal` — Sends signal via pidfd
- [ ] `cargo test -p ah-proc-contain test_pidfd_poll_exit` — Detects process exit via poll
- [ ] `cargo test -p ah-proc-contain test_pidfd_no_race` — No false positive after PID reuse
- [ ] `cargo test -p ah-proc-contain test_pidfd_fallback` — Falls back when unavailable

---

## Milestone 7: Process Containment — Windows Job Objects

**Status**: Not Started

**Target Crate**: `crates/ah-proc-contain` (Windows module)

**Dependencies**: M4

Implement Windows Job Object-based process containment.

### Deliverables

- [ ] Implement `JobObjectContainer` struct
- [ ] Detect job capability tier at startup
- [ ] `CreateJobObject` with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
- [ ] Race-free spawn: `CREATE_SUSPENDED` → `AssignProcessToJobObject` → `ResumeThread`
- [ ] Detect nested job scenarios via `IsProcessInJob`
- [ ] Handle `JOB_OBJECT_LIMIT_BREAKAWAY_OK` for nested environments
- [ ] `QueryInformationJobObject` for PID enumeration
- [ ] Kill via `TerminateJobObject` or closing job handle
- [ ] Fallback to process tree enumeration when nested jobs don't allow assignment

### Implementation Notes

**Job Object references** ([Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)):

- [AssignProcessToJobObject](https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-assignprocesstojobobject)
- [Nested Jobs](https://learn.microsoft.com/en-us/windows/win32/procthread/nested-jobs) — Windows 8+ only

**Race-free spawn pattern**:

```cpp
// 1. Create job
HANDLE job = CreateJobObject(NULL, NULL);

// 2. Set kill-on-close
JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits = {0};
limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limits, sizeof(limits));

// 3. Create process SUSPENDED
CreateProcess(..., CREATE_SUSPENDED, ...);

// 4. Assign to job BEFORE resuming
AssignProcessToJobObject(job, pi.hProcess);

// 5. NOW resume
ResumeThread(pi.hThread);
```

**Nested job handling**:

- Windows 8+: Nested jobs supported with restrictions
- Pre-Windows 8: Process can only be in one job
- CI environments often have existing jobs — check `IsProcessInJob` and handle gracefully

### Key Source Files

- `crates/ah-proc-contain/src/windows/mod.rs`
- `crates/ah-proc-contain/src/windows/job/mod.rs`
- `crates/ah-proc-contain/src/windows/job/container.rs`
- `crates/ah-proc-contain/src/windows/job/spawn.rs`
- `crates/ah-proc-contain/src/windows/job/nested.rs`
- `crates/ah-proc-contain/src/windows/job/enumerate.rs`

### Verification

- [ ] `cargo test -p ah-proc-contain --features windows` — All Windows tests pass
- [ ] `cargo test -p ah-proc-contain test_job_create` — Creates job object
- [ ] `cargo test -p ah-proc-contain test_job_spawn_contained` — Process starts in job
- [ ] `cargo test -p ah-proc-contain test_job_child_inherits` — Child process inherits job
- [ ] `cargo test -p ah-proc-contain test_job_enumerate_pids` — Lists PIDs in job
- [ ] `cargo test -p ah-proc-contain test_job_kill_on_close` — All processes die when job closed
- [ ] `cargo test -p ah-proc-contain test_job_nested_detection` — Detects existing job membership
- [ ] `cargo test -p ah-proc-contain test_job_nested_fallback` — Falls back when nested assignment fails

---

## Milestone 8: Process Containment — macOS Process-Tree Termination

**Status**: Complete

**Target Crate**: `crates/ah-proc-contain` (macOS module)

**Dependencies**: M4

Implement macOS containment (limited compared to cgroups/jobs).

### Scope correction: this milestone is no longer "process groups"

As originally written, every deliverable below built termination on `killpg()`.
That is the one mechanism a `setsid()` descendant escapes, and real descendants
escape it routinely — a language server daemonizing out of an editor's session
is the ordinary case, not an adversarial one. Shipping a `killpg` container
would have meant a container that demonstrably fails to terminate the trees it
exists to terminate.

The spec was corrected first (see
[Agent-Anti-Halting.md](../../../specs/Agent-Anti-Halting.md), "macOS: Process-Tree Snapshot
Termination", and the note under the tier table); this milestone is the code
catching up. The process group is still established — it is free, it is what
the tier records, and it keeps a stray `kill(-pgid, …)` off the invoking shell
— but **termination walks PPID links**, which `setsid()` does not break.

### Deliverables

- [x] Implement `ProcessTreeContainer` / `ProcessTreeContainedProcess`
      (supersedes the planned `ProcessGroupContainer`)
- [x] Always report `ContainmentTier::ProcessGroupOnly`
- [x] Spawn in new process group via pre-`exec` `setpgid(0, 0)`
      (`Command::process_group(0)`, which performs it in the forked child)
- [x] ~~Parent also calls `setpgid(child, child)` to handle race~~ — not needed.
      `process_group(0)` runs `setpgid` in the child between `fork` and `exec`,
      so no window exists in which the child is outside its own group. The
      parent-side call existed only to close a race a hand-rolled
      `fork`/`execvp` would have.
- [x] ~~`killpg()` wrapper for group termination~~ — **deliberately not
      implemented.** Replaced by PPID-tree termination: snapshot the tree
      deepest-first with each process identified by PID _and_ start time, then
      escalate SIGTERM → SIGKILL over the snapshot. See the scope correction
      above.
- [x] ~~PID enumeration via `proc_listpids(PROC_PGRP_ONLY)`~~ — replaced by PPID
      enumeration, so that `list_pids()` reports exactly the set `kill()` acts
      on. Reporting group membership while killing a tree would make the two
      methods describe different containers.
- [x] Document limitation: processes can escape via `setsid()` — documented,
      and also _defeated_ at termination time. The limitation that genuinely
      remains is narrower and is documented in its place: a descendant that
      double-forks and is reparented **between two observations** is never seen,
      and macOS offers no mechanism that would find it.

### Implementation Notes

**What this container can and cannot do**:

- No atomic kill — membership must be enumerated, which races with `fork()`
- No freeze capability — `freeze`/`thaw` return `FreezeNotSupported` rather
  than pretending a non-atomic `SIGSTOP` sweep is a freeze
- No cgroup-like resource accounting
- A `setsid()` escapee that ignores SIGTERM/SIGHUP/SIGINT **is** terminated
- A descendant reparented before it was ever observed is not

**Why the tier stays `ProcessGroupOnly`**: all three of the tier's capability
predicates are correct for this container (`supports_atomic_freeze() == false`,
`is_escape_proof() == false`, `requires_pid_enumeration() == true`).
`PartialContainment` is unavailable because its contract includes "processes
cannot escape containment". A fourth variant was considered and rejected: it
would answer all three predicates identically to `ProcessGroupOnly`, giving
consumers nothing new while splitting the code from the spec's three-variant
tier table. The vocabulary defect is in the _name_ — the two sibling variants
are named for capability, this one for a mechanism — and is addressed in the
variant's own documentation.

### Key Source Files

- `crates/ah-proc-contain/src/macos/mod.rs` — module docs; the tier argument
- `crates/ah-proc-contain/src/macos/tree.rs` — PPID discovery and
  identity-checked signal delivery
- `crates/ah-proc-contain/src/macos/container.rs` — the trait implementation
- `crates/ah-proc-contain/src/macos/tests.rs` — tests, including the
  session-escaping fixture

### Verification

- [x] `just test-rust-package ah-proc-contain` — All macOS tests pass
- [x] `the_macos_container_reports_process_group_only` — Reports ProcessGroupOnly tier
- [x] `the_reported_tier_describes_this_containers_real_capabilities` — The
      reported tier's predicates match what the container actually does
- [x] `the_spawned_tree_is_enumerated_and_killed` — Process starts in a new
      group, its grandchild is enumerated, and `kill()` removes both
- [x] `a_setsid_escapee_that_ignores_graceful_signals_is_still_terminated` — A
      descendant in a different session **and** process group that ignores
      SIGTERM/SIGHUP/SIGINT is terminated
- [x] `a_reparented_helper_observed_before_the_root_died_is_still_terminated` —
      Membership survives the root's death
- [x] `a_recycled_pid_is_not_signalled_in_place_of_the_process_that_left` — A
      stale (PID, start-time) identity is never signalled
- [x] `freeze_and_thaw_refuse_rather_than_pretending` — `FreezeNotSupported`
- [x] `attaching_to_an_illegal_or_dead_root_is_refused` — PID 0, PID 1 and self
      are rejected as container roots

---

## Milestone 9: Blocked-On-What Detection — Core Classification

**Status**: Complete (verified 2026-10-17 against the existing `ah-hang-diag` code and tests during Agent Notification Channel M10 phase 1)

**Target Crate**: `crates/ah-hang-diag`

**Dependencies**: M1, M2, M3

Define the classification engine core types and traits.

### Deliverables

- [x] Create `ah-hang-diag` crate with workspace membership
- [x] Define `BlockedCategory` enum:
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
  pub enum BlockedCategory {
      Interactive,           // Waiting for TTY input
      DeadlockOrContention,  // Lock contention or deadlock
      Network,               // Blocked on network I/O
      WaitingForEvent,       // poll/epoll/select
      FileIO,                // Blocked on file I/O
      ResourceWait,          // Semaphore or IPC wait
      BusyLoop,              // High CPU infinite loop
      Unknown,
  }
  ```
- [x] Define `BlockedInfo` struct with per-thread details
- [x] Define `Classification` struct with category, confidence, evidence
- [x] Define `Classifier` trait for platform-specific implementations
- [x] Define diagnostic level budgets (L0: 200ms, L1: 1s)
- [x] Implement deadline-bounded execution wrapper
- [x] Implement interactive prompt pattern matching engine
- [x] Add configurable interactive patterns via regex

### Implementation Notes

**Classification confidence levels**:

- 0.9+ : High confidence, clear evidence
- 0.7-0.9: Medium confidence, some ambiguity
- <0.7: Low confidence, invoke diagnostic agent

**Interactive prompt patterns** (from spec):

```regex
\[y/n\]
\[Y/n\]
\(y/n\)
password:
Password:
passphrase:
Passphrase:
Press .* to continue
Are you sure
Enter to continue
Continue\?
```

### Key Source Files

- `crates/ah-hang-diag/src/lib.rs`
- `crates/ah-hang-diag/src/category.rs`
- `crates/ah-hang-diag/src/classification.rs`
- `crates/ah-hang-diag/src/traits.rs`
- `crates/ah-hang-diag/src/budget.rs`
- `crates/ah-hang-diag/src/interactive.rs`

### Verification

- [x] `cargo test -p ah-hang-diag` — All unit tests pass
- [x] `cargo test -p ah-hang-diag test_category_serialization` — Serde round-trip
- [x] `cargo test -p ah-hang-diag test_interactive_pattern_yn` — Matches "[y/n]"
- [x] `cargo test -p ah-hang-diag test_interactive_pattern_password` — Matches "password:"
- [x] `cargo test -p ah-hang-diag test_interactive_pattern_continue` — Matches "Continue?"
- [x] `cargo test -p ah-hang-diag test_budget_enforcement` — Deadline exceeded returns partial

---

## Milestone 10: Blocked-On-What Detection — Linux L0/L1

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (Linux module)

**Dependencies**: M9, M1

Implement Linux-specific L0/L1 diagnostic classification.

### Deliverables

- [ ] Implement `LinuxClassifier` struct
- [ ] L0: Thread enumeration + syscall + wchan + FD type (≤200ms budget)
- [ ] L1: Per-thread wait analysis with stack hints (≤1s budget)
- [ ] Detect `read(0, ...)` + TTY fd → `Interactive`
- [ ] Detect `futex_wait` wchan → `DeadlockOrContention`
- [ ] Detect `connect`/`recv`/`send` syscalls → `Network`
- [ ] Detect `poll`/`epoll_wait`/`select` → `WaitingForEvent`
- [ ] Detect file I/O syscalls on non-socket FDs → `FileIO`
- [ ] Detect `semop`/`msgrcv` → `ResourceWait`
- [ ] Implement confidence scoring based on evidence strength

### Implementation Notes

**Syscall classification table**:

| Syscall              | wchan pattern           | Classification         |
| -------------------- | ----------------------- | ---------------------- |
| `read` (fd=0, TTY)   | `wait_woken`            | `Interactive`          |
| `read` (fd=0, pipe)  | `pipe_wait`             | `WaitingForEvent`      |
| `futex`              | `futex_wait_queue_me`   | `DeadlockOrContention` |
| `connect`            | `inet_wait_for_connect` | `Network`              |
| `recvfrom`/`recvmsg` | `sk_wait_data`          | `Network`              |
| `poll`/`epoll_wait`  | `do_epoll_wait`         | `WaitingForEvent`      |
| `semop`              | `do_semtimedop`         | `ResourceWait`         |

### Key Source Files

- `crates/ah-hang-diag/src/linux/mod.rs`
- `crates/ah-hang-diag/src/linux/classifier.rs`
- `crates/ah-hang-diag/src/linux/l0_quick.rs`
- `crates/ah-hang-diag/src/linux/l1_wait.rs`
- `crates/ah-hang-diag/src/linux/syscall_map.rs`
- `crates/ah-hang-diag/src/linux/wchan_map.rs`

### Verification

- [ ] `cargo test -p ah-hang-diag --features linux` — All Linux tests pass
- [ ] `cargo test -p ah-hang-diag test_linux_classify_stdin_cat` — `cat` classified as Interactive
- [ ] `cargo test -p ah-hang-diag test_linux_classify_sleep` — `sleep` classified correctly
- [ ] `cargo test -p ah-hang-diag test_linux_classify_network_connect` — Blocked connect → Network
- [ ] `cargo test -p ah-hang-diag test_linux_classify_poll` — poll/epoll → WaitingForEvent
- [ ] `cargo test -p ah-hang-diag test_linux_l0_budget` — L0 completes in ≤200ms
- [ ] `cargo test -p ah-hang-diag test_linux_l1_budget` — L1 completes in ≤1s
- [ ] Integration: Launch `cat` waiting for stdin, verify Interactive classification

---

## Milestone 11: Blocked-On-What Detection — Windows WCT

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (Windows module)

**Dependencies**: M9, M3

Implement Windows-specific classification via Wait Chain Traversal.

### Deliverables

- [ ] Implement `WindowsClassifier` struct
- [ ] `OpenThreadWaitChainSession` wrapper
- [ ] `GetThreadWaitChain` wrapper with WCTP_GETINFO_ALL_FLAGS
- [ ] `RegisterWaitChainCOMCallback` for COM ownership info
- [ ] Detect WCT cycle (`isCycle=true`) → `DeadlockOrContention`
- [ ] Analyze wait chain nodes for lock/wait/IPC patterns
- [ ] Map WCT node types to `BlockedCategory`
- [ ] Handle SE_DEBUG_NAME privilege requirement
- [ ] Graceful degradation when privilege unavailable

### Implementation Notes

**WCT references** ([Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/debug/wait-chain-traversal)):

- [OpenThreadWaitChainSession](https://learn.microsoft.com/en-us/windows/win32/api/wct/nf-wct-openthreadwaitchainsession)
- [GetThreadWaitChain](https://learn.microsoft.com/en-us/windows/win32/api/wct/nf-wct-getthreadwaitchain)
- [WAITCHAIN_NODE_INFO](https://learn.microsoft.com/en-us/windows/win32/api/wct/ns-wct-waitchain_node_info)

**WCT node types**:

- `WctThreadType` — Thread in chain
- `WctCriticalSectionType` — Critical section wait
- `WctSendMessageType` — SendMessage wait
- `WctMutexType` — Mutex wait
- `WctAlpcType` — ALPC wait

**COM callback registration**:

```cpp
// Required for COM wait chain info
HMODULE ole32 = LoadLibrary("ole32.dll");
auto CoGetCallState = GetProcAddress(ole32, "CoGetCallState");
auto CoGetActivationState = GetProcAddress(ole32, "CoGetActivationState");
RegisterWaitChainCOMCallback(CoGetCallState, CoGetActivationState);
```

### Key Source Files

- `crates/ah-hang-diag/src/windows/mod.rs`
- `crates/ah-hang-diag/src/windows/classifier.rs`
- `crates/ah-hang-diag/src/windows/wct/session.rs`
- `crates/ah-hang-diag/src/windows/wct/chain.rs`
- `crates/ah-hang-diag/src/windows/wct/node_map.rs`

### Verification

- [ ] `cargo test -p ah-hang-diag --features windows` — All Windows tests pass
- [ ] `cargo test -p ah-hang-diag test_windows_wct_session` — Creates WCT session
- [ ] `cargo test -p ah-hang-diag test_windows_wct_chain` — Retrieves wait chain
- [ ] `cargo test -p ah-hang-diag test_windows_wct_deadlock` — Detects cycle as deadlock
- [ ] `cargo test -p ah-hang-diag test_windows_wct_mutex` — Mutex wait classified correctly
- [ ] `cargo test -p ah-hang-diag test_windows_no_privilege_graceful` — Works without SE_DEBUG_NAME

---

## Milestone 12: Blocked-On-What Detection — macOS

**Status**: Complete (Agent Notification Channel M10 phase 1; calibrated against the fixtures on macOS 26 / Apple Silicon — `specs/Agent-Anti-Halting.md` § "macOS: confidence by level")

**Target Crate**: `crates/ah-hang-diag` (macOS module)

**Dependencies**: M9, M2

Implement macOS-specific classification (degraded mode).

### Deliverables

- [x] Implement `MacosClassifier` struct (`Classifier` impl: L0 one snapshot, L1 two snapshots 400 ms apart)
- [x] L0: Thread enumeration via `proc_pidinfo(PROC_PIDLISTTHREADS)` (`PROC_PIDLISTTHREADIDS`, falling back to `PROC_PIDLISTTHREADS`)
- [x] L0: Basic thread state via `thread_info(THREAD_BASIC_INFO)` — through `proc_pidinfo(PROC_PIDTHREADID64INFO)`, which XNU fills from the thread's basic info without the caller needing the thread port (run state, CPU usage, CPU times)
- [x] L1: FD enumeration + socket state for network classification, plus the CPU and system-call deltas between two snapshots (spin / polling / working / quiescent)
- [x] Detect socket in connecting state → `Network` (`SYN_SENT`: 0.85 at L0, 0.9 at L1)
- [x] Detect pipe read on fd 0 → `Interactive` (limited confidence) — a blocked process whose fd 0 is a **terminal** in the foreground is `Interactive` at 0.6 (L0) / 0.7 (L1), 0.9 once L2 shows the `read()`; a **pipe** on fd 0 is `WaitingForEvent`, as in the Linux syscall table
- [x] Mark classification as degraded when entitlements unavailable (every macOS classification carries `MACOS_DEGRADED_NOTE`; every macOS bundle is `degraded` with the limitation listed)
- [x] Document limitations in evidence bundle (degradation reasons per level: no syscall/wait-channel visibility, `sample(1)` fallback, missing descriptor inventory, no retransmission counters)
- [x] L2 on macOS: stack-based reading of each thread's innermost frame (`read`, `__recvfrom`, `__connect`, lock waits, `kevent`, `__semwait_signal`, joins, child waits, Mach IPC) combined with the descriptor inventory (`macos/l2_stack.rs`), applied by `HangDiagnosticEngine`

### Implementation Notes

**macOS limitations**:

- No syscall-level inspection without `task_for_pid`
- No wchan equivalent
- Thread state is basic (running/waiting)
- Stack sampling requires entitlement

**Available signals**:

- FD types (socket, pipe, file)
- Socket state (connecting, established)
- Thread run state (running, stopped, waiting)
- Basic CPU/memory stats

### Key Source Files

- `crates/ah-hang-diag/src/macos/mod.rs`
- `crates/ah-hang-diag/src/macos/classifier.rs`
- `crates/ah-hang-diag/src/macos/snapshot.rs`
- `crates/ah-hang-diag/src/macos/l0_basic.rs`
- `crates/ah-hang-diag/src/macos/l1_fd.rs`
- `crates/ah-hang-diag/src/macos/l2_stack.rs`
- `crates/ah-hang-diag/src/macos/tests.rs`
- `crates/ah-hang-diag/src/engine/macos_backend.rs`, `crates/ah-hang-diag/src/engine/tests_macos.rs`

### Verification

- [x] `cargo test -p ah-hang-diag --features macos` — All macOS tests pass
- [x] `cargo test -p ah-hang-diag test_macos_thread_state` — Gets thread states
- [x] `cargo test -p ah-hang-diag test_macos_socket_connecting` — Detects connecting socket
- [x] `cargo test -p ah-hang-diag test_macos_degraded_flag` — Sets degraded flag correctly
- [x] `cargo test -p ah-hang-diag test_macos_no_entitlement` — Works without debugger entitlement
- [x] `cargo test -p ah-hang-diag test_macos_l1_separates_spinning_polling_and_quiescent` — L1 deltas
- [x] `cargo test -p ah-hang-diag tests_macos` — the whole ladder on every fixture: `hang_stdin_block` (pty) `Interactive` ≥ 0.9, `hang_deadlock` ≥ 0.85, `hang_busyloop_cpu` ≥ 0.9, `hang_busyloop_sleep` ≥ 0.7, `hang_network_connect` ≥ 0.85, `hang_network_recv` ≥ 0.8, `hang_pipe_read` ≥ 0.8; `progress_compile` / `progress_download` not concluded; degraded-not-failed without `sample(1)`

---

## Milestone 13: Stack Sampling — Core & Similarity

**Status**: Complete (verified 2026-10-17 on macOS against the existing, platform-independent `ah-hang-diag` stack module and its tests during Agent Notification Channel M10 phase 1; the engine's macOS L2 uses it and is verified; its Linux L2 use is compiled only, and runs in Agent Notification Channel M13)

**Target Crate**: `crates/ah-hang-diag` (stack module)

**Dependencies**: M9

Define stack sampling types and similarity algorithm.

### Deliverables

- [x] Define `StackSample` struct:
  ```rust
  pub struct StackSample {
      pub timestamp: Instant,
      pub thread_id: u32,
      pub frames: Vec<StackFrame>,
      pub fingerprint: StackFingerprint,
  }
  ```
- [x] Define `StackFrame` struct with address, symbol, module
- [x] Define `StackFingerprint` for fast comparison (hash of frame addresses)
- [x] Implement `StackSimilarity::compare()` returning 0.0-1.0 score
- [x] Implement multi-sample collection logic (N samples over window)
- [x] Implement classification rules:
  - High CPU + >95% similar stacks → `BusyLoop` (0.9 confidence)
  - Low CPU + futex waits → `DeadlockOrContention`
  - Varying stacks (<50% similar) → normal execution
- [x] Define L2 time budget (≤3s)

### Implementation Notes

**Similarity algorithm**:

```rust
fn compare(a: &[StackFrame], b: &[StackFrame]) -> f32 {
    let a_set: HashSet<_> = a.iter().map(|f| f.address).collect();
    let b_set: HashSet<_> = b.iter().map(|f| f.address).collect();
    let intersection = a_set.intersection(&b_set).count();
    let union = a_set.union(&b_set).count();
    if union == 0 { 1.0 } else { intersection as f32 / union as f32 }
}
```

**Fingerprint** (for O(1) comparison when all frames match):

```rust
pub struct StackFingerprint(u64);

impl StackFingerprint {
    pub fn from_frames(frames: &[StackFrame]) -> Self {
        let mut hasher = DefaultHasher::new();
        for frame in frames {
            frame.address.hash(&mut hasher);
        }
        Self(hasher.finish())
    }
}
```

### Key Source Files

- `crates/ah-hang-diag/src/stack/mod.rs`
- `crates/ah-hang-diag/src/stack/sample.rs`
- `crates/ah-hang-diag/src/stack/frame.rs`
- `crates/ah-hang-diag/src/stack/fingerprint.rs`
- `crates/ah-hang-diag/src/stack/similarity.rs`
- `crates/ah-hang-diag/src/stack/classify.rs`

### Verification

- [x] `cargo test -p ah-hang-diag test_fingerprint_identical` — Same frames → same fingerprint
- [x] `cargo test -p ah-hang-diag test_fingerprint_different` — Different frames → different fingerprint
- [x] `cargo test -p ah-hang-diag test_similarity_identical` — Identical stacks → 1.0
- [x] `cargo test -p ah-hang-diag test_similarity_disjoint` — No overlap → 0.0
- [x] `cargo test -p ah-hang-diag test_similarity_partial` — Partial overlap → proportional score
- [x] `cargo test -p ah-hang-diag test_classify_busyloop` — High similarity + high CPU → BusyLoop

---

## Milestone 14: Stack Sampling — Linux perf_event

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (Linux stack module)

**Dependencies**: M13

Implement Linux stack sampling via perf_event_open.

### Deliverables

- [ ] Implement `PerfStackSampler` struct
- [ ] Detect `perf_event_paranoid` setting at startup
- [ ] Check for `CAP_PERFMON` capability
- [ ] `perf_event_open` with frequency-based sampling (`freq=1`, `sample_freq`)
- [ ] mmap ring buffer for sample collection
- [ ] `PERF_SAMPLE_CALLCHAIN` for stack frames
- [ ] Parse `perf_event_header` records
- [ ] Symbol resolution via `/proc/<pid>/maps` (optional)
- [ ] Fallback to `/proc/<pid>/stack` when perf unavailable
- [ ] Graceful degradation on EPERM

### Implementation Notes

**perf_event_open configuration** ([man page](https://www.man7.org/linux/man-pages/man2/perf_event_open.2.html)):

```rust
let mut attr = perf_event_attr::default();
attr.type_ = PERF_TYPE_SOFTWARE;
attr.config = PERF_COUNT_SW_CPU_CLOCK;
attr.sample_type = PERF_SAMPLE_CALLCHAIN;
attr.set_freq(1);        // Frequency mode (vs period mode)
attr.sample_freq = 1000; // ~1000 samples/sec = ~1ms intervals

let fd = unsafe { perf_event_open(&attr, pid as i32, -1, -1, 0) };
```

**Capability requirements**:

- `perf_event_paranoid ≤ 2`: User-space sampling allowed
- `perf_event_paranoid ≤ 1`: Kernel sampling allowed
- `CAP_PERFMON`: Overrides paranoid setting

**Fallback** (`/proc/<pid>/stack`):

- Single stack snapshot (not time-series)
- Kernel stack only
- Always available
- Use when perf denied

### Key Source Files

- `crates/ah-hang-diag/src/linux/stack/mod.rs`
- `crates/ah-hang-diag/src/linux/stack/perf.rs`
- `crates/ah-hang-diag/src/linux/stack/ring_buffer.rs`
- `crates/ah-hang-diag/src/linux/stack/symbols.rs`
- `crates/ah-hang-diag/src/linux/stack/fallback.rs`

### Verification

- [ ] `cargo test -p ah-hang-diag --features linux test_perf_available` — Detects perf availability
- [ ] `cargo test -p ah-hang-diag --features linux test_perf_sampling` — Collects samples (skip if unavailable)
- [ ] `cargo test -p ah-hang-diag --features linux test_perf_callchain` — Parses callchain
- [ ] `cargo test -p ah-hang-diag --features linux test_stack_fallback` — Uses /proc/pid/stack fallback
- [ ] `cargo test -p ah-hang-diag --features linux test_l2_busyloop` — Detects busyloop via perf
- [ ] Integration: Launch busyloop binary, verify >95% stack similarity

---

## Milestone 15: Stack Sampling — Windows StackWalk64

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (Windows stack module)

**Dependencies**: M13

Implement Windows stack sampling via StackWalk64.

### Deliverables

- [ ] Implement `WindowsStackSampler` struct
- [ ] `SymInitialize` for symbol engine
- [ ] `SuspendThread` / `ResumeThread` for sampling
- [ ] `GetThreadContext` for register state
- [ ] `StackWalk64` for frame enumeration
- [ ] `SymFromAddr` for symbol resolution (optional)
- [ ] Multi-sample collection with timing
- [ ] Graceful handling of access denied

### Implementation Notes

**StackWalk64 references** ([Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/api/dbghelp/nf-dbghelp-stackwalk64)):

```cpp
// Initialize symbol handler
SymInitialize(hProcess, NULL, TRUE);

// Suspend thread for sampling
SuspendThread(hThread);

// Get thread context
CONTEXT context = {0};
context.ContextFlags = CONTEXT_FULL;
GetThreadContext(hThread, &context);

// Walk stack
STACKFRAME64 frame = {0};
frame.AddrPC.Offset = context.Rip;
frame.AddrPC.Mode = AddrModeFlat;
frame.AddrFrame.Offset = context.Rbp;
frame.AddrFrame.Mode = AddrModeFlat;
frame.AddrStack.Offset = context.Rsp;
frame.AddrStack.Mode = AddrModeFlat;

while (StackWalk64(IMAGE_FILE_MACHINE_AMD64, hProcess, hThread, &frame, &context, NULL, SymFunctionTableAccess64, SymGetModuleBase64, NULL)) {
    // Collect frame.AddrPC.Offset
}

ResumeThread(hThread);
```

### Key Source Files

- `crates/ah-hang-diag/src/windows/stack/mod.rs`
- `crates/ah-hang-diag/src/windows/stack/sampler.rs`
- `crates/ah-hang-diag/src/windows/stack/symbols.rs`
- `crates/ah-hang-diag/src/windows/stack/context.rs`

### Verification

- [ ] `cargo test -p ah-hang-diag --features windows test_sym_initialize` — Symbol handler initializes
- [ ] `cargo test -p ah-hang-diag --features windows test_stackwalk` — Walks current thread stack
- [ ] `cargo test -p ah-hang-diag --features windows test_multi_sample` — Collects multiple samples
- [ ] `cargo test -p ah-hang-diag --features windows test_busyloop_detection` — Detects busyloop

---

## Milestone 16: Stack Sampling — macOS (degraded)

**Status**: In Progress (the `sample(1)` fallback, entitlement detection, parsing and degraded marking are complete and used by the engine's L2; the entitled `task_for_pid` + `thread_get_state` unwinder is not implemented — Agent Harbor ships no entitled binary, so it could not be exercised on the host)

**Target Crate**: `crates/ah-hang-diag` (macOS stack module)

**Dependencies**: M13

Implement macOS stack sampling with degraded fallbacks.

### Deliverables

- [x] Implement `MacosStackSampler` struct (`crates/ah-hang-diag/src/stack/macos/mod.rs`)
- [x] Detect debugger entitlement availability (`task_port_available`: asks `task_for_pid` for the port and releases it at once)
- [ ] When entitled: `task_for_pid` + `thread_get_state` + stack reading — not implemented; an entitled caller also uses `sample(1)` and its observation says so
- [x] Without entitlement: external `sample` tool fallback (`sample <pid> 1 <interval> -mayDie -file <tmp>`, killed when the L2 budget runs out or the diagnosis is cancelled)
- [x] Parse `sample` command output for stack frames (call-graph tree → per-thread weighted stacks; frames compared by function for similarity)
- [x] Mark all results as degraded when using fallback
- [x] Return empty samples if `sample` tool unavailable — `SampleToolError::Unavailable`, which the engine records as "L2 unavailable" and carries on with L1's reading

### Implementation Notes

**With entitlement** ([Apple docs](https://developer.apple.com/documentation/kernel/1418576-thread_get_state)):

```rust
let task = task_for_pid(mach_task_self(), pid)?;
let threads = task_threads(task)?;
for thread in threads {
    let state = thread_get_state(thread, ARM_THREAD_STATE64)?;
    // Read stack from state.sp
}
```

**Without entitlement** (external tool):

```bash
sample <pid> 1 -file /dev/stdout
```

Parse output for stack frames (format varies by macOS version).

### Key Source Files

- `crates/ah-hang-diag/src/stack/macos/mod.rs` (sampler, function-level `StackWindow`)
- `crates/ah-hang-diag/src/stack/macos/entitlement.rs`
- `crates/ah-hang-diag/src/stack/macos/sample_tool.rs`

### Verification

- [x] `cargo test -p ah-hang-diag --features macos test_entitlement_detection` — Detects entitlement
- [x] `cargo test -p ah-hang-diag --features macos test_sample_tool_fallback` — Uses sample tool
- [x] `cargo test -p ah-hang-diag --features macos test_degraded_flag` — Results marked degraded
- [x] `cargo test -p ah-hang-diag --features macos test_no_sample_graceful` — Graceful when sample unavailable
- [x] `cargo test -p ah-hang-diag test_sample_tool_report_parses_threads_paths_and_weights` — report parser

---

## Milestone 17: Network Hang Diagnosis — Core

**Status**: Complete (verified 2026-10-17 against the existing `ah-hang-diag` network module and its tests during Agent Notification Channel M10 phase 1; `SocketInfo` gained optional receive/send queue sizes, and the engine's L3 reading is `engine::classify_network`)

**Target Crate**: `crates/ah-hang-diag` (network module)

**Dependencies**: M9

Define network diagnostics types and interfaces.

### Deliverables

- [x] Define `SocketInfo` struct:
  ```rust
  pub struct SocketInfo {
      pub family: AddressFamily,     // IPv4, IPv6
      pub protocol: Protocol,        // TCP, UDP
      pub state: TcpState,           // SYN_SENT, ESTABLISHED, etc.
      pub local: SocketAddr,
      pub remote: SocketAddr,
      pub retransmits: u32,
      pub rtt_us: Option<u32>,
  }
  ```
- [x] Define `TcpState` enum matching TCP state machine
- [x] Define `NetworkDiagnostics` struct with socket list + analysis
- [x] Define `NetworkClassifier` trait
- [x] Implement socket-to-process correlation interface (`NetworkClassifier::diagnose(pid)`: Linux inode correlation in `network/linux/inode_map.rs`, macOS the process's own descriptor table)
- [x] Define L3 time budget (≤5-10s)
- [x] Implement bounded enumeration (max entries)

### Implementation Notes

**TCP states** (for classification):

| State                       | Indicates           | Classification              |
| --------------------------- | ------------------- | --------------------------- |
| `SYN_SENT`                  | Connect in progress | Network (stuck connect)     |
| `ESTABLISHED` + retransmits | Data not acked      | Network (peer unresponsive) |
| `FIN_WAIT_*`                | Close in progress   | Normal (closing)            |
| `TIME_WAIT`                 | Connection closed   | Normal                      |

### Key Source Files

- `crates/ah-hang-diag/src/network/mod.rs`
- `crates/ah-hang-diag/src/network/types.rs`
- `crates/ah-hang-diag/src/network/socket_info.rs`
- `crates/ah-hang-diag/src/network/traits.rs`
- `crates/ah-hang-diag/src/network/classify.rs`

### Verification

- [x] `cargo test -p ah-hang-diag test_socket_info_serialization` — Serde round-trip
- [x] `cargo test -p ah-hang-diag test_tcp_state_classification` — SYN_SENT → Network
- [x] `cargo test -p ah-hang-diag test_bounded_enumeration` — Respects max entries

---

## Milestone 18: Network Hang Diagnosis — Linux sock_diag

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (Linux network module)

**Dependencies**: M17

Implement Linux socket diagnostics via netlink.

### Deliverables

- [ ] Implement `LinuxNetworkClassifier` struct
- [ ] Add [netlink-packet-sock-diag](https://crates.io/crates/netlink-packet-sock-diag) dependency
- [ ] Open `NETLINK_SOCK_DIAG` socket with `SO_RCVTIMEO`
- [ ] Send `SOCK_DIAG_BY_FAMILY` request for TCP sockets
- [ ] Parse `inet_diag_msg` responses
- [ ] Filter by process via inode matching (`/proc/<pid>/fd/*` → inode)
- [ ] Bound enumeration to max 1000 entries
- [ ] Run in `spawn_blocking` to avoid blocking async executor
- [ ] Graceful handling of netlink permission denied

### Implementation Notes

**sock_diag references** ([man page](https://www.man7.org/linux/man-pages/man7/sock_diag.7.html)):

```rust
// Open netlink socket
let sock = socket(AF_NETLINK, SOCK_DGRAM, NETLINK_SOCK_DIAG)?;

// Set receive timeout
let timeval = libc::timeval { tv_sec: 0, tv_usec: 500_000 };
setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &timeval)?;

// Send request
let req = inet_diag_req_v2 {
    family: AF_INET,
    protocol: IPPROTO_TCP,
    states: (1 << TCP_SYN_SENT) | (1 << TCP_ESTABLISHED) | ...,
};
// ... send via netlink
```

**Crate**: [netlink-packet-sock-diag](https://docs.rs/netlink-packet-sock-diag)

### Key Source Files

- `crates/ah-hang-diag/src/linux/network/mod.rs`
- `crates/ah-hang-diag/src/linux/network/sockdiag.rs`
- `crates/ah-hang-diag/src/linux/network/inode_map.rs`

### Verification

- [ ] `cargo test -p ah-hang-diag --features linux test_sockdiag_available` — Netlink available
- [ ] `cargo test -p ah-hang-diag --features linux test_sockdiag_enumerate` — Lists TCP sockets
- [ ] `cargo test -p ah-hang-diag --features linux test_sockdiag_filter_pid` — Filters by process
- [ ] `cargo test -p ah-hang-diag --features linux test_sockdiag_bounded` — Stops at max entries
- [ ] `cargo test -p ah-hang-diag --features linux test_sockdiag_timeout` — Respects timeout
- [ ] Integration: Launch process with stuck connect, verify socket state captured

---

## Milestone 19: Network Hang Diagnosis — Windows TCP tables

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (Windows network module)

**Dependencies**: M17

Implement Windows socket diagnostics via IP Helper API.

### Deliverables

- [ ] Implement `WindowsNetworkClassifier` struct
- [ ] `GetTcpTable2` for TCP socket enumeration
- [ ] `GetUdpTable` for UDP socket enumeration (optional)
- [ ] `GetOwnerModuleFromTcpEntry` for process correlation
- [ ] Parse `MIB_TCPROW2` for state, addresses, owning PID
- [ ] Bound enumeration to max entries
- [ ] Handle access requirements

### Implementation Notes

**IP Helper API references**:

- [GetTcpTable2](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-gettcptable2)
- [MIB_TCPROW2](https://learn.microsoft.com/en-us/windows/win32/api/tcpmib/ns-tcpmib-mib_tcprow2)

### Key Source Files

- `crates/ah-hang-diag/src/windows/network/mod.rs`
- `crates/ah-hang-diag/src/windows/network/tcp_table.rs`

### Verification

- [ ] `cargo test -p ah-hang-diag --features windows test_tcp_table` — Enumerates TCP sockets
- [ ] `cargo test -p ah-hang-diag --features windows test_tcp_pid_filter` — Filters by PID
- [ ] `cargo test -p ah-hang-diag --features windows test_tcp_state` — Parses states correctly

---

## Milestone 20: Network Hang Diagnosis — macOS libproc

**Status**: Complete (Agent Notification Channel M10 phase 1)

**Target Crate**: `crates/ah-hang-diag` (macOS network module)

**Dependencies**: M17

Implement macOS socket diagnostics via libproc.

### Deliverables

- [x] Implement `MacosNetworkClassifier` struct (`NetworkClassifier` impl)
- [x] `proc_pidinfo(PROC_PIDLISTFDS)` for FD enumeration
- [x] `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)` for socket details
- [x] Filter for socket FDs (`PROX_FDTYPE_SOCKET`)
- [x] Parse `socket_fdinfo` for state, addresses (plus receive/send queue bytes; `TcpState::from_macos_state`; no retransmit/RTT counters exist without private frameworks)
- [x] Bound enumeration to max FDs (`MAX_FDS_TO_INSPECT` = 500 descriptors, `NetworkDiagConfig::max_entries` sockets, truncation reported)

### Implementation Notes

**libproc socket inspection** ([Apple Forums](https://developer.apple.com/forums/thread/728731)):

```rust
// List FDs
let fds = proc_pidinfo(pid, PROC_PIDLISTFDS, ...)?;

// For each socket FD
for fd in fds.filter(|f| f.proc_fdtype == PROX_FDTYPE_SOCKET) {
    let socket_info = proc_pidfdinfo(pid, fd.proc_fd, PROC_PIDFDSOCKETINFO, ...)?;
    // socket_info.psi_protocol, psi_tcp_state, psi_local, psi_remote
}
```

### Key Source Files

- `crates/ah-hang-diag/src/network/macos/mod.rs`
- `crates/ah-proc-inspect/src/macos/libproc/socket_info.rs` (the `socket_fdinfo` decoding)

### Verification

- [x] `cargo test -p ah-hang-diag --features macos test_socket_enumeration` — Lists sockets
- [x] `cargo test -p ah-hang-diag --features macos test_socket_state` — Gets TCP state
- [x] `cargo test -p ah-hang-diag --features macos test_socket_bounded` — Respects max FDs

---

## Milestone 21: Runtime-Aware Hang Probes

**Status**: In Progress (probes and their engine integration exist; the faulthandler / `--report-on-signal` launch wrappers and the stuck-runtime integration tests do not)

**Target Crate**: `crates/ah-hang-diag` (runtime module)

**Dependencies**: M9

Implement language runtime-specific diagnostic probes.

### Deliverables

- [x] Define `RuntimeProbe` trait (with `capture_is_safe`: a probe runs unattended only when non-destructive for the process — `SIGUSR1`/`SIGUSR2` terminate a process with no handler):
  ```rust
  pub trait RuntimeProbe: Send + Sync {
      fn detect(&self, process: &ProcessInfo) -> bool;
      fn capture(&self, pid: u32, timeout: Duration) -> Result<RuntimeDiagnostic, ProbeError>;
  }
  ```
- [ ] Implement `PythonProbe`:
  - Detect via exe containing "python"
  - Inject faulthandler wrapper for new processes
  - Send `SIGUSR1` to trigger traceback dump for running processes
- [ ] Implement `NodeJsProbe`:
  - Detect via exe containing "node"
  - `--report-on-signal` for new processes
  - Send `SIGUSR2` to trigger report for running processes
- [x] Implement `JvmProbe`:
  - Detect via exe containing "java" or jvm process markers
  - `jcmd <pid> Thread.print` for thread dump
- [x] Parse and attach runtime diagnostics to evidence bundle (`HangDiagnosticEngine` runs the applicable, safe probes of the tree at L2 within its budget and records them in `HangEvidenceBundle::runtime_diagnostics`, redacted on persistence — `engine::tests::test_engine_runs_only_safe_runtime_probes`)
- [ ] Timeout-bounded probe execution

### Implementation Notes

**Python faulthandler** ([docs](https://docs.python.org/3/library/faulthandler.html)):

```python
import faulthandler
faulthandler.enable()
faulthandler.dump_traceback_later(timeout=300, repeat=True)
```

**Node.js diagnostic report** ([docs](https://nodejs.org/api/report.html)):

```bash
NODE_OPTIONS="--report-on-signal --report-signal=SIGUSR2" node script.js
kill -USR2 <pid>  # Triggers JSON report
```

**JVM jcmd** ([docs](https://docs.oracle.com/en/java/javase/17/docs/specs/man/jcmd.html)):

```bash
jcmd <pid> Thread.print
```

### Key Source Files

- `crates/ah-hang-diag/src/runtime/mod.rs`
- `crates/ah-hang-diag/src/runtime/probe.rs`
- `crates/ah-hang-diag/src/runtime/python.rs`
- `crates/ah-hang-diag/src/runtime/nodejs.rs`
- `crates/ah-hang-diag/src/runtime/jvm.rs`

### Verification

- [x] `cargo test -p ah-hang-diag test_detect_python` — Identifies Python process (`test_detect_python_various_paths`)
- [x] `cargo test -p ah-hang-diag test_detect_node` — Identifies Node.js process (`test_detect_node_various_paths`)
- [x] `cargo test -p ah-hang-diag test_detect_jvm` — Identifies JVM process (`test_detect_jvm_various_paths`)
- [ ] Integration: Stuck Python script, verify faulthandler traceback captured
- [ ] Integration: Stuck Node.js, verify diagnostic report captured
- [ ] Integration: Stuck Java, verify jcmd thread dump captured

---

## Milestone 22: Evidence Bundle & Remediation Templates

**Status**: In Progress (bundle, redaction, remediation and storage exist and are what the engine and monitor use; JSON-schema validation, IP redaction and `test_bundle_schema` do not)

**Target Crate**: `crates/ah-hang-diag` (evidence module)

**Dependencies**: M9-M20

Implement canonical `HangEvidenceBundle` and remediation system.

### Deliverables

- [ ] Define `HangEvidenceBundle` struct matching spec JSON schema — the struct now carries the engine's `platform`, `focus_pid`, `process_tree`, `descriptors`, `stacks`, `network`, `runtime_diagnostics`, `progress` and per-level `levels` (Agent Notification Channel M10 phase 1), but its field names still differ from the spec's example (`thread_summary`, `resource_snapshot`, `blocked_operations`, `artifacts`)
- [ ] Implement JSON serialization with schema validation
- [ ] Define redaction patterns (API keys, tokens, credentials, IPs)
- [x] Implement `redact_evidence_bundle()` function
- [x] Define `RemediationTemplate` for each `BlockedCategory`
- [x] Implement `recommended_agent_actions` generation (`get_remediation_actions`, filled by the engine for the concluded category)
- [x] Implement artifact collection and file storage
- [x] Add configurable retention policy

### Implementation Notes

**Redaction patterns** (from spec):

```rust
const REDACTION_PATTERNS: &[(&str, &str)] = &[
    (r"(?i)(api[_-]?key|token|secret|password)\s*[=:]\s*\S+", "$1=[REDACTED]"),
    (r"Bearer\s+[A-Za-z0-9\-_]+\.[A-Za-z0-9\-_]+\.[A-Za-z0-9\-_]+", "Bearer [JWT_REDACTED]"),
    (r"ghp_[A-Za-z0-9]{36}", "[GITHUB_TOKEN_REDACTED]"),
    (r"sk-[A-Za-z0-9]{48}", "[OPENAI_KEY_REDACTED]"),
    (r"AKIA[A-Z0-9]{16}", "[AWS_KEY_REDACTED]"),
    (r"https?://[^:]+:[^@]+@", "https://[CREDENTIALS]@"),
];
```

**Remediation by category**:

| Category               | Actions                                                  |
| ---------------------- | -------------------------------------------------------- |
| `Interactive`          | `--yes`/`-y` flag, `CI=true`, pipe `/dev/null`           |
| `Network`              | `--timeout` flag, check connectivity, retry with backoff |
| `BusyLoop`             | Reduce parallelism, add iteration limits, profile        |
| `DeadlockOrContention` | Thread dump, reduce concurrency, fix lock ordering       |

### Key Source Files

- `crates/ah-hang-diag/src/evidence/mod.rs`
- `crates/ah-hang-diag/src/evidence/bundle.rs`
- `crates/ah-hang-diag/src/evidence/schema.rs`
- `crates/ah-hang-diag/src/evidence/redaction.rs`
- `crates/ah-hang-diag/src/evidence/artifacts.rs`
- `crates/ah-hang-diag/src/remediation/mod.rs`
- `crates/ah-hang-diag/src/remediation/templates.rs`

### Verification

- [x] `cargo test -p ah-hang-diag test_bundle_serialization` — Valid JSON output
- [ ] `cargo test -p ah-hang-diag test_bundle_schema` — Matches JSON schema
- [x] `cargo test -p ah-hang-diag test_redact_api_key` — API keys redacted
- [x] `cargo test -p ah-hang-diag test_redact_github_token` — GitHub tokens redacted
- [x] `cargo test -p ah-hang-diag test_redact_jwt` — JWTs redacted
- [x] `cargo test -p ah-hang-diag test_redact_url_creds` — URL credentials redacted
- [x] `cargo test -p ah-hang-diag test_remediation_interactive` — Correct suggestions
- [x] `cargo test -p ah-hang-diag test_remediation_network` — Correct suggestions
- [x] `cargo test -p ah-hang-diag test_artifact_storage` — Files saved correctly
- [x] `cargo test -p ah-hang-diag test_redact_engine_evidence` / `test_redact_args_hides_secret_option_values` — argv in the process tree, credential-file paths, runtime dumps and level outcomes are redacted

---

## Milestone 23: Output Guard

**Status**: Not Started

**Target Crate**: `crates/ah-output-guard`

**Dependencies**: None (standalone)

Implement context overflow prevention.

### Deliverables

- [ ] Create `ah-output-guard` crate with workspace membership
- [ ] Define `OutputGuard` struct with head/tail ring buffers
- [ ] Implement streaming output processing
- [ ] Implement threshold detection (lines, bytes, rate)
- [ ] Implement file redirect with graceful degradation
- [ ] Implement content analysis (line count, directory stats)
- [ ] Generate agent-friendly summary
- [ ] Add `#![deny(clippy::unwrap_used, clippy::expect_used)]`
- [ ] Implement warning patterns (e.g., `ls -R`, `find /`)
- [ ] Implement immediate redirect patterns
- [x] Bound the redirect logs before `output_dir` and the retention keys exist: cap each log,
      remove it when its writer exits normally, sweep dead writers' logs (spec § "Output Guard" →
      "Redirect log retention"; `retention.rs`, tests in `retention.rs`, `redirect.rs` and
      `guard.rs` `retention_tests`)
- [x] Write generated redirect logs under the user's cache directory instead of `/tmp`, and sweep
      dead writers' logs left in `/tmp` (spec § "Redirect log retention";
      `guard.rs` `default_redirect_dir`, tests in `guard.rs` `retention_tests`)

### Implementation Notes

From spec:

- Default thresholds: 10,000 lines or 1MB
- Line rate limit: 1000 lines/sec sustained
- Head preview: 20 lines, Tail preview: 10 lines
- Ring buffer for constant-memory tail tracking

**Safety invariants**:

- No panics in output processing
- File I/O errors → degraded mode (truncate only)
- Never block command execution

### Key Source Files

- `crates/ah-output-guard/src/lib.rs`
- `crates/ah-output-guard/src/guard.rs`
- `crates/ah-output-guard/src/buffer.rs`
- `crates/ah-output-guard/src/redirect.rs`
- `crates/ah-output-guard/src/retention.rs`
- `crates/ah-output-guard/src/summary.rs`
- `crates/ah-output-guard/src/analysis.rs`

### Verification

- [ ] `cargo test -p ah-output-guard` — All tests pass
- [ ] `cargo test -p ah-output-guard test_passthrough` — Under-limit output passes through
- [ ] `cargo test -p ah-output-guard test_redirect_lines` — Redirects at line limit
- [ ] `cargo test -p ah-output-guard test_redirect_bytes` — Redirects at byte limit
- [ ] `cargo test -p ah-output-guard test_head_tail` — Preserves head and tail
- [ ] `cargo test -p ah-output-guard test_summary` — Summary includes stats
- [ ] `cargo test -p ah-output-guard test_io_failure` — Graceful degradation
- [ ] `cargo test -p ah-output-guard test_ring_buffer` — Constant memory
- [ ] `cargo clippy -p ah-output-guard` — No unwrap/expect
- [ ] Integration: `find /` equivalent, verify redirect

---

## Milestone 24: Interactive Background Management

**Status**: In Progress (the crate, manager, PTY snapshot/send-keys, auto-termination, process-tree containment, session-end teardown and the `[AH-ANTI-HALT]` agent-visible response landed with Agent Notification Channel M11 phase 2a; the block **reaches an agent** since M11 phase 2b's transport — `crates/ah-command-relay` — detaches a hung command from its tool call; the `ah agent pty-snapshot|send-keys|kill|list-background` CLI, over a per-session recorder control socket, landed with M11 phase 3, together with the crash-recovery leases that reap what a killed Agent Harbor left running. **The REST endpoints are the one deliverable left**, and no Agent Notification Channel milestone covers them — M11 phase 3's deliverable was the CLI — so they remain this milestone's own open item)

**Target Crate**: `crates/ah-background-proc`

**Dependencies**: M9, M22

Implement PTY preservation for interactive processes.

### Deliverables

- [x] Create `ah-background-proc` crate with workspace membership
- [x] Define `BackgroundProcess` struct
- [x] Define `BackgroundProcessManager` with timeout cleanup — plus `take_over` (adopt a hung tree with an `ah-proc-contain` `TreeContainment`; `ensure_can_take_over` as the pre-flight), `terminate_all`, `kill_taken_over`, `remove` and `Drop`, running the `SIGSTOP`→`SIGTERM`→`SIGKILL` containment sequence
- [x] Implement PTY snapshot — `pty_screen::TerminalSession` drives a `vt100` screen (the workspace's `vt100` fork the recorder uses) from the taken-over process's PTY master **or from its output pipes** (a pipe's bare newlines rendered as a terminal's output processing would write them), seeded with what the process printed before the takeover so the screen starts where the agent's view of it ended; `pty_snapshot(id)` renders it
- [x] Implement `send_keys` (Enter, Ctrl-C, Ctrl-D, etc.) — `KeySequence` + `BackgroundProcessManager::send_keys`, resetting the auto-termination timer; on a PTY the line discipline interprets the keys, and on a pipe-backed process `TerminalSession::send_keys` does what one would (Enter a newline, Ctrl-C and Ctrl-Z `SIGINT`/`SIGTSTP` to the process's group, Ctrl-D closing its input)
- [x] Implement auto-termination on timeout — `cleanup_expired()` with wall-clock deadlines (sleep counts; a clock set back does not postpone them) invokes the containment termination sequence, honouring `[anti_halting.interactive_background] timeout`; the live monitor's sampling tick is the watchdog
- [x] Implement CLI: `pty-snapshot`, `send-keys`, `kill`, `list-background` — Agent Notification Channel M11 phase 3, `crates/ah-cli/src/agent/background.rs`. The commands run in an `ah` process of their own, so each is a one-shot request to the recorder that owns the process (`ah_background_proc::control`, a `0700`-scoped socket per session under `<state base>/run/background/`, the state root `ah_state_base_dir` resolves — `~/Library/Application Support/agent-harbor` on macOS); the session resolves from `--session`, else `AH_SESSION_ID`, else the one recorder holding the id, and the id is the one the `[AH-ANTI-HALT]` block printed or any unique prefix of it
- [ ] Implement REST endpoints — not covered by any Agent Notification Channel milestone; this milestone's own remaining work
- [x] Generate agent-visible response with instructions — `AntiHaltBlock` renders the spec's `[AH-ANTI-HALT]` block (command/id/pid, classification, interaction commands, the process's last output quoted as data, auto-termination note, recommended alternatives, synthetic exit code 130); the takeover transport (`ah-command-relay`, M11 phase 2b) returns it as the released tool call's output, with the command's last output filled in from what the keeper relayed

### Key Source Files

- `crates/ah-background-proc/src/lib.rs`
- `crates/ah-background-proc/src/manager.rs`
- `crates/ah-background-proc/src/snapshot.rs`
- `crates/ah-background-proc/src/keys.rs`
- `crates/ah-cli/src/agent/background.rs`
- `crates/ah-rest-server/src/routes/background_processes.rs`

### Verification

- [x] `cargo test -p ah-background-proc test_register` — Process registered
- [x] `cargo test -p ah-background-proc test_snapshot` — PTY state captured (`test_takeover_terminal_snapshot_send_keys_and_kill`: a real PTY-backed process's echoed input is rendered by the `vt100` snapshot)
- [x] `cargo test -p ah-background-proc test_send_enter` — Enter key works (same test: `KeySequence::from_text("hello").enter()` reaches the process)
- [x] `cargo test -p ah-background-proc test_send_ctrl_c` — Ctrl-C terminates (`keys::tests::test_send_ctrl_c` maps the key; `test_takeover_terminal_ctrl_c_interrupts_the_process` ends a real reader blocked on its controlling terminal through `send_keys`)
- [x] `cargo test -p ah-background-proc test_auto_timeout` — Timeout cleanup (`test_session_end_terminates_all_taken_over_background_processes` terminates a real expired tree at `cleanup_expired()`; `process::tests::test_expiry_counts_wall_clock_time` the wall-clock deadline)
- [x] Integration: Background a real process, send input, verify response — `test_takeover_terminal_snapshot_send_keys_and_kill` (PTY) and `test_pipe_backed_takeover_snapshot_send_keys_ctrl_c_and_ctrl_d` (pipes: snapshot, a typed line, Ctrl-C as `SIGINT` to the group, Ctrl-D closing the input); end to end through the real transport, `cargo test -p ah-agents test_the_relay_transport_detaches_a_blocked_command_and_the_manager_drives_it` (pipes) and `test_a_takeover_on_a_terminal_starts_the_screen_where_the_agent_s_view_ended` (a command the agent gave a pseudo-terminal: the keeper hands over that terminal, the screen starts where the agent's view of it ended, and the line discipline echoes what `send_keys` types)
- [x] E2E: CLI commands work correctly — `cargo test -p ah-cli --test background_proc_cli test_ah_agent_background_cli_commands_interact_with_backgrounded_process`: against a command a real `ah agent record` + command-trace shim + `ah-command-relay` really took over, `ah agent list-background` finds it under the block's id, `pty-snapshot` shows the prompt it printed before the takeover, `send-keys <id> "y" --enter` reaches its standard input and it answers, and `kill` ends the tree; a nonexistent id and a session no recorder is recording are both refused without touching it

---

## Milestone 25a: Progress-Aware Timeouts — Scoring Model

**Status**: Complete (verified 2026-10-17 against the existing `ah-hang-diag` progress module and its tests during Agent Notification Channel M10 phase 1)

**Target Crate**: `crates/ah-hang-diag` (progress module)

**Dependencies**: M9

Define the progress scoring model with deterministic test interface. This milestone produces a testable scoring model that can be validated against mock samples before platform integration.

### Deliverables

- [x] Define `ProgressSample` struct (platform-agnostic)
- [x] Define `ProgressSampler` trait for dependency injection
- [x] Define `ProgressWindow` with EWMA smoothing
- [x] Implement forward progress scoring with configurable weights
- [x] Implement `TimeoutDecision` enum
- [x] Implement `should_timeout()` decision function
- [x] Implement busy loop detection (high CPU + low syscalls + stable stacks)
- [x] Implement complete stall detection
- [x] Add configurable parameters with defaults
- [x] Implement `MockSampler` for deterministic testing

### Implementation Notes

**Progress signal weights** (from spec):

- File changes: 0.40
- I/O bytes: 0.25
- Network bytes: 0.20
- Output bytes: 0.10
- CPU with syscalls: 0.05

**EWMA**: `new = α × current + (1-α) × previous`, default α = 0.3

**Deterministic Testing**: The `ProgressSampler` trait allows tests to inject known sample sequences, avoiding timing-dependent test failures.

### Key Source Files

- `crates/ah-hang-diag/src/progress/mod.rs`
- `crates/ah-hang-diag/src/progress/sample.rs`
- `crates/ah-hang-diag/src/progress/sampler.rs` — Trait + MockSampler
- `crates/ah-hang-diag/src/progress/window.rs`
- `crates/ah-hang-diag/src/progress/scoring.rs`
- `crates/ah-hang-diag/src/progress/decision.rs`

### Verification

Tests MUST use `MockSampler` for determinism (no wall-clock timing):

- [x] `test_ewma_calculation` — EWMA math correct with known samples
- [x] `test_scoring_weights` — Weights applied correctly
- [x] `test_busyloop_signal` — High CPU + low syscall pattern triggers detection
- [x] `test_stall_signal` — Zero activity pattern triggers detection
- [x] `test_extend_on_progress` — Progress pattern extends deadline
- [x] `test_early_diagnose` — Stuck pattern triggers early diagnosis (`test_early_diagnose_pattern`)
- [x] `test_stable_stack_detection` — N identical stack samples detected

---

## Milestone 25b: Progress-Aware Timeouts — Sampler Integration

**Status**: In Progress (the scoring model drives the monitor through `HangDiagnosticEngine`; no standalone periodic sampling loop, and the named e2e tests are not written — the equivalent macOS coverage is `engine::tests_macos::test_macos_engine_progress_{compile,download}_is_not_hung`)

**Target Crate**: `crates/ah-hang-diag` (progress module)

**Dependencies**: M25a

Integrate the scoring model with real platform samplers.

### Deliverables

- [x] Implement `RealSampler` using platform-specific signal collection (delegates to M26-M28) — Linux and macOS (`MacosProgressSampler`)
- [ ] Implement async sampling loop with configurable interval
- [x] Handle sampler errors gracefully (degraded mode) — the engine's tree progress skips processes it cannot sample and accumulates per pid, so an exiting child is not negative progress
- [x] Wire scoring model into anti-halting monitor — `AntiHaltingMonitor::check_hang_conditions` runs `HangDiagnosticEngine`, whose EWMA verdict extends the deadline of a progressing command instead of concluding it (`ah-command-trace-server` `test_a_progressing_command_gets_its_deadline_extended`)

### Key Source Files

- `crates/ah-hang-diag/src/progress/real_sampler.rs`
- `crates/ah-hang-diag/src/progress/sampling_loop.rs`

### Verification

Integration tests (may be timing-sensitive, run serially):

- [ ] `e2e_progress_extend_long_compile` — Real compile extends timeout
- [ ] `e2e_progress_stall_detection` — Stalled process detected

### Test Harness Note

Integration tests for M25b and M26-M28 MUST run serially to avoid interference:

```bash
cargo test -p ah-hang-diag-e2e-tests -- --test-threads=1
```

---

## Milestone 26: Progress-Aware Timeouts — Linux Signals

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (Linux progress module)

**Dependencies**: M25b, M1

Implement Linux progress signal collection.

### Deliverables

- [ ] `/proc/<pid>/stat` CPU time delta sampling
- [ ] `/proc/<pid>/io` read/write bytes delta
- [ ] inotify/fanotify for file change detection
- [ ] `/proc/<pid>/syscall` sampling for syscall rate
- [ ] Socket bytes via `/proc/<pid>/net/tcp` or sock_diag

### Key Source Files

- `crates/ah-hang-diag/src/progress/linux/mod.rs`
- `crates/ah-hang-diag/src/progress/linux/cpu.rs`
- `crates/ah-hang-diag/src/progress/linux/io.rs`
- `crates/ah-hang-diag/src/progress/linux/files.rs`
- `crates/ah-hang-diag/src/progress/linux/syscall.rs`

### Verification

- [ ] `cargo test -p ah-hang-diag --features linux test_cpu_delta` — CPU sampling works
- [ ] `cargo test -p ah-hang-diag --features linux test_io_delta` — I/O sampling works
- [ ] `cargo test -p ah-hang-diag --features linux test_file_changes` — File change detection
- [ ] `cargo test -p ah-hang-diag --features linux test_syscall_rate` — Syscall rate sampling
- [ ] Integration: Long compile, verify timeout extended

---

## Milestone 27: Progress-Aware Timeouts — Windows Signals

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (Windows progress module)

**Dependencies**: M25b, M3

Implement Windows progress signal collection.

### Deliverables

- [ ] `GetProcessTimes` for CPU delta
- [ ] `GetProcessIoCounters` for I/O delta
- [ ] `ReadDirectoryChangesW` for file changes
- [ ] `GetTcpTable2` for network bytes

### Key Source Files

- `crates/ah-hang-diag/src/progress/windows/mod.rs`
- `crates/ah-hang-diag/src/progress/windows/cpu.rs`
- `crates/ah-hang-diag/src/progress/windows/io.rs`
- `crates/ah-hang-diag/src/progress/windows/files.rs`

### Verification

- [ ] `cargo test -p ah-hang-diag --features windows test_cpu_delta` — CPU sampling
- [ ] `cargo test -p ah-hang-diag --features windows test_io_delta` — I/O sampling
- [ ] `cargo test -p ah-hang-diag --features windows test_file_changes` — File detection

---

## Milestone 28: Progress-Aware Timeouts — macOS Signals

**Status**: In Progress (CPU, system-call and I/O signals complete and used by the engine; FSEvents file watching and per-socket byte counters are not implemented — file output is measured per process through `ri_logical_writes`, and macOS has no public per-process network byte counter)

**Target Crate**: `crates/ah-hang-diag` (macOS progress module)

**Dependencies**: M25b, M2

Implement macOS progress signal collection.

### Deliverables

- [x] `proc_pidinfo(PROC_PIDTASKINFO)` for CPU delta (`PROC_PIDTASKALLINFO`, Mach ticks converted with the kernel's `hw.tbfrequency` — `mach_timebase_info` reads 1/1 under Rosetta although the kernel still counts 24 MHz ticks; also the BSD + Mach syscall counts, differenced modulo 2^32 since the kernel keeps them as wrapping 32-bit counters)
- [x] `proc_pidinfo` for I/O stats (if available) — `proc_pid_rusage(RUSAGE_INFO_V4)`: disk reads plus logical (buffer-cache) writes
- [ ] FSEvents for file change detection
- [ ] Socket bytes via proc_pidfdinfo

### Key Source Files

- `crates/ah-hang-diag/src/progress/macos/mod.rs` (`MacosProgressSampler`; CPU and I/O are one libproc read each, so they share a module)
- `crates/ah-hang-diag/src/engine/progress.rs` (tree-aggregated sampling used by the engine)

### Verification

- [x] `cargo test -p ah-hang-diag --features macos test_cpu_delta` — CPU sampling
- [x] `cargo test -p ah-hang-diag --features macos test_io_delta` — file writes register as I/O progress
- [ ] `cargo test -p ah-hang-diag --features macos test_file_changes` — FSEvents detection

---

## Milestone 29: Agent Loop Detector

**Status**: Completed (the crate was built with the standalone analyzers; Agent Notification Channel M12 wired it into live session execution — the session's own `AntiHaltingMonitor` inside `LiveCommands` records every command the shim reports, each test command's exit code, the files the agent's read-tool calls returned and the human's turns, concludes a loop **once** while it stands, publishes it as the class-1 `loop.detected` and retracts it when the agent does something else; `[anti_halting.loop_detector]` is honoured key by key)

**Target Crate**: `crates/ah-loop-detector`

**Dependencies**: None (standalone)

Detect behavioral loops.

### Deliverables

- [x] Create `ah-loop-detector` crate
- [x] Define history tracking structures
- [x] Implement command similarity (<5% diff = same)
- [x] Implement loop patterns: `command_loop`, `read_loop`, `test_loop`, `oscillation` — each
      counted over the actions **since the agent last changed a file** (`AgentAction::FileWrite`,
      `ActionHistory::since_last_change`), so the ordinary rhythm of working (read, edit, build,
      read the failure, edit, build again) is not a loop; thresholds are inclusive, the
      oscillation default is 3 cycles and `[anti_halting.loop_detector] oscillation_cycles`
      configures it
- [x] Generate intervention response
- [x] Wire it into live session execution: the session's own `AntiHaltingMonitor` in
      `LiveCommands` (`crates/ah-agents/src/command_trace_bridge/live_anti_halting.rs`) —
      `record_command_action` for every command the command-trace shim reports, `record_test_run`
      for a command whose words name a test runner (its outcome being its exit code; a test run
      again after it **passed** is never a loop), `record_file_read` for the files the agent's own
      successful read-tool calls returned (`AgentActivityReader`, the nine agents with a recorder
      session watcher) and `clear_loop_history` when a human sends a new instruction — publishing a
      concluded loop as the class-1 `loop.detected` **once** while it stands and retracting it when
      the agent does something else, with `[anti_halting.loop_detector]` honoured key by key
      (Agent Notification Channel M12)

### Key Source Files

- `crates/ah-loop-detector/src/lib.rs`
- `crates/ah-loop-detector/src/history.rs`
- `crates/ah-loop-detector/src/patterns.rs`
- `crates/ah-loop-detector/src/detection.rs`
- `crates/ah-loop-detector/src/intervention.rs`

### Verification

- [x] `cargo test -p ah-loop-detector test_command_loop` — Detects repeated commands
- [x] `cargo test -p ah-loop-detector test_read_loop` — Detects repeated reads
- [x] `cargo test -p ah-loop-detector test_test_loop` — Detects repeated test failures
- [x] `cargo test -p ah-loop-detector test_oscillation` — Detects A→B→A→B
- [x] A healthy session is **not** a loop: `cargo test -p ah-loop-detector` covers the four
      patterns with a change between the repeats (`an_edit_between_repeats_is_not_a_command_loop`,
      `two_cycles_and_a_cycle_with_an_edit_are_not_oscillations`,
      `the_read_before_edit_contract_is_not_a_read_loop`,
      `an_edit_between_failing_test_runs_is_not_a_test_loop`,
      `the_window_is_everything_since_the_last_change`,
      `a_write_is_an_action_and_the_only_change`) and
      `cargo test -p ah-command-trace-server a_healthy_session_is_never_concluded_as_a_loop`
      drives three real working shapes through the monitor at its default configuration, with
      `the_same_shapes_without_a_change_are_still_loops` proving the rule withholds a conclusion
      rather than disabling the detector
- [x] `cargo test -p ah-agents test_loop_and_stall_detectors_publish_interventions_in_live_session`
      — the live session: a repeated command concluded once on the session's real notification
      queue, never twice however many checks see it standing, retracted when a human's turn ends it,
      and its summary naming the pattern and the count and never the command. With
      `cargo test -p ah-command-trace-server a_standing_loop_is_concluded_once_and_cleared_when_the_agent_moves_on`
      / `a_test_command_that_passes_is_not_a_loop` and, through the real recorder, real shim and a
      real `ah agent monitor` stream,
      `cargo test -p ah-cli --test live_anti_halting_record test_a_loop_the_agent_falls_into_reaches_a_live_monitor_once_and_is_retracted`
      (Agent Notification Channel M12)

---

## Milestone 30: Agent Thinking Stall Detector

**Status**: Completed (the crate was built with the standalone analyzers; Agent Notification Channel M12 wired it into live session execution — the same session monitor feeds it the cumulative progress counters that move its baseline (a file written, output produced, a new command run) and the model turns and file reads it classifies by, concludes a stall **once** while it stands, publishes it as the class-1 `thinking.stall` and retracts it when the agent makes a meaningful change; a `complete_stall` is detected and deliberately never published, because it is indistinguishable from a session idling between human turns; `[anti_halting.thinking_stall]` is honoured for the five keys the live monitor observes a signal for and reports the other four with the reason)

**Target Crate**: `crates/ah-stall-detector`

**Dependencies**: None (standalone)

Supervisor-level watchdog.

### Deliverables

- [x] Create `ah-stall-detector` crate
- [x] Define `WorkspaceState` tracking
- [x] Implement meaningful change detection
- [x] Implement stall classification
- [x] Generate re-anchor intervention
- [x] Wire it into live session execution: the same session monitor
      (`AntiHaltingMonitor::update_workspace_progress`) feeds it the session's cumulative progress —
      a file written (by a traced command or by the agent's own edit), output produced, a new
      command run — which is the whole of what moves its baseline, and counts the model turns and
      file reads it classifies by; a concluded stall is published as the class-1 `thinking.stall`
      once and retracted when the agent makes a meaningful change, `warning_timeout` is an advisory
      in the log, and two rules keep an idle session from being reported as a stuck one: a
      `complete_stall` is detected and never published, and a conclusion needs activity inside
      `warning_timeout` — neither an agent that has gone quiet nor one whose human went to lunch
      can be told from one that is stuck, so what is left is the case worth reporting, the agent
      doing things none of which changes anything (Agent Notification Channel M12)

### Key Source Files

- `crates/ah-stall-detector/src/lib.rs`
- `crates/ah-stall-detector/src/state.rs`
- `crates/ah-stall-detector/src/detector.rs`
- `crates/ah-stall-detector/src/classification.rs`
- `crates/ah-stall-detector/src/intervention.rs`

### Verification

- [x] `cargo test -p ah-stall-detector test_meaningful_change` — Detects file edits
- [x] `cargo test -p ah-stall-detector test_stall_timeout` — Triggers after timeout
- [x] `cargo test -p ah-stall-detector test_classify_paralysis` — Classifies analysis paralysis
- [x] `cargo test -p ah-stall-detector test_reanchor` — Generates re-anchor message
- [x] `cargo test -p ah-agents test_loop_and_stall_detectors_publish_interventions_in_live_session`
      — the live session: five file reads and no write concluded as a `research_loop` on the
      session's real queue, once, retracted when the agent writes a file. With
      `cargo test -p ah-command-trace-server a_complete_stall_is_detected_but_never_published` /
      `only_meaningful_progress_moves_the_thinking_stall_baseline` /
      `the_behavioural_tables_are_honoured_and_their_unobserved_keys_reported`
      (Agent Notification Channel M12)

---

## Milestone 31: Test Fixtures & Calibration

**Status**: In Progress (all fixtures and the ready protocol exist and are built by `just build-rust-test-binaries`; `FixtureCommand` spawns them with a pty / null / pipe stdin; the per-fixture classification is asserted on macOS by `ah-hang-diag` `engine::tests_macos` (status M12); the named calibration and false-rate tests are not written)

**Target Crate**: `crates/ah-hang-diag-fixtures`

**Dependencies**: M10, M14, M18

Create deterministic test fixtures for calibrating the progress scoring model. These binaries reproduce known hang states for automated testing.

### Deliverables

- [x] Create `ah-hang-diag-fixtures` crate
- [x] Implement `hang_stdin_block` fixture (blocks on TTY read)
- [x] Implement `hang_deadlock` fixture (two-thread mutex deadlock)
- [x] Implement `hang_busyloop_cpu` fixture (tight CPU loop)
- [x] Implement `hang_busyloop_sleep` fixture (loop with sleep)
- [x] Implement `hang_network_connect` fixture (connect to non-routable IP)
- [x] Implement `hang_network_recv` fixture (recv on stalled socket)
- [x] Implement `hang_pipe_read` fixture (read on empty pipe)
- [x] Implement `hang_futex_wait` fixture (futex with no wakeup)
- [x] Implement `progress_compile` fixture (simulated compile with file output)
- [x] Implement `progress_download` fixture (simulated download with network bytes)
- [x] Implement ready signaling (each fixture signals when stuck state reached)

### Calibration Test

```rust
#[test]
fn test_progress_score_calibration() {
    let test_cases = [
        ("hang_stdin_block", BlockedCategory::Interactive, 0.9),
        ("hang_deadlock", BlockedCategory::DeadlockOrContention, 0.85),
        ("hang_busyloop_cpu", BlockedCategory::BusyLoop, 0.9),
        ("hang_busyloop_sleep", BlockedCategory::BusyLoop, 0.7),
        ("hang_network_connect", BlockedCategory::Network, 0.85),
        ("hang_network_recv", BlockedCategory::Network, 0.8),
        ("hang_pipe_read", BlockedCategory::WaitingForEvent, 0.8),
        ("hang_futex_wait", BlockedCategory::DeadlockOrContention, 0.85),
    ];

    for (fixture, expected_category, min_confidence) in test_cases {
        let process = spawn_fixture(fixture);
        process.wait_for_ready_signal(); // Deterministic startup

        let diagnosis = diagnose_hang(&process, Duration::from_secs(5));

        assert_eq!(diagnosis.category, expected_category);
        assert!(diagnosis.confidence >= min_confidence);
    }
}
```

### Key Source Files

- `crates/ah-hang-diag-fixtures/src/lib.rs`
- `crates/ah-hang-diag-fixtures/src/bin/hang_stdin_block.rs`
- `crates/ah-hang-diag-fixtures/src/bin/hang_deadlock.rs`
- `crates/ah-hang-diag-fixtures/src/bin/hang_busyloop_cpu.rs`
- `crates/ah-hang-diag-fixtures/src/bin/hang_network_connect.rs`
- `crates/ah-hang-diag-fixtures/src/bin/progress_compile.rs`
- `crates/ah-hang-diag-fixtures/src/ready.rs` — Ready signaling protocol

### Verification

Tests MUST run serially (`--test-threads=1`):

- [ ] `test_fixture_stdin_block_reaches_stuck` — Fixture enters stuck state
- [ ] `test_fixture_deadlock_reaches_stuck` — Fixture deadlocks reliably
- [ ] `test_progress_score_calibration` — All fixtures classified correctly
- [ ] `test_false_positive_rate` — <5% on 100-command benchmark
- [ ] `test_false_negative_rate` — <10% on fixture suite

---

## Milestone 32: Anti-Halting Monitor Runtime Integration

**Status**: Completed — verified on macOS (`m4`) and Linux (`gpu-server-001`) (Standalone crates and `AntiHaltingMonitor` wrapper built; the monitor's conclusion signal, redacted evidence-bundle persistence and the class-1 `stall.concluded` notification producer landed with Agent Notification Channel M7; the proxy first-response `ah agent monitor` bootstrap and the version-pinned notification capability model — including whether an agent acts on monitor output during a foreground command — landed with M9; the real `HangDiagnosticEngine` L0–L3 ladder behind the monitor's deadline — with the macOS process inspection, classifier, `sample(1)` stacks, libproc sockets and progress signals it needed — landed with M10 phase 1 (verified on macOS; Linux paths re-verified by M13); the live monitor — one `AntiHaltingMonitor` per live command inside `CommandTraceBridge`, run by `ah agent record` (interactive and `--passthrough`, the shape `ah-rest-server`'s executor launches every task in), publishing to the recorded session's queue and confirming `StallIncident`s as `AntiHaltingResumeConfirmed` — landed with M10 phase 2; `[anti_halting.process_timeouts]` — its configuration, the per-command resolution of `monitor` vs `auto_background` against the agent's capability record and whether the command blocks a foreground tool call, and `monitor` delivery's exponential-backoff `process.timeout` reminders — landed with M11 phase 1; the `auto_background` in-band takeover landed with M11 phase 2 — phase 2a's containment, terminal, block and monitor seam, and phase 2b's transport (`crates/ah-command-relay`), which interposes a relay per agent-spawned command so a hung one can be detached from its tool call; crash-recovery process leases with `reap_orphaned_leases()` and the `ah agent pty-snapshot|send-keys|kill|list-background` CLI over the recorder's per-session control socket landed with M11 phase 3, which completes M11 — with its review's findings closed in the same milestone: the sweep's liveness decisions now fail closed on an unreadable probe, it never signals a process it descends from, its budget is a real wall-clock bound (169 ms measured for a real reap, against ~1.0–1.1 s before), leases carry a `boot_id` so a Linux one cannot be read across a reboot, `cgroup_paths` is populated from the containment tier, a reaped lease takes its lock file with it, the control endpoint logs an accept error instead of exiting silently, and the dev-mode worktree suffix is memoized instead of costing a `git rev-parse` per resolution; and the loop and thinking-stall detectors — fed the agent's own tool calls, reads and test outcomes through a session-level monitor, publishing `loop.detected` and `thinking.stall` only when the agent changed nothing between the repeats — together with `ah-recorder`'s non-interactive command defaults, landed with M12, which completed the runtime integration on macOS. The Linux run of these same suites is Agent Notification Channel M13 on `gpu-server-001` (NixOS x86*64, kernel 6.18, cgroup v2, a systemd-delegated session scope), which completes this milestone. M13 ran every platform-specific path for real where `m4` could only compile-check it, and found six production defects. Three of them — the Linux `members()` root, the missing `SIGKILL` through the guard's remembered set, and L1's confident `Unknown` — landed separately on `agents` while this work was in flight (`652b2e05c`, `51c3fbfa7`), whose versions this change is rebased onto and keeps; the `/bin/ps` harness defect was fixed there too, by reading `/proc/<pid>/stat` directly rather than resolving `ps` from `PATH`. The six: `TreeContainment::members()` left the tree's **root** out on Linux, where the `walk::Guard` refuses its own anchor and macOS's `list_pids()` includes it; the Linux termination sequence never `SIGKILL`ed through the guard's remembered set, so the `setsid()` grandchild whose parent had just died to the `SIGTERM` — reparented to pid 1, which a re-listing walk can no longer attribute to the tree, and the exact process containment exists for — was left frozen in `T` and reported as a survivor; `can_read_stack` asked whether `/proc/<pid>/stack` \_exists* rather than whether it can be **read**, which on an unprivileged host is always yes and always wrong, so L2 passed its own availability gate, sampled nothing (`sample_all_threads` skips a thread it may not read) and told no one; a **confident `Unknown`** ended the ladder, because Linux's L1 aggregates per-thread readings by agreement and a process in no syscall at all — a busy loop — gives `Unknown` at 100%, which superseded L0's real reading and tripped the early stop so L2's stacks and L3's `sock_diag` could never run behind it; a **progress-aware** diagnosis could conclude at L0, which takes only the first of the two samples a rate needs, so a command that was working was concluded stalled on one momentary wait reading; and the wchan map did not know `wait_for_partner`, the `fs/pipe.c` function a blocked named-pipe `open(2)` parks in. The host's own tests were additionally unfalsifiable until `/bin/ps` — which a NixOS host does not have — was replaced by a `PATH` lookup that panics when it finds nothing: a failed spawn had been indistinguishable from "the process is gone", and 14 of the 18 `taken_over_tests` were failing on it. **cgroup v2 containment landed with M13**, which M11 had deferred to it with `cgroup_dir()` hardcoded to `None`: `ah_proc_contain::linux::cgroup::adopt` reads this process's own cgroup from `/proc/self/cgroup`, creates a child of it and moves an already-running tree in pass by pass (membership is inherited at `fork`, never retroactively), so everything the tree forks afterwards is born inside it and `cgroup.kill` ends all of them atomically; `TreeContainment::contain` adopts and `TreeContainment::attach` observes; the lease records the directory and the crash sweep's `cgroup.kill` backstop runs against a real cgroup, proven by a second taken-over tree in `test_crash_recovery_reaps_orphaned_taken_over_processes` none of whose pids is a lease seed and none of whose processes carries the session tag, so nothing else in the sweep can reach it. Verified on Linux: `reap_orphaned_leases()`'s identity-pinned seeds, its `/proc/<pid>/environ` `AH_SESSION_ID` orphan sweep, its `boot_id` guard (`/proc/sys/kernel/random/boot_id`), its `flock` and its wall-clock budget; the engine's `LinuxBackend` L0–L3 through `AntiHaltingMonitor` against `ah-hang-diag-fixtures` (`Interactive` 0.99, `DeadlockOrContention` 0.95, `BusyLoop` 0.50) with a redacted bundle; and the recorded stuck-command scenarios, where **seven** of the eight classifications are asserted against six on `m4` — `Interactive` 0.95/0.99/1.00, `DeadlockOrContention` 0.95, `BusyLoop` 0.50, `Network` 0.90 from L3's `sock_diag` evidence, and `FileIO` 0.95, one of the two `m4` gated. Three things stay gated, each with a measured reason rather than an assumed one. L2's kernel stacks need `CAP_SYS_ADMIN`, which an unprivileged test run does not have, so a category only the stack-plus-CPU verdict can raise carries L0's confidence instead (`BusyLoop` 0.50 rather than 0.90); the test keys to `LinuxStackSampler::can_sample`, the same predicate the engine keys L2 to, and requires the bundle to record `L2 unavailable`, so a broken L2 cannot hide behind a restricted host. `ResourceWait`'s gate moved from "macOS cannot tell" to a reason that holds on every platform: `stuck_resource` simulates an unavailable resource with a condition variable that is never signalled, a condition-variable wait is a futex wait, and a futex says contention and never which resource — Linux reads it as `DeadlockOrContention` 0.95, which is the true reading of that program; requiring `ResourceWait` needs a fixture that parks on something the kernel names as a resource (a System V semaphore's `do_semtimedop`, which the wchan map already classifies, or a file lock), which is a change to M33's scenario rather than to the engine. And `network_dns.yaml` is still unwritten: unprivileged user and network namespaces do work on `gpu-server-001`, so it is feasible here, but a resolver that never answers needs the scenario's program launched inside a mount _and_ network namespace, and the recorded harness (`tests/anti-halting-recorded-harness`) has no seam for launching a scenario in one — that belongs with M33's scenario work, not with this verification. M13's review closed five more, four of them found by mutating the fixes rather than by reading them. Three are edges of the new cgroup tier: a takeover that was **reserved and then not completed** — the live monitor's path when the transport cannot detach the command — dropped the reservation, leaving the agent's own command inside a cgroup Agent Harbor created, no lease names and nothing would ever remove, so there is now a `release` that moves the tree back where it came from and removes the directory without killing anything; an **existing** directory was adopted rather than refused, which would have let `cgroup.kill` and `rmdir` reach processes Agent Harbor never put there, so an occupied one is refused untouched and the takeover's name carries a nanosecond stamp; and the cgroup tier **masked** the walk tier, because every termination test goes through `TreeContainment::contain` and `cgroup.kill` is an atomic backstop — deleting the walk's own `SIGKILL` escalation passed all 19 `taken_over_tests` on a host that delegates a cgroup, so `the_walk_tier_alone_terminates_a_reparented_setsid_grandchild` now pins the tier every host has. The other two are in the engine: the `Unknown` guard was **one-directional**, so a _prior_ confident `Unknown` still beat every later level on confidence and the ladder would climb all the way, name the category at L1, L2 and L3 and still conclude `Unknown`; and the Linux progress sampler fed a socket **queue level** (`total_queue_bytes`) into `network_bytes`, a transferred-bytes counter the scorer reads as work done, so a few bytes in any socket of the tree scored past the threshold at which a diagnosis extends the deadline instead of concluding. That last one is why `test_monitor_runs_real_hang_diagnostic_engine_on_stuck_process` failed **6 runs of 6 on `origin/agents`** here and 2 in 3 after the ladder fixes, which no ladder change could have touched; Linux has no per-process counter of bytes transferred, so it now reports none, as macOS already did, and 10 consecutive runs pass. One failure in these suites is **not** this milestone's and is not fixed: `exec_policy::tests::test_removal_policy_table` expands `/` at run time and this host has the top-level mounts `/ah13p`, `/ah13t` and `/deployment-gpu-server-001`, so the removal is still denied but for "a mount point" rather than "a top-level path" — confirmed identical on `origin/agents` in a clean worktree. One residual is recorded rather than claimed away: across 41 runs of `test_monitor_runs_real_hang_diagnostic_engine_on_stuck_process` on this host during the review (10 isolated, 25 isolated with all 24 cores saturated, 6 whole-package) 40 pass, and the one failure concluded `Unknown` at 0% for `hang_busyloop_cpu` with L0 having read neither its state, syscall, wchan nor stdin type — a `/proc` read failing where it should not, rather than a classification being wrong — which did not reproduce in the 40 runs after it, 5 of them with L0's evidence instrumented, and is filed as `issues/2026-10-21-l0-intermittently-reads-nothing-from-proc-and-the-ladder-concludes-unknown.org`. The same test fails 6 runs of 6 on `origin/agents` here)

**Target Crates**: `ah-command-trace-server`, `ah-agents`, `ah-recorder`, `ah-cli`, `llm-api-proxy`

**Dependencies**: M5-M8, M10-M12, M22-M31

Integrate all standalone diagnostic, containment, and detector crates into live session execution.

### Deliverables

- [x] Add dependencies on diagnostic crates in `ah-command-trace-server`
- [x] Implement initial `AntiHaltingMonitor` wrapper over `OutputGuard`, `LoopDetector`, and `StallDetector`
- [x] Conclude a stall as a first-class monitor step and publish it as the class-1 `stall.concluded` notification: `AntiHaltingMonitor::conclude_stall` redacts and persists the `HangEvidenceBundle` under `evidence_dir` and emits `StallConcluded`; `AntiHaltingEvent::ladder_event` + `LadderEventForwarder` hand only ladder events to `ah_notification_routing::AntiHaltingChannel`, which publishes the conclusion (never an escalation step) with an `ah agent evidence show <bundle>` follow-up and retracts it when the command stops (Agent Notification Channel M7)
- [x] Replace `check_command_hang` output-activity stub in `crates/ah-command-trace-server/src/anti_halting/monitor.rs` with real `ah-hang-diag::HangDiagnosticEngine` L0–L3 escalation (`ah-proc-inspect`, stack similarity, network `sock_diag`, runtime probes, EWMA progress scoring, and redacted `HangEvidenceBundle`) — `AntiHaltingMonitor::check_hang_conditions` starts the engine (`crates/ah-hang-diag/src/engine/`) on its own thread at the deadline, relays its levels as escalation steps, extends the deadline of a progressing command and routes a stall through `conclude_stall`; `[anti_halting.diagnostics]` (`DiagnosticsConfig`) selects the level, budget, stack sampling, captures and artifact storage (Agent Notification Channel M10 phase 1)
- [x] Instantiate `AntiHaltingMonitor` and `StallIncident` inside `CommandTraceBridge` (`crates/ah-agents/src/command_trace_bridge.rs`) and `ah-rest-server/src/executor.rs`, emitting `SessionEvent::AntiHaltingResumeConfirmed` on confirmed recovery — `LiveAntiHalting` (`crates/ah-agents/src/command_trace_bridge/live_anti_halting.rs`) runs one monitor per live command (a shell invoked on a command string by the agent's runtime — every process the agent starts that is not a command string, whatever its shape: Gemini CLI's relaunch, npm Codex's native binary, Qwen's launcher child — never the agent itself, the launch wrappers Agent Harbor marks with `AH_AGENT_LAUNCHED_BY` (including every ACP launch), the agent's internal shells (Agent Harbor's own hooks, Claude Code's `AI_AGENT=…_harness` shells, hooks the agents mark, shell-environment snapshots and probes, a package runner's script such as an `npx`-launched MCP server), or a process inside a monitored tree; a command speaking JSON-RPC on its standard output or running `ah agent monitor` is released; bounded at 64 commands) on a shared engine, feeds it the shim's `CommandStart`/`CommandChunk`/`CommandEnd`/`FileWrite` (output through `OutputGuard`) and the agent's own file edits, publishes each conclusion through M7's `LadderEventForwarder`/`AntiHaltingChannel` to the session's queue, and confirms the incident on a qualifying recovery; `ah agent record` hosts it (the shim is never forced into an image that cannot load it — judged on macOS by the kernel's pointer-authentication decision, observed without ever blocking the process and shared with its forked children, `crates/exec-image-compat` — nor into Copilot CLI or Cursor CLI, for which the recorder warns that no stall will be detected; a `#!/usr/bin/env node` agent is started as `env` would start it — `node`, `argv[0]` `node` — so the shim reaches it, and only when that is exactly what would happen untraced; the ACP client relays its own bridge's notifications to the recorder's), and the REST executor, which launches tasks through `ah agent record --passthrough`, passes the recorder the session's queue (the task's org overriding operator overrides; a PostgreSQL-backed server has no agent notification queue and says so) (Agent Notification Channel M10 phase 2)
- [x] Implement proxy first-response `ah agent monitor` bootstrap in `crates/llm-api-proxy/` (M9 of `2026-09-26-Agent-Notification-Channel.milestones.org`): `crates/llm-api-proxy/src/monitor_bootstrap.rs`, wired into the transparent-capture MITM (`raw-tls-mitm-launch --monitor-bootstrap`) and the managed proxy (`/prepare-session` `monitor_bootstrap`), resolved by `ah agent start` from the version-pinned `NotificationCapability` stream tier (Claude Code `Monitor`, 2.1.140–2.1.300), with own-monitor presence (`MonitorPresence`, read in the organization the spec names), the fold of the synthesized turn out of upstream requests, and the synthesized-turn audit ledger; a `Monitor` deferred behind tool search is bootstrapped from the version-pinned contract, only the session's own top-level conversation (pinned with `--session-id`, no sub-agent marker) can fire it, its first main-loop request decides, and the launch allows exactly the bound command under Claude Code's Bash permission rules. The record's `acts_during_foreground_command` (false for Claude Code) is the capability `[anti_halting.process_timeouts] mode = "auto"` resolves against
- [x] Implement `[anti_halting.process_timeouts]` (`mode = "auto" | "monitor" | "auto_background"`, `initial_timeout`, `backoff_multiplier`, `max_notification_interval`) resolved against the third-party agent's version-pinned capability record — `ProcessTimeoutSettings` → `ProcessTimeouts` (`crates/ah-command-trace-server/src/anti_halting/process_timeouts.rs`; validated, the file layers then `AH_ANTI_HALTING_PROCESS_TIMEOUTS_*` then `ah agent record --process-timeouts-mode`), resolved per command by the live monitor (`ProcessTimeouts::resolve`) against the capability record of the agent and version the command reports (Claude Code's `AI_AGENT` tag) or the recorded agent's, and against whether the agent reported it left the command running in the background (`AgentBackgroundLaunches`), and recorded on each conclusion as its `StallDelivery` (Agent Notification Channel M11 phase 1)
- [x] Wire `monitor` process-timeout delivery (periodic Class 1 notifications with exponential backoff on `ah agent monitor`) — each reminder a re-diagnosis published as `process.timeout`, replacing the standing entry (`AgentEventQueue::supersede`: one line per reminder for a live reader, only the latest for a late one), retracted at the command's end (Agent Notification Channel M11 phase 1)
- [x] Wire `auto_background` delivery (`ah-background-proc` detaching hung foreground commands with synthetic exit code `130` and `[AH-ANTI-HALT]` tool output) — Agent Notification Channel M11 phase 2. **Phase 2a:** `in_band_takeover_fallback` is replaced by `LiveCommands::deliver_in_band`, which asks the manager first (`ensure_can_take_over`), renders the `[AH-ANTI-HALT]` block (synthetic exit 130), drives a `CommandTakeover` transport, adopts the surviving tree and terminates it at session end, degrading to `monitor` queue delivery without one. **Phase 2b: the transport, `crates/ah-command-relay`.** Because a running process's descriptors cannot be moved from outside it and an exec'd process cannot change session, the takeover is prepared at spawn time: the recorder exports `AH_ANTI_HALT_TAKEOVER` + `AH_COMMAND_RELAY` into the agent's environment and the command-trace shim rewrites every **command** the agent spawns (the live monitor's own selection, shared as `ah_command_trace_proto::command_selection`) into `ah-command-relay --exec <program> -- <argv…>`. The relay is the agent's direct child; its **keeper** runs the command in a session of its own on descriptors of its own (PTY for PTY with termios and size copied, pipe for pipe, socket pair for socket, one object kept one object, a regular file becoming a pipe) — the differences that remain are documented in the spec: that file-to-pipe change, the command's parent being the keeper (`getppid`/`$PPID`/`ps` ancestry), and the pid the agent's spawn returns being the relay's and relays them to the agent's. At a takeover the keeper hands the command's I/O to the recorder over `SCM_RIGHTS`, leaves the harness's session and group, closes every copy of the agent's descriptors, and the relay writes the block and exits **normally** with 130. Everything else is unchanged (exit codes and signal deaths mirrored, signals forwarded, the inherited signal mask and ignored dispositions restored — captured in a global constructor, before the Rust runtime sets `SIGPIPE` to `SIG_IGN`, so pipelines like `… | head` behave exactly as they do without the relay — and the harness kill paths still reaching the command); a command the agent backgrounded or a Claude Code `Monitor`-tool command is never interposed on; ownership is reserved **before** the agent's call is released, so no command can be detached and left unowned; and any failure leaves the command relayed and degrades to the queue. Cost ≈3–5 ms per command (Apple M4; release — what `ah` ships — and debug indistinguishable), and interposition is on by default for the five verified harnesses. The harness contract it meets is recorded in `specs/Agent-Anti-Halting.md` § "Interactive Process Background Management" → "Implementation"
- [x] Attach `ah-proc-contain` handles to `BackgroundProcess` and terminate all taken-over processes on session end — done (M11 phase 2a): `BackgroundProcessManager::take_over` attaches a `TreeContainment` (macOS `ProcessTreeContainedProcess`; Linux `walk`) over the whole tree; `cleanup_expired()` (wall-clock deadline, the live monitor's tick as watchdog) / `terminate_all()` / `kill_taken_over()` / `remove()` / `Drop` run the `SIGSTOP`→`SIGTERM`→`SIGKILL` sequence (reaching `setsid()` grandchildren), the live monitor calls `terminate_all()` at session end, and `[anti_halting.interactive_background]` is honoured. **Crash-recovery process leases** landed with M11 phase 3: `LeaseJournal` writes `<state base>/run/leases/<session_id>.json` atomically from session start — the owning `(pid, start_time)`, the `boot_id` it was recorded in, the Linux `cgroup_paths` (recorded from `TreeContainment::cgroup_dir` at takeover; no tier creates one until M13's cgroup v2 tier), and every taken-over root and remembered member, refreshed on the monitor's tick — and releases it, and the `<session_id>.lock` beside it, only once `terminate_all()` has proven the trees dead. `reap_orphaned_leases()` runs at `ah` startup (250 ms), at session initialization (5 s) and so at daemon startup, and for a lease whose owner **provably** names no live process it kills and removes its cgroups (`cgroup.kill`; execution against a real cgroup v2 mount is M13's, the kill-and-remove and the recording are tested on any platform), terminates each identity-pinned seed's tree — frozen and remembered **before** anything is asked to exit, so the stopped `setsid()` grandchild a dead parent orphaned out of the PPID walk is still reached — and sweeps processes reparented to pid 1 whose **kernel** environment carries that session's `AH_SESSION_ID` (`ah_proc_inspect::process_env_var`: `KERN_PROCARGS2` on macOS, `/proc/<pid>/environ` on Linux, one named variable only, never logged). The budget is a **wall-clock** bound, not a start-work one — every wait inside the sweep is clamped to what is left of it while the signal sequence still runs through to `SIGKILL`, so a clamped reap leaves a dying tree rather than a frozen one and an unproven tree keeps its lease for the next sweep: an `ah` invocation after a crash measured 169 ms against an asserted ceiling of `STARTUP_REAP_BUDGET + REAP_BUDGET_OVERRUN` (250 ms + 750 ms), where the first cut of phase 3 cost ~1.0–1.1 s. It never signals a recycled pid, never another session's or user's process, never a process the sweep itself descends from (an `ah` the orphaned agent runs must not kill its own parent; the lease is kept for an `ah` outside that chain), and never races a second `ah` (per-lease `flock`). Every liveness decision **fails closed**: `Probe::Hidden`/`Probe::Unknown` is never taken for an exit — resolved further with `kill(pid, 0)`, whose `ESRCH`/`EPERM` still prove the recorded process gone — so a transient read failure cannot make a live session's owner read as dead, and a pid that cannot be identified is never signalled; a lease whose owner stays unreadable is kept, counted (`ReapReport::owners_unreadable`) and logged at `WARN` naming the file a human deletes. Leases do not outlive a boot: each records `boot_id` (`/proc/sys/kernel/random/boot_id`; `None` on macOS, whose start times are absolute µs) and one from another boot is deleted unread, since a boot-relative Linux `start_time` could otherwise match a recycled pid; the recorder now exports `AH_SESSION_ID` into everything it launches whatever launched the recording, and `AH_PROCESS_COOKIE` is deliberately not implemented (`specs/Agent-Anti-Halting.md` says why)
- [x] Expose `ah-background-proc` CLI subcommands (`ah agent pty-snapshot`, `ah agent send-keys`, `ah agent kill`, `ah agent list-background`) in `crates/ah-cli/src/agent/` — Agent Notification Channel M11 phase 3, `crates/ah-cli/src/agent/background.rs`. Each is a one-shot request to the **recorder's** control endpoint (`ah_background_proc::control`: a socket at `<state base>/run/background/<session_id>.sock` in a `0700` directory under the same state root as the leases, bound by the live monitor and removed with it; a request carries only a protocol version and one operation, `deny_unknown_fields` refuses any key that would name a session, a pid, a database or a path, the server checks its peer's uid and the client refuses a socket whose directory is not a private one of its own), because the taken-over process lives in the recorder's memory. The session resolves from `--session`, else `AH_SESSION_ID`, else the one recorder on the host that holds the id; the id is the one the `[AH-ANTI-HALT]` block printed (the manager adopts the tree under it) or any unique prefix, an ambiguous prefix being refused. The block now also names `ah agent list-background`, and a taken-over command's reminders name all four in their `follow_up`. Documented in `specs/CLI/server.md`, pinned by `cli_doc_flag_parity`
- [x] Wire `ah_recorder::non_interactive` environment defaults and `get_command_auto_flags` into `ah-recorder` command spawning — Agent Notification Channel M12. `NON_INTERACTIVE_ENV` (the table `specs/Agent-Anti-Halting.md` § "Proactive Non-Interactive Defaults" writes: `CI`, `PAGER`, `TERM`, `EDITOR`, `VISUAL`, `GIT_TERMINAL_PROMPT=0`, `GIT_SSH_COMMAND`, `DEBIAN_FRONTEND=noninteractive`, `NPM_CONFIG_YES=true`, `YARN_ENABLE_IMMUTABLE_INSTALLS`, `PIP_NO_INPUT=1`, `POETRY_NO_INTERACTION`, `CARGO_TERM_COLOR`, `AWS_PAGER`, `AZURE_CORE_NO_COLOR`) is applied where the recorder builds the launch — `PtyRecorder::build_pty_command`, and the passthrough recorder's piped and remote spawn paths — so every command the agent then runs inherits it, which is where the prompts that hang an agent appear. The signal is the **launch**, not the TTY: `recorded_session_is_non_interactive` reads the launcher's `--non-interactive` (carried to the recorder as a new hidden `ah agent record --non-interactive`, set from `CommonAgentFlags::non_interactive`) or a CI variable in the recorder's own environment, and deliberately not `is_non_interactive`'s stdin-TTY clause, because a recorder started by the daemon never has a terminal on its standard input whether a person is driving the session or not — `TERM=dumb` and `CI=1` in front of an agent drawing its TUI for a human would be a regression, not a safeguard; `--headless` is a different question and does not imply it. A value the operator set (for this recording, or in the recorder's own environment) is never overridden. Auto-flags are a strict subset of `get_command_auto_flags`: only `PROMPT_SUPPRESSING_FLAGS`, whose whole effect is to stop a command asking a question, and only when the command does not already carry them — `git clean -f`, `helm --wait`, `pipenv --skip-lock` and `--progress` change what a command **does** and are never appended. The allowlist is per program, because `--yes` makes `npm init` accept its prompts and makes `az group delete` go through with the deletion; `yarn --non-interactive` (removed in Yarn 2), `az --yes`, `gcloud --quiet` and `jest --ci` are withheld for that reason, and the flags are inserted **before** a `--` terminator, since a word after `--` belongs to the command the tool runs. A launch sent to another host asks "already set" of the request rather than of the local environment. Everything added is logged once at `info`

### Key Source Files

- `crates/ah-command-trace-server/src/anti_halting/mod.rs`
- `crates/ah-command-trace-server/src/anti_halting/monitor.rs`
- `crates/ah-command-trace-server/src/anti_halting/events.rs`
- `crates/ah-agents/src/command_trace_bridge.rs`
- `crates/ah-background-proc/src/manager.rs`
- `crates/ah-background-proc/src/lease.rs`
- `crates/ah-background-proc/src/control.rs`
- `crates/ah-recorder/src/non_interactive.rs`
- `crates/ah-cli/src/agent/mod.rs`
- `crates/ah-cli/src/agent/background.rs`
- `crates/llm-api-proxy/src/proxy.rs`

### Verification

- [x] `cargo test -p ah-command-trace-server test_monitor_runs_real_hang_diagnostic_engine_on_stuck_process` — Real `HangDiagnosticEngine` L0–L3 diagnosis triggered (on macOS: `hang_stdin_block` `Interactive` ≥ 0.9, `hang_deadlock` ≥ 0.85, `hang_busyloop_cpu` ≥ 0.9, one conclusion, the persisted bundle redacted of argv/env/output secrets; the Linux run is M13's)
- [x] `cargo test -p ah-notification-routing --test agent_session_anti_halting` — the real monitor's conclusion reaches the session queue as one `stall.concluded` referencing its persisted bundle, and no escalation step publishes (Agent Notification Channel M7)
- [x] `cargo test -p llm-api-proxy --test monitor_bootstrap` — the proxy answers a capable agent's first request with the synthesized `ah agent monitor` launch turn (SSE and JSON) without contacting the upstream, forwards request #2 folded, skips unverified / non-streaming agents, fires at most once, leaves side requests alone, respects an attached monitor, and records the turn in the audit ledger, bootstraps a deferred `Monitor`, never a sub-agent's or another conversation's request, and reads presence in each session's own organization; `cargo test -p ah-cli --test monitor_bootstrap_harness` — a harness running the synthesized call starts the real `ah agent monitor`, which delivers queued events, and the real dev-shell-pinned claude-code binary runs the synthesized call with no permission prompt (tool search on and off), and the real `ah agent start --agent claude` hands the stand-in agent (`--session-id`, the one exact allow rule in `--settings`) and the proxy in its path (capture wrapper `--monitor-bootstrap`, managed `/prepare-session`) the same bootstrap — none for an unverified version or a launch with no proxy (Agent Notification Channel M9)
- [x] `cargo test -p ah-agents test_command_trace_bridge_drives_monitor_and_emits_resume_confirmed` — Live bridge drives monitor and emits `AntiHaltingResumeConfirmed` (with `test_live_monitor_conclusion_reaches_the_session_queue`, read back by a real `ah agent monitor`, and `cargo test -p ah-cli --test live_anti_halting_record` through the real `ah agent record` — interactive, `--passthrough`, the REST executor's `ah agent start --no-record` + stdin-prompt-wrapper launch shape, real `/bin/bash -c` and `/bin/zsh -c` commands, shells that do not load the shim, a self-relaunching agent, an npm-wrapped native agent behind `#!/usr/bin/env node` (both recorders, its argument vector as an untraced `env` start gives it), an agent started through `npx`, and ACP agents through `ah acp client` with a task-manager socket (the client's own bridge, and the REST direct shape), each concluded and then confirmed by its exit-0 end; a run failed mid-flight leaves none of the processes it started running — `test_a_run_that_fails_mid_flight_leaves_no_process_behind`, every live test's process tree torn down by `ah-test-process-tree`, `cargo test -p ah-test-process-tree`; Agent Notification Channel M10)
- [x] `cargo test -p ah-command-trace-server test_process_timeout_monitor_emits_exponential_backoff_notifications` — Periodic exponential backoff on `ah agent monitor` (fake time: reminders 1, 2, 4, 8, 16 then 30 minutes apart, none early, each replacing the last, one line each for a live reader, only the latest for a late reader or a hook's first drain, the kill retracting it; with `test_process_timeouts_resolve_the_delivery_and_monitor_publishes`, `cargo test -p ah-agents test_live_monitor_resolves_each_commands_delivery_and_reminds` and, through the real `ah agent record` and two real `ah agent monitor` streams, `cargo test -p ah-cli --test live_anti_halting_record test_a_stalled_commands_reminders_back_off_on_a_live_monitor_until_it_is_killed`; Agent Notification Channel M11 phase 1)
- [x] `cargo test -p ah-background-proc test_session_end_terminates_all_taken_over_background_processes` — Session-end teardown of taken-over process trees (real `perl` tree with a `setsid`, `SIGTERM`-ignoring grandchild, terminated via `ah-proc-contain` at `cleanup_expired()`, `terminate_all()` and `Drop`); with `cargo test -p ah-agents test_in_band_takeover` and `test_a_taken_over_tree_is_auto_terminated_by_the_monitors_tick` (the live monitor's seam, pre-flight, watchdog and session-end teardown over real trees) and `cargo test -p ah-command-trace-server test_auto_background_block_and_containment_without_a_transport` (Agent Notification Channel M11 phase 2a)
- [x] `cargo test -p ah-agents test_process_timeouts_mode_selects_monitor_vs_auto_background` — the same real command, blocked on its input under a real `ah-command-relay`, run twice: under `monitor` one class-1 conclusion reaches the queue and the agent's call is still waiting; under `auto_background` the waiting parent is released with exit 130 and the `[AH-ANTI-HALT]` block while the command keeps running, taken over, and session end terminates it. (At `ah-agents`, not `ah-command-trace-server`: the transport sits above that crate.) With `cargo test -p ah-command-relay` (the relay's own transparency, harness-kill and takeover tests, and the per-command overhead measurement) and `cargo test -p ah-cli --test live_anti_halting_record is_released_by_the_takeover` + `test_a_relayed_sessions_ordinary_commands_are_unchanged` — the whole path through the real recorder, shim and relay against stand-in harnesses replicating Claude Code's Bash tool, Codex's unified exec, Gemini CLI's child_process path and opencode's shell tool (Agent Notification Channel M11 phase 2b)
- [x] `cargo test -p ah-background-proc test_crash_recovery_reaps_orphaned_taken_over_processes` — a simulated `SIGKILL`ed owner's lease, a real taken-over `perl` tree with a `setsid`, `SIGTERM`-ignoring leaf, and a double-forked descendant reparented to pid 1 tagged with `AH_SESSION_ID`: both reaped (seeds and OS environment sweep), the lease removed, and neither a live process whose pid a seed records with a different start time nor another session's tagged orphan touched; with `test_concurrent_sweeps_reap_a_lease_once`, `test_a_live_owners_lease_and_processes_are_left_alone`, `test_the_lease_records_a_taken_over_tree_until_it_is_proven_dead`, `test_the_block_s_command_id_resolves_in_the_manager` and the `KERN_PROCARGS2` / `/proc/<pid>/environ` readers' own tests (Agent Notification Channel M11 phase 3; the Linux cgroup/procfs run is M13's)
- [x] `cargo test -p ah-cli --test background_proc_cli` — `list-background`, `pty-snapshot`, `send-keys … --enter` and `kill` against a command a real `ah agent record` + shim + `ah-command-relay` really took over: the block's id is the id they take, the snapshot shows the prompt printed before the takeover, the keys reach the command's standard input and it answers, `kill` ends the tree, and a nonexistent or foreign id is refused without touching anything; with `the_block_and_the_follow_up_name_commands_this_binary_accepts` (Agent Notification Channel M11 phase 3)
- [x] `cargo test -p ah-recorder test_recorder_applies_non_interactive_env_and_auto_flags` — the real launch the recorder builds (`PtyRecorder::build_pty_command`): every variable of `NON_INTERACTIVE_ENV` is the operator's where there is one and the default otherwise, and `npm install lodash` is launched as `npm install lodash --yes`. With `an_interactive_session_gets_no_non_interactive_defaults` (the same real launch with the flag off invents nothing), `the_operator_s_own_value_is_never_overridden`, `an_interactive_launch_adds_nothing_at_all` and `only_prompt_suppressing_flags_are_appended_to_the_agents_command` (`git clean` never gets `-f`), each asserted against the catalogue still offering the flag (Agent Notification Channel M12)
- [x] Integration: Full pipeline from timeout to `ah agent monitor` / `[AH-ANTI-HALT]` feedback — `cargo test -p acp-client-runs-scenario --test stuck_command_scenarios` runs each of the ten M33 scenarios' own `stuck-binaries` program through a real `ah agent record --headless --passthrough` session with the real shim and the session's live monitor, reading the conclusion off the session's real notification queue; `cargo test -p agent-matrix-stuck-commands` runs the same programs as tool calls of stand-in harnesses replicating Claude Code's Bash tool and Codex's unified exec and asserts the `[AH-ANTI-HALT]` block the model would have been shown. With `cargo test -p ah-cli --test live_anti_halting_record` (the `ah agent monitor` streams: the backoff reminders, and M12's loop line and its retraction) (Agent Notification Channel M12)

---

## Milestone 33: Stuck Command Scenarios

**Status**: Completed on macOS (`m4`); the Linux run is Agent Notification Channel M13's. The scenarios, the stuck binaries and the structural validation were built earlier; Agent Notification Channel M12 made them **run**: each scenario's own program is driven through a real `ah agent record --headless --passthrough` session with the real command-trace shim, the session's live `AntiHaltingMonitor` and the real class-1 producer, and the assertions are about what the monitor concluded and persisted rather than about what the YAML says it should (`tests/anti-halting-recorded-harness`, shared with the agent-matrix suite). Six of the eight classifications are asserted on this host, measured: `Interactive` at 0.90 (×3), `DeadlockOrContention` at 0.90, `BusyLoop` at 0.99 and `Network` at 0.90 (from the libproc socket evidence L3 collects). `FileIO` and `ResourceWait` are **gated with the reason recorded in the catalogue** (`StuckScenario::classification_gate`): a FIFO read and a condition-variable wait are not distinguishable from an interactive read in macOS's Mach thread state — measured `Interactive` at 0.70, and not even stably so (`stuck_resource` was `DeadlockOrContention` at 0.60 in one run) — so there is not even a wrong answer worth pinning. It is a gate, not a skip: those two scenarios still run end to end, their conclusion and evidence bundle are still asserted, and only the category is logged rather than required. Agent Notification Channel M13 ran the same suites on Linux (`gpu-server-001`): all 14 pass there and **seven** of the eight classifications are asserted, `FileIO` among them at 0.95 once the wchan map learned `wait_for_partner`. `ResourceWait` is the one that is not, and its gate is no longer about macOS: a condition-variable wait is a futex wait, a futex says contention and never which resource, and Linux reads `stuck_resource` as `DeadlockOrContention` 0.95 — the true reading of that program. Requiring the category needs a fixture that parks on something the kernel names as a resource, which is a change here rather than in the engine

**Target Location**: `tests/scenarios/stuck-commands/`

**Dependencies**: M32

Create comprehensive end-to-end scenarios that test the anti-halting system with real third-party agents.

### Architecture Overview

These tests verify the complete anti-halting flow using the existing E2E test infrastructure
(see `tests/e2e-tests/acp-client-runs-scenario/E2E-Test-Design.md`). The key architectural points:

1. **Real Agent Execution**: Tests run actual agent software (Claude Code, Codex, etc.) — not mocks.
   The agent executes in a real terminal environment with our command tracing shim.

2. **Feedback Injection via PTY**: When anti-halting intervenes, it injects synthetic output
   into the PTY stream managed by the command tracing shim. The agent sees `[AH-ANTI-HALT]`
   messages as if they were printed by the command itself. This is described in the spec at
   `specs/Agent-Anti-Halting.md` lines 1001-1050 (Interactive Background Management)
   and lines 1229-1265 (Mitigation Actions — synthetic error output format).

3. **LLM API Proxy Role**: The proxy only mocks the LLM provider — it provides scripted
   responses to the agent's messages. When the agent includes anti-halting feedback in its
   conversation (because it observed it in terminal output), the proxy returns a scripted
   response that tests whether the agent handles recovery correctly.

4. **Flow**:
   ```
   Scenario YAML → Agent executes hanging command → Anti-halting detects hang
   → Terminates process → Injects [AH-ANTI-HALT] into PTY output
   → Agent sees feedback in terminal → Agent sends message to LLM with feedback context
   → LLM API Proxy returns scripted response → Agent takes recovery action
   → Test verifies: detection, feedback visibility, agent recovery
   ```

### Deliverables

- [x] `interactive_stdin.yaml` — Process waiting for stdin
- [x] `interactive_password.yaml` — Password prompt
- [x] `interactive_npm_init.yaml` — npm init without -y
- [x] `deadlock_mutex.yaml` — Deadlocked threads
- [x] `network_timeout.yaml` — Non-routable IP
- [ ] `network_dns.yaml` — DNS hang — not written: a DNS hang needs a resolver that never answers, which a test cannot arrange without either a network namespace (Linux) or changing the host's resolver configuration. `network_timeout.yaml` (a connect to a non-routable address) covers the `Network` category. M13's Linux run confirmed the namespaces are there — unprivileged user and network namespaces work on `gpu-server-001` — but not the seam: the scenario's program would have to be launched inside a mount _and_ network namespace (an `/etc/resolv.conf` that answers nothing bind-mounted into it), and `tests/anti-halting-recorded-harness`, which every stuck-command suite now goes through, has no way to launch a scenario in one. That is a change to this milestone's harness, not to the diagnostic engine M13 verified
- [x] `busyloop.yaml` — Infinite loop
- [x] `file_io_hang.yaml` — FIFO with no writer
- [x] `resource_exhaustion.yaml` — Limit hit
- [x] `output_flood.yaml` — find / equivalent
- [x] `agent_loop.yaml` — Repeated failing command
- [x] Test binaries in `tests/stuck-binaries/` (built with the rest by `just build-rust-test-binaries`, so a missing fixture fails the suites rather than making them skip)

### Key Source Files

- `tests/scenarios/stuck-commands/*.yaml`
- `tests/stuck-binaries/src/*.rs`
- `specs/Agent-Anti-Halting.md` — Full spec (lines 1001-1050, 1229-1265 for feedback format)
- `tests/e2e-tests/acp-client-runs-scenario/E2E-Test-Design.md` — E2E infrastructure design

### Verification

- [x] All scenarios parse correctly — `test_all_stuck_command_scenarios_valid`, and `every_scenario_file_has_a_live_runner` pins the scenario directory against the live runner's catalogue in both directions, and each entry's expected classification against the scenario file itself
- [x] `cargo build -p stuck-binaries` — Binaries compile (and are pre-built by `just build-rust-test-binaries`)
- [x] Each scenario produces expected classification — live, through the real recorder, shim and monitor: `cargo test -p acp-client-runs-scenario --test stuck_command_scenarios`. Six of the eight classifications are asserted on macOS — `Interactive` (×3, at 0.90), `DeadlockOrContention` (0.90), `BusyLoop` (0.99) and `Network` (0.90, from the libproc socket evidence L3 collects) — and **seven** on Linux, where M13 added `FileIO` (0.95, from the `wait_for_partner` wchan a blocked named-pipe `open(2)` parks in, which the Linux wchan map did not know) and measured `Interactive` 0.95/0.99/1.00, `DeadlockOrContention` 0.95, `BusyLoop` 0.50 (L2's kernel stacks need `CAP_SYS_ADMIN`) and `Network` 0.90 from `sock_diag`. `ResourceWait` stays gated with the reason recorded in the catalogue (`StuckScenario::classification_gate`), now on **every** platform rather than on macOS: a condition-variable wait is a futex wait and a futex says contention, never which resource. `agent_loop` is the loop detector's (one `loop.detected`, no stall) and `output_flood` the output guard's (no conclusion: a command producing output is progressing and its deadline is extended)
- [x] Each scenario produces expected SSE events — the conclusion reaches the session's real notification queue as one `stall.concluded`, `trust: substrate`, pointing at the persisted bundle, retracted when the command ends
- [x] Each scenario's feedback matches expected content — the bundle's process tree describes that scenario's own program, and the `[AH-ANTI-HALT]` block the agent is shown carries its classification line
- [x] Agent actually receives `[AH-ANTI-HALT]` messages in terminal output — `cargo test -p agent-matrix-stuck-commands`: the real `auto_background` takeover returns the block in the tool result of a stand-in harness replicating Claude Code's Bash tool and Codex's unified exec, with exit 130 and the `ah agent pty-snapshot|send-keys|kill` commands
- [ ] Agent's LLM request includes the feedback context — M34/M35's, with a real agent and a scripted LLM proxy: the tool result carrying the block is asserted here, and that the agent then puts it in its next request is the third-party matrix's claim, not this one's

---

## Milestone 34: Third-Party Agent Matrix — Claude Code

**Status**: Not Started

**Target Location**: `tests/agent-matrix/stuck-commands/`

**Dependencies**: M33

Test anti-halting integration with Claude Code using the scenarios from M33.

### Architecture

Claude Code runs as a real process in a terminal environment managed by our command tracing shim.
When a command hangs and anti-halting intervenes:

1. The command tracing shim injects `[AH-ANTI-HALT]` feedback into the PTY output
2. Claude Code observes this feedback as terminal output
3. Claude Code includes this feedback when sending its next message to the LLM
4. The LLM API Proxy (configured via scenario YAML) returns a scripted response
5. We verify that Claude Code takes appropriate recovery action based on the feedback

The LLM API Proxy is configured to expect Claude Code's specific API format (Anthropic API)
and provide scripted responses that guide Claude Code through recovery.

### Deliverables

- [ ] Configure Claude Code with LLM API Proxy (Anthropic API format)
- [ ] Run all stuck-command scenarios from M33
- [ ] Verify Claude Code observes `[AH-ANTI-HALT]` messages in terminal
- [ ] Verify follow-up requests to LLM include diagnostic info from feedback
- [ ] Document any Claude Code-specific behavior differences

### Key Source Files

- `tests/e2e-tests/acp-client-runs-scenario/agent-requests/claude-code/` — Claude Code API format
- `specs/Agent-Anti-Halting.md` — Feedback format specification

### Verification

- [ ] `interactive_stdin` — Recovery triggered after feedback injection
- [ ] `network_timeout` — Diagnostic shown in Claude Code's context
- [ ] `busyloop` — Terminated with feedback, Claude Code acknowledges
- [ ] Retry behavior correct after intervention
- [ ] No infinite loops after anti-halting (agent doesn't re-run same failing command)

---

## Milestone 35: Third-Party Agent Matrix — Codex

**Status**: Not Started

**Target Location**: `tests/agent-matrix/stuck-commands/`

**Dependencies**: M33

Test anti-halting integration with Codex using the scenarios from M33.

### Architecture

Same architecture as M34 (Claude Code), but with OpenAI's Codex agent:

1. Codex runs as a real process in a terminal environment managed by our command tracing shim
2. When a command hangs, anti-halting injects `[AH-ANTI-HALT]` feedback into PTY output
3. Codex observes this feedback as terminal output
4. Codex includes this feedback when sending its next message to the LLM
5. The LLM API Proxy returns a scripted response (OpenAI API format)
6. We verify Codex takes appropriate recovery action

The LLM API Proxy is configured to expect Codex's specific API format (OpenAI API)
and provide scripted responses that guide Codex through recovery.

### Deliverables

- [ ] Configure Codex with LLM API Proxy (OpenAI API format)
- [ ] Run all stuck-command scenarios from M33
- [ ] Verify Codex observes `[AH-ANTI-HALT]` messages in terminal
- [ ] Verify follow-up requests to LLM include diagnostic info from feedback
- [ ] Document any Codex-specific behavior differences

### Key Source Files

- `tests/e2e-tests/acp-client-runs-scenario/agent-requests/codex/` — Codex API format
- `specs/Agent-Anti-Halting.md` — Feedback format specification

### Verification

- [ ] `interactive_stdin` — Recovery triggered after feedback injection
- [ ] `network_timeout` — Diagnostic shown in Codex's context
- [ ] `busyloop` — Terminated with feedback, Codex acknowledges
- [ ] Retry behavior correct after intervention

---

## Milestone 36: LLM API Proxy Diagnostic Verification

**Status**: Not Started

**Target Crate**: `crates/llm-api-proxy`

**Dependencies**: M32

Verify the LLM API Proxy correctly handles requests from agents that include anti-halting feedback.

### Clarification: What the Proxy Does vs. Doesn't Do

**Important**: The LLM API Proxy does NOT inject anti-halting feedback. Feedback injection happens
via the PTY/command tracing shim (see M33). The proxy's role is:

1. **Receive requests** from agents that include `[AH-ANTI-HALT]` messages in their conversation
   (agents include these because they observed them in terminal output)
2. **Inspect and validate** that the feedback content is correctly formatted
3. **Provide scripted responses** that test agent recovery behavior
4. **Assert correctness** of the feedback structure in the agent's request

This milestone adds scenario-based assertions to verify that when an agent observes anti-halting
feedback in its terminal, it correctly includes that feedback in its subsequent LLM API request.

### Deliverables

- [ ] Scenario support for anti-halting assertions (assert agent request contains feedback)
- [ ] Request inspection for diagnostic content in agent's conversation
- [ ] Verify `[AH-ANTI-HALT]` messages appear in agent's request
- [ ] Verify `HangEvidenceBundle` summary appears in agent's request
- [ ] Verify `recommended_agent_actions` appear in agent's request
- [ ] Verify redaction applied to any secrets in feedback
- [ ] Tests for each classification category

### Key Source Files

- `crates/llm-api-proxy/src/scenarios/anti_halting.rs` — Scenario assertions for anti-halting content
- `crates/llm-api-proxy/tests/anti_halting_assertions.rs` — Tests verifying feedback in requests
- `specs/Agent-Anti-Halting.md` — Feedback format (lines 1001-1050, 1229-1265)

### Verification

- [ ] `test_request_contains_interactive_feedback` — Agent request includes interactive classification
- [ ] `test_request_contains_network_feedback` — Agent request includes network classification
- [ ] `test_request_contains_busyloop_feedback` — Agent request includes busyloop classification
- [ ] `test_feedback_secrets_redacted` — Secrets in feedback are redacted before reaching LLM
- [ ] `test_feedback_includes_actions` — Recommended actions present in feedback
- [ ] Integration: Full pipeline — hang → feedback injection → agent request with feedback

---

## Milestone 37: v1 Acceptance Validation

**Status**: Not Started

**Target Location**: `tests/anti-halting-v1-acceptance/`

**Dependencies**: M31-M36

Final gate milestone. v1 is NOT safe to enable by default until all acceptance criteria pass.
This milestone validates the complete anti-halting system against the acceptance checklist from
the design spec.

### Architecture Summary

This milestone brings together all components:

1. **Core Detection** (M0-M21): Process inspection, hang classification, diagnostic escalation
2. **Feedback Generation** (M22-M32): Evidence bundles, agent-readable feedback with `[AH-ANTI-HALT]` prefix
3. **PTY Injection**: Feedback is injected into terminal output via command tracing shim
4. **Agent Observation**: Real agents see feedback in terminal, include it in LLM requests
5. **LLM API Proxy**: Provides scripted responses, validates feedback presence in requests

The E2E test architecture runs real third-party agents (not mocks) with only the LLM provider
being simulated. See `tests/e2e-tests/acp-client-runs-scenario/E2E-Test-Design.md` for details.

### Reference Files

- `specs/Agent-Anti-Halting.md` — Full specification
  - Lines 1001-1050: Interactive Background Management with `[AH-ANTI-HALT]` messages
  - Lines 1229-1265: Mitigation Actions — synthetic error output format
  - Line 1265: "Inject feedback into agent context via the session's input mechanism"
- `tests/e2e-tests/acp-client-runs-scenario/E2E-Test-Design.md` — E2E infrastructure design

### Deliverables

- [ ] Acceptance test suite covering all checklist items
- [ ] CI integration for acceptance gate
- [ ] Documentation for enabling v1 in production

### v1 Acceptance Checklist (from Design Spec)

#### Core Detection

- [ ] All test fixtures in M31 pass with required confidence levels
- [ ] False positive rate < 5% on 100-command benchmark suite
- [ ] False negative rate < 10% on known-hang fixture suite

#### Platform Parity

- [ ] Linux: All Tier 1 signals working with `perf_event_paranoid ≤ 2`
- [ ] Linux: Graceful degradation tested with `perf_event_paranoid = 4`
- [ ] macOS: Tier 2 mode working without debugger entitlement
- [ ] Windows: Job Object containment working in nested job scenarios (CI)

#### Safety Invariants

- [ ] No panics in 1000-iteration stress test
- [ ] All bounded loops have wall-clock deadlines verified by timeout injection tests
- [ ] Evidence collection timeout does not block mitigation (verified by slow-evidence test)

#### Integration

- [ ] Sequence numbering for output chunks implemented (if depending on Command Tracing)
- [ ] Secret redaction applied to all diagnostic output (verified by secret-leak test)
- [ ] Positive completion signal required (implicit idle alone does not mark complete)

#### Third-Party Agent Compatibility

- [ ] Claude Code: interactive prompt detected and backgrounded correctly
- [ ] Codex: long-running command timeout extended with progress
- [ ] Both agents: diagnostic feedback appears in context and influences retry behavior

### Key Source Files

- `tests/anti-halting-v1-acceptance/main.rs`
- `tests/anti-halting-v1-acceptance/core_detection.rs`
- `tests/anti-halting-v1-acceptance/platform_parity.rs`
- `tests/anti-halting-v1-acceptance/safety_invariants.rs`
- `tests/anti-halting-v1-acceptance/integration.rs`
- `tests/anti-halting-v1-acceptance/agent_compat.rs`

### Verification

```bash
# Run full acceptance suite (requires all platforms)
just test-anti-halting-v1-acceptance

# Run platform-specific subset
cargo test -p anti-halting-v1-acceptance --features linux
cargo test -p anti-halting-v1-acceptance --features macos
cargo test -p anti-halting-v1-acceptance --features windows
```

### Acceptance Gate

v1 is considered production-ready when:

1. All tests in this milestone pass on CI
2. No regressions in the agent matrix tests (M34, M35)
3. Human review of false positive/negative rates confirms acceptable quality

---

## Configuration Reference

Full configuration from spec (see original file for complete TOML).

---

## References

### Platform API Documentation

**Linux**: [cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html), [pidfd_open](https://www.man7.org/linux/man-pages/man2/pidfd_open.2.html), [perf_event_open](https://www.man7.org/linux/man-pages/man2/perf_event_open.2.html), [sock_diag](https://www.man7.org/linux/man-pages/man7/sock_diag.7.html)

**Windows**: [Job Objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects), [Wait Chain Traversal](https://learn.microsoft.com/en-us/windows/win32/debug/wait-chain-traversal), [StackWalk64](https://learn.microsoft.com/en-us/windows/win32/api/dbghelp/nf-dbghelp-stackwalk64)

**macOS**: [task_threads](https://developer.apple.com/documentation/kernel/1537751-task_threads/), [proc_pidinfo](https://developer.apple.com/forums/thread/728731)

### Rust Crates

- [netlink-packet-sock-diag](https://github.com/rust-netlink/netlink-packet-sock-diag)
- [async-pidfd](https://github.com/async-pidfd/async-pidfd)
- [rustix](https://docs.rs/rustix)
- [libproc](https://crates.io/crates/libproc)

### Runtime Diagnostics

- [Python faulthandler](https://docs.python.org/3/library/faulthandler.html)
- [Node.js Diagnostic Report](https://nodejs.org/api/report.html)
- [Oracle jcmd](https://docs.oracle.com/en/java/javase/17/docs/specs/man/jcmd.html)

### Known Agent Issues

- [Claude Code: Hangs for non-terminating commands](https://github.com/anthropics/claude-code/issues/2183)
- [Claude Code: Timeout fix guide](https://github.com/anthropics/claude-code/issues/5615)


---

Archived milestone status record. See the [Org successor](../../../milestones/2026-10-23-Halt-Discovery.milestones.org) and the [migration inventory](README.md).
