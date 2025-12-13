---
title: Long-Horizon Task Execution
status: Draft
last_updated: 2025-12-14
---

# Long-Horizon Task Execution

## Summary

Long-Horizon Task Execution enables Agent Harbor to autonomously drive multi-milestone development plans over extended periods (hours to days) with minimal human intervention. The system combines process diagnostics for anti-halting, multi-agent code review, external research integration, and supervisor-driven orchestration to ensure agents complete complex tasks successfully.

This specification defines the architecture and behaviors for:

1. **Anti-Halting Detection and Mitigation**: Automatically detect stuck or hanging commands, provide diagnostic feedback, and enable agents to interact with backgrounded processes waiting for input.
2. **Supervisor Agent Orchestration**: Drive milestone completion by coordinating implementation agents, reviewers, and researchers.
3. **Automated Code Review**: Deploy specialized review agents at milestone boundaries to validate quality, security, and correctness.
4. **Research Integration**: Leverage external AI agents and web search to overcome blocking difficulties.
5. **Session Forking for Research Injection**: Use [Agent Time-Travel](Agent-Time-Travel.md) to inject research findings at optimal points.

## Goals

- Enable agents to work autonomously on multi-day development tasks defined in [`.status.org`](Status-Files.md) files.
- Detect and recover from execution halts (deadlocks, interactive prompts, infinite loops, network timeouts).
- Ensure code quality through multi-perspective automated review before milestone completion.
- Integrate external research capabilities when implementation agents face difficulties.
- Maintain full auditability and reproducibility via [Agent Time-Travel](Agent-Time-Travel.md) and [Session Recording](ah-agent-record.md).

## Non-Goals

- Replacing human judgment on architectural decisions or product direction.
- Fully automated deployment to production without human approval.
- Infinite autonomous operation without periodic human checkpoints.

## Architecture Overview

```
                    +------------------+
                    | Development Plan |
                    | (.status.org)    |
                    +--------+---------+
                             |
                    +--------v---------+
                    |  Supervisor Agent |
                    |  (Orchestrator)   |
                    +--------+---------+
                             |
        +--------------------+--------------------+
        |                    |                    |
+-------v-------+   +--------v-------+   +-------v-------+
| Implementation|   |  Code Review   |   |   Research    |
|    Agent      |   |    Agents      |   |    Agent      |
+-------+-------+   +--------+-------+   +-------+-------+
        |                    |                    |
        |            +-------v-------+            |
        +----------->| Anti-Halting  |<-----------+
                     |   Monitor     |
                     +---------------+
```

### Component Relationships

- **Supervisor Agent**: Reads the development plan, launches implementation agents, triggers reviews, and decides whether to proceed to the next milestone or request modifications.
- **Implementation Agent**: The primary coding agent (e.g., Claude Code, Codex) executing milestone tasks.
- **Code Review Agents**: Specialized agents launched at milestone boundaries to validate different quality aspects.
- **Research Agent**: Prepares detailed problem statements and integrates external research when needed.
- **Anti-Halting Monitor**: Integrated with [Command Execution Tracing](Command-Execution-Tracing.md) to detect and diagnose stuck processes.

## Anti-Halting Detection and Mitigation

### Overview

When an agent executes a command that doesn't complete within a configurable timeout, the Anti-Halting Monitor analyzes all launched sub-processes to diagnose the issue and provide actionable feedback. The system uses a **diagnostic escalation ladder** with time budgets to balance responsiveness with diagnostic depth, and produces a **standardized evidence bundle** that agents and review tooling can reliably consume.

### Safety Invariants

The anti-halting system is critical infrastructure. A bug in hang detection or recovery must never cause the system itself to hang or crash. All implementations MUST adhere to these invariants:

#### 1. No Panics in Anti-Halting Paths

**Rule:** Never use `unwrap()`, `expect()`, or panic-prone operations in:

- OutputGuard processing
- Hang diagnosis (all levels)
- Process termination paths
- Evidence bundle collection

**Enforcement:**

```rust
// FORBIDDEN in anti-halting code:
file.write_all(&data).unwrap();
socket.recv(&mut buf).expect("recv failed");

// REQUIRED: graceful degradation
match file.write_all(&data) {
    Ok(()) => { /* success */ }
    Err(e) => {
        log::error!("Evidence write failed: {}", e);
        // Continue with degraded operation
    }
}
```

**Lint rule:** Anti-halting modules should use `#![deny(clippy::unwrap_used, clippy::expect_used)]`.

#### 2. Bounded Loops with Wall-Clock Deadlines

**Rule:** Every "loop until resolved" pattern must have:

- A wall-clock deadline (not iteration count alone)
- A clear degraded outcome when deadline is exceeded

**Examples:**

| Loop Pattern           | Deadline               | Degraded Outcome               |
| ---------------------- | ---------------------- | ------------------------------ |
| Wait for process exit  | 5s                     | Force kill, report as timeout  |
| Collect socket states  | 500ms                  | Return partial results         |
| Read diagnostic output | 1s per level           | Skip to next level             |
| Kill process group     | 3 attempts, 100ms each | Mark as "potentially orphaned" |

**Enforcement:**

```rust
// FORBIDDEN: unbounded loop
while !process.has_exited() {
    std::thread::sleep(Duration::from_millis(10));
}

// REQUIRED: deadline + degraded outcome
let deadline = Instant::now() + Duration::from_secs(5);
loop {
    if process.has_exited() {
        break ProcessOutcome::Exited;
    }
    if Instant::now() > deadline {
        let _ = process.force_kill();
        break ProcessOutcome::ForcedKill {
            reason: "exit timeout exceeded"
        };
    }
    std::thread::sleep(Duration::from_millis(10));
}
```

#### 3. Evidence Collection Must Not Block Recovery

**Rule:** Heavy diagnostics run out-of-band; mitigations proceed even if evidence collection fails.

**Pattern:**

```rust
fn handle_hang(cmd: &Command, config: &Config) -> MitigationResult {
    // 1. Start evidence collection in background (non-blocking)
    let evidence_handle = spawn_evidence_collection(cmd, config.diagnostic_budget);

    // 2. Proceed with mitigation immediately
    let mitigation = match cmd.classification {
        Interactive => background_process(cmd),
        _ => terminate_process_group(cmd),
    };

    // 3. Wait for evidence with timeout, but don't block mitigation
    let evidence = match evidence_handle.join_timeout(config.evidence_wait) {
        Ok(e) => e,
        Err(_) => {
            log::warn!("Evidence collection incomplete, proceeding with partial data");
            EvidenceBundle::partial(cmd)
        }
    };

    // 4. Return result with whatever evidence we have
    MitigationResult {
        action: mitigation,
        evidence,
        evidence_complete: evidence.is_complete(),
    }
}
```

**Rationale:** The primary goal is restoring the agent to a working state. Perfect diagnostics are valuable but secondary. An agent stuck waiting for evidence collection is worse than an agent with partial diagnostics.

#### 4. Isolation Between Diagnostic and Control Paths

**Rule:** Diagnostic code (evidence collection, stack sampling, network inspection) must not share mutable state with control code (process termination, timeout management).

**Pattern:**

- Diagnostic threads/tasks communicate via channels with bounded capacity
- Control path has sole authority over process lifecycle
- Diagnostic failures are logged but cannot prevent recovery

### Detection Mechanisms

The system leverages [Command Execution Tracing](Command-Execution-Tracing.md) to monitor all processes launched by the agent:

1. **Timeout Detection**: Commands exceeding configured thresholds trigger analysis.
2. **Output Pattern Analysis**: Detect prompts waiting for user input (password prompts, confirmation dialogs).
3. **Progress Stall Detection**: Identify processes producing no output over extended periods.
4. **Resource Exhaustion**: Monitor for processes hitting memory or CPU limits.

### Process Grouping Requirements

Reliable hang detection and termination requires **race-free process grouping** to avoid incomplete process trees, PID reuse races, and cross-session interference.

#### Platform Capability Tiers

Process containment capabilities vary by environment. The system detects available features at startup and operates at the highest available tier:

| Tier                   | Linux                         | Windows                    | macOS          | Capabilities                        |
| ---------------------- | ----------------------------- | -------------------------- | -------------- | ----------------------------------- |
| **FullContainment**    | cgroup v2 with freeze+kill    | Job Objects (unrestricted) | —              | Atomic kill, freeze for diagnostics |
| **PartialContainment** | cgroup v2 without freeze/kill | Job Objects (nested)       | —              | Containment + PID enumeration kill  |
| **ProcessGroupOnly**   | Process groups (setpgid)      | Process tree enumeration   | Process groups | Best-effort tree kill, escapable    |

**Capability Detection:**

```rust
enum ContainmentTier {
    /// Full cgroup v2 or unrestricted Job Object - atomic operations available
    FullContainment,
    /// Partial cgroup v2 or nested Job Object - must enumerate PIDs to kill
    PartialContainment,
    /// Process groups only - processes can escape via setsid()
    ProcessGroupOnly,
}

fn detect_containment_tier() -> ContainmentTier {
    #[cfg(target_os = "linux")]
    {
        if cgroup_v2_writable() && cgroup_kill_available() && cgroup_freeze_available() {
            ContainmentTier::FullContainment
        } else if cgroup_v2_writable() {
            ContainmentTier::PartialContainment
        } else {
            ContainmentTier::ProcessGroupOnly
        }
    }
    #[cfg(target_os = "windows")]
    {
        if can_create_unrestricted_job() {
            ContainmentTier::FullContainment
        } else if can_create_nested_job() {
            ContainmentTier::PartialContainment
        } else {
            ContainmentTier::ProcessGroupOnly
        }
    }
    #[cfg(target_os = "macos")]
    {
        // macOS always uses process groups - no cgroup equivalent
        ContainmentTier::ProcessGroupOnly
    }
}
```

#### Linux: Race-Free cgroup v2 Containment

**Critical:** The naive "spawn → get PID → write to cgroup.procs" pattern is **racy**: the child can fork before being moved, leaving grandchildren outside the cgroup.

**Race-Free Approaches (in order of preference):**

1. **`clone3()` with `CLONE_INTO_CGROUP`** (Linux 5.7+): Atomically places process into cgroup at creation.
2. **Pre-exec shim**: Fork, child writes its own PID to cgroup, then execs the actual command.
3. **Fallback**: Accept the race but enumerate and kill escaped processes.

**Tier A Implementation (Full cgroup v2):**

```rust
// Option 1: clone3 with CLONE_INTO_CGROUP (preferred, kernel 5.7+)
fn spawn_in_cgroup_atomic(cgroup_fd: RawFd, argv: &[CString]) -> Result<Pid> {
    let mut args = clone_args {
        flags: CLONE_INTO_CGROUP as u64,
        cgroup: cgroup_fd as u64,
        // ... other fields
    };
    let pid = unsafe { clone3(&mut args, size_of::<clone_args>()) };
    // Child is already in cgroup, no race possible
    Ok(Pid::from_raw(pid))
}

// Option 2: Pre-exec shim (fallback for older kernels)
fn spawn_in_cgroup_shim(cgroup_path: &Path, argv: &[CString]) -> Result<Pid> {
    match unsafe { fork() } {
        Ok(ForkResult::Child) => {
            // Child: write own PID to cgroup BEFORE exec
            let my_pid = std::process::id();
            fs::write(cgroup_path.join("cgroup.procs"), format!("{my_pid}"))?;
            // Now exec - all descendants inherit cgroup membership
            execvp(&argv[0], &argv)?;
            unreachable!()
        }
        Ok(ForkResult::Parent { child }) => Ok(child),
        Err(e) => Err(e.into()),
    }
}
```

**Tier B Implementation (cgroup v2 without freeze/kill):**

```rust
fn kill_cgroup_tier_b(cgroup_path: &Path) -> Result<()> {
    // Enumerate PIDs and kill iteratively until empty
    loop {
        let pids: Vec<u32> = fs::read_to_string(cgroup_path.join("cgroup.procs"))?
            .lines()
            .filter_map(|l| l.parse().ok())
            .collect();

        if pids.is_empty() {
            break;
        }

        for pid in &pids {
            let _ = kill(Pid::from_raw(*pid as i32), Signal::SIGKILL);
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}
```

**Tier C Implementation (Process groups only):**

```rust
fn kill_process_group(pgid: Pid) -> Result<()> {
    // Less reliable: processes can escape via setsid()
    kill(Pid::from_raw(-pgid.as_raw()), Signal::SIGKILL)?;
    Ok(())
}
```

#### Linux: PID File Descriptors

Use `pidfd_open(2)` and `pidfd_send_signal(2)` for stable process identity and race-free signaling:

| Syscall                | Purpose                        | Reference                                                                      |
| ---------------------- | ------------------------------ | ------------------------------------------------------------------------------ |
| `pidfd_open(2)`        | Stable handle for a process    | [man7.org](https://www.man7.org/linux/man-pages/man2/pidfd_open.2.html)        |
| `pidfd_send_signal(2)` | Signal without PID reuse races | [man7.org](https://www.man7.org/linux/man-pages/man2/pidfd_send_signal.2.html) |

#### Windows: Race-Free Job Object Containment

**Critical:** `AssignProcessToJobObject` after process start is racy. The process can spawn children before assignment.

**Race-Free Approach:** Use `CREATE_SUSPENDED`, assign to job, then resume.

```cpp
// 1. Create job
HANDLE job = CreateJobObject(NULL, NULL);

// 2. Set kill-on-close
JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits = {0};
limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limits, sizeof(limits));

// 3. Create process SUSPENDED
STARTUPINFO si = { sizeof(si) };
PROCESS_INFORMATION pi;
CreateProcess(NULL, cmdline, NULL, NULL, FALSE,
              CREATE_SUSPENDED,  // <-- Critical: start suspended
              NULL, NULL, &si, &pi);

// 4. Assign to job BEFORE resuming
if (!AssignProcessToJobObject(job, pi.hProcess)) {
    // Handle nested job failure - fall back to process tree enumeration
    if (GetLastError() == ERROR_ACCESS_DENIED) {
        // Already in a job with no breakaway - use Tier B/C fallback
    }
}

// 5. NOW resume the process
ResumeThread(pi.hThread);
```

**Nested Job Handling:** In CI environments, processes may already be in a Job Object. Detect and handle:

```cpp
bool can_assign_to_new_job(HANDLE process) {
    BOOL in_job;
    IsProcessInJob(process, NULL, &in_job);
    if (!in_job) return true;

    // Check if breakaway is allowed
    JOBOBJECT_BASIC_LIMIT_INFORMATION info;
    QueryInformationJobObject(NULL, JobObjectBasicLimitInformation, &info, sizeof(info), NULL);
    return (info.LimitFlags & JOB_OBJECT_LIMIT_BREAKAWAY_OK) != 0;
}
```

#### macOS: Process Group Containment

macOS lacks cgroup equivalents. Containment uses process groups with acknowledged limitations:

- Processes can escape via `setsid()`
- No freeze capability
- Kill via `killpg()` or iterate `/proc`-equivalent via `libproc`

```rust
fn spawn_in_new_pgroup(argv: &[CString]) -> Result<Pid> {
    match unsafe { fork() } {
        Ok(ForkResult::Child) => {
            // Create new process group with child as leader
            setpgid(Pid::from_raw(0), Pid::from_raw(0))?;
            execvp(&argv[0], &argv)?;
            unreachable!()
        }
        Ok(ForkResult::Parent { child }) => {
            // Parent also sets pgid to handle race
            let _ = setpgid(child, child);
            Ok(child)
        }
        Err(e) => Err(e.into()),
    }
}
```

### Diagnostic Escalation Ladder

Diagnostics follow a **tiered escalation policy** with fixed time budgets. Each level produces a superset of the prior, enabling fast initial classification with optional deep analysis.

| Level  | Budget           | Captures                                                      | Use Case                         |
| ------ | ---------------- | ------------------------------------------------------------- | -------------------------------- |
| **L0** | ≤200ms           | Process tree + resource snapshot + blocked-on-what            | First-pass classification        |
| **L1** | ≤1s              | Per-thread wait reason + kernel wait site (or WCT on Windows) | Wait chain analysis              |
| **L2** | ≤3s              | User-space stack sampling (5 samples)                         | Busyloop/deadlock classification |
| **L3** | ≤5-10s           | Syscall/network tracing snapshot                              | Network/I/O deep dive            |
| **L4** | ≤10-30s (opt-in) | Snapshot/dump artifact for offline analysis                   | PSS on Windows, perf/mini-dump   |

**Platform-Specific Diagnostic Capabilities:**

Not all diagnostic levels are available on all platforms. The system operates in **degraded mode** when capabilities are unavailable:

| Level | Linux                   | macOS             | Windows            | Degraded Behavior                                                               |
| ----- | ----------------------- | ----------------- | ------------------ | ------------------------------------------------------------------------------- |
| L0    | Full                    | Full              | Full               | Always available                                                                |
| L1    | Full (procfs)           | Limited (libproc) | Full (WCT)         | macOS: basic thread state only                                                  |
| L2    | Conditional (perf)      | **Best-effort**   | Full (StackWalk64) | Linux: requires `perf_event_paranoid ≤ 2`; macOS: requires debugger entitlement |
| L3    | Conditional (sock_diag) | Limited           | Full               | Linux: falls back to `/proc/net/*` parsing                                      |
| L4    | Optional                | **Not available** | Full (PSS)         | macOS: no equivalent without entitlements                                       |

**macOS Degraded Mode:**

Deep inspection on macOS requires the [debugger entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.cs.debugger) for `task_for_pid()`. Without entitlements (typical in most deployments):

- **L0-L1**: Use `proc_pidinfo()` / `proc_pidfdinfo()` for basic resource stats and FD enumeration
- **L2**: Call `sample` or `spindump` as external tools if permitted, otherwise skip stack sampling
- **L3**: Limited to `proc_pidfdinfo()` for socket inspection
- **L4**: Not available; use last output + classification only

```rust
fn diagnose_macos_degraded(pid: u32) -> HangEvidenceBundle {
    let mut bundle = HangEvidenceBundle::new_degraded();

    // L0: Always available via libproc
    bundle.capture_process_tree_libproc(pid);
    bundle.capture_resource_stats_libproc(pid);

    // L1: Basic thread state (no registers/stack)
    if let Ok(threads) = proc_pidinfo_threads(pid) {
        bundle.add_thread_summary(threads);
    }

    // L2: Try external tools as fallback
    if can_execute("sample") {
        if let Ok(sample) = Command::new("sample")
            .args([&pid.to_string(), "1", "-file", "/dev/stdout"])
            .output()
        {
            bundle.add_artifact("sample_output", sample.stdout);
        }
    }

    bundle.mark_degraded("macOS: stack sampling unavailable without entitlements");
    bundle
}
```

**Container/Restricted Environment Handling:**

In containers or hardened CI environments, some diagnostics may be blocked:

- `perf_event_open` may fail with `EPERM` (`perf_event_paranoid > 2`)
- `sock_diag` netlink may be restricted
- `/proc` may have limited visibility

The system detects these restrictions at startup and adjusts expectations:

```rust
fn detect_diagnostic_capabilities() -> DiagnosticCapabilities {
    DiagnosticCapabilities {
        perf_sampling: check_perf_available(),
        sock_diag: check_sock_diag_available(),
        proc_visibility: check_proc_visibility(),
        stack_sampling_method: detect_stack_method(),
    }
}

fn check_perf_available() -> bool {
    // Try to create a dummy perf event
    let attr = perf_event_attr { /* ... */ };
    let fd = unsafe { perf_event_open(&attr, 0, -1, -1, 0) };
    if fd >= 0 {
        unsafe { close(fd) };
        true
    } else {
        false
    }
}
```

**Escalation Policy:**

```rust
fn diagnose_hang(cmd: &Command, timeout: Duration) -> HangEvidenceBundle {
    let mut bundle = HangEvidenceBundle::new(cmd);

    // L0: Always (fast)
    bundle.capture_process_tree();
    bundle.capture_resource_snapshot();
    bundle.capture_blocked_on_what();

    if let Some(classification) = bundle.try_classify() {
        if classification.confidence > 0.9 {
            return bundle;
        }
    }

    // L1: Per-thread wait analysis
    bundle.capture_thread_wait_reasons();

    // L2: Stack sampling for busyloop/deadlock
    bundle.capture_stack_samples(5, Duration::from_millis(250));

    if bundle.classification.category == BlockedCategory::Network {
        // L3: Network deep dive
        bundle.capture_socket_states();
    }

    // L4: Only if configured and still ambiguous
    if config.capture_dumps && bundle.classification.confidence < 0.7 {
        bundle.capture_process_snapshot();
    }

    bundle
}
```

### "Blocked-On-What" Detection (L0/L1)

The fastest, most helpful classification identifies which syscall/kernel wait site a thread is stuck in.

#### Linux: procfs syscall + wchan + fdinfo

**Required Interfaces:**

| Interface              | Purpose                          | Reference                                                                     |
| ---------------------- | -------------------------------- | ----------------------------------------------------------------------------- |
| `/proc/<pid>/syscall`  | Current syscall and arguments    | [man7.org](https://www.man7.org/linux/man-pages/man5/proc_pid_syscall.5.html) |
| `/proc/<pid>/wchan`    | Kernel wait channel (sleep site) | [man7.org](https://www.man7.org/linux/man-pages/man5/proc_pid_wchan.5.html)   |
| `/proc/<pid>/fdinfo/*` | FD type, offsets, metadata       | [man7.org](https://www.man7.org/linux/man-pages/man5/proc_pid_fdinfo.5.html)  |

**API Usage Pattern:**

```rust
/// Classification of why a process is blocked
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum BlockedCategory {
    /// Process waiting for interactive input (TTY read, password prompt)
    Interactive,
    /// Multiple threads waiting on locks owned by each other
    DeadlockOrContention,
    /// Blocked on network I/O (connect, recv, send)
    Network,
    /// Waiting on poll/epoll/select for events
    WaitingForEvent,
    /// Blocked on file/disk I/O
    FileIO,
    /// Waiting on semaphore or inter-process synchronization
    ResourceWait,
    /// High CPU with no syscalls - likely infinite loop
    BusyLoop,
    /// Unable to determine cause
    Unknown,
}

fn capture_blocked_on_what_linux(pid: u32) -> BlockedInfo {
    let mut info = BlockedInfo::default();

    // Enumerate threads
    for tid in fs::read_dir(format!("/proc/{pid}/task/"))? {
        let tid = tid?.file_name().to_str()?.parse::<u32>()?;

        // Current syscall + args
        let syscall = fs::read_to_string(format!("/proc/{pid}/task/{tid}/syscall"))?;
        let (syscall_nr, args) = parse_syscall(&syscall);

        // Kernel wait channel
        let wchan = fs::read_to_string(format!("/proc/{pid}/task/{tid}/wchan"))?;

        info.threads.push(ThreadBlockedInfo {
            tid,
            syscall: syscall_nr,
            wchan: wchan.trim().to_string(),
            args,
        });
    }

    // If syscall is read(0, ...), inspect fd 0
    if info.threads.iter().any(|t| t.syscall == libc::SYS_read && t.args[0] == 0) {
        let fd0_link = fs::read_link(format!("/proc/{pid}/fd/0"))?;
        info.stdin_type = classify_fd(&fd0_link);
    }

    // Quick classification
    info.category = match &info {
        _ if info.is_tty_read() => BlockedCategory::Interactive,
        _ if info.has_futex_wait() => BlockedCategory::DeadlockOrContention,
        _ if info.has_network_wait() => BlockedCategory::Network,
        _ if info.has_poll_wait() => BlockedCategory::WaitingForEvent,
        _ if info.has_file_io_wait() => BlockedCategory::FileIO,
        _ if info.has_semaphore_wait() => BlockedCategory::ResourceWait,
        _ => BlockedCategory::Unknown,
    };

    info
}
```

#### Windows: Wait Chain Traversal (WCT)

WCT is the best automatic deadlock detector on Windows, built for debugger-grade hang diagnosis.

**Required Interfaces:**

| API                          | Purpose                        | Reference                                                                                            |
| ---------------------------- | ------------------------------ | ---------------------------------------------------------------------------------------------------- |
| `OpenThreadWaitChainSession` | Create WCT session             | [Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/debug/wait-chain-traversal)        |
| `GetThreadWaitChain`         | Retrieve wait chain for thread | [Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/api/wct/nf-wct-getthreadwaitchain) |

**API Usage Pattern:**

```cpp
// 1. Create WCT session
HWCT session = OpenThreadWaitChainSession(0, NULL);

// 2. For each thread in stuck process
WAITCHAIN_NODE_INFO nodes[WCT_MAX_NODE_COUNT];
DWORD nodeCount = WCT_MAX_NODE_COUNT;
BOOL isCycle;

for (DWORD tid : threadIds) {
    GetThreadWaitChain(session, NULL, WCTP_GETINFO_ALL_FLAGS, tid, &nodeCount, nodes, &isCycle);

    if (isCycle) {
        // Deadlock detected!
        classification = BlockedCategory::DeadlockOrContention;
    } else {
        // Analyze wait chain for lock/wait/IPC patterns
        for (int i = 0; i < nodeCount; i++) {
            categorize_wait_node(&nodes[i]);
        }
    }
}

// 3. Cleanup
CloseThreadWaitChainSession(session);
```

#### macOS: Mach Thread Inspection

**Required Interfaces:**

| API                | Purpose                | Reference                                                                                    |
| ------------------ | ---------------------- | -------------------------------------------------------------------------------------------- |
| `task_threads`     | List threads in task   | [Apple Developer](https://developer.apple.com/documentation/kernel/1537751-task_threads/)    |
| `thread_info`      | Get basic thread state | [Apple Developer](https://developer.apple.com/documentation/kernel/1418630-thread_info)      |
| `thread_get_state` | Get register state     | [Apple Developer](https://developer.apple.com/documentation/kernel/1418576-thread_get_state) |

**Note:** `task_for_pid` requires the [debugger entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.cs.debugger) in app contexts.

### Multi-Sample Stack Classification (L2)

Taking **N samples across a short window** (e.g., 5 samples over 250ms) enables high-confidence classification:

| Pattern                     | CPU      | Stack Similarity | Classification                |
| --------------------------- | -------- | ---------------- | ----------------------------- |
| High CPU + identical stacks | >90%     | >95% similar     | **Busy loop / infinite loop** |
| Low CPU + futex/wchan waits | <5%      | N/A              | **Deadlock / contention**     |
| Low CPU + poll/epoll waits  | <5%      | N/A              | **Waiting for I/O event**     |
| Varying stacks + progress   | Variable | <50% similar     | **Normal execution**          |

#### Linux: perf_event_open Sampling

**Required Interfaces:**

| Interface            | Purpose                        | Reference                                                                                |
| -------------------- | ------------------------------ | ---------------------------------------------------------------------------------------- |
| `perf_event_open(2)` | Create perf event for sampling | [man7.org](https://www.man7.org/linux/man-pages/man2/perf_event_open.2.html)             |
| perf ring buffer     | Read samples via mmap          | [Kernel Documentation](https://docs.kernel.org/next/userspace-api/perf_ring_buffer.html) |

**API Usage Pattern:**

Use frequency-based sampling (`freq=1` + `sample_freq`) rather than period-based sampling.
Period-based sampling (`sample_period`) means "overflow every N event counts" - the actual
time between samples depends on event rate (e.g., CPU cycles), making it architecture-dependent.
Frequency-based sampling tells the kernel to adaptively adjust the period to hit a target
samples-per-second rate, giving consistent wall-clock timing across different CPUs.

```rust
fn capture_stack_samples_linux(pid: u32, count: usize, window: Duration) -> Vec<StackSample> {
    let mut attr = perf_event_attr::default();
    attr.type_ = PERF_TYPE_SOFTWARE;
    attr.config = PERF_COUNT_SW_CPU_CLOCK;
    attr.sample_type = PERF_SAMPLE_CALLCHAIN;

    // Use frequency-based sampling: kernel adapts period to hit target rate
    // sample_freq=1000 means ~1000 samples/sec = ~1ms between samples
    // This is more robust than sample_period which depends on event counts.
    // See: https://www.man7.org/linux/man-pages/man2/perf_event_open.2.html
    attr.set_freq(1);        // Enable frequency mode (vs period mode)
    attr.sample_freq = 1000; // Target: 1000 samples/second (~1ms intervals)

    let fd = unsafe { perf_event_open(&attr, pid as i32, -1, -1, 0) };
    let ring = mmap_perf_buffer(fd);

    let mut samples = Vec::new();
    let start = Instant::now();

    while samples.len() < count && start.elapsed() < window {
        if let Some(record) = ring.read_sample() {
            samples.push(StackSample {
                timestamp: record.time,
                frames: record.callchain.clone(),
            });
        }
        thread::sleep(window / count as u32);
    }

    samples
}
```

#### Windows: StackWalk64 or Process Snapshotting

**Required Interfaces:**

| API                  | Purpose                  | Reference                                                                                                                    |
| -------------------- | ------------------------ | ---------------------------------------------------------------------------------------------------------------------------- |
| `StackWalk64`        | Walk thread stack frames | [Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/api/dbghelp/nf-dbghelp-stackwalk64)                        |
| `PssCaptureSnapshot` | Capture process snapshot | [Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/api/processsnapshot/nf-processsnapshot-psscapturesnapshot) |

### Network Hang Diagnosis (L3)

Network timeouts are among the most common agent hang causes (tests waiting on HTTP, DB, package registries).

**Execution Context Requirements:**

L3 and L4 diagnostics involve blocking I/O operations (netlink sockets, `/proc` reads, process snapshots). To avoid stalling the main async executor:

1. **Dedicated diagnostic thread/process**: L3/L4 diagnostics MUST run in a blocking isolation context, either:
   - A dedicated watchdog thread (preferred for low latency)
   - A spawned diagnostic subprocess (preferred for isolation)
   - `spawn_blocking` if using a single-process async architecture

2. **Timeouts on all I/O**: Every blocking operation must have a timeout to prevent diagnostic hangs.

3. **Bounded reads**: Netlink dumps can be arbitrarily large; cap the number of entries processed.

```rust
/// L3/L4 diagnostics run in isolation to avoid blocking async tasks
async fn run_l3_diagnostics(pid: u32, budget: Duration) -> DiagnosticResult {
    // Spawn blocking task with overall timeout
    let result = tokio::time::timeout(
        budget,
        tokio::task::spawn_blocking(move || {
            capture_socket_states_linux_bounded(pid)
        })
    ).await;

    match result {
        Ok(Ok(sockets)) => DiagnosticResult::Success(sockets),
        Ok(Err(e)) => DiagnosticResult::Error(e.to_string()),
        Err(_) => DiagnosticResult::Timeout,
    }
}
```

#### Linux: sock_diag Netlink

**Required Interface:** [sock_diag(7)](https://www.man7.org/linux/man-pages/man7/sock_diag.7.html)

**API Usage Pattern:**

```rust
const MAX_SOCKET_ENTRIES: usize = 1000;  // Bound to prevent runaway diagnosis
const RECV_TIMEOUT: Duration = Duration::from_millis(500);

fn capture_socket_states_linux_bounded(pid: u32) -> Result<Vec<SocketInfo>, DiagError> {
    // 1. Open netlink socket with receive timeout
    let sock = socket(AF_NETLINK, SOCK_DGRAM, NETLINK_SOCK_DIAG)?;

    // Set receive timeout to prevent blocking indefinitely
    let timeval = libc::timeval {
        tv_sec: 0,
        tv_usec: RECV_TIMEOUT.as_micros() as i64,
    };
    setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &timeval)?;

    // 2. Send SOCK_DIAG_BY_FAMILY request with NLM_F_DUMP
    let req = inet_diag_req_v2 {
        family: AF_INET,
        protocol: IPPROTO_TCP,
        states: (1 << TCP_SYN_SENT) | (1 << TCP_ESTABLISHED) | ...,
    };
    send_netlink_request(sock, &req)?;

    // 3. Parse replies with bounded iteration
    let mut sockets = Vec::new();
    let mut entries_processed = 0;

    loop {
        // Bounded read: stop if we've processed too many entries
        if entries_processed >= MAX_SOCKET_ENTRIES {
            log::warn!("Socket enumeration truncated at {} entries", MAX_SOCKET_ENTRIES);
            break;
        }

        // Receive with timeout (SO_RCVTIMEO set above)
        match recv_netlink_message(sock) {
            Ok(Some(msg)) => {
                entries_processed += 1;
                let info = parse_inet_diag_msg(&msg);

                // Only include sockets owned by target process
                if process_owns_socket(pid, info.inode) {
                    sockets.push(SocketInfo {
                        state: tcp_state_name(info.state),
                        local: info.local_addr,
                        remote: info.remote_addr,
                        retransmits: info.retrans,
                    });
                }
            }
            Ok(None) => break,  // End of dump
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                // Timeout - no more data available
                break;
            }
            Err(e) => return Err(DiagError::Netlink(e)),
        }
    }

    Ok(sockets)
}
```

#### macOS: libproc FD Enumeration

**Required Interface:** `proc_pidinfo` / `proc_pidfdinfo` ([Apple Developer Forums](https://developer.apple.com/forums/thread/728731))

```rust
const MAX_FDS_TO_INSPECT: usize = 500;  // Bound FD enumeration

fn capture_socket_states_macos_bounded(pid: u32) -> Result<Vec<SocketInfo>, DiagError> {
    // 1. List file descriptors (bounded)
    let fds = proc_pidinfo(pid, PROC_PIDLISTFDS, ...)?;
    let fds_to_check = fds.iter()
        .filter(|f| f.proc_fdtype == PROX_FDTYPE_SOCKET)
        .take(MAX_FDS_TO_INSPECT);

    // 2. For each socket FD
    let mut sockets = Vec::new();
    for fd in fds_to_check {
        // proc_pidfdinfo can block; no timeout available, so we bound count
        match proc_pidfdinfo(pid, fd.proc_fd, PROC_PIDFDSOCKETINFO, ...) {
            Ok(socket_info) => {
                sockets.push(SocketInfo {
                    protocol: socket_info.psi_protocol,
                    state: socket_info.psi_tcp_state,
                    local: socket_info.psi_local,
                    remote: socket_info.psi_remote,
                });
            }
            Err(e) => {
                // FD may have closed between enumeration and inspection
                log::debug!("Failed to inspect fd {}: {}", fd.proc_fd, e);
            }
        }
    }

    Ok(sockets)
}
```

### Runtime-Aware Hang Probes

Language/runtime-native diagnostics provide higher-signal information than raw OS stacks.

#### Python: faulthandler Timeout Dumps

Python's `faulthandler` module dumps tracebacks on crashes, deadlocks, and timeouts.

**Reference:** [Python faulthandler documentation](https://docs.python.org/3/library/faulthandler.html)

**Integration Pattern:**

```python
# Agent Harbor injects this wrapper for Python commands
import faulthandler
import sys

# Enable faulthandler with timeout
faulthandler.enable(file=sys.stderr)
faulthandler.dump_traceback_later(
    timeout=300,  # Match anti-halting timeout
    repeat=True,
    file=sys.stderr
)

# Original script execution continues...
```

The traceback dump becomes part of captured stderr and is attached to `HangEvidenceBundle.artifacts[]`.

#### Node.js: Diagnostic Reports

Node can generate structured diagnostic reports triggered by signals or programmatically.

**Reference:** [Node.js Diagnostic Report](https://nodejs.org/api/report.html)

**Integration Pattern:**

```bash
# Launch with report generation enabled
NODE_OPTIONS="--report-on-signal --report-signal=SIGUSR2" node script.js
```

On hang detection, send `SIGUSR2` to trigger report generation, then collect the JSON report file.

#### JVM: jcmd Thread Dumps

`jcmd` sends diagnostic commands to the JVM for non-destructive thread dumps.

**Reference:** [Oracle jcmd documentation](https://docs.oracle.com/en/java/javase/17/docs/specs/man/jcmd.html)

**Integration Pattern:**

```bash
# Detect JVM process and request thread dump
jcmd <pid> Thread.print
```

Parse the output to identify:

- Deadlocked threads (explicitly reported by JVM)
- Threads stuck on network I/O (`java.net.SocketInputStream.read`)
- Threads stuck in test framework waits

### HangEvidenceBundle Schema

All diagnostic data is captured in a **canonical schema** for consistent agent feedback and pattern learning:

```json
{
  "command_id": "cmd-01HVZ...",
  "timeout": "5m",
  "platform": "linux",
  "diagnostic_level": "L2",
  "process_group": {
    "kind": "cgroup",
    "id": "/sys/fs/cgroup/ah/session-123/cmd-456/"
  },
  "process_tree": [
    {
      "pid": 12345,
      "ppid": 1,
      "exe": "/usr/bin/npm",
      "cmdline": ["npm", "test"],
      "state": "S",
      "cpu_pct": 0.1,
      "rss_bytes": 52428800
    },
    {
      "pid": 12346,
      "ppid": 12345,
      "exe": "/usr/bin/node",
      "cmdline": ["node", "jest"],
      "state": "S",
      "cpu_pct": 0.0,
      "rss_bytes": 104857600
    }
  ],
  "resource_snapshot": {
    "cpu_pct": 0.1,
    "rss_bytes": 157286400,
    "io_read_bytes": 1048576,
    "io_write_bytes": 524288
  },
  "thread_summary": [
    {
      "tid": 12346,
      "state": "S",
      "syscall": "read",
      "syscall_args": [0, "0x7fff...", 4096],
      "wchan": "wait_woken",
      "top_frames": [
        "libc.so.6!__read_nocancel+0x7",
        "node!uv__read+0x123",
        "node!uv__stream_io+0x456"
      ]
    }
  ],
  "blocked_operations": {
    "interactive_stdin": true,
    "stdin_fd_type": "tty",
    "last_output_pattern": "? Continue? (y/n)",
    "network": [],
    "filesystem": []
  },
  "classification": {
    "category": "interactive",
    "confidence": 0.95,
    "evidence": [
      "Thread 12346 blocked on read(0, ...) syscall",
      "FD 0 is a TTY device",
      "Last output matches interactive prompt pattern"
    ]
  },
  "recommended_agent_actions": [
    {
      "type": "retry_with_flag",
      "description": "Add non-interactive flag",
      "example": "npm test -- --ci"
    },
    {
      "type": "set_environment",
      "description": "Set CI environment variable",
      "example": "CI=true npm test"
    }
  ],
  "artifacts": [
    {
      "kind": "stack_samples",
      "count": 5,
      "similarity": 0.98,
      "ref": "evidence/cmd-456/stacks.json"
    }
  ]
}
```

### Remediation Templates

For each classification category, the system provides **canonical remediation suggestions**:

| Category          | Remediation Actions                                                                                    | Evidence Markers                                               |
| ----------------- | ------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------- |
| **interactive**   | Add `--yes`/`-y` flag; Set `CI=true` env; Pipe from `/dev/null`; Use `expect`                          | `read(0,...)` syscall; TTY fd; prompt-like output              |
| **network**       | Add `--timeout` flag; Check host/port connectivity; Disable flaky integration tests; Add retry/backoff | `connect`/`recv` blocked; `SYN-SENT` state; rising retransmits |
| **busyloop**      | Reduce parallelism; Add iteration limits; Inspect hot loop frame; Run with profiler                    | High CPU + identical stacks across samples                     |
| **deadlock**      | Print thread dump; Reduce concurrency; Fix lock ordering; Enable verbose lock logging                  | Circular wait chain (WCT); Multiple threads in `futex` wait    |
| **io_stall**      | Increase disk I/O timeout; Check storage health; Reduce concurrent I/O; Use async I/O                  | `read`/`write` blocked on file; no disk activity               |
| **resource_wait** | Increase semaphore/limit; Check for leaked resources; Reduce concurrency                               | Blocked on semaphore/event; resource exhaustion in stats       |

### Interactive Process Background Management

When a process is classified as `interactive` (waiting for user input), termination is not the only option. Since all processes are launched under our passthrough PTY recorder (see [Command Execution Tracing](Command-Execution-Tracing.md)), we can **move the process to the background** and give the agent the opportunity to interact with it.

#### Strategy

1. **Preserve the process**: Instead of terminating, move the process to a managed background state.
2. **Simulate completion**: Return a synthetic non-zero exit code to the agent, signaling that the command did not complete normally.
3. **Provide interaction commands**: Tell the agent about tmux-like commands to interact with the backgrounded process.
4. **Auto-terminate on timeout**: If the agent doesn't engage within a configurable timeout, terminate the process automatically.

#### Agent-Visible Response (Interactive Background)

```
[AH-ANTI-HALT] Process moved to background - waiting for input
--------------------------------------------------------------------------------

COMMAND: npm init
COMMAND ID: cmd-456
PID: 12345

CLASSIFICATION: interactive (confidence: 95%)

The process is waiting for user input and has been moved to the background.
You can interact with it using the following commands:

VIEW CURRENT STATE:
  ah agent pty-snapshot cmd-456

SEND INPUT TO PROCESS:
  ah agent send-keys cmd-456 "my-package-name"
  ah agent send-keys cmd-456 --enter              # Send Enter key
  ah agent send-keys cmd-456 --ctrl-c             # Send Ctrl+C
  ah agent send-keys cmd-456 "y" --enter          # Send "y" followed by Enter

TERMINATE PROCESS:
  ah agent kill cmd-456

LAST OUTPUT:
  package name: (my-project) _

NOTE: This process will be automatically terminated in 5 minutes if not
interacted with. Use 'ah agent kill cmd-456' to terminate it immediately,
or interact with it using the commands above.

RECOMMENDED ALTERNATIVES (to avoid interactive prompts):
  1. Use non-interactive mode: npm init -y
  2. Set CI environment: CI=true npm init
--------------------------------------------------------------------------------

Exit code: 130 (simulated - process backgrounded)
```

#### Implementation

TODO: This should be grounded better in the implementation details of the passthrough recorder

```rust
fn handle_interactive_halt(
    cmd: &Command,
    evidence: &HangEvidenceBundle,
    config: &AntiHaltingConfig,
) -> HaltMitigationResult {
    // Don't terminate - move to background management
    let background_id = background_manager.register(cmd.id(), cmd.process_group());

    // Set auto-termination timer
    background_manager.set_timeout(
        background_id,
        config.interactive_background_timeout,
    );

    // Generate synthetic response for agent
    HaltMitigationResult {
        action: MitigationAction::Backgrounded {
            command_id: cmd.id(),
            timeout: config.interactive_background_timeout,
        },
        synthetic_exit_code: 130, // Similar to Ctrl+C
        synthetic_output: format_interactive_background_message(cmd, evidence),
        process_preserved: true,
    }
}
```

#### Background Process Manager

The background process manager tracks processes that have been moved to background state:

```rust
struct BackgroundProcessManager {
    /// Active background processes by command ID
    processes: HashMap<CommandId, BackgroundProcess>,
    /// PTY recorder references for snapshot/input
    pty_recorders: HashMap<CommandId, PtyRecorderHandle>,
}

struct BackgroundProcess {
    command_id: CommandId,
    process_group: ProcessGroup,
    started_at: Instant,
    backgrounded_at: Instant,
    timeout: Duration,
    last_interaction: Instant,
}

impl BackgroundProcessManager {
    /// Get current PTY snapshot (visible terminal state)
    fn pty_snapshot(&self, cmd_id: &CommandId) -> Result<PtySnapshot> {
        let recorder = self.pty_recorders.get(cmd_id)
            .ok_or(Error::ProcessNotFound)?;
        recorder.snapshot()
    }

    /// Send keys to the process's PTY
    fn send_keys(&mut self, cmd_id: &CommandId, keys: &KeySequence) -> Result<()> {
        let recorder = self.pty_recorders.get_mut(cmd_id)
            .ok_or(Error::ProcessNotFound)?;

        // Reset timeout on interaction
        if let Some(proc) = self.processes.get_mut(cmd_id) {
            proc.last_interaction = Instant::now();
        }

        recorder.write_input(keys.to_bytes())
    }

    /// Terminate a background process
    fn kill(&mut self, cmd_id: &CommandId) -> Result<()> {
        if let Some(proc) = self.processes.remove(cmd_id) {
            proc.process_group.terminate()?;
            self.pty_recorders.remove(cmd_id);
        }
        Ok(())
    }

    /// Periodic cleanup of timed-out processes
    fn cleanup_expired(&mut self) {
        let now = Instant::now();
        let expired: Vec<_> = self.processes.iter()
            .filter(|(_, p)| now.duration_since(p.last_interaction) > p.timeout)
            .map(|(id, _)| id.clone())
            .collect();

        for cmd_id in expired {
            let _ = self.kill(&cmd_id);
            log::info!("Auto-terminated background process {cmd_id} due to timeout");
        }
    }
}
```

#### CLI Commands for Background Process Interaction

```
ah agent pty-snapshot <COMMAND_ID>

DESCRIPTION
  Display the current PTY state of a backgrounded process. Shows what the
  process would display if it were in the foreground.

OPTIONS
  --json                       Output as JSON with cursor position and attributes
  --rows <N>                   Number of rows to display (default: 24)
  --cols <N>                   Number of columns (default: 80)
```

```
ah agent send-keys <COMMAND_ID> [KEYS]

DESCRIPTION
  Send keystrokes to a backgrounded process's PTY.

OPTIONS
  --enter                      Append Enter key after KEYS
  --ctrl-c                     Send Ctrl+C (SIGINT)
  --ctrl-d                     Send Ctrl+D (EOF)
  --ctrl-z                     Send Ctrl+Z (SIGTSTP)
  --escape                     Send Escape key
  --tab                        Send Tab key

EXAMPLES
  ah agent send-keys cmd-456 "y"          # Send 'y'
  ah agent send-keys cmd-456 "y" --enter  # Send 'y' followed by Enter
  ah agent send-keys cmd-456 --ctrl-c     # Send Ctrl+C to interrupt
  ah agent send-keys cmd-456 --enter      # Just send Enter
```

```
ah agent kill <COMMAND_ID>

DESCRIPTION
  Terminate a backgrounded process immediately.
```

```
ah agent list-background

DESCRIPTION
  List all currently backgrounded processes.

OPTIONS
  --json                       Output as JSON
```

#### Configuration

```toml
[anti_halting.interactive_background]
# Enable background management for interactive processes
enabled = true

# Timeout before auto-terminating backgrounded processes
timeout = "5m"

# Maximum number of concurrent backgrounded processes
max_concurrent = 10

# Whether to show recommended alternatives in the message
show_alternatives = true
```

### Mitigation Actions

Once a halt is diagnosed, the system takes action based on the classification:

1. **Freeze the process group** (if supported) for consistent state capture.
2. **Complete diagnostic capture** to the configured level.
3. **For interactive processes**: Use [Interactive Process Background Management](#interactive-process-background-management) if enabled, otherwise terminate.
4. **For non-interactive halts**: **Terminate the stuck process tree** using the process group mechanism (cgroup.kill / Job Object close / SIGTERM+SIGKILL).
5. **Generate synthetic error output** with the evidence bundle:

```
[AH-ANTI-HALT] Command execution timeout after 300s
--------------------------------------------------------------------------------

COMMAND: npm test
PID: 12345 (and 3 child processes)
DIAGNOSTIC LEVEL: L2

CLASSIFICATION: interactive (confidence: 95%)

EVIDENCE:
  - Thread 12346 blocked on read(0, ...) for 298s
  - FD 0 is a TTY device (/dev/pts/0)
  - Last output: "? Continue? (y/n): "
  - 5 stack samples show identical frames (busyloop excluded)

RECOMMENDED ACTIONS:
  1. Add non-interactive flag:
     npm test -- --ci

  2. Set CI environment variable:
     CI=true npm test

  3. Pipe stdin from /dev/null:
     npm test < /dev/null

PROCESS TREE:
  12345 npm test
  └─12346 node /project/node_modules/.bin/jest

FULL EVIDENCE: .ah/diagnostics/cmd-456/evidence.json
--------------------------------------------------------------------------------
```

5. **Inject feedback into agent context** via the session's input mechanism.
6. **Emit SSE events** for UI and supervisor consumption (TODO: the only goal here is to notify the UI that the anti-halting measure has taken place, so the UI can visualize this in the agent activity TUI):
   - `anti_halt.triggered` — Initial detection
   - `anti_halt.diagnostic_level_completed` — Each diagnostic level completion
   - `anti_halt.classified` — Final classification with evidence
   - `anti_halt.mitigated` — Process terminated, feedback injected
   - `anti_halt.backgrounded` — Interactive process moved to background (includes command_id, timeout)
   - `background_process.keys_sent` — Keys sent to backgrounded process
   - `background_process.terminated` — Backgrounded process terminated (manual or timeout)
   - `background_process.completed` — Backgrounded process exited naturally after interaction

### Diagnostic Agent Integration

For complex or ambiguous cases (confidence < 70%), a specialized Diagnostic Agent can be launched.

**Safety Contract:** Diagnostic agents can invent causes or recommend risky actions. The output must be constrained:

```yaml
diagnostic_agent:
  model: haiku  # Fast, low-cost model for quick analysis
  timeout: 30s
  context:
    - hang_evidence_bundle: true
    - recent_output: 1000_lines
    - related_source_files: true
  task: |
    Analyze the HangEvidenceBundle and determine the likely cause.

    OUTPUT REQUIREMENTS:
    1. Provide a RANKED list of hypotheses with evidence pointers
       - Each hypothesis must cite specific evidence_markers from the bundle
       - Assign confidence [0.0-1.0] to each hypothesis

    2. Suggest ONLY low-risk remediations by default:
       - SAFE: Add flags (--yes, --timeout), set env vars, pipe from /dev/null
       - SAFE: Retry with backoff, switch to alternate mirror
       - RISKY (requires approval): Delete caches, reset state, modify configs
       - FORBIDDEN: rm -rf, find /, unbounded operations

    3. If suggesting risky actions, tag them explicitly:
       - risk_level: "high"
       - requires_approval: true
       - rollback_command: "..."

    4. Provide a "next diagnostic command" that is:
       - Bounded in output (no unbounded find/ls -R)
       - Read-only when possible
       - Time-limited

  output_schema:
    hypotheses:
      - cause: string
        confidence: float
        evidence: [string]
    safe_remediations: [string]
    risky_remediations:
      - action: string
        risk_level: "medium" | "high"
        requires_approval: bool
        rollback: string
    next_diagnostic: string
```

### Output Guard (Context Overflow Prevention)

Agent context overflow is a major cause of long-horizon failures. Commands that dump large amounts of output (directory listings, log files, build output) can:

1. Overflow the agent's context window
2. Cause truncation that breaks internal state
3. Lead to infinite loops when the agent retries

**Output Guard** intercepts excessive output, saves it to a file, and provides the agent with a summary + file path.

**Trigger Conditions:**

| Condition              | Threshold                            | Action                  |
| ---------------------- | ------------------------------------ | ----------------------- |
| Total output too large | >10,000 lines or 1MB                 | Save to file, summarize |
| Line rate too high     | >1000 lines/sec sustained            | Save to file, summarize |
| Log dump detected      | `cat *.log`, `tail -f` without limit | Save to file, summarize |

**Behavior:**

1. **Stream output normally** until threshold approached
2. **Save full output to file** at `.ah/output/<command_id>.log`
3. **Replace remaining output** with summary + file path
4. **Command continues running** (not terminated unless also stuck)

**Agent-Visible Response:**

```
[AH-OUTPUT-GUARD] Output exceeded limit (15,847 lines)

COMMAND: find . -name "*.rs"
EXIT CODE: 0

OUTPUT SAVED TO: .ah/output/cmd-456-find.log (487 KB, 15,847 lines)

OUTPUT SUMMARY (first 20 + last 10 lines preserved above):
  - Total lines: 15,847
  - Unique directories: 234
  - Top directories by count:
    ./target/debug/deps/ (8,203 lines)
    ./crates/ (4,892 lines)
    ./tests/ (1,412 lines)

TO VIEW FULL OUTPUT:
  - First 100 lines:  head -100 .ah/output/cmd-456-find.log
  - Last 100 lines:   tail -100 .ah/output/cmd-456-find.log
  - Search in output: grep "pattern" .ah/output/cmd-456-find.log
  - View specific range: sed -n '500,600p' .ah/output/cmd-456-find.log

RECOMMENDED ALTERNATIVES (for future runs):
  1. Limit depth: find . -name "*.rs" -maxdepth 3
  2. Use fd with limits: fd -e rs --max-results 100
  3. Search specific dir: find crates/ -name "*.rs"
```

**Implementation:**

The OutputGuard is anti-halting infrastructure and must be **panic-proof**. File I/O errors should never cause the run to halt. The implementation uses graceful degradation: if file operations fail, it falls back to truncation-only mode.

```rust
struct OutputGuard {
    config: OutputGuardConfig,
    /// Total bytes seen (not stored in memory after redirect)
    total_bytes: usize,
    /// Total lines seen
    total_lines: usize,
    /// Ring buffer for head preview (first N lines)
    head_buffer: VecDeque<u8>,
    head_lines_captured: usize,
    /// Ring buffer for tail preview (last N lines)
    tail_buffer: VecDeque<u8>,
    /// File handle for overflow output (None = not yet redirected or failed)
    file_handle: Option<File>,
    /// Path where overflow is being written
    output_path: Option<PathBuf>,
    /// Current state
    state: OutputGuardState,
    /// Error encountered during file operations (for reporting)
    io_error: Option<String>,
}

enum OutputGuardState {
    /// Streaming normally, under threshold
    Streaming,
    /// Threshold exceeded, redirecting to file
    Redirecting,
    /// File I/O failed, truncating only (degraded mode)
    TruncateOnly,
}

impl OutputGuard {
    /// Process a chunk of output. This function is infallible - errors are
    /// handled internally via graceful degradation.
    fn process_chunk(&mut self, chunk: &[u8]) -> OutputAction {
        // Always track totals
        self.total_bytes += chunk.len();
        self.total_lines += chunk.iter().filter(|&&b| b == b'\n').count();

        match self.state {
            OutputGuardState::Streaming => {
                // Capture head lines until we have enough
                if self.head_lines_captured < self.config.preview_head_lines {
                    self.capture_head_lines(chunk);
                }

                // Always maintain tail buffer (ring buffer, fixed size)
                self.update_tail_buffer(chunk);

                // Check if we should redirect
                if self.should_redirect() {
                    self.transition_to_redirect()
                } else {
                    OutputAction::PassThrough
                }
            }

            OutputGuardState::Redirecting => {
                // Update tail buffer
                self.update_tail_buffer(chunk);

                // Try to write to file; if it fails, degrade gracefully
                if let Some(ref mut handle) = self.file_handle {
                    if let Err(e) = handle.write_all(chunk) {
                        self.io_error = Some(format!("Write failed: {}", e));
                        self.state = OutputGuardState::TruncateOnly;
                        // Continue in truncate mode - don't return error
                    }
                }
                OutputAction::Suppressed
            }

            OutputGuardState::TruncateOnly => {
                // File I/O failed; just track stats and tail, discard the rest
                self.update_tail_buffer(chunk);
                OutputAction::Suppressed
            }
        }
    }

    fn transition_to_redirect(&mut self) -> OutputAction {
        let path = self.generate_output_path();

        // Attempt to create file - graceful degradation on failure
        match File::create(&path) {
            Ok(mut file) => {
                // Write head buffer to file
                if let Err(e) = file.write_all(self.head_buffer.make_contiguous()) {
                    self.io_error = Some(format!("Initial write failed: {}", e));
                    self.state = OutputGuardState::TruncateOnly;
                    return OutputAction::Redirect {
                        path: None,
                        summary: self.generate_summary(),
                        degraded: true,
                    };
                }

                self.file_handle = Some(file);
                self.output_path = Some(path.clone());
                self.state = OutputGuardState::Redirecting;

                OutputAction::Redirect {
                    path: Some(path),
                    summary: self.generate_summary(),
                    degraded: false,
                }
            }
            Err(e) => {
                // File creation failed - degrade to truncate-only
                self.io_error = Some(format!("File creation failed: {}", e));
                self.state = OutputGuardState::TruncateOnly;

                OutputAction::Redirect {
                    path: None,
                    summary: self.generate_summary(),
                    degraded: true,
                }
            }
        }
    }

    /// Ring buffer update for tail preview - constant memory usage
    fn update_tail_buffer(&mut self, chunk: &[u8]) {
        let max_tail_bytes = self.config.preview_tail_lines * 200; // ~200 bytes/line estimate

        for &byte in chunk {
            if self.tail_buffer.len() >= max_tail_bytes {
                // Remove oldest bytes until we hit a newline (keep complete lines)
                while self.tail_buffer.len() >= max_tail_bytes {
                    if self.tail_buffer.pop_front() == Some(b'\n') {
                        break;
                    }
                }
            }
            self.tail_buffer.push_back(byte);
        }
    }

    fn finalize(&mut self) -> OutputSummary {
        // Flush and close file handle
        if let Some(ref mut handle) = self.file_handle {
            let _ = handle.flush(); // Ignore flush errors at finalize
        }

        OutputSummary {
            path: self.output_path.clone(),
            total_lines: self.total_lines,
            total_bytes: self.total_bytes,
            preview_head: self.extract_head_lines(),
            preview_tail: self.extract_tail_lines(),
            analysis: self.analyze_content(),
            degraded: self.state == OutputGuardState::TruncateOnly,
            io_error: self.io_error.clone(),
        }
    }
}

enum OutputAction {
    /// Output passes through to agent context
    PassThrough,
    /// Output redirected to file; includes summary for agent
    Redirect {
        path: Option<PathBuf>,  // None if file creation failed
        summary: String,
        degraded: bool,         // True if operating in truncate-only mode
    },
    /// Output suppressed (after redirect started)
    Suppressed,
}
```

**Configuration:**

```toml
[anti_halting.output_guard]
enabled = true
max_lines = 10000
max_bytes = 1048576  # 1MB
line_rate_limit = 1000  # lines/sec
output_dir = ".ah/output"

# Lines to preserve in agent context (head + tail)
preview_head_lines = 20
preview_tail_lines = 10

# Patterns that trigger early warning (before threshold)
warn_patterns = ["ls -R", "find . ", "tree", "cat *.log"]

# Patterns that are immediately redirected (dangerous)
immediate_redirect_patterns = ["find / ", "ls -laR /", "cat /var/log"]

# Retention policy for saved output files
retention_hours = 24
max_total_size = "1GB"
```

### Agent Loop Detector

Beyond OS-level hangs, agents can get stuck in **behavioral loops**: repeatedly trying the same failing approach, reading the same files, or running the same tests.

**Detection Signals:**

The system maintains a rolling window of:

- Last K commands + content hashes
- Last K files read (+ line ranges)
- Last K test runs (same failing tests)

**Loop Detection Rules:**

| Pattern               | Threshold                     | Classification |
| --------------------- | ----------------------------- | -------------- |
| Same command repeated | >3 times with <5% diff        | `command_loop` |
| Same file ranges read | >3 times without edits        | `read_loop`    |
| Same test failures    | >2 runs with identical output | `test_loop`    |
| Alternating commands  | A→B→A→B pattern >2 cycles     | `oscillation`  |

**Intervention Response:**

```
[AH-LOOP-DETECTOR] Repeated pattern detected

PATTERN: command_loop
EVIDENCE:
  - Command "cargo test --package auth" executed 4 times
  - Same 3 tests failing each time:
    - test_token_refresh
    - test_session_expiry
    - test_concurrent_auth
  - No code changes between runs

ANALYSIS:
  You appear to be re-running the same failing tests without making changes.
  The test failures may indicate a deeper issue that requires investigation.

SUGGESTED ALTERNATIVES:
  1. Read the failing test code to understand what it expects
  2. Add debug logging to the tested function
  3. Run a single failing test with --nocapture for more output
  4. Search for similar patterns in passing tests

DIAGNOSTIC COMMAND (bounded):
  cargo test test_token_refresh -- --nocapture 2>&1 | head -100
```

**Configuration:**

```toml
[anti_halting.loop_detector]
enabled = true
window_size = 20  # commands to track
command_repeat_threshold = 3
file_read_repeat_threshold = 3
test_repeat_threshold = 2
min_diff_percent = 5  # below this, commands are "same"
```

### Agent Thinking Stall Detector

The command-level loop detector catches agents retrying the same operations. But agents can also stall at a higher level: **repeatedly planning, reflecting, or deliberating without taking meaningful actions**. This manifests as:

- Long sequences of "thinking" messages with no tool calls
- Reading files without making edits
- Gathering information without updating the status file
- Verbose reasoning that circles back to the same conclusions

This requires a **supervisor-level watchdog** that monitors for absence of meaningful state changes.

**Stall Detection Signals:**

| Signal                | Source                   | Stall Indicator                               |
| --------------------- | ------------------------ | --------------------------------------------- |
| File edit activity    | Workspace diff           | No file modifications for N minutes           |
| Status file updates   | `.status.org` mtime      | No milestone/deliverable progress             |
| Evidence accumulation | Session recording        | No new test results or diagnostic findings    |
| Tool call rate        | Agent message stream     | Low or zero tool usage despite active session |
| Reasoning pattern     | Message content analysis | Circular reasoning, repeated phrases          |

**Stall Detection Algorithm:**

```rust
struct ThinkingStallDetector {
    /// Last time a meaningful state change occurred
    last_meaningful_change: Instant,
    /// Tracked state for change detection
    state: WorkspaceState,
    /// Configuration
    config: StallDetectorConfig,
}

struct WorkspaceState {
    /// Hash of all tracked file contents
    file_content_hash: u64,
    /// Status file deliverable checkbox count
    completed_deliverables: usize,
    /// Status file verification passing count
    passing_tests: usize,
    /// Accumulated evidence artifacts
    evidence_count: usize,
    /// Recent tool calls (last N)
    recent_tool_calls: VecDeque<ToolCallSummary>,
}

impl ThinkingStallDetector {
    fn check(&mut self, current: &WorkspaceState, session: &SessionState) -> Option<StallIntervention> {
        let now = Instant::now();
        let elapsed_since_change = now.duration_since(self.last_meaningful_change);

        // Check for meaningful state changes
        let has_file_changes = current.file_content_hash != self.state.file_content_hash;
        let has_progress = current.completed_deliverables > self.state.completed_deliverables
            || current.passing_tests > self.state.passing_tests;
        let has_new_evidence = current.evidence_count > self.state.evidence_count;
        let has_tool_activity = current.recent_tool_calls.len() > self.state.recent_tool_calls.len();

        if has_file_changes || has_progress || has_new_evidence {
            // Meaningful change detected, reset timer
            self.last_meaningful_change = now;
            self.state = current.clone();
            return None;
        }

        // No meaningful changes - check thresholds
        if elapsed_since_change > self.config.stall_timeout {
            // Analyze the nature of the stall
            let stall_type = self.classify_stall(session);
            return Some(self.create_intervention(stall_type, elapsed_since_change));
        }

        // Warning threshold - emit advisory but don't intervene yet
        if elapsed_since_change > self.config.warning_timeout {
            log::warn!(
                "Agent has not made meaningful progress for {:?}",
                elapsed_since_change
            );
        }

        None
    }

    fn classify_stall(&self, session: &SessionState) -> StallType {
        let recent_messages = session.recent_agent_messages(10);

        // Check for circular reasoning patterns
        if self.detect_circular_reasoning(&recent_messages) {
            return StallType::CircularReasoning;
        }

        // Check for information gathering without action
        let read_count = recent_messages.iter()
            .filter(|m| m.has_read_tool_call())
            .count();
        let edit_count = recent_messages.iter()
            .filter(|m| m.has_edit_tool_call())
            .count();

        if read_count > 5 && edit_count == 0 {
            return StallType::AnalysisParalysis;
        }

        // Check for low tool usage (verbose thinking)
        let tool_call_rate = session.tool_calls_per_minute();
        if tool_call_rate < 0.5 {
            return StallType::ExcessiveDeliberation;
        }

        StallType::Unknown
    }

    fn create_intervention(&self, stall_type: StallType, duration: Duration) -> StallIntervention {
        StallIntervention {
            stall_type,
            duration,
            message: self.format_reanchor_message(stall_type),
            forced_action: self.suggest_diagnostic_action(stall_type),
        }
    }
}
```

**Re-Anchor Intervention:**

When a stall is detected, the supervisor injects a structured "re-anchor" message that:

1. Restates the current goal from the status file
2. Lists open deliverables and outstanding tasks
3. Summarizes what has been tried
4. Forces a bounded diagnostic action

```
[AH-THINKING-STALL] No meaningful progress detected

You have been working for 12 minutes without:
  - Modifying any files
  - Updating the status file
  - Producing new test results or evidence

STALL TYPE: analysis_paralysis
  You appear to be gathering information without taking action.

CURRENT GOAL (from .status.org):
  Milestone M3: Implement OAuth token refresh
  Deliverable: Token rotation persistence (not started)

OPEN TASKS:
  - [ ] Store rotated refresh tokens in session state
  - [ ] Add token rotation detection in refresh flow
  - [ ] Write test for multi-refresh scenario

WHAT YOU'VE TRIED (last 10 minutes):
  - Read src/auth/refresh.rs (3 times)
  - Read src/session/state.rs (2 times)
  - No edits attempted

REQUIRED ACTION:
  You must now take ONE of these bounded actions:

  1. EDIT: Make a small, testable change to one file
     Suggested: Add a `rotated_token` field to SessionState

  2. TEST: Run a specific test to gather concrete feedback
     Suggested: cargo test test_token_refresh -- --nocapture 2>&1 | head -50

  3. ASK: If you are blocked, state specifically what you need
     Example: "I need to understand how SessionState is persisted"

  Choose one action and execute it in your next response.
```

**Forced Diagnostic Actions:**

For each stall type, suggest a bounded action that will produce concrete feedback:

| Stall Type               | Forced Action                                             | Rationale                           |
| ------------------------ | --------------------------------------------------------- | ----------------------------------- |
| `circular_reasoning`     | Write a bulleted summary of the problem to a scratch file | Externalizing forces clarity        |
| `analysis_paralysis`     | Make smallest possible edit and run tests                 | Break the analysis loop with action |
| `excessive_deliberation` | Run a diagnostic command with bounded output              | Get concrete data to reason about   |
| `unknown`                | Update status file with current understanding             | Force articulation of state         |

**Configuration:**

```toml
[anti_halting.thinking_stall]
enabled = true

# Time without meaningful changes before warning
warning_timeout = "5m"

# Time without meaningful changes before intervention
stall_timeout = "10m"

# What counts as "meaningful change"
track_file_edits = true
track_status_updates = true
track_evidence_accumulation = true
track_tool_call_rate = true

# Minimum tool calls per minute to not be considered "excessive deliberation"
min_tool_call_rate = 0.5

# Files to monitor for edits (glob patterns)
monitored_paths = ["src/**", "crates/**", "tests/**"]

# Exclude from monitoring (e.g., logs, temp files)
excluded_paths = [".ah/**", "target/**", "node_modules/**"]
```

**SSE Events:**

- `thinking_stall.warning` — Approaching stall timeout, no intervention yet
- `thinking_stall.detected` — Stall confirmed, intervention triggered
- `thinking_stall.reanchored` — Re-anchor message injected
- `thinking_stall.resolved` — Agent resumed meaningful progress

### Progress-Aware Timeouts

Static `long_running_patterns` matching is brittle (wrappers like `make test` or `just test` won't match). Replace with **progress-aware adaptive timeouts**.

**Progress Signals:**

| Signal           | Source                                          | Indicates             | Cross-Platform |
| ---------------- | ----------------------------------------------- | --------------------- | -------------- |
| CPU utilization  | `/proc/<pid>/stat`, cgroup, `GetProcessTimes`   | Active computation    | Yes            |
| I/O activity     | `/proc/<pid>/io` deltas, `GetProcessIoCounters` | Reading/writing       | Yes            |
| Output rate      | stdout/stderr bytes/sec                         | Producing results     | Yes            |
| File changes     | inotify/fanotify, `ReadDirectoryChangesW`       | Modifying workspace   | Yes            |
| Network activity | `sock_diag`, `GetTcpTable2`                     | Downloading/uploading | Yes            |
| Syscall rate     | `/proc/<pid>/syscall` sampling, ETW             | Kernel interaction    | Yes            |

**Negative Progress Signals (Stuck Indicators):**

| Signal                     | Detection                      | Indicates               |
| -------------------------- | ------------------------------ | ----------------------- |
| High CPU + low syscalls    | CPU >80%, syscall rate <10/sec | Busy loop (spinning)    |
| Stable stack samples       | 3+ identical stacks over 500ms | Stuck in same code path |
| Stable instruction pointer | IP unchanged across samples    | Tight infinite loop     |
| Zero I/O + zero output     | No bytes for >30s              | Completely stalled      |

**Adaptive Timeout Algorithm:**

The algorithm uses **EWMA (Exponential Weighted Moving Average)** over rolling windows to smooth out transient spikes (spinners, periodic status lines) and detect genuine forward progress.

```rust
/// Rolling window for progress signal smoothing
struct ProgressWindow {
    /// EWMA smoothing factor (0.0-1.0, higher = more weight to recent samples)
    alpha: f32,
    /// Smoothed values for each signal
    cpu_ewma: f32,
    io_bytes_ewma: f32,
    output_bytes_ewma: f32,
    file_changes_ewma: f32,
    network_bytes_ewma: f32,
    syscall_rate_ewma: f32,
    /// Stack sample history for stability detection
    recent_stacks: VecDeque<StackFingerprint>,
}

impl ProgressWindow {
    fn update(&mut self, sample: &ProgressSample) {
        // EWMA: new_value = α * current + (1-α) * previous
        self.cpu_ewma = self.alpha * sample.cpu_percent + (1.0 - self.alpha) * self.cpu_ewma;
        self.io_bytes_ewma = self.alpha * sample.io_bytes_delta as f32
            + (1.0 - self.alpha) * self.io_bytes_ewma;
        self.output_bytes_ewma = self.alpha * sample.output_bytes_delta as f32
            + (1.0 - self.alpha) * self.output_bytes_ewma;
        self.file_changes_ewma = self.alpha * sample.file_changes as f32
            + (1.0 - self.alpha) * self.file_changes_ewma;
        self.network_bytes_ewma = self.alpha * sample.network_bytes_delta as f32
            + (1.0 - self.alpha) * self.network_bytes_ewma;
        self.syscall_rate_ewma = self.alpha * sample.syscall_rate
            + (1.0 - self.alpha) * self.syscall_rate_ewma;

        // Track stack samples for stability detection
        self.recent_stacks.push_back(sample.stack_fingerprint.clone());
        if self.recent_stacks.len() > 5 {
            self.recent_stacks.pop_front();
        }
    }
}

fn should_timeout(cmd: &Command, elapsed: Duration, config: &TimeoutConfig) -> TimeoutDecision {
    let assessment = assess_progress(cmd);

    // Skip stuck detection during startup phase
    if elapsed < config.min_runtime_before_stuck_check {
        return TimeoutDecision::Continue;
    }

    // PRIORITY 1: Detect busy loops early (high CPU but no useful work)
    // This is a first-class negative signal, not just a diagnostic category
    if assessment.is_busy_loop {
        return TimeoutDecision::DiagnoseEarly {
            reason: "busy loop detected: high CPU with no syscalls or I/O",
            confidence: assessment.busy_loop_confidence,
        };
    }

    // PRIORITY 2: Detect complete stalls (no activity at all)
    if assessment.is_completely_stalled {
        return TimeoutDecision::DiagnoseEarly {
            reason: "process stalled: no CPU, I/O, or output activity",
            confidence: assessment.stall_confidence,
        };
    }

    // PRIORITY 3: Extend deadline if making genuine forward progress
    if assessment.forward_progress_score > config.progress_threshold
        && elapsed < config.max_extended_timeout
    {
        return TimeoutDecision::Extend {
            reason: assessment.dominant_activity,
            new_deadline: Instant::now() + config.extension_increment,
        };
    }

    // PRIORITY 4: Diagnose if low progress with stable state
    if assessment.forward_progress_score < config.stuck_threshold
        && assessment.state_is_stable
    {
        return TimeoutDecision::DiagnoseEarly {
            reason: "no forward progress detected",
            confidence: assessment.stuck_confidence,
        };
    }

    // Default: timeout if base_timeout exceeded
    if elapsed >= config.base_timeout {
        TimeoutDecision::Timeout
    } else {
        TimeoutDecision::Continue
    }
}

fn assess_progress(cmd: &Command) -> ProgressAssessment {
    let window = &cmd.progress_window;

    // Busy loop detection: high CPU + near-zero syscalls + stable stacks
    let high_cpu = window.cpu_ewma > 80.0;
    let low_syscalls = window.syscall_rate_ewma < 10.0;
    let stable_stacks = window.recent_stacks.iter().all(|s| s == window.recent_stacks.back().unwrap());
    let is_busy_loop = high_cpu && low_syscalls && stable_stacks;
    let busy_loop_confidence = if is_busy_loop {
        // Higher confidence with more consistent samples
        0.7 + 0.1 * (window.recent_stacks.len() as f32 / 5.0)
    } else {
        0.0
    };

    // Complete stall detection: nothing happening at all
    let no_cpu = window.cpu_ewma < 1.0;
    let no_io = window.io_bytes_ewma < 100.0;
    let no_output = window.output_bytes_ewma < 1.0;
    let no_network = window.network_bytes_ewma < 100.0;
    let is_completely_stalled = no_cpu && no_io && no_output && no_network;

    // Forward progress scoring: weighted by signal reliability
    // - File changes are strongest signal (actual work product)
    // - I/O and network indicate data movement
    // - Output alone is weak (could be spinners)
    // - CPU alone is NOT progress (could be busy loop)
    let file_progress = (window.file_changes_ewma > 0.0) as u8 as f32 * 0.4;
    let io_progress = (window.io_bytes_ewma > 1024.0) as u8 as f32 * 0.25;
    let network_progress = (window.network_bytes_ewma > 1024.0) as u8 as f32 * 0.20;
    let output_progress = (window.output_bytes_ewma > 100.0) as u8 as f32 * 0.10;
    // CPU only contributes if accompanied by syscalls (not a busy loop)
    let cpu_with_syscalls = (window.cpu_ewma > 5.0 && window.syscall_rate_ewma > 50.0) as u8 as f32 * 0.05;

    let forward_progress_score = file_progress + io_progress + network_progress
        + output_progress + cpu_with_syscalls;

    // Determine dominant activity for reporting
    let dominant_activity = if window.file_changes_ewma > 0.0 {
        "modifying files"
    } else if window.network_bytes_ewma > 10000.0 {
        "network transfer"
    } else if window.io_bytes_ewma > 10000.0 {
        "disk I/O"
    } else if window.output_bytes_ewma > 100.0 {
        "producing output"
    } else {
        "minimal activity"
    };

    ProgressAssessment {
        is_busy_loop,
        busy_loop_confidence,
        is_completely_stalled,
        stall_confidence: if is_completely_stalled { 0.9 } else { 0.0 },
        forward_progress_score,
        dominant_activity: dominant_activity.to_string(),
        state_is_stable: stable_stacks,
        stuck_confidence: if stable_stacks && forward_progress_score < 0.1 { 0.8 } else { 0.3 },
    }
}
```

**Configuration:**

```toml
[anti_halting.timeouts]
# Base timeout when no progress signals detected
base_timeout = "5m"

# Maximum timeout extension when progress is detected
max_extended_timeout = "30m"

# How much to extend deadline when progress detected
extension_increment = "60s"

# Forward progress score threshold for extending timeout (0.0-1.0)
progress_threshold = 0.3

# Progress score below which to diagnose early (0.0-1.0)
stuck_threshold = 0.1

# Minimum runtime before checking for stuck state (avoids startup false positives)
min_runtime_before_stuck_check = "30s"

# EWMA smoothing factor (0.0-1.0, higher = more responsive to recent samples)
ewma_alpha = 0.3

# Sample interval for progress signals
sample_interval = "500ms"

# Number of stack samples required for stable-stack detection
stable_stack_samples = 3
```

### Proactive Non-Interactive Defaults

Interactive prompts are one of the most frequent avoidable stalls. Instead of detecting and killing, **prevent** them by setting non-interactive defaults in the execution harness.

**Environment Variables (Always Set):**

```bash
# Universal
CI=1
PAGER=cat
TERM=dumb
EDITOR=cat
VISUAL=cat

# Git
GIT_TERMINAL_PROMPT=0
GIT_SSH_COMMAND="ssh -o BatchMode=yes"

# Package managers
DEBIAN_FRONTEND=noninteractive
NPM_CONFIG_YES=true
YARN_ENABLE_IMMUTABLE_INSTALLS=false
PIP_NO_INPUT=1
POETRY_NO_INTERACTION=1
CARGO_TERM_COLOR=never

# Cloud CLIs
AWS_PAGER=""
AZURE_CORE_NO_COLOR=1
```

**Stdin Handling:**

```rust
fn create_command_with_non_interactive(argv: &[String]) -> Command {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);

    // Set non-interactive environment
    for (key, value) in NON_INTERACTIVE_ENV.iter() {
        cmd.env(key, value);
    }

    // Default: pipe stdin from /dev/null unless allowlisted
    if !is_stdin_allowed(&argv[0]) {
        cmd.stdin(Stdio::null());
    }

    cmd
}

fn is_stdin_allowed(command: &str) -> bool {
    // Allowlist for commands that legitimately need stdin
    matches!(command, "python" | "node" | "ruby" | "sh" | "bash")
}
```

**Per-Command Non-Interactive Flags (Auto-Added):**

| Command Pattern         | Auto-Added Flags               |
| ----------------------- | ------------------------------ |
| `apt-get`, `apt`        | `-y --quiet`                   |
| `npm install`           | `--yes` (if npm 7+)            |
| `pip install`           | (uses PIP_NO_INPUT env)        |
| `git clone`, `git pull` | (uses GIT_TERMINAL_PROMPT env) |
| `docker pull`           | `--quiet`                      |
| `curl`                  | `-sS` (silent, show errors)    |

### Evidence Redaction Policy

`HangEvidenceBundle` artifacts may contain secrets. Apply redaction before storage.

**Redaction Patterns:**

```rust
const REDACTION_PATTERNS: &[(&str, &str)] = &[
    // API keys and tokens
    (r"(?i)(api[_-]?key|token|secret|password|passwd|pwd)\s*[=:]\s*\S+", "$1=[REDACTED]"),
    (r"Bearer\s+[A-Za-z0-9\-_]+\.[A-Za-z0-9\-_]+\.[A-Za-z0-9\-_]+", "Bearer [JWT_REDACTED]"),
    (r"ghp_[A-Za-z0-9]{36}", "[GITHUB_TOKEN_REDACTED]"),
    (r"sk-[A-Za-z0-9]{48}", "[OPENAI_KEY_REDACTED]"),
    (r"AKIA[A-Z0-9]{16}", "[AWS_KEY_REDACTED]"),

    // URLs with credentials
    (r"https?://[^:]+:[^@]+@", "https://[CREDENTIALS]@"),

    // Private IPs/hostnames (optional, configurable)
    (r"\b10\.\d{1,3}\.\d{1,3}\.\d{1,3}\b", "[PRIVATE_IP]"),
    (r"\b192\.168\.\d{1,3}\.\d{1,3}\b", "[PRIVATE_IP]"),
];
```

**Redaction Application:**

```rust
fn redact_evidence_bundle(bundle: &mut HangEvidenceBundle) {
    // Redact command arguments
    for proc in &mut bundle.process_tree {
        proc.cmdline = redact_strings(&proc.cmdline);
    }

    // Redact environment snapshot (if captured)
    if let Some(env) = &mut bundle.environment {
        *env = env.iter()
            .map(|(k, v)| (k.clone(), redact_value(k, v)))
            .collect();
    }

    // Redact recent output
    bundle.recent_output = redact_string(&bundle.recent_output);

    // Redact file paths that look like secrets
    for file in &mut bundle.artifacts {
        if looks_like_secret_path(&file.path) {
            file.path = "[SENSITIVE_PATH_REDACTED]".to_string();
            file.content = None;
        }
    }
}

fn looks_like_secret_path(path: &str) -> bool {
    let secret_patterns = [
        ".env", "credentials", "secrets", ".pem", ".key",
        "id_rsa", "id_ed25519", ".netrc", ".aws/credentials"
    ];
    secret_patterns.iter().any(|p| path.contains(p))
}
```

**Configuration:**

```toml
[anti_halting.redaction]
enabled = true
redact_env_vars = true
redact_credentials_in_urls = true
redact_private_ips = false  # May be needed for debugging
custom_patterns = [
    # Add project-specific patterns
    { pattern = "INTERNAL_API_KEY=\\S+", replacement = "INTERNAL_API_KEY=[REDACTED]" }
]
sensitive_paths = [".env", "credentials.json", "secrets/"]
```

### Configuration

```toml
# ah.toml - Anti-halting configuration
[anti_halting]
# Enable anti-halting detection
enabled = true

# Patterns indicating interactive prompts (regex) - used for classification
interactive_patterns = [
  "\\[y/n\\]",
  "\\[Y/n\\]",
  "\\(y/n\\)",
  "password:",
  "Password:",
  "passphrase:",
  "Passphrase:",
  "Press .* to continue",
  "Are you sure",
  "Enter to continue",
  "Continue\\?",
]

[anti_halting.timeouts]
# Base timeout when no progress signals detected
base_timeout = "5m"

# Maximum timeout extension when progress is detected
max_extended_timeout = "30m"

# How much to extend deadline when progress detected
extension_increment = "60s"

# Progress score threshold for extending timeout (0.0-1.0)
progress_threshold = 0.3

# Progress score below which to diagnose early (0.0-1.0)
stuck_threshold = 0.1

# Minimum runtime before checking for stuck state (avoids startup false positives)
min_runtime_before_stuck_check = "30s"

# EWMA smoothing factor (0.0-1.0, higher = more responsive to recent samples)
ewma_alpha = 0.3

# Sample interval for progress signals
sample_interval = "500ms"

# Number of stack samples required for stable-stack detection
stable_stack_samples = 3

[anti_halting.diagnostics]
# Diagnostic level: auto|L0|L1|L2|L3|L4
level = "auto"

# Hard cap on diagnostic time per incident
budget = "5s"

# Number of stack samples for busyloop/deadlock detection
stack_samples = 5

# Window for collecting stack samples
stack_sample_window = "250ms"

# Freeze process group before capture (Linux cgroup v2)
freeze_before_capture = true

# Capture network socket states
capture_network = true

# Capture open file descriptors
capture_open_fds = true

# Capture runtime-specific dumps (Python faulthandler, Node reports, JVM jcmd)
capture_runtime_dumps = true

# Store evidence bundle artifacts
store_artifacts = true
artifacts_dir = ".ah/diagnostics"

[anti_halting.diagnostic_agent]
# Enable diagnostic agent for complex/ambiguous cases
enabled = true

# Model for diagnostic agent
model = "haiku"

# Timeout for diagnostic agent analysis
timeout = "30s"

# Confidence threshold below which to invoke diagnostic agent
confidence_threshold = 0.7

[anti_halting.process_grouping]
# Linux: Use cgroup v2 for process grouping
linux_use_cgroup_v2 = true
linux_cgroup_root = "/sys/fs/cgroup/ah"

# Linux: Use pidfd for stable process identity
linux_use_pidfd = true

# Windows: Use Job Objects for process grouping
windows_use_job_objects = true
windows_kill_on_job_close = true
```

### Required Platform APIs Summary

The following APIs are **mandatory** for compliant anti-halting implementations:

#### Linux

| API                    | Purpose                               | Reference                                                                       |
| ---------------------- | ------------------------------------- | ------------------------------------------------------------------------------- |
| cgroup v2 filesystem   | Process grouping, freeze, kill, stats | [Kernel.org](https://www.kernel.org/doc/html/latest/admin-guide/cgroup-v2.html) |
| `pidfd_open(2)`        | Stable process handle                 | [man7.org](https://www.man7.org/linux/man-pages/man2/pidfd_open.2.html)         |
| `pidfd_send_signal(2)` | Race-free signaling                   | [man7.org](https://www.man7.org/linux/man-pages/man2/pidfd_send_signal.2.html)  |
| `/proc/<pid>/syscall`  | Current syscall info                  | [man7.org](https://www.man7.org/linux/man-pages/man5/proc_pid_syscall.5.html)   |
| `/proc/<pid>/wchan`    | Kernel wait channel                   | [man7.org](https://www.man7.org/linux/man-pages/man5/proc_pid_wchan.5.html)     |
| `/proc/<pid>/fdinfo/*` | FD metadata                           | [man7.org](https://www.man7.org/linux/man-pages/man5/proc_pid_fdinfo.5.html)    |
| `perf_event_open(2)`   | Stack sampling                        | [man7.org](https://www.man7.org/linux/man-pages/man2/perf_event_open.2.html)    |
| `sock_diag(7)`         | Socket state via netlink              | [man7.org](https://www.man7.org/linux/man-pages/man7/sock_diag.7.html)          |

#### macOS

| API                               | Purpose               | Reference                                                                                          |
| --------------------------------- | --------------------- | -------------------------------------------------------------------------------------------------- |
| `task_threads`                    | List threads          | [Apple Developer](https://developer.apple.com/documentation/kernel/1537751-task_threads/)          |
| `thread_info`                     | Thread state          | [Apple Developer](https://developer.apple.com/documentation/kernel/1418630-thread_info)            |
| `thread_get_state`                | Register state        | [Apple Developer](https://developer.apple.com/documentation/kernel/1418576-thread_get_state)       |
| `mach_vm_read_overwrite`          | Read stack memory     | [Apple Developer](https://developer.apple.com/documentation/kernel/1402127-mach_vm_read_overwrite) |
| `proc_pidinfo` / `proc_pidfdinfo` | FD/socket enumeration | [Apple Developer Forums](https://developer.apple.com/forums/thread/728731)                         |

#### Windows

| API                  | Purpose                         | Reference                                                                                                                    |
| -------------------- | ------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| Job Objects          | Process grouping, kill-on-close | [Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)                                    |
| Wait Chain Traversal | Deadlock detection              | [Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/debug/wait-chain-traversal)                                |
| `GetThreadWaitChain` | Thread wait chain               | [Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/api/wct/nf-wct-getthreadwaitchain)                         |
| `StackWalk64`        | Stack walking                   | [Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/api/dbghelp/nf-dbghelp-stackwalk64)                        |
| `PssCaptureSnapshot` | Process snapshotting            | [Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/api/processsnapshot/nf-processsnapshot-psscapturesnapshot) |

## Supervisor Agent

### Role and Responsibilities

The Supervisor Agent orchestrates long-horizon task execution by:

1. **Parsing Development Plans**: Understanding milestone structure from `.status.org` files.
2. **Launching Implementation Agents**: Starting coding sessions with appropriate context.
3. **Monitoring Progress**: Tracking milestone completion via verification criteria.
4. **Triggering Reviews**: Launching code review agents at milestone boundaries.
5. **Decision Making**: Proceeding to next milestone, requesting revisions, or escalating to humans.
6. **Research Coordination**: Initiating research workflows when agents face difficulties.

### Status File Integration

The supervisor orchestrates work through **status files** (`.status.org`) that track implementation progress. See [Status-Files.md](Status-Files.md) for the complete specification including document structure, mandatory properties, session update patterns, and linting requirements.

#### Implementation Agent Responsibility

Implementation agents are responsible for keeping status files up to date. This is achieved through a **standard prompt** that is automatically injected when agents work on long-horizon tasks:

```yaml
implementation_agent_prompt:
  context:
    - status_file: '{{status_file_path}}'
    - current_milestone: '{{current_milestone}}'
    - next_steps: '{{next_steps}}'

  instructions: |
    You are working on a long-horizon task tracked in {{status_file_path}}.

    CURRENT STATE:
    - Milestone: {{current_milestone}}
    - Next steps: {{next_steps}}

    YOUR RESPONSIBILITIES:
    1. Work on the deliverables listed in the current milestone
    2. Run verification tests and update their status (pending → passing/failing)
    3. Update Implementation Details as you make architectural decisions
    4. Add files to Key Source Files as you write code
    5. Add newly discovered tasks to Outstanding Tasks

    MANDATORY SESSION END:
    Before your session ends, you MUST update the status file:
    - Set `#+PROPERTY: next_steps` to what should be done next
    - Set `#+PROPERTY: last_updated` to today's date
    - Update verification test statuses based on test runs
    - Mark completed deliverables with [x]

    The supervisor agent will review your status file updates to decide
    whether to continue, launch code reviews, or advance to the next milestone.
```

This prompt ensures agents understand their obligation to maintain status file currency, enabling the supervisor to make informed decisions about task progression.

### Supervisor Decision Flow

```mermaid
flowchart TD
    start[Start Milestone] --> launch[Launch Implementation Agent]
    launch --> monitor[Monitor Execution]

    monitor --> halt_check{Anti-halt triggered?}
    halt_check -->|Yes| diagnose[Diagnose Issue]
    diagnose --> recoverable{Recoverable?}
    recoverable -->|Yes| inject_feedback[Inject Feedback]
    inject_feedback --> monitor
    recoverable -->|No| research_needed{Research helpful?}

    halt_check -->|No| complete_check{Agent completed?}
    complete_check -->|No| monitor
    complete_check -->|Yes| run_verification[Run Verification Tests]

    run_verification --> tests_pass{Tests pass?}
    tests_pass -->|No| analyze_failures[Analyze Failures]
    analyze_failures --> minor_issues{Minor fixes needed?}
    minor_issues -->|Yes| inject_feedback
    minor_issues -->|No| research_needed

    tests_pass -->|Yes| launch_reviews[Launch Code Review Agents]
    launch_reviews --> aggregate_reviews[Aggregate Review Feedback]

    aggregate_reviews --> reviews_ok{Reviews acceptable?}
    reviews_ok -->|Yes| next_milestone{More milestones?}
    reviews_ok -->|No| revision_needed[Request Revisions]
    revision_needed --> monitor

    next_milestone -->|Yes| advance[Advance to Next Milestone]
    advance --> start
    next_milestone -->|No| complete[Task Complete]

    research_needed -->|Yes| launch_research[Launch Research Agent]
    launch_research --> research_complete[Receive Research]
    research_complete --> fork_session[Fork Session at Optimal Point]
    fork_session --> monitor

    research_needed -->|No| escalate[Escalate to Human]
```

### Supervisor Prompts

The supervisor uses structured prompts to analyze situations:

```yaml
# Example supervisor analysis prompt
supervisor_prompt:
  context:
    - current_milestone: 'M3: Authentication System'
    - verification_results:
        - test: 'cargo test --package auth'
          status: 'failed'
          output: '3 tests failed'
    - agent_session_summary: '...'
    - time_elapsed: '2h 15m'

  task: |
    Analyze the current milestone status and decide the next action.

    Options:
    1. CONTINUE - The agent should continue working
    2. REVISE - Request specific changes based on test failures
    3. RESEARCH - Launch research agent for blocking issue
    4. REVIEW - Milestone appears complete, launch reviews
    5. ESCALATE - Human intervention required

    Provide your decision with rationale.
```

### REST API Extensions

See [REST-Service/API.md](REST-Service/API.md) for base API conventions.

```
POST /api/v1/supervisor/start
  Request:
    {
      "plan_file": "specs/Public/MVP.status.org",
      "starting_milestone": "M1",
      "config": {
        "review_on_milestone_complete": true,
        "auto_advance_milestones": true,
        "max_revision_attempts": 3,
        "escalation_timeout": "4h"
      }
    }
  Response:
    {
      "supervisor_session_id": "sup-01HVZ...",
      "implementation_session_ids": ["ses-01HVZ..."],
      "status": "running",
      "current_milestone": "M1"
    }

GET /api/v1/supervisor/{id}/status
  Response:
    {
      "supervisor_session_id": "sup-01HVZ...",
      "status": "running",
      "current_milestone": "M2",
      "milestones_completed": ["M0", "M1"],
      "current_agent_session": "ses-02ABC...",
      "review_sessions": ["rev-01XYZ..."],
      "metrics": {
        "total_duration": "3h 45m",
        "revision_count": 2,
        "research_queries": 1
      }
    }

POST /api/v1/supervisor/{id}/intervene
  Request:
    {
      "action": "inject_guidance",
      "message": "Use the existing AuthService instead of creating a new one"
    }
```

#### Background Process API

```
GET /api/v1/background-processes
  Description: List all backgrounded processes across all sessions
  Response:
    {
      "processes": [
        {
          "command_id": "cmd-456",
          "session_id": "ses-01HVZ...",
          "original_command": "npm init",
          "pid": 12345,
          "backgrounded_at": "2025-12-13T10:30:00Z",
          "timeout_at": "2025-12-13T10:35:00Z",
          "last_interaction": "2025-12-13T10:30:00Z"
        }
      ]
    }

GET /api/v1/background-processes/{command_id}/pty-snapshot
  Description: Get the current PTY state of a backgrounded process
  Query Parameters:
    rows: number (default: 24)
    cols: number (default: 80)
  Response:
    {
      "command_id": "cmd-456",
      "screen": [
        "package name: (my-project) _",
        "",
        "..."
      ],
      "cursor": { "row": 0, "col": 27 },
      "scrollback_lines": 0
    }

POST /api/v1/background-processes/{command_id}/send-keys
  Description: Send keystrokes to a backgrounded process
  Request:
    {
      "keys": "y",
      "modifiers": {
        "enter": true,
        "ctrl": false
      }
    }
    // Or for special keys:
    {
      "special": "ctrl-c"  // "ctrl-c", "ctrl-d", "ctrl-z", "enter", "tab", "escape"
    }
  Response:
    {
      "status": "sent",
      "bytes_written": 2
    }

DELETE /api/v1/background-processes/{command_id}
  Description: Terminate a backgrounded process
  Response:
    {
      "status": "terminated",
      "command_id": "cmd-456"
    }
```

## Automated Code Review

### Overview

At milestone completion (when verification criteria pass), the supervisor launches multiple specialized review agents in parallel. Each agent focuses on a specific quality aspect and provides structured feedback.

Full prompt specifications and design rationale are documented in the [Code-Review-Agents](Code-Review-Agents/Code-Review-Agents-Overview.md) directory. All review agents use the [Shared Review Harness](Code-Review-Agents/Shared-Review-Harness.md) which establishes output schema, evidence requirements, and safety guardrails.

### Review Agent Types

| Agent                                                                           | Focus                        | Blocking    | Prompt Specification                                                   |
| ------------------------------------------------------------------------------- | ---------------------------- | ----------- | ---------------------------------------------------------------------- |
| [Goal Adherence](Code-Review-Agents/Goal-Adherence-Reviewer.md)                 | Milestone requirements match | Yes         | Verify deliverables are actually met, catch "demo shortcuts"           |
| [Test Integrity](Code-Review-Agents/Test-Integrity-Reviewer.md)                 | Anti-cheating                | Yes         | Detect weakened assertions, stubbed tests, CI gaming                   |
| [Security](Code-Review-Agents/Security-Reviewer.md)                             | Vulnerabilities              | Yes         | OWASP Top 10, injection, auth bypass, crypto misuse                    |
| [Dependency Hygiene](Code-Review-Agents/Dependency-Hygiene-Reviewer.md)         | Supply chain                 | Warn        | Version drift, package hallucinations, risky installs                  |
| [Architecture & Layering](Code-Review-Agents/Architecture-Layering-Reviewer.md) | Module boundaries            | Warn        | Layering violations, cycles, cross-platform leaks                      |
| [Duplication & DRY](Code-Review-Agents/Duplication-DRY-Reviewer.md)             | Code clones                  | Warn        | Repeated logic, clone-and-tweak patterns                               |
| [Performance](Code-Review-Agents/Performance-Reviewer.md)                       | Algorithms                   | Conditional | Asymptotic regressions, unbounded growth (blocking only with evidence) |
| [Concurrency](Code-Review-Agents/Concurrency-Reviewer.md)                       | Threading                    | Warn        | Deadlocks, races, unnecessary complexity                               |
| [Idioms & Conventions](Code-Review-Agents/Idioms-Conventions-Reviewer.md)       | Best practices               | No          | Project style, ecosystem patterns                                      |
| [Compatibility Policy](Code-Review-Agents/Compatibility-Policy-Reviewer.md)     | Breaking changes             | Warn        | Unnecessary compat layers, undocumented breaks                         |
| [Corner Cases](Code-Review-Agents/Corner-Cases-Reviewer.md)                     | Real-world assumptions       | Warn        | Time, filesystem, network, encoding assumptions                        |
| [Accessibility](Code-Review-Agents/Accessibility-Reviewer.md)                   | UI/TUI a11y                  | Warn        | Keyboard nav, screen reader, visual accessibility                      |

### Review Agent Configuration

```yaml
review_agents:
  # Blocking reviews - must pass for milestone to advance
  - name: goal_adherence
    model: sonnet
    blocking: true
    prompt_file: Code-Review-Agents/Goal-Adherence-Reviewer.md

  - name: test_integrity
    model: sonnet
    blocking: true
    prompt_file: Code-Review-Agents/Test-Integrity-Reviewer.md

  - name: security
    model: sonnet
    blocking: true
    prompt_file: Code-Review-Agents/Security-Reviewer.md

  # Warning reviews - should be addressed but don't block
  - name: dependency_hygiene
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Dependency-Hygiene-Reviewer.md

  - name: architecture
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Architecture-Layering-Reviewer.md

  - name: duplication
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Duplication-DRY-Reviewer.md

  # Conditional blocking - depends on evidence
  - name: performance
    model: haiku
    blocking: conditional # Only blocks for unbounded growth or clear O(n²)
    prompt_file: Code-Review-Agents/Performance-Reviewer.md

  - name: concurrency
    model: sonnet # Use stronger model for concurrency
    blocking: false
    prompt_file: Code-Review-Agents/Concurrency-Reviewer.md

  # Non-blocking suggestions
  - name: idioms
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Idioms-Conventions-Reviewer.md

  - name: compatibility
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Compatibility-Policy-Reviewer.md

  - name: corner_cases
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Corner-Cases-Reviewer.md

  - name: accessibility
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Accessibility-Reviewer.md
```

### Review Aggregation

The supervisor aggregates review feedback into a structured report:

```json
{
  "milestone": "M3",
  "reviews": [
    {
      "agent": "goal_verification",
      "verdict": "pass",
      "issues": [],
      "notes": "All deliverables implemented as specified"
    },
    {
      "agent": "security_review",
      "verdict": "fail",
      "issues": [
        {
          "severity": "high",
          "file": "src/auth/login.rs",
          "line": 45,
          "issue": "SQL injection vulnerability in user lookup",
          "recommendation": "Use parameterized query instead of string concatenation"
        }
      ]
    },
    {
      "agent": "code_quality",
      "verdict": "warn",
      "issues": [
        {
          "severity": "medium",
          "file": "src/auth/",
          "issue": "Similar validation logic duplicated in 3 files",
          "recommendation": "Extract to shared validate_credentials function"
        }
      ]
    }
  ],
  "aggregate_verdict": "revise",
  "blocking_issues": 1,
  "warnings": 1
}
```

### Decision Matrix

| Goal | Security | Quality   | Performance | Idiom     | Supervisor Action       |
| ---- | -------- | --------- | ----------- | --------- | ----------------------- |
| pass | pass     | pass/warn | pass/warn   | pass/warn | **Advance**             |
| pass | pass     | fail      | pass/warn   | pass/warn | Revise (minor)          |
| pass | fail     | any       | any         | any       | **Revise (critical)**   |
| fail | any      | any       | any         | any       | **Revise (critical)**   |
| any  | any      | any       | fail        | any       | Revise if perf-critical |

## Research Integration

### When Research is Triggered

The supervisor initiates research when:

1. **Implementation agent explicitly requests help** via a structured message.
2. **Multiple revision attempts fail** on the same issue.
3. **Anti-halting indicates fundamental approach issues** (not recoverable errors).
4. **External API/library documentation is needed** that the agent cannot access.

### Research Agent Workflow

```mermaid
sequenceDiagram
    participant S as Supervisor
    participant R as Research Agent
    participant E as External AI<br/>(ChatGPT Deep Research)
    participant B as Browser Automation
    participant I as Implementation Agent

    S->>R: Prepare problem statement
    R->>R: Analyze failed attempts
    R->>R: Identify knowledge gaps
    R->>R: Formulate research query

    alt Web Search Sufficient
        R->>B: Execute web searches
        B-->>R: Search results
        R->>R: Synthesize findings
    else Deep Research Needed
        R->>B: Navigate to ChatGPT/Perplexity
        B->>E: Submit research query
        E-->>B: Research response
        B-->>R: Extracted findings
    end

    R-->>S: Research report
    S->>S: Identify optimal injection point
    S->>I: Fork session with research
```

### Problem Statement Preparation

The research agent generates detailed problem statements:

````markdown
# Research Request: Authentication Token Refresh Issue

## Context

We are implementing OAuth 2.0 token refresh for the Agent Harbor REST API.
The codebase uses Rust with the `oauth2` crate.

## What Was Tried

1. Standard refresh token flow per RFC 6749 Section 6
   - Result: Works initially but fails after token rotation
   - Error: "invalid_grant" after first successful refresh

2. Storing refresh token in session state
   - Result: Token not updated after refresh
   - Suspect: Our state management doesn't persist rotated tokens

## Specific Questions

1. Does the `oauth2` crate handle automatic refresh token rotation?
2. What's the correct pattern for persisting rotated refresh tokens in Rust?
3. Are there known issues with [identity provider] and token rotation?

## Code Snippets

```rust
// Current implementation in src/auth/refresh.rs:42
let token_result = client
    .exchange_refresh_token(&refresh_token)
    .request_async(async_http_client)
    .await?;
```
````

## Environment

- Rust 1.75.0
- oauth2 crate 4.4.2
- Identity provider: Auth0

````

### Browser Automation for Research

Research requiring external AI platforms uses [Browser Automation](Browser-Automation/README.md):

```yaml
research_automation:
  targets:
    - name: chatgpt_deep_research
      url: "https://chatgpt.com"
      profile: "research-agent"
      actions:
        - navigate_to_gpt4
        - enable_deep_research_mode
        - submit_query
        - wait_for_completion
        - extract_response

    - name: perplexity_research
      url: "https://perplexity.ai"
      actions:
        - submit_query
        - wait_for_sources
        - extract_response_with_citations
````

### Session Forking with Research

After research completes, the supervisor:

1. **Identifies the optimal injection point** using [Agent Time-Travel](Agent-Time-Travel.md) timeline analysis.
2. **Creates a SessionBranch** from the FsSnapshot just before the problematic approach began.
3. **Injects the research findings** as initial context for the branched session.

```
POST /api/v1/sessions/{id}/session-branch
  Request:
    {
      "fromTs": 3600.5,  // Timestamp before failed approach
      "name": "with-research-oauth-rotation",
      "injectedMessage": "Before you continue, here is important research about OAuth token refresh...\n\n[Research findings]"
    }
```

## CLI Commands

### Supervisor Commands

```
ah supervisor start [OPTIONS] <PLAN_FILE>

DESCRIPTION
  Start a supervisor session to execute a development plan defined in a
  .status.org file. The supervisor orchestrates implementation agents,
  triggers reviews, and manages milestone progression.

OPTIONS
  --starting-milestone <ID>     Start from this milestone (default: first incomplete)
  --auto-advance               Automatically advance milestones on success
  --review-on-complete         Launch code review agents at milestone completion
  --max-revisions <N>          Maximum revision attempts before escalation (default: 3)
  --escalation-timeout <DUR>   Time before auto-escalating to human (default: 4h)
  --agent <TYPE>               Implementation agent type (default: claude-code)
  --dry-run                    Validate plan without executing

ARGUMENTS
  PLAN_FILE                    Path to .status.org file defining the development plan
```

```
ah supervisor status [OPTIONS] <SESSION_ID>

DESCRIPTION
  Show current status of a supervisor session including milestone progress,
  active agents, and pending reviews.

OPTIONS
  --json                       Output as JSON
  --verbose                    Include recent events and agent outputs
```

```
ah supervisor intervene <SESSION_ID> [OPTIONS]

DESCRIPTION
  Inject guidance or make decisions in a running supervisor session.

OPTIONS
  --message <TEXT>             Inject guidance message to implementation agent
  --advance                    Force advance to next milestone
  --revise                     Request revision of current milestone
  --escalate                   Escalate to human review
  --pause                      Pause supervisor execution
  --resume                     Resume paused supervisor
```

### Anti-Halting Commands

```
ah diagnose <PID>

DESCRIPTION
  Analyze a potentially stuck process and generate diagnostic report.

OPTIONS
  --timeout <DUR>              Analysis timeout (default: 30s)
  --output <FILE>              Write report to file
  --json                       Output as JSON
  --include-children           Include child process analysis
```

### Background Process Commands

Commands for interacting with processes that have been moved to the background
due to waiting for user input.

```
ah agent pty-snapshot <COMMAND_ID>

DESCRIPTION
  Display the current PTY state of a backgrounded process. Shows what the
  process would display if it were in the foreground.

OPTIONS
  --json                       Output as JSON with cursor position and attributes
  --rows <N>                   Number of rows to display (default: 24)
  --cols <N>                   Number of columns (default: 80)
```

```
ah agent send-keys <COMMAND_ID> [KEYS]

DESCRIPTION
  Send keystrokes to a backgrounded process's PTY.

OPTIONS
  --enter                      Append Enter key after KEYS
  --ctrl-c                     Send Ctrl+C (SIGINT)
  --ctrl-d                     Send Ctrl+D (EOF)
  --ctrl-z                     Send Ctrl+Z (SIGTSTP)
  --escape                     Send Escape key
  --tab                        Send Tab key

EXAMPLES
  ah agent send-keys cmd-456 "y"          # Send 'y'
  ah agent send-keys cmd-456 "y" --enter  # Send 'y' followed by Enter
  ah agent send-keys cmd-456 --ctrl-c     # Send Ctrl+C to interrupt
  ah agent send-keys cmd-456 --enter      # Just send Enter
```

```
ah agent kill <COMMAND_ID>

DESCRIPTION
  Terminate a backgrounded process immediately.
```

```
ah agent list-background

DESCRIPTION
  List all currently backgrounded processes with their command IDs,
  original commands, and time remaining before auto-termination.

OPTIONS
  --json                       Output as JSON
```

### Review Commands

```
ah review launch [OPTIONS]

DESCRIPTION
  Launch code review agents for the current workspace changes.

OPTIONS
  --agents <LIST>              Comma-separated review agent types
                               (default: goal,security,quality,performance,idiom)
  --base <REF>                 Base commit/branch for diff (default: main)
  --parallel                   Run review agents in parallel
  --output <FILE>              Write aggregated report to file
```

```
ah review report <SESSION_ID>

DESCRIPTION
  Display or export code review results from a session.

OPTIONS
  --format <json|markdown|html>  Output format (default: markdown)
  --filter <VERDICT>            Filter by verdict (pass/warn/fail)
```

## Configuration

### Full Configuration Schema

```toml
# ah.toml - Long-horizon task execution configuration

[supervisor]
# Enable supervisor agent orchestration
enabled = true

# Model to use for supervisor decisions
model = "sonnet"

# Automatically advance milestones when verification passes
auto_advance = true

# Maximum revision attempts before escalation
max_revisions = 3

# Time before escalating to human
escalation_timeout = "4h"

# Minimum time between supervisor check-ins
check_interval = "5m"

[supervisor.implementation]
# Default agent for implementation work
default_agent = "claude-code"

# Model override for implementation agent
model = "sonnet"

# Maximum session duration before supervisor intervention
max_session_duration = "2h"

[anti_halting]
# Enable anti-halting detection
enabled = true

# Patterns indicating interactive prompts (used for classification)
interactive_patterns = [
  "\\[y/n\\]",
  "\\[Y/n\\]",
  "password:",
  "Password:",
  "passphrase:",
  "Press .* to continue",
  "Are you sure",
  "Enter to continue",
]

[anti_halting.timeouts]
# Base timeout when no progress signals detected
base_timeout = "5m"

# Maximum timeout extension when progress is detected
max_extended_timeout = "30m"

# How much to extend deadline when progress detected
extension_increment = "60s"

# Progress score threshold for extending timeout (0.0-1.0)
progress_threshold = 0.3

# Progress score below which to diagnose early (0.0-1.0)
stuck_threshold = 0.1

# Minimum runtime before checking for stuck state (avoids startup false positives)
min_runtime_before_stuck_check = "30s"

# EWMA smoothing factor (0.0-1.0, higher = more responsive to recent samples)
ewma_alpha = 0.3

# Sample interval for progress signals
sample_interval = "500ms"

# Number of stack samples required for stable-stack detection
stable_stack_samples = 3

[anti_halting.diagnostic_agent]
# Enable diagnostic agent for complex/ambiguous cases
enabled = true
model = "haiku"
timeout = "30s"
# Confidence threshold below which to invoke diagnostic agent
confidence_threshold = 0.7

[code_review]
# Enable automated code review at milestone completion
enabled = true

# Review agents to launch
agents = ["goal_verification", "security_review", "code_quality", "performance_review", "idiom_review"]

# Run review agents in parallel
parallel = true

# Timeout for individual review agent
review_timeout = "10m"

# Verdicts that block milestone advancement
blocking_verdicts = ["fail"]

[code_review.models]
# Model assignments for review agents
goal_verification = "sonnet"
security_review = "sonnet"
code_quality = "haiku"
performance_review = "haiku"
idiom_review = "haiku"

[research]
# Enable research integration
enabled = true

# Trigger research after N failed revision attempts
trigger_after_revisions = 2

# Model for research agent (problem statement preparation)
agent_model = "sonnet"

# External research targets
external_targets = ["web_search", "chatgpt_deep_research"]

# Browser profile for external AI research
browser_profile = "research-agent"

# Maximum research duration
timeout = "30m"
```

## Integration with Existing Components

### Command Execution Tracing

The anti-halting system builds on [Command Execution Tracing](Command-Execution-Tracing.md):

- Process tree visibility from the command trace shim provides the basis for stuck process detection.
- `CommandStart` and `CommandChunk` events enable output pattern analysis.
- The same IPC infrastructure carries diagnostic requests and responses.

### Agent Time-Travel

Research injection leverages [Agent Time-Travel](Agent-Time-Travel.md):

- `SessionMoment` events mark logical boundaries for research injection.
- `FsSnapshot` restoration ensures the workspace matches the injection point.
- `SessionBranch` creation enables non-destructive exploration with research findings.

### Browser Automation

External research uses [Browser Automation](Browser-Automation/README.md):

- Agent Browser Profiles provide persistent authentication state.
- Playwright automation navigates research platforms.
- Response extraction handles dynamic content.

### Claude Code Hooks

Implementation agents are instrumented via [Claude Code Hooks](3rd-Party-Agents/Claude-Code-Hooks.md):

- `PostToolUse` events trigger FsSnapshot creation for time-travel.
- `Stop` hooks enable supervisor intervention at agent completion.
- Custom hooks can report progress milestones.

### REST API

All operations are exposed through [REST-Service/API.md](REST-Service/API.md):

- Supervisor lifecycle endpoints for starting/monitoring/intervening.
- Review session management and aggregation.
- Research workflow coordination.
- SSE events for real-time progress updates.

## Example: Executing a Status.org Plan

The following example demonstrates end-to-end long-horizon execution:

```bash
# Start supervisor on a development plan
ah supervisor start specs/Public/MVP.status.org \
  --starting-milestone M3 \
  --auto-advance \
  --review-on-complete

# Monitor progress
ah supervisor status sup-01HVZ... --verbose

# Inject guidance if needed
ah supervisor intervene sup-01HVZ... \
  --message "The ZFS provider should use the daemon client, not direct sudo calls"

# View review results
ah review report sup-01HVZ... --format markdown

# If research was triggered, the supervisor will:
# 1. Pause implementation
# 2. Launch research agent
# 3. Execute browser automation for external research
# 4. Fork session at optimal point with findings
# 5. Resume implementation with new context
```

### Timeline of a Successful Milestone

```
00:00 - Supervisor starts, parses M3 from status.md
00:01 - Implementation agent launched with M3 deliverables
00:15 - Agent completes initial implementation
00:16 - Verification tests run: 2 pass, 1 fail
00:17 - Supervisor injects feedback about failing test
00:25 - Agent fixes issue
00:26 - Verification tests run: all pass
00:27 - Code review agents launched (5 in parallel)
00:35 - Reviews complete: 1 security warning, 1 quality suggestion
00:36 - Supervisor requests revision for security issue
00:42 - Agent addresses security issue
00:43 - Re-verification passes
00:44 - Re-review (security only): passes
00:45 - Supervisor advances to M4
```

### Timeline with Research Integration

```
00:00 - Supervisor starts M5: OAuth integration
00:30 - Agent attempts standard OAuth flow
00:45 - Tests fail: "invalid_grant" error
00:46 - Supervisor injects guidance
01:00 - Agent retry fails
01:01 - Supervisor triggers research
01:02 - Research agent analyzes failed attempts
01:05 - Research agent submits to ChatGPT Deep Research
01:20 - Research response received
01:21 - Supervisor identifies injection point at 00:28 (before OAuth attempt)
01:22 - Session branched with research findings
01:23 - Implementation agent resumes with token rotation knowledge
01:45 - Verification passes
01:50 - Reviews pass
01:51 - Supervisor advances to M6
```

## Security Considerations

- **Research agent isolation**: External research queries are sanitized to avoid leaking sensitive code.
- **Review agent sandboxing**: Review agents work in their own AgentFS branch (an isolated writable workspace).
- **Credential protection**: Research browser profiles use isolated credential stores.
- **Audit logging**: All supervisor decisions and interventions are logged for compliance.

## Performance Considerations

- **Parallel reviews**: Review agents run concurrently to minimize milestone boundary latency.
- **Incremental verification**: Only run changed test suites when possible.
- **Research caching**: Cache external research results to avoid redundant queries.
- **FsSnapshot efficiency**: Use CoW providers (ZFS/Btrfs/AgentFS) for fast session forking.

## Future Work

- **Learning from history**: Train models on successful milestone completions to improve supervisor decisions.
- **Multi-agent collaboration**: Allow multiple implementation agents to work on parallel sub-tasks.
- **Continuous research monitoring**: Background research on trending issues affecting the codebase.
- **Custom review agents**: User-defined review agents for domain-specific quality criteria.
- **Integration with issue trackers**: Automatically create/update issues based on review findings.
