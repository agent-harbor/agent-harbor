#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a VUC-I4 export (i4_measure.py): the verification
vuc_i4_baseline_anchoring_accuracy.

    python3 check_i4_results.py ../results/2026-11-25-m4-i4.json

Exit 0: the export is valid (VUC-I4 has no pass/fail threshold; its figures
are reported with their 95 % CIs). Exit 1: invalid, one FAIL line per
problem.

It checks that:
- the schema, milestone and test name are VUC-I4's;
- the corpus is the pre-registered one: the page, corpus and manifest equal
  a regeneration by i4_corpus.py (the generator is part of the
  pre-registration), the export's manifest sha256 is the manifest file's,
  and the same manifest is in the pre-registration commit the export names
  (git show);
- the export's pre-registration and generator parameters are the
  manifest's, at least min_items items were measured, and every item row is
  the corpus item of that position with its registered target;
- the summary, breakdown and item rows equal a recomputation from the
  corpus (i4_measure.build_export);
- independently of i4_measure, each summary's counts recount from the item
  rows, and each interval matches a Wilson interval computed here by its
  closed form;
- the markdown beside the JSON states every method's figure, and
  anchoring/README.md links it.

Standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import subprocess
import sys
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import i4_corpus as corpus  # noqa: E402
import i4_measure as measure  # noqa: E402

MANIFEST_REPO_PATH = "PoC/voice-mode/intents/anchoring/corpus/i4-manifest.json"
VALID, INVALID = 0, 1


def _norm(v: Any) -> Any:
    return json.loads(json.dumps(v, default=str))


def committed_manifest_sha(commit: str, repo: Path) -> str | None:
    """sha256 of the manifest as committed in `commit` (None: not found)."""
    try:
        r = subprocess.run(["git", "-C", str(repo), "show", f"{commit}:{MANIFEST_REPO_PATH}"], capture_output=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return None
    return hashlib.sha256(r.stdout).hexdigest() if r.returncode == 0 else None


def wilson_closed_form(k: int, n: int, z: float = 1.959964) -> tuple[float, float]:
    """(2k + z^2 -/+ z sqrt(z^2 + 4k(n-k)/n)) / (2(n + z^2)): the same interval
    as i4_measure.wilson, written in its other common form."""
    root = z * math.sqrt(z * z + 4 * k * (n - k) / n)
    return (2 * k + z * z - root) / (2 * (n + z * z)), (2 * k + z * z + root) / (2 * (n + z * z))


def check(
    export: dict,
    files: dict[str, bytes],
    md: str | None,
    readme: str | None,
    name: str,
    git_sha: str | None,
) -> list[str]:
    """files: the bytes of 'page', 'corpus', 'manifest' and 'generator'."""
    problems: list[str] = []
    if export.get("schema") != measure.EXPORT_SCHEMA:
        problems.append(f"schema {export.get('schema')!r}, expected {measure.EXPORT_SCHEMA!r}")
    if export.get("milestone") != "VUC-I4" or export.get("test_name") != "vuc_i4_baseline_anchoring_accuracy":
        problems.append("not a VUC-I4 vuc_i4_baseline_anchoring_accuracy export")
    manifest = json.loads(files["manifest"])
    manifest_sha = hashlib.sha256(files["manifest"]).hexdigest()
    problems += [f"corpus: {p}" for p in corpus.manifest_problems(manifest, files["page"], files["corpus"], files["generator"])]
    if (export.get("manifest") or {}).get("sha256") != manifest_sha:
        problems.append("the export's manifest sha256 is not the manifest file's")
    commit = (export.get("meta") or {}).get("prereg_commit")
    if not commit:
        problems.append("the export names no pre-registration commit")
    elif git_sha is None:
        problems.append(f"the pre-registration commit {commit} has no {MANIFEST_REPO_PATH}")
    elif git_sha != manifest_sha:
        problems.append(f"the manifest in the pre-registration commit {commit} is not the one checked")
    if _norm(export.get("prereg")) != _norm(manifest.get("prereg")):
        problems.append("the export's pre-registration is not the manifest's (weights, lead, metrics or counts changed)")
    if _norm(export.get("generator_params")) != _norm(manifest.get("generator", {}).get("params")):
        problems.append("the export's generator parameters are not the manifest's")
    if problems:
        return problems  # recomputing from a corpus that is not the registered one proves nothing

    corpus_data = json.loads(files["corpus"])
    want_items = [it for s in corpus_data["sessions"] for it in s["items"]]
    rows = export.get("items") or []
    pre = manifest["prereg"]
    if len(rows) != pre["items"] or len(rows) < pre["min_items"]:
        problems.append(f"{len(rows)} item rows; {pre['items']} registered, at least {pre['min_items']}")
    for i, (row, it) in enumerate(zip(rows, want_items)):
        if row.get("id") != it["id"] or row.get("target_ref") != it["target_ref"]:
            problems.append(f"item {i}: {row.get('id')} -> {row.get('target_ref')}, registered {it['id']} -> {it['target_ref']}")

    rebuilt = measure.build_export(manifest, manifest_sha, json.loads(files["page"]), corpus_data, export.get("meta") or {})
    for key in ("summary", "breakdown", "items"):
        if _norm(export.get(key)) != _norm(rebuilt[key]):
            problems.append(f"{key}: not equal to a recomputation from the registered corpus")

    summary = export.get("summary") or {}
    for meth in measure.METHODS:
        s = summary.get(meth)
        if not s:
            problems.append(f"no summary for {meth}")
            continue
        cells = [r[meth] for r in rows]
        k, n = sum(bool(c["correct"]) for c in cells), len(cells)
        anchored = sum(c["ref"] is not None for c in cells)
        if (s["correct"], s["items"], s["anchored"]) != (k, n, anchored):
            problems.append(f"{meth}: summary {s['correct']}/{s['items']} (anchored {s['anchored']}), rows give {k}/{n} ({anchored})")
        if any(c["correct"] != (c["ref"] is not None and c["ref"] == r["target_ref"]) for c, r in zip(cells, rows)):
            problems.append(f"{meth}: an item's 'correct' does not follow from its anchor and target")
        if n:
            lo, hi = wilson_closed_form(k, n)
            if abs(s["ci95"][0] - lo) > 1e-3 or abs(s["ci95"][1] - hi) > 1e-3:
                problems.append(f"{meth}: CI {s['ci95']} is not the Wilson interval [{lo:.4f}, {hi:.4f}] of {k}/{n}")
            if abs(s["accuracy"] - k / n) > 1e-4:
                problems.append(f"{meth}: accuracy {s['accuracy']} is not {k}/{n}")

    if md is None:
        problems.append(f"{name}.md is missing")
    else:
        for meth in measure.METHODS:
            if meth in summary and measure.summary_line(meth, summary[meth]) not in md:
                problems.append(f"{name}.md does not state {meth}'s figure")
        if "No pass/fail threshold" not in md:
            problems.append(f"{name}.md does not say there is no pass/fail threshold")
    if readme is None or f"{name}.md" not in readme:
        problems.append(f"anchoring/README.md does not link {name}.md")
    return problems


def read_files() -> dict[str, bytes]:
    return {
        "page": corpus.PAGE_PATH.read_bytes(),
        "corpus": corpus.CORPUS_PATH.read_bytes(),
        "manifest": corpus.MANIFEST.read_bytes(),
        "generator": (HERE / "i4_corpus.py").read_bytes(),
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("export")
    ap.add_argument("--readme", type=Path, default=HERE / "README.md")
    ap.add_argument("--repo", type=Path, default=HERE, help="a directory inside the git repository")
    args = ap.parse_args(argv)
    path = Path(args.export)
    try:
        export = json.loads(path.read_text())
        files = read_files()
    except (OSError, json.JSONDecodeError) as e:
        print(f"FAIL: cannot read {e}")
        return INVALID
    stem = path.with_suffix("")
    md_path = Path(f"{stem}.md")
    md = md_path.read_text() if md_path.exists() else None
    readme = args.readme.read_text() if args.readme.exists() else None
    commit = (export.get("meta") or {}).get("prereg_commit") if isinstance(export, dict) else None
    git_sha = committed_manifest_sha(commit, args.repo) if isinstance(commit, str) and commit else None
    try:
        problems = check(export, files, md, readme, stem.name, git_sha) if isinstance(export, dict) else ["not a JSON object"]
    except (KeyError, TypeError, ValueError, AttributeError, IndexError) as e:  # malformed: invalid, not a crash
        problems = [f"malformed export: {type(e).__name__}: {e}"]
    if not problems:
        for meth in measure.METHODS:
            print(measure.summary_line(meth, export["summary"][meth]))
    for p in problems:
        print(f"FAIL: {p}")
    if problems:
        print(f"{len(problems)} problem(s): INVALID")
        return INVALID
    print("valid (VUC-I4 has no pass/fail threshold)")
    return VALID


if __name__ == "__main__":
    sys.exit(main())
