#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-I4's measurement: anchoring accuracy of each baseline signal on its
own, then of the spec's combination with today's weights, on the
pre-registered corpus (i4_corpus.py).

    python3 i4_measure.py --prereg-commit <sha> [--date 2026-11-25] [--host m4]

writes ../results/<date>-<host>-i4.json and .md. The definitions it follows
are the manifest's `prereg` (i4_corpus.PREREG); the measurement is a pure,
deterministic function of the corpus, so the checker recomputes it.

How an item is anchored:
1. Its session's trace is replayed by the E1 harness (gaze/replay.py) with
   eye tracking disabled, as a user without gaze hardware has it, so the
   records are the baseline signals' with gaze/quality.py's quality: the
   class default hit rate (selection 0.7, cursor 0.5, viewport 0.2) times
   the dwell factor.
2. The item's moment is [start - lead_ms, end].
3. Per signal: that signal's record with the highest overlap x quality.
4. Combined, three readings of the spec (they disagree; README "Spec gaps"):
   `object_score` (primary: Eye-Tracking.md Consumers 3's "best-scoring
   object", the sum of overlap x quality over each object's records),
   `record_score` (gaze/pairing.py's record_for_moment over all records) and
   `preference_order` (Voice-Dictation-Intents.md: selection, then cursor,
   then viewport).
5. Correct when the anchor's ref is the item's target; the anchor is
   applied at quality >= min_anchor_quality and otherwise offered.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import platform
import sys
from collections.abc import Iterable, Sequence
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
GAZE_DIR = HERE.parent.parent / "gaze"
RESULTS_DIR = HERE.parent / "results"
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(GAZE_DIR))

import i4_corpus as corpus  # noqa: E402
from gaze_record import BASELINE_SOURCES, FixtureResolver, GazeRecord  # noqa: E402
from pairing import record_for_moment  # noqa: E402
from quality import CLASS_DEFAULT_HIT_RATE  # noqa: E402
from replay import replay  # noqa: E402
from sources import EyeTrackingConfig  # noqa: E402

EXPORT_SCHEMA = "voice-poc.vuc-i4.export.v1"
Z95 = 1.959964
SIGNALS = ("selection", "cursor", "viewport")
COMBINATIONS = ("object_score", "record_score", "preference_order")
METHODS = SIGNALS + COMBINATIONS
GAZE_MODULES = ("gaze_record.py", "quality.py", "replay.py", "pairing.py", "sources.py")


def wilson(k: int, n: int, z: float = Z95) -> tuple[float, float]:
    """The Wilson score interval for k successes of n
    (https://en.wikipedia.org/wiki/Binomial_proportion_confidence_interval#Wilson_score_interval)."""
    if n <= 0 or not 0 <= k <= n:
        raise ValueError(f"need 0 <= k <= n and n > 0, got {k}/{n}")
    p = k / n
    denom = 1 + z * z / n
    centre = (p + z * z / (2 * n)) / denom
    half = z / denom * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n))
    return round(max(0.0, centre - half), 4), round(min(1.0, centre + half), 4)


def _overlap(r: GazeRecord, lo: int, hi: int) -> int:
    return max(0, min(r.end_ms, hi) - max(r.start_ms, lo))


def anchor_per_signal(records: Iterable[GazeRecord], signal: str, lo: int, hi: int) -> GazeRecord | None:
    """The signal's record of the moment [lo, hi] (overlap x quality; E1's tie rule)."""
    return record_for_moment([r for r in records if r.source == signal], lo, hi, 0)


def anchor_object_score(records: Sequence[GazeRecord], lo: int, hi: int) -> tuple[str, float] | None:
    """The best-scoring object: sum of overlap x quality per object; ties to the
    smaller ref. Returns (ref, the highest quality among its records)."""
    score: dict[str, float] = {}
    best_q: dict[str, float] = {}
    for r in records:
        ov = _overlap(r, lo, hi)
        if ov <= 0:
            continue
        score[r.ref] = score.get(r.ref, 0.0) + ov * r.quality
        best_q[r.ref] = max(best_q.get(r.ref, 0.0), r.quality)
    if not score:
        return None
    ref = min(score, key=lambda k: (-round(score[k], 6), k))
    return ref, best_q[ref]


def anchor_preference(records: Sequence[GazeRecord], lo: int, hi: int) -> GazeRecord | None:
    for signal in SIGNALS:
        rec = anchor_per_signal(records, signal, lo, hi)
        if rec is not None:
            return rec
    return None


def _cell(ref: str | None, quality: float | None, target: str, cfg: EyeTrackingConfig) -> dict[str, Any]:
    if ref is None:
        return {"ref": None, "quality": None, "correct": False, "decision": "no_anchor"}
    return {
        "ref": ref,
        "quality": quality,
        "correct": ref == target,
        "decision": "apply" if quality is not None and quality >= cfg.min_anchor_quality else "offer_choice",
    }


def load_inputs() -> tuple[dict, bytes, dict, dict]:
    """(manifest, manifest bytes, page, corpus), refusing a corpus that is not the generator's."""
    mbytes = corpus.MANIFEST.read_bytes()
    manifest = json.loads(mbytes)
    page_b, corpus_b = corpus.PAGE_PATH.read_bytes(), corpus.CORPUS_PATH.read_bytes()
    problems = corpus.manifest_problems(manifest, page_b, corpus_b, (HERE / "i4_corpus.py").read_bytes())
    if problems:
        raise ValueError("the corpus is not the pre-registered one: " + "; ".join(problems))
    return manifest, mbytes, json.loads(page_b), json.loads(corpus_b)


def item_rows(manifest: dict, page: dict, corpus_data: dict) -> list[dict[str, Any]]:
    pre = manifest["prereg"]
    if {k: CLASS_DEFAULT_HIT_RATE[k] for k in SIGNALS} != pre["weights"]:
        raise ValueError(f"gaze/quality.py's weights {dict(CLASS_DEFAULT_HIT_RATE)} are not the registered {pre['weights']}")
    cfg = EyeTrackingConfig(enabled=False, lead_ms=pre["lead_ms"], min_anchor_quality=pre["min_anchor_quality"])
    resolver = FixtureResolver.from_json(page)
    rows = []
    for s in corpus_data["sessions"]:
        result = replay(s["trace"], resolver, cfg)
        if any(seg.source is not None for seg in result.segments):
            raise ValueError(f"session {s['session']}: a gaze source was used; the traces are baseline only")
        records = [r for r in result.records if r.source in BASELINE_SOURCES]
        for it in s["items"]:
            lo, hi = it["start_ms"] - cfg.lead_ms, it["end_ms"]
            target = it["target_ref"]
            row: dict[str, Any] = {"id": it["id"], "target_ref": target, "behaviour": it["behaviour"]}
            for signal in SIGNALS:
                rec = anchor_per_signal(records, signal, lo, hi)
                row[signal] = _cell(rec.ref if rec else None, rec.quality if rec else None, target, cfg)
            obj = anchor_object_score(records, lo, hi)
            row["object_score"] = _cell(obj[0] if obj else None, obj[1] if obj else None, target, cfg)
            rec = record_for_moment(records, lo, hi, 0)
            row["record_score"] = _cell(rec.ref if rec else None, rec.quality if rec else None, target, cfg)
            rec = anchor_preference(records, lo, hi)
            row["preference_order"] = _cell(rec.ref if rec else None, rec.quality if rec else None, target, cfg)
            rows.append(row)
    return rows


def summarise(rows: Sequence[dict[str, Any]], method: str) -> dict[str, Any]:
    n = len(rows)
    cells = [r[method] for r in rows]
    k = sum(c["correct"] for c in cells)
    applied = [c for c in cells if c["decision"] == "apply"]
    offered = [c for c in cells if c["decision"] == "offer_choice"]
    lo, hi = wilson(k, n)
    anchored = sum(c["ref"] is not None for c in cells)
    return {
        "correct": k,
        "items": n,
        "accuracy": round(k / n, 4),
        "ci95": [lo, hi],
        "anchored": anchored,
        # Derived from the registered counts, not a registered headline: the
        # share of anchored items that are right, which is what a record's
        # quality means (P(the record's object is the one looked at)).
        "precision_when_anchored": round(k / anchored, 4) if anchored else None,
        "precision_ci95": list(wilson(k, anchored)) if anchored else None,
        "applied": len(applied),
        "applied_correct": sum(c["correct"] for c in applied),
        "offered": len(offered),
        "offered_correct": sum(c["correct"] for c in offered),
    }


def breakdown(rows: Sequence[dict[str, Any]]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for dim in ("pointer", "selection"):
        groups: dict[str, list[dict]] = {}
        for r in rows:
            groups.setdefault(r["behaviour"][dim], []).append(r)
        out[dim] = {
            g: {"items": len(rs), **{m: sum(r[m]["correct"] for r in rs) for m in METHODS}} for g, rs in sorted(groups.items())
        }
    return out


def gaze_module_hashes() -> dict[str, str]:
    return {m: hashlib.sha256((GAZE_DIR / m).read_bytes()).hexdigest() for m in GAZE_MODULES}


def build_export(manifest: dict, manifest_sha: str, page: dict, corpus_data: dict, meta: dict) -> dict[str, Any]:
    rows = item_rows(manifest, page, corpus_data)
    return {
        "schema": EXPORT_SCHEMA,
        "milestone": "VUC-I4",
        "test_name": "vuc_i4_baseline_anchoring_accuracy",
        "manifest": {"path": "corpus/i4-manifest.json", "sha256": manifest_sha},
        "prereg": manifest["prereg"],
        "generator_params": manifest["generator"]["params"],
        "gaze_modules_sha256": gaze_module_hashes(),
        "meta": meta,
        "summary": {m: summarise(rows, m) for m in METHODS},
        "breakdown": breakdown(rows),
        "items": rows,
    }


def pct(x: float) -> str:
    return f"{100 * x:.1f} %"


def summary_line(method: str, s: dict[str, Any]) -> str:
    """The line the markdown states for a method; the checker looks for it."""
    return f"`{method}`: {s['correct']}/{s['items']} = {pct(s['accuracy'])} (95 % CI {pct(s['ci95'][0])} to {pct(s['ci95'][1])})"


def render_md(export: dict[str, Any]) -> str:
    m, s, pre, gp = export["meta"], export["summary"], export["prereg"], export["generator_params"]
    lines = [
        f"# VUC-I4: anchoring without gaze, {m['date']} on {m['host']}",
        "",
        "<!-- cspell:words Wilson prereg -->",
        "",
        "`vuc_i4_baseline_anchoring_accuracy` (milestones/2026-11-21-Voice-Use-Cases.milestones.org, VUC-I4).",
        "No pass/fail threshold: each figure is reported with its 95 % CI (approved 2026-11-25 by Zahary Karadjov).",
        "These figures do not change Eye-Tracking.md; they replace its guessed defaults only by VUC-F1's approved rule.",
        "",
        "## Run",
        "",
        f"- Pre-registration commit: `{m['prereg_commit']}`; manifest sha256 `{export['manifest']['sha256']}`.",
        f"- Host: {m['host']}, 1/5/15-minute load {m['loadavg']} at the start; Python {m['python']}. A deterministic",
        "  computation (no GPU server, no camera, no audio, no browser); the load does not affect the figures.",
        f"- Command: `{m['command']}`.",
        f"- Items: {s['selection']['items']} feedback items in {gp['sessions']} synthetic sessions on a 40-line viewport;",
        f"  today's weights {pre['weights']}, lead {pre['lead_ms']} ms, min_anchor_quality {pre['min_anchor_quality']}.",
        "",
        "## Accuracy",
        "",
        "Each baseline signal on its own:",
        "",
    ]
    for sig in SIGNALS:
        lines.append(f"- {summary_line(sig, s[sig])}; anchored {s[sig]['anchored']}")
    lines += [
        "",
        "When the signal names an object at all, how often it is the right one (derived from the counts above,",
        "not a pre-registered headline; it is what Eye-Tracking.md's `quality` means, P(the record's object is the",
        "one looked at), so it is the figure to set beside today's weights):",
        "",
        "| Signal | Today's weight | Right when anchored | 95 % CI |",
        "| ------ | -------------: | ------------------: | ------: |",
    ]
    for sig in SIGNALS:
        x = s[sig]
        p, ci = x["precision_when_anchored"], x["precision_ci95"]
        lines.append(
            f"| `{sig}` | {pre['weights'][sig]} | {x['correct']}/{x['anchored']} = {pct(p)} | {pct(ci[0])} to {pct(ci[1])} |"
            if p is not None
            else f"| `{sig}` | {pre['weights'][sig]} | never anchored | - |"
        )
    lines += ["", "The spec's combination, with today's weights (`object_score` is the primary reading):", ""]
    for c in COMBINATIONS:
        lines.append(f"- {summary_line(c, s[c])}")
    lines += [
        "",
        "Applied (quality at least min_anchor_quality) and offered as a choice:",
        "",
        "| Method | Applied | Correct of applied | Offered | Correct of offered | No anchor |",
        "| ------ | ------: | -----------------: | ------: | -----------------: | --------: |",
    ]
    for meth in METHODS:
        x = s[meth]
        lines.append(
            f"| `{meth}` | {x['applied']} | {x['applied_correct']} | {x['offered']} | {x['offered_correct']} | {x['items'] - x['anchored']} |"
        )
    lines += ["", "## By behaviour (correct items; re-weight these to change the behaviour model)", ""]
    for dim, groups in export["breakdown"].items():
        lines += [f"| {dim} | items | " + " | ".join(f"`{x}`" for x in METHODS) + " |", "| --- | ---: |" + " ---: |" * len(METHODS)]
        for g, row in groups.items():
            lines.append(f"| {g} | {row['items']} | " + " | ".join(str(row[x]) for x in METHODS) + " |")
        lines.append("")
    lines += [
        "## What these figures are",
        "",
        "- The traces are synthetic: `i4_corpus.py` generates them from a stated behaviour model (pointer on the",
        f"  target {gp['p_point']}, away {gp['p_away']}, parked otherwise; selects the target {gp['p_select']}, clears {gp['p_clear']},",
        "  keeps an earlier selection otherwise; see its header). The accuracies describe the anchoring rule under",
        "  that model, not users; the breakdown above shows how each behaviour contributes.",
        "- Items in one session share the page state (a kept selection, a parked pointer), so they are not",
        "  independent, and the Wilson intervals, which assume they are, are narrower than they should be.",
        "- The page is a DOM-free geometric fixture (one scrolling column, no sidebar, no nested objects);",
        "  README.md says why.",
        "",
    ]
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--prereg-commit", required=True, help="the commit that holds the pre-registered manifest")
    ap.add_argument("--date", required=True, help="the run date, YYYY-MM-DD (the export's file name)")
    ap.add_argument("--host", default="m4")
    ap.add_argument("--out-dir", type=Path, default=RESULTS_DIR)
    args = ap.parse_args(argv)
    try:
        manifest, mbytes, page, corpus_data = load_inputs()
    except (OSError, ValueError) as e:
        print(f"i4_measure: {e}", file=sys.stderr)
        return 2
    meta = {
        "date": args.date,
        "host": args.host,
        "prereg_commit": args.prereg_commit,
        "loadavg": [round(x, 2) for x in os.getloadavg()],
        "python": platform.python_version(),
        "command": f"python3 i4_measure.py --prereg-commit {args.prereg_commit} --date {args.date} --host {args.host}",
    }
    export = build_export(manifest, hashlib.sha256(mbytes).hexdigest(), page, corpus_data, meta)
    args.out_dir.mkdir(parents=True, exist_ok=True)
    stem = args.out_dir / f"{args.date}-{args.host}-i4"
    Path(f"{stem}.json").write_text(json.dumps(export, indent=1, sort_keys=True) + "\n")
    Path(f"{stem}.md").write_text(render_md(export))
    for meth in METHODS:
        print(summary_line(meth, export["summary"][meth]))
    print(f"wrote {stem}.json and .md")
    return 0


if __name__ == "__main__":
    sys.exit(main())
