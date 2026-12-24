#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Compare the server's session search with the fleet's grep baseline for a sample of pull requests.

specs/Fleet-Session-Archive.md §4, "The acceptance comparison" (FSA9), is the
authority for every rule below. The inputs are files only:

* the sample (``source state url created closed``, tab-separated);
* the baseline directory: ``<owner>-<repo>-<number>.tsv`` per pull request, as
  ``fleet-session-search find`` prints it (``<owner>-<repo>-<number>.<host>.tsv``
  is a rerun; the input is refused unless the first file already holds its rows),
  and the ``.err`` files beside them, which name the hosts that did not answer;
* two results directories of ``<owner>-<repo>-<number>.json``, the output of
  ``ah search --sessions --format json`` for the pull request's URL and for a
  sentence of its body.

Nothing is fetched and nothing is written.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from typing import Any, Dict, List, Mapping, Optional, Sequence, Set, Tuple

COMPARE_SCHEMA = "ah.session-search-baseline-compare.v1"
SEARCH_SCHEMA_VERSION = 1

SAMPLE_COLUMNS = ("source", "state", "url", "created", "closed")
BASELINE_COLUMNS = ("rank", "host", "agent", "session", "touched", "cwd", "first", "last", "live", "file")
EXPLAINED_COLUMNS = ("url", "session", "reason")

RANKS = ("LINKED", "CREATED", "ACTIVE", "MENTION")
REQUIRED_RANKS = ("LINKED", "CREATED")
TRIAGE = "+TRIAGE"
SEARCHES = ("url", "body")
CLASSES = ("plain", "triage")
VERDICTS = ("found", "explained", "no-candidate", "missing", "incomplete", "not-searched")
REFUSED_VERDICTS = ("missing", "incomplete", "not-searched")

# Exit statuses (spec: "Exit status", "Strict input").
EXIT_OK = 0
EXIT_NOT_ACCEPTED = 1
EXIT_BAD_INPUT = 2

PR_URL = re.compile(r"https://github\.com/([A-Za-z0-9-]+)/([A-Za-z0-9._-]+)/pull/([0-9]+)")
UNREACHABLE = re.compile(r"# (\S+): unreachable")
UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", re.IGNORECASE)


class InputError(ValueError):
    """An input is not as the spec says; the message names the file and the fault."""


def _require(cond: bool, where: str, what: str) -> None:
    if not cond:
        raise InputError(f"{where}: {what}")


def _read(path: str) -> str:
    try:
        with open(path, "r", encoding="utf-8", newline="") as f:
            return f.read()
    except OSError as e:
        raise InputError(f"{path}: cannot be read ({e.strerror})") from e
    except UnicodeDecodeError as e:
        raise InputError(f"{path}: is not UTF-8") from e


def _list(path: str) -> List[str]:
    try:
        return sorted(os.listdir(path))
    except OSError as e:
        raise InputError(f"{path}: cannot be listed ({e.strerror})") from e


def read_tsv(path: str, columns: Sequence[str]) -> List[Dict[str, str]]:
    """The rows of a tab-separated file whose first line is exactly ``columns``."""
    # Not splitlines(): it also breaks at characters a field may hold (U+2028, form feed).
    lines = [line[:-1] if line.endswith("\r") else line for line in _read(path).split("\n")]
    if lines and lines[-1] == "":
        lines.pop()
    _require(bool(lines) and tuple(lines[0].split("\t")) == tuple(columns), path, f"header is not '{' '.join(columns)}'")
    rows = []
    for number, line in enumerate(lines[1:], 2):
        fields = line.split("\t")
        _require(len(fields) == len(columns), f"{path} line {number}", f"has {len(fields)} columns, not {len(columns)}")
        rows.append(dict(zip(columns, fields)))
    return rows


def stem_of(url: str, where: str) -> str:
    """``<owner>-<repo>-<number>`` of a pull request's URL."""
    match = PR_URL.fullmatch(url)
    _require(match is not None, where, f"'{url}' is not a GitHub pull request URL")
    return "-".join(match.groups())


def session_key(agent: str, session: str, file: str, where: str) -> str:
    """The native session id a baseline row stands for (spec: "Sessions, not rows")."""
    if agent == "claude":
        return session.rsplit("/", 1)[-1].lower()
    for text in (session, file):
        found = UUID.findall(text)
        if found:
            return found[-1].lower()
    raise InputError(f"{where}: the '{agent}' row has no UUID in its session or file")


def read_sample(path: str) -> Dict[str, str]:
    """``{stem: url}`` in the sample's order."""
    sample: Dict[str, str] = {}
    for number, row in enumerate(read_tsv(path, SAMPLE_COLUMNS), 2):
        where = f"{path} line {number}"
        stem = stem_of(row["url"], where)
        _require(stem not in sample, where, f"a second pull request is named '{stem}'")
        sample[stem] = row["url"]
    _require(bool(sample), path, "names no pull request")
    return sample


def check_baseline(names: Sequence[str], stems: Sequence[str], where: str) -> Dict[str, List[str]]:
    """The names of each stem's reruns, ``<stem>.<host>.tsv``.

    Every stem must have its ``<stem>.tsv``, and every other ``.tsv`` must be a rerun.
    """
    reruns: Dict[str, List[str]] = {stem: [] for stem in stems}
    for name in names:
        stem = name[: -len(".tsv")]
        if name.endswith(".tsv") and stem not in reruns:
            stem = stem.rsplit(".", 1)[0]
            _require(stem in reruns, f"{where}/{name}", "belongs to no pull request of the sample")
            reruns[stem].append(name)
    for stem in stems:
        _require(f"{stem}.tsv" in names, where, f"has no '{stem}.tsv'")
    return reruns


def read_baseline(path: str) -> Dict[str, Dict[str, Any]]:
    """The sessions of one pull request, keyed by native session id."""
    sessions: Dict[str, Dict[str, Any]] = {}
    for number, row in enumerate(read_tsv(path, BASELINE_COLUMNS), 2):
        where = f"{path} line {number}"
        triage = row["rank"].endswith(TRIAGE)
        rank = row["rank"][: -len(TRIAGE)] if triage else row["rank"]
        _require(rank in RANKS, where, f"unknown rank '{row['rank']}'")
        key = session_key(row["agent"], row["session"], row["file"], where)
        _require(key not in ("", "-"), where, "names no session")
        session = sessions.setdefault(key, {"agent": row["agent"], "hosts": set(), "ranks": set()})
        session["hosts"].add(row["host"])
        session["ranks"].add((rank, triage))
    return sessions


def check_rerun(path: str, main: str, sessions: Mapping[str, Mapping[str, Any]]) -> bool:
    """Refuse a rerun with a row that ``main``, the pull request's first file, lacks (spec: "Reruns are checked, not counted").

    Returns whether the rerun has a row.
    """
    rows = read_baseline(path)
    for key, rerun in rows.items():
        _require(key in sessions, path, f"holds session '{key}', which '{main}' lacks")
        for rank, triage in sorted(rerun["ranks"] - sessions[key]["ranks"]):
            _require(False, path, f"ranks session '{key}' {rank}{TRIAGE if triage else ''}, which '{main}' does not")
    return bool(rows)


def read_err(path: str, url: str) -> Optional[Set[str]]:
    """The hosts ``find`` could not reach, or None when its stderr is not that of a search for ``url``.

    A search without the pull request's head branch is refused (spec: "The head branch").
    """
    lines = _read(path).splitlines()
    heads = [word for line in lines if line.startswith(f"# {url} ") for word in line.split() if word.startswith("head=")]
    if not heads:
        return None
    for head in heads:
        _require(head not in ("head=?", "head="), path, f"shows that the pull request was searched without its head branch ({head})")
    return {match.group(1) for match in map(UNREACHABLE.fullmatch, lines) if match}


def unanswered_hosts(baseline_dir: str, names: Set[str], stem: str, url: str, reruns: Mapping[str, bool]) -> Optional[List[str]]:
    """The hosts that never answered, or None when unknown (spec: "Hosts that did not answer").

    ``names`` lists the baseline directory; ``reruns`` says for each host of a rerun whether the rerun has a row.
    """

    def unreachable(name: str) -> Optional[Set[str]]:
        return read_err(os.path.join(baseline_dir, name), url) if name in names else None

    first = unreachable(f"{stem}.err")
    again = {host: unreachable(f"{stem}.{host}.err") for host in reruns}

    def answered_later(host: str) -> bool:
        if host not in reruns:
            return False
        missed = again[host]
        return reruns[host] if missed is None else host not in missed

    return None if first is None else sorted(host for host in first if not answered_later(host))


def required_rank(session: Mapping[str, Any]) -> Optional[Tuple[str, bool]]:
    """The ``(rank, triage)`` that makes the search have to find it, or None (spec: "What must be found").

    A plain rank decides before a triage one, then the stronger rank.
    """
    required = [r for r in session["ranks"] if r[0] in REQUIRED_RANKS]
    return min(required, key=lambda r: (r[1], RANKS.index(r[0])), default=None)


def read_results(path: str, url: str, search: str) -> Tuple[Set[str], bool, Optional[int]]:
    """The session keys one search found, whether it may have missed some, and its ``index_pending``.

    ``url`` is the pull request's; the document must echo the query ``search``
    stands for. ``index_pending`` is None from a server that does not send it.
    """
    try:
        doc = json.loads(_read(path))
    except json.JSONDecodeError as e:
        raise InputError(f"{path}: is not JSON ({e.msg} at line {e.lineno})") from e
    _require(isinstance(doc, dict), path, "is not a JSON object")
    _require("errors" not in doc, path, "is an error document: the search was refused or failed")
    version = doc.get("schema_version")
    _require(type(version) is int and version == SEARCH_SCHEMA_VERSION, path, f"schema_version is not {SEARCH_SCHEMA_VERSION}")
    hits = doc.get("hits")
    _require(isinstance(hits, list), path, "'hits' is not a list")
    _require(type(doc.get("truncated")) is bool, path, "'truncated' is not a boolean")
    _require(isinstance(doc.get("unserved"), list), path, "'unserved' is not a list")
    pending = doc.get("index_pending")
    _require("index_pending" not in doc or (type(pending) is int and pending >= 0), path, "'index_pending' is not a count")
    request = doc.get("request")
    _require(isinstance(request, dict), path, "'request' is not a JSON object")
    query, limit = request.get("q"), request.get("limit")
    _require(isinstance(query, str) and query.strip() != "", path, "'request.q' is not a query")
    _require(type(limit) is int and limit > 0, path, "'request.limit' is not a positive integer")
    if search == "url":
        _require(query == url, path, f"searched for '{query}', not for '{url}'")
    else:
        _require(url not in query, path, "searched for the pull request's URL, not for a sentence of its body")
    keys: Set[str] = set()
    for i, hit in enumerate(hits):
        where = f"{path} hits[{i}]"
        _require(isinstance(hit, dict), where, "is not a JSON object")
        kind = hit.get("session_kind")
        _require(kind in ("agent_harbor", "agent_native", "chat"), where, f"unknown session_kind {kind!r}")
        if kind == "chat":
            continue
        key = hit.get("native_session_id") or hit.get("session_id")
        _require(isinstance(key, str) and key != "", where, "names no session")
        keys.add(key.lower())
    incomplete = doc["truncated"] or bool(doc["unserved"]) or len(hits) >= limit
    return keys, incomplete, pending


def read_explained(path: str, sample: Mapping[str, str]) -> Dict[Tuple[str, str], str]:
    """``{(stem, session key): reason}``."""
    explained: Dict[Tuple[str, str], str] = {}
    for number, row in enumerate(read_tsv(path, EXPLAINED_COLUMNS), 2):
        where = f"{path} line {number}"
        stem = stem_of(row["url"], where)
        _require(stem in sample, where, "names a pull request that is not in the sample")
        _require(row["session"].strip() != "", where, "names no session")
        _require(row["reason"].strip() != "", where, "gives no reason")
        entry = (stem, row["session"].lower())
        _require(entry not in explained, where, "explains the same session twice")
        explained[entry] = row["reason"]
    return explained


def _verdict(required: int, searched: bool, pending: bool, missing: Sequence[Mapping[str, Any]]) -> str:
    """One pull request's verdict (spec: "Verdict")."""
    if not searched:
        return "not-searched"
    if pending:
        return "incomplete"
    if any(m["reason"] is None for m in missing):
        return "missing"
    if missing:
        return "explained"
    return "found" if required else "no-candidate"


def compare(
    sample_path: str,
    baseline_dir: str,
    results_dirs: Mapping[str, str],
    explained_path: Optional[str] = None,
    allow_unknown_completeness: bool = False,
    allowed_hosts: Sequence[str] = (),
) -> Dict[str, Any]:
    """The whole comparison, as the ``--json`` object. Raises :class:`InputError`."""
    sample = read_sample(sample_path)
    names = _list(baseline_dir)
    reruns = check_baseline(names, list(sample), baseline_dir)
    explained = read_explained(explained_path, sample) if explained_path else {}
    present = {search: set(_list(results_dirs[search])) for search in SEARCHES}
    unused = dict(explained)
    pulls = []
    for stem, url in sample.items():
        sessions = read_baseline(os.path.join(baseline_dir, f"{stem}.tsv"))
        rerun_hosts = {
            name[len(stem) + 1 : -len(".tsv")]: check_rerun(os.path.join(baseline_dir, name), f"{stem}.tsv", sessions)
            for name in reruns[stem]
        }
        ranks = {key: required_rank(s) for key, s in sessions.items()}
        required = {c: {key for key, r in ranks.items() if r is not None and r[1] == (c == "triage")} for c in CLASSES}
        found: Dict[str, Optional[Set[str]]] = {}
        pending: Dict[str, Optional[int]] = {}
        incomplete = []
        for search in SEARCHES:
            found[search] = None
            if f"{stem}.json" in present[search]:
                found[search], partial, pending[search] = read_results(os.path.join(results_dirs[search], f"{stem}.json"), url, search)
                if partial:
                    incomplete.append(search)
        missing = []
        for key in sorted(required["plain"] | required["triage"]):
            session = sessions[key]
            missed = [search for search in SEARCHES if found[search] is not None and key not in found[search]]
            if missed:
                unused.pop((stem, key), None)
                missing.append(
                    {
                        "session": key,
                        "hosts": sorted(session["hosts"]),
                        "agent": session["agent"],
                        "rank": ranks[key][0] + (TRIAGE if ranks[key][1] else ""),
                        "missed_by": missed,
                        "reason": explained.get((stem, key)),
                    }
                )
        pulls.append(
            {
                "url": url,
                "verdict": _verdict(sum(map(len, required.values())), None not in found.values(), any(pending.values()), missing),
                "required": {c: len(required[c]) for c in CLASSES},
                "found": {s: None if found[s] is None else {c: len(required[c] & found[s]) for c in CLASSES} for s in SEARCHES},
                "not_required": len(sessions) - sum(map(len, required.values())),
                "incomplete_search": incomplete,
                "index_pending": pending,
                "missing": missing,
                "unanswered_hosts": unanswered_hosts(baseline_dir, set(names), stem, url, rerun_hosts),
            }
        )
    totals = {v: sum(1 for p in pulls if p["verdict"] == v) for v in VERDICTS}
    unanswered = [host for p in pulls for host in p["unanswered_hosts"] or ()]
    hosts_unknown = sum(1 for p in pulls if p["unanswered_hosts"] is None)
    accepted = (
        all(totals[v] == 0 for v in REFUSED_VERDICTS)
        and hosts_unknown == 0
        and set(unanswered) <= set(allowed_hosts)
    )
    unknown = sum(1 for p in pulls for n in p["index_pending"].values() if n is None)
    return {
        "schema": COMPARE_SCHEMA,
        "pull_requests": pulls,
        "totals": totals,
        "unused_explanations": [{"url": sample[stem], "session": key, "reason": reason} for (stem, key), reason in unused.items()],
        "limits": {
            "unanswered_hosts": {host: unanswered.count(host) for host in sorted(set(unanswered))},
            "hosts_unknown": hosts_unknown,
        },
        "allowed_unanswered_hosts": sorted(set(allowed_hosts)),
        "completeness_unknown": unknown,
        "unknown_completeness_allowed": allow_unknown_completeness,
        "accepted": accepted and (unknown == 0 or allow_unknown_completeness),
    }


def _short(key: str) -> str:
    return key[:8] if UUID.fullmatch(key) else key


def completeness_warning(result: Mapping[str, Any]) -> str:
    """The warning for results without ``index_pending``, or an empty string."""
    count = result["completeness_unknown"]
    if not count:
        return ""
    return f"WARNING: {count} results files have no index_pending: whether the index was complete is unknown"


def limit_lines(result: Mapping[str, Any]) -> List[str]:
    """What the result does not cover (spec: "Hosts that did not answer")."""
    limits, total = result["limits"], len(result["pull_requests"])
    lines = [
        f"LIMIT: {host} did not answer for {count} of {total} pull requests: sessions only it holds are not in the baseline"
        for host, count in limits["unanswered_hosts"].items()
    ]
    if limits["hosts_unknown"]:
        lines.append(f"LIMIT: which hosts answered is unknown for {limits['hosts_unknown']} of {total} pull requests (no usable .err file)")
    return lines


def render_table(result: Mapping[str, Any]) -> str:
    """The default text output (spec: "Output")."""
    lines = ["\t".join(("pull request", "url", "url+triage", "body", "body+triage", "other", "verdict"))]
    for p in result["pull_requests"]:
        name = "{}/{}#{}".format(*PR_URL.fullmatch(p["url"]).groups())
        counts = [f"{'-' if p['found'][s] is None else p['found'][s][c]}/{p['required'][c]}" for s in SEARCHES for c in CLASSES]
        waiting = max((n or 0 for n in p["index_pending"].values()), default=0)
        note = f" (index_pending: {waiting})" if waiting else ""
        note += f" (incomplete-search: {', '.join(p['incomplete_search'])})" if p["incomplete_search"] else ""
        lines.append("\t".join([name, *counts, str(p["not_required"]), p["verdict"] + note]))
        for m in p["missing"]:
            who = f"{','.join(m['hosts'])}:{_short(m['session'])}"
            why = "UNEXPLAINED" if m["reason"] is None else m["reason"]
            lines.append(f"  missing\t{who}\t{m['agent']}\t{m['rank']}\tnot found by {' or '.join(m['missed_by'])}\t{why}")
    for u in result["unused_explanations"]:
        lines.append(f"unused explanation\t{u['url']}\t{_short(u['session'])}\t{u['reason']}")
    if completeness_warning(result):
        lines.append(completeness_warning(result))
    if result["unknown_completeness_allowed"]:
        lines.append("unknown completeness allowed by --allow-unknown-completeness")
    lines.append(", ".join(f"{v} {result['totals'][v]}" for v in VERDICTS))
    lines.extend(limit_lines(result))
    lines.extend(f"unanswered host allowed by --allow-unanswered-host: {host}" for host in result["allowed_unanswered_hosts"])
    lines.append("ACCEPTED" if result["accepted"] else "NOT ACCEPTED")
    return "\n".join(lines) + "\n"


def main(argv: Optional[Sequence[str]] = None, stdout=None, stderr=None) -> int:
    """The command (spec: "Command", "Exit status"). Returns the exit status."""
    stdout = stdout or sys.stdout
    stderr = stderr or sys.stderr
    ap = argparse.ArgumentParser(description="Compare the server's session search with the fleet's grep baseline.")
    ap.add_argument("--sample", required=True, help="the sampled pull requests, TSV")
    ap.add_argument("--baseline", required=True, help="directory of fleet-session-search find outputs, TSV")
    ap.add_argument("--url-results", required=True, help="directory of ah search --sessions JSON for each pull request's URL")
    ap.add_argument("--body-results", required=True, help="directory of ah search --sessions JSON for a sentence of each body")
    ap.add_argument("--explained", help="TSV of missing sessions with the reason for each")
    ap.add_argument("--json", action="store_true", help=f"print one {COMPARE_SCHEMA} object")
    ap.add_argument("--require-accepted", action="store_true", help="exit 1 when the comparison is not accepted")
    ap.add_argument(
        "--allow-unknown-completeness", action="store_true", help="accept results files that do not say whether the index was complete"
    )
    ap.add_argument(
        "--allow-unanswered-host", action="append", default=[], metavar="HOST", help="accept that this host did not answer; repeatable"
    )
    args = ap.parse_args(argv)
    results = {"url": args.url_results, "body": args.body_results}
    try:
        result = compare(args.sample, args.baseline, results, args.explained, args.allow_unknown_completeness, args.allow_unanswered_host)
    except InputError as e:
        print(f"session_search_baseline_compare: {e}", file=stderr)
        return EXIT_BAD_INPUT
    stdout.write(json.dumps(result, indent=2) + "\n" if args.json else render_table(result))
    if args.json and completeness_warning(result):
        print(f"session_search_baseline_compare: {completeness_warning(result)}", file=stderr)
    if result["totals"]["incomplete"]:
        print("session_search_baseline_compare: a search ran while sessions waited to be indexed; search again", file=stderr)
        return EXIT_NOT_ACCEPTED
    return EXIT_NOT_ACCEPTED if args.require_accepted and not result["accepted"] else EXIT_OK


if __name__ == "__main__":
    sys.exit(main())
