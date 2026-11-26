#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The blind stress check a native speaker does (research § 6, TTS quality
check 2): synthesize each stress pair's two carrier sentences with every TTS
candidate and the Daria baseline, then write a rating sheet in which each
clip has an opaque code, in a seeded random order, and a separate key.

    venv/bin/python stress.py synth --candidate NAME   # each candidate, then
    venv/bin/python stress.py sheet                    # the sheet and the key

Nothing here is played, and nothing is rated by an agent: the operator (or
a native speaker he chooses) listens to the clips off the agent hosts and
fills in the sheet. score() turns a filled sheet into counts once he has.

Clips: ~/vuc-work.noindex/bg/stress-clips/<code>.wav (native rate, PCM16),
copied together with rating-sheet.md to wherever he listens. The key
(stress/key.json) maps each code to its candidate, pair and intended stress;
the sheet shows only the code, the written word (no stress mark) and the two
choices, so the rater learns neither the model nor the intended reading.
"""

from __future__ import annotations

import argparse
import json
import random
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import tts  # noqa: E402

PAIRS = HERE / "stress" / "stress-pairs.json"
SHEET = HERE / "stress" / "rating-sheet.md"
KEY = HERE / "stress" / "key.json"
RAW = tts.WORK / "stress-raw"
CLIPS = tts.WORK / "stress-clips"
SEED = 20261126
CANDIDATES = (*tts.CANDIDATES, tts.BASELINE)


def pairs() -> list[dict]:
    return json.loads(PAIRS.read_text())["pairs"]


def readings() -> list[dict]:
    return [{"pair": p["pair"], "word": p["word"], "reading": k, **r}
            for p in pairs() for k, r in enumerate(p["readings"])]


def synth(name: str) -> dict:
    import soundfile as sf

    s = tts.SYNTHS[name]()
    s.load()
    out = []
    for k, r in enumerate(readings()):
        audio, rate = s.synth(r["sentence"], tts.SEED + 1000 + k)
        p = RAW / name / f"{r['pair']}-{r['reading']}.wav"
        p.parent.mkdir(parents=True, exist_ok=True)
        sf.write(str(p), audio, rate, subtype="PCM_16")
        out.append({"pair": r["pair"], "reading": r["reading"], "file": str(p), "sha256": tts.sha256_of(p)})
    return {"candidate": name, "clips": out}


def sheet(seed: int = SEED) -> tuple[str, dict]:
    """Copy every raw clip to an opaque code and write the sheet and the key."""
    rows = [(c, r) for c in CANDIDATES for r in readings()]
    random.Random(seed).shuffle(rows)
    CLIPS.mkdir(parents=True, exist_ok=True)
    key = {"schema": "voice-poc.bulgarian.stress-key.v1", "seed": seed, "clips": {}}
    lines = ["<!-- cspell:disable -->", "", "# Bulgarian stress check: rating sheet", "",
             "For a native Bulgarian speaker, off the agent hosts. Listen to each clip once or more,",
             "and mark which stress you hear on the word shown: **A** (first syllable of the two",
             "choices below), **B** (the other), or **?** (cannot tell / neither). Rate only what you",
             "hear; the sentence's meaning is not the question. Strike a pair (write *strike* in",
             "Notes on any of its rows) if the two readings are not a real stress minimal pair.", "",
             "| Clip | Word | A | B | Heard (A/B/?) | Notes |", "| --- | --- | --- | --- | --- | --- |"]
    by_pair = {p["pair"]: p for p in pairs()}
    for n, (cand, r) in enumerate(rows, 1):
        code = f"c{n:03d}"
        src = RAW / cand / f"{r['pair']}-{r['reading']}.wav"
        if not src.is_file():
            raise SystemExit(f"{src} is missing: run `stress.py synth --candidate {cand}` first")
        shutil.copyfile(src, CLIPS / f"{code}.wav")
        a, b = (x["stress"] for x in by_pair[r["pair"]]["readings"])
        key["clips"][code] = {"candidate": cand, "pair": r["pair"], "intended": "AB"[r["reading"]],
                              "sentence": r["sentence"], "sha256": tts.sha256_of(CLIPS / f"{code}.wav")}
        lines.append(f"| {code} | {r['word']} | {a} | {b} | | |")
    lines += ["", f"{len(rows)} clips: {len(pairs())} pairs × 2 readings × {len(CANDIDATES)} voices.", ""]
    return "\n".join(lines), key


def score(filled: dict[str, str], key: dict) -> dict:
    """Counts per candidate from the rater's answers ({code: 'A'|'B'|'?'}),
    leaving out struck pairs ({code: 'strike'} on any of a pair's rows)."""
    struck = {key["clips"][c]["pair"] for c, v in filled.items() if v == "strike"}
    out: dict = {}
    for code, k in key["clips"].items():
        if k["pair"] in struck:
            continue
        o = out.setdefault(k["candidate"], {"right": 0, "wrong": 0, "unsure": 0, "unrated": 0})
        v = filled.get(code)
        o["unrated" if v is None else "unsure" if v == "?" else "right" if v == k["intended"] else "wrong"] += 1
    return {"struck_pairs": sorted(struck), "per_candidate": out}


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("synth")
    s.add_argument("--candidate", required=True, choices=CANDIDATES)
    sub.add_parser("sheet")
    a = ap.parse_args(argv)
    if a.cmd == "synth":
        rec = synth(a.candidate)
        out = tts.WORK / "runs" / f"stress-{a.candidate}.json"
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(rec, indent=1) + "\n")
        print(f"wrote {out}")
    else:
        text, key = sheet()
        SHEET.write_text(text)
        KEY.write_text(json.dumps(key, indent=1, ensure_ascii=False) + "\n")
        print(f"wrote {SHEET} and {KEY}; clips in {CLIPS}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
