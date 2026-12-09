#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P2's figures, recomputed from the stored verdict rows (p2-preregistration.md).

    check_p2_results.py VERDICTS.json [VERDICTS.json ...]

Per mode × transcript source × condition:
- sensitivity: `real` verdicts on P;
- false accepts on I ∪ W, and on I and W apart; accepts on S;
- for rows the agent decided: latency p10/p50/p90 and mean tokens.
Rates carry 95 % Wilson intervals (check_p1_results.wilson). The gated cell
is rules-then-agent on clean large-v3 transcripts; THRESHOLDS are the
proposed values until the operator approves them in p2-preregistration.md.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from check_p1_results import quantiles, wilson  # noqa: E402

THRESHOLDS = {"sensitivity_min": 36 / 40, "false_accepts_iw_max": 2, "agent_latency_p90_max_s": 1.5}
GATED = ("rules-then-agent", "large-v3", "clean", "off")   # reasoning off is gated (ZK, q10)


def rate(rows: list[dict], sets: str) -> dict:
    sel = [r for r in rows if r["set"] in sets]
    k = sum(r["verdict"] == "real" for r in sel)
    return {"k": k, "n": len(sel), "rate": round(k / len(sel), 3) if sel else None, "ci95": wilson(k, len(sel))}


def score(rows: list[dict]) -> dict:
    out: dict = {}
    k = lambda r: (r["mode"], r["source"], r["condition"], r.get("reasoning") or "-")  # noqa: E731
    for key in sorted({k(r) for r in rows}):
        sel = [r for r in rows if k(r) == key]
        agent = [r for r in sel if r.get("by") == "agent"]
        lat = [r["latency_s"] for r in agent if r.get("latency_s") is not None]
        tok = [(r.get("prompt_tokens") or 0) + (r.get("completion_tokens") or 0) for r in agent]
        out["/".join(key)] = {
            "sensitivity_p": rate(sel, "P"), "false_accepts_iw": rate(sel, "IW"),
            "false_accepts_i": rate(sel, "I"), "false_accepts_w": rate(sel, "W"), "accepts_s": rate(sel, "S"),
            "agent_decided": len(agent), "agent_errors": sum(1 for r in agent if r.get("error")),
            "agent_latency_s": quantiles(lat), "agent_tokens_mean": round(sum(tok) / len(tok), 1) if tok else None}
    return out


def verdict(cells: dict) -> dict:
    c = cells.get("/".join(GATED))
    if c is None:
        return {"judged": False, "why": "no rules-then-agent / large-v3 / clean / reasoning-off rows"}
    checks = {
        "sensitivity": (c["sensitivity_p"]["rate"] or 0) >= THRESHOLDS["sensitivity_min"],
        "false_accepts_iw": c["false_accepts_iw"]["k"] <= THRESHOLDS["false_accepts_iw_max"],
        "agent_latency_p90": (c["agent_latency_s"].get("p90") is None
                              or c["agent_latency_s"]["p90"] <= THRESHOLDS["agent_latency_p90_max_s"]),
    }
    return {"judged": True, "cell": "/".join(GATED), "checks": checks, "viable": all(checks.values())}


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("verdicts", nargs="+", type=Path)
    a = ap.parse_args(argv)
    rows = [r for p in a.verdicts for r in json.loads(p.read_text())["rows"]]
    cells = score(rows)
    print(json.dumps({"thresholds": THRESHOLDS, "cells": cells, "verdict": verdict(cells)},
                     ensure_ascii=False, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
