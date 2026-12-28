#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P1a's text matches M0-M3 (p1a-preregistration.md § Text matches, fixed there).

    matches("M1", transcript) -> bool

- M0: VA-P1's stem check, unchanged: "панси" in the lower-cased text, with
  no transliteration (p1_bench.stem_hit). It is the control.
- M1: `[пб][аъ]нси`.
- M3: M1, or a word of four or more letters whose first seven letters are
  within edit distance 2 of "пансион".
- M2: `[пб][аъе]нси`.

M1-M3 first normalise the text: lower case, NFC, then each Latin letter
loses its diacritics and the eight Latin letters a e n p s i o b become
Cyrillic. Cyrillic letters keep their marks (й stays й).
"""

from __future__ import annotations

import re
import unicodedata

STEM = "панси"
TARGET = "пансион"
LATIN_TO_CYRILLIC = str.maketrans({"a": "а", "e": "е", "n": "н", "p": "п", "s": "с", "i": "и", "o": "о", "b": "б"})
M1 = re.compile(r"[пб][аъ]нси")
M2 = re.compile(r"[пб][аъе]нси")
WORD = re.compile(r"[^\W\d_]+")


def _strip_latin_marks(ch: str) -> str:
    if not unicodedata.name(ch, "").startswith("LATIN"):
        return ch
    return "".join(c for c in unicodedata.normalize("NFD", ch) if not unicodedata.combining(c))


def normalise(text: str) -> str:
    t = unicodedata.normalize("NFC", text.lower())
    return "".join(_strip_latin_marks(ch) for ch in t).translate(LATIN_TO_CYRILLIC)


def edit_distance(a: str, b: str) -> int:
    prev = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        cur = [i]
        for j, cb in enumerate(b, 1):
            cur.append(min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (ca != cb)))
        prev = cur
    return prev[-1]


def _m0(text: str) -> bool:
    return STEM in text.lower()


def _m1(text: str) -> bool:
    return bool(M1.search(normalise(text)))


def _m2(text: str) -> bool:
    return bool(M2.search(normalise(text)))


def _m3(text: str) -> bool:
    t = normalise(text)
    if M1.search(t):
        return True
    return any(len(w) >= 4 and edit_distance(w[:7], TARGET) <= 2 for w in WORD.findall(t))


MATCHES = {"M0": _m0, "M1": _m1, "M3": _m3, "M2": _m2}


def matches(match_id: str, text: str) -> bool:
    return MATCHES[match_id](text or "")
