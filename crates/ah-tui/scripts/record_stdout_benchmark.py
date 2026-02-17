#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Benchmark heavy stdout handling for terminal tooling.

This benchmark mirrors the workload described in Claude Code's Bash-tool optimization post:
writing a large amount of data to stdout repeatedly.

Workload:
  - Run `dd if=/dev/zero bs=1M count=<chunk_mb>` for `<iterations>` iterations.
  - Default is 1 GiB per iteration, 10 iterations (10 GiB total).

Metrics:
  - Wall-clock elapsed time
  - Throughput (GiB/s)
  - Peak RSS of the benchmarked process via /proc/<pid>/status sampling

Artifacts:
  - suite.json (all run metadata + summary)
  - per-run rss_samples.tsv + stderr.log + run.sh
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import shlex
import shutil
import statistics
import subprocess
import time
from dataclasses import asdict, dataclass
from typing import Any


REPO_ROOT = pathlib.Path(__file__).resolve().parents[3]
DEFAULT_AH_BIN = REPO_ROOT / "target" / "release" / "ah"
DEFAULT_CODEX_BIN = "codex"
DEFAULT_OUTPUT_ROOT = REPO_ROOT / ".checkpoint" / "logs" / "record-stdout-bench"


def now_utc_date() -> str:
    return time.strftime("%Y-%m-%d", time.gmtime())


def now_local_ts() -> str:
    return time.strftime("%Y-%m-%d-%H%M%S", time.localtime())


def read_vmrss_kb(pid: int) -> int | None:
    path = pathlib.Path("/proc") / str(pid) / "status"
    try:
        with path.open("r", encoding="utf-8") as f:
            for line in f:
                if not line.startswith("VmRSS:"):
                    continue
                parts = line.split()
                if len(parts) >= 2:
                    return int(parts[1])
                return None
    except (FileNotFoundError, ProcessLookupError, PermissionError, ValueError):
        return None
    return None


def shell_quote_argv(argv: list[str]) -> str:
    return " ".join(shlex.quote(x) for x in argv)


@dataclass
class RunResult:
    run_index: int
    driver: str
    tool: str
    exit_code: int | None
    timed_out: bool
    elapsed_s: float
    throughput_gib_s: float
    peak_rss_mb: float
    peak_rss_kb: int
    last_rss_mb: float
    last_rss_kb: int
    command: list[str]
    bytes_total: int
    iterations: int
    chunk_mb: int
    rss_sample_count: int
    stderr_bytes: int
    run_dir: str


@dataclass
class Summary:
    runs: int
    elapsed_mean_s: float
    elapsed_median_s: float
    throughput_mean_gib_s: float
    throughput_median_gib_s: float
    peak_rss_mean_mb: float
    peak_rss_median_mb: float
    last_rss_mean_mb: float
    last_rss_median_mb: float


def workload_shell_command(iterations: int, chunk_mb: int, post_work_sleep_s: float) -> str:
    # Uses dd to stream binary bytes from /dev/zero to stdout with minimal userspace overhead.
    cmd = (
        f"for i in $(seq 1 {iterations}); do "
        f"dd if=/dev/zero bs=1M count={chunk_mb} status=none; "
        "done"
    )
    if post_work_sleep_s > 0:
        cmd += f"; sleep {post_work_sleep_s}"
    return cmd


def run_once(
    run_index: int,
    *,
    driver: str,
    ah_bin: pathlib.Path,
    codex_bin: str,
    iterations: int,
    chunk_mb: int,
    cols: int,
    rows: int,
    sample_interval_ms: int,
    timeout_s: float,
    post_work_sleep_s: float,
    output_root: pathlib.Path,
) -> RunResult:
    run_dir = output_root / f"run-{run_index:02d}"
    run_dir.mkdir(parents=True, exist_ok=True)

    workload = workload_shell_command(iterations, chunk_mb, post_work_sleep_s)
    env = os.environ.copy()
    if driver == "ah-record":
        state_dir = run_dir / "state"
        (state_dir / "ah_home").mkdir(parents=True, exist_ok=True)
        (state_dir / "sockets").mkdir(parents=True, exist_ok=True)
        cmd = [
            str(ah_bin),
            "agent",
            "record",
            "--headless",
            "--cols",
            str(cols),
            "--rows",
            str(rows),
            "--",
            "bash",
            "-lc",
            workload,
        ]
        env["AH_HOME"] = str(state_dir / "ah_home")
        env["AH_SOCKET_DIR"] = str(state_dir / "sockets")
        tool_name = "Agent Harbor"
    elif driver == "codex-sandbox-linux":
        cmd = [codex_bin, "sandbox", "linux", "bash", "-lc", workload]
        tool_name = "Codex CLI (sandbox linux)"
    else:
        raise ValueError(f"unsupported driver: {driver}")

    run_script_lines = ["#!/usr/bin/env bash", "set -euo pipefail"]
    if driver == "ah-record":
        run_script_lines.append(f"AH_HOME={shlex.quote(env['AH_HOME'])}")
        run_script_lines.append(f"AH_SOCKET_DIR={shlex.quote(env['AH_SOCKET_DIR'])}")
        run_script_lines.append(
            "AH_HOME=${AH_HOME} AH_SOCKET_DIR=${AH_SOCKET_DIR} "
            f"{shell_quote_argv(cmd)} > /dev/null"
        )
    else:
        run_script_lines.append(f"{shell_quote_argv(cmd)} > /dev/null")
    (run_dir / "run.sh").write_text("\n".join(run_script_lines) + "\n", encoding="utf-8")
    (run_dir / "run.sh").chmod(0o755)

    start = time.monotonic()
    proc = subprocess.Popen(
        cmd,
        cwd=str(REPO_ROOT),
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=False,
    )

    samples: list[tuple[float, int]] = []
    peak_rss_kb = 0
    last_rss_kb = 0
    timed_out = False

    interval_s = max(sample_interval_ms, 1) / 1000.0
    while True:
        now = time.monotonic()
        elapsed = now - start

        rss_kb = read_vmrss_kb(proc.pid)
        if rss_kb is not None:
            samples.append((elapsed, rss_kb))
            if rss_kb > peak_rss_kb:
                peak_rss_kb = rss_kb
            last_rss_kb = rss_kb

        if proc.poll() is not None:
            break

        if elapsed > timeout_s:
            timed_out = True
            proc.kill()
            break

        time.sleep(interval_s)

    stderr_data = b""
    try:
        _stdout_data, stderr_data = proc.communicate(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        _stdout_data, stderr_data = proc.communicate()

    elapsed_s = time.monotonic() - start
    bytes_total = iterations * chunk_mb * 1024 * 1024
    gib_total = bytes_total / float(1024**3)
    throughput_gib_s = gib_total / elapsed_s if elapsed_s > 0 else 0.0
    peak_rss_mb = peak_rss_kb / 1024.0
    last_rss_mb = last_rss_kb / 1024.0

    rss_tsv = run_dir / "rss_samples.tsv"
    with rss_tsv.open("w", encoding="utf-8") as f:
        f.write("elapsed_s\trss_kb\n")
        for s_elapsed, s_rss in samples:
            f.write(f"{s_elapsed:.3f}\t{s_rss}\n")

    if stderr_data:
        (run_dir / "stderr.log").write_bytes(stderr_data)

    return RunResult(
        run_index=run_index,
        driver=driver,
        tool=tool_name,
        exit_code=proc.returncode,
        timed_out=timed_out,
        elapsed_s=elapsed_s,
        throughput_gib_s=throughput_gib_s,
        peak_rss_mb=peak_rss_mb,
        peak_rss_kb=peak_rss_kb,
        last_rss_mb=last_rss_mb,
        last_rss_kb=last_rss_kb,
        command=cmd,
        bytes_total=bytes_total,
        iterations=iterations,
        chunk_mb=chunk_mb,
        rss_sample_count=len(samples),
        stderr_bytes=len(stderr_data),
        run_dir=str(run_dir),
    )


def summarize(results: list[RunResult]) -> Summary:
    elapsed = [r.elapsed_s for r in results]
    throughput = [r.throughput_gib_s for r in results]
    rss = [r.peak_rss_mb for r in results]
    last_rss = [r.last_rss_mb for r in results]
    return Summary(
        runs=len(results),
        elapsed_mean_s=statistics.mean(elapsed),
        elapsed_median_s=statistics.median(elapsed),
        throughput_mean_gib_s=statistics.mean(throughput),
        throughput_median_gib_s=statistics.median(throughput),
        peak_rss_mean_mb=statistics.mean(rss),
        peak_rss_median_mb=statistics.median(rss),
        last_rss_mean_mb=statistics.mean(last_rss),
        last_rss_median_mb=statistics.median(last_rss),
    )


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser()
    p.add_argument(
        "--driver",
        choices=["ah-record", "codex-sandbox-linux"],
        default="ah-record",
        help="Execution driver to benchmark.",
    )
    p.add_argument("--ah-bin", type=pathlib.Path, default=DEFAULT_AH_BIN)
    p.add_argument("--codex-bin", type=str, default=DEFAULT_CODEX_BIN)
    p.add_argument("--runs", type=int, default=1)
    p.add_argument("--iterations", type=int, default=10)
    p.add_argument("--chunk-mb", type=int, default=1024)
    p.add_argument("--cols", type=int, default=160)
    p.add_argument("--rows", type=int, default=40)
    p.add_argument("--sample-interval-ms", type=int, default=50)
    p.add_argument("--timeout-s", type=float, default=900.0)
    p.add_argument(
        "--post-work-sleep-s",
        type=float,
        default=0.0,
        help=(
            "Sleep inside the benchmarked command after stdout workload, "
            "to sample steady-state RSS before process exit."
        ),
    )
    p.add_argument("--output-dir", type=pathlib.Path, default=DEFAULT_OUTPUT_ROOT)
    return p.parse_args()


def main() -> int:
    args = parse_args()

    if args.runs <= 0:
        raise SystemExit("--runs must be > 0")
    if args.iterations <= 0:
        raise SystemExit("--iterations must be > 0")
    if args.chunk_mb <= 0:
        raise SystemExit("--chunk-mb must be > 0")

    ah_bin = args.ah_bin.resolve()
    if args.driver == "ah-record" and not ah_bin.exists():
        raise SystemExit(f"ah binary not found: {ah_bin}")
    if args.driver == "codex-sandbox-linux":
        codex_path = shutil.which(args.codex_bin)
        if codex_path is None:
            raise SystemExit(f"codex binary not found in PATH: {args.codex_bin}")
    else:
        codex_path = None

    output_root = args.output_dir / f"{now_utc_date()}-{now_local_ts()}-{os.getpid()}"
    output_root.mkdir(parents=True, exist_ok=True)

    results: list[RunResult] = []
    for i in range(1, args.runs + 1):
        print(
            f"[run {i}/{args.runs}] benchmarking {args.driver} stdout path...",
            flush=True,
        )
        result = run_once(
            i,
            driver=args.driver,
            ah_bin=ah_bin,
            codex_bin=codex_path or args.codex_bin,
            iterations=args.iterations,
            chunk_mb=args.chunk_mb,
            cols=args.cols,
            rows=args.rows,
            sample_interval_ms=args.sample_interval_ms,
            timeout_s=args.timeout_s,
            post_work_sleep_s=args.post_work_sleep_s,
            output_root=output_root,
        )
        results.append(result)

        gib = result.bytes_total / float(1024**3)
        print(
            f"  elapsed={result.elapsed_s:.2f}s throughput={result.throughput_gib_s:.2f}GiB/s "
            f"peak_rss={result.peak_rss_mb:.1f}MB last_rss={result.last_rss_mb:.1f}MB "
            f"bytes={gib:.1f}GiB exit={result.exit_code} "
            f"timeout={result.timed_out}",
            flush=True,
        )

    summary = summarize(results)

    payload: dict[str, Any] = {
        "date": now_utc_date(),
        "git_head": subprocess.check_output(
            ["git", "rev-parse", "--short", "HEAD"], cwd=str(REPO_ROOT), text=True
        )
        .strip(),
        "driver": args.driver,
        "tool": results[0].tool if results else "",
        "ah_bin": str(ah_bin),
        "codex_bin": codex_path or args.codex_bin,
        "params": {
            "runs": args.runs,
            "iterations": args.iterations,
            "chunk_mb": args.chunk_mb,
            "total_gib_per_run": (args.iterations * args.chunk_mb) / 1024.0,
            "cols": args.cols,
            "rows": args.rows,
            "sample_interval_ms": args.sample_interval_ms,
            "timeout_s": args.timeout_s,
            "post_work_sleep_s": args.post_work_sleep_s,
        },
        "results": [asdict(r) for r in results],
        "summary": asdict(summary),
    }
    (output_root / "suite.json").write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")

    print("\nSummary:")
    print(f"  runs={summary.runs}")
    print(f"  elapsed mean/median: {summary.elapsed_mean_s:.2f}s / {summary.elapsed_median_s:.2f}s")
    print(
        "  throughput mean/median: "
        f"{summary.throughput_mean_gib_s:.2f}GiB/s / {summary.throughput_median_gib_s:.2f}GiB/s"
    )
    print(
        "  peak RSS mean/median: "
        f"{summary.peak_rss_mean_mb:.1f}MB / {summary.peak_rss_median_mb:.1f}MB"
    )
    print(
        "  last RSS mean/median: "
        f"{summary.last_rss_mean_mb:.1f}MB / {summary.last_rss_median_mb:.1f}MB"
    )
    print(f"  artifacts: {output_root}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
