#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The bake-off's 100 texts per candidate and omni-bg's 20 stress-marked texts
(preregistration.md § Corpus).

    python3 corpus.py            # print the texts as JSON (id, set, text, ...)

Sets, in synthesis order:

- `mono` (30): the 2026-11-26 test's B-mono sentences, their `ref` text
  (../bulgarian/corpora/bg-fixture-manifest.json, read through
  ../bulgarian/fixture.items, imported, not copied);
- `everyday` (6) and `mixed` (24): ../bulgarian/realvoice/sentences.tsv,
  s01-s06 and s07-s30, with each mixed sentence's terms from terms.json
  (realvoice.sentences / realvoice.terms);
- `question` (10) and `emotion` (10): corpus/questions-emotions.tsv, new;
  an emotion line carries its intended feeling;
- `stress` (20): the carrier sentences of ../bulgarian/stress/stress-pairs.json,
  ids `<pair>-<reading>` (p01-0, p01-1, ...), each with its stress key.

Every text is the text as written: no stress marks, style tags or emotion
tokens. The secondary set `stress-marked` (omni-bg only, never pooled) is the
same 20 carriers with the target word replaced by the key's accented form
(the vowel followed by U+0301 COMBINING ACUTE ACCENT, as the omni-bg card asks).

Standard library only.
"""

from __future__ import annotations

import csv
import json
import sys
import unicodedata
from pathlib import Path

HERE = Path(__file__).resolve().parent
VOICE = HERE.parent
for _p in (VOICE / "bulgarian" / "realvoice", VOICE / "bulgarian", VOICE / "latency", VOICE / "conductor"):
    if str(_p) not in sys.path:
        sys.path.append(str(_p))  # after this directory: ../latency has a bench.py of its own

import fixture  # noqa: E402  (B-mono, from the committed manifest)
import realvoice  # noqa: E402  (sentences.tsv, terms.json)

QE_TSV = HERE / "corpus" / "questions-emotions.tsv"
STRESS_PAIRS = VOICE / "bulgarian" / "stress" / "stress-pairs.json"
ACUTE = "́"
SETS = ("mono", "everyday", "mixed", "question", "emotion", "stress")
COUNTS = {"mono": 30, "everyday": 6, "mixed": 24, "question": 10, "emotion": 10, "stress": 20}
SECONDARY_SET = "stress-marked"
# The 80 non-stress texts of the CER comparison and the selection rule (30 + 6 + 24 + 10 + 10):
# every set but `stress`.
NON_STRESS = ("mono", "everyday", "mixed", "question", "emotion")


def _qe() -> list[dict]:
    with QE_TSV.open(encoding="utf-8") as f:
        return list(csv.DictReader(f, delimiter="\t"))


def stress_readings() -> list[dict]:
    """Each stress carrier: pair, reading index, word, accented form, meaning, sentence."""
    pairs = json.loads(STRESS_PAIRS.read_text(encoding="utf-8"))["pairs"]
    return [{"pair": p["pair"], "reading": k, "word": p["word"], "stress": r["stress"], "meaning": r["meaning"],
             "sentence": r["sentence"]} for p in pairs for k, r in enumerate(p["readings"])]


def mark_stress(sentence: str, word: str, accented: str) -> str:
    """The sentence with its one whole-word occurrence of `word` replaced by `accented`.

    The accented form must be the word with exactly one U+0301 after a vowel
    (so the replacement changes nothing but the mark); anything else raises."""
    if accented.replace(ACUTE, "") != word or accented.count(ACUTE) != 1:
        raise ValueError(f"{accented!r} is not {word!r} with one U+0301")
    if accented.index(ACUTE) == 0 or accented[accented.index(ACUTE) - 1].lower() not in "аеиоуъюяѝ":
        raise ValueError(f"{accented!r}: the acute does not follow a vowel")
    tokens = sentence.split(" ")
    hits = [i for i, t in enumerate(tokens) if t.strip(".,;:!?\"„“") == word]
    if len(hits) != 1:
        raise ValueError(f"{word!r} occurs {len(hits)} times as a word in {sentence!r}")
    i = hits[0]
    tokens[i] = tokens[i].replace(word, accented, 1)
    return " ".join(tokens)


def texts() -> list[dict]:
    """The 100 primary texts, in synthesis order."""
    out: list[dict] = []
    for it in fixture.items():
        if it["set"] == "mono":
            out.append({"id": it["id"], "set": "mono", "text": it["ref"]})
    terms = realvoice.terms()
    for s in realvoice.sentences():
        if s["kind"] == "bg":
            out.append({"id": s["id"], "set": "everyday", "text": s["text"]})
    for s in realvoice.sentences():
        if s["kind"] == "mix":
            out.append({"id": s["id"], "set": "mixed", "text": s["text"],
                        "terms": [[t, g] for t, g in terms[s["id"]]]})
    for row in _qe():
        if row["kind"] == "question":
            out.append({"id": row["id"], "set": "question", "text": row["text"], "intent": row["intent"]})
    for row in _qe():
        if row["kind"] == "emotion":
            out.append({"id": row["id"], "set": "emotion", "text": row["text"], "feeling": row["intent"]})
    for r in stress_readings():
        out.append({"id": f"{r['pair']}-{r['reading']}", "set": "stress", "text": r["sentence"],
                    "stress_key": {"pair": r["pair"], "reading": r["reading"], "word": r["word"],
                                   "stress": r["stress"], "meaning": r["meaning"]}})
    return out


def secondary_texts() -> list[dict]:
    """omni-bg's 20 stress-marked texts (reported separately, never pooled)."""
    out = []
    for r in stress_readings():
        out.append({"id": f"{r['pair']}-{r['reading']}-marked", "set": SECONDARY_SET,
                    "text": unicodedata.normalize("NFC", mark_stress(r["sentence"], r["word"], r["stress"])),
                    "ref": r["sentence"], "stress_key": {"pair": r["pair"], "reading": r["reading"],
                                                         "word": r["word"], "stress": r["stress"]}})
    return out


def jobs(candidate: str) -> list[dict]:
    """What one candidate synthesizes: the 100 texts, plus the 20 marked ones for omni-bg."""
    return texts() + (secondary_texts() if candidate == "omni-bg" else [])


def problems() -> list[str]:
    """Why the corpus is not the pre-registered one (empty when it is)."""
    p = []
    ts = texts()
    got = {s: sum(1 for t in ts if t["set"] == s) for s in SETS}
    if got != COUNTS:
        p.append(f"set sizes {got}, pre-registered {COUNTS}")
    if len({t["id"] for t in ts}) != len(ts):
        p.append("duplicate text ids")
    for t in ts:
        if ACUTE in t["text"] or "<|" in t["text"]:
            p.append(f"{t['id']}: not plain text as written")
    return p


if __name__ == "__main__":
    print(json.dumps({"texts": texts(), "secondary": secondary_texts(), "problems": problems()},
                     ensure_ascii=False, indent=1))
