# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Export the remote LLM proxy's per-account limit series from Prometheus and turn
them into the metadata-only recorded fixture of the expiry-weighted selection
backtest (milestone EWS2, experiment X14 of specs/Credentials-Management.md
§ Expiry-weighted ordering; the replay layer of
specs/Account-Selection-Test-Strategy.md#sel-replay).

Run it as ``python3 -I scripts/ews-proxy-series-fixture.py <command> ...``.

Commands:

``export``
    Reads the five ``ah_llm_proxy_account_*`` gauges, and the
    ``ah_llm_proxy_account_tokens_total`` counter the window meter's weight fit
    reads (milestone M6c, ``crates/ah-credentials/src/meter_fit.rs``), with Prometheus
    ``/api/v1/query_range`` (HTTP GET only; nothing is written to the server)
    and stores the raw responses, one JSON file per metric in the
    ``query_range`` result format, under ``--out``. The time range is cut into
    chunks so no query exceeds the server's points-per-series limit (11,000
    points per series, https://prometheus.io/docs/prometheus/latest/querying/api/#range-queries).

``sanitize``
    Merges one or more raw export directories (the union of their samples,
    de-duplicated by series and timestamp; two different values for the same
    series and timestamp are an error), replaces every account name by an
    invented opaque id (``acct-001`` ...) through a private mapping file, keeps
    only the label values ``agent``, ``window``, ``scope``, ``direction`` (the
    token kind of the counter) and ``plan`` (the counter's priced plan, a
    closed set of plan ids or ``unmapped``), and writes the
    fixture as gzip-compressed JSON lines. The mapping file holds the real
    names and must never be committed (MAS-CON2: metadata only, no credential,
    no content).

The fixture format (``ah-ews-recorded-series``, version 1) is read by
``ah_credentials::replay`` (``crates/ah-credentials/src/replay.rs``), which
documents it; the baseline of MAS-AREQ7 is computed there, not here, so there
is one implementation of the computation.
"""

from __future__ import annotations

import argparse
import datetime
import gzip
import io
import json
import math
import os
import random
import sys
import urllib.parse
import urllib.request
from pathlib import Path

# The series the backtest replays (EWS2 deliverable 1). `healthy` is exported
# too: the replay reader exposes it so a later simulator can exclude accounts
# the proxy held unhealthy.
METRICS = {
    "ah_llm_proxy_account_window_utilization_ratio": "window_utilization_ratio",
    "ah_llm_proxy_account_window_reset_timestamp_seconds": "window_reset_timestamp_seconds",
    "ah_llm_proxy_account_live_sessions": "live_sessions",
    "ah_llm_proxy_account_limited": "limited",
    "ah_llm_proxy_account_healthy": "healthy",
    # A counter of the tokens served per account and kind (M6c); its raw values
    # are exported, and the fit takes their increases.
    "ah_llm_proxy_account_tokens_total": "account_tokens_total",
}

# Metrics an export made before the proxy exported them does not have; such a
# raw directory still merges, without their series.
OPTIONAL_METRICS = ("ah_llm_proxy_account_tokens_total",)

# Labels copied into the fixture. `account` is replaced by its opaque id.
# `plan` (the token counter's, M6c) is a priced plan id such as `claude-max`
# or `unmapped`, never an account's own name: a value outside that closed set
# is refused (`_plan_ids`).
KEPT_LABELS = ("agent", "window", "scope", "direction", "plan")
# The priced plans the proxy's `plan` label takes its values from (the `plan`
# of each `[[prior]]` row, through `ah_llm_cost::plan_priors::plan_for`).
PRIORS_PATH = Path(__file__).resolve().parent.parent / "crates/ah-llm-cost/data/plan-capacity-priors.toml"
# The proxy's label for an account whose tier maps to no priced plan.
UNMAPPED_PLAN = "unmapped"
# Labels dropped on purpose: they name the scrape target, not the account.
DROPPED_LABELS = ("__name__", "instance", "job", "account")

FORMAT = "ah-ews-recorded-series"
FORMAT_VERSION = 1


class FixtureError(Exception):
    """A raw export cannot be turned into a fixture without losing or leaking data."""


def _plan_ids() -> frozenset[str]:
    """The values a `plan` label may have: every priced plan of the priors file, and `unmapped`."""
    import tomllib

    try:
        with open(PRIORS_PATH, "rb") as handle:
            priors = tomllib.load(handle)
    except (OSError, tomllib.TOMLDecodeError) as error:
        raise FixtureError(f"cannot read the plan ids from {PRIORS_PATH}: {error}") from error
    return frozenset(row["plan"] for row in priors.get("prior", [])) | {UNMAPPED_PLAN}


def _query_range(base_url: str, query: str, start: int, end: int, step: int) -> list[dict]:
    params = urllib.parse.urlencode({"query": query, "start": start, "end": end, "step": step})
    url = base_url.rstrip("/") + "/api/v1/query_range?" + params
    with urllib.request.urlopen(url, timeout=120) as response:  # GET only
        body = json.load(response)
    if body.get("status") != "success":
        raise FixtureError(f"query_range failed for {query}: {body.get('error', body)}")
    return body["data"]["result"]


def export(base_url: str, out_dir: Path, start: int, end: int, step: int, chunk_seconds: int) -> dict:
    """Export every metric of METRICS over [start, end] into out_dir; return sample counts."""
    if chunk_seconds // step > 11000:
        raise FixtureError("a chunk would exceed Prometheus' 11,000 points per series")
    out_dir.mkdir(parents=True, exist_ok=False)
    counts = {}
    for metric in METRICS:
        series: dict[str, dict] = {}
        chunk_start = start
        while chunk_start <= end:
            chunk_end = min(chunk_start + chunk_seconds - step, end)
            for result in _query_range(base_url, metric, chunk_start, chunk_end, step):
                key = json.dumps(result["metric"], sort_keys=True)
                entry = series.setdefault(key, {"metric": result["metric"], "values": {}})
                for ts, value in result["values"]:
                    entry["values"][ts] = value
            chunk_start = chunk_end + step
        result = [
            {"metric": s["metric"], "values": [[ts, s["values"][ts]] for ts in sorted(s["values"])]}
            for _, s in sorted(series.items())
        ]
        document = {
            "status": "success",
            "data": {"resultType": "matrix", "result": result},
            "export": {"start": start, "end": end, "step": step, "chunk_seconds": chunk_seconds},
        }
        with open(out_dir / f"{metric}.json", "w", encoding="utf-8") as handle:
            json.dump(document, handle)
        counts[metric] = sum(len(s["values"]) for s in result)
    return counts


def _load_raw(dirs: list[Path]) -> dict[str, dict[tuple, dict[int, float]]]:
    """Union of the samples of every raw export, by metric, series labels and timestamp."""
    merged: dict[str, dict[tuple, dict[int, float]]] = {}
    plan_ids: frozenset[str] | None = None
    for metric in METRICS:
        by_series = merged.setdefault(metric, {})
        for directory in dirs:
            path = directory / f"{metric}.json"
            if not path.exists():
                if metric in OPTIONAL_METRICS:
                    continue
                raise FixtureError(f"{path} is missing")
            with open(path, encoding="utf-8") as handle:
                document = json.load(handle)
            for result in document["data"]["result"]:
                labels = result["metric"]
                unknown = set(labels) - set(KEPT_LABELS) - set(DROPPED_LABELS)
                if unknown:
                    # A new label could carry an identifying value; refuse it
                    # rather than drop or copy it silently.
                    raise FixtureError(f"{path}: unknown labels {sorted(unknown)}")
                if "account" not in labels or "agent" not in labels:
                    raise FixtureError(f"{path}: a series without account or agent label")
                if "plan" in labels:
                    if metric != "ah_llm_proxy_account_tokens_total":
                        raise FixtureError(f"{path}: a plan label on a series other than the token counter")
                    if plan_ids is None:
                        plan_ids = _plan_ids()
                    if labels["plan"] not in plan_ids:
                        # Only a known plan id may pass; anything else could identify.
                        raise FixtureError(f"{path}: a plan label that is not a priced plan id or {UNMAPPED_PLAN!r}")
                key = (labels["account"],) + tuple(labels.get(name, "") for name in KEPT_LABELS)
                samples = by_series.setdefault(key, {})
                for ts, text in result["values"]:
                    stamp = int(round(float(ts)))
                    value = float(text)
                    if math.isnan(value):
                        # The proxy exports an account's reading as NaN while it
                        # has none (specs/Remote-LLM-Proxy.md § Metrics): "no
                        # reading", which the fixture writes, as before, as no
                        # sample.
                        continue
                    if not math.isfinite(value):
                        raise FixtureError(f"{path}: non-finite sample {text!r} at {stamp}")
                    if stamp in samples and samples[stamp] != value:
                        raise FixtureError(
                            f"{path}: conflicting samples at {stamp}: {samples[stamp]} and {value}"
                        )
                    samples[stamp] = value
    return merged


def _load_mapping(path: Path) -> dict[str, str]:
    if path.exists():
        with open(path, encoding="utf-8") as handle:
            mapping = json.load(handle)
        if not isinstance(mapping, dict):
            raise FixtureError(f"{path}: the mapping is not a JSON object")
        return mapping
    return {}


def _extend_mapping(mapping: dict[str, str], names: set[str]) -> dict[str, str]:
    """Give every new account name the next unused opaque id.

    Existing ids never change, so a later export maps an account to the same id.
    New names are numbered in a random order, so the ids say nothing about the
    names (not even their alphabetical order).
    """
    used = {int(value.split("-", 1)[1]) for value in mapping.values()}
    fresh = sorted(names - set(mapping))
    random.SystemRandom().shuffle(fresh)
    next_id = max(used, default=0) + 1
    for name in fresh:
        mapping[name] = f"acct-{next_id:03d}"
        next_id += 1
    return mapping


def _runs(samples: dict[int, float], step: int) -> list[list]:
    """Run-length encode samples as [first_ts, count, value]: `count` samples
    spaced `step` seconds apart from `first_ts`, all equal to `value`."""
    runs: list[list] = []
    for stamp in sorted(samples):
        value = samples[stamp]
        if runs:
            last = runs[-1]
            if last[2] == value and last[0] + last[1] * step == stamp:
                last[1] += 1
                continue
        runs.append([stamp, 1, value])
    for run in runs:
        if float(run[2]).is_integer():
            run[2] = int(run[2])
    return runs


def sanitize(dirs: list[Path], mapping_path: Path, out_path: Path, step: int) -> dict:
    merged = _load_raw(dirs)
    names = {key[0] for series in merged.values() for key in series}
    mapping = _extend_mapping(_load_mapping(mapping_path), names)
    mapping_path.parent.mkdir(parents=True, exist_ok=True)
    tmp = mapping_path.with_suffix(".tmp")
    with open(os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w", encoding="utf-8") as handle:
        json.dump(mapping, handle, indent=1, sort_keys=True)
    os.replace(tmp, mapping_path)

    stamps = [ts for series in merged.values() for samples in series.values() for ts in samples]
    misaligned = sorted({ts % step for ts in stamps})
    if len(misaligned) != 1:
        raise FixtureError(f"samples are not on one {step}-second grid (offsets {misaligned[:5]})")
    lines = [
        {
            "kind": "header",
            "format": FORMAT,
            "version": FORMAT_VERSION,
            "step_seconds": step,
            "start": min(stamps),
            "end": max(stamps),
            "source": "ah_llm_proxy_account_* gauges and token counter of the remote LLM proxy, Prometheus query_range",
            "sanitized": "account names replaced by opaque ids; only agent, window, scope, direction and plan labels kept",
        }
    ]
    counts = {}
    for metric, short in METRICS.items():
        counts[short] = 0
        records = []
        for (name, agent, window, scope, direction, plan), samples in merged[metric].items():
            record = {"kind": "series", "metric": short, "account": mapping[name], "agent": agent}
            if window or scope:
                record["window"] = window
                record["scope"] = scope
            if direction:
                record["direction"] = direction
            if plan:
                record["plan"] = plan
            record["runs"] = _runs(samples, step)
            counts[short] += len(samples)
            records.append(record)
        records.sort(
            key=lambda r: (
                r["account"],
                r["agent"],
                r.get("window", ""),
                r.get("scope", ""),
                r.get("direction", ""),
                r.get("plan", ""),
            )
        )
        lines.extend(records)
    payload = "".join(json.dumps(line, separators=(",", ":")) + "\n" for line in lines).encode()
    out_path.parent.mkdir(parents=True, exist_ok=True)
    buffer = io.BytesIO()
    # mtime=0 and no file name keep the gzip bytes a function of the content.
    with gzip.GzipFile(filename="", mode="wb", fileobj=buffer, mtime=0, compresslevel=9) as gz:
        gz.write(payload)
    out_path.write_bytes(buffer.getvalue())
    return {"accounts": len(names), "samples": counts, "bytes": len(buffer.getvalue()), "raw_bytes": len(payload)}


def _parse_time(text: str) -> int:
    if text.isdigit():
        return int(text)
    moment = datetime.datetime.fromisoformat(text.replace("Z", "+00:00"))
    if moment.tzinfo is None:
        moment = moment.replace(tzinfo=datetime.timezone.utc)
    return int(moment.timestamp())


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    exp = commands.add_parser("export", help="read the series from Prometheus (GET only)")
    exp.add_argument("--prometheus", required=True, help="base URL, e.g. http://host:9090")
    exp.add_argument("--out", required=True, type=Path, help="new directory for the raw export")
    exp.add_argument("--start", required=True, help="Unix seconds or ISO-8601 (UTC if no offset)")
    exp.add_argument("--end", help="Unix seconds or ISO-8601; default now")
    exp.add_argument("--step", type=int, default=300)
    exp.add_argument("--offset", type=int, default=30,
                     help="seconds past the step grid, to align with an earlier export (default 30)")
    exp.add_argument("--chunk-days", type=float, default=3.0)
    san = commands.add_parser("sanitize", help="merge raw exports into the sanitized fixture")
    san.add_argument("--map", required=True, type=Path, help="private account-id mapping (JSON, never committed)")
    san.add_argument("--out", required=True, type=Path, help="fixture path (.jsonl.gz)")
    san.add_argument("--step", type=int, default=300)
    san.add_argument("raw", nargs="+", type=Path, help="raw export directories")
    args = parser.parse_args(argv)
    try:
        if args.command == "export":
            import time

            step = args.step
            start = _parse_time(args.start)
            end = _parse_time(args.end) if args.end else int(time.time())
            start = start - start % step + args.offset
            end = end - end % step + args.offset
            if end > (int(time.time()) if not args.end else _parse_time(args.end)):
                end -= step
            counts = export(args.prometheus, args.out, start, end, step, int(args.chunk_days * 86400))
            print(json.dumps({"start": start, "end": end, "samples": counts}))
        else:
            print(json.dumps(sanitize(args.raw, args.map, args.out, args.step)))
    except (FixtureError, OSError, ValueError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
