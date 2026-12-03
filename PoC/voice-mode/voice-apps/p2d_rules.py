#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P2d's rules: "start the game now", where a request to start now counts.

Written and tuned on the development data only: VA-P1's corpus transcripts
and VA-P2's fresh set F (results/va-p2f-2026-12-01.md), both seen. Frozen
with p2d-preregistration.md before the new test set is read.

    from p2d_rules import verdict      # "real" | "not"

What changed from p2b_rules.py, and why (F's misses):
- **Requests are starts.** "пусни…" (put it on) and its forms join the start
  cues, together with the transcriber's misspellings of it seen in F
  ("посни", "Депусни"). So do "искам/искаме" (I want) and "айде".
- **A polite request phrased as a question is a start:** "може ли … сега?",
  "може ли да пуснеш …?". It counts only when it asks for the game, now
  or with a start verb, and nothing marks another time.
- **"ако обичаш" is politeness, not a condition.** Any other "ако" is still a
  condition, which rejects.

Unchanged: no trigger → not; the trigger names a place → not; a time word, a
past form, a negation, or "ще" without "сега" → not; any other question or
wish → not; otherwise a start cue → real, else not.
"""

from __future__ import annotations

import re

STEM = re.compile(r"пансион")
PLACE = re.compile(r"пансион(а|ът)? (в|на|до) [а-я]")
TIME = re.compile(r"\b(после|утре|по-късно|по късно|довечера|вечера|вчера|снощи|тогава|след|кога|първо|"
                  r"някой ден|другия път|следващ\w*|скоро)\b")
PAST = re.compile(r"\b(играхме|играхте|играх|играха|играеше|играли)\b")
NEGATION = re.compile(r"\b(не|няма|нямаме|никога)\b")
FUTURE = re.compile(r"\bще\b")
NOW = re.compile(r"\b(сега|веднага|още сега)\b")
POLITE = re.compile(r"\bако (обичаш|обичате|може)\b")
CONDITION = re.compile(r"\bако\b")
OTHER_QUESTION = re.compile(r"\b(искаш ли|искате ли|дали|знаеш ли|харесва ли)\b")
ASK = re.compile(r"\b(може ли|можеш ли|можем ли|ще може ли)\b")
REQUEST = re.compile(r"\w*п[уо]с[кн]\w*")                    # пусни, пускай, пуснеш; "посни" as transcribed
ASKED_FOR = re.compile(r"\w*п[уо]с[кн]\w*|\b(започн\w*|почн\w*|да играем|да поиграем)\b")
START = re.compile(r"\b(започ\w*|почв\w*|почн\w*|давай\w*|хайде|айде|време е|сядай\w*|свядай\w*|"
                   r"към играта|сега|всички по местата|искам|искаме|нека)\b")


def normalise(text: str) -> str:
    text = re.sub(r"[^\w\s?-]", " ", text.lower())
    return re.sub(r"\s+", " ", text).strip()


def verdict(text: str) -> str:
    t = normalise(text)
    if not STEM.search(t) or PLACE.search(t):
        return "not"
    if TIME.search(t) or PAST.search(t) or NEGATION.search(t):
        return "not"
    if CONDITION.search(POLITE.sub(" ", t)):
        return "not"
    if FUTURE.search(t) and not NOW.search(t):
        return "not"
    if ASK.search(t):
        return "real" if (NOW.search(t) or ASKED_FOR.search(t)) else "not"
    if "?" in t or OTHER_QUESTION.search(t):
        return "not"
    return "real" if (START.search(t) or REQUEST.search(t)) else "not"
