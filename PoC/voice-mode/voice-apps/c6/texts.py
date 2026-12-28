#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""C6's texts, written for VA-P1b (../p1b-preregistration.md § Training data,
§ The validation set). They share no sentence with the VA-P1 corpus or C5's
clips, and none of their words is in the corpus's S set or has a stem the
recipe excludes; overlap_problems() checks that, and every generator calls
it at start-up.

Near-miss words are C5's list (c5/gen_clips.py), already checked by its rule.
The carrier pieces are checked for the excluded stems only: the S-set rule
is for near-miss words, as in C5, since the S set holds everyday words.

Sentences are built from the pieces below with a seeded generator:
- a carrier (training positives): 1-7 words, then the trigger last;
- a near-miss carrier: the same, with a near-miss word last;
- a continuation (training negatives): carrier words with no trigger;
- a validation sentence: a carrier, the trigger, then a tail of 2-6 words,
  returned as two pieces so the word's end is known.

"Sharing a sentence" is checked strictly: after lower-casing and dropping
punctuation, no generated text may equal a corpus or C5 text, contain one, or
share any run of five words with a corpus text.
"""

from __future__ import annotations

import json
import random
import re
from pathlib import Path

HERE = Path(__file__).resolve().parent
MANIFEST = HERE.parent / "corpora" / "va-p1-manifest.json"
C5_GEN = HERE.parent / "c5" / "gen_clips.py"

TRIGGERS = ("пансион", "пансиона", "пансионът", "пансиони")
FORBIDDEN_STEMS = ("панси", "пенси", "пасианс", "павилион")

# Words for carriers and tails. Everyday speech, none from the S set.
OPENERS = ("слушай", "виж", "значи", "добре", "хайде", "мамо", "тате", "ей", "така", "между другото",
           "знаеш ли", "честно казано", "според мен", "вчера", "утре", "днес следобед", "довечера")
SUBJECTS = ("аз", "ние", "те", "децата", "баба", "съседите", "учителката", "приятелите ми", "брат ми",
            "сестра ми", "всички", "никой")
VERBS = ("говорихме за", "мислехме за", "питаха за", "чухме за", "четохме за", "разказаха ни за",
         "спомнихме си за", "попитаха ни за", "гледахме нещо за", "спорихме за")
LINKS = ("онзи", "новия", "стария", "големия", "малкия", "хубавия", "далечния", "нашия", "техния")
TAILS = ("и после вечеряхме", "докато валеше дъжд", "още от сутринта", "но не стана ясно",
         "без да бързаме", "след училище", "преди да заспим", "и всички се смяха", "цял следобед",
         "докато чакахме автобуса", "и отидохме навън", "но после забравихме", "в неделя сутринта",
         "докато готвехме", "и пак започнахме")
CONTINUATIONS = ("и после вечеряхме заедно", "докато навън валеше", "всички седнаха на масата",
                 "чакахме автобуса доста дълго", "после излязохме на разходка", "никой не се сети",
                 "мисля, че е време за сън", "къде са ми ключовете", "колко е часът сега",
                 "хайде да пием чай", "навън е студено", "кой ще измие чиниите", "утре е събота",
                 "трябва да купим хляб", "котката пак е на дивана")


def norm(text: str) -> list[str]:
    return re.findall(r"[^\W\d_]+", text.lower())


def carrier(rng: random.Random) -> str:
    parts = []
    if rng.random() < 0.6:
        parts.append(rng.choice(OPENERS))
    parts.append(rng.choice(SUBJECTS))
    parts.append(rng.choice(VERBS))
    if rng.random() < 0.5:
        parts.append(rng.choice(LINKS))
    return " ".join(parts)


def positive(rng: random.Random) -> str:
    return f"{carrier(rng)} {rng.choice(TRIGGERS)}"


def near_miss(rng: random.Random, words: tuple[str, ...]) -> str:
    return f"{carrier(rng)} {rng.choice(words)}"


def continuation(rng: random.Random) -> str:
    return f"{rng.choice(OPENERS)} {rng.choice(CONTINUATIONS)}" if rng.random() < 0.5 else rng.choice(CONTINUATIONS)


def validation(rng: random.Random, last: tuple[str, ...] = TRIGGERS) -> tuple[str, str]:
    """(the sentence up to and including the word, the rest)."""
    return f"{carrier(rng)} {rng.choice(last)}", rng.choice(TAILS)


def corpus_texts(manifest: Path = MANIFEST) -> tuple[list[str], set[str]]:
    m = json.loads(manifest.read_text())
    texts = [e.get("text", "") for e in m["items"]]
    s_words = {w for e in m["items"] if e["set"] == "S" for w in norm(e.get("text", ""))}
    return texts, s_words


def c5_list(name: str) -> list[str]:
    """One of C5's word lists, read from its generator's source (it is not
    imported, since it needs the training environment)."""
    src = C5_GEN.read_text()
    return re.findall(r'"([^"]*)"', re.search(rf"{name} = \[(.*?)\]", src, re.S).group(1))


NEAR_MISSES = tuple(c5_list("NEAR_MISSES"))


def c5_texts() -> list[str]:
    """Every phrase C5's generator could make (its carriers × its words)."""
    return [f"{c} {w}".strip() for c in c5_list("CARRIERS") for w in c5_list("TRIGGERS") + list(NEAR_MISSES)]


def ngrams(words: list[str], n: int = 5) -> set[tuple[str, ...]]:
    return {tuple(words[i:i + n]) for i in range(len(words) - n + 1)}


def overlap_problems(generated: list[str], corpus: list[str], c5: list[str], s_words: set[str],
                     near_misses: tuple[str, ...]) -> list[str]:
    out = []
    corpus_norm = [" ".join(norm(t)) for t in corpus if norm(t)]
    other_norm = set(corpus_norm) | {" ".join(norm(t)) for t in c5 if norm(t)}
    corpus_grams = set().union(*(ngrams(norm(t)) for t in corpus)) if corpus else set()
    for g in sorted(set(generated)):
        gw = norm(g)
        gn = " ".join(gw)
        if gn in other_norm:
            out.append(f"{g!r} is a corpus or C5 text")
        elif any(f" {c} " in f" {gn} " for c in corpus_norm):
            out.append(f"{g!r} contains a corpus text")
        elif ngrams(gw) & corpus_grams:
            out.append(f"{g!r} shares five words in a row with a corpus text")
    for w in near_misses:
        lw = w.lower()
        if lw in s_words:
            out.append(f"{w!r} is a word of the corpus's S set")
        if any(st in lw for st in FORBIDDEN_STEMS):
            out.append(f"{w!r} has a stem the recipe excludes")
    pieces = OPENERS + SUBJECTS + VERBS + LINKS + TAILS + CONTINUATIONS
    for p in pieces:
        for w in norm(p):
            if any(st in w for st in FORBIDDEN_STEMS):
                out.append(f"{p!r}: {w!r} has a stem the recipe excludes")
    return out
