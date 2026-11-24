#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a VUC-R6 closing-phrase export (r6_bench.py export): the
verification vuc_r6_closing_phrases.

    python3 check_closing_phrase_results.py results/2026-11-24-m1-mini-r6-closing-phrases.json

Exit 0: the export is valid and a pair meets the pre-registered threshold
(PASS). Exit 2: valid, and no pair meets it (FAIL: the pre-registered
finding; the spec's 400 / 800 ms stay). Exit 1: invalid (one FAIL line per
problem).

It checks that:
- the schema is r6_bench's and the host mode m1-mini;
- the corpus is the committed one: the manifest (corpus/r6-manifest.json)
  matches r6_corpus.py (texts, expectations, labelled gaps, the
  pre-registration), its sha256 is the one the export recorded, and the
  same file is in the pre-registration commit the export names (git show);
- the pre-registration the export carries is the manifest's;
- there are at least the registered number of counted runs, each covering
  the corpus once with events for every value, and each run's validity
  reasons recompute;
- the rows, the determinism table, the pick, the verdict and the load
  summary equal a recomputation from the runs' stored VAD events and STT
  words (r6_bench's replay through closing_phrases.decide_stream), and the
  pick is also recomputed here from the rows by the threshold's own words;
- the markdown beside the JSON states the pick and carries
  guard.EVERYDAY_LABEL, and readback/README.md links it.

Standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import r6_bench as bench  # noqa: E402
import r6_corpus as corpus  # noqa: E402

guard = bench.guard
MANIFEST_REPO_PATH = "PoC/voice-mode/readback/corpus/r6-manifest.json"
INVALID, PASS, FAIL = 1, 0, 2


def _norm(v):
    return json.loads(json.dumps(v, default=str))


def independent_pick(rows: dict, th: dict) -> tuple[int, int] | None:
    """The threshold's words on the recomputed rows: every count within its
    limit and the p90 at most 1.5 s; the smallest hold, then the smallest pause."""
    ok = []
    for r in rows.values():
        p90 = (r.get("wait") or {}).get("p90")
        if (r["false_ends_max"] <= th["max_false_ends"] and r["missed_ends_max"] <= th["max_missed_ends"]
                and r["go_ahead_uninvited_max"] <= th["max_go_ahead_uninvited"]
                and r["other_wrong_kind_max"] <= th["max_other_wrong_kind"]
                and p90 is not None and p90 <= th["max_extra_wait_p90_s"] + 1e-9):
            ok.append((r["hold_ms"], r["pause_ms"]))
    return min(ok) if ok else None


def committed_manifest_sha(commit: str, repo: Path) -> str | None:
    """sha256 of the manifest as committed in `commit` (None: not found)."""
    try:
        r = subprocess.run(["git", "-C", str(repo), "show", f"{commit}:{MANIFEST_REPO_PATH}"], capture_output=True,
                           timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return None
    return hashlib.sha256(r.stdout).hexdigest() if r.returncode == 0 else None


def check(export: dict, manifest: dict, manifest_sha: str, md: str | None, readme: str | None, name: str,
          git_sha: str | None) -> list[str]:
    problems: list[str] = []
    if export.get("schema") != bench.SCHEMA:
        problems.append(f"schema {export.get('schema')!r}, expected {bench.SCHEMA!r}")
    if export.get("host_mode") != "m1-mini":
        problems.append(f"host mode {export.get('host_mode')!r}; the run is registered on m1-mini")
    problems += [f"manifest: {p}" for p in corpus.manifest_problems(manifest)]
    em = export.get("manifest") or {}
    if em.get("sha256") != manifest_sha:
        problems.append(f"the export's manifest sha256 {str(em.get('sha256'))[:16]} is not the committed "
                        f"manifest's {manifest_sha[:16]}")
    if em.get("corpus_sha256") != manifest.get("corpus_sha256"):
        problems.append("the export's corpus sha256 is not the manifest's")
    commit = (export.get("meta") or {}).get("prereg_commit")
    if not commit:
        problems.append("the export names no pre-registration commit")
    elif git_sha is None:
        problems.append(f"the pre-registration commit {commit} has no {MANIFEST_REPO_PATH}")
    elif git_sha != manifest_sha:
        problems.append(f"the manifest in the pre-registration commit {commit} is not the one checked")
    if _norm(export.get("prereg")) != _norm(manifest.get("prereg")):
        problems.append("the export's pre-registration is not the manifest's (sweep, threshold or metrics changed)")
    if export.get("pauses_ms") != list(bench.PAUSES) or export.get("holds_ms") != list(bench.HOLDS):
        problems.append(f"sweep {export.get('pauses_ms')} x {export.get('holds_ms')}, registered "
                        f"{list(bench.PAUSES)} x {list(bench.HOLDS)}")
    runs = export.get("runs") or []
    for r in runs:
        want = bench.run_validity(r, manifest)
        if _norm(r.get("reasons")) != _norm(want):
            problems.append(f"{r.get('name')}: recorded reasons {r.get('reasons')}, recomputed {want}")
    counted = sum(1 for r in runs if not bench.run_validity(r, manifest))
    need = manifest["prereg"]["metrics"]["runs"]
    if counted < need:
        problems.append(f"{counted} counted run(s), {need} registered")
    rebuilt = bench.build_export(runs, manifest, manifest_sha, export.get("meta") or {})
    for key in ("rows", "determinism", "pick", "verdict", "load", "counted_runs"):
        if _norm(export.get(key)) != _norm(rebuilt.get(key)):
            problems.append(f"{key}: not equal to a recomputation from the runs' VAD events and STT words")
    mine = independent_pick(rebuilt["rows"], manifest["prereg"]["threshold"])
    pk = rebuilt["pick"]
    theirs = (pk["hold_ms"], pk["pause_ms"]) if pk["hold_ms"] is not None else None
    if mine != theirs:
        problems.append(f"the pick {theirs} (hold, pause) is not the threshold's {mine}")
    if md is None:
        problems.append(f"{name}.md is missing")
    else:
        flat = " ".join(md.split())
        want = (f"Picked: pause {pk['pause_ms']} ms, hold {pk['hold_ms']} ms: PASS" if theirs else "Picked: none: FAIL")
        if want not in flat:
            problems.append(f"{name}.md does not state the pick ({want!r})")
        if guard.EVERYDAY_LABEL not in flat:
            problems.append(f"{name}.md does not say these are everyday-use figures (guard.EVERYDAY_LABEL)")
    if readme is None or f"{name}.md" not in readme:
        problems.append(f"readback/README.md does not link {name}.md")
    return problems


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("export")
    ap.add_argument("--manifest", type=Path, default=corpus.MANIFEST)
    ap.add_argument("--readme", type=Path, default=HERE / "README.md")
    ap.add_argument("--repo", type=Path, default=HERE, help="a directory inside the git repository")
    args = ap.parse_args(argv)
    path = Path(args.export)
    try:
        export = json.loads(path.read_text())
        mbytes = Path(args.manifest).read_bytes()
        manifest = json.loads(mbytes)
    except (OSError, json.JSONDecodeError) as e:
        print(f"FAIL: cannot read {e}")
        return INVALID
    stem = path.with_suffix("")
    md_path = Path(f"{stem}.md")
    md = md_path.read_text() if md_path.exists() else None
    readme = args.readme.read_text() if args.readme.exists() else None
    commit = (export.get("meta") or {}).get("prereg_commit") if isinstance(export, dict) else None
    git_sha = committed_manifest_sha(commit, args.repo) if commit else None
    try:
        problems = check(export, manifest, hashlib.sha256(mbytes).hexdigest(), md, readme, stem.name, git_sha)
    except (KeyError, TypeError, ValueError, AttributeError, IndexError) as e:  # malformed: invalid, not a crash
        problems = [f"malformed export: {type(e).__name__}: {e}"]
    for k, r in ((export.get("rows") or {}) if isinstance(export, dict) else {}).items():
        try:
            w = r["wait"]
            print(f"{k:>9}: false {r['false_ends_max']}/{r['non_closing']}, missed {r['missed_ends_max']}/"
                  f"{r['closing']}, uninvited {r['go_ahead_uninvited_max']}, other kind {r['other_wrong_kind_max']}, "
                  f"wait {w['median']} [{w['p10']}, {w['p90']}]: {'meets' if r['meets'] else 'no'}")
        except (KeyError, TypeError):
            pass
    for p in problems:
        print(f"FAIL: {p}")
    if problems:
        print(f"{len(problems)} problem(s): INVALID")
        return INVALID
    pk = export["pick"]
    print(f"m1-mini mode: {guard.EVERYDAY_LABEL}")
    if pk["hold_ms"] is None:
        print("valid; no pair meets the threshold: FAIL (the spec's 400 / 800 ms stay until the operator decides)")
        return FAIL
    print(f"valid; pick pause {pk['pause_ms']} ms, hold {pk['hold_ms']} ms: PASS")
    return PASS


if __name__ == "__main__":
    sys.exit(main())
