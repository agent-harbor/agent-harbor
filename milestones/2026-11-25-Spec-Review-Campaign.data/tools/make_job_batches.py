#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Cut the work the pipeline owes into session batches (the same directory shape as a filing batch).

- ``reconcile``: findings in state ``checked`` (checked, outcome not recorded), grouped by the earlier
  session whose report covers them; a batch holds the reports of up to ``--reports`` sessions.
- ``edit``: operator-answered questions (index.tsv status ``answered``, or ``answered-by-spec`` that
  answers-for-sessions.md did not mark reopened) that no edit session has taken yet
  (``<questions>/edit-launches.tsv``), grouped by project, at most ``--questions`` per batch; the
  findings those questions block (ledger state ``awaiting-decision``, ``ref`` = the Q id) ride along.

Each batch is ``<out>/<kind>/batch-NNN/`` with ``candidates.json`` (``clusters``, ``file_first``) and the
evidence its brief names. Library use: ``project_token``, ``answered``, ``edit_groups``,
``reconcile_groups``, ``write_reconcile``, ``write_edit``.
"""
from __future__ import annotations

import argparse
import json
import re
import shutil
from pathlib import Path

import finding_states as fs


def project_token(project: str) -> str:
    return (re.split(r"[\s,+/]+", project.strip().lower())[0] or "misc")


def read_index(path: Path) -> list[dict]:
    return read_index_text(path.read_text(encoding="utf-8"))


def read_index_text(text: str) -> list[dict]:
    lines = text.splitlines()
    head = lines[0].split("\t")
    return [dict(zip(head, ln.split("\t"))) for ln in lines[1:] if ln.strip()]


def answered(index: list[dict], answers_text: str, applied: set[str] | None = None) -> list[dict]:
    reopened = {m.group(1) for ln in answers_text.splitlines() if "Reopened" in ln
                for m in [re.match(r"- (Q-\d+)", ln)] if m}
    out, seen = [], set()
    for r in index:
        if (r.get("status") in ("answered", "answered-by-spec") and r["id"] not in reopened and r["id"] not in seen
                and r["id"] not in (applied or set())):
            seen.add(r["id"])
            out.append(r)
    return out


def edit_groups(qs: list[dict], taken: set[str], per_batch: int) -> list[tuple[str, list[dict]]]:
    by: dict[str, list[dict]] = {}
    for q in qs:
        if q["id"] not in taken:
            by.setdefault(project_token(q["project"]), []).append(q)
    return [(p, lst[i:i + per_batch]) for p, lst in sorted(by.items()) for i in range(0, len(lst), per_batch)]


def reconcile_groups(rows: dict, order: list[str], hostfiles: list[Path], per_batch: int,
                     skip: set[tuple[str, str]] | None = None):
    """[(slugs, findings)] for `checked` findings of each cluster's newest round."""
    newest = fs.latest_round(rows, order)
    skip = skip or set()
    want = {(k[1], k[2]): k for k, r in rows.items()
            if r["state"] == "checked" and newest.get(k[1]) == k[0] and (k[1], k[2]) not in skip}
    owner: dict[tuple[str, str], Path] = {}
    for hf in hostfiles:
        for cf in sorted(hf.glob("*/candidates.json")):
            try:
                c = json.loads(cf.read_text(encoding="utf-8"))
            except ValueError:
                continue
            for f in c.get("file_first", []):
                owner.setdefault((f["cluster"], fs.norm(f["title"])), cf.parent)
    per: dict[Path, list[dict]] = {}
    for (cl, nt), k in want.items():
        if (cl, nt) in owner:
            per.setdefault(owner[(cl, nt)], []).append({"cluster": cl, "title": nt, "severity": rows[k]["severity"]})
    items = sorted(per.items(), key=lambda kv: kv[0].name)
    return [(items[i:i + per_batch]) for i in range(0, len(items), per_batch)]


def _batch_dir(out: Path, kind: str) -> Path:
    n = len(list((out / kind).glob("batch-*"))) + 1 if (out / kind).is_dir() else 1
    d = out / kind / f"batch-{n:03d}"
    d.mkdir(parents=True)
    return d


def _write_candidates(d: Path, project: str, findings: list[dict]) -> None:
    clusters = sorted({f["cluster"] for f in findings})
    (d / "candidates.json").write_text(json.dumps(
        {"project": project, "clusters": clusters or ["-"], "cap": len(findings), "file_first": findings,
         "deferred": []}, indent=1) + "\n", encoding="utf-8")


def write_reconcile(out: Path, group, questions: Path) -> Path:
    d = _batch_dir(out, "reconcile")
    findings = []
    for src, fnds in group:
        shutil.copytree(src, d / "reports" / src.name, ignore=shutil.ignore_patterns("work"))
        findings += fnds
    shutil.copytree(questions, d / "questions", ignore=shutil.ignore_patterns("inbox"))
    _write_candidates(d, "reconcile", findings)
    return d


def write_edit(out: Path, project: str, qs: list[dict], questions: Path, rows: dict, order: list[str]) -> Path:
    d = _batch_dir(out, "edit")
    ids = {q["id"] for q in qs}
    (d / "decisions").mkdir()
    for i in ids:
        if (questions / f"{i}.md").is_file():
            shutil.copy2(questions / f"{i}.md", d / "decisions" / f"{i}.md")
    shutil.copy2(questions / "answers-for-sessions.md", d / "decisions" / "answers-for-sessions.md")
    newest = fs.latest_round(rows, order)
    # A finding names its question by global id, or by the session-qualified id the question file lists
    # under "Sources" (the broker keeps them when it merges inbox entries into one question).
    text = "\n".join((d / "decisions" / f"{i}.md").read_text(encoding="utf-8") for i in ids
                     if (d / "decisions" / f"{i}.md").is_file())
    blocked = [{"cluster": k[1], "title": k[2], "severity": r["severity"], "question": r["ref"]}
               for k, r in sorted(rows.items())
               if r["state"] == "awaiting-decision" and newest.get(k[1]) == k[0]
               and (r["ref"] in ids or ("/" in r["ref"] and r["ref"] in text))]
    _write_candidates(d, project, blocked)
    return d


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("kind", choices=["reconcile", "edit"])
    ap.add_argument("--ledger", type=Path, required=True)
    ap.add_argument("--order", required=True)
    ap.add_argument("--questions", type=Path, required=True)
    ap.add_argument("--hostfiles", type=Path, nargs="*", default=[])
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--reports", type=int, default=4)
    ap.add_argument("--questions-per-batch", type=int, default=6)
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args(argv)
    order = a.order.split(",")
    rows = fs.load(a.ledger)
    if a.kind == "reconcile":
        groups = reconcile_groups(rows, order, a.hostfiles, a.reports)
        print(f"{len(groups)} reconcile batches, {sum(len(f) for g in groups for _, f in g)} findings")
        if not a.dry_run:
            for g in groups:
                print(write_reconcile(a.out, g, a.questions))
        return 0
    taken_p = a.questions / "edit-launches.tsv"
    taken = {ln.split("\t")[0] for ln in taken_p.read_text().splitlines()} if taken_p.is_file() else set()
    qs = answered(read_index(a.questions / "index.tsv"), (a.questions / "answers-for-sessions.md").read_text())
    groups = edit_groups(qs, taken, a.questions_per_batch)
    print(f"{len(groups)} edit batches for {sum(len(g) for _, g in groups)} answered questions")
    if not a.dry_run:
        for p, g in groups:
            print(write_edit(a.out, p, g, a.questions, rows, order))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
