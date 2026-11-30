#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Seed or refresh the finding-state ledger (finding_states.py) from the campaign's run directories.

For every review round root, in order: add its ``findings.json`` findings; mark a finding checked when
a filing batch of any round lists it in ``file_first`` (and, for the deferred-backlog root, when that
batch's session was collected); then apply every legacy ``checks.json`` whose verdict list settles a
finding without a session. Safe to run again: rows keep what ingested resolutions recorded.

Library use: ``checked_keys``, ``refresh``.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path

import deferred_driver as dd
import finding_states as fs


def checked_keys(round_roots: list[Path], deferred: Path | None) -> set[tuple[str, str]]:
    keys: set[tuple[str, str]] = set()
    for root in round_roots:
        for cf in (root / "filing").glob("*/batch-*/candidates.json"):
            for f in json.loads(cf.read_text(encoding="utf-8"))["file_first"]:
                keys.add((f["cluster"], fs.norm(f["title"])))
    if deferred is not None:
        st = deferred / "driver-state.org"
        if not st.is_file():
            st = deferred / "driver-state.tsv"
        done = {(r[2], r[3]) for r in (dd.read_state(st) if st.is_file() else []) if len(r) > 4 and r[4] == "collected"}
        for cf in (deferred / "filing").glob("*/batch-*/candidates.json"):
            c = json.loads(cf.read_text(encoding="utf-8"))
            if (c["project"], cf.parent.name) in done:
                keys.update((f["cluster"], fs.norm(f["title"])) for f in c["file_first"])
    return keys


def refresh(ledger: Path, round_roots: list[Path], names: list[str], deferred: Path | None,
            checks_dirs: list[Path]) -> dict[str, int]:
    rows = fs.load(ledger)
    checked = checked_keys(round_roots, deferred)
    added = sum(fs.seed(rows, n, json.loads((r / "findings.json").read_text(encoding="utf-8")), checked)
                for n, r in zip(names, round_roots) if (r / "findings.json").is_file())
    resolved = 0
    for d in checks_dirs:
        for cf in d.glob("*/checks.json"):
            try:
                data = json.loads(cf.read_text(encoding="utf-8"))
            except ValueError:
                continue
            res = fs.backfill_checks(data, rows, names)
            before = sum(r["state"] == "resolved" for r in rows.values())
            fs.ingest(rows, [x for x in res], names)
            resolved += sum(r["state"] == "resolved" for r in rows.values()) - before
    fs.save(ledger, rows)
    return {"added": added, "newly_resolved": resolved, "rows": len(rows)}


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--ledger", type=Path, required=True)
    ap.add_argument("--round", action="append", nargs=2, metavar=("NAME", "ROOT"), required=True,
                    help="oldest first")
    ap.add_argument("--deferred", type=Path)
    ap.add_argument("--checks-dir", type=Path, action="append", default=[],
                    help="a directory of <slug>/checks.json")
    a = ap.parse_args(argv)
    print(refresh(a.ledger, [Path(r) for _, r in a.round], [n for n, _ in a.round], a.deferred, a.checks_dir))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
