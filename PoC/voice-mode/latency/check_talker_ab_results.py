#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Check a talker CPU-weight A/B export (talker_cpushares_ab.py --export).

    python3 check_talker_ab_results.py results/2026-11-26-gpu2-talker-cpushares-ab.json

Exit 0 when everything below holds, 1 on any problem (one FAIL line each).
It checks that:
- the schema is talker_cpushares_ab's, and the pre-registration the export
  carries is the committed file it names (`prereg_path`: the first A/B's
  talker_cpushares_ab_prereg.json when absent, or the re-run's
  talker_first_delta_ab_prereg.json), byte for byte in content; its recorded sha256 is that file's, the recorded pre-registration
  commit holds exactly that file, and the commit is older than the run
  (--no-git skips the two git checks, for exports outside a checkout);
- the blocks are the registered ones, in the registered order (arms, the
  inspected --cpu-shares, five prompts each by index), every reply's prompt
  is first_audio.py's PROMPTS entry for its index, and every block has load
  samples and cgroup readings;
- every measured reply has its talker log line (by response id), and the
  rows, the summary, the verdict and the validity list equal a
  recomputation from the raw log lines and the client's chunk arrivals; the
  verdict is also recomputed here independently from the per-reply rows, by
  the pass bar's own words;
- for a pre-registration with a high-load block: the block's replies are
  checked as the others, and its separate verdict is recomputed and also
  applied independently to its rows;
- the final --cpu-shares is 8192;
- the markdown beside the JSON is, above its generated-part marker, what
  talker_cpushares_ab.render_md writes for the export, up to the table
  padding prettier adds (md_normalized).

Standard library only.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import talker_cpushares_ab as ab  # noqa: E402

REPO = HERE.parents[2]


def _norm(v):
    """JSON round trip, so tuples and lists compare equal."""
    return json.loads(json.dumps(v))


def md_normalized(text: str) -> list[str]:
    """The markdown's lines as prettier may rewrite them: table cells
    stripped of padding and separator rows reduced to '---', trailing space
    and blank lines dropped (the repo's prettier hook formats committed .md
    files, https://prettier.io/docs/en/rationale.html#markdown)."""
    out = []
    for line in text.splitlines():
        line = line.rstrip()
        if line.startswith("|"):
            cells = [c.strip() for c in line.strip("|").split("|")]
            cells = ["---" if c and set(c) <= {"-", ":"} else c for c in cells]
            line = "| " + " | ".join(cells) + " |"
        if line:
            out.append(line)
    return out


def independent_verdict(doc: dict, prereg: dict, rows: list[dict] | None = None, n: int | None = None) -> bool:
    """The pass bar's words on the raw rows: B's 20 replies all completed,
    the p10 of their rtf at least 1.0, and no stall among them (or the
    same on `rows`, `n` of them: the high-load block)."""
    rows = [r for r in ab.reply_rows(doc) if r["arm"] == "B"] if rows is None else rows
    n = prereg["order"]["replies_per_arm"] if n is None else n
    if len(rows) != n or any(r.get("status") != "completed" or r.get("rtf") is None for r in rows):
        return False
    rtfs = sorted(r["rtf"] for r in rows)
    h = (len(rtfs) - 1) * 0.1
    lo = int(h)
    p10 = rtfs[lo] + (h - lo) * (rtfs[lo + 1] - rtfs[lo]) if lo + 1 < len(rtfs) else rtfs[lo]
    return round(p10, 4) >= prereg["pass_bar"]["rtf_p10_min"] and sum(r["stalls"] for r in rows) == 0


def git_problems(doc: dict, repo: Path = REPO) -> list[str]:
    """The recorded pre-registration commit holds the registered file, and is older than the run."""
    sha = doc.get("prereg_commit") or ""
    rel = ab.prereg_rel(doc)
    try:
        blob = subprocess.run(["git", "-C", str(repo), "show", f"{sha}:{rel}"], capture_output=True,
                              timeout=30, check=False)
        when = subprocess.run(["git", "-C", str(repo), "show", "-s", "--format=%cI", sha], capture_output=True,
                              text=True, timeout=30, check=False)
    except (OSError, subprocess.TimeoutExpired) as e:
        return [f"git: {e}"]
    if blob.returncode != 0 or when.returncode != 0:
        return [f"prereg commit {sha!r} does not hold {rel}"]
    import hashlib  # noqa: PLC0415

    problems = []
    if hashlib.sha256(blob.stdout).hexdigest() != doc.get("prereg_sha256"):
        problems.append(f"the prereg at {sha[:12]} is not the one the export records")
    from datetime import datetime  # noqa: PLC0415

    committed = datetime.fromisoformat(when.stdout.strip())
    started = datetime.fromisoformat(doc["started"].replace("Z", "+00:00"))
    if committed >= started:
        problems.append(f"the prereg commit ({committed.isoformat()}) is not older than the run ({doc['started']})")
    return problems


def check(doc: dict, md: str | None, *, prereg_path: Path | None = None, first_audio: Path = ab.FIRST_AUDIO,
          use_git: bool = True, repo: Path = REPO) -> list[str]:
    problems: list[str] = []
    if doc.get("schema") != ab.SCHEMA:
        return [f"schema {doc.get('schema')!r}, expected {ab.SCHEMA!r}"]
    rel = ab.prereg_rel(doc)
    if prereg_path is None:
        if rel not in ab.PREREG_FILES:
            return [f"prereg_path {rel!r} is not a pre-registration of this bench"]
        prereg_path = ab.PREREG_FILES[rel]
    prereg, sha = ab.load_prereg(prereg_path)
    if _norm(doc.get("prereg")) != prereg:
        problems.append(f"the export's prereg differs from the committed {rel}")
    if doc.get("prereg_sha256") != sha:
        problems.append(f"prereg sha256 {doc.get('prereg_sha256')!r} is not the file's {sha}")
    if use_git:
        problems += git_problems(doc, repo)
    prompts, _ = ab.fixture_prompts(first_audio)
    if len(prompts) != prereg["prompts"]["count"]:
        problems.append(f"first_audio.py has {len(prompts)} prompts, registered {prereg['prompts']['count']}")
    try:
        planned = ab.plan_blocks(prereg)
    except ValueError as e:
        return problems + [str(e)]
    blocks = doc.get("blocks") or []
    if [(b.get("block"), b.get("arm")) for b in blocks] != [(p["block"], p["arm"]) for p in planned]:
        problems.append(f"blocks {[(b.get('block'), b.get('arm')) for b in blocks]} are not the registered order")
    log_ids = set(ab.parse_talker_log(doc.get("log_lines") or []))
    hplan = ab.high_load_plan(prereg)
    if hplan:
        hblk = (doc.get("high_load") or {}).get("block")
        if not isinstance(hblk, dict):
            problems.append("no high-load block")
        else:
            if (hblk.get("block"), hblk.get("arm")) != (hplan["block"], hplan["arm"]):
                problems.append(f"high-load block {(hblk.get('block'), hblk.get('arm'))} is not the registered one")
            if [r.get("prompt_index") for r in hblk.get("replies") or []] != hplan["prompt_indices"]:
                problems.append("the high-load block's prompts are not the registered ones")
            blocks = blocks + [hblk]
    for blk in blocks:
        tag = f"block {blk.get('block')}"
        if not blk.get("load_samples"):
            problems.append(f"{tag}: no load samples")
        for key in ("cgroup_start", "cgroup_end"):
            if not isinstance(blk.get(key), dict) or "usage_usec" not in blk[key]:
                problems.append(f"{tag}: no {key}")
        for r in blk.get("replies") or []:
            idx = r.get("prompt_index")
            if not isinstance(idx, int) or not 0 <= idx < len(prompts) or r.get("prompt") != prompts[idx]:
                problems.append(f"{tag}: reply prompt {r.get('prompt')!r} is not first_audio.PROMPTS[{idx}]")
            if r.get("rid") not in log_ids:
                problems.append(f"{tag}: reply {r.get('rid')} has no talker log line")
    if problems:
        return problems
    try:
        summary = ab.summarize(doc, prereg)
        verdict = ab.verdict(summary, prereg)
        validity = ab.validity(doc, prereg)
    except (KeyError, TypeError, ValueError, ZeroDivisionError) as e:
        return [f"the export cannot be recomputed: {type(e).__name__}: {e}"]
    if _norm(summary) != _norm(doc.get("summary")):
        problems.append("the summary differs from its recomputation")
    if _norm(verdict) != _norm(doc.get("verdict")):
        problems.append(f"the verdict {doc.get('verdict')} differs from its recomputation {verdict}")
    if verdict["pass"] != independent_verdict(doc, prereg):
        problems.append("the verdict differs from the pass bar applied to the rows independently")
    if hplan and verdict["high_load"]["pass"] != independent_verdict(doc, prereg, ab.high_load_rows(doc),
                                                                     len(hplan["prompt_indices"])):
        problems.append("the high-load verdict differs from the pass bar applied to its rows independently")
    if _norm(validity) != _norm(doc.get("validity")):
        problems.append(f"the validity list {doc.get('validity')} differs from its recomputation {validity}")
    if validity:
        problems += [f"invalid run: {v}" for v in validity]
    if (doc.get("final") or {}).get("shares") != ab.FINAL_SHARES:
        problems.append(f"final cpu-shares {(doc.get('final') or {}).get('shares')}, must be {ab.FINAL_SHARES}")
    if md is None:
        problems.append("no markdown beside the export")
    else:
        head, marker, _ = md.partition(ab.GENERATED_END)
        if not marker:
            problems.append("the markdown has no generated-part marker")
        elif md_normalized(head) != md_normalized(ab.render_md(doc).partition(ab.GENERATED_END)[0]):
            problems.append("the markdown's generated part differs from render_md(export)")
    return problems


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("export", type=Path)
    ap.add_argument("--no-git", action="store_true", help="skip the pre-registration commit checks")
    args = ap.parse_args(argv)
    doc = json.loads(args.export.read_text())
    md_path = args.export.with_suffix(".md")
    md = md_path.read_text() if md_path.exists() else None
    problems = check(doc, md, use_git=not args.no_git)
    for p in problems:
        print(f"FAIL {p}")
    if problems:
        return 1
    v = doc["verdict"]
    print(f"ok: {args.export.name} is consistent; verdict {'PASS' if v['pass'] else 'FAIL'} "
          f"(B p10 rtf {v['b_rtf_p10']}), D indicated: {v['d_indicated']}")
    if "high_load" in v:
        h = v["high_load"]
        print(f"high-load block: {'PASS' if h['pass'] else 'FAIL'} (p10 rtf {h['rtf_p10']}, load1 reached: "
              f"{h['reached']})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
