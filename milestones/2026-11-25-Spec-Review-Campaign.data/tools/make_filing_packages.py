#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Cut the finished reviews of a round into per-project packages for the confirmation fleet.

For every project (the owning repository of a cluster, from the master table) that has at least
``min_clusters`` newly finished clusters (or any, with ``final=True``), write
``<root>/filing/<project>/``:

- ``answers/<cluster>.md``       the saved review answers (the finder's output);
- ``bundles/<cluster>/packed``   the exact material that was reviewed (to check quotes against);
- ``candidates.json``            ``clusters``, ``file_first`` (the best ``cap`` findings of the
                                  whole package: CRITICAL, then HIGH, then MEDIUM, in order) and
                                  ``deferred`` (the rest, kept in the ledger, not filed yet).

``<root>/filing/state.json`` remembers which clusters were packaged, so a later call only packs
clusters that finished since. The cap is the guide's bound on unconfirmed issues per project
(Provisional-Issues.md, "Keep filing behind confirmation"): it is a parameter, default 10.

Library use: ``project_key``, ``group``, ``rank``, ``build``; the CLI prints one line per package.
"""
from __future__ import annotations

import argparse
import json
import shutil
from pathlib import Path

ORDER = {"CRITICAL": 0, "HIGH": 1, "MEDIUM": 2, "LOW": 3, "UNKNOWN": 4}


def project_key(repo: str) -> str:
    """`io-mon (+wslock-io-mon worktree, ...)` -> `io-mon`: the text before the checkout list."""
    return repo.split(" (", 1)[0].strip()


def group(rows: list[dict], done: set[str]) -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    for r in rows:
        if r["name"] in done:
            out.setdefault(project_key(r["repo"]), []).append(r["name"])
    return out


def rank(findings: list[dict]) -> list[dict]:
    return sorted(findings, key=lambda f: (ORDER.get(f["severity"], 9), f["n"]))


def _load(path: Path, default):
    return json.loads(path.read_text(encoding="utf-8")) if path.is_file() else default


def build(root: Path, table: Path, *, min_clusters: int = 3, cap: int = 10,
          final: bool = False) -> dict[str, list[str]]:
    """Write the packages; return {project: [newly packaged clusters]}."""
    rows = json.loads(table.read_text(encoding="utf-8"))
    rows = rows if isinstance(rows, list) else rows["clusters"]
    findings = _load(root / "findings.json", {})
    done = {c for c in findings if (root / "answers" / f"{c}.md").is_file()}
    state_path = root / "filing" / "state.json"
    state: dict[str, list[str]] = _load(state_path, {})
    built: dict[str, list[str]] = {}
    for project, clusters in group(rows, done).items():
        new = [c for c in clusters if c not in state.get(project, [])]
        if not new or (len(new) < min_clusters and not final):
            continue
        pkg = root / "filing" / _dirname(project) / f"batch-{len(state.get(project, [])) + 1:03d}"
        (pkg / "answers").mkdir(parents=True, exist_ok=True)
        for c in new:
            shutil.copy2(root / "answers" / f"{c}.md", pkg / "answers" / f"{c}.md")
            shutil.copytree(root / "bundles" / c / "packed", pkg / "bundles" / c / "packed",
                            dirs_exist_ok=True)
        everything = [dict(f, cluster=c) for c in new for f in findings.get(c, [])]
        ranked = rank(everything)
        (pkg / "candidates.json").write_text(json.dumps(
            {"project": project, "clusters": new, "cap": cap,
             "file_first": ranked[:cap], "deferred": ranked[cap:]}, indent=1) + "\n",
            encoding="utf-8")
        state[project] = state.get(project, []) + new
        built[project] = new
    state_path.parent.mkdir(parents=True, exist_ok=True)
    state_path.write_text(json.dumps(state, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    return built


def _dirname(project: str) -> str:
    return project.replace("/", "__")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--root", type=Path, required=True)
    ap.add_argument("--table", type=Path, required=True, help="master-table-v2.json")
    ap.add_argument("--min-clusters", type=int, default=3)
    ap.add_argument("--cap", type=int, default=10)
    ap.add_argument("--final", action="store_true", help="package batches of any size")
    a = ap.parse_args(argv)
    built = build(a.root, a.table, min_clusters=a.min_clusters, cap=a.cap, final=a.final)
    for project, clusters in sorted(built.items()):
        print(f"{project}: {len(clusters)} clusters -> filing/{_dirname(project)}")
    if not built:
        print("nothing new to package")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
