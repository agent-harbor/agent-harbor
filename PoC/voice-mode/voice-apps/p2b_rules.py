#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P2b's rules: "start the game now" against every other use of "пансион".

Written and tuned on the development set only (VA-P1's corpus transcripts),
and frozen with p2b-preregistration.md before the fresh test set F is read.

    from p2b_rules import verdict      # "real" | "not"

The order is fixed: no trigger → not; the trigger names a place → not; any
sign of an intention that isn't now (a question, a time word, a past form, a
negation, "ще" without "сега") → not; a present-tense start cue → real;
otherwise not.
"""

from __future__ import annotations

import re

STEM = re.compile(r"пансион")
PLACE = re.compile(r"пансион(а|ът)? (в|на|до) [а-я]")           # VA-P2's reject rule, plus "до"
TIME = re.compile(r"\b(после|утре|по-късно|по късно|довечера|вечера|вчера|снощи|тогава|след|кога|първо|"
                  r"някой ден|другия път|следващ\w*|скоро)\b")
PAST = re.compile(r"\b(играхме|играхте|играх|играха|играеше|играли)\b")
NEGATION = re.compile(r"\b(не|няма|нямаме|никога)\b")
FUTURE = re.compile(r"\bще\b")
NOW = re.compile(r"\b(сега|веднага|още сега)\b")
WISH = re.compile(r"\b(искаш ли|искате ли|може ли|дали|ако)\b")
START = re.compile(r"\b(започ\w*|почв\w*|почн\w*|давай\w*|хайде|време е|сядай\w*|свядай\w*|"
                   r"към играта|сега|всички по местата)\b")


def normalise(text: str) -> str:
    text = re.sub(r"[^\w\s?-]", " ", text.lower())
    return re.sub(r"\s+", " ", text).strip()


def verdict(text: str) -> str:
    t = normalise(text)
    if not STEM.search(t):
        return "not"
    if PLACE.search(t):
        return "not"
    if "?" in t or TIME.search(t) or PAST.search(t) or NEGATION.search(t) or WISH.search(t):
        return "not"
    if FUTURE.search(t) and not NOW.search(t):
        return "not"
    return "real" if START.search(t) else "not"
