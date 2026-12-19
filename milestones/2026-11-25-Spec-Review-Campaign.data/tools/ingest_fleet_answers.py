#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Write the operator's fleet-ask answers back into the campaign's question files.

``submit_open_questions.py`` queued each open `Q-NNN` as a fleet-ask question and recorded the pair in
``questions/fleet-ask-map.tsv``. When the operator answers one in the Questions UI, this tool records the answer where
the pipeline reads it: the question file's `## Answer` section holds what was chosen and written, in the operator's
words, and ``index.tsv`` marks the question `answered` with the date. The pipeline then launches the spec-edit session
for it, as for every answered question.

It records what was said and nothing more: no option is picked for the operator, an answer with no choice and no
comment is left alone and reported (the first held-at-bound answer arrived empty, 2026-12-17), and a question already
answered in the file is never overwritten.

    ingest_fleet_answers.py --questions DIR [--answers-dir DIR] [--dry-run]
"""
from __future__ import annotations

import argparse
import csv
import json
import re
import sys
from pathlib import Path

DEFAULT_ANSWERS = Path.home() / ".local/state/fleet-questions/answers"


def chosen(answer: dict) -> list[str]:
    """What the operator chose or typed, from the several shapes the Questions UI records."""
    resp = answer.get("response")
    if isinstance(resp, str):
        return [resp.strip()] if resp.strip() else []
    if not isinstance(resp, dict):
        return []
    out: list[str] = []
    for key in ("answer", "text", "value"):
        v = resp.get(key)
        if isinstance(v, str) and v.strip():
            out.append(v.strip())
    for key in ("selectedOptions", "selected", "options"):
        v = resp.get(key)
        if isinstance(v, list):
            out += [str(x).strip() for x in v if str(x).strip()]
        elif isinstance(v, str) and v.strip():
            out.append(v.strip())
    return out


def comment_of(answer: dict) -> str:
    top = answer.get("comment")
    if isinstance(top, str) and top.strip():
        return top.strip()
    resp = answer.get("response")
    if isinstance(resp, dict) and isinstance(resp.get("comment"), str):
        return resp["comment"].strip()
    return ""


def render(qid: str, fid: str, answer: dict) -> str:
    date = (answer.get("answered_at") or "")[:10]
    picks = chosen(answer)
    comment = comment_of(answer)
    lines = [f"Operator, {date} (answered in the Questions UI, fleet-ask {fid}), in their words:", ""]
    if picks:
        lines += [f'> Chosen: {"; ".join(picks)}', ""]
    if comment:
        lines += ["> " + ln if ln else ">" for ln in ("Comment: " + comment).splitlines()] + [""]
    if picks:
        lines += [f"Decision: {'; '.join(picks)} (as listed in this file's options).", ""]
    else:
        lines += ["Decision: the operator's comment above; no listed option was chosen.", ""]
    return "\n".join(lines)


def write_answer(qfile: Path, body: str) -> bool:
    """Fill the empty `## Answer` section; refuse to overwrite one that already has text."""
    text = qfile.read_text(encoding="utf-8")
    m = re.search(r"^## Answer[ \t]*\n(.*?)(?=^## |\Z)", text, re.M | re.S)
    if not m:
        text = text.rstrip("\n") + "\n\n## Answer\n\n" + body + "\n"
    elif m.group(1).strip():
        return False
    else:
        text = text[: m.start(1)] + "\n" + body + "\n" + text[m.end(1):]
    qfile.write_text(text, encoding="utf-8")
    return True


def mark_answered(index: Path, qid: str, date: str) -> None:
    rows = list(csv.reader(index.open(encoding="utf-8"), delimiter="\t"))
    head = rows[0]
    s, a = head.index("status"), head.index("answered")
    for r in rows[1:]:
        if r and r[0] == qid:
            r[s], r[a] = "answered", date
    with index.open("w", encoding="utf-8", newline="") as f:
        csv.writer(f, delimiter="\t", lineterminator="\n").writerows(rows)


def ingest(qdir: Path, answers_dir: Path, dry_run: bool = False) -> dict[str, list[str]]:
    report: dict[str, list[str]] = {"written": [], "empty": [], "pending": [], "kept": []}
    mapfile = qdir / "fleet-ask-map.tsv"
    if not mapfile.is_file():
        return report
    for line in mapfile.read_text().splitlines():
        if "\t" not in line:
            continue  # blank, or a line the submitter is still writing
        qid, fid = line.split("\t")[:2]
        afile = answers_dir / f"{fid}.json"
        if not afile.is_file():
            report["pending"].append(qid)
            continue
        answer = json.loads(afile.read_text(encoding="utf-8"))
        if not chosen(answer) and not comment_of(answer):
            report["empty"].append(qid)
            continue
        if dry_run:
            report["written"].append(qid)
            continue
        if write_answer(qdir / f"{qid}.md", render(qid, fid, answer)):
            mark_answered(qdir / "index.tsv", qid, (answer.get("answered_at") or "")[:10])
            report["written"].append(qid)
        else:
            report["kept"].append(qid)
    return report


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--questions", type=Path, required=True)
    ap.add_argument("--answers-dir", type=Path, default=DEFAULT_ANSWERS)
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args(argv)
    r = ingest(a.questions, a.answers_dir, a.dry_run)
    print(f"written {len(r['written'])}, pending {len(r['pending'])}, empty {len(r['empty'])}, "
          f"already answered in the file {len(r['kept'])}")
    for q in r["empty"]:
        print(f"EMPTY answer (not recorded): {q}")
    for q in r["written"]:
        print(f"recorded {q}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
