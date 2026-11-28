#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The hub hot-path harness's CI gate (HHP-M1, specs/REST-Service/API.md HPA-AREQ3).

Compares the p99 of each measured path in one or more `ah-hub-loadgen`
reports against the baseline stored on this CI host, and fails on a
regression of more than the threshold (25 %).

- Several reports (repeats of the same scaled-down run) are reduced to the
  median p99 per path, which keeps one noisy run from failing the gate.
- A path is gated only when every report measured it at least
  `--min-samples` times; with fewer the p99 is noise.
- A regression must also exceed `--floor-ms` in absolute terms: at the
  scale CI runs, a few paths answer in well under a millisecond, where 25 %
  is scheduler jitter.
- Requests that failed are a regression of their own: a path whose error
  rate rises above `--max-error-rate` fails. Such a run is never stored as
  a first baseline either: it means a broken harness or setup.
- Requests still open when the run's drain ended (the report's
  `incomplete`, compared per run) are a property of today's hub, so the
  baseline records them: a gated path regresses when its incomplete count
  per run rises by more than max(1, 10 %) over the baseline's (the counts
  jitter between runs, as the p99 does).
- Requests that hit the load generator's client timeout (the report's
  `timed_out`, not counted in `errors`) are treated the same way: recorded
  in the baseline, a regression only when they rise per run by more than
  max(1, 10 %).
- An improvement (fewer incomplete or timed-out requests, or a p99 below
  the baseline by the same threshold and floor) never fails and is reported
  as `improved`.

The baseline is `<baseline-dir>/<host>.json`, one per CI host since hosts
differ. With no baseline the run is stored as one and the gate passes;
`--update` replaces it, a deliberate re-baselining (e.g. after an
improvement lands, such as a path's incomplete count reaching 0, or after
the host changes). The baseline never follows an improvement on its own, so
a lucky run never becomes the reference.

A baseline is only compared with runs of the same workload (the report's
`workload`: scale, upload shape, client counts...). When they differ, no path
is gated and nothing is stored; the gate says what changed and asks for a
re-baselining. The same holds for the host's CPU frequency policy (governor,
turbo, energy preference, frequency limits; `--cpu-policy`, written before
the runs by `ci_gate.py snapshot-cpu-policy OUT`): clocks that differ make
p99s that differ. Current frequencies are recorded but not compared.

`--mode report` (the default until HPA-AREQ3 is approved) records the
verdict and prints a `REGRESSION:` line but exits 0; `--mode enforce` (CI:
HUB_PERF_GATE=enforce) fails the build. `--summary FILE` appends the table
as Markdown (e.g. to $GITHUB_STEP_SUMMARY).

Usage:
  ci_gate.py snapshot-cpu-policy OUT.json
  ci_gate.py --baseline-dir DIR [--cpu-policy FILE] [--host NAME] [--update] [--mode report|enforce]
             [--summary FILE] REPORT.json...
"""

from __future__ import annotations

import argparse
import json
import os
import socket
import statistics
import sys
from dataclasses import dataclass
from pathlib import Path

DEFAULT_THRESHOLD = 1.25
DEFAULT_FLOOR_MS = 2.0
DEFAULT_MIN_SAMPLES = 50
DEFAULT_MAX_ERROR_RATE = 0.01
# A rise in incomplete or timed-out requests per run counts when it exceeds
# both of these.
INCOMPLETE_TOLERANCE = 1.0
INCOMPLETE_TOLERANCE_RATIO = 0.10


def incomplete_rose(current: float, baseline: float) -> bool:
    """More incomplete (or timed-out) requests per run than the baseline,
    beyond jitter: a rise of more than max(1, 10 %)."""
    return current - baseline > max(INCOMPLETE_TOLERANCE, baseline * INCOMPLETE_TOLERANCE_RATIO)


@dataclass
class PathSummary:
    name: str
    p99_ms: float
    samples: int
    errors: int
    incomplete: int = 0
    runs: int = 1
    timed_out: int = 0

    @property
    def incomplete_per_run(self) -> float:
        return self.incomplete / self.runs if self.runs else 0.0

    @property
    def timed_out_per_run(self) -> float:
        return self.timed_out / self.runs if self.runs else 0.0

    @property
    def error_rate(self) -> float:
        total = self.samples + self.errors
        return self.errors / total if total else 0.0


def summarize(reports: list[dict]) -> dict[str, PathSummary]:
    """The median p99 of each path over `reports`, with the smallest sample
    count and the total errors. A path missing from a report counts as zero
    samples there."""
    names = sorted({p["name"] for r in reports for p in r.get("paths", [])})
    out: dict[str, PathSummary] = {}
    for name in names:
        rows = [next((p for p in r.get("paths", []) if p["name"] == name), None) for r in reports]
        present = [row for row in rows if row is not None]
        out[name] = PathSummary(
            name=name,
            p99_ms=statistics.median(float(row["p99_ms"]) for row in present),
            samples=min(int(row["count"]) if row else 0 for row in rows),
            errors=sum(int(row.get("errors", 0)) for row in present),
            incomplete=sum(int(row.get("incomplete", 0)) for row in present),
            runs=len(reports),
            timed_out=sum(int(row.get("timed_out", 0)) for row in present),
        )
    return out


@dataclass
class Verdict:
    name: str
    baseline_ms: float | None
    current_ms: float
    ratio: float | None
    # "ok", "improved", "REGRESSED", "ERRORS", "INCOMPLETE", "TIMED_OUT", "new", "thin"
    status: str
    incomplete: float = 0.0  # per run
    baseline_incomplete: float | None = None  # per run
    timed_out: float = 0.0  # per run
    baseline_timed_out: float | None = None  # per run


def compare(
    current: dict[str, PathSummary],
    baseline: dict[str, dict],
    threshold: float = DEFAULT_THRESHOLD,
    floor_ms: float = DEFAULT_FLOOR_MS,
    min_samples: int = DEFAULT_MIN_SAMPLES,
    max_error_rate: float = DEFAULT_MAX_ERROR_RATE,
) -> list[Verdict]:
    verdicts = []
    for name, path in sorted(current.items()):
        base = baseline.get(name)
        base_ms = float(base["p99_ms"]) if base else None
        # Baselines stored before incomplete counts were recorded had none.
        base_incomplete = float(base.get("incomplete_per_run", 0.0)) if base else None
        base_timed_out = float(base.get("timed_out_per_run", 0.0)) if base else None
        ratio = path.p99_ms / base_ms if base_ms else None
        incomplete = path.incomplete_per_run
        timed_out = path.timed_out_per_run
        # A thin path is not gated at all, not even on its errors.
        if path.samples < min_samples:
            status = "thin"
        elif path.error_rate > max_error_rate:
            status = "ERRORS"
        elif base_ms is None or base_incomplete is None or base_timed_out is None:
            status = "new"
        elif incomplete_rose(incomplete, base_incomplete):
            status = "INCOMPLETE"
        elif incomplete_rose(timed_out, base_timed_out):
            status = "TIMED_OUT"
        elif path.p99_ms > base_ms * threshold and path.p99_ms - base_ms > floor_ms:
            status = "REGRESSED"
        elif (
            incomplete < base_incomplete
            or timed_out < base_timed_out
            or (path.p99_ms * threshold < base_ms and base_ms - path.p99_ms > floor_ms)
        ):
            status = "improved"
        else:
            status = "ok"
        verdicts.append(
            Verdict(
                name, base_ms, path.p99_ms, ratio, status, incomplete, base_incomplete, timed_out, base_timed_out
            )
        )
    return verdicts


FAILING = ("REGRESSED", "ERRORS", "INCOMPLETE", "TIMED_OUT")


def failed(verdicts: list[Verdict]) -> bool:
    return any(v.status in FAILING for v in verdicts)


def table(verdicts: list[Verdict]) -> str:
    lines = [
        f"{'path':<28} {'baseline p99':>13} {'p99':>10} {'ratio':>7} {'incomplete/run':>16} {'timed out/run':>16}"
        "  status"
    ]
    for v in verdicts:
        base = f"{v.baseline_ms:.2f} ms" if v.baseline_ms is not None else "-"
        ratio = f"{v.ratio:.2f}" if v.ratio is not None else "-"
        lines.append(
            f"{v.name:<28} {base:>13} {v.current_ms:>7.2f} ms {ratio:>7} {incomplete_cell(v):>16}"
            f" {timed_out_cell(v):>16}  {v.status}"
        )
    return "\n".join(lines)


def count_cell(current: float, baseline: float | None) -> str:
    """A per-run count, with the baseline's when it had any."""
    cell = f"{current:g}"
    if baseline:
        cell += f" (was {baseline:g})"
    return cell


def incomplete_cell(v: Verdict) -> str:
    return count_cell(v.incomplete, v.baseline_incomplete)


def timed_out_cell(v: Verdict) -> str:
    return count_cell(v.timed_out, v.baseline_timed_out)


def markdown(verdicts: list[Verdict], heading: str) -> str:
    lines = [
        f"### {heading}",
        "",
        "| path | baseline p99 | p99 | ratio | incomplete/run | timed out/run | status |",
        "|---|---:|---:|---:|---:|---:|---|",
    ]
    for v in verdicts:
        base = f"{v.baseline_ms:.2f} ms" if v.baseline_ms is not None else "-"
        ratio = f"{v.ratio:.2f}" if v.ratio is not None else "-"
        lines.append(
            f"| {v.name} | {base} | {v.current_ms:.2f} ms | {ratio} | {incomplete_cell(v)} | {timed_out_cell(v)}"
            f" | {v.status} |"
        )
    return "\n".join(lines) + "\n"


def workload_changes(baseline: dict | None, workload: dict | None) -> list[str]:
    """How the run's workload differs from the one the baseline measured, as
    "key: before -> now" lines; empty when either is unknown or they match."""
    before = (baseline or {}).get("workload")
    if not isinstance(before, dict) or not isinstance(workload, dict):
        return []
    keys = sorted(set(before) | set(workload))
    return [f"{k}: {before.get(k, '-')} -> {workload.get(k, '-')}" for k in keys if before.get(k) != workload.get(k)]


# The CPU frequency policy keys a baseline is compared on; `cur_khz` is
# recorded alongside but not compared, since it moves from moment to moment.
CPU_POLICY_KEYS = ("driver", "governor", "turbo", "energy_preference", "min_khz", "max_khz")


def snapshot_cpu_policy(sysfs: Path = Path("/sys/devices/system/cpu")) -> dict:
    """The host's CPU frequency policy over all CPUs that have cpufreq. A key
    whose CPUs disagree holds the sorted distinct values joined by ","."""

    def read(path: Path) -> str | None:
        try:
            return path.read_text().strip()
        except OSError:
            return None

    per_cpu: dict[str, set[str]] = {k: set() for k in ("driver", "governor", "energy_preference", "min_khz", "max_khz")}
    cur: list[int] = []
    for freq in sorted(sysfs.glob("cpu[0-9]*/cpufreq")):
        for key, name in (
            ("driver", "scaling_driver"),
            ("governor", "scaling_governor"),
            ("energy_preference", "energy_performance_preference"),
            ("min_khz", "scaling_min_freq"),
            ("max_khz", "scaling_max_freq"),
        ):
            value = read(freq / name)
            if value is not None:
                per_cpu[key].add(value)
        value = read(freq / "scaling_cur_freq")
        if value and value.isdigit():
            cur.append(int(value))
    policy: dict = {k: ",".join(sorted(v)) or None for k, v in per_cpu.items()}
    no_turbo = read(sysfs / "intel_pstate" / "no_turbo")
    boost = read(sysfs / "cpufreq" / "boost")
    policy["turbo"] = "off" if no_turbo == "1" or boost == "0" else ("on" if no_turbo or boost else None)
    policy["cur_khz"] = {"min": min(cur), "max": max(cur)} if cur else None
    return policy


def cpu_policy_changes(baseline: dict | None, policy: dict | None) -> list[str]:
    """How the run's CPU policy differs from the baseline's, as
    "cpu.key: before -> now" lines. A baseline recorded before policies were
    recorded (or a run without one) compares as unknown, not as a change."""
    before = (baseline or {}).get("cpu_policy")
    if not isinstance(before, dict) or not isinstance(policy, dict):
        return []
    return [
        f"cpu.{k}: {before.get(k, '-')} -> {policy.get(k, '-')}"
        for k in CPU_POLICY_KEYS
        if before.get(k) != policy.get(k)
    ]


def baseline_document(
    current: dict[str, PathSummary], reports: list[dict], commit: str, cpu_policy: dict | None = None
) -> dict:
    return {
        "commit": commit,
        "runs": len(reports),
        "workload": reports[0].get("workload") if reports else None,
        "cpu_policy": cpu_policy,
        "paths": {
            name: {
                "p99_ms": path.p99_ms,
                "samples": path.samples,
                "incomplete_per_run": path.incomplete_per_run,
                "timed_out_per_run": path.timed_out_per_run,
            }
            for name, path in current.items()
            if path.samples > 0
        },
    }


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if argv[:1] == ["snapshot-cpu-policy"]:
        if len(argv) != 2:
            print("usage: ci_gate.py snapshot-cpu-policy OUT.json", file=sys.stderr)
            return 2
        sysfs = Path(os.environ.get("AH_HUB_PERF_SYSFS_CPU", "/sys/devices/system/cpu"))
        Path(argv[1]).write_text(json.dumps(snapshot_cpu_policy(sysfs), indent=2) + "\n")
        return 0
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("reports", nargs="+", type=Path)
    parser.add_argument("--baseline-dir", type=Path, required=True)
    parser.add_argument("--host", default=socket.gethostname())
    parser.add_argument("--commit", default=os.environ.get("GITHUB_SHA", "unknown"))
    parser.add_argument("--update", action="store_true", help="store this run as the host's baseline")
    parser.add_argument("--threshold", type=float, default=DEFAULT_THRESHOLD)
    parser.add_argument("--floor-ms", type=float, default=DEFAULT_FLOOR_MS)
    parser.add_argument("--min-samples", type=int, default=DEFAULT_MIN_SAMPLES)
    parser.add_argument("--max-error-rate", type=float, default=DEFAULT_MAX_ERROR_RATE)
    parser.add_argument(
        "--mode",
        choices=("report", "enforce"),
        default="report",
        help="report: never fail, print a REGRESSION line; enforce: exit 1 on a regression",
    )
    parser.add_argument("--summary", type=Path, help="append the table as Markdown to this file")
    parser.add_argument(
        "--cpu-policy", type=Path, help="the host's CPU frequency policy (snapshot-cpu-policy), recorded and compared"
    )
    args = parser.parse_args(argv)

    reports = [json.loads(path.read_text()) for path in args.reports]
    current = summarize(reports)
    baseline_path = args.baseline_dir / f"{args.host}.json"
    baseline = json.loads(baseline_path.read_text()) if baseline_path.exists() else None
    cpu_policy = json.loads(args.cpu_policy.read_text()) if args.cpu_policy and args.cpu_policy.exists() else None
    changes = workload_changes(baseline, reports[0].get("workload") if reports else None)
    changes += cpu_policy_changes(baseline, cpu_policy)
    args.cpu_policy_doc = cpu_policy
    if cpu_policy:
        cur = cpu_policy.get("cur_khz") or {}
        print(
            "cpu policy: "
            + ", ".join(f"{k}={cpu_policy.get(k)}" for k in CPU_POLICY_KEYS)
            + (f", cur={cur.get('min')}-{cur.get('max')} kHz" if cur else "")
        )
        if baseline and "cpu_policy" not in baseline:
            print("the baseline predates recorded CPU policies; re-baseline to record this host's")

    verdicts = compare(
        current,
        {} if changes else (baseline or {}).get("paths", {}),
        threshold=args.threshold,
        floor_ms=args.floor_ms,
        min_samples=args.min_samples,
        max_error_rate=args.max_error_rate,
    )
    if baseline:
        print(f"baseline: {baseline_path} (commit {baseline.get('commit', '?')}, {baseline.get('runs', '?')} runs)")
    print(table(verdicts))

    if changes and not args.update:
        print(
            "the workload differs from the baseline's, so no path was gated and nothing was stored "
            "(re-baseline with workflow_dispatch update_baseline):\n  " + "\n  ".join(changes)
        )
        status = "not gated: the workload differs from the baseline's"
    else:
        status = gate(args, verdicts, baseline, baseline_path, current, reports)
    if args.summary:
        heading = f"Hub hot paths on {args.host} ({args.mode} mode): {status}"
        with args.summary.open("a") as out:
            out.write(markdown(verdicts, heading))
    if status in ("ok", "stored") or status.startswith("not gated"):
        return 0
    print(f"REGRESSION: {status}", file=sys.stderr)
    if args.mode == "report":
        print("report-only mode (HUB_PERF_GATE is not 'enforce'): not failing the build", file=sys.stderr)
        return 0
    return 1


def gate(args, verdicts, baseline, baseline_path, current, reports) -> str:
    """Stores the baseline when due; returns "ok", "stored" or why it failed."""
    if baseline is None or args.update:
        if baseline is None and any(v.status == "ERRORS" for v in verdicts):
            return "requests failed, so the run was not stored as the baseline"
        args.baseline_dir.mkdir(parents=True, exist_ok=True)
        tmp = baseline_path.with_suffix(".json.tmp")
        tmp.write_text(json.dumps(baseline_document(current, reports, args.commit, getattr(args, "cpu_policy_doc", None)), indent=2) + "\n")
        tmp.replace(baseline_path)
        print(f"stored as the baseline of {args.host}: {baseline_path}")
        return "stored"
    # Shown whether or not another path regressed.
    for v in verdicts:
        for what, now, before in (
            ("incomplete", v.incomplete, v.baseline_incomplete),
            ("timed-out", v.timed_out, v.baseline_timed_out),
        ):
            if v.status == "improved" and now == 0 and before:
                print(
                    f"{v.name}: no {what} requests now (the baseline had {before:g} per run); "
                    "once the fix is confirmed, re-baseline with workflow_dispatch update_baseline"
                )
    if failed(verdicts):
        bad = ", ".join(f"{v.name} ({v.status})" for v in verdicts if v.status in FAILING)
        return (
            f"hub hot paths regressed: p99 over {args.threshold:.2f}x the baseline "
            f"(and {args.floor_ms} ms), errors above {args.max_error_rate:.1%}, "
            f"or more requests left incomplete or timed out than the baseline: {bad}"
        )
    return "ok"


if __name__ == "__main__":
    sys.exit(main())
