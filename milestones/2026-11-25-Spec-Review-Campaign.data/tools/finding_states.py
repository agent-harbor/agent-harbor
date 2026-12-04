#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The per-finding state ledger, and from it the readiness of every bundle (cluster) for its next review.

A finding is identified by (cluster, normalised title) within the review round that produced it. Its
state says what is still owed:

- ``unchecked``          nobody has checked it (it was deferred, or its batch has not run);
- ``checked``            checked, but what became of it is not recorded yet (needs a reconcile pass);
- ``awaiting-decision``  holds, and the ideal design needs an operator decision (a question is open);
- ``edit-pending``       holds and is decided; the spec edit has not landed;
- ``provisional``        filed as a provisional issue that waits for a test;
- ``resolved``           nothing is owed: the spec was edited (commit recorded), the finding does not
                         hold, is already specified, is a duplicate, or was ledgered with a reason.

A bundle is **ready** for its next review when none of its latest round's findings is ``unchecked``,
``checked``, ``awaiting-decision`` or ``edit-pending`` and fewer than ``bound`` are ``provisional``
(operator decision Q-001, 2026-11-30: the bound is per reviewed bundle).

The ledger is ``<ledgers>/finding-states.org``; its properties are round, cluster, key, severity, state, ref,
updated (an old ``.tsv`` ledger still loads).

Library use: ``norm``, ``load``, ``save``, ``seed``, ``ingest``, ``backfill_checks``, ``readiness``.
"""
from __future__ import annotations

import argparse
import json
import re
import time
from pathlib import Path

import org_records as org

CHUNK = 400  # findings per ledger file: about 300 KB, well under the 1 MB limit of added files
BLOCKING = {"unchecked", "checked", "awaiting-decision", "edit-pending"}
STATES = BLOCKING | {"provisional", "resolved"}
NOT_HOLDING = ("does not hold", "already specified", "already fixed", "duplicate", "rejected")

Key = tuple[str, str, str]  # round, cluster, normalised title


def norm(title: str) -> str:
    return re.sub(r"[^a-z0-9]+", " ", title.lower()).strip()


def load(path: Path) -> dict[Key, dict]:
    """The ledger: an org file (`.org`, the source of truth: one heading per finding, its fields as
    properties) or, for old runs, a TSV."""
    rows: dict[Key, dict] = {}
    if path.is_dir():
        for f in sorted(path.glob("*.org")):
            rows.update(load(f))
    elif path.suffix == ".org":
        for r in org.read_file(path):
            rows[(r["round"], r["cluster"], r["key"])] = {k: r.get(k, "") for k in ("severity", "state", "ref", "updated")}
    elif path.is_file():
        for line in path.read_text(encoding="utf-8").splitlines():
            rnd, cl, key, sev, state, ref, upd = (line.split("\t") + [""] * 7)[:7]
            rows[(rnd, cl, key)] = {"severity": sev, "state": state, "ref": ref, "updated": upd}
    return rows


def save(path: Path, rows: dict[Key, dict]) -> None:
    if path.suffix != ".org":
        # A directory ledger: one org file per round, cut into chunks of CHUNK findings so that no file reaches
        # the repository's 1 MB limit on added files; chunks that no longer hold a row are removed.
        path.mkdir(parents=True, exist_ok=True)
        by_round: dict[str, list] = {}
        for k in sorted(rows):
            by_round.setdefault(k[0], []).append(k)
        keep = set()
        for rnd, keys in by_round.items():
            for i in range(0, len(keys), CHUNK):
                f = path / f"{rnd}-{i // CHUNK + 1:02d}.org"
                save(f, {k: rows[k] for k in keys[i:i + CHUNK]})
                keep.add(f.name)
        for f in path.glob("*.org"):
            if f.name not in keep:
                f.unlink()
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.suffix == ".org":
        org.write_file(path, [{"heading": f"{cl}: {key}", "id": f"{rnd}/{cl}/{key}", "round": rnd, "cluster": cl,
                               "key": key, **r} for (rnd, cl, key), r in sorted(rows.items())])
        return
    path.write_text("".join("\t".join([*k, r["severity"], r["state"], r["ref"], r["updated"]]) + "\n"
                            for k, r in sorted(rows.items())), encoding="utf-8")


def _now() -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%S")


def seed(rows: dict[Key, dict], round_name: str, findings: dict[str, list[dict]],
         checked: set[tuple[str, str]]) -> int:
    """Add the findings of one review round (`findings.json`: cluster -> list). Those whose
    (cluster, normalised title) is in `checked` start as ``checked``, the rest as ``unchecked``;
    existing rows are kept, except that ``unchecked`` becomes ``checked`` once it was checked."""
    added = 0
    for cl, lst in findings.items():
        for f in lst:
            k = (round_name, cl, norm(f["title"]))
            was_checked = (cl, norm(f["title"])) in checked
            if k not in rows:
                rows[k] = {"severity": f.get("severity", ""), "state": "checked" if was_checked else "unchecked",
                           "ref": "", "updated": _now()}
                added += 1
            elif rows[k]["state"] == "unchecked" and was_checked:
                rows[k].update(state="checked", updated=_now())
    return added


def latest_round(rows: dict[Key, dict], order: list[str]) -> dict[str, str]:
    """{cluster: its newest round}, `order` listing the rounds oldest first."""
    pos = {r: i for i, r in enumerate(order)}
    out: dict[str, str] = {}
    for rnd, cl, _ in rows:
        if rnd in pos and (cl not in out or pos[rnd] > pos[out[cl]]):
            out[cl] = rnd
    return out


def ingest(rows: dict[Key, dict], resolutions: list[dict], order: list[str]) -> list[dict]:
    """Apply `[{cluster, title, state, ref}]` to the newest round of each cluster. Returns the entries
    that matched no finding (title compared whole, then by its first 40 normalised characters)."""
    newest = latest_round(rows, order)
    lost = []
    for res in resolutions:
        cl, want = res["cluster"], norm(res["title"])
        rnd = newest.get(cl)
        keys = [k for k in rows if k[0] == rnd and k[1] == cl]
        hit = [k for k in keys if k[2] == want] or [k for k in keys if k[2][:40] == want[:40] and want]
        if not hit or res["state"] not in STATES:
            lost.append(res)
            continue
        rows[hit[0]].update(state=res["state"], ref=res.get("ref", ""), updated=_now())
    return lost


def backfill_checks(checks: object, order_rows: dict[Key, dict], order: list[str]) -> list[dict]:
    """Resolutions that a legacy ``checks.json`` list settles without a session: entries with `cluster`,
    `title` and `verdict` whose verdict says the finding does not hold, is already specified, fixed or
    a duplicate. A verdict that holds is left ``checked``: whether the spec was edited is not in it."""
    out = []
    for e in checks if isinstance(checks, list) else []:
        if not isinstance(e, dict) or not {"cluster", "title", "verdict"} <= set(e):
            continue
        v = str(e["verdict"]).lower()
        if v.startswith(NOT_HOLDING):
            out.append({"cluster": e["cluster"], "title": e["title"], "state": "resolved", "ref": f"verdict: {v[:60]}"})
    return out


def readiness(rows: dict[Key, dict], order: list[str], bound: int = 10) -> dict[str, dict]:
    """{cluster: {counts by state, ready: bool, blocked_by: [...]}} for each cluster's newest round."""
    newest = latest_round(rows, order)
    out: dict[str, dict] = {}
    for (rnd, cl, _), r in rows.items():
        if newest.get(cl) != rnd:
            continue
        c = out.setdefault(cl, {"round": rnd, "counts": {s: 0 for s in sorted(STATES)}})
        c["counts"][r["state"]] += 1
    for c in out.values():
        n = c["counts"]
        c["blocked_by"] = [s for s in sorted(BLOCKING) if n[s]] + (["provisional>=bound"] if n["provisional"] >= bound else [])
        c["ready"] = not c["blocked_by"]
    return out


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--ledger", type=Path, required=True)
    ap.add_argument("--order", required=True, help="round names, comma separated, oldest first")
    ap.add_argument("--bound", type=int, default=10)
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("status", help="print each cluster's counts and readiness")
    ing = sub.add_parser("ingest", help="apply a resolutions.json")
    ing.add_argument("file", type=Path)
    a = ap.parse_args(argv)
    a.order = a.order.split(",")
    rows = load(a.ledger)
    if a.cmd == "ingest":
        lost = ingest(rows, json.loads(a.file.read_text(encoding="utf-8")), a.order)
        save(a.ledger, rows)
        print(f"ingested; {len(lost)} unmatched")
        for x in lost:
            print("  unmatched:", x.get("cluster"), x.get("title", "")[:70])
        return 0
    st = readiness(rows, a.order, a.bound)
    ready = [c for c, v in st.items() if v["ready"]]
    for c, v in sorted(st.items()):
        print(f"{'READY  ' if v['ready'] else 'blocked'} {c} [{v['round']}] "
              + " ".join(f"{k}={n}" for k, n in v["counts"].items() if n)
              + ("" if v["ready"] else "  <- " + ",".join(v["blocked_by"])))
    print(f"{len(ready)} of {len(st)} bundles ready")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
