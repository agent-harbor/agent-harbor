#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Campaign statistics from the records the pipeline already leaves behind.

Sources (each optional; a missing one is reported, never guessed):
  * ``<root>/submission-log.tsv`` of every round root: one line per review attempt.
  * ``<root>/answers/*.md`` and ``<root>/findings.json``: what the reviews returned.
  * ``<run>/reports/hostfiles/<slug>/checks.json``: the checkers' verdicts copied back from the
    fleet hosts. The confirmation sessions wrote these with differing shapes (a list of verdict
    objects, or an object holding such a list), so `normalise_verdict` and `check_records` accept
    every shape seen so far and count what they cannot read as `unreadable`.
  * ``<run>/reports/hostfiles/<slug>/ledger-waiting.json``: findings that passed the checks but
    waited because the project's unconfirmed-issue bound was full.

Library use: `review_stats`, `check_records`, `normalise_verdict`, `summarise`. The CLI prints a
Markdown summary and writes ``<run>/campaign-stats.json``.
"""
from __future__ import annotations

import argparse
import csv
import json
from collections import Counter
from pathlib import Path


def normalise_verdict(raw: str | None) -> str:
    """Map the checkers' free wording onto holds | holds-in-part | rejected | already-fixed | unknown."""
    v = (raw or "").strip().lower()
    if v.startswith("holds in part") or v in ("corrected", "partial"):
        return "holds-in-part"
    if v.startswith("does not hold") or v in ("refuted", "rejected", "false"):
        return "rejected"
    if v.startswith("already"):
        return "already-fixed"
    if v.startswith("hold") or v in ("confirmed", "true"):
        return "holds"
    return "unknown"


def check_records(doc) -> tuple[list[dict], int]:
    """(verdict objects, count of entries that were not readable) found in one checks.json."""
    items: list = []
    if isinstance(doc, list):
        items = doc
    elif isinstance(doc, dict):
        for val in doc.values():
            if isinstance(val, list) and val and all(isinstance(x, dict) for x in val):
                items = val
                break
            if isinstance(val, dict):
                inner, _ = check_records(val)
                if inner:
                    return inner, 0
    good = [x for x in items if isinstance(x, dict)]
    return good, len(items) - len(good)


def record_verdict(rec: dict) -> str:
    for key in ("campaign_verdict", "verdict", "final_verdict", "check_verdict"):
        got = normalise_verdict(rec.get(key))
        if got != "unknown":
            return got
    return "unknown"


def review_stats(log: Path) -> dict:
    """Attempts, successes and time per round, from one submission-log.tsv."""
    if not log.is_file():
        return {"missing": str(log)}
    rows = list(csv.DictReader(log.open(encoding="utf-8"), delimiter="\t"))
    ok = [r for r in rows if r["verdict"] == "ok"]
    secs = sorted(int(r["seconds"]) for r in ok if r["seconds"].isdigit())
    return {"attempts": len(rows), "ok": len(ok), "failed": len(rows) - len(ok),
            "clusters_ok": len({r["cluster"] for r in ok}),
            "modalities": dict(Counter(r["modality"] for r in rows)),
            "median_seconds_ok": secs[len(secs) // 2] if secs else None,
            "answer_chars_ok": sum(int(r["chars"]) for r in ok if r["chars"].isdigit())}


def summarise(run: Path, r2: Path | None) -> dict:
    out: dict = {"round1": review_stats(run / "submission-log.tsv")}
    if r2:
        out["round2"] = review_stats(r2 / "submission-log.tsv")
    findings = run / "findings.json"
    if findings.is_file():
        per = json.loads(findings.read_text(encoding="utf-8"))
        sev: Counter = Counter()
        for lst in per.values():
            sev.update(f.get("severity", "?") for f in (lst if isinstance(lst, list) else lst.get("findings", [])))
        out["round1_findings"] = {"clusters": len(per), "by_severity": dict(sev)}
    verdicts: Counter = Counter()
    unreadable = 0
    by_slug: dict[str, dict] = {}
    for f in sorted((run / "reports" / "hostfiles").glob("*/checks.json")):
        recs, bad = check_records(json.loads(f.read_text(encoding="utf-8")))
        unreadable += bad
        c = Counter(record_verdict(r) for r in recs)
        by_slug[f.parent.name] = dict(c)
        verdicts.update(c)
    checked = sum(verdicts.values())
    out["checks"] = {"sessions_with_checks_json": len(by_slug), "checked": checked,
                     "verdicts": dict(verdicts), "unreadable_entries": unreadable,
                     "held_in_full_or_part": verdicts["holds"] + verdicts["holds-in-part"],
                     "precision": round((verdicts["holds"] + verdicts["holds-in-part"]) / checked, 3)
                     if checked else None, "by_session": by_slug}
    waiting = 0
    for f in (run / "reports" / "hostfiles").glob("*/ledger-waiting.json"):
        doc = json.loads(f.read_text(encoding="utf-8"))
        waiting += len(doc) if isinstance(doc, list) else len(doc.get("findings", []))
    out["ledger_waiting"] = waiting
    out["confirmation_reports_committed"] = len(list((Path(__file__).resolve().parent.parent
                                                      / "experiment").glob("confirm-report-*.md")))
    return out


def render(s: dict) -> str:
    lines = ["# Campaign statistics", ""]
    for key in ("round1", "round2"):
        if key in s:
            lines.append(f"- {key}: {json.dumps(s[key], sort_keys=True)}")
    if "round1_findings" in s:
        lines.append(f"- round-1 findings: {json.dumps(s['round1_findings'], sort_keys=True)}")
    c = s["checks"]
    lines += [f"- checked findings with a readable checks.json: {c['checked']} in "
              f"{c['sessions_with_checks_json']} session(s); verdicts {c['verdicts']}; "
              f"precision {c['precision']}; unreadable entries {c['unreadable_entries']}",
              f"- findings waiting in ledgers (bound full): {s['ledger_waiting']}",
              f"- confirmation reports committed: {s['confirmation_reports_committed']}"]
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--run", type=Path, required=True, help="round-1 run root")
    ap.add_argument("--round2", type=Path, help="round-2 run root")
    a = ap.parse_args(argv)
    s = summarise(a.run, a.round2)
    (a.run / "campaign-stats.json").write_text(json.dumps(s, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    print(render(s))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
