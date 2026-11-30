#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The study's listening check, by the operator, from files (prereg.json
"listening"), as the Bulgarian stress check did (../../bulgarian/stress.py):

    python3 listening.py sheet --raw RUN/raw.json --audio RUN/audio --out ~/vuc-work.noindex/integ/listening
    python3 listening.py score --sheet <filled rating-sheet.md> --key <out>/key.json

`sheet` takes, for each registered prompt, the first eager and the first
graph reply the run recorded (the same text in both arms with greedy text
decoding; a pair whose texts differ is still rated, and flagged in the
key), copies each WAV to an opaque code (c01, c02, ...) in one seeded
shuffle, puts the two clips of each pair in a seeded random order (X, Y),
and writes rating-sheet.md (the code, the text, nothing else) and key.json
(which code is which arm, block and WAV, with its sha256) separately. The
operator listens off the agent hosts and fills in the sheet; nothing here
plays audio, and no agent rates a clip.

`score` reads the filled sheet back through the key: per pair, which clip
was better (X, Y or same) and the defects noted for each clip, and the
registered bar: no defect heard in a graph clip whose eager pair has none.
Standard library only.
"""

# cspell:ignore prereg

from __future__ import annotations

import argparse
import hashlib
import json
import random
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCHEMA = "vuc-integ-listening-key/1"
SHEET = "rating-sheet.md"
KEY = "key.json"


def pairs_from_raw(raw: dict) -> list[dict]:
    """The first eager and the first graph reply of every registered prompt."""
    first: dict = {}
    for blk in raw["blocks"]:
        for r in blk["replies"]:
            first.setdefault((r["prompt_index"], blk["arm"]), {**r, "block": blk["block"], "arm": blk["arm"]})
    out = []
    for p in raw["prereg"]["run"]["prompt_indices"]:
        e, g = first.get((p, "eager")), first.get((p, "graph"))
        if e is None or g is None:
            raise ValueError(f"prompt {p} has no reply in both arms")
        out.append({"prompt_index": p, "eager": e, "graph": g})
    return out


def make_sheet(raw: dict, audio: Path, out: Path, seed: int) -> tuple[str, dict]:
    pairs = pairs_from_raw(raw)
    rng = random.Random(seed)
    codes = [f"c{i:02d}" for i in range(1, 2 * len(pairs) + 1)]
    rng.shuffle(codes)
    out.mkdir(parents=True, exist_ok=True)
    key = {"schema": SCHEMA, "seed": seed, "prereg_commit": raw.get("prereg_commit"), "pairs": []}
    lines = ["# TTS decode integration study: listening sheet", "",
             "Two clips per row say the same sentence (when the two texts differ, both are shown).",
             "Listen to both, as often as you like, then write in **Better** X, Y or same, and in",
             "**Defect** anything wrong you hear in that clip: garbled or missing words, clicks, cut-offs,",
             "a robotic or broken voice, wrong stress. Leave a Defect cell empty when the clip is fine.", "",
             "| Pair | Text | X | Y | Better (X/Y/same) | Defect in X | Defect in Y |",
             "| ---- | ---- | - | - | ----------------- | ----------- | ----------- |"]
    for n, pr in enumerate(pairs, start=1):
        x_arm, y_arm = ("eager", "graph") if rng.random() < 0.5 else ("graph", "eager")
        entry = {"pair": n, "prompt_index": pr["prompt_index"], "texts_equal": pr["eager"]["text"] == pr["graph"]["text"]}
        cells = {}
        for side, arm in (("x", x_arm), ("y", y_arm)):
            r = pr[arm]
            code = codes.pop()
            src = audio / r["wav"]
            data = src.read_bytes()
            if hashlib.sha256(data).hexdigest() != r["wav_sha256"]:
                raise ValueError(f"{src} is not the WAV the run wrote")
            shutil.copyfile(src, out / f"{code}.wav")
            entry[side] = {"code": code, "arm": arm, "block": r["block"], "wav": r["wav"], "sha256": r["wav_sha256"],
                           "text": r["text"]}
            cells[side] = code
        text = pr["eager"]["text"] if entry["texts_equal"] else f"X: {entry['x']['text']} / Y: {entry['y']['text']}"
        text = text.replace("|", "/").replace("\n", " ")
        lines.append(f"| {n} | {text} | {cells['x']} | {cells['y']} |  |  |  |")
        key["pairs"].append(entry)
    sheet = "\n".join(lines) + "\n"
    (out / SHEET).write_text(sheet)
    (out / KEY).write_text(json.dumps(key, indent=1) + "\n")
    return sheet, key


def parse_sheet(text: str) -> dict[int, dict]:
    """{pair: {"better", "defect_x", "defect_y"}} from a filled sheet."""
    rows = {}
    for line in text.splitlines():
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if len(cells) != 7 or not cells[0].isdigit():
            continue
        better = cells[4].lower()
        if better not in ("x", "y", "same", ""):
            raise ValueError(f"pair {cells[0]}: Better is {cells[4]!r}, not X, Y or same")
        rows[int(cells[0])] = {"better": better or None, "defect_x": cells[5] or None, "defect_y": cells[6] or None}
    return rows


def score(sheet_text: str, key: dict, bar: dict) -> dict:
    rows = parse_sheet(sheet_text)
    counts = {"pairs": len(key["pairs"]), "rated": 0, "graph_better": 0, "eager_better": 0, "same": 0,
              "defect_graph_only": 0, "defect_eager_only": 0, "defect_both": 0}
    per = []
    for entry in key["pairs"]:
        row = rows.get(entry["pair"])
        if row is None or row["better"] is None:
            per.append({"pair": entry["pair"], "rated": False})
            continue
        counts["rated"] += 1
        arm_of = {"x": entry["x"]["arm"], "y": entry["y"]["arm"]}
        if row["better"] == "same":
            counts["same"] += 1
        else:
            counts[f"{arm_of[row['better']]}_better"] += 1
        defect = {arm_of["x"]: row["defect_x"], arm_of["y"]: row["defect_y"]}
        if defect["graph"] and defect["eager"]:
            counts["defect_both"] += 1
        elif defect["graph"]:
            counts["defect_graph_only"] += 1
        elif defect["eager"]:
            counts["defect_eager_only"] += 1
        per.append({"pair": entry["pair"], "rated": True, "better": arm_of.get(row["better"], "same"),
                    "defect_graph": defect["graph"], "defect_eager": defect["eager"]})
    holds = counts["rated"] == counts["pairs"] and counts["defect_graph_only"] <= bar["defect_graph_only_max"]
    return {"counts": counts, "pairs": per, "bar": bar, "holds": holds,
            "complete": counts["rated"] == counts["pairs"]}


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("sheet")
    s.add_argument("--raw", type=Path, required=True)
    s.add_argument("--audio", type=Path, required=True)
    s.add_argument("--out", type=Path, required=True)
    c = sub.add_parser("score")
    c.add_argument("--sheet", type=Path, required=True)
    c.add_argument("--key", type=Path, required=True)
    args = ap.parse_args(argv)
    prereg = json.loads((HERE / "prereg.json").read_text())
    if args.cmd == "sheet":
        make_sheet(json.loads(args.raw.read_text()), args.audio, args.out, prereg["listening"]["seed"])
        print(f"wrote {args.out / SHEET} and {args.out / KEY}; copy the sheet and the c*.wav files, not the key")
        return 0
    result = score(args.sheet.read_text(), json.loads(args.key.read_text()), prereg["listening"]["bar"])
    print(json.dumps(result, indent=1))
    return 0 if result["holds"] else 1


if __name__ == "__main__":
    sys.exit(main())
