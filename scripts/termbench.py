#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

from __future__ import annotations

import argparse
import json
import re
import sys
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import Any, Iterable
import tomllib


def _parse_iso8601(value: str | None) -> datetime | None:
    if not value:
        return None
    try:
        return datetime.fromisoformat(value)
    except ValueError:
        return None


def _read_json(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text())


def _base_task_name(trial_name: str) -> str:
    # TerminalBench trial naming convention: "<task-name>__<random>"
    return trial_name.split("__", 1)[0]


def _safe_relpath(path: Path, start: Path) -> str:
    try:
        return path.relative_to(start).as_posix()
    except ValueError:
        return path.as_posix()


def _agent_prompt_path(agent_cfg: dict[str, Any]) -> str | None:
    kwargs = agent_cfg.get("kwargs") or {}
    for key in ("prompt_template_path", "prompt_template"):
        value = kwargs.get(key)
        if isinstance(value, str) and value.strip():
            return value
    return None


def _eval_key(stats: dict[str, Any]) -> str | None:
    evals = stats.get("evals")
    if not isinstance(evals, dict) or not evals:
        return None
    # harbor result.json uses a single eval key per job
    return next(iter(evals.keys()))


@dataclass(frozen=True)
class JobSummary:
    job_dir: Path
    job_name: str
    agent_name: str | None
    model_name: str | None
    prompt_template: str | None
    dataset: str | None
    dataset_version: str | None
    started_at: datetime | None
    finished_at: datetime | None
    mean: float | None
    n_trials: int | None
    n_errors: int | None
    passed: int | None
    failed: int | None


def load_job_summary(job_dir: Path) -> JobSummary:
    config_path = job_dir / "config.json"
    result_path = job_dir / "result.json"

    config: dict[str, Any] = _read_json(config_path) if config_path.exists() else {}
    result: dict[str, Any] = _read_json(result_path) if result_path.exists() else {}

    agents = config.get("agents") or []
    agent_cfg = agents[0] if isinstance(agents, list) and agents else {}
    agent_name = agent_cfg.get("name") if isinstance(agent_cfg, dict) else None
    model_name = agent_cfg.get("model_name") if isinstance(agent_cfg, dict) else None
    prompt_template = (
        _agent_prompt_path(agent_cfg) if isinstance(agent_cfg, dict) else None
    )

    datasets = config.get("datasets") or []
    dataset_cfg = datasets[0] if isinstance(datasets, list) and datasets else {}
    dataset = dataset_cfg.get("name") if isinstance(dataset_cfg, dict) else None
    dataset_version = dataset_cfg.get("version") if isinstance(dataset_cfg, dict) else None

    stats = result.get("stats") if isinstance(result.get("stats"), dict) else {}
    key = _eval_key(stats) or ""
    eval_stats = stats.get("evals", {}).get(key, {}) if key else {}

    mean = None
    metrics = eval_stats.get("metrics")
    if isinstance(metrics, list) and metrics and isinstance(metrics[0], dict):
        mean_value = metrics[0].get("mean")
        if isinstance(mean_value, (int, float)):
            mean = float(mean_value)

    n_trials = eval_stats.get("n_trials")
    n_errors = eval_stats.get("n_errors")

    passed = failed = None
    reward_stats = eval_stats.get("reward_stats", {}).get("reward", {})
    if isinstance(reward_stats, dict):
        passed_list = reward_stats.get("1.0", [])
        failed_list = reward_stats.get("0.0", [])
        if isinstance(passed_list, list) and isinstance(failed_list, list):
            passed = len(passed_list)
            failed = len(failed_list)

    return JobSummary(
        job_dir=job_dir,
        job_name=config.get("job_name") or job_dir.name,
        agent_name=str(agent_name) if isinstance(agent_name, str) else None,
        model_name=str(model_name) if isinstance(model_name, str) else None,
        prompt_template=prompt_template,
        dataset=str(dataset) if isinstance(dataset, str) else None,
        dataset_version=str(dataset_version) if isinstance(dataset_version, str) else None,
        started_at=_parse_iso8601(result.get("started_at")),
        finished_at=_parse_iso8601(result.get("finished_at")),
        mean=mean,
        n_trials=int(n_trials) if isinstance(n_trials, int) else None,
        n_errors=int(n_errors) if isinstance(n_errors, int) else None,
        passed=passed,
        failed=failed,
    )


def iter_job_dirs(jobs_dir: Path) -> Iterable[Path]:
    if not jobs_dir.exists():
        return []
    for child in sorted(jobs_dir.iterdir()):
        if not child.is_dir():
            continue
        if (child / "result.json").exists():
            yield child


def classify_trial_failure(trial_dir: Path) -> tuple[str, str | None]:
    """
    Best-effort failure categorization intended for prompt iteration, not correctness.
    Returns (category, detail).
    """
    result_path = trial_dir / "result.json"
    if not result_path.exists():
        return "missing-trial-result", None

    try:
        data = _read_json(result_path)
    except Exception:
        return "unreadable-trial-result", None

    verifier_block = data.get("verifier_result")
    rewards = verifier_block.get("rewards", {}) if isinstance(verifier_block, dict) else {}
    verifier_result = rewards.get("reward") if isinstance(rewards, dict) else None
    if verifier_result == 1.0:
        return "pass", None

    exception_info = data.get("exception_info")
    if isinstance(exception_info, dict):
        exc_type = exception_info.get("exception_type")
        exc_msg = exception_info.get("exception_message")
        exc_type_str = str(exc_type) if isinstance(exc_type, str) else "unknown-exception"
        msg = str(exc_msg) if isinstance(exc_msg, str) else ""

        if exc_type_str == "AgentTimeoutError":
            return "fail:agent-timeout", msg[:200] if msg else None
        if exc_type_str == "VerifierTimeoutError":
            return "fail:verifier-timeout", msg[:200] if msg else None

        if "toomanyrequests" in msg.lower() and "docker" in msg.lower():
            return "infra:docker-pull-rate-limit", exc_type_str
        if exc_type_str == "RewardFileNotFoundError":
            return "infra:missing-reward-file", None

        return f"infra:{exc_type_str}", msg[:200] if msg else None

    stdout_path = trial_dir / "verifier" / "test-stdout.txt"
    if not stdout_path.exists():
        return "fail:unknown", None

    try:
        stdout = stdout_path.read_text(errors="replace")
    except OSError:
        return "fail:unreadable-verifier-stdout", None

    lower = stdout.lower()

    missing_paths = re.findall(r"(/app/[^\s'\"\\)]+)", stdout)
    if (
        "filenotfounderror" in lower
        or "no such file or directory" in lower
        or "not found" in lower
    ) and missing_paths:
        return "fail:missing-artifact", missing_paths[0]

    if (
        "connection refused" in lower
        or "econnrefused" in lower
        or "failed to establish a new connection" in lower
        or "connectionerror" in lower
    ):
        port_match = re.search(r":(\\d{2,5})", stdout)
        return "fail:missing-service", port_match.group(1) if port_match else None

    if (
        "modulenotfounderror" in lower
        or "no module named" in lower
        or "cannot find module" in lower
        or "module_not_found" in lower
    ):
        module_match = re.search(r"(?:no module named|cannot find module)\\s+['\"]([^'\"]+)['\"]", lower)
        return "fail:missing-module", module_match.group(1) if module_match else None

    if "assert" in lower or "assertionerror" in lower:
        return "fail:wrong-output", None

    if "timed out" in lower or "timeout" in lower:
        return "fail:timeout", None

    return "fail:other", None


def _trial_dirs(job_dir: Path) -> list[Path]:
    return [p for p in job_dir.iterdir() if p.is_dir() and (p / "result.json").exists()]


def _task_outcomes(job_dir: Path) -> tuple[set[str], set[str]]:
    """
    Returns (passed, failed) sets of base task names for a given job directory.
    """
    result = _read_json(job_dir / "result.json")
    stats = result.get("stats") if isinstance(result.get("stats"), dict) else {}
    key = _eval_key(stats)
    if not key:
        return set(), set()

    reward_stats = (
        stats.get("evals", {}).get(key, {}).get("reward_stats", {}).get("reward", {})
    )
    if not isinstance(reward_stats, dict):
        return set(), set()

    passed_raw = reward_stats.get("1.0", [])
    failed_raw = reward_stats.get("0.0", [])

    passed = {_base_task_name(x) for x in passed_raw} if isinstance(passed_raw, list) else set()
    failed = {_base_task_name(x) for x in failed_raw} if isinstance(failed_raw, list) else set()
    return passed, failed


def _trial_duration_seconds(trial_result: dict[str, Any]) -> float | None:
    started = _parse_iso8601(trial_result.get("started_at"))
    finished = _parse_iso8601(trial_result.get("finished_at"))
    if not started or not finished:
        return None
    return (finished - started).total_seconds()


def _trial_index(job_dir: Path) -> dict[str, Path]:
    """
    Map base task name -> trial directory path.

    Assumes each base task appears at most once in a job.
    """
    index: dict[str, Path] = {}
    for trial_dir in _trial_dirs(job_dir):
        base = _base_task_name(trial_dir.name)
        index.setdefault(base, trial_dir)
    return index


@dataclass(frozen=True)
class TaskRow:
    task: str
    passed: bool | None
    duration_sec: float | None
    category: str | None
    detail: str | None


def _task_rows(job_dir: Path) -> dict[str, TaskRow]:
    rows: dict[str, TaskRow] = {}
    passed, failed = _task_outcomes(job_dir)
    trial_idx = _trial_index(job_dir)

    for task in sorted(passed | failed):
        trial_dir = trial_idx.get(task)
        duration = None
        category = None
        detail = None
        if trial_dir and (trial_dir / "result.json").exists():
            try:
                trial_result = _read_json(trial_dir / "result.json")
                duration = _trial_duration_seconds(trial_result)
            except Exception:
                duration = None
            category, detail = classify_trial_failure(trial_dir)

        rows[task] = TaskRow(
            task=task,
            passed=True if task in passed else False if task in failed else None,
            duration_sec=duration,
            category=category,
            detail=detail,
        )

    return rows


@dataclass(frozen=True)
class TrialRecord:
    task: str
    job_dir: Path
    trial_dir: Path
    started_at: datetime | None
    finished_at: datetime | None
    duration_sec: float | None
    category: str
    detail: str | None


def _trial_sort_key(record: TrialRecord) -> tuple[datetime, str]:
    when = record.finished_at or record.started_at or datetime.min
    return when, record.trial_dir.name


def _iter_trial_records(job_dir: Path) -> Iterable[TrialRecord]:
    for trial_dir in _trial_dirs(job_dir):
        task = _base_task_name(trial_dir.name)
        started_at = finished_at = None
        duration = None
        try:
            trial_result = _read_json(trial_dir / "result.json")
            started_at = _parse_iso8601(trial_result.get("started_at"))
            finished_at = _parse_iso8601(trial_result.get("finished_at"))
            duration = _trial_duration_seconds(trial_result)
        except Exception:
            started_at = finished_at = None
            duration = None

        category, detail = classify_trial_failure(trial_dir)
        yield TrialRecord(
            task=task,
            job_dir=job_dir,
            trial_dir=trial_dir,
            started_at=started_at,
            finished_at=finished_at,
            duration_sec=duration,
            category=category,
            detail=detail,
        )


def _resolve_job_dirs(jobs_dir: Path, selectors: list[str]) -> list[Path]:
    """
    Resolve job directories from a mix of explicit paths and glob patterns.

    Each selector can be:
      - a path to a job directory, or
      - a glob matched under jobs_dir (e.g., "tbench-pure-cc-*").
    """
    resolved: list[Path] = []
    seen: set[Path] = set()

    for raw in selectors:
        if not raw:
            continue
        candidate = Path(raw)
        matches: list[Path] = []
        if candidate.exists():
            matches = [candidate]
        else:
            matches = [p for p in jobs_dir.glob(raw)]

        for m in matches:
            if not m.is_dir():
                continue
            if not (m / "result.json").exists():
                continue
            if m in seen:
                continue
            seen.add(m)
            resolved.append(m)

    if not resolved:
        raise SystemExit("No job directories matched the provided selectors.")

    return resolved


def _pick_trial(
    records: list[TrialRecord],
    *,
    pick: str,
    exclude_infra: bool,
    exclude_categories: set[str],
) -> tuple[TrialRecord, bool]:
    """
    Pick a single record from a list, returning (record, eligible).

    eligible=False means the pick exists, but is excluded (e.g., infra-only).
    """

    def is_excluded(record: TrialRecord) -> bool:
        if exclude_infra and record.category.startswith("infra:"):
            return True
        if record.category in exclude_categories:
            return True
        return False

    sorted_all = sorted(records, key=_trial_sort_key, reverse=True)
    usable = [r for r in sorted_all if not is_excluded(r)]

    if pick == "latest":
        chosen = sorted_all[0]
        return chosen, not is_excluded(chosen)

    if pick == "best":
        passes = [r for r in usable if r.category == "pass"]
        if passes:
            return passes[0], True
        if usable:
            return usable[0], True
        return sorted_all[0], False

    # latest-non-infra (default): prefer usable, otherwise fall back to latest overall.
    if usable:
        return usable[0], True
    return sorted_all[0], False


def _collect_picked_trials(
    job_dirs: list[Path],
    *,
    pick: str,
    exclude_infra: bool,
    exclude_categories: set[str],
) -> dict[str, tuple[TrialRecord, bool]]:
    grouped: dict[str, list[TrialRecord]] = {}
    for job_dir in job_dirs:
        for record in _iter_trial_records(job_dir):
            grouped.setdefault(record.task, []).append(record)

    picked: dict[str, tuple[TrialRecord, bool]] = {}
    for task, records in grouped.items():
        record, eligible = _pick_trial(
            records,
            pick=pick,
            exclude_infra=exclude_infra,
            exclude_categories=exclude_categories,
        )
        picked[task] = (record, eligible)
    return picked


def cmd_compare_multi(args: argparse.Namespace) -> int:
    jobs_dir = Path(args.jobs_dir)
    baseline_jobs = _resolve_job_dirs(jobs_dir, args.baseline)
    variant_jobs = _resolve_job_dirs(jobs_dir, args.variant)

    exclude_categories = set(args.exclude_category or [])
    base = _collect_picked_trials(
        baseline_jobs,
        pick=args.pick,
        exclude_infra=bool(args.exclude_infra),
        exclude_categories=exclude_categories,
    )
    var = _collect_picked_trials(
        variant_jobs,
        pick=args.pick,
        exclude_infra=bool(args.exclude_infra),
        exclude_categories=exclude_categories,
    )

    base_tasks = {t for t, (_r, ok) in base.items() if ok}
    var_tasks = {t for t, (_r, ok) in var.items() if ok}
    overlap = base_tasks & var_tasks

    base_pass = {t for t in overlap if base[t][0].category == "pass"}
    var_pass = {t for t in overlap if var[t][0].category == "pass"}

    regressions = sorted(base_pass - var_pass)
    improvements = sorted(var_pass - base_pass)

    excluded_base = sorted([t for t, (_r, ok) in base.items() if not ok])
    excluded_var = sorted([t for t, (_r, ok) in var.items() if not ok])

    print("compare-multi (aggregated per task)")
    print(f"jobs_dir: {jobs_dir}")
    print(f"baseline jobs ({len(baseline_jobs)}):")
    for j in baseline_jobs:
        print(f"  - {_safe_relpath(j, Path.cwd())}")
    print(f"variant jobs ({len(variant_jobs)}):")
    for j in variant_jobs:
        print(f"  - {_safe_relpath(j, Path.cwd())}")
    print()
    print(f"pick: {args.pick}  exclude_infra={args.exclude_infra}  exclude_category={len(exclude_categories)}")
    print(f"eligible tasks: baseline={len(base_tasks)} variant={len(var_tasks)} overlap={len(overlap)}")
    print(f"excluded tasks: baseline={len(excluded_base)} variant={len(excluded_var)}")
    print(f"baseline pass in overlap: {len(base_pass)}  variant pass in overlap: {len(var_pass)}")
    print(f"regressions (baseline pass → variant fail): {len(regressions)}")
    print(f"improvements (variant pass → baseline fail): {len(improvements)}")

    if args.show_excluded and (excluded_base or excluded_var):
        if excluded_base:
            print("\nExcluded (baseline):")
            for t in excluded_base[: args.max_list]:
                rec = base[t][0]
                extra = f": {rec.detail}" if rec.detail else ""
                print(f"- {t} ({rec.category}{extra})")
            if len(excluded_base) > args.max_list:
                print(f"... {len(excluded_base) - args.max_list} more")
        if excluded_var:
            print("\nExcluded (variant):")
            for t in excluded_var[: args.max_list]:
                rec = var[t][0]
                extra = f": {rec.detail}" if rec.detail else ""
                print(f"- {t} ({rec.category}{extra})")
            if len(excluded_var) > args.max_list:
                print(f"... {len(excluded_var) - args.max_list} more")

    if regressions:
        print("\nRegressions:")
        for t in regressions[: args.max_list]:
            rec = var[t][0]
            extra = f": {rec.detail}" if rec.detail else ""
            print(f"- {t} ({rec.category}{extra})")
        if len(regressions) > args.max_list:
            print(f"... {len(regressions) - args.max_list} more")

    if improvements:
        print("\nImprovements:")
        for t in improvements[: args.max_list]:
            print(f"- {t}")
        if len(improvements) > args.max_list:
            print(f"... {len(improvements) - args.max_list} more")

    return 0


def cmd_subset_multi(args: argparse.Namespace) -> int:
    jobs_dir = Path(args.jobs_dir)
    baseline_jobs = (
        _resolve_job_dirs(jobs_dir, args.baseline) if args.baseline else []
    )
    variant_jobs = _resolve_job_dirs(jobs_dir, args.variant)

    if args.duration_source == "baseline" and not baseline_jobs:
        raise SystemExit("--duration-source=baseline requires --baseline")
    if args.require_baseline_fail and not baseline_jobs:
        raise SystemExit("--require-baseline-fail requires --baseline")
    if args.require_baseline_fail and args.mode == "regressions":
        raise SystemExit("--require-baseline-fail conflicts with --mode=regressions")

    exclude_categories = set(args.exclude_category or [])
    exclude_infra = bool(args.exclude_infra)

    base = (
        _collect_picked_trials(
            baseline_jobs,
            pick=args.pick,
            exclude_infra=exclude_infra,
            exclude_categories=exclude_categories,
        )
        if baseline_jobs
        else {}
    )
    var = _collect_picked_trials(
        variant_jobs,
        pick=args.pick,
        exclude_infra=exclude_infra,
        exclude_categories=exclude_categories,
    )

    base_tasks = {t for t, (_r, ok) in base.items() if ok} if baseline_jobs else set()
    var_tasks = {t for t, (_r, ok) in var.items() if ok}

    overlap = (base_tasks & var_tasks) if baseline_jobs else var_tasks

    base_pass = {t for t in overlap if baseline_jobs and base[t][0].category == "pass"}
    var_fail = {t for t in overlap if var[t][0].category != "pass"}
    regressions = sorted([t for t in var_fail if t in base_pass]) if baseline_jobs else []

    candidates: list[str] = []
    if args.mode == "regressions":
        candidates = regressions
    elif args.mode == "fails":
        candidates = sorted(var_fail)
    else:
        remaining = sorted([t for t in var_fail if t not in set(regressions)])
        candidates = regressions + remaining
    if args.require_baseline_fail and baseline_jobs:
        candidates = [t for t in candidates if base.get(t, (None, False))[0] and base[t][0].category != "pass"]

    def duration_for(task: str) -> float:
        src = base if args.duration_source == "baseline" else var
        record = src.get(task, (None, False))[0] if src else None
        if record and isinstance(record.duration_sec, (int, float)):
            return float(record.duration_sec)
        record2 = var.get(task, (None, False))[0]
        if record2 and isinstance(record2.duration_sec, (int, float)):
            return float(record2.duration_sec)
        return float(args.default_task_minutes * 60.0)

    def category_for(task: str) -> str:
        return var.get(task, (None, False))[0].category if task in var else "fail:unknown"

    selected: list[str] = []
    total_sec = 0.0
    min_sec = float(args.min_minutes) * 60.0
    max_sec = float(args.max_minutes) * 60.0

    if args.include_regressions and regressions:
        required = [t for t in regressions if t in set(candidates)]
        required.sort(key=lambda t: (duration_for(t), t))
        for task in required:
            next_total = total_sec + duration_for(task)
            if next_total > max_sec:
                continue
            selected.append(task)
            total_sec = next_total

    remaining = [t for t in candidates if t not in set(selected)]

    if args.strategy == "balanced" and args.category_quota > 0:
        by_cat: dict[str, list[str]] = {}
        for task in remaining:
            by_cat.setdefault(category_for(task), []).append(task)

        for cat_tasks in by_cat.values():
            cat_tasks.sort(key=lambda t: (duration_for(t), t), reverse=True)

        for category in sorted(by_cat.keys()):
            for task in by_cat[category][: args.category_quota]:
                next_total = total_sec + duration_for(task)
                if next_total > max_sec:
                    continue
                selected.append(task)
                total_sec = next_total

        remaining = [t for t in remaining if t not in set(selected)]

    remaining.sort(key=lambda t: (duration_for(t), t), reverse=True)
    for task in remaining:
        next_total = total_sec + duration_for(task)
        if next_total > max_sec:
            continue
        selected.append(task)
        total_sec = next_total
        if args.stop_at_min and total_sec >= min_sec:
            break

    selected.sort()

    print("subset-multi (aggregated per task)")
    print(f"jobs_dir:  {jobs_dir}")
    print(f"variant:   {', '.join([_safe_relpath(p, Path.cwd()) for p in variant_jobs])}")
    if baseline_jobs:
        print(f"baseline:  {', '.join([_safe_relpath(p, Path.cwd()) for p in baseline_jobs])}")
    print(
        f"selected tasks: {len(selected)}  "
        f"estimated minutes: {total_sec/60.0:.1f}  "
        f"(min={args.min_minutes} max={args.max_minutes} source={args.duration_source} pick={args.pick})"
    )

    if args.out:
        out_path = Path(args.out)
        if out_path.exists() and not args.overwrite:
            raise SystemExit(f"Refusing to overwrite existing file: {out_path}")
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text("\n".join(selected) + "\n")
        print(f"wrote: {out_path}")
    else:
        for task in selected:
            print(task)

    return 0


def _read_task_names_file(path: Path) -> list[str]:
    lines = path.read_text().splitlines()
    tasks: list[str] = []
    for line in lines:
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        tasks.append(stripped)
    return tasks


def _cached_task_toml_paths(task_name: str) -> list[Path]:
    cache_root = Path.home() / ".cache" / "harbor" / "tasks"
    return sorted(cache_root.glob(f"*/{task_name}/task.toml"))


def _max_cached_timeouts_sec(task_name: str) -> tuple[float, float]:
    matches = _cached_task_toml_paths(task_name)
    if not matches:
        raise FileNotFoundError(
            f"No cached task.toml found for {task_name!r} under ~/.cache/harbor/tasks"
        )

    max_agent = 0.0
    max_verifier = 0.0
    for path in matches:
        data = tomllib.loads(path.read_text())
        max_agent = max(max_agent, float(data["agent"]["timeout_sec"]))
        max_verifier = max(max_verifier, float(data["verifier"]["timeout_sec"]))
    return max_agent, max_verifier


def _find_latest_job_config(jobs_dir: Path, agent_name: str) -> Path:
    summaries: list[JobSummary] = []
    for job_dir in iter_job_dirs(jobs_dir):
        try:
            summary = load_job_summary(job_dir)
        except Exception:
            continue
        if summary.agent_name != agent_name:
            continue
        if (job_dir / "config.json").exists():
            summaries.append(summary)

    if not summaries:
        raise SystemExit(f"No job configs found for agent '{agent_name}' under {jobs_dir}")

    summaries.sort(key=lambda s: (s.started_at or datetime.min), reverse=True)
    return summaries[0].job_dir / "config.json"


def cmd_make_config(args: argparse.Namespace) -> int:
    jobs_dir = Path(args.jobs_dir)
    agent_name = args.agent

    if args.job_name:
        job_name = args.job_name
    elif args.job_name_prefix:
        job_name = f"{args.job_name_prefix}-{datetime.now().strftime('%Y%m%d-%H%M%S')}"
    else:
        raise SystemExit("Provide --job-name or --job-name-prefix")

    template_path = Path(args.template) if args.template else _find_latest_job_config(jobs_dir, agent_name)
    template = _read_json(template_path)

    tasks_file = Path(args.tasks_file)
    if not tasks_file.exists():
        raise SystemExit(f"Tasks file not found: {tasks_file}")
    task_names = _read_task_names_file(tasks_file)
    if not task_names:
        raise SystemExit(f"No tasks found in: {tasks_file}")

    override_timeout_sec = args.timeout_sec
    override_agent_timeout_sec = args.agent_timeout_sec
    override_verifier_timeout_sec = args.verifier_timeout_sec

    if override_timeout_sec is not None:
        if override_agent_timeout_sec is None:
            override_agent_timeout_sec = override_timeout_sec
        if override_verifier_timeout_sec is None:
            override_verifier_timeout_sec = override_timeout_sec

    if (override_agent_timeout_sec is not None or override_verifier_timeout_sec is not None) and not args.allow_lower_higher_timeouts:
        agent_violations: list[tuple[str, float]] = []
        verifier_violations: list[tuple[str, float]] = []
        missing: list[str] = []

        for task_name in task_names:
            try:
                task_agent_timeout, task_verifier_timeout = _max_cached_timeouts_sec(task_name)
            except FileNotFoundError:
                missing.append(task_name)
                continue

            if override_agent_timeout_sec is not None and task_agent_timeout > override_agent_timeout_sec:
                agent_violations.append((task_name, task_agent_timeout))
            if override_verifier_timeout_sec is not None and task_verifier_timeout > override_verifier_timeout_sec:
                verifier_violations.append((task_name, task_verifier_timeout))

        if missing:
            raise SystemExit(
                "Refusing to set timeout overrides because some tasks are not cached under ~/.cache/harbor/tasks "
                f"(first missing: {missing[0]!r}, count={len(missing)}). "
                "Re-run once to populate the cache, or pass --allow-lower-higher-timeouts to skip this guard."
            )

        if agent_violations or verifier_violations:
            parts: list[str] = []
            if agent_violations:
                parts.append(
                    "agent override would LOWER existing task timeouts (example: "
                    f"{agent_violations[0][0]} has {agent_violations[0][1]}s)"
                )
            if verifier_violations:
                parts.append(
                    "verifier override would LOWER existing task timeouts (example: "
                    f"{verifier_violations[0][0]} has {verifier_violations[0][1]}s)"
                )
            raise SystemExit(
                "Refusing to lower higher task timeouts: "
                + "; ".join(parts)
                + ". Use --allow-lower-higher-timeouts if you really want to force it."
            )

    cfg = dict(template)
    cfg["job_name"] = job_name

    agents = cfg.get("agents")
    if not isinstance(agents, list) or not agents:
        agents = [{}]
        cfg["agents"] = agents

    agent_cfg = agents[0]
    if not isinstance(agent_cfg, dict):
        agent_cfg = {}
        agents[0] = agent_cfg

    agent_cfg["name"] = agent_name
    if args.model_name is not None:
        agent_cfg["model_name"] = args.model_name
    if override_agent_timeout_sec is not None:
        agent_cfg["override_timeout_sec"] = float(override_agent_timeout_sec)

    kwargs = agent_cfg.get("kwargs")
    if not isinstance(kwargs, dict):
        kwargs = {}
        agent_cfg["kwargs"] = kwargs

    for key in ("prompt_template_path", "prompt_template"):
        kwargs.pop(key, None)

    if args.prompt_template:
        prompt_path = str(Path(args.prompt_template))
        if agent_name == "codex":
            kwargs["prompt_template_path"] = prompt_path
        else:
            kwargs["prompt_template"] = prompt_path

    if agent_name == "codex":
        model = agent_cfg.get("model_name")
        if not isinstance(model, str) or not model.strip():
            raise SystemExit("codex runs require a non-empty agents[0].model_name (use --model-name)")

    verifier_cfg = cfg.get("verifier")
    if not isinstance(verifier_cfg, dict):
        verifier_cfg = {}
        cfg["verifier"] = verifier_cfg
    if override_verifier_timeout_sec is not None:
        verifier_cfg["override_timeout_sec"] = float(override_verifier_timeout_sec)

    datasets = cfg.get("datasets")
    if not isinstance(datasets, list) or not datasets:
        datasets = [{}]
        cfg["datasets"] = datasets

    dataset_cfg = datasets[0]
    if not isinstance(dataset_cfg, dict):
        dataset_cfg = {}
        datasets[0] = dataset_cfg

    dataset_cfg["name"] = args.dataset
    dataset_cfg["version"] = args.dataset_version
    if args.explicit_tasks:
        template_tasks = cfg.get("tasks")
        if not isinstance(template_tasks, list) or not template_tasks:
            raise SystemExit("--explicit-tasks requires --template to contain a non-empty top-level tasks list")

        task_by_name: dict[str, dict[str, Any]] = {}
        for task in template_tasks:
            if not isinstance(task, dict):
                continue
            name = task.get("path")
            if isinstance(name, str) and name.strip():
                task_by_name[name] = task

        ordered: list[dict[str, Any]] = []
        for name in task_names:
            task = task_by_name.get(name)
            if task is None:
                raise SystemExit(f"--explicit-tasks: task {name!r} not found in template tasks list")
            ordered.append(task)
        cfg["tasks"] = ordered

        dataset_cfg["task_names"] = None
        dataset_cfg["exclude_task_names"] = ["*"]
    else:
        cfg["tasks"] = []
        dataset_cfg["task_names"] = task_names
        dataset_cfg["exclude_task_names"] = None

    out_path = Path(args.out) if args.out else Path("bench/terminalbench/configs") / f"{job_name}.json"
    if out_path.exists() and not args.overwrite:
        raise SystemExit(f"Refusing to overwrite existing file: {out_path}")
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(cfg, indent=4, sort_keys=True) + "\n")

    print(f"wrote: {out_path}")
    print(f"run:   harbor run --config {out_path}")
    return 0


def cmd_list(args: argparse.Namespace) -> int:
    jobs_dir = Path(args.jobs_dir)
    base = Path.cwd()
    rows: list[JobSummary] = []
    for job_dir in iter_job_dirs(jobs_dir):
        try:
            rows.append(load_job_summary(job_dir))
        except Exception:
            continue

    rows.sort(key=lambda r: (r.started_at or datetime.min), reverse=True)

    for row in rows:
        started = row.started_at.isoformat(timespec="seconds") if row.started_at else "?"
        finished = row.finished_at.isoformat(timespec="seconds") if row.finished_at else "-"
        mean = f"{row.mean:.3f}" if isinstance(row.mean, float) else "?"
        agent = row.agent_name or "?"
        model = row.model_name or "-"
        prompt = row.prompt_template or "-"
        prompt_short = prompt if prompt == "-" else _safe_relpath(Path(prompt), base)
        passed = str(row.passed) if row.passed is not None else "?"
        failed = str(row.failed) if row.failed is not None else "?"
        errors = str(row.n_errors) if row.n_errors is not None else "?"
        print(
            f"{row.job_name}\n"
            f"  dir     {_safe_relpath(row.job_dir, base)}\n"
            f"  agent   {agent}  model={model}\n"
            f"  prompt  {prompt_short}\n"
            f"  started {started}  finished {finished}\n"
            f"  mean={mean}  passed={passed} failed={failed} errors={errors}\n"
        )

    return 0


def cmd_compare(args: argparse.Namespace) -> int:
    base_job = Path(args.baseline)
    variant_job = Path(args.variant)

    base_passed, base_failed = _task_outcomes(base_job)
    var_passed, var_failed = _task_outcomes(variant_job)

    overlap = (base_passed | base_failed) & (var_passed | var_failed)
    regressions = sorted((base_passed & overlap) - var_passed)
    improvements = sorted((var_passed & overlap) - base_passed)

    print(f"baseline: {base_job}")
    print(f"variant:  {variant_job}")
    print(f"overlap tasks: {len(overlap)}")
    print(f"regressions (baseline pass → variant fail): {len(regressions)}")
    print(f"improvements (variant pass → baseline fail): {len(improvements)}")

    if regressions:
        print("\nRegressions:")
        trial_dirs = {d.name: d for d in _trial_dirs(variant_job)}
        for task in regressions:
            detail = None
            category = None
            # pick any matching trial directory (trial name begins with task)
            matches = [d for name, d in trial_dirs.items() if _base_task_name(name) == task]
            if matches:
                category, detail = classify_trial_failure(matches[0])
            extra = f" ({category}{': '+detail if detail else ''})" if category else ""
            print(f"- {task}{extra}")

    if improvements:
        print("\nImprovements:")
        for task in improvements:
            print(f"- {task}")

    return 0


def cmd_subset(args: argparse.Namespace) -> int:
    baseline_job = Path(args.baseline) if args.baseline else None
    variant_job = Path(args.variant)

    if args.duration_source == "baseline" and not baseline_job:
        raise SystemExit("--duration-source=baseline requires --baseline")
    if args.require_baseline_fail and not baseline_job:
        raise SystemExit("--require-baseline-fail requires --baseline")
    if args.require_baseline_fail and args.mode == "regressions":
        raise SystemExit("--require-baseline-fail conflicts with --mode=regressions")

    base_rows = _task_rows(baseline_job) if baseline_job else {}
    var_rows = _task_rows(variant_job)

    base_passed, base_failed = _task_outcomes(baseline_job) if baseline_job else (set(), set())
    _var_passed, var_failed = _task_outcomes(variant_job)

    regressions: list[str] = (
        sorted([t for t in var_failed if t in base_passed]) if baseline_job else []
    )

    candidates: list[str] = []
    if args.mode == "regressions":
        candidates = regressions
    elif args.mode == "fails":
        candidates = sorted(var_failed)
    else:
        # mixed: regressions + remaining fails
        remaining = sorted([t for t in var_failed if t not in set(regressions)])
        candidates = regressions + remaining

    def duration_for(task: str) -> float:
        src = base_rows if args.duration_source == "baseline" else var_rows
        row = src.get(task)
        if row and isinstance(row.duration_sec, (int, float)):
            return float(row.duration_sec)
        # fall back to variant duration if baseline missing
        row2 = var_rows.get(task)
        if row2 and isinstance(row2.duration_sec, (int, float)):
            return float(row2.duration_sec)
        return float(args.default_task_minutes * 60.0)

    def is_excluded(task: str) -> bool:
        row = var_rows.get(task)
        category = row.category if row else None
        if args.exclude_infra and category and category.startswith("infra:"):
            return True
        if args.exclude_category and category in args.exclude_category:
            return True
        return False

    filtered = [t for t in candidates if not is_excluded(t)]

    def is_failure(task: str) -> bool:
        row = var_rows.get(task)
        return row.passed is False

    filtered = [t for t in filtered if is_failure(t)]
    if args.require_baseline_fail and baseline_job:
        filtered = [t for t in filtered if t in base_failed]

    selected: list[str] = []
    total_sec = 0.0
    min_sec = float(args.min_minutes) * 60.0
    max_sec = float(args.max_minutes) * 60.0

    if args.include_regressions and regressions:
        required = [t for t in regressions if t in set(filtered)]
        required.sort(key=lambda t: (duration_for(t), t))
        for task in required:
            next_total = total_sec + duration_for(task)
            if next_total > max_sec:
                continue
            selected.append(task)
            total_sec = next_total

    remaining = [t for t in filtered if t not in set(selected)]

    def _category(task: str) -> str:
        row = var_rows.get(task)
        return row.category if row and isinstance(row.category, str) else "fail:unknown"

    if args.strategy == "balanced" and args.category_quota > 0:
        by_cat: dict[str, list[str]] = {}
        for task in remaining:
            by_cat.setdefault(_category(task), []).append(task)

        for cat_tasks in by_cat.values():
            cat_tasks.sort(key=lambda t: (duration_for(t), t), reverse=True)

        for category in sorted(by_cat.keys()):
            for task in by_cat[category][: args.category_quota]:
                next_total = total_sec + duration_for(task)
                if next_total > max_sec:
                    continue
                selected.append(task)
                total_sec = next_total

        remaining = [t for t in remaining if t not in set(selected)]

    # Fill remaining budget by descending duration.
    remaining.sort(key=lambda t: (duration_for(t), t), reverse=True)

    for task in remaining:
        next_total = total_sec + duration_for(task)
        if next_total > max_sec:
            continue
        selected.append(task)
        total_sec = next_total
        if args.stop_at_min and total_sec >= min_sec:
            break

    selected.sort()

    print(f"variant:  {variant_job}")
    if baseline_job:
        print(f"baseline: {baseline_job}")
    print(
        f"selected tasks: {len(selected)}  "
        f"estimated minutes: {total_sec/60.0:.1f}  "
        f"(min={args.min_minutes} max={args.max_minutes} source={args.duration_source})"
    )

    if args.out:
        out_path = Path(args.out)
        if out_path.exists() and not args.overwrite:
            raise SystemExit(f"Refusing to overwrite existing file: {out_path}")
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text("\n".join(selected) + "\n")
        print(f"wrote: {out_path}")
    else:
        for task in selected:
            print(task)

    return 0


def cmd_failures(args: argparse.Namespace) -> int:
    job_dir = Path(args.job_dir)
    counts: dict[str, int] = {}
    examples: dict[str, list[str]] = {}
    for trial_dir in _trial_dirs(job_dir):
        category, detail = classify_trial_failure(trial_dir)
        if category == "pass":
            continue
        counts[category] = counts.get(category, 0) + 1
        if len(examples.get(category, [])) < args.max_examples:
            task = _base_task_name(trial_dir.name)
            suffix = f": {detail}" if detail else ""
            examples.setdefault(category, []).append(f"{task}{suffix}")

    for category, count in sorted(counts.items(), key=lambda kv: (-kv[1], kv[0])):
        print(f"{category}: {count}")
        for ex in examples.get(category, []):
            print(f"  - {ex}")
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="TerminalBench job analysis helpers")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_list = sub.add_parser("list", help="List job runs under jobs/")
    p_list.add_argument("--jobs-dir", default="jobs", help="Jobs directory (default: jobs)")
    p_list.set_defaults(func=cmd_list)

    p_compare = sub.add_parser("compare", help="Compare two job directories at base-task granularity")
    p_compare.add_argument("--baseline", required=True, help="Baseline job directory (e.g., jobs/tbench-pure-cc-...)")
    p_compare.add_argument("--variant", required=True, help="Variant job directory (e.g., jobs/tbench-cc-ah-...)")
    p_compare.set_defaults(func=cmd_compare)

    p_fail = sub.add_parser("failures", help="Categorize failure modes for a job directory")
    p_fail.add_argument("job_dir", help="Job directory (e.g., jobs/tbench-cc-ah-...)")
    p_fail.add_argument("--max-examples", type=int, default=5, help="Examples to print per category")
    p_fail.set_defaults(func=cmd_failures)

    p_subset = sub.add_parser(
        "subset",
        help="Select a time-bounded subset of failing tasks from an AH run",
    )
    p_subset.add_argument("--variant", required=True, help="Variant job directory (AH run)")
    p_subset.add_argument("--baseline", help="Baseline job directory (pure run), for regressions")
    p_subset.add_argument(
        "--require-baseline-fail",
        action=argparse.BooleanOptionalAction,
        default=False,
        help="Only include tasks that are failing in the baseline as well (default: false)",
    )
    p_subset.add_argument(
        "--mode",
        choices=("mixed", "regressions", "fails"),
        default="mixed",
        help="Which candidate pool to draw from (default: mixed)",
    )
    p_subset.add_argument("--min-minutes", dest="min_minutes", type=int, default=60)
    p_subset.add_argument("--max-minutes", dest="max_minutes", type=int, default=180)
    p_subset.add_argument(
        "--duration-source",
        choices=("baseline", "variant"),
        default="baseline",
        help="Which run to use for time estimates (default: baseline)",
    )
    p_subset.add_argument(
        "--default-task-minutes",
        type=float,
        default=3.0,
        help="Fallback per-task estimate when no timing data exists",
    )
    p_subset.add_argument(
        "--exclude-infra",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="Exclude infra:* failures (default: true)",
    )
    p_subset.add_argument(
        "--exclude-category",
        action="append",
        default=[],
        help="Exclude specific failure categories (repeatable)",
    )
    p_subset.add_argument(
        "--strategy",
        choices=("balanced", "duration"),
        default="balanced",
        help="Subset selection strategy (default: balanced)",
    )
    p_subset.add_argument(
        "--category-quota",
        type=int,
        default=2,
        help="When using balanced strategy, max tasks to take per category before filling",
    )
    p_subset.add_argument(
        "--include-regressions",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="Always include baseline regressions when --baseline is provided (default: true)",
    )
    p_subset.add_argument(
        "--stop-at-min",
        action=argparse.BooleanOptionalAction,
        default=False,
        help="Stop once min-minutes is reached (default: false)",
    )
    p_subset.add_argument("--out", help="Write selected tasks to this file (one per line)")
    p_subset.add_argument(
        "--overwrite",
        action=argparse.BooleanOptionalAction,
        default=False,
        help="Allow overwriting --out (default: false)",
    )
    p_subset.set_defaults(func=cmd_subset)

    p_subset_multi = sub.add_parser(
        "subset-multi",
        help="Select a time-bounded subset using multiple job directories per side",
    )
    p_subset_multi.add_argument(
        "--jobs-dir",
        default="jobs",
        help="Jobs directory used to resolve glob selectors (default: jobs)",
    )
    p_subset_multi.add_argument(
        "--variant",
        action="append",
        required=True,
        help="Variant job selector (path or glob under --jobs-dir); repeatable",
    )
    p_subset_multi.add_argument(
        "--baseline",
        action="append",
        default=[],
        help="Baseline job selector (path or glob under --jobs-dir); repeatable",
    )
    p_subset_multi.add_argument(
        "--require-baseline-fail",
        action=argparse.BooleanOptionalAction,
        default=False,
        help="Only include tasks that are failing in the baseline as well (default: false)",
    )
    p_subset_multi.add_argument(
        "--pick",
        choices=("latest-non-infra", "latest", "best"),
        default="latest-non-infra",
        help="How to pick a single trial per task from multiple runs (default: latest-non-infra)",
    )
    p_subset_multi.add_argument(
        "--mode",
        choices=("mixed", "regressions", "fails"),
        default="mixed",
        help="Which candidate pool to draw from (default: mixed)",
    )
    p_subset_multi.add_argument("--min-minutes", dest="min_minutes", type=int, default=60)
    p_subset_multi.add_argument("--max-minutes", dest="max_minutes", type=int, default=180)
    p_subset_multi.add_argument(
        "--duration-source",
        choices=("baseline", "variant"),
        default="baseline",
        help="Which side to use for time estimates (default: baseline)",
    )
    p_subset_multi.add_argument(
        "--default-task-minutes",
        type=float,
        default=3.0,
        help="Fallback per-task estimate when no timing data exists",
    )
    p_subset_multi.add_argument(
        "--exclude-infra",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="Exclude infra:* categories when choosing eligible tasks (default: true)",
    )
    p_subset_multi.add_argument(
        "--exclude-category",
        action="append",
        default=[],
        help="Exclude specific categories when choosing eligible tasks (repeatable)",
    )
    p_subset_multi.add_argument(
        "--strategy",
        choices=("balanced", "duration"),
        default="balanced",
        help="Subset selection strategy (default: balanced)",
    )
    p_subset_multi.add_argument(
        "--category-quota",
        type=int,
        default=2,
        help="When using balanced strategy, max tasks to take per category before filling",
    )
    p_subset_multi.add_argument(
        "--include-regressions",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="Prioritize baseline regressions when --baseline is provided (default: true)",
    )
    p_subset_multi.add_argument(
        "--stop-at-min",
        action=argparse.BooleanOptionalAction,
        default=False,
        help="Stop once min-minutes is reached (default: false)",
    )
    p_subset_multi.add_argument("--out", help="Write selected tasks to this file (one per line)")
    p_subset_multi.add_argument(
        "--overwrite",
        action=argparse.BooleanOptionalAction,
        default=False,
        help="Allow overwriting --out (default: false)",
    )
    p_subset_multi.set_defaults(func=cmd_subset_multi)

    p_cfg = sub.add_parser(
        "make-config",
        help="Generate a Harbor config.json for a TerminalBench subset run",
    )
    p_cfg.add_argument(
        "--jobs-dir",
        default="jobs",
        help="Jobs directory used to find default templates (default: jobs)",
    )
    p_cfg.add_argument(
        "--agent",
        choices=("codex", "claude-code"),
        required=True,
        help="Agent name for the run (codex or claude-code)",
    )
    p_cfg.add_argument(
        "--template",
        help="Template config.json path to clone (defaults to latest matching job under --jobs-dir)",
    )
    p_cfg.add_argument("--job-name", help="Exact job_name to write into the config")
    p_cfg.add_argument(
        "--job-name-prefix",
        help="If --job-name is omitted, auto-generate job_name as '<prefix>-YYYYMMDD-HHMMSS'",
    )
    p_cfg.add_argument(
        "--model-name",
        help="Override agents[0].model_name (required for codex if template lacks it)",
    )
    p_cfg.add_argument(
        "--prompt-template",
        help="Prompt template path to inject (omit for pure baseline runs)",
    )
    p_cfg.add_argument(
        "--explicit-tasks",
        action=argparse.BooleanOptionalAction,
        default=False,
        help="Populate top-level tasks[] in the exact order from --tasks-file (requires a template with tasks[]); keeps dataset entry only for metrics (default: false)",
    )
    p_cfg.add_argument(
        "--timeout-sec",
        type=float,
        help="Override both agent+verifier timeout_sec (seconds). Refuses to lower tasks with higher defaults unless --allow-lower-higher-timeouts.",
    )
    p_cfg.add_argument(
        "--agent-timeout-sec",
        type=float,
        help="Override agent timeout_sec (seconds). Refuses to lower tasks with higher defaults unless --allow-lower-higher-timeouts.",
    )
    p_cfg.add_argument(
        "--verifier-timeout-sec",
        type=float,
        help="Override verifier timeout_sec (seconds). Refuses to lower tasks with higher defaults unless --allow-lower-higher-timeouts.",
    )
    p_cfg.add_argument(
        "--allow-lower-higher-timeouts",
        action=argparse.BooleanOptionalAction,
        default=False,
        help="Allow timeout overrides that would lower tasks with higher default timeout_sec (default: false)",
    )
    p_cfg.add_argument(
        "--tasks-file",
        required=True,
        help="Path to a subset file (one task per line)",
    )
    p_cfg.add_argument(
        "--dataset",
        default="terminal-bench",
        help="Dataset name (default: terminal-bench)",
    )
    p_cfg.add_argument(
        "--dataset-version",
        default="2.0",
        help="Dataset version (default: 2.0)",
    )
    p_cfg.add_argument("--out", help="Write config to this path (default: bench/terminalbench/configs/<job_name>.json)")
    p_cfg.add_argument(
        "--overwrite",
        action=argparse.BooleanOptionalAction,
        default=False,
        help="Allow overwriting --out (default: false)",
    )
    p_cfg.set_defaults(func=cmd_make_config)

    p_cmp_multi = sub.add_parser(
        "compare-multi",
        help="Compare baseline vs variant using multiple job directories per side",
    )
    p_cmp_multi.add_argument(
        "--jobs-dir",
        default="jobs",
        help="Jobs directory used to resolve glob selectors (default: jobs)",
    )
    p_cmp_multi.add_argument(
        "--baseline",
        action="append",
        required=True,
        help="Baseline job selector (path or glob under --jobs-dir); repeatable",
    )
    p_cmp_multi.add_argument(
        "--variant",
        action="append",
        required=True,
        help="Variant job selector (path or glob under --jobs-dir); repeatable",
    )
    p_cmp_multi.add_argument(
        "--pick",
        choices=("latest-non-infra", "latest", "best"),
        default="latest-non-infra",
        help="How to pick a single trial per task from multiple runs (default: latest-non-infra)",
    )
    p_cmp_multi.add_argument(
        "--exclude-infra",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="Exclude infra:* categories when picking eligible tasks (default: true)",
    )
    p_cmp_multi.add_argument(
        "--exclude-category",
        action="append",
        default=[],
        help="Exclude specific categories when picking eligible tasks (repeatable)",
    )
    p_cmp_multi.add_argument(
        "--show-excluded",
        action=argparse.BooleanOptionalAction,
        default=False,
        help="Print excluded-task examples (default: false)",
    )
    p_cmp_multi.add_argument(
        "--max-list",
        type=int,
        default=30,
        help="Max items to list for regressions/improvements/excluded (default: 30)",
    )
    p_cmp_multi.set_defaults(func=cmd_compare_multi)

    args = parser.parse_args(argv)
    return int(args.func(args))


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
