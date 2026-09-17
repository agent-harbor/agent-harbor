# AgentHarborFS Windows Retarget Behavior

M35 status: blocked on the current runner.

This report is the M35 Windows live-retarget characterization placeholder for
the daemon-driven `NtSetInformationProcess(ProcessDeviceMap)` prototype. The
real behavior matrix is not claimed here because this environment is Linux and
cannot exercise Windows process handles or NT object-manager device maps.

## Blocked Preflight Evidence

Collected on 2026-05-16 in `/home/zahary/blocksense/agent-harbor/3`:

- Host: Linux, not Windows.
- Windows Native API availability: unavailable on this host.
- Device-map operation required: `NtSetInformationProcess(ProcessDeviceMap)`
  against the editor process with `PROCESS_SET_INFORMATION` access.
- NT object namespace operation required: create/open a private `\??\...`
  object directory and replace the `W:` symbolic link target.
- Consequence: no Windows device-map retarget was exercised here. The daemon
  and probe must report `retarget_status: "blocked"` or a blocked probe report
  on non-Windows hosts, and must never report `retargeted: true` without a real
  Windows daemon-driven device-map swap.

The REST prototype is probe-gated by
`AH_ENABLE_WINDOWS_SANDBOX_RETARGET=1`. With the gate unset, existing clients
keep the M3-compatible `manifest-only` response. With the gate set on this
host, the daemon calls the Windows device-map abstraction and receives the
structured unsupported-platform error from `ah-sandbox-windows`.

## Structural Probe Coverage

The Rust probe crate at `tests/ide-e2e/retarget-probe/` emits a structured JSON
report. In this runner it records the following matrices as blocked, not as
observed Windows behavior:

### HANDLE matrix

- Read `HANDLE` on a file that differs between branches.
- Write `HANDLE` on the same file.
- Read/write `HANDLE` on the same file.
- `FILE_FLAG_OVERLAPPED` handle case.
- Handle on a file that exists only in the old branch.
- Open attempt for a file that exists only in the new branch.

### Watcher matrix

- `ReadDirectoryChangesW` watch handle on workspace root.
- `ReadDirectoryChangesW` watch handle on a subdirectory.
- Parent-directory watch covering a single-file change.

### File-mapping matrix

- `CreateFileMappingW` + `MapViewOfFile` readonly mapping.
- `CreateFileMappingW` + `MapViewOfFile` read/write mapping.
- Page-reader case over a large mapped file.

### Mid-flight syscall matrix

- Continuous `CreateFileW` path lookup loop.
- Continuous `NtQueryDirectoryFile` directory-read loop.
- Concurrent `FlushFileBuffers` during swap.
- 1000-retarget stress case.

### Timing

No live retarget latency is recorded while blocked. The probe records only
baseline local file operation timing and reports `attempted_retargets: 0`,
`median_us: null`, and `p99_us: null`.

## CI and Packaging Requirements

To complete M35, a privileged Windows runner must provide:

- Windows 10 22H2, Windows 11 23H2, and latest Windows 11 Insider coverage.
- The AgentHarborFS WinFSP host mounted as an NT device target suitable for a private
  `W:` object-manager symbolic link.
- A sandboxed editor/probe process launched through the Windows sandboxer with
  `device-map-per-process` mode instead of session-scoped `subst`.
- Daemon permission to open the editor process with `PROCESS_SET_INFORMATION`
  and to create/open the private `\??\ah-sandbox-<session>` directory.
- A daemon-driven retarget path that replaces the `W:` symlink target and
  re-applies `ProcessDeviceMap` before the probe records success.
- Child-process propagation coverage, either through an editor spawn hook or
  explicit reapplication to children that participate in the retargeted view.

The verifier must rerun the daemon-driven probe on those Windows runners and
replace this blocked report with observed findings before M35 can be marked
complete. No Windows device-map retarget was exercised in this Linux
environment.
