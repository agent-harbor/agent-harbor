#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Parse llm-api-proxy request logs to extract timing milestones.

The mock LLM server logs each request/response as a JSON line with a
nanosecond-precision ``received_at_ns`` (or ISO-8601 ``timestamp``).
The *gaps* between consecutive LLM requests reveal how long the agent
spent executing tools — filesystem reads, builds, tests, etc.

Exported function
-----------------
``extract_timings(log_path, spawn_ns=None) -> dict``
    Returns a dict of timing milestones in milliseconds.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any


def _parse_log_entries(log_path: Path) -> list[dict[str, Any]]:
    """Read request log (JSONL or pretty-printed JSON objects), return entries sorted by timestamp."""
    entries: list[dict[str, Any]] = []
    text = log_path.read_text(encoding="utf-8")

    # The mock server writes pretty-printed JSON objects appended back-to-back.
    # We use a streaming decoder to handle both JSONL and pretty-printed formats.
    decoder = json.JSONDecoder()
    idx = 0
    while idx < len(text):
        # Skip whitespace between entries.
        while idx < len(text) and text[idx] in " \t\n\r":
            idx += 1
        if idx >= len(text):
            break
        try:
            obj, end_idx = decoder.raw_decode(text, idx)
            entries.append(obj)
            idx = end_idx
        except json.JSONDecodeError:
            # Skip malformed data — advance past the current line.
            nl = text.find("\n", idx)
            idx = nl + 1 if nl >= 0 else len(text)

    # Sort by ISO timestamp string (RFC 3339 sorts lexicographically).
    entries.sort(key=lambda e: e.get("timestamp", ""))
    return entries


def _iso_to_ns(iso_str: str) -> int | None:
    """Parse an ISO-8601 / RFC-3339 timestamp to nanoseconds since epoch."""
    from datetime import datetime, timezone

    try:
        # Python 3.11+ handles the trailing Z and fractional seconds.
        ts = iso_str.replace("Z", "+00:00")
        dt = datetime.fromisoformat(ts)
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=timezone.utc)
        return int(dt.timestamp() * 1_000_000_000)
    except (ValueError, OverflowError):
        return None


def _ns_to_ms(ns: int) -> float:
    return round(ns / 1_000_000, 2)


def extract_timings(
    log_path: str | Path,
    spawn_ns: int | None = None,
) -> dict[str, Any]:
    """Extract timing milestones from a mock-server request log.

    Parameters
    ----------
    log_path
        Path to the JSONL request log produced by ``llm-api-proxy``.
    spawn_ns
        Nanosecond timestamp of the agent process spawn.  When provided,
        ``T_startup_ms`` is measured from spawn to first LLM request.

    Returns
    -------
    dict with keys:
        request_count        — total LLM requests observed
        T_startup_ms         — spawn → first request  (if spawn_ns given)
        T_first_response_ms  — first request timestamp (absolute, from spawn or epoch)
        T_last_response_ms   — last request timestamp
        T_total_ms           — first request → last request
        tool_gaps_ms         — list of inter-request gaps (one per consecutive pair)
        T_max_gap_ms         — largest inter-request gap (likely the build/test step)
        T_mean_gap_ms        — average inter-request gap
        requests             — list of per-request summaries (timestamp_ns, delta_ms)
    """
    log_path = Path(log_path)
    entries = _parse_log_entries(log_path)

    # Filter to actual LLM requests (type == "request").
    requests = [e for e in entries if e.get("type") == "request"]

    empty_result = {
        "request_count": 0,
        "T_startup_ms": None,
        "T_first_response_ms": None,
        "T_last_response_ms": None,
        "T_total_ms": None,
        "tool_gaps_ms": [],
        "T_max_gap_ms": None,
        "T_mean_gap_ms": None,
        "requests": [],
    }

    if not requests:
        return empty_result

    # Parse ISO-8601 timestamps to nanoseconds since epoch.
    timestamps_ns = []
    for r in requests:
        ts_str = r.get("timestamp", "")
        if not ts_str:
            continue
        ns = _iso_to_ns(ts_str)
        if ns is not None:
            timestamps_ns.append(ns)

    if not timestamps_ns:
        empty_result["request_count"] = len(requests)
        return empty_result

    first_ns = timestamps_ns[0]
    last_ns = timestamps_ns[-1]

    # Inter-request gaps — each gap represents the agent executing a tool.
    gaps_ns = [
        timestamps_ns[i + 1] - timestamps_ns[i]
        for i in range(len(timestamps_ns) - 1)
    ]
    gaps_ms = [_ns_to_ms(g) for g in gaps_ns]

    per_request = []
    for i, ts in enumerate(timestamps_ns):
        delta_ms = _ns_to_ms(ts - first_ns) if i > 0 else 0.0
        per_request.append({"timestamp_ns": ts, "delta_from_first_ms": delta_ms})

    result: dict[str, Any] = {
        "request_count": len(timestamps_ns),
        "T_first_response_ms": _ns_to_ms(first_ns - spawn_ns) if spawn_ns else None,
        "T_startup_ms": _ns_to_ms(first_ns - spawn_ns) if spawn_ns else None,
        "T_last_response_ms": _ns_to_ms(last_ns - spawn_ns) if spawn_ns else None,
        "T_total_ms": _ns_to_ms(last_ns - first_ns),
        "tool_gaps_ms": gaps_ms,
        "T_max_gap_ms": max(gaps_ms) if gaps_ms else None,
        "T_mean_gap_ms": round(sum(gaps_ms) / len(gaps_ms), 2) if gaps_ms else None,
        "requests": per_request,
    }

    return result


def extract_prepopulate_ms(stdout: str) -> float:
    """Total milliseconds a script spent PRE-POPULATING its build cache.

    The `warm-overlay` cache mode (see `--cache-modes`) requires a host-side
    cache to exist before the measured work starts. Filling it is setup, not
    the thing under test, so `lib-ah-snapshot.sh`'s
    `ah_prepopulate_begin`/`ah_prepopulate_end` bracket it and emit:

        AH_BENCH_PREPOPULATE_END elapsed=12.345 elapsed_ms=12345

    The harness subtracts this from the measured `command` time, so a
    `cold` cell and a `warm-overlay` cell remain directly comparable: both
    report only the build itself. Multiple brackets accumulate. Returns 0.0
    when the script emitted none (every pre-existing script, and every
    `cold` cell).
    """
    import re

    total = 0.0
    marker = re.compile(
        r'^AH_BENCH_PREPOPULATE_END\s+elapsed=(\S+)(?:\s+elapsed_ms=(\d+))?'
    )
    for line in stdout.splitlines():
        m = marker.match(line)
        if not m:
            continue
        if m.group(2) is not None:
            total += float(m.group(2))
        else:
            try:
                total += float(m.group(1)) * 1000.0
            except ValueError:
                pass
    return total


def extract_script_phases(
    stdout: str,
) -> tuple[dict[str, float], dict[str, int], dict[str, dict[str, object]]]:
    """Parse AH_BENCH_PHASE_* markers emitted by built-in benchmark scripts.

    The benchmark scripts under ``bench/scripts/builtin/`` source
    ``lib-ah-snapshot.sh`` and emit one ``AH_BENCH_PHASE_END`` line per
    phase carrying the elapsed time, plus an ``AH_BENCH_PHASE_DISK``
    line carrying the cumulative working-tree size at the end of the
    phase. When `AH_BENCH_TAKE_SNAPSHOTS=1` they also emit an
    ``AH_BENCH_PHASE_SNAP_USAGE`` line per phase carrying the per-
    snapshot disk-cost figures reported by the provider (the real
    on-disk delta for ZFS/btrfs/AgentHarborFS, vs. the logical working-tree
    upper bound from ``AH_BENCH_PHASE_DISK``).

    Returns
    -------
    (phases_ms, phase_disk_bytes, phase_snap_usage)
        ``phases_ms``         — phase name → elapsed milliseconds
        ``phase_disk_bytes``  — phase name → cumulative working-tree bytes
        ``phase_snap_usage``  — phase name → {'used': Optional[int],
                                              'referenced': Optional[int],
                                              'captures_content': bool}
    """
    import re

    # Lines look like:
    #   AH_BENCH_PHASE_END=csources-clone elapsed=0.709 elapsed_ms=709
    # The elapsed_ms field is the primary timing source (preferred for
    # integer precision); fall back to parsing the seconds field if
    # elapsed_ms is missing (older scripts).
    end_re = re.compile(
        r'^AH_BENCH_PHASE_END=(\S+)\s+elapsed=(\S+)(?:\s+elapsed_ms=(\d+))?'
    )
    #   AH_BENCH_PHASE_DISK=csources-clone wt_bytes=12345678
    disk_re = re.compile(
        r'^AH_BENCH_PHASE_DISK=(\S+)\s+wt_bytes=(\d+)'
    )
    #   AH_BENCH_PHASE_SNAP_USAGE=csources-clone id=<id> used=<bytes|-> referenced=<bytes|-> captures_content=<0|1>
    snap_re = re.compile(
        r'^AH_BENCH_PHASE_SNAP_USAGE=(\S+)\s+id=\S+\s+used=(\S+)\s+referenced=(\S+)\s+captures_content=(\d+)'
    )

    phases_ms: dict[str, float] = {}
    phase_disk: dict[str, int] = {}
    phase_snap: dict[str, dict[str, object]] = {}

    def _parse_opt_int(s: str) -> int | None:
        if s == "-" or not s:
            return None
        try:
            return int(s)
        except ValueError:
            return None

    for line in stdout.splitlines():
        m = end_re.match(line)
        if m:
            name = m.group(1)
            elapsed_ms = m.group(3)
            if elapsed_ms is not None:
                phases_ms[name] = float(elapsed_ms)
            else:
                try:
                    phases_ms[name] = float(m.group(2)) * 1000.0
                except ValueError:
                    pass
            continue
        m = disk_re.match(line)
        if m:
            try:
                phase_disk[m.group(1)] = int(m.group(2))
            except ValueError:
                pass
            continue
        m = snap_re.match(line)
        if m:
            phase_snap[m.group(1)] = {
                "used": _parse_opt_int(m.group(2)),
                "referenced": _parse_opt_int(m.group(3)),
                "captures_content": m.group(4) == "1",
            }

    return phases_ms, phase_disk, phase_snap


def extract_phases_from_log(stderr: str) -> dict[str, float]:
    """Extract sandbox phase durations from ``ah agent sandbox`` stderr.

    Parses structured ``tracing::info!`` lines with target
    ``ah::sandbox::phases`` and ``elapsed_ms`` fields.  Returns a dict
    mapping phase names to durations in milliseconds:

    - ``workspace_provision`` — time to create the workspace snapshot
    - ``sandbox_setup``       — time to configure the sandbox namespace
    - ``command``             — time the user command ran
    - ``cleanup``             — time to tear down and clean up

    If the log contains no phase lines, returns an empty dict.
    """
    import re

    # Strip ANSI escape codes before matching.
    ansi_re = re.compile(r'\x1b\[[0-9;]*m')

    # Match lines like: phase="workspace_ready" ... elapsed_ms=142
    phase_re = re.compile(
        r'phase\s*=\s*"([^"]+)".*?elapsed_ms\s*=\s*(\d+)'
    )

    raw: list[tuple[str, int]] = []
    for line in stderr.splitlines():
        # Strip ANSI codes so the regex can match structured fields.
        clean = ansi_re.sub("", line)
        if "ah::sandbox::phases" not in clean and "ah::agent::phases" not in clean:
            continue
        m = phase_re.search(clean)
        if m:
            raw.append((m.group(1), int(m.group(2))))

    if not raw:
        return {}

    # Build a lookup of phase → elapsed_ms.
    elapsed: dict[str, int] = {}
    for phase_name, ms in raw:
        elapsed[phase_name] = ms

    phases: dict[str, float] = {}

    # Compute per-phase durations as deltas between consecutive milestones.
    start = elapsed.get("start", 0)
    ws_ready = elapsed.get("workspace_ready", start)
    sbx_ready = elapsed.get("sandbox_ready", ws_ready)
    cmd_start = elapsed.get("command_start", sbx_ready)
    cmd_end = elapsed.get("command_end", cmd_start)
    cleanup = elapsed.get("cleanup_done", cmd_end)

    phases["workspace_provision"] = float(ws_ready - start)
    phases["sandbox_setup"] = float(sbx_ready - ws_ready)
    phases["command"] = float(cmd_end - cmd_start)
    phases["cleanup"] = float(cleanup - cmd_end)

    return phases


def main() -> None:
    """CLI entry point: ``python analyze.py <log.jsonl> [spawn_ns]``."""
    if len(sys.argv) < 2:
        print("Usage: analyze.py <request-log.jsonl> [spawn_ns]", file=sys.stderr)
        sys.exit(1)

    log_path = sys.argv[1]
    spawn_ns = int(sys.argv[2]) if len(sys.argv) > 2 else None
    result = extract_timings(log_path, spawn_ns)
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
