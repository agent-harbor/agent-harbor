#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Submit the campaign's open questions to the operator through `fleet-ask quick`.

The broker's questions live in ``questions/Q-NNN.md`` and ``questions/index.tsv``. The operator asked (2026-12-17) to
answer them in the new Questions UI, so every question whose index status is `open` becomes one `fleet-ask quick`
page: the question as the title and prompt, the situation as the story, the options the file already lists, and the
file itself attached as the evidence. ``fleet-ask-map.tsv`` records which fleet-ask id belongs to which `Q-NNN`, so
a re-run skips what was already submitted and an answer can be written back to its file.

    submit_open_questions.py --questions DIR [--limit N] [--only Q-001,Q-002] [--dry-run]
"""
from __future__ import annotations

import argparse
import csv
import re
import subprocess
import sys
from pathlib import Path

MAX_OPTIONS = 8
STORY_LIMIT = 1100
LABEL_LIMIT = 90
IMPLICATION_LIMIT = 420


def section(text: str, heading: str) -> str:
    """The body of the first `## heading...` section, up to the next `## ` heading."""
    m = re.search(rf"^## {re.escape(heading)}[^\n]*\n(.*?)(?=^## |\Z)", text, re.M | re.S)
    return m.group(1).strip() if m else ""


def clip(text: str, limit: int) -> str:
    text = re.sub(r"\s+", " ", text).strip()
    return text if len(text) <= limit else text[: limit - 1].rstrip() + "…"


_HEAD = re.compile(r"^\s*(?:#{1,4}\s*)?(?:[-*]\s*)?\**Options\b[^\n:]*[.:]?\**:?\s*$", re.I)
_ITEM = re.compile(r"^\s*(?:[-*]\s+)?(?:\d+|[A-Za-z])[.)]\s+(.*)$|^\s*[-*]\s+(\*\*.+)$")
_STOP = re.compile(r"^\s*(?:\*\*(?!\s)[^*]*(?:Recommend|Drafted|Quoted|Blocks|Text|Question)|#{1,4}\s|```)", re.I)


def split_item(item: str) -> tuple[str, str]:
    """(label, implications) of one option item: the leading bold phrase if there is one, else the first sentence."""
    item = item.strip()
    bold = re.match(r"\*\*(.+?)\*\*\s*(.*)$", item, re.S)
    if bold:
        label, rest = bold.group(1), bold.group(2)
    else:
        sent = re.match(r"(.*?[.:;])(?:\s+(.*))?$", item, re.S)
        label, rest = (sent.group(1), sent.group(2) or "") if sent else (item, "")
    label = re.sub(r"^[A-Za-z0-9][.)]\s+", "", label.strip()).rstrip(".:;")
    rest = re.sub(r"^[\s,;:.\-\u2014]+", "", rest.replace("**", ""))
    return clip(label.replace("**", ""), LABEL_LIMIT), clip(rest, IMPLICATION_LIMIT)


def parse_options(text: str) -> list[tuple[str, str]]:
    """The options a question file lists, as (label, implications) pairs; empty when it lists fewer than one.

    An `Options` heading, a `**Options.**` line or a `- Options:` bullet starts the list; numbered or lettered items
    (or `- **A. ...**` bullets) follow, each continuing over its indented lines, until a recommendation, a drafted
    wording, a heading or a fence closes it.
    """
    inline = re.search(r"\*\*Options\.?\*\*\s*((?:\*\*[A-Z][.)]\*\*.*?)(?=\n\s*\n|\*\*Recommend|\*\*Drafted|\Z))", text, re.S)
    if inline:
        parts = re.split(r"\*\*([A-Z])[.)]\*\*\s*", inline.group(1))
        got = [split_item(parts[k + 1]) for k in range(1, len(parts) - 1, 2)][:MAX_OPTIONS]
        if len(got) >= 2:
            return got
    lines = text.splitlines()
    for at, line in enumerate(lines):
        if not _HEAD.match(line) and not re.match(r"^\s*-\s*Options:\s*$", line):
            continue
        items: list[list[str]] = []
        for nxt in lines[at + 1:]:
            if not nxt.strip():
                if items and items[-1] and items[-1][-1] != "":
                    items[-1].append("")
                continue
            if _STOP.match(nxt) and not _ITEM.match(nxt):
                break
            m = _ITEM.match(nxt)
            if m:
                items.append([(m.group(1) or m.group(2) or "").strip()])
            elif items:
                items[-1].append(nxt.strip())
            else:
                break
        out = [split_item(" ".join(x for x in it if x)) for it in items[:MAX_OPTIONS]]
        out = [o for o in out if o[0]]
        if out:
            return out
    return []


def build(qid: str, text: str) -> dict:
    h1 =re.search(r"^# (Q-\S+)\s*(.*)$", text, re.M)
    title = clip(h1.group(2) if h1 else qid, 110)
    question = section(text, "Question") or title
    if "?" not in question or question.lstrip().startswith("**Blocks"):
        question = title if title.endswith("?") else f"{title}?"
    situation = section(text, "Situation") or ""
    where = section(text, "Where it comes from")
    body = re.search(r"\*\*Text\.\*\*\s*(.+?)(?=\n\s*\n\*\*|\Z)", text, re.S)
    if body and where.lstrip().startswith("Inbox entry"):
        where = body.group(1)
    rec = ""
    rm = re.search(r"^- Recommendation:\s*(.+)$", text, re.M) or re.search(r"^## Recommendation[^\n]*\n+(.+)", text, re.M)
    if rm and "(none recorded)" not in rm.group(1):
        rec = clip(rm.group(1), 320)
    parts = [f"Campaign question `{qid}`."]
    context = situation or where
    if context:
        parts.append(clip(context, STORY_LIMIT - 400))
    if rec:
        parts.append(f"The session's recommendation: {rec}")
    parts.append("The full question, its evidence and sources are attached.")
    return {"title": f"{qid}: {title}"[:140], "story": "\n\n".join(parts)[:STORY_LIMIT + 400],
            "prompt": clip(question, 500), "options": parse_options(text)}


def command(q: dict, qfile: str) -> list[str]:
    cmd = ["fleet-ask", "quick", "--manager", "spec-review", "--audience", "operator", "--title", q["title"],
           "--story", q["story"], "--prompt", q["prompt"], "--attach", qfile]
    if len(q["options"]) >= 2:
        for label, imp in q["options"]:
            cmd += ["--option", f"{label} -- {imp}" if imp else label]
    elif q["options"]:
        cmd[cmd.index("--prompt") + 1] += f" Proposed: {q['options'][0][0]}."
        cmd.append("--confirm")
    else:
        cmd.append("--text")
    return cmd


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--questions", type=Path, required=True)
    ap.add_argument("--limit", type=int, default=0)
    ap.add_argument("--only", default="")
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args(argv)
    qdir = a.questions
    rows = list(csv.DictReader((qdir / "index.tsv").open(encoding="utf-8"), delimiter="\t"))
    open_ids = [r["id"] for r in rows if r["status"] == "open"]
    if a.only:
        wanted = set(a.only.split(","))
        open_ids = [i for i in open_ids if i in wanted]
    mapfile = qdir / "fleet-ask-map.tsv"
    done = {}
    if mapfile.exists():
        done = dict(line.split("\t")[:2] for line in mapfile.read_text().splitlines() if line.strip())
    todo = [i for i in open_ids if i not in done]
    if a.limit:
        todo = todo[: a.limit]
    print(f"{len(open_ids)} open, {len(done)} already submitted, {len(todo)} to submit", flush=True)
    failed = 0
    for qid in todo:
        q = build(qid, (qdir / f"{qid}.md").read_text(encoding="utf-8"))
        cmd = command(q, f"{qid}.md")
        if a.dry_run:
            print(qid, "|", q["title"], "|", len(q["options"]), "options")
            continue
        r = subprocess.run(cmd, cwd=qdir, capture_output=True, text=True, timeout=180)
        m = re.search(r"QUEUED (q-\S+)", r.stdout)
        if r.returncode != 0 or not m:
            failed += 1
            print(f"FAILED {qid}: {(r.stderr or r.stdout).strip()[:200]}", flush=True)
            continue
        with mapfile.open("a", encoding="utf-8") as f:
            f.write(f"{qid}\t{m.group(1)}\n")
        print(f"{qid} -> {m.group(1)} ({len(q['options'])} options)", flush=True)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
