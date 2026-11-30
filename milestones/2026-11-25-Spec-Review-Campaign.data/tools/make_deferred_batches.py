#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Turn the findings that earlier rounds deferred into confirmation batches, most severe first.

A round's package (``make_filing_packages.py``) lists ``file_first`` (checked) and ``deferred``
(never read). This tool collects, per cluster, the deferred findings of the round that reviewed the
cluster last (older rounds reviewed older text), drops any whose cluster and title was checked in
some round, and cuts them into batches of ``--size`` findings per project:

- batches are ordered by severity tier (CRITICAL and HIGH first, then MEDIUM, then the rest), so
  ``batches.tsv`` is the launch order;
- each batch directory ``<out>/filing/<project>/batch-NNN`` has the same shape the confirmation
  brief expects: ``candidates.json`` (``file_first`` holds the whole batch, ``deferred`` is empty),
  ``answers/<cluster>.md`` and ``bundles/<cluster>/packed`` copied from the round that holds them.

Library use: ``tier``, ``collect``, ``cut``, ``write``.
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
from pathlib import Path

TIERS = {"CRITICAL": 0, "HIGH": 0, "MEDIUM": 1}


def tier(severity: str) -> int:
    return TIERS.get(severity, 2)


def _key(f: dict) -> tuple[str, str]:
    return f["cluster"], " ".join(f["title"].lower().split())


def collect(rounds: list[Path]) -> tuple[list[dict], dict[str, Path]]:
    """`rounds` oldest first. Returns the unchecked findings and {cluster: round that holds it}."""
    checked: set[tuple[str, str]] = set()
    latest: dict[str, tuple[int, list[dict]]] = {}
    holder: dict[str, Path] = {}
    for i, root in enumerate(rounds):
        per: dict[str, list[dict]] = {}
        for cf in sorted((root / "filing").glob("*/batch-*/candidates.json")):
            c = json.loads(cf.read_text(encoding="utf-8"))
            checked.update(_key(f) for f in c["file_first"])
            for f in c["deferred"]:
                per.setdefault(f["cluster"], []).append(f)
            for cl in c["clusters"]:
                if (root / "answers" / f"{cl}.md").is_file():
                    holder[cl] = root
        for cl, lst in per.items():
            latest[cl] = (i, lst)
    out, seen = [], set()
    for cl, (_, lst) in latest.items():
        for f in lst:
            k = _key(f)
            if k not in checked and k not in seen:
                seen.add(k)
                out.append(f)
    return out, holder


def cut(findings: list[dict], project_of, size: int) -> list[tuple[str, int, list[dict]]]:
    """[(project, tier, batch)] ordered by tier, then project, each batch at most `size`."""
    groups: dict[tuple[int, str], list[dict]] = {}
    for f in findings:
        groups.setdefault((tier(f["severity"]), project_of(f["cluster"])), []).append(f)
    out = []
    for (t, proj), lst in sorted(groups.items()):
        lst.sort(key=lambda f: (f["cluster"], f["n"]))  # one cluster's findings stay together
        for i in range(0, len(lst), size):
            out.append((proj, t, lst[i:i + size]))
    return out


def _link(src, dst):
    """Hard-link when the filesystem allows (the batches share one copy of each bundle), else copy."""
    try:
        os.link(src, dst)
    except OSError:
        shutil.copy2(src, dst)


def write(out: Path, batches, holder: dict[str, Path]) -> list[tuple[str, str, int, int]]:
    rows, counts = [], {}
    for proj, t, batch in batches:
        counts[proj] = counts.get(proj, 0) + 1
        name = f"batch-{counts[proj]:03d}"
        d = out / "filing" / proj.replace("/", "__") / name
        clusters = sorted({f["cluster"] for f in batch})
        for c in clusters:
            src = holder[c]
            (d / "answers").mkdir(parents=True, exist_ok=True)
            _link(src / "answers" / f"{c}.md", d / "answers" / f"{c}.md")
            shutil.copytree(src / "bundles" / c / "packed", d / "bundles" / c / "packed",
                            dirs_exist_ok=True, copy_function=_link)
        (d / "candidates.json").write_text(json.dumps(
            {"project": proj, "clusters": clusters, "cap": len(batch), "file_first": batch,
             "deferred": []}, indent=1) + "\n", encoding="utf-8")
        rows.append((proj, name, t, len(batch)))
    out.mkdir(parents=True, exist_ok=True)
    rows.sort(key=lambda r: (r[2], r[0], r[1]))
    (out / "batches.tsv").write_text("".join("\t".join(map(str, r)) + "\n" for r in rows),
                                     encoding="utf-8")
    return rows


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--rounds", type=Path, nargs="+", required=True, help="oldest first")
    ap.add_argument("--table", type=Path, nargs="+", required=True, help="every table that names a cluster")
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--size", type=int, default=30)
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args(argv)
    from make_filing_packages import project_key
    proj: dict[str, str] = {}
    for t in a.table:
        rows = json.loads(t.read_text(encoding="utf-8"))
        rows = rows if isinstance(rows, list) else rows["clusters"]
        proj.update({r["name"]: project_key(r["repo"]) for r in rows})
    findings, holder = collect(a.rounds)
    batches = cut(findings, lambda c: proj.get(c, "unknown"), a.size)
    names = {}
    for p, t, b in batches:
        names.setdefault((t, p), 0)
        names[(t, p)] += len(b)
    print(f"{len(findings)} unchecked findings, {len(batches)} batches")
    for (t, p), n in sorted(names.items()):
        print(f"tier {t}  {p}: {n}")
    if not a.dry_run:
        write(a.out, batches, holder)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
