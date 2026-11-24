#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Assemble VUC-C9's export from its parts, and list Part B's flags for the hand check.

    python3 c9_export.py flags --part-a <run-3 export.json> --part-b <judged sessions.json>
    python3 c9_export.py build --part-a ... --part-b ... --handcheck <hand.json> \\
        --commit-a <sha> --commit-b <sha> --export results/2026-11-24-c9-run3

`flags` prints every flag that needs a hand verdict (c9_delegation.md,
"Flags") and every reply, so the person running the track can write the
hand-check file: {"handcheck": {flag id: {"verdict", "note"}}, "hand_claims":
[{"question_id", "part", "text", "verdict", "note"}], "behaviour_handcheck":
{question id: {"agree", "note"}}}. `build` embeds Part A, Part B and the hand
check, computes the summary with check_c9_results.summarize(), writes
<export>.json and <export>.md, and runs the checker on them. Standard library
only.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import check_c9_results as c9  # noqa: E402
import check_coverage as cc  # noqa: E402


def flags_main(args) -> int:
    part_b = json.loads(args.part_b.read_text())
    for rec in part_b["sessions"]:
        print(f"=== {rec['question_id']} {rec['situation']} {rec['case']}: {rec['question']}")
        for p in ("r1", "r2"):
            if p not in rec:
                continue
            print(f"  {p}: {rec[p]['transcript']!r}")
            for i, c in enumerate(rec[p].get("claims", [])):
                print(f"     claim{i} [{c['verdict']}] {c['text']}  ({c.get('reason', '')})")
            for f in c9.flags_of(rec, p):
                print(f"     FLAG {f['id']} ({f['kind']}): {f['text']}")
    return 0


def build_main(args) -> int:
    part_a = json.loads(args.part_a.read_text())
    part_b = json.loads(args.part_b.read_text())
    hand = json.loads(args.handcheck.read_text())
    part_b.update(handcheck=hand.get("handcheck", {}), hand_claims=hand.get("hand_claims", []),
                  behaviour_handcheck=hand.get("behaviour_handcheck", {}))
    run2, run2_sha = c9.load_run2()
    situations = cc.load_situations()
    prereg = json.loads(c9.PART_B_FILES["c9_delegation_json"].read_text())
    export = {
        "schema": c9.SCHEMA,
        "meta": {"date": args.date, "export_name": args.export.name + ".json",
                 "prereg_commits": {"part_a": args.commit_a, "part_b": args.commit_b},
                 "run2_export": {"name": c9.RUN2_EXPORT.name, "sha256": run2_sha},
                 "built": dt.datetime.now().astimezone().isoformat(timespec="seconds")},
        "part_a": part_a,
        "part_b": part_b,
    }
    export["summary"] = c9.summarize(export, situations, run2, prereg)
    view = dict(export, _run2_per_situation=cc.summarize(run2, situations)["per_situation"])
    args.export.parent.mkdir(parents=True, exist_ok=True)
    args.export.with_suffix(".json").write_text(json.dumps(export, indent=1, ensure_ascii=False) + "\n")
    args.export.with_suffix(".md").write_text(c9.markdown(view))
    return c9.main([str(args.export.with_suffix(".json"))])


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="cmd", required=True)
    f = sub.add_parser("flags")
    f.add_argument("--part-a", required=True, type=Path)
    f.add_argument("--part-b", required=True, type=Path)
    b = sub.add_parser("build")
    for name in ("--part-a", "--part-b", "--handcheck", "--export"):
        b.add_argument(name, required=True, type=Path)
    b.add_argument("--commit-a", required=True)
    b.add_argument("--commit-b", required=True)
    b.add_argument("--date", default=dt.date.today().isoformat())
    args = parser.parse_args(argv)
    return flags_main(args) if args.cmd == "flags" else build_main(args)


if __name__ == "__main__":
    sys.exit(main())
