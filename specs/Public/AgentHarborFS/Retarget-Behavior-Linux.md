# AgentHarborFS Linux Retarget Behavior

M34 status: blocked on the current runner.

This report is the M34 Linux live-retarget characterization placeholder for
the daemon-driven `open_tree` / `setns` / `move_mount` prototype. The real
behavior matrix is not claimed here because the current environment cannot
perform privileged mount namespace operations.

## Blocked Preflight Evidence

Collected on 2026-05-16 in `/home/zahary/blocksense/agent-harbor/3`:

- Kernel: `Linux home-pc 6.12.63 #1-NixOS SMP PREEMPT_DYNAMIC Thu Dec 18 12:55:23 UTC 2025 x86_64 GNU/Linux`
- Effective capabilities: `/proc/self/status` reports `CapEff: 0000000000000000`.
- User/mount namespace creation: `unshare --mount true` fails with `Operation not permitted`.
- Consequence: the daemon cannot hold `CAP_SYS_ADMIN` in the target editor user
  namespace, so the real `open_tree` / `move_mount` retarget cannot be run
  truthfully in this environment.

The REST prototype is therefore probe-gated by
`AH_ENABLE_LINUX_SANDBOX_RETARGET=1`. With the gate unset, existing clients get
the M3-compatible `manifest-only` response. With the gate set, the daemon opens
the editor process identity and namespace FDs, then reports
`retarget_status: "blocked"` with the exact preflight failure if any required
Linux capability or namespace precondition is missing.

## Structural Probe Coverage

The Rust probe crate at `tests/ide-e2e/retarget-probe/` emits a structured JSON
report. In this runner it records the following matrices as blocked, not as
observed kernel behavior:

### FD matrix

- Read-only FD on a file that differs between branches.
- Read-write FD on the same file.
- Append-mode FD on the same file.
- Private and shared mmap regions.
- Directory FD.
- FD on a file that exists only in the old branch.
- Open attempt for a file that exists only in the new branch.

### Watcher matrix

- Inotify watch on workspace root.
- Inotify watch on subdirectory.
- Inotify watch on a single file.
- Fanotify mount mark.

### mmap/page-cache matrix

- Private mmap page access.
- Shared mmap page access.
- Sequential reader over a large file.
- Writer through the stale FD.

### Mid-flight syscall matrix

- Continuous `open()` loop.
- Continuous `stat()` loop.
- Continuous `readdir()` loop.
- 1000-retarget stress case.

### Timing

No live retarget latency is recorded while blocked. The probe records only
baseline local file operation timing and reports `attempted_retargets: 0`,
`median_us: null`, and `p99_us: null`.

## CI and Packaging Requirements

To complete M34, a privileged Linux runner must provide:

- `CAP_SYS_ADMIN` effective for the daemon in the target editor user namespace.
- Permission to open `/proc/<editor-pid>/ns/user` and
  `/proc/<editor-pid>/ns/mnt`.
- Kernel support for `pidfd_open(2)`, `setns(2)`, `open_tree(2)`, and
  `move_mount(2)`.
- A sandboxed editor/probe process launched in a private mount namespace with a
  stable `/workspace` mount.
- A CI matrix covering Linux 5.15 LTS, 6.1 LTS, and latest stable under nix.

The verifier must rerun the daemon-driven probe on that runner and replace this
blocked report with observed findings before M34 can be marked complete.
