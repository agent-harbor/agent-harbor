#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P1's figures, recomputed from the stored rows (preregistration.md).

    check_p1_results.py RUN.json [RUN.json ...] [--align ALIGN.json] [--cost COST.json ...] [--md OUT.md]
    check_p1_results.py RUN.json ... --align ALIGN.json --match M1     # VA-P1a (p1a-preregistration.md)

Every figure comes from the per-item rows that p1_bench.py (c1–c3) and
p1_hub.py (c4, and the forced alignment) wrote; nothing is taken from a
summary. It refuses a run whose corpus hash differs from the manifest frozen
in the pre-registration commit the run names.

Measures (preregistration.md § Measures):
- recall on P ∪ I ∪ W, per condition: an item counts when a hit falls within
  ±1.0 s of the word (from its start − 1 s to its end + 1 s, by the forced
  alignment). Without an alignment file, recall is "any hit in the item" and
  is marked provisional;
- false accepts on S: items with any hit, per condition;
- false alarms per hour on U (clean): hits over U's measured duration;
- latency: hit time − the word's end, for recalled clean positives; a
  recogniser's hit time is its segment's end plus its compute time;
- cost: from the cost records (share of one core, peak memory).
Medians come with p10 and p90; rates with 95 % Wilson intervals.

VA-P1a (p1a-preregistration.md): with --match M0..M3 the hits are not read
from the rows but recomputed from the transcripts with that text match
(p1a_match.py):
- a segment with only its final transcript is a hit at its end, and its
  latency adds its compute time, as VA-P1 scored it;
- a segment with `transcriptions` (arm R: partials, then the final, in
  order) is a hit at the finish time of the first transcription that
  matches; that time already holds the compute and any wait for the worker.
One hit per segment. Rows from arm R carry no stored hits, so they are
refused without --match. The corpus items the 2026-12-12 revision
re-rendered are also counted on their own under false_alarms_u.
"""

from __future__ import annotations

import argparse
import json
import math
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import p1a_match  # noqa: E402

MANIFEST_REL = "PoC/voice-mode/voice-apps/corpora/va-p1-manifest.json"
THRESHOLDS = {"recall_clean": 0.90, "recall_snr5": 0.80, "false_accepts_s_max": 2,
              "false_alarms_per_hour_max": 2.0, "latency_p90_max_s": 1.5, "cpu_pct_max": 25.0}
WINDOW_S = 1.0


def wilson(k: int, n: int, z: float = 1.96) -> tuple[float, float]:
    if n == 0:
        return (0.0, 0.0)
    p = k / n
    d = 1 + z * z / n
    c = (p + z * z / (2 * n)) / d
    h = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n)) / d
    return (round(max(0.0, c - h), 3), round(min(1.0, c + h), 3))


def quantiles(xs: list[float]) -> dict:
    if not xs:
        return {"n": 0}
    s = sorted(xs)
    q = lambda f: s[min(len(s) - 1, max(0, int(round(f * (len(s) - 1)))))]  # noqa: E731
    return {"n": len(s), "p10": round(q(0.1), 3), "median": round(q(0.5), 3), "p90": round(q(0.9), 3)}


def frozen_corpus_sha(prereg_commit: str) -> str:
    top = subprocess.run(["git", "-C", str(HERE), "rev-parse", "--show-toplevel"],
                         capture_output=True, text=True, check=True).stdout.strip()
    blob = subprocess.run(["git", "-C", top, "show", f"{prereg_commit}:{MANIFEST_REL}"],
                          capture_output=True, text=True, check=True).stdout
    return json.loads(blob)["corpus_sha256"]


def matched_hits(row: dict, match: str) -> list[tuple[float, float]]:
    """(hit time, time the hit is known) per segment whose transcript matches."""
    out = []
    for s in row.get("segments", []):
        ts = s.get("transcriptions")
        if ts is not None:
            first = next((t for t in ts if p1a_match.matches(match, t["text"])), None)
            if first is not None:
                out.append((first["finish"], first["finish"]))
        elif p1a_match.matches(match, s["text"]):
            out.append((s["end"], s["end"] + s["compute_s"]))
    return out


def score(rows: list[dict], align: dict | None, u_secs: float, match: str | None = None,
          revised_u: tuple[str, ...] = ()) -> dict:
    if match is None and any(r.get("hits_by") == "match" for r in rows):
        raise ValueError("rows with partial transcripts carry no stored hits: score them with --match")
    out: dict = {}
    for cand in sorted({r["candidate"] for r in rows}):
        rs = [r for r in rows if r["candidate"] == cand]
        res: dict = {"recall": {}, "false_accepts_s": {}, "provisional_recall": align is None}
        lat = []
        for cond in sorted({r["condition"] for r in rs}):
            pos = [r for r in rs if r["condition"] == cond and r["set"] in "PIW"]
            if pos:
                k = 0
                for r in pos:
                    if match is not None:
                        pairs = matched_hits(r, match)
                        hits = [h for h, _ in pairs]
                    else:
                        hits = r["hits"]
                    if align is not None and r["id"] in align:
                        ws, we = align[r["id"]]
                        ok = [h for h in hits if ws - WINDOW_S <= h <= we + WINDOW_S]
                        if ok and cond == "clean":
                            if match is not None:
                                t = [known for h, known in pairs if h in ok]
                            else:
                                t = ([s["end"] + s["compute_s"] for s in r["segments"] if s["end"] in ok]
                                     if "segments" in r else ok)
                            lat.append(min(t) - we)
                    else:
                        ok = hits
                    k += bool(ok)
                res["recall"][cond] = {"k": k, "n": len(pos), "rate": round(k / len(pos), 3), "ci95": wilson(k, len(pos))}
            s_rows = [r for r in rs if r["condition"] == cond and r["set"] == "S"]
            if s_rows:
                res["false_accepts_s"][cond] = sum(bool(row_hits(r, match)) for r in s_rows)
        u = [r for r in rs if r["condition"] == "clean" and r["set"] == "U"]
        if u:
            n_hits = sum(len(row_hits(r, match)) for r in u)
            res["false_alarms_u"] = {"hits": n_hits, "hours": round(u_secs / 3600, 3),
                                     "per_hour": round(n_hits / (u_secs / 3600), 2)}
            if revised_u:
                res["false_alarms_u"]["revised_items"] = list(revised_u)
                res["false_alarms_u"]["revised_items_hits"] = sum(
                    len(row_hits(r, match)) for r in u if r["id"] in revised_u)
        if match is not None:
            res["match"] = match
        res["latency_s"] = quantiles(lat) if align is not None else {"n": 0, "note": "needs the alignment"}
        out[cand] = res
    return out


def row_hits(row: dict, match: str | None) -> list[float]:
    return row["hits"] if match is None else [h for h, _ in matched_hits(row, match)]


def verdict(cand: str, res: dict, cost: dict | None) -> dict:
    if cand == "c4":
        return {"judged": False, "why": "C4 is the baseline (preregistration.md)"}
    checks = {
        "recall_clean": res["recall"].get("clean", {}).get("rate", 0) >= THRESHOLDS["recall_clean"],
        "recall_snr5": res["recall"].get("snr5", {}).get("rate", 0) >= THRESHOLDS["recall_snr5"],
        "false_accepts_s": res["false_accepts_s"].get("clean", 99) <= THRESHOLDS["false_accepts_s_max"],
        "false_alarms_u": res.get("false_alarms_u", {}).get("per_hour", 1e9) <= THRESHOLDS["false_alarms_per_hour_max"],
        "latency_p90": (res["latency_s"].get("p90") is not None and
                        res["latency_s"]["p90"] <= THRESHOLDS["latency_p90_max_s"]),
        "cpu": cost is not None and cost["pct_of_one_core"] <= THRESHOLDS["cpu_pct_max"],
    }
    return {"judged": True, "checks": checks, "viable": all(checks.values())}


def cost_for(cand: str, rows: list[dict], costs: list[dict]) -> dict | None:
    """The cost of the configuration the candidate's rows were made with. VA-P1a's
    arm R marks its rows `hits_by: match`; every other run is arm F, and VA-P1's
    cost records, written before there were arms, name none."""
    arms = {"R" if r.get("hits_by") == "match" else "F" for r in rows if r["candidate"] == cand}
    found = [c for c in costs if c["candidate"] == cand and {c.get("arm", "F")} == arms]
    return found[-1] if found else None


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("runs", nargs="+", type=Path)
    ap.add_argument("--align", type=Path)
    ap.add_argument("--cost", type=Path, nargs="*", default=[])
    ap.add_argument("--manifest", type=Path, default=HERE / "corpora" / "va-p1-manifest.json")
    ap.add_argument("--match", choices=sorted(p1a_match.MATCHES),
                    help="VA-P1a: recompute hits from the transcripts with this match")
    a = ap.parse_args(argv)

    manifest = json.loads(a.manifest.read_text())
    u_secs = sum(e["audio_secs"] for e in manifest["items"] if e["set"] == "U")
    rows, refusals = [], []
    for p in a.runs:
        run = json.loads(p.read_text())
        frozen = frozen_corpus_sha(run["prereg_commit"])
        if run["corpus_sha256"] != frozen:
            refusals.append(f"{p.name}: corpus {run['corpus_sha256'][:12]} is not the pre-registered {frozen[:12]}")
        rows += run["rows"]
    if refusals:
        print("\n".join(refusals))
        return 1
    align = None
    if a.align:
        align = {k: tuple(v) for k, v in json.loads(a.align.read_text())["words"].items()}
    costs = []
    for c in a.cost:
        for line in c.read_text().splitlines():
            if line.strip():
                costs.append(json.loads(line))
    revised = tuple(i for rev in manifest.get("revisions", []) for i in rev.get("ids", []))
    scored = score(rows, align, u_secs, match=a.match, revised_u=revised)
    report = {}
    for cand, res in scored.items():
        cost = cost_for(cand, rows, costs)
        report[cand] = {**res, "cost": cost, "verdict": verdict(cand, res, cost)}
    print(json.dumps({"thresholds": THRESHOLDS, "u_hours": round(u_secs / 3600, 3), "candidates": report},
                     ensure_ascii=False, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
