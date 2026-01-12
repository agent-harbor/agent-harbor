# Stuck Commands Diagnostics — Implementation Status

## Overview

This specification tracks the implementation of anti-halting detection, diagnosis, and mitigation features for Agent Harbor as defined in [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md). The system detects when agent-launched commands get stuck (deadlocks, interactive prompts, infinite loops, network timeouts) and provides diagnostic feedback to enable recovery.

**Design Philosophy**: Build modular, testable libraries from the bottom up. Each layer is thoroughly verified before integration. OS-specific implementations are separate milestones enabling parallel development. Final validation uses real third-party agents (Claude Code, Codex, etc.) with scenarios that force stuck states.

**Related Specifications**:

- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) — Full feature specification
- [Command-Execution-Tracing.md](Command-Execution-Tracing.md) — Process tracing foundation
- [Scenario-Format.md](Scenario-Format.md) — Test scenario structure
- [3rd-Party-Agents/README.md](3rd-Party-Agents/README.md) — Agent integration details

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

| ID  | Milestone                                       | Platform       | Dependencies            |
| --- | ----------------------------------------------- | -------------- | ----------------------- |
| M0  | Process Inspection — Core Traits & Types        | Cross-platform | —                       |
| M1  | Process Inspection — Linux                      | Linux          | M0                      |
| M2  | Process Inspection — macOS                      | macOS          | M0                      |
| M3  | Process Inspection — Windows                    | Windows        | M0                      |
| M4  | Process Containment — Core Traits & Types       | Cross-platform | M0                      |
| M5  | Process Containment — Linux cgroups v2          | Linux          | M4                      |
| M6  | Process Containment — Linux pidfd               | Linux          | M4                      |
| M7  | Process Containment — Windows Job Objects       | Windows        | M4                      |
| M8  | Process Containment — macOS Process Groups      | macOS          | M4                      |
| M9  | Blocked-On-What Detection — Core Classification | Cross-platform | M1, M2, M3              |
| M10 | Blocked-On-What Detection — Linux L0/L1         | Linux          | M9                      |
| M11 | Blocked-On-What Detection — Windows WCT         | Windows        | M9                      |
| M12 | Blocked-On-What Detection — macOS               | macOS          | M9                      |
| M13 | Stack Sampling — Core & Similarity              | Cross-platform | M9                      |
| M14 | Stack Sampling — Linux perf_event               | Linux          | M13                     |
| M15 | Stack Sampling — Windows StackWalk64            | Windows        | M13                     |
| M16 | Stack Sampling — macOS (degraded)               | macOS          | M13                     |
| M17 | Network Hang Diagnosis — Core                   | Cross-platform | M9                      |
| M18 | Network Hang Diagnosis — Linux sock_diag        | Linux          | M17                     |
| M19 | Network Hang Diagnosis — Windows TCP tables     | Windows        | M17                     |
| M20 | Network Hang Diagnosis — macOS libproc          | macOS          | M17                     |
| M21 | Runtime-Aware Hang Probes                       | Cross-platform | M9                      |
| M22 | Evidence Bundle & Remediation Templates         | Cross-platform | M9-M20                  |
| M23 | Output Guard                                    | Cross-platform | —                       |
| M24 | Interactive Background Management               | Cross-platform | M9, M22                 |
| M25 | Progress-Aware Timeouts — Core Algorithm        | Cross-platform | M9                      |
| M26 | Progress-Aware Timeouts — Linux Signals         | Linux          | M25                     |
| M27 | Progress-Aware Timeouts — Windows Signals       | Windows        | M25                     |
| M28 | Progress-Aware Timeouts — macOS Signals         | macOS          | M25                     |
| M29 | Agent Loop Detector                             | Cross-platform | —                       |
| M30 | Agent Thinking Stall Detector                   | Cross-platform | —                       |
| M31 | Anti-Halting Monitor Integration                | Cross-platform | M5-M8, M10-M12, M22-M30 |
| M32 | Stuck Command Scenarios                         | Cross-platform | M31                     |
| M33 | Third-Party Agent Matrix — Claude Code          | Cross-platform | M32                     |
| M34 | Third-Party Agent Matrix — Codex                | Cross-platform | M32                     |
| M35 | LLM API Proxy Diagnostic Verification           | Cross-platform | M31                     |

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

**Status**: Not Started

**Target Crate**: `crates/ah-proc-inspect` (macOS module)

**Dependencies**: M0

Implement macOS-specific process inspection via libproc.

### Deliverables

- [ ] Implement `MacosProcessInspector` struct
- [ ] `proc_pidinfo(PROC_PIDTASKINFO)` for process stats
- [ ] `proc_pidinfo(PROC_PIDLISTFDS)` for FD enumeration
- [ ] `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)` for socket details
- [ ] `proc_pidinfo(PROC_PIDLISTTHREADS)` for thread enumeration
- [ ] `proc_name()` for executable name
- [ ] Process tree enumeration via parent PID traversal
- [ ] Graceful handling without debugger entitlement
- [ ] Add [libproc crate](https://crates.io/crates/libproc) or [proc_pidinfo crate](https://crates.io/crates/proc_pidinfo) dependency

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
- `crates/ah-proc-inspect/src/macos/libproc/task_info.rs`
- `crates/ah-proc-inspect/src/macos/libproc/fd_info.rs`
- `crates/ah-proc-inspect/src/macos/libproc/socket_info.rs`

### Verification

- [ ] `cargo test -p ah-proc-inspect --features macos` — All macOS tests pass
- [ ] `cargo test -p ah-proc-inspect test_macos_inspect_self` — Can inspect own process
- [ ] `cargo test -p ah-proc-inspect test_macos_task_info` — Reads CPU/memory stats
- [ ] `cargo test -p ah-proc-inspect test_macos_fd_enumeration` — Lists FDs
- [ ] `cargo test -p ah-proc-inspect test_macos_socket_inspection` — Gets socket addresses
- [ ] `cargo test -p ah-proc-inspect test_macos_process_tree` — Builds process tree
- [ ] `cargo test -p ah-proc-inspect test_macos_no_entitlement_graceful` — Works without debugger entitlement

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

## Milestone 8: Process Containment — macOS Process Groups

**Status**: Not Started

**Target Crate**: `crates/ah-proc-contain` (macOS module)

**Dependencies**: M4

Implement macOS process group-based containment (limited compared to cgroups/jobs).

### Deliverables

- [ ] Implement `ProcessGroupContainer` struct
- [ ] Always report `ContainmentTier::ProcessGroupOnly`
- [ ] Spawn in new process group via fork + `setpgid(0, 0)` in child
- [ ] Parent also calls `setpgid(child, child)` to handle race
- [ ] `killpg()` wrapper for group termination
- [ ] PID enumeration via `proc_listpids(PROC_PGRP_ONLY)`
- [ ] Document limitation: processes can escape via `setsid()`

### Implementation Notes

**Process group limitations**:

- No atomic kill — processes can escape via `setsid()`
- No freeze capability
- No cgroup-like resource accounting
- Best-effort containment only

**Spawn pattern**:

```rust
match unsafe { fork() } {
    Ok(ForkResult::Child) => {
        // Create new process group with child as leader
        setpgid(Pid::from_raw(0), Pid::from_raw(0))?;
        execvp(&argv[0], &argv)?;
    }
    Ok(ForkResult::Parent { child }) => {
        // Parent also sets pgid to handle race
        let _ = setpgid(child, child);
        Ok(child)
    }
    Err(e) => Err(e.into()),
}
```

### Key Source Files

- `crates/ah-proc-contain/src/macos/mod.rs`
- `crates/ah-proc-contain/src/macos/pgroup/mod.rs`
- `crates/ah-proc-contain/src/macos/pgroup/container.rs`
- `crates/ah-proc-contain/src/macos/pgroup/spawn.rs`
- `crates/ah-proc-contain/src/macos/pgroup/enumerate.rs`

### Verification

- [ ] `cargo test -p ah-proc-contain --features macos` — All macOS tests pass
- [ ] `cargo test -p ah-proc-contain test_pgroup_tier` — Reports ProcessGroupOnly tier
- [ ] `cargo test -p ah-proc-contain test_pgroup_spawn` — Process starts in new group
- [ ] `cargo test -p ah-proc-contain test_pgroup_child_inherits` — Child inherits group
- [ ] `cargo test -p ah-proc-contain test_pgroup_killpg` — killpg terminates group
- [ ] `cargo test -p ah-proc-contain test_pgroup_enumerate` — Lists PIDs in group

---

## Milestone 9: Blocked-On-What Detection — Core Classification

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag`

**Dependencies**: M1, M2, M3

Define the classification engine core types and traits.

### Deliverables

- [ ] Create `ah-hang-diag` crate with workspace membership
- [ ] Define `BlockedCategory` enum:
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
- [ ] Define `BlockedInfo` struct with per-thread details
- [ ] Define `Classification` struct with category, confidence, evidence
- [ ] Define `Classifier` trait for platform-specific implementations
- [ ] Define diagnostic level budgets (L0: 200ms, L1: 1s)
- [ ] Implement deadline-bounded execution wrapper
- [ ] Implement interactive prompt pattern matching engine
- [ ] Add configurable interactive patterns via regex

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

- [ ] `cargo test -p ah-hang-diag` — All unit tests pass
- [ ] `cargo test -p ah-hang-diag test_category_serialization` — Serde round-trip
- [ ] `cargo test -p ah-hang-diag test_interactive_pattern_yn` — Matches "[y/n]"
- [ ] `cargo test -p ah-hang-diag test_interactive_pattern_password` — Matches "password:"
- [ ] `cargo test -p ah-hang-diag test_interactive_pattern_continue` — Matches "Continue?"
- [ ] `cargo test -p ah-hang-diag test_budget_enforcement` — Deadline exceeded returns partial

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

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (macOS module)

**Dependencies**: M9, M2

Implement macOS-specific classification (degraded mode).

### Deliverables

- [ ] Implement `MacosClassifier` struct
- [ ] L0: Thread enumeration via `proc_pidinfo(PROC_PIDLISTTHREADS)`
- [ ] L0: Basic thread state via `thread_info(THREAD_BASIC_INFO)`
- [ ] L1: FD enumeration + socket state for network classification
- [ ] Detect socket in connecting state → `Network`
- [ ] Detect pipe read on fd 0 → `Interactive` (limited confidence)
- [ ] Mark classification as degraded when entitlements unavailable
- [ ] Document limitations in evidence bundle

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
- `crates/ah-hang-diag/src/macos/l0_basic.rs`
- `crates/ah-hang-diag/src/macos/l1_fd.rs`

### Verification

- [ ] `cargo test -p ah-hang-diag --features macos` — All macOS tests pass
- [ ] `cargo test -p ah-hang-diag test_macos_thread_state` — Gets thread states
- [ ] `cargo test -p ah-hang-diag test_macos_socket_connecting` — Detects connecting socket
- [ ] `cargo test -p ah-hang-diag test_macos_degraded_flag` — Sets degraded flag correctly
- [ ] `cargo test -p ah-hang-diag test_macos_no_entitlement` — Works without debugger entitlement

---

## Milestone 13: Stack Sampling — Core & Similarity

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (stack module)

**Dependencies**: M9

Define stack sampling types and similarity algorithm.

### Deliverables

- [ ] Define `StackSample` struct:
  ```rust
  pub struct StackSample {
      pub timestamp: Instant,
      pub thread_id: u32,
      pub frames: Vec<StackFrame>,
      pub fingerprint: StackFingerprint,
  }
  ```
- [ ] Define `StackFrame` struct with address, symbol, module
- [ ] Define `StackFingerprint` for fast comparison (hash of frame addresses)
- [ ] Implement `StackSimilarity::compare()` returning 0.0-1.0 score
- [ ] Implement multi-sample collection logic (N samples over window)
- [ ] Implement classification rules:
  - High CPU + >95% similar stacks → `BusyLoop` (0.9 confidence)
  - Low CPU + futex waits → `DeadlockOrContention`
  - Varying stacks (<50% similar) → normal execution
- [ ] Define L2 time budget (≤3s)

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

- [ ] `cargo test -p ah-hang-diag test_fingerprint_identical` — Same frames → same fingerprint
- [ ] `cargo test -p ah-hang-diag test_fingerprint_different` — Different frames → different fingerprint
- [ ] `cargo test -p ah-hang-diag test_similarity_identical` — Identical stacks → 1.0
- [ ] `cargo test -p ah-hang-diag test_similarity_disjoint` — No overlap → 0.0
- [ ] `cargo test -p ah-hang-diag test_similarity_partial` — Partial overlap → proportional score
- [ ] `cargo test -p ah-hang-diag test_classify_busyloop` — High similarity + high CPU → BusyLoop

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

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (macOS stack module)

**Dependencies**: M13

Implement macOS stack sampling with degraded fallbacks.

### Deliverables

- [ ] Implement `MacosStackSampler` struct
- [ ] Detect debugger entitlement availability
- [ ] When entitled: `task_for_pid` + `thread_get_state` + stack reading
- [ ] Without entitlement: external `sample` tool fallback
- [ ] Parse `sample` command output for stack frames
- [ ] Mark all results as degraded when using fallback
- [ ] Return empty samples if `sample` tool unavailable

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

- `crates/ah-hang-diag/src/macos/stack/mod.rs`
- `crates/ah-hang-diag/src/macos/stack/sampler.rs`
- `crates/ah-hang-diag/src/macos/stack/entitled.rs`
- `crates/ah-hang-diag/src/macos/stack/sample_tool.rs`

### Verification

- [ ] `cargo test -p ah-hang-diag --features macos test_entitlement_detection` — Detects entitlement
- [ ] `cargo test -p ah-hang-diag --features macos test_sample_tool_fallback` — Uses sample tool
- [ ] `cargo test -p ah-hang-diag --features macos test_degraded_flag` — Results marked degraded
- [ ] `cargo test -p ah-hang-diag --features macos test_no_sample_graceful` — Graceful when sample unavailable

---

## Milestone 17: Network Hang Diagnosis — Core

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (network module)

**Dependencies**: M9

Define network diagnostics types and interfaces.

### Deliverables

- [ ] Define `SocketInfo` struct:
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
- [ ] Define `TcpState` enum matching TCP state machine
- [ ] Define `NetworkDiagnostics` struct with socket list + analysis
- [ ] Define `NetworkClassifier` trait
- [ ] Implement socket-to-process correlation interface
- [ ] Define L3 time budget (≤5-10s)
- [ ] Implement bounded enumeration (max entries)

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

- [ ] `cargo test -p ah-hang-diag test_socket_info_serialization` — Serde round-trip
- [ ] `cargo test -p ah-hang-diag test_tcp_state_classification` — SYN_SENT → Network
- [ ] `cargo test -p ah-hang-diag test_bounded_enumeration` — Respects max entries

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

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (macOS network module)

**Dependencies**: M17

Implement macOS socket diagnostics via libproc.

### Deliverables

- [ ] Implement `MacosNetworkClassifier` struct
- [ ] `proc_pidinfo(PROC_PIDLISTFDS)` for FD enumeration
- [ ] `proc_pidfdinfo(PROC_PIDFDSOCKETINFO)` for socket details
- [ ] Filter for socket FDs (`PROX_FDTYPE_SOCKET`)
- [ ] Parse `socket_fdinfo` for state, addresses
- [ ] Bound enumeration to max FDs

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

- `crates/ah-hang-diag/src/macos/network/mod.rs`
- `crates/ah-hang-diag/src/macos/network/socket_info.rs`

### Verification

- [ ] `cargo test -p ah-hang-diag --features macos test_socket_enumeration` — Lists sockets
- [ ] `cargo test -p ah-hang-diag --features macos test_socket_state` — Gets TCP state
- [ ] `cargo test -p ah-hang-diag --features macos test_socket_bounded` — Respects max FDs

---

## Milestone 21: Runtime-Aware Hang Probes

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (runtime module)

**Dependencies**: M9

Implement language runtime-specific diagnostic probes.

### Deliverables

- [ ] Define `RuntimeProbe` trait:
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
- [ ] Implement `JvmProbe`:
  - Detect via exe containing "java" or jvm process markers
  - `jcmd <pid> Thread.print` for thread dump
- [ ] Parse and attach runtime diagnostics to evidence bundle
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

- [ ] `cargo test -p ah-hang-diag test_detect_python` — Identifies Python process
- [ ] `cargo test -p ah-hang-diag test_detect_node` — Identifies Node.js process
- [ ] `cargo test -p ah-hang-diag test_detect_jvm` — Identifies JVM process
- [ ] Integration: Stuck Python script, verify faulthandler traceback captured
- [ ] Integration: Stuck Node.js, verify diagnostic report captured
- [ ] Integration: Stuck Java, verify jcmd thread dump captured

---

## Milestone 22: Evidence Bundle & Remediation Templates

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (evidence module)

**Dependencies**: M9-M20

Implement canonical `HangEvidenceBundle` and remediation system.

### Deliverables

- [ ] Define `HangEvidenceBundle` struct matching spec JSON schema
- [ ] Implement JSON serialization with schema validation
- [ ] Define redaction patterns (API keys, tokens, credentials, IPs)
- [ ] Implement `redact_evidence_bundle()` function
- [ ] Define `RemediationTemplate` for each `BlockedCategory`
- [ ] Implement `recommended_agent_actions` generation
- [ ] Implement artifact collection and file storage
- [ ] Add configurable retention policy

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

- [ ] `cargo test -p ah-hang-diag test_bundle_serialization` — Valid JSON output
- [ ] `cargo test -p ah-hang-diag test_bundle_schema` — Matches JSON schema
- [ ] `cargo test -p ah-hang-diag test_redact_api_key` — API keys redacted
- [ ] `cargo test -p ah-hang-diag test_redact_github_token` — GitHub tokens redacted
- [ ] `cargo test -p ah-hang-diag test_redact_jwt` — JWTs redacted
- [ ] `cargo test -p ah-hang-diag test_redact_url_creds` — URL credentials redacted
- [ ] `cargo test -p ah-hang-diag test_remediation_interactive` — Correct suggestions
- [ ] `cargo test -p ah-hang-diag test_remediation_network` — Correct suggestions
- [ ] `cargo test -p ah-hang-diag test_artifact_storage` — Files saved correctly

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

**Status**: Not Started

**Target Crate**: `crates/ah-background-proc`

**Dependencies**: M9, M22

Implement PTY preservation for interactive processes.

### Deliverables

- [ ] Create `ah-background-proc` crate with workspace membership
- [ ] Define `BackgroundProcess` struct
- [ ] Define `BackgroundProcessManager` with timeout cleanup
- [ ] Implement PTY snapshot via recorder infrastructure
- [ ] Implement `send_keys` (Enter, Ctrl-C, Ctrl-D, etc.)
- [ ] Implement auto-termination on timeout
- [ ] Implement CLI: `pty-snapshot`, `send-keys`, `kill`, `list-background`
- [ ] Implement REST endpoints
- [ ] Generate agent-visible response with instructions

### Key Source Files

- `crates/ah-background-proc/src/lib.rs`
- `crates/ah-background-proc/src/manager.rs`
- `crates/ah-background-proc/src/snapshot.rs`
- `crates/ah-background-proc/src/keys.rs`
- `crates/ah-cli/src/commands/agent/background.rs`
- `crates/ah-rest-server/src/routes/background_processes.rs`

### Verification

- [ ] `cargo test -p ah-background-proc test_register` — Process registered
- [ ] `cargo test -p ah-background-proc test_snapshot` — PTY state captured
- [ ] `cargo test -p ah-background-proc test_send_enter` — Enter key works
- [ ] `cargo test -p ah-background-proc test_send_ctrl_c` — Ctrl-C terminates
- [ ] `cargo test -p ah-background-proc test_auto_timeout` — Timeout cleanup
- [ ] Integration: Background `cat`, send input, verify response
- [ ] E2E: CLI commands work correctly

---

## Milestone 25: Progress-Aware Timeouts — Core Algorithm

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (progress module)

**Dependencies**: M9

Implement adaptive timeout algorithm.

### Deliverables

- [ ] Define `ProgressSample` struct
- [ ] Define `ProgressWindow` with EWMA smoothing
- [ ] Implement forward progress scoring with weights
- [ ] Implement `TimeoutDecision` enum
- [ ] Implement `should_timeout()` decision function
- [ ] Implement busy loop detection (high CPU + low syscalls + stable stacks)
- [ ] Implement complete stall detection
- [ ] Add configurable parameters

### Implementation Notes

**Progress signal weights** (from spec):

- File changes: 0.40
- I/O bytes: 0.25
- Network bytes: 0.20
- Output bytes: 0.10
- CPU with syscalls: 0.05

**EWMA**: `new = α × current + (1-α) × previous`, default α = 0.3

### Key Source Files

- `crates/ah-hang-diag/src/progress/mod.rs`
- `crates/ah-hang-diag/src/progress/sample.rs`
- `crates/ah-hang-diag/src/progress/window.rs`
- `crates/ah-hang-diag/src/progress/scoring.rs`
- `crates/ah-hang-diag/src/progress/decision.rs`

### Verification

- [ ] `cargo test -p ah-hang-diag test_ewma` — EWMA calculation correct
- [ ] `cargo test -p ah-hang-diag test_scoring_weights` — Weights applied correctly
- [ ] `cargo test -p ah-hang-diag test_busyloop_signal` — High CPU + low syscall detected
- [ ] `cargo test -p ah-hang-diag test_stall_signal` — Zero activity detected
- [ ] `cargo test -p ah-hang-diag test_extend_on_progress` — Extends with progress
- [ ] `cargo test -p ah-hang-diag test_early_diagnose` — Diagnoses on stuck signals

---

## Milestone 26: Progress-Aware Timeouts — Linux Signals

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (Linux progress module)

**Dependencies**: M25, M1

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

**Dependencies**: M25, M3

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

**Status**: Not Started

**Target Crate**: `crates/ah-hang-diag` (macOS progress module)

**Dependencies**: M25, M2

Implement macOS progress signal collection.

### Deliverables

- [ ] `proc_pidinfo(PROC_PIDTASKINFO)` for CPU delta
- [ ] `proc_pidinfo` for I/O stats (if available)
- [ ] FSEvents for file change detection
- [ ] Socket bytes via proc_pidfdinfo

### Key Source Files

- `crates/ah-hang-diag/src/progress/macos/mod.rs`
- `crates/ah-hang-diag/src/progress/macos/cpu.rs`
- `crates/ah-hang-diag/src/progress/macos/io.rs`
- `crates/ah-hang-diag/src/progress/macos/files.rs`

### Verification

- [ ] `cargo test -p ah-hang-diag --features macos test_cpu_delta` — CPU sampling
- [ ] `cargo test -p ah-hang-diag --features macos test_file_changes` — FSEvents detection

---

## Milestone 29: Agent Loop Detector

**Status**: Not Started

**Target Crate**: `crates/ah-loop-detector`

**Dependencies**: None (standalone)

Detect behavioral loops.

### Deliverables

- [ ] Create `ah-loop-detector` crate
- [ ] Define history tracking structures
- [ ] Implement command similarity (<5% diff = same)
- [ ] Implement loop patterns: `command_loop`, `read_loop`, `test_loop`, `oscillation`
- [ ] Generate intervention response

### Key Source Files

- `crates/ah-loop-detector/src/lib.rs`
- `crates/ah-loop-detector/src/history.rs`
- `crates/ah-loop-detector/src/patterns.rs`
- `crates/ah-loop-detector/src/detection.rs`
- `crates/ah-loop-detector/src/intervention.rs`

### Verification

- [ ] `cargo test -p ah-loop-detector test_command_loop` — Detects repeated commands
- [ ] `cargo test -p ah-loop-detector test_read_loop` — Detects repeated reads
- [ ] `cargo test -p ah-loop-detector test_test_loop` — Detects repeated test failures
- [ ] `cargo test -p ah-loop-detector test_oscillation` — Detects A→B→A→B

---

## Milestone 30: Agent Thinking Stall Detector

**Status**: Not Started

**Target Crate**: `crates/ah-stall-detector`

**Dependencies**: None (standalone)

Supervisor-level watchdog.

### Deliverables

- [ ] Create `ah-stall-detector` crate
- [ ] Define `WorkspaceState` tracking
- [ ] Implement meaningful change detection
- [ ] Implement stall classification
- [ ] Generate re-anchor intervention

### Key Source Files

- `crates/ah-stall-detector/src/lib.rs`
- `crates/ah-stall-detector/src/state.rs`
- `crates/ah-stall-detector/src/detector.rs`
- `crates/ah-stall-detector/src/classification.rs`
- `crates/ah-stall-detector/src/intervention.rs`

### Verification

- [ ] `cargo test -p ah-stall-detector test_meaningful_change` — Detects file edits
- [ ] `cargo test -p ah-stall-detector test_stall_timeout` — Triggers after timeout
- [ ] `cargo test -p ah-stall-detector test_classify_paralysis` — Classifies analysis paralysis
- [ ] `cargo test -p ah-stall-detector test_reanchor` — Generates re-anchor message

---

## Milestone 31: Anti-Halting Monitor Integration

**Status**: Not Started

**Target Crates**: `ah-command-trace-server`, `ah-recorder`

**Dependencies**: M5-M8, M10-M12, M22-M30

Integrate all components.

### Deliverables

- [ ] Add dependencies on all diagnostic crates
- [ ] Implement `AntiHaltingMonitor` orchestrator
- [ ] Wire progress-aware timeout
- [ ] Wire diagnostic escalation ladder
- [ ] Wire output guard
- [ ] Wire interactive background management
- [ ] Implement agent feedback injection
- [ ] Implement SSE events
- [ ] Add non-interactive environment defaults
- [ ] Add auto-added flags

### Key Source Files

- `crates/ah-command-trace-server/src/anti_halting/mod.rs`
- `crates/ah-command-trace-server/src/anti_halting/monitor.rs`
- `crates/ah-command-trace-server/src/anti_halting/feedback.rs`
- `crates/ah-recorder/src/anti_halting.rs`
- `crates/ah-recorder/src/non_interactive.rs`

### Verification

- [ ] `cargo test -p ah-command-trace-server test_anti_halt_triggers` — Diagnosis triggered
- [ ] `cargo test -p ah-command-trace-server test_sse_events` — Events emitted
- [ ] `cargo test -p ah-recorder test_non_interactive_env` — CI vars set
- [ ] `cargo test -p ah-recorder test_auto_flags` — Flags added
- [ ] Integration: Full pipeline from timeout to feedback

---

## Milestone 32: Stuck Command Scenarios

**Status**: Not Started

**Target Location**: `tests/scenarios/stuck-commands/`

**Dependencies**: M31

Create comprehensive scenarios.

### Deliverables

- [ ] `interactive_stdin.yaml` — Process waiting for stdin
- [ ] `interactive_password.yaml` — Password prompt
- [ ] `interactive_npm_init.yaml` — npm init without -y
- [ ] `deadlock_mutex.yaml` — Deadlocked threads
- [ ] `network_timeout.yaml` — Non-routable IP
- [ ] `network_dns.yaml` — DNS hang
- [ ] `busyloop.yaml` — Infinite loop
- [ ] `file_io_hang.yaml` — FIFO with no writer
- [ ] `resource_exhaustion.yaml` — Limit hit
- [ ] `output_flood.yaml` — find / equivalent
- [ ] `agent_loop.yaml` — Repeated failing command
- [ ] Test binaries in `tests/stuck-binaries/`

### Key Source Files

- `tests/scenarios/stuck-commands/*.yaml`
- `tests/stuck-binaries/src/*.rs`

### Verification

- [ ] All scenarios parse correctly
- [ ] `cargo build -p stuck-binaries` — Binaries compile
- [ ] Each scenario produces expected classification
- [ ] Each scenario produces expected SSE events
- [ ] Each scenario's feedback matches expected content

---

## Milestone 33: Third-Party Agent Matrix — Claude Code

**Status**: Not Started

**Target Location**: `tests/agent-matrix/stuck-commands/`

**Dependencies**: M32

Test against Claude Code.

### Deliverables

- [ ] Configure Claude Code with LLM API Proxy
- [ ] Run all stuck-command scenarios
- [ ] Verify diagnostic feedback processing
- [ ] Verify follow-up requests include diagnostic info
- [ ] Document behavior differences

### Verification

- [ ] `interactive_stdin` — Recovery triggered
- [ ] `network_timeout` — Diagnostic shown
- [ ] `busyloop` — Terminated with feedback
- [ ] Retry behavior correct after intervention
- [ ] No infinite loops after anti-halting

---

## Milestone 34: Third-Party Agent Matrix — Codex

**Status**: Not Started

**Target Location**: `tests/agent-matrix/stuck-commands/`

**Dependencies**: M32

Test against Codex.

### Deliverables

- [ ] Configure Codex with LLM API Proxy
- [ ] Run all stuck-command scenarios
- [ ] Verify diagnostic feedback processing
- [ ] Document behavior differences

### Verification

- [ ] `interactive_stdin` — Recovery triggered
- [ ] `network_timeout` — Diagnostic shown
- [ ] `busyloop` — Terminated with feedback
- [ ] Retry behavior correct

---

## Milestone 35: LLM API Proxy Diagnostic Verification

**Status**: Not Started

**Target Crate**: `crates/llm-api-proxy`

**Dependencies**: M31

Verify injection correctness.

### Deliverables

- [ ] Scenario support for anti-halting assertions
- [ ] Request inspection for diagnostic content
- [ ] Verify `[AH-ANTI-HALT]` messages
- [ ] Verify `HangEvidenceBundle` summary
- [ ] Verify `recommended_agent_actions`
- [ ] Verify redaction applied
- [ ] Tests for each category

### Key Source Files

- `crates/llm-api-proxy/src/scenarios/anti_halting.rs`
- `crates/llm-api-proxy/src/injection/diagnostic.rs`
- `crates/llm-api-proxy/tests/anti_halting_injection.rs`

### Verification

- [ ] `test_injection_interactive` — Interactive classification injected
- [ ] `test_injection_network` — Network classification injected
- [ ] `test_injection_busyloop` — Busyloop classification injected
- [ ] `test_injection_redacted` — Secrets redacted
- [ ] `test_injection_actions` — Actions present
- [ ] Integration: Full pipeline to LLM API request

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
