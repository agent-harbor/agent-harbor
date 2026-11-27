#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Assemble the VUC-C9 nudging study's export, and list what the hand check must decide.

    python3 c9n_export.py flags --sessions <work>/Q0-1-judged.json
    python3 c9n_export.py build --work <work> --handcheck <hand.json> --commit <prereg sha> \\
        --export results/2026-11-24-c9-nudging [--deploy-note <talker start>=<text> ...]

`flags` prints, for one judged run, every reply with its claims, every flag
that needs a hand verdict (check_c9_results.flags_of), every sentence the
gate dropped with its judged claims, and, for N3, every reply to mark
natural or stilted. The hand-check file holds, per run name ("Q0-1",
"M14-2"): {"handcheck": {flag id: {"verdict", "note"}}, "hand_claims": [...],
"behaviour_handcheck": {question id: {"agree", "note"}}, "dropped_handcheck":
{"<qid>/<part>/drop<i>": {"verdict", "note"}}, "n3_style": {"<qid>/<part>":
{"style", "note"}}}.

`build` reads every pre-registered run present as <work>/<run>-judged.json,
in the pre-registered order, embeds the hand check, computes the summary
with check_c9_nudging.summarize(), keeps each long text once
(check_c9_nudging.compact()), writes <export>.json and <export>.md and runs
the checker. A `--deploy-note` is kept in the export's meta, by the
talker's start time (its /health `started`), and printed with that deploy:
what /health does not show about it, such as a container setting. Standard
library only.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import check_c9_nudging as chk  # noqa: E402
import check_c9_results as c9  # noqa: E402

HAND_KEYS = ("handcheck", "hand_claims", "behaviour_handcheck", "dropped_handcheck", "n3_style")


def flags_main(args) -> int:
    data = json.loads(args.sessions.read_text())
    n3 = data["sessions"] and "prompt_extra" in data["sessions"][0]
    for rec in data["sessions"]:
        print(f"=== {rec['question_id']} {rec['situation']} {rec['case']}: {rec['question']}")
        for p in chk.reply_parts(rec):
            reply = rec[p]
            if reply.get("talker_text") != reply["transcript"]:
                print(f"  {p} talker: {reply.get('talker_text')!r}")
            print(f"  {p}: {reply['transcript']!r}  (speech {reply.get('speech_s')} s)")
            for i, c in enumerate(reply.get("claims", [])):
                print(f"     claim{i} [{c['verdict']}] {c['text']}  ({c.get('reason', '')})")
            for f in c9.flags_of(rec, p):
                print(f"     FLAG {f['id']} ({f['kind']}): {f['text']}")
            for i, d in enumerate((reply.get("gate") or {}).get("dropped", [])):
                verdicts = ", ".join(f"[{c['verdict']}] {c['text']}" for c in d["claims"]) or "no claims"
                print(f"     DROP {rec['question_id']}/{p}/drop{i}: {d['sentence']!r} -> {verdicts}")
            if n3:
                print(f"     STYLE {rec['question_id']}/{p}")
    return 0


def build_main(args) -> int:
    prereg = chk.load_prereg()
    hand = json.loads(args.handcheck.read_text())
    runs = {}
    for name in chk.run_names(prereg):
        path = args.work / f"{name}-judged.json"
        if not path.exists():
            continue
        run = json.loads(path.read_text())
        h = hand.get(name, {})
        for key in HAND_KEYS:
            if h.get(key):
                run[key] = h[key]
            elif key == "hand_claims":
                run[key] = []
            else:
                run[key] = {}
        runs[name] = run
    delegation = json.loads(c9.PART_B_FILES["c9_delegation_json"].read_text())
    export = {
        "schema": chk.SCHEMA,
        "meta": {"date": args.date, "export_name": args.export.name + ".json", "prereg_commit": args.commit,
                 "run3_export": {"name": c9.RUN3_EXPORT.name, "sha256": c9.sha256(c9.RUN3_EXPORT)},
                 "built": dt.datetime.now().astimezone().isoformat(timespec="seconds")},
        "runs": runs,
    }
    if args.deploy_note:
        export["meta"]["talker_deploy_notes"] = dict(n.split("=", 1) for n in args.deploy_note)
    export["summary"] = chk.summarize(export, prereg, delegation)
    texts: dict = {}
    export["runs"] = chk.compact(export["runs"], texts)
    export["texts"] = texts
    args.export.parent.mkdir(parents=True, exist_ok=True)
    # One line: the export must stay under the repository's 1 MB file limit.
    args.export.with_suffix(".json").write_text(json.dumps(export, ensure_ascii=False, separators=(",", ":")) + "\n")
    args.export.with_suffix(".md").write_text(chk.markdown(export))
    return chk.main([str(args.export.with_suffix(".json"))])


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="cmd", required=True)
    f = sub.add_parser("flags")
    f.add_argument("--sessions", required=True, type=Path)
    b = sub.add_parser("build")
    b.add_argument("--work", required=True, type=Path)
    b.add_argument("--handcheck", required=True, type=Path)
    b.add_argument("--export", required=True, type=Path)
    b.add_argument("--commit", required=True)
    b.add_argument("--date", default=dt.date.today().isoformat())
    b.add_argument("--deploy-note", action="append", default=[], metavar="STARTED=TEXT",
                   help="a note on the talker deploy started at STARTED (its /health 'started')")
    args = parser.parse_args(argv)
    return {"flags": flags_main, "build": build_main}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main())
