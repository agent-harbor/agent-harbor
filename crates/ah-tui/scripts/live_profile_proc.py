#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Live QA profiling script for the Agent Harbor TUI dashboard.

Samples /proc/<PID>/ every 1 second for a configurable duration, capturing:
  - RSS over time (VmRSS from /proc/PID/status) — detects memory growth during rendering bursts
  - CPU ticks per second (delta of utime+stime from /proc/PID/stat) — shows per-second CPU spikes
  - Thread CPU distribution (per-TID utime deltas from /proc/PID/task/*/stat) — confirms main thread dominance
  - Voluntary vs involuntary context switches (delta from /proc/PID/status) — high involuntary = CPU contention
  - FD count (ls /proc/PID/fd) — detects FD leaks from tmux/pipe management

Output: TSV file + summary stats printed to stdout.

Usage:
    python3 live_profile_proc.py <PID> [--duration 60] [--interval 1.0] [--output profile.tsv]

Requires: Linux with /proc filesystem. No external tools needed.
"""

from __future__ import annotations

import argparse
import os
import pathlib
import statistics
import sys
import time
from dataclasses import dataclass, field


# ──────────────────────────────────────────────────────────────────────
# /proc readers
# ──────────────────────────────────────────────────────────────────────

def read_file(path: str) -> str | None:
    """Read a /proc file, returning None on any error."""
    try:
        with open(path) as f:
            return f.read()
    except (PermissionError, FileNotFoundError, ProcessLookupError):
        return None


def parse_proc_status(pid: int) -> dict[str, str]:
    """Parse /proc/<pid>/status into a key-value dict."""
    result: dict[str, str] = {}
    content = read_file(f"/proc/{pid}/status")
    if content is None:
        return result
    for line in content.splitlines():
        parts = line.split(":", 1)
        if len(parts) == 2:
            result[parts[0].strip()] = parts[1].strip()
    return result


def parse_rss_kb(pid: int) -> int | None:
    """Extract VmRSS in kB from /proc/<pid>/status."""
    status = parse_proc_status(pid)
    raw = status.get("VmRSS", "")
    # Format: "12345 kB"
    parts = raw.split()
    if parts:
        try:
            return int(parts[0])
        except ValueError:
            pass
    return None


def parse_context_switches(pid: int) -> tuple[int, int] | None:
    """Extract (voluntary, nonvoluntary) context switches from /proc/<pid>/status."""
    status = parse_proc_status(pid)
    try:
        vol = int(status.get("voluntary_ctxt_switches", "0"))
        nonvol = int(status.get("nonvoluntary_ctxt_switches", "0"))
        return (vol, nonvol)
    except ValueError:
        return None


def parse_stat_cpu_ticks(pid: int) -> tuple[int, int] | None:
    """Extract (utime, stime) in clock ticks from /proc/<pid>/stat.

    See: https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html
    Fields 14 (utime) and 15 (stime) are the CPU time in clock ticks.
    """
    content = read_file(f"/proc/{pid}/stat")
    if content is None:
        return None
    # The comm field (field 2) can contain spaces and parentheses, so we
    # split from the last ')' to reliably index the remaining fields.
    idx = content.rfind(")")
    if idx < 0:
        return None
    fields = content[idx + 2:].split()
    # After the closing ')' and state, fields are 0-indexed from the 4th
    # original field onward. utime = original field 14 → index 11,
    # stime = original field 15 → index 12.
    try:
        utime = int(fields[11])
        stime = int(fields[12])
        return (utime, stime)
    except (IndexError, ValueError):
        return None


def parse_thread_cpu_ticks(pid: int) -> dict[int, tuple[int, int]]:
    """Return {tid: (utime, stime)} for all threads of a process."""
    result: dict[int, tuple[int, int]] = {}
    task_dir = f"/proc/{pid}/task"
    try:
        tids = os.listdir(task_dir)
    except (PermissionError, FileNotFoundError):
        return result
    for tid_str in tids:
        try:
            tid = int(tid_str)
        except ValueError:
            continue
        ticks = parse_stat_cpu_ticks_for_tid(pid, tid)
        if ticks is not None:
            result[tid] = ticks
    return result


def parse_stat_cpu_ticks_for_tid(pid: int, tid: int) -> tuple[int, int] | None:
    """Extract (utime, stime) for a specific thread."""
    content = read_file(f"/proc/{pid}/task/{tid}/stat")
    if content is None:
        return None
    idx = content.rfind(")")
    if idx < 0:
        return None
    fields = content[idx + 2:].split()
    try:
        utime = int(fields[11])
        stime = int(fields[12])
        return (utime, stime)
    except (IndexError, ValueError):
        return None


def count_fds(pid: int) -> int | None:
    """Count open file descriptors via /proc/<pid>/fd."""
    fd_dir = f"/proc/{pid}/fd"
    try:
        return len(os.listdir(fd_dir))
    except (PermissionError, FileNotFoundError):
        return None


# ──────────────────────────────────────────────────────────────────────
# Data structures
# ──────────────────────────────────────────────────────────────────────

@dataclass
class Sample:
    """A single point-in-time measurement."""
    timestamp: float
    rss_kb: int | None
    cpu_utime: int | None
    cpu_stime: int | None
    vol_ctx_switches: int | None
    nonvol_ctx_switches: int | None
    fd_count: int | None
    thread_cpu: dict[int, tuple[int, int]] = field(default_factory=dict)


def collect_sample(pid: int) -> Sample:
    """Collect all metrics for a single sample."""
    rss = parse_rss_kb(pid)
    cpu = parse_stat_cpu_ticks(pid)
    ctx = parse_context_switches(pid)
    fds = count_fds(pid)
    threads = parse_thread_cpu_ticks(pid)

    return Sample(
        timestamp=time.monotonic(),
        rss_kb=rss,
        cpu_utime=cpu[0] if cpu else None,
        cpu_stime=cpu[1] if cpu else None,
        vol_ctx_switches=ctx[0] if ctx else None,
        nonvol_ctx_switches=ctx[1] if ctx else None,
        fd_count=fds,
        thread_cpu=threads,
    )


# ──────────────────────────────────────────────────────────────────────
# Output
# ──────────────────────────────────────────────────────────────────────

TSV_HEADER = (
    "elapsed_s\t"
    "rss_kb\t"
    "cpu_utime_delta\t"
    "cpu_stime_delta\t"
    "vol_ctx_delta\t"
    "nonvol_ctx_delta\t"
    "fd_count\t"
    "main_thread_cpu_pct\t"
    "thread_count"
)


def write_tsv(samples: list[Sample], output_path: pathlib.Path) -> None:
    """Write collected samples to a TSV file with delta-based metrics."""
    with open(output_path, "w") as f:
        f.write(TSV_HEADER + "\n")

        for i in range(1, len(samples)):
            prev = samples[i - 1]
            curr = samples[i]
            elapsed = curr.timestamp - samples[0].timestamp

            # CPU deltas
            u_delta = (
                (curr.cpu_utime - prev.cpu_utime)
                if curr.cpu_utime is not None and prev.cpu_utime is not None
                else None
            )
            s_delta = (
                (curr.cpu_stime - prev.cpu_stime)
                if curr.cpu_stime is not None and prev.cpu_stime is not None
                else None
            )

            # Context switch deltas
            vol_delta = (
                (curr.vol_ctx_switches - prev.vol_ctx_switches)
                if curr.vol_ctx_switches is not None and prev.vol_ctx_switches is not None
                else None
            )
            nonvol_delta = (
                (curr.nonvol_ctx_switches - prev.nonvol_ctx_switches)
                if curr.nonvol_ctx_switches is not None and prev.nonvol_ctx_switches is not None
                else None
            )

            # Main thread CPU percentage (main thread = pid itself in /proc/pid/task/pid)
            main_pct = compute_main_thread_pct(prev, curr)

            f.write(
                f"{elapsed:.1f}\t"
                f"{curr.rss_kb or 'N/A'}\t"
                f"{u_delta if u_delta is not None else 'N/A'}\t"
                f"{s_delta if s_delta is not None else 'N/A'}\t"
                f"{vol_delta if vol_delta is not None else 'N/A'}\t"
                f"{nonvol_delta if nonvol_delta is not None else 'N/A'}\t"
                f"{curr.fd_count or 'N/A'}\t"
                f"{main_pct:.1f}\t"
                f"{len(curr.thread_cpu)}\n"
            )


def compute_main_thread_pct(prev: Sample, curr: Sample) -> float:
    """Compute what percentage of total CPU delta belongs to the main thread.

    The main thread's TID equals the PID. We compute the sum of all thread
    deltas and then the main thread's share.
    """
    if not prev.thread_cpu or not curr.thread_cpu:
        return 0.0

    total_delta = 0
    main_delta = 0
    # Identify the main TID as the minimum TID (it's the process leader)
    main_tid = min(curr.thread_cpu.keys()) if curr.thread_cpu else None

    for tid, (u_curr, s_curr) in curr.thread_cpu.items():
        if tid in prev.thread_cpu:
            u_prev, s_prev = prev.thread_cpu[tid]
            delta = (u_curr + s_curr) - (u_prev + s_prev)
            if delta > 0:
                total_delta += delta
                if tid == main_tid:
                    main_delta = delta

    if total_delta == 0:
        return 0.0
    return (main_delta / total_delta) * 100.0


def print_summary(samples: list[Sample], pid: int) -> None:
    """Print a human-readable summary of the profiling session."""
    if len(samples) < 2:
        print("Not enough samples for summary.", file=sys.stderr)
        return

    duration = samples[-1].timestamp - samples[0].timestamp

    # RSS stats
    rss_values = [s.rss_kb for s in samples if s.rss_kb is not None]
    # CPU stats (total ticks over the session)
    first = samples[0]
    last = samples[-1]

    print(f"\n{'=' * 60}")
    print(f"  Live Profile Summary — PID {pid}")
    print(f"  Duration: {duration:.1f}s  |  Samples: {len(samples)}")
    print(f"{'=' * 60}")

    if rss_values:
        print(f"\n  RSS (kB):")
        print(f"    Min:    {min(rss_values):>10,}")
        print(f"    Max:    {max(rss_values):>10,}")
        print(f"    Mean:   {statistics.mean(rss_values):>10,.0f}")
        print(f"    Stdev:  {statistics.stdev(rss_values):>10,.0f}" if len(rss_values) > 1 else "")
        growth = rss_values[-1] - rss_values[0]
        print(f"    Growth: {growth:>+10,} kB ({growth * 100.0 / max(rss_values[0], 1):+.1f}%)")

    if first.cpu_utime is not None and last.cpu_utime is not None:
        total_ticks = (
            (last.cpu_utime + (last.cpu_stime or 0))
            - (first.cpu_utime + (first.cpu_stime or 0))
        )
        # Approximate: 100 ticks/sec on most Linux (sysconf SC_CLK_TCK)
        cpu_seconds = total_ticks / 100.0
        avg_cpu_pct = (cpu_seconds / duration) * 100.0
        print(f"\n  CPU:")
        print(f"    Total CPU time:  {cpu_seconds:>8.2f}s")
        print(f"    Avg CPU usage:   {avg_cpu_pct:>8.1f}%")

    # Context switch summary
    if first.vol_ctx_switches is not None and last.vol_ctx_switches is not None:
        vol_total = last.vol_ctx_switches - first.vol_ctx_switches
        nonvol_total = (last.nonvol_ctx_switches or 0) - (first.nonvol_ctx_switches or 0)
        total_ctx = vol_total + nonvol_total
        vol_pct = (vol_total / max(total_ctx, 1)) * 100.0
        print(f"\n  Context Switches:")
        print(f"    Voluntary:      {vol_total:>10,} ({vol_pct:.0f}%)")
        print(f"    Involuntary:    {nonvol_total:>10,} ({100.0 - vol_pct:.0f}%)")
        print(f"    Per second:     {total_ctx / max(duration, 0.1):>10,.0f}")

    # Main thread CPU dominance
    main_pcts = []
    for i in range(1, len(samples)):
        pct = compute_main_thread_pct(samples[i - 1], samples[i])
        if pct > 0:
            main_pcts.append(pct)
    if main_pcts:
        print(f"\n  Main Thread CPU Share:")
        print(f"    Mean:   {statistics.mean(main_pcts):>8.1f}%")
        print(f"    Min:    {min(main_pcts):>8.1f}%")
        print(f"    Max:    {max(main_pcts):>8.1f}%")

    # FD count
    fd_values = [s.fd_count for s in samples if s.fd_count is not None]
    if fd_values:
        print(f"\n  File Descriptors:")
        print(f"    Min:    {min(fd_values):>8}")
        print(f"    Max:    {max(fd_values):>8}")
        fd_growth = fd_values[-1] - fd_values[0]
        print(f"    Growth: {fd_growth:>+8}")

    # Thread count
    thread_counts = [len(s.thread_cpu) for s in samples if s.thread_cpu]
    if thread_counts:
        print(f"\n  Threads:")
        print(f"    Min:    {min(thread_counts):>8}")
        print(f"    Max:    {max(thread_counts):>8}")

    print(f"\n{'=' * 60}\n")


# ──────────────────────────────────────────────────────────────────────
# Main
# ──────────────────────────────────────────────────────────────────────

def main() -> None:
    parser = argparse.ArgumentParser(
        description="Live QA profiling via /proc sampling for the TUI dashboard",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=__doc__,
    )
    parser.add_argument("pid", type=int, help="PID of the TUI dashboard process")
    parser.add_argument(
        "--duration", type=int, default=60,
        help="Sampling duration in seconds (default: 60)",
    )
    parser.add_argument(
        "--interval", type=float, default=1.0,
        help="Sampling interval in seconds (default: 1.0)",
    )
    parser.add_argument(
        "--output", type=str, default=None,
        help="Output TSV file path (default: tui_profile_<PID>_<timestamp>.tsv)",
    )
    args = parser.parse_args()

    pid = args.pid

    # Validate PID exists
    if not os.path.isdir(f"/proc/{pid}"):
        print(f"Error: PID {pid} not found in /proc", file=sys.stderr)
        sys.exit(1)

    # Determine output path
    if args.output:
        output_path = pathlib.Path(args.output)
    else:
        timestamp = int(time.time())
        output_path = pathlib.Path(f"tui_profile_{pid}_{timestamp}.tsv")

    print(f"Profiling PID {pid} for {args.duration}s at {args.interval}s intervals")
    print(f"Output: {output_path}")

    samples: list[Sample] = []
    end_time = time.monotonic() + args.duration

    try:
        while time.monotonic() < end_time:
            sample = collect_sample(pid)
            samples.append(sample)

            # Brief progress indicator
            elapsed = sample.timestamp - samples[0].timestamp if len(samples) > 1 else 0
            rss_str = f"{sample.rss_kb:,} kB" if sample.rss_kb else "N/A"
            fd_str = str(sample.fd_count) if sample.fd_count is not None else "N/A"
            print(
                f"\r  [{elapsed:5.1f}s] RSS={rss_str}  FDs={fd_str}  "
                f"Threads={len(sample.thread_cpu)}",
                end="",
                flush=True,
            )

            time.sleep(args.interval)

    except KeyboardInterrupt:
        print("\n\nInterrupted — writing partial results.")

    if not samples:
        print("No samples collected.", file=sys.stderr)
        sys.exit(1)

    write_tsv(samples, output_path)
    print(f"\nWrote {len(samples)} samples to {output_path}")
    print_summary(samples, pid)


if __name__ == "__main__":
    main()
