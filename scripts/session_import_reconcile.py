#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Reconcile a fleet session backfill: the server's import census against each host's count.

Specs/Fleet-Session-Archive.md §3, "The backfill's reconciliation" (FSA8), is the
authority for every rule below. The inputs are files only:

* the census, ``ah server import-census --json`` taken on the server's host
  (schema ``ah.server-import-census.v1``): one row per ``org_id``,
  ``origin_node``, ``origin_host`` and ``agent`` with ``sessions`` and
  ``native_bytes``;
* one report per host, ``ah session import --count --format json`` (schema
  ``ah.session-import-count.v1``): the host's five categories per agent and in
  its totals, plus its local markers.

The census rows are summed per ``(origin_node, agent)`` over ``origin_host``,
and joined with each host's report through its ``origin_node``. Nothing is
fetched and nothing is written. The module is usable as a library:
:func:`parse_census`, :func:`parse_count`, :func:`reconcile` and
:func:`render_table` do the work, and :func:`main` is the command.
"""

from __future__ import annotations

import argparse
import json
import sys
from typing import Any, Dict, Iterable, List, Mapping, Optional, Sequence, Tuple

CENSUS_SCHEMA = "ah.server-import-census.v1"
COUNT_SCHEMA = "ah.session-import-count.v1"
RECONCILE_SCHEMA = "ah.session-import-reconcile.v1"

# The five categories of a count report, in the order the report gives them;
# ``local`` is their sum (specs/CLI/session.md, "The JSON report").
CATEGORIES = ("held_current", "held_older", "growing", "upload_unfinished", "missing")
# A host's sessions the server has a row for: every category but ``missing``.
REGISTERED = ("held_current", "held_older", "growing", "upload_unfinished")
MARKERS = ("retry", "unconvertible", "excluded")

# Exit statuses (spec: "Exit status").
EXIT_OK = 0
EXIT_NOT_RECONCILED = 1
EXIT_BAD_INPUT = 2


class InputError(ValueError):
    """An input file is not as the spec says; the message names the file and the fault."""


def _require(cond: bool, where: str, what: str) -> None:
    if not cond:
        raise InputError(f"{where}: {what}")


def _object(value: Any, where: str) -> Mapping[str, Any]:
    _require(isinstance(value, dict), where, "is not a JSON object")
    return value


def _string(obj: Mapping[str, Any], key: str, where: str, allow_empty: bool = False) -> str:
    _require(key in obj, where, f"has no '{key}'")
    value = obj[key]
    _require(isinstance(value, str), where, f"'{key}' is not a string")
    _require(allow_empty or value != "", where, f"'{key}' is empty")
    return value


def _count(obj: Mapping[str, Any], key: str, where: str) -> int:
    _require(key in obj, where, f"has no '{key}'")
    value = obj[key]
    # bool is an int subclass in Python; a JSON true is not a count.
    _require(isinstance(value, int) and not isinstance(value, bool), where, f"'{key}' is not an integer")
    _require(value >= 0, where, f"'{key}' is negative")
    return value


def parse_census(doc: Any, name: str = "census") -> Dict[str, Any]:
    """Validate an ``ah.server-import-census.v1`` object; return its rows and total.

    The total must equal the sum of the rows, as the command prints it.
    """
    top = _object(doc, name)
    _require(top.get("schema") == CENSUS_SCHEMA, name, f"schema is not {CENSUS_SCHEMA}")
    _require(isinstance(top.get("rows"), list), name, "'rows' is not a list")
    rows: List[Dict[str, Any]] = []
    for i, raw in enumerate(top["rows"]):
        where = f"{name} rows[{i}]"
        row = _object(raw, where)
        rows.append(
            {
                "org_id": _string(row, "org_id", where),
                "origin_node": _string(row, "origin_node", where),
                # Empty when the import named no host (spec: census "Command").
                "origin_host": _string(row, "origin_host", where, allow_empty=True),
                "agent": _string(row, "agent", where),
                "sessions": _count(row, "sessions", where),
                "native_bytes": _count(row, "native_bytes", where),
            }
        )
    total = _object(top.get("total"), f"{name} total")
    sessions = _count(total, "sessions", f"{name} total")
    native_bytes = _count(total, "native_bytes", f"{name} total")
    _require(sessions == sum(r["sessions"] for r in rows), name, "total sessions is not the sum of the rows")
    _require(native_bytes == sum(r["native_bytes"] for r in rows), name, "total native_bytes is not the sum of the rows")
    return {"rows": rows, "total": {"sessions": sessions, "native_bytes": native_bytes}}


def _counts(obj: Any, where: str) -> Dict[str, int]:
    """One ``Counts`` object: the five categories and ``local``, their sum."""
    counts = _object(obj, where)
    out = {k: _count(counts, k, where) for k in CATEGORIES}
    local = _count(counts, "local", where)
    _require(local == sum(out.values()), where, "'local' is not the sum of the five categories")
    out["local"] = local
    return out


def parse_count(doc: Any, name: str = "count") -> Dict[str, Any]:
    """Validate an ``ah.session-import-count.v1`` report; return what the join needs.

    The totals must equal the sum of the per-agent counts.
    """
    top = _object(doc, name)
    _require(top.get("schema") == COUNT_SCHEMA, name, f"schema is not {COUNT_SCHEMA}")
    report = {
        "server": _string(top, "server", name),
        "host": _string(top, "host", name),
        "origin_node": _string(top, "origin_node", name),
        "totals": _counts(top.get("totals"), f"{name} totals"),
    }
    agents = _object(top.get("agents"), f"{name} agents")
    report["agents"] = {}
    for agent, counts in agents.items():
        _require(agent != "", f"{name} agents", "has an empty agent name")
        report["agents"][agent] = _counts(counts, f"{name} agents[{agent}]")
    for key in ("local",) + CATEGORIES:
        _require(
            report["totals"][key] == sum(c[key] for c in report["agents"].values()),
            f"{name} totals",
            f"'{key}' is not the sum of the agents' '{key}'",
        )
    markers = _object(top.get("markers"), f"{name} markers")
    report["markers"] = {k: _count(markers, k, f"{name} markers") for k in MARKERS}
    return report


def _row_status(row: Mapping[str, int]) -> str:
    """The verdict of one host/agent row (spec: "Verdict")."""
    if row["server_only"] < 0:
        return "inconsistent"
    if row["missing"] == 0 and row["held_older"] == 0 and row["upload_unfinished"] == 0:
        return "reconciled"
    return "pending"


def _sum_rows(rows: Iterable[Mapping[str, Any]], keys: Sequence[str]) -> Dict[str, int]:
    return {k: sum(r[k] for r in rows) for k in keys}


ROW_KEYS = ("sessions", "native_bytes", "local") + CATEGORIES + ("registered", "server_only")


def reconcile(census: Mapping[str, Any], counts: Sequence[Mapping[str, Any]], org: Optional[str] = None) -> Dict[str, Any]:
    """Join a parsed census with parsed count reports (spec: "The join").

    ``org`` selects the census tenant; it may be omitted when the census names
    at most one ``org_id``. Raises :class:`InputError` for the refusals the spec
    lists (two reports for one host or origin node, mixed servers, an ambiguous
    or absent tenant).
    """
    orgs = sorted({r["org_id"] for r in census["rows"]})
    if org is None:
        _require(len(orgs) <= 1, "census", f"names {len(orgs)} org_ids ({', '.join(orgs)}); choose one with --org")
        org = orgs[0] if orgs else ""
    else:
        _require(org in orgs or not census["rows"], "census", f"has no rows for org_id '{org}'")

    servers = sorted({c["server"] for c in counts})
    _require(len(servers) <= 1, "count reports", f"name different servers ({', '.join(servers)})")
    for key in ("host", "origin_node"):
        seen: Dict[str, int] = {}
        for c in counts:
            seen[c[key]] = seen.get(c[key], 0) + 1
        dups = sorted(k for k, n in seen.items() if n > 1)
        _require(not dups, "count reports", f"two reports for one {key}: {', '.join(dups)}")

    # Sum the tenant's census rows per (origin_node, agent) over origin_host.
    server: Dict[Tuple[str, str], Dict[str, Any]] = {}
    for r in census["rows"]:
        if r["org_id"] != org:
            continue
        cell = server.setdefault((r["origin_node"], r["agent"]), {"sessions": 0, "native_bytes": 0, "origin_hosts": set()})
        cell["sessions"] += r["sessions"]
        cell["native_bytes"] += r["native_bytes"]
        cell["origin_hosts"].add(r["origin_host"])

    hosts = []
    reported_nodes = set()
    for c in sorted(counts, key=lambda c: c["host"]):
        node = c["origin_node"]
        reported_nodes.add(node)
        agents = sorted(set(c["agents"]) | {a for (n, a) in server if n == node})
        rows = []
        for agent in agents:
            local = c["agents"].get(agent, {k: 0 for k in ("local",) + CATEGORIES})
            cell = server.get((node, agent), {"sessions": 0, "native_bytes": 0})
            row: Dict[str, Any] = {"agent": agent, "sessions": cell["sessions"], "native_bytes": cell["native_bytes"]}
            row.update({k: local[k] for k in ("local",) + CATEGORIES})
            row["registered"] = sum(local[k] for k in REGISTERED)
            row["server_only"] = row["sessions"] - row["registered"]
            row["status"] = _row_status(row)
            rows.append(row)
        totals = _sum_rows(rows, ROW_KEYS)
        hosts.append(
            {
                "host": c["host"],
                "origin_node": node,
                "rows": rows,
                "totals": totals,
                "markers": dict(c["markers"]),
                "reconciled": all(r["status"] == "reconciled" for r in rows),
            }
        )

    unreported = [
        {
            "origin_node": node,
            "origin_hosts": sorted(cell["origin_hosts"]),
            "agent": agent,
            "sessions": cell["sessions"],
            "native_bytes": cell["native_bytes"],
        }
        for (node, agent), cell in sorted(server.items())
        if node not in reported_nodes
    ]
    totals = _sum_rows([h["totals"] for h in hosts], ROW_KEYS)
    return {
        "schema": RECONCILE_SCHEMA,
        "org_id": org,
        "server": servers[0] if servers else "",
        "hosts": hosts,
        "unreported": unreported,
        "totals": totals,
        "reconciled": all(h["reconciled"] for h in hosts),
    }


TABLE_COLUMNS = ("host", "agent", "sessions", "native_bytes", "local") + CATEGORIES + ("server_only", "status")


def render_table(result: Mapping[str, Any]) -> str:
    """The default text output: one tab-separated line per host/agent row, then each host's
    markers, the unreported census rows and the overall verdict."""
    lines = [f"org_id {result['org_id'] or '-'}  server {result['server'] or '-'}", "\t".join(TABLE_COLUMNS)]
    for h in result["hosts"]:
        for r in h["rows"]:
            lines.append("\t".join([h["host"]] + [str(r[k]) for k in TABLE_COLUMNS[1:]]))
        t = h["totals"]
        verdict = "reconciled" if h["reconciled"] else "NOT reconciled"
        lines.append("\t".join([h["host"], "(total)"] + [str(t[k]) for k in TABLE_COLUMNS[2:-1]] + [verdict]))
        m = h["markers"]
        lines.append(f"{h['host']}\tmarkers: retry {m['retry']}, unconvertible {m['unconvertible']}, excluded {m['excluded']}")
    for u in result["unreported"]:
        hosts = ",".join(x or "-" for x in u["origin_hosts"])
        lines.append(f"unreported\t{u['origin_node']} ({hosts})\t{u['agent']}\t{u['sessions']}\t{u['native_bytes']}")
    lines.append("RECONCILED" if result["reconciled"] else "NOT RECONCILED")
    return "\n".join(lines) + "\n"


def _load(path: str) -> Any:
    try:
        with open(path, "r", encoding="utf-8") as f:
            return json.load(f)
    except OSError as e:
        raise InputError(f"{path}: cannot be read ({e.strerror})") from e
    except json.JSONDecodeError as e:
        raise InputError(f"{path}: is not JSON ({e.msg} at line {e.lineno})") from e


def main(argv: Optional[Sequence[str]] = None, stdout=None, stderr=None) -> int:
    """The command (spec: "Command", "Exit status"). Returns the exit status."""
    stdout = stdout or sys.stdout
    stderr = stderr or sys.stderr
    ap = argparse.ArgumentParser(description="Reconcile the server's import census with each host's --count report.")
    ap.add_argument("--census", required=True, help="ah server import-census --json output")
    ap.add_argument("--count", required=True, action="append", help="a host's ah session import --count --format json report (repeat per host)")
    ap.add_argument("--org", help="the census org_id to reconcile (required when the census names several)")
    ap.add_argument("--json", action="store_true", help=f"print one {RECONCILE_SCHEMA} object")
    ap.add_argument("--require-reconciled", action="store_true", help="exit 1 when any host is not reconciled")
    args = ap.parse_args(argv)
    try:
        census = parse_census(_load(args.census), args.census)
        counts = [parse_count(_load(p), p) for p in args.count]
        result = reconcile(census, counts, args.org)
    except InputError as e:
        print(f"session_import_reconcile: {e}", file=stderr)
        return EXIT_BAD_INPUT
    if args.json:
        stdout.write(json.dumps(result, indent=2, sort_keys=False) + "\n")
    else:
        stdout.write(render_table(result))
    if args.require_reconciled and not result["reconciled"]:
        return EXIT_NOT_RECONCILED
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main())
