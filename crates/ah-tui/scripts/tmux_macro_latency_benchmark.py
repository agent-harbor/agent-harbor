#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Formal macro latency benchmark for TUI responsiveness regression tracking.

This wrapper runs repeated tmux macro latency measurements using
`tmux_latency_harness.py` and computes:

1) keypress->visible p50/p95/p99 medians across runs
2) idle-resume first-key median across runs
3) cross-tool deltas/ratios vs a baseline preset (default: Agent Harbor)

It can also enforce baseline thresholds for automated regression detection.
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
import pathlib
import statistics
import subprocess
import time
from typing import Any

from tmux_latency_harness import PRESETS, _parse_keys, _parse_pane_size, run_preset


REPO_ROOT = pathlib.Path(__file__).resolve().parents[3]
DEFAULT_OUTPUT_ROOT = REPO_ROOT / ".checkpoint" / "logs" / "tmux-macro-latency"
DEFAULT_BASELINE_FILE = (
    REPO_ROOT / "crates" / "ah-tui" / "scripts" / "baselines" / "tmux_macro_latency_baseline.json"
)


def now_utc_date() -> str:
    return time.strftime("%Y-%m-%d", time.gmtime())


def now_local_ts() -> str:
    return time.strftime("%Y-%m-%d-%H%M%S", time.localtime())


def git_short_head() -> str:
    try:
        out = subprocess.check_output(
            ["git", "rev-parse", "--short", "HEAD"],
            cwd=str(REPO_ROOT),
            text=True,
        ).strip()
        return out or "unknown"
    except Exception:
        return "unknown"


def ensure_stats(values: list[float]) -> dict[str, Any]:
    if not values:
        return {
            "values": [],
            "mean_ms": None,
            "median_ms": None,
            "min_ms": None,
            "max_ms": None,
        }
    return {
        "values": values,
        "mean_ms": float(statistics.mean(values)),
        "median_ms": float(statistics.median(values)),
        "min_ms": float(min(values)),
        "max_ms": float(max(values)),
    }


def summarize_preset(preset_id: str, results: list[dict[str, Any]]) -> dict[str, Any]:
    keypress_p50 = [float(r["latency"]["p50_ms"]) for r in results]
    keypress_p95 = [float(r["latency"]["p95_ms"]) for r in results]
    keypress_p99 = [float(r["latency"]["p99_ms"]) for r in results]
    capture_p50 = [float(r["capture_pane_ms"]["p50_ms"]) for r in results]

    idle_values: list[float] = []
    for r in results:
        idle = r.get("idle_latency_ms")
        if idle is not None:
            idle_values.append(float(idle))

    versions = sorted({str(r.get("version", "unknown")) for r in results})
    return {
        "preset_id": preset_id,
        "tool": str(results[0].get("tool", preset_id)),
        "versions": versions,
        "runs": len(results),
        "pane": str(results[0].get("pane", "")),
        "action": str(results[0].get("action", "")),
        "samples_per_run": int(results[0].get("samples", 0)),
        "keypress_p50_ms": ensure_stats(keypress_p50),
        "keypress_p95_ms": ensure_stats(keypress_p95),
        "keypress_p99_ms": ensure_stats(keypress_p99),
        "idle_resume_ms": ensure_stats(idle_values),
        "capture_p50_ms": ensure_stats(capture_p50),
    }


def metric_median(summary: dict[str, Any], key: str) -> float | None:
    metric = summary.get(key, {})
    val = metric.get("median_ms")
    if val is None:
        return None
    return float(val)


def compare_against_baseline(
    summary_by_preset: dict[str, dict[str, Any]],
    baseline_preset: str,
) -> dict[str, Any]:
    baseline = summary_by_preset.get(baseline_preset)
    if baseline is None:
        return {"baseline_preset": baseline_preset, "comparisons": {}}

    base_p50 = metric_median(baseline, "keypress_p50_ms")
    base_p95 = metric_median(baseline, "keypress_p95_ms")
    base_p99 = metric_median(baseline, "keypress_p99_ms")
    base_idle = metric_median(baseline, "idle_resume_ms")

    out: dict[str, Any] = {}
    for preset_id, summary in summary_by_preset.items():
        if preset_id == baseline_preset:
            continue
        p50 = metric_median(summary, "keypress_p50_ms")
        p95 = metric_median(summary, "keypress_p95_ms")
        p99 = metric_median(summary, "keypress_p99_ms")
        idle = metric_median(summary, "idle_resume_ms")

        def ratio(num: float | None, den: float | None) -> float | None:
            if num is None or den is None or den <= 0:
                return None
            return float(num / den)

        def delta(num: float | None, den: float | None) -> float | None:
            if num is None or den is None:
                return None
            return float(num - den)

        out[preset_id] = {
            "tool": summary.get("tool", preset_id),
            "keypress_p50_delta_ms": delta(p50, base_p50),
            "keypress_p95_delta_ms": delta(p95, base_p95),
            "keypress_p99_delta_ms": delta(p99, base_p99),
            "idle_resume_delta_ms": delta(idle, base_idle),
            "keypress_p50_ratio": ratio(p50, base_p50),
            "keypress_p95_ratio": ratio(p95, base_p95),
            "keypress_p99_ratio": ratio(p99, base_p99),
            "idle_resume_ratio": ratio(idle, base_idle),
        }

    return {"baseline_preset": baseline_preset, "comparisons": out}


def load_json(path: pathlib.Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def check_baseline(
    *,
    summary_by_preset: dict[str, dict[str, Any]],
    baseline_file: pathlib.Path,
) -> dict[str, Any]:
    if not baseline_file.exists():
        return {
            "enabled": True,
            "passed": False,
            "baseline_file": str(baseline_file),
            "failures": [f"baseline file not found: {baseline_file}"],
        }

    cfg = load_json(baseline_file)
    preset = str(cfg.get("preset", "agent-harbor-dashboard"))
    thresholds = cfg.get("metrics_max_ms", {})
    summary = summary_by_preset.get(preset)
    if summary is None:
        return {
            "enabled": True,
            "passed": False,
            "baseline_file": str(baseline_file),
            "failures": [f"summary is missing required preset: {preset}"],
        }

    checks: list[tuple[str, float | None, float | None]] = [
        (
            "keypress_p50_median_ms",
            metric_median(summary, "keypress_p50_ms"),
            thresholds.get("keypress_p50_median_ms"),
        ),
        (
            "keypress_p95_median_ms",
            metric_median(summary, "keypress_p95_ms"),
            thresholds.get("keypress_p95_median_ms"),
        ),
        (
            "keypress_p99_median_ms",
            metric_median(summary, "keypress_p99_ms"),
            thresholds.get("keypress_p99_median_ms"),
        ),
        (
            "idle_resume_median_ms",
            metric_median(summary, "idle_resume_ms"),
            thresholds.get("idle_resume_median_ms"),
        ),
    ]

    failures: list[str] = []
    for metric_name, actual, limit in checks:
        if limit is None:
            failures.append(f"missing threshold in baseline file: {metric_name}")
            continue
        if actual is None:
            failures.append(f"missing measured value for metric: {metric_name}")
            continue
        if float(actual) > float(limit):
            failures.append(
                f"{metric_name} regression: actual={actual:.2f}ms > baseline_max={float(limit):.2f}ms"
            )

    return {
        "enabled": True,
        "passed": len(failures) == 0,
        "baseline_file": str(baseline_file),
        "preset": preset,
        "failures": failures,
    }


def write_baseline(
    *,
    summary_by_preset: dict[str, dict[str, Any]],
    preset: str,
    baseline_file: pathlib.Path,
    source_suite_path: pathlib.Path,
    pad_ms: float,
) -> pathlib.Path:
    summary = summary_by_preset.get(preset)
    if summary is None:
        raise ValueError(f"cannot write baseline: missing preset in summary: {preset}")

    def with_pad(metric_key: str) -> float:
        value = metric_median(summary, metric_key)
        if value is None:
            raise ValueError(
                f"cannot write baseline: missing metric median for preset={preset} metric={metric_key}"
            )
        return float(value + pad_ms)

    payload = {
        "preset": preset,
        "source_suite_json": str(source_suite_path),
        "generated_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "pad_ms": pad_ms,
        "metrics_max_ms": {
            "keypress_p50_median_ms": with_pad("keypress_p50_ms"),
            "keypress_p95_median_ms": with_pad("keypress_p95_ms"),
            "keypress_p99_median_ms": with_pad("keypress_p99_ms"),
            "idle_resume_median_ms": with_pad("idle_resume_ms"),
        },
    }

    baseline_file.parent.mkdir(parents=True, exist_ok=True)
    baseline_file.write_text(
        json.dumps(payload, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    return baseline_file


def print_summary_table(summary_by_preset: dict[str, dict[str, Any]]) -> None:
    print("\nAggregate summary (median over per-run metrics):")
    print(
        "| Preset | Tool | Runs | keypress p50 (ms) | keypress p95 (ms) | "
        "keypress p99 (ms) | idle-resume (ms) |"
    )
    print(
        "| ------ | ---- | ---: | ----------------: | ----------------: | "
        "----------------: | ---------------: |"
    )
    for preset_id, summary in summary_by_preset.items():
        p50 = metric_median(summary, "keypress_p50_ms")
        p95 = metric_median(summary, "keypress_p95_ms")
        p99 = metric_median(summary, "keypress_p99_ms")
        idle = metric_median(summary, "idle_resume_ms")
        p50_s = f"{p50:.2f}" if p50 is not None else "N/A"
        p95_s = f"{p95:.2f}" if p95 is not None else "N/A"
        p99_s = f"{p99:.2f}" if p99 is not None else "N/A"
        idle_s = f"{idle:.2f}" if idle is not None else "N/A"
        print(
            f"| {preset_id} | {summary['tool']} | {summary['runs']} | {p50_s} | {p95_s} | {p99_s} | {idle_s} |"
        )


def print_comparison_table(comparison: dict[str, Any]) -> None:
    base = comparison.get("baseline_preset", "")
    rows = comparison.get("comparisons", {})
    if not rows:
        return
    print(f"\nComparison vs {base} (delta and ratio):")
    print(
        "| Preset | Tool | p50 delta (ms) | p95 delta (ms) | p99 delta (ms) | "
        "idle delta (ms) | p50 ratio | p95 ratio | p99 ratio | idle ratio |"
    )
    print(
        "| ------ | ---- | -------------: | -------------: | -------------: | "
        "--------------: | --------: | --------: | --------: | ---------: |"
    )
    for preset_id, row in rows.items():
        def f_ms(v: Any) -> str:
            return f"{float(v):.2f}" if v is not None else "N/A"

        def f_ratio(v: Any) -> str:
            return f"{float(v):.2f}x" if v is not None else "N/A"

        print(
            f"| {preset_id} | {row.get('tool', preset_id)} | "
            f"{f_ms(row.get('keypress_p50_delta_ms'))} | "
            f"{f_ms(row.get('keypress_p95_delta_ms'))} | "
            f"{f_ms(row.get('keypress_p99_delta_ms'))} | "
            f"{f_ms(row.get('idle_resume_delta_ms'))} | "
            f"{f_ratio(row.get('keypress_p50_ratio'))} | "
            f"{f_ratio(row.get('keypress_p95_ratio'))} | "
            f"{f_ratio(row.get('keypress_p99_ratio'))} | "
            f"{f_ratio(row.get('idle_resume_ratio'))} |"
        )


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser()
    p.add_argument(
        "--preset",
        action="append",
        default=[],
        choices=sorted(PRESETS.keys()),
        help="Preset to run. Repeat to run multiple; defaults to all presets.",
    )
    p.add_argument("--runs", type=int, default=5, help="Number of repeated runs per preset")
    p.add_argument("--pane", type=_parse_pane_size, default=(160, 40), help="Pane size WxH")
    p.add_argument(
        "--action-keys",
        type=_parse_keys,
        default=["a"],
        help="Keys for keypress->visible latency (comma-separated tmux send-keys tokens)",
    )
    p.add_argument("--samples", type=int, default=50, help="Number of keypress samples per run")
    p.add_argument("--poll-ms", type=int, default=2)
    p.add_argument("--timeout-ms", type=int, default=1000)
    p.add_argument("--startup-wait-s", type=float, default=2.0)
    p.add_argument("--quiesce-s", type=float, default=0.5)
    p.add_argument("--quiesce-timeout-s", type=float, default=10.0)
    p.add_argument("--inter-sample-sleep-ms", type=int, default=10)
    p.add_argument(
        "--idle-minutes",
        type=float,
        default=5.0,
        help="Idle duration before first-key latency sample in each run",
    )
    p.add_argument("--idle-keys", type=_parse_keys, default=None)
    p.add_argument("--idle-timeout-ms", type=int, default=30_000)
    p.add_argument("--output-dir", type=pathlib.Path, default=DEFAULT_OUTPUT_ROOT)
    p.add_argument(
        "--comparison-baseline-preset",
        choices=sorted(PRESETS.keys()),
        default="agent-harbor-dashboard",
        help="Baseline preset for delta/ratio comparison tables",
    )
    p.add_argument(
        "--check-baseline",
        action="store_true",
        help="Fail with non-zero exit code if baseline thresholds are exceeded",
    )
    p.add_argument("--baseline-file", type=pathlib.Path, default=DEFAULT_BASELINE_FILE)
    p.add_argument(
        "--write-baseline",
        action="store_true",
        help=(
            "Write baseline thresholds for --comparison-baseline-preset "
            "using medians from this suite"
        ),
    )
    p.add_argument(
        "--baseline-pad-ms",
        type=float,
        default=0.0,
        help="Padding added to each baseline threshold when --write-baseline is used",
    )
    return p.parse_args()


def main() -> int:
    args = parse_args()
    if args.runs <= 0:
        raise SystemExit("--runs must be > 0")
    if args.samples <= 0:
        raise SystemExit("--samples must be > 0")

    presets = args.preset or list(PRESETS.keys())
    pane_cols, pane_rows = args.pane

    run_root = args.output_dir / f"{now_utc_date()}-{now_local_ts()}-{os.getpid()}"
    run_root.mkdir(parents=True, exist_ok=True)

    per_preset_results: dict[str, list[dict[str, Any]]] = {preset_id: [] for preset_id in presets}
    runs_payload: list[dict[str, Any]] = []

    for run_index in range(1, args.runs + 1):
        run_id = f"run-{run_index:02d}"
        run_dir = run_root / run_id
        run_dir.mkdir(parents=True, exist_ok=True)

        print(f"[run {run_index}/{args.runs}] {run_id}")
        run_results_payload: list[dict[str, Any]] = []

        for preset_id in presets:
            preset = PRESETS[preset_id]
            print(f"  measuring {preset.tool_name} ({preset_id}) ...", flush=True)
            result = run_preset(
                preset,
                pane_cols=pane_cols,
                pane_rows=pane_rows,
                action_keys=args.action_keys,
                samples=args.samples,
                poll_ms=args.poll_ms,
                timeout_ms=args.timeout_ms,
                startup_wait_s=args.startup_wait_s,
                quiesce_s=args.quiesce_s,
                quiesce_timeout_s=args.quiesce_timeout_s,
                inter_sample_sleep_ms=args.inter_sample_sleep_ms,
                idle_minutes=args.idle_minutes,
                idle_keys=args.idle_keys,
                idle_timeout_ms=args.idle_timeout_ms,
                output_dir=run_dir,
                keep_tmux=False,
            )
            as_dict = dataclasses.asdict(result)
            as_dict["preset_id"] = preset_id
            per_preset_results[preset_id].append(as_dict)
            run_results_payload.append(as_dict)

            print(
                f"    keypress p50/p95/p99="
                f"{result.latency.p50_ms:.2f}/{result.latency.p95_ms:.2f}/{result.latency.p99_ms:.2f}ms "
                f"idle={result.idle_latency_ms:.2f}ms",
                flush=True,
            )

        runs_payload.append(
            {
                "run_index": run_index,
                "run_id": run_id,
                "run_dir": str(run_dir),
                "results": run_results_payload,
            }
        )

    summary_by_preset: dict[str, dict[str, Any]] = {}
    for preset_id in presets:
        summary_by_preset[preset_id] = summarize_preset(preset_id, per_preset_results[preset_id])

    comparison = compare_against_baseline(summary_by_preset, args.comparison_baseline_preset)
    baseline_check_result = (
        check_baseline(summary_by_preset=summary_by_preset, baseline_file=args.baseline_file)
        if args.check_baseline
        else {"enabled": False, "passed": True, "baseline_file": str(args.baseline_file), "failures": []}
    )

    payload = {
        "date": now_utc_date(),
        "git_head": git_short_head(),
        "params": {
            "presets": presets,
            "runs": args.runs,
            "pane": f"{pane_cols}x{pane_rows}",
            "action_keys": args.action_keys,
            "samples": args.samples,
            "poll_ms": args.poll_ms,
            "timeout_ms": args.timeout_ms,
            "startup_wait_s": args.startup_wait_s,
            "quiesce_s": args.quiesce_s,
            "quiesce_timeout_s": args.quiesce_timeout_s,
            "inter_sample_sleep_ms": args.inter_sample_sleep_ms,
            "idle_minutes": args.idle_minutes,
            "idle_keys": args.idle_keys or args.action_keys,
            "idle_timeout_ms": args.idle_timeout_ms,
        },
        "runs": runs_payload,
        "summary_by_preset": summary_by_preset,
        "comparison": comparison,
        "baseline_check": baseline_check_result,
    }
    suite_path = run_root / "suite.json"
    suite_path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    baseline_written: pathlib.Path | None = None
    if args.write_baseline:
        baseline_written = write_baseline(
            summary_by_preset=summary_by_preset,
            preset=args.comparison_baseline_preset,
            baseline_file=args.baseline_file,
            source_suite_path=suite_path,
            pad_ms=args.baseline_pad_ms,
        )

    print_summary_table(summary_by_preset)
    print_comparison_table(comparison)
    print(f"\nArtifacts: {run_root}")
    if baseline_written is not None:
        print(f"Baseline file updated: {baseline_written}")

    if baseline_check_result.get("enabled"):
        if baseline_check_result.get("passed"):
            print("Baseline check: PASS")
        else:
            print("Baseline check: FAIL")
            for failure in baseline_check_result.get("failures", []):
                print(f"  - {failure}")
            return 2

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
