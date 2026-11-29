#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a TTS decode spike export (spike_analysis.py export; prereg.json).

    python3 check_spike_results.py results/<date>-tts-decode-spike.json

Exit 0 when every check holds, 1 with the problems listed otherwise. The
checks:
- the export names its pre-registration commit, and prereg.json at that
  commit (git show), the prereg.json beside this file and the export's and
  the raw record's prereg hashes are one sha256: the bar, the prompts and
  the variants were fixed before the run;
- the bar and the fallback in the export are prereg.json's;
- every run of prereg.json "runs.order" is present, and the summary and the
  verdict equal a recomputation from the raw runs with spike_analysis's own
  functions (so an edited median, count or verdict fails);
- the markdown beside the export states that verdict.
It does not re-judge validity by itself: an export whose recomputed verdict
is "invalid" passes the check (the check is about the export's honesty) and
prints its validity problems.

Standard library plus git.
"""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import spike_analysis as sa  # noqa: E402


def git_show(repo: Path, commit: str, path: str) -> bytes | None:
    """The bytes of `path` at `commit` in the git repo at `repo`, or None."""
    try:
        return subprocess.run(["git", "-C", str(repo), "show", f"{commit}:{path}"], capture_output=True,
                              check=True).stdout
    except (OSError, subprocess.CalledProcessError):
        return None


def repo_root(start: Path) -> Path | None:
    try:
        out = subprocess.run(["git", "-C", str(start), "rev-parse", "--show-toplevel"], capture_output=True, text=True,
                             check=True).stdout.strip()
        return Path(out)
    except (OSError, subprocess.CalledProcessError):
        return None


def check(path: Path, prereg_path: Path = sa.PREREG, repo: Path | None = None) -> list[str]:
    try:
        doc = json.loads(path.read_text())
    except (OSError, ValueError) as e:
        return [f"cannot read {path}: {e}"]
    problems = []
    if doc.get("schema") != sa.SCHEMA:
        problems.append(f"schema {doc.get('schema')!r}, expected {sa.SCHEMA!r}")
    try:
        prereg, sha = sa.load_prereg(prereg_path)
    except (OSError, ValueError) as e:
        return problems + [f"cannot read {prereg_path}: {e}"]
    pre = doc.get("prereg") or {}
    commit = pre.get("commit")
    repo = repo or repo_root(prereg_path.parent)
    if not commit:
        problems.append("the export names no pre-registration commit")
    elif repo is None:
        problems.append("prereg.json is not in a git repository, so the pre-registration commit cannot be checked")
    else:
        committed = git_show(repo, commit, pre.get("path") or sa.PREREG_REPO_PATH)
        if committed is None:
            problems.append(f"prereg.json is not in commit {commit}")
        elif sa.sha256_bytes(committed) != sha:
            problems.append(f"prereg.json at {commit} is not the prereg.json beside this checker")
    if pre.get("sha256") != sha:
        problems.append("the export's prereg sha256 is not prereg.json's")
    if pre.get("raw_prereg_sha256") != sha:
        problems.append("the raw record was made with another prereg.json")
    if doc.get("bar") != prereg["bar"]:
        problems.append("the export's bar is not prereg.json's")
    if doc.get("fallback") != prereg["fallback"]:
        problems.append("the export's fallback is not prereg.json's")
    runs = doc.get("runs") or {}
    for stage in prereg["runs"]["order"]:
        if stage not in runs:
            problems.append(f"run {stage} is missing")
    summary = sa.summarize(runs, prereg)
    if doc.get("summary") != summary:
        problems.append("the summary does not match a recomputation from the runs")
    verdict = sa.verdict(runs, prereg, summary)
    if doc.get("verdict") != verdict:
        problems.append(f"the verdict does not match a recomputation ({verdict['verdict']})")
    md = path.with_suffix(".md")
    try:
        if f"Verdict: {verdict['verdict']}\n" not in md.read_text():
            problems.append(f"{md.name} does not state 'Verdict: {verdict['verdict']}'")
    except OSError:
        problems.append(f"{md.name} is missing")
    return problems


def main(argv=None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if len(argv) != 1:
        print(__doc__, file=sys.stderr)
        return 2
    path = Path(argv[0])
    problems = check(path)
    try:
        doc = json.loads(path.read_text())
        prereg, _ = sa.load_prereg()
        v = sa.verdict(doc.get("runs") or {}, prereg, sa.summarize(doc.get("runs") or {}, prereg))
        print(f"verdict {v['verdict']} (p90 on {v['p90_judged_on']})")
        for name, c in v["criteria"].items():
            print(f"  {name}: {c['value']} (limit {c['limit']}) {'ok' if c['ok'] else 'FAILS'}")
        print(f"  fallback: variant {v['fallback']['variant']} median {v['fallback']['median_step_ms']} ms, "
              f"{'reached' if v['fallback']['reached'] else 'not reached'}")
        for p in v["validity_problems"]:
            print(f"  validity: {p}")
    except (OSError, ValueError, KeyError):
        pass
    for p in problems:
        print(f"FAIL: {p}")
    print("PASS" if not problems else f"{len(problems)} problems")
    return 0 if not problems else 1


if __name__ == "__main__":
    sys.exit(main())
