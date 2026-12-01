#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Turn saved review answers into candidate findings (the finder's output, before any check).

A review answer lists findings under "## Prioritized findings" as headings of the form
``### <n>. <SEVERITY> / `<document>` § <section> ... / <title>`` followed by paragraphs that start
with a bold label (``**Problem:**``, ``**Precise problem:**``, ``**Fix:**`` ...). The parser keeps
every heading it can number, takes the severity word, every backticked document name, the title
(the text after the last ``/``) and every labelled paragraph. Nothing is dropped silently: a
heading with no backticked document has ``docs == []`` and an unknown severity word is kept as
``UNKNOWN``, so the caller can count and inspect them.

Library use: ``parse_answer(text)``, ``extract_dir(root)``, ``summary``, ``write_json``. The CLI
prints the summary and writes ``<root>/findings.json``.
"""
from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

MIN_ANSWER_CHARS = 400  # the same floor as run_round.py: shorter is not an answer
SEVERITIES = ("CRITICAL", "HIGH", "MEDIUM", "LOW")
# Layout 1 and its bold variant: the number may sit inside bold markers (`### **1. HIGH /** ...`).
_HEADING = re.compile(r"^###\s+\**(\d+)\.\s+(.*)$")
# Layout 3: a bold numbered paragraph whose first line carries the severity, the document and the
# start of the body (`**1. HIGH / `doc` \u2014 Title.** Body ...`).
_BOLD_ITEM = re.compile(r"^\*\*(\d+)\.\s+((?:CRITICAL|HIGH|MEDIUM|LOW)\b.*)$")
# Layout 4: a numbered list item with the severity alone in bold (`1. **HIGH** / `doc` ...`).
_SEV_ITEM = re.compile(r"^(\d+)\.\s+\*\*((?:CRITICAL|HIGH|MEDIUM|LOW))\*\*\s*(.*)$")
_TITLE_FIRST = re.compile(r"^(?:CRITICAL|HIGH|MEDIUM|LOW)\s*[\u2014\u2013-]\s*(.*?)\s+/\s+`")
# Layout 2: a numbered list item whose bold text starts with a severity word and a slash. The
# severity word is required, so numbered steps inside a finding are not taken for findings.
_ITEM = re.compile(r"^(\d+)\.\s+\*\*((?:CRITICAL|HIGH|MEDIUM|LOW)\b.*)$")
# Layout 5: a lettered id (`### **F01 \u2014 ...`, `### F-02 \u2014 ...`); the severity may come from the
# head or from the `## **CRITICAL**` section header above it.
_ID_HEADING = re.compile(r"^###\s+\**[A-Za-z]+-?(\d+)\s*[\u2014\u2013-]\s*(.*)$")
_SEV_SECTION = re.compile(r"^#{2,3}\s+\**(CRITICAL|HIGH|MEDIUM|LOW)\**\s*$", re.I)
# Layouts 6-9: `FINDING 1 \u00b7 CRITICAL \u00b7 title`; `## **2. HIGH \u2014 title**`; dotted numbers without a
# severity (`### **1.1 Title**`, valid only inside a findings section); table rows `| **1** | docs | **title** ... |`.
_FINDING_KW = re.compile(r"^FINDING\s+(\d+)\s*[\u00b7\u2014\u2013:-]\s*(CRITICAL|HIGH|MEDIUM|LOW)\s*[\u00b7\u2014\u2013:-]\s*(.*)$", re.I)
_H2_SEV = re.compile(r"^#{2,3}\s+\**(\d+)\.\s+(CRITICAL|HIGH|MEDIUM|LOW)\b\s*[\u2014\u2013:-]\s*(.*?)\**\s*$", re.I)
_H_DOTTED = re.compile(r"^#{2,4}\s+\**\d+\.(\d+)\s+(.*?)\**\s*$")
_ROW = re.compile(r"^\|\s*\**(\d+)\**\s*\|\s*(.*?)\s*\|\s*(.*?)\s*\|")
_LETTER_ITEM = re.compile(r"^\*\*[A-Z](\d+)\s*/\*\*\s*(.*)$")  # `**H1 /** `doc` ...` under a severity header
_H_PLAIN = re.compile(r"^#{2,3}\s+\**(\d+)\.\s+(.*?)\**\s*$")  # severity may follow on the next line
_SEV_LINE = re.compile(r"^(CRITICAL|HIGH|MEDIUM|LOW)\b", re.I)
_FINDINGS_HEAD = re.compile(r"prioritized findings|^#{1,3}\s+\**\d*\.?\s*findings\b", re.I)
_SECTION_END = re.compile(r"^#{1,2}\s+\**(?:\d+\.\s+)?(external dependencies|review conclusions|final disposition|open questions|scope)", re.I)
_LABEL = re.compile(r"^\*\*([^*]+?):\*\*\s*(.*)$")


def parse_answer(text: str) -> list[dict]:
    findings: list[dict] = []
    cur: dict | None = None
    label: str | None = None
    section_sev: str | None = None
    in_findings = False
    for line in text.splitlines():
        if _FINDINGS_HEAD.search(line) and line.startswith("#"):
            in_findings = True
        elif _SECTION_END.match(line):
            in_findings, section_sev, cur, label = False, None, None, None
            continue
        sec = _SEV_SECTION.match(line)
        if sec:
            section_sev, cur, label = sec.group(1).upper(), None, None
            continue
        h = _HEADING.match(line) or _ITEM.match(line) or _BOLD_ITEM.match(line)
        if h is None and (kw := _FINDING_KW.match(line)):
            h = re.match(r"^(\d+)\s*(.*)$", f"{kw.group(1)} {kw.group(2).upper()} / {kw.group(3)}")
        if h is None and (h2 := _H2_SEV.match(line)):
            h = re.match(r"^(\d+)\s*(.*)$", f"{h2.group(1)} {h2.group(2).upper()} / {h2.group(3)}")
        if h is None and in_findings and (dt := _H_DOTTED.match(line)):
            h = re.match(r"^(\d+)\s*(.*)$", f"{dt.group(1)} UNKNOWN / {dt.group(2)}")
        if h is None and in_findings and section_sev and (row := _ROW.match(line)):
            title = re.sub(r"\*+", "", row.group(3)).strip()
            h = re.match(r"^(\d+)\s*(.*)$", f"{row.group(1)} {section_sev} / {row.group(2)} / {title}")
        if h is None and section_sev and (li := _LETTER_ITEM.match(line)):
            h = re.match(r"^(\d+)\s*(.*)$", f"{li.group(1)} {section_sev} / {li.group(2)}")
        if h is None and in_findings and (hp := _H_PLAIN.match(line)) and not _FINDINGS_HEAD.search(line):
            h = re.match(r"^(\d+)\s*(.*)$", f"{hp.group(1)} UNKNOWN / {hp.group(2)}")
        if h is None and cur is not None and cur["severity"] == "UNKNOWN" and not cur["fields"] and (sl := _SEV_LINE.match(line.strip())):
            cur["severity"] = sl.group(1).upper()
            cur["docs"] = re.findall(r"`([^`]+\.[A-Za-z0-9]+)`", line)
            continue
        if h is None and (idm := _ID_HEADING.match(line)):
            rest = idm.group(2).replace("**", "").strip()
            has_sev = re.match(r"(CRITICAL|HIGH|MEDIUM|LOW)\b", rest.upper())
            h = re.match(r"^(\d+)\s*(.*)$", f"{idm.group(1)} " + (rest if has_sev or not section_sev else f"{section_sev} / {rest}"))
        if h is None and (sv := _SEV_ITEM.match(line)):
            h = re.match(r"^(\d+)\.\s+(.*)$", f"{sv.group(1)}. {sv.group(2)} {sv.group(3)}")
        if h:
            cur = _new_finding(int(h.group(1)), h.group(2))
            findings.append(cur)
            label = None
            continue
        if line.startswith("## "):  # a new top-level section ends the findings
            cur, label = None, None
            continue
        if cur is None:
            continue
        m = _LABEL.match(line.strip())
        if m:
            label = m.group(1).strip()
            cur["fields"][label] = m.group(2).strip()
        elif label is not None and line.strip():
            cur["fields"][label] += "\n" + line.strip()
        elif line.strip():  # body text with no bold label (layouts 2 and 3 have none)
            cur["fields"]["Text"] = (cur["fields"].get("Text", "") + "\n" + line.strip()).strip()
    return findings


def _new_finding(n: int, head: str) -> dict:
    head = head.replace("**", "").strip()  # bold markers around the number, severity or title
    # The severity is the leading word; a qualifier may follow it ("HIGH \u2014 conditional ..."),
    # but "HIGHLY" is not "HIGH".
    m = re.match(r"(CRITICAL|HIGH|MEDIUM|LOW)\b", head.strip().upper())
    severity = m.group(1) if m else "UNKNOWN"
    docs = re.findall(r"`([^`]+\.[A-Za-z0-9]+)`", head)
    tf = _TITLE_FIRST.match(head)
    title = tf.group(1).strip() if tf else head.rsplit("/", 1)[-1].strip()
    return {"n": n, "severity": severity, "docs": docs, "title": title, "heading": head,
            "fields": {}}


def extract_dir(root: Path) -> dict[str, list[dict]]:
    out: dict[str, list[dict]] = {}
    for p in sorted((root / "answers").glob("*.md")):
        text = p.read_text(encoding="utf-8")
        if len(text.strip()) >= MIN_ANSWER_CHARS or re.search(r"^(###\s+|)\d+\.\s", text, re.M):
            out[p.stem] = parse_answer(text)
    return out


def summary(out: dict[str, list[dict]]) -> dict:
    s = {"clusters": len(out), "findings": sum(len(v) for v in out.values())}
    for sev in SEVERITIES + ("UNKNOWN",):
        n = sum(1 for v in out.values() for f in v if f["severity"] == sev)
        if n:
            s[sev] = n
    return s


def write_json(root: Path, out: dict[str, list[dict]]) -> Path:
    path = root / "findings.json"
    path.write_text(json.dumps(out, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    return path


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--root", type=Path, required=True)
    a = ap.parse_args(argv)
    out = extract_dir(a.root)
    write_json(a.root, out)
    print(json.dumps(summary(out)))
    empty = [c for c, v in out.items() if not v]
    if empty:
        print(f"answers with no parsed findings: {empty}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
