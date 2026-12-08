#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P2b and VA-P2c on the fresh test set F, run once each.

    p2f_run.py items  --f F.txt --freeze-commit SHA     # F's items, with the file's sha256
    p2f_run.py script --out render.sh                   # say -o, Daria, 190 wpm (run on macOS; never played)
    p2f_run.py transcribe --wav-dir D                   # large-v3, only while va-p2 holds the gpu2 lock
    p2f_run.py rules                                    # P2b's frozen rules on the text and the transcript
    p2f_run.py score                                    # every cell, against the approved thresholds

F is a tab-separated file: `S` (the game starts with this sentence) or `O`
(any other use) and the sentence. The rules (p2b_rules.py) and the agents'
settings (p2c_bench.py) were frozen at the freeze commit before F was read;
`items` refuses to run unless that commit is an ancestor of HEAD and both
files are unchanged since it. The agents run through
`p2c_bench.py test --freeze-commit SHA` on the transcripts this writes.

Rules-then-agent is reported, not gated. P2b's rules answer only `real` or
`not`, so it is reported two ways: the agent confirms the rules' `real`
(both must accept), or the agent may also accept what the rules rejected
(either accepts).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import shlex
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import p1_bench as b  # noqa: E402

R = b.RESULTS
ITEMS = R / "va-p2f-F-items.json"
TRANSCRIPTS = R / "va-p2f-F-transcripts-large-v3.json"
RULES = R / "va-p2b-F-rules.json"
FROZEN = ("PoC/voice-mode/voice-apps/p2b_rules.py", "PoC/voice-mode/voice-apps/p2c_bench.py")
LABEL = {"S": "start", "O": "other"}


def cmd_items(a) -> int:
    if b.git("merge-base", "--is-ancestor", a.freeze_commit, "HEAD").returncode != 0 or \
            b.git("diff", "--quiet", a.freeze_commit, "HEAD", "--", *FROZEN).returncode != 0:
        print(f"the rules or agent settings are not frozen at {a.freeze_commit}")
        return 1
    raw = a.f.read_bytes()
    items = []
    for n, line in enumerate(raw.decode().splitlines()):
        if not line.strip():
            continue
        tag, text = line.split("\t", 1)
        items.append({"id": f"F{len(items) + 1:02d}", "set": f"F-{LABEL[tag]}", "label": LABEL[tag],
                      "written": text.strip()})
    ITEMS.write_text(json.dumps({"schema": "voice-apps.va-p2f.items.v1", "f_sha256": hashlib.sha256(raw).hexdigest(),
                                 "freeze_commit": a.freeze_commit, "items": items}, ensure_ascii=False, indent=1))
    n = {k: sum(i["label"] == k for i in items) for k in LABEL.values()}
    print(f"wrote {ITEMS}: {n}")
    return 0


def cmd_script(a) -> int:
    items = json.loads(ITEMS.read_text())["items"]
    lines = ["#!/bin/sh", "# VA-P2 F: rendered to files, never played.", "set -e", 'cd "$1"']
    for i in items:
        lines.append(f"say -v Daria -r 190 --file-format=WAVE --data-format=LEI16@16000 -o {i['id']}.wav "
                     f"{shlex.quote(i['written'])}")
    a.out.write_text("\n".join(lines) + "\n")
    print(f"wrote {a.out}: {len(items)} items")
    return 0


def cmd_transcribe(a) -> int:
    import p1_hub as hub
    problems = hub.lock_problems("va-p2")
    if problems:
        print("\n".join(problems))
        return 1
    d = json.loads(ITEMS.read_text())
    rows = []
    for i in d["items"]:
        samples = b.read_wav(a.wav_dir / f"{i['id']}.wav")
        r = hub.transcribe(samples)
        rows.append({**i, "condition": "clean", "text": r["text"], "secs": r["secs"], "error": r.get("error")})
    TRANSCRIPTS.write_text(json.dumps({"schema": "voice-apps.va-p2.transcripts.v1", "source": "large-v3",
                                       "model": hub.MODEL, "f_sha256": d["f_sha256"], "rows": rows},
                                      ensure_ascii=False, indent=0))
    print(f"wrote {TRANSCRIPTS}: {len(rows)} rows, {sum(1 for r in rows if r['error'])} errors")
    return 0


def cmd_rules(a) -> int:
    from p2b_rules import verdict
    t = json.loads(TRANSCRIPTS.read_text())
    rows = [{"id": r["id"], "label": r["label"], "written": r["written"], "transcript": r["text"],
             "text_verdict": verdict(r["written"]), "transcript_verdict": verdict(r["text"])} for r in t["rows"]]
    RULES.write_text(json.dumps({"schema": "voice-apps.va-p2b.F.v1", "f_sha256": t["f_sha256"], "rows": rows},
                                ensure_ascii=False, indent=0))
    print(f"wrote {RULES}")
    return 0


def accepted(verdicts: dict[str, str], ids: list[str]) -> int:
    return sum(verdicts[i] == "real" for i in ids)


def cmd_score(a) -> int:
    from check_p1_results import quantiles, wilson
    items = json.loads(ITEMS.read_text())["items"]
    start = [i["id"] for i in items if i["label"] == "start"]
    other = [i["id"] for i in items if i["label"] == "other"]
    rules = {r["id"]: r for r in json.loads(RULES.read_text())["rows"]}
    cells = {"P2b rules, text as written": {k: r["text_verdict"] for k, r in rules.items()},
             "P2b rules, large-v3": {k: r["transcript_verdict"] for k, r in rules.items()}}
    lat = {}
    for tag in ("A64", "C"):
        p = R / f"va-p2c-F-{tag}.json"
        if not p.exists():
            print(f"{p.name} is missing; run p2c_bench.py test first")
            return 1
        rows = json.loads(p.read_text())["rows"]
        v = {r["id"]: r["verdict"] for r in rows}
        cells[f"P2c {tag}, large-v3"] = v
        lat[f"P2c {tag}, large-v3"] = {"latency_s": quantiles([r["latency_s"] for r in rows]),
                                       "errors": sum(1 for r in rows if r.get("error")),
                                       "tokens_mean": round(sum(r.get("completion_tokens") or 0 for r in rows)
                                                            / max(1, len(rows)), 1)}
        rv = cells["P2b rules, large-v3"]
        cells[f"rules-then-{tag}, both accept"] = {k: "real" if rv[k] == "real" and v[k] == "real" else "not" for k in v}
        cells[f"rules-then-{tag}, either accepts"] = {k: "real" if "real" in (rv[k], v[k]) else "not" for k in v}
    out = {}
    for name, v in cells.items():
        s, o = accepted(v, start), accepted(v, other)
        gated = name in ("P2b rules, large-v3", "P2c A64, large-v3", "P2c C, large-v3")
        c = {"start_accepted": s, "start_n": len(start), "start_ci": [round(x, 3) for x in wilson(s, len(start))],
             "other_accepted": o, "other_n": len(other), "other_ci": [round(x, 3) for x in wilson(o, len(other))],
             "gated": gated, **lat.get(name, {})}
        if gated:
            ok = s >= 27 and o <= 1
            if name.startswith("P2c"):
                ok = ok and c["latency_s"]["p90"] <= 1.5
            c["viable"] = ok
        out[name] = c
        print(f"{name:36} start {s:2}/{len(start)}  other {o:2}/{len(other)}"
              + (f"  p90 {c['latency_s']['p90']} s" if "latency_s" in c else "")
              + (f"  viable={c['viable']}" if gated else ""))
    (R / "va-p2f-F-score.json").write_text(json.dumps(
        {"schema": "voice-apps.va-p2f.score.v1", "f_sha256": json.loads(ITEMS.read_text())["f_sha256"],
         "cells": out}, ensure_ascii=False, indent=1))
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    i = sub.add_parser("items")
    i.add_argument("--f", type=Path, required=True)
    i.add_argument("--freeze-commit", required=True)
    sub.add_parser("script").add_argument("--out", type=Path, required=True)
    sub.add_parser("transcribe").add_argument("--wav-dir", type=Path, required=True)
    sub.add_parser("rules")
    sub.add_parser("score")
    a = ap.parse_args(argv)
    return {"items": cmd_items, "script": cmd_script, "transcribe": cmd_transcribe, "rules": cmd_rules,
            "score": cmd_score}[a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
