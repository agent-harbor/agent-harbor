<!-- cSpell:ignore fusermount passthrough open_backing pjdfstests ratatui -->

# Handoff: AgentFS FUSE Performance (Linux) + Passthrough

## Goal

- Make the automated perf harness (`just test-fuse-performance-release`) meet its default thresholds:
  - seq read/write ≥ 0.75× baseline
  - metadata ≥ 0.5× baseline
  - concurrent write ≥ 0.5× baseline
- Validate Linux kernel passthrough (`FUSE_PASSTHROUGH`, kernel ≥ 6.9) on workloads that hit **clean shared reads**.

## Current state (branch `workspace-bench`)

- Status doc: `specs/Public/AgentFS/FUSE.status.md` (see F6 and “Passthrough validation” checkbox).
- Latest perf run: `logs/fuse-performance-20251224-124404/summary.json`
  - seq_write ratio ≈ 0.31×
  - seq_read ratio ≈ 0.32×
  - metadata ratio ≈ 0.29×
  - concurrent_write ratio ≈ 0.33×
- Passthrough:
  - The kernel capability negotiation is working (“Passthrough capability negotiated with kernel”).
  - Real passthrough enablement is blocked by `open_backing` failing with **EPERM** in typical user-mount flows; the implementation disables passthrough after the permission error.
  - See `/tmp/wsbench-matrix-20251224-101211/agentfs-fuse-host.log` for the EPERM trace + passthrough metrics snapshot (`attempts=15282`, `ioctl_failed=1`, `successes=0`).

## How to reproduce

### Baseline perf harness (current failing gate)

```bash
just test-fuse-performance-release
```

Outputs a new `logs/fuse-performance-<timestamp>/` directory containing `summary.json`, `results.jsonl`, and `performance.log`.

### Attempt passthrough (will likely hit EPERM until mount is truly privileged)

```bash
AGENTFS_FUSE_PASSTHROUGH=1 just test-fuse-performance-release
```

Expected:

- You may see capability negotiation logged, but `open_backing` can still fail with EPERM, resulting in zero passthrough successes.

## Key technical blocker

`open_backing` permission failures suggest the kernel requires a **privileged `/dev/fuse` connection** (not just a process having `cap_sys_admin`). Mounts performed via `fusermount3` in an unprivileged session appear to lack the necessary privilege for passthrough-backed file handles.

## Next steps (recommended order)

1. Make `open_backing` succeed in a controlled repro:
   - Try mounting via a truly privileged path (e.g., run the mount as root / ensure direct `mount(2)` is used rather than `fusermount` fallback).
2. Extend the perf harness to include **clean shared** reads:
   - Current suite mostly creates/reads new dirty files, so even working passthrough may not move ratios.
3. Re-run:
   - `AGENTFS_FUSE_PASSTHROUGH=1 just test-fuse-performance-release`
   - Record updated ratios in `specs/Public/AgentFS/FUSE.status.md`.

## Pointers

- Passthrough work tracker: `bench/workspacebench/AgentFS-CoW-Perf-Refactor.status.md` (M6).
- Core implementation entrypoint: `crates/agentfs-fuse-host/src/adapter.rs` (`try_passthrough_open`, capability negotiation).
