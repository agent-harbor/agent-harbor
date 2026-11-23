# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Pairing an utterance with its gaze context (Eye-Tracking.md "Pairing utterances with gaze").

An utterance's gaze context is every record that overlaps its span plus the
lead before it, [start_ms - lead_ms, end_ms]. Records are kept whole, not
clipped to the window: a record is one fixation, and its dwell and quality
describe all of it.

Words are aligned with records by the ASR's word timestamps
(`word_timestamps: true`). Each deictic word ("this", "here", "that line")
and each item boundary ("next", "also", "and on the test") is matched to the
record of its moment. The spec leaves the alignment rule to be measured; this
PoC's **initial rule**: a word's moment is [word start - lead_ms, word end],
the same lead as the utterance's, and its record is the one with the highest
quality x overlap with that moment; ties go to the record that started
later (the more recent look), then to the ref. A word whose moment overlaps
no record has no anchor.

Word fixture (`words-*.json`):

    {"utterance": {"start_ms": 2000, "end_ms": 3600},
     "words": [{"word": "this", "start_ms": 2050, "end_ms": 2200}, ...]}
"""

from __future__ import annotations

import re
from collections.abc import Iterable, Mapping, Sequence
from typing import Any

from gaze_record import GazeRecord
from sources import EyeTrackingConfig, anchor_decision

# The spec's examples, and their obvious siblings. A two-word phrase is
# matched on its first word's timestamps.
DEICTIC_WORDS = {"this", "these", "that", "those", "here", "there"}
BOUNDARY_WORDS = {"next", "also"}
BOUNDARY_PHRASES = (("and", "on"),)


def _norm(word: str) -> str:
    return re.sub(r"[^a-z']", "", word.lower())


def gaze_context(records: Iterable[GazeRecord], start_ms: int, end_ms: int, lead_ms: int) -> list[GazeRecord]:
    """The records overlapping [start_ms - lead_ms, end_ms], in time order.

    A record that only touches the window's edge (ends exactly at its start)
    is outside: it has no time in the window."""
    if end_ms < start_ms:
        raise ValueError("the utterance ends before it starts")
    if lead_ms < 0:
        raise ValueError("lead_ms must be non-negative")
    lo = start_ms - lead_ms
    return sorted(
        (r for r in records if (r.end_ms > lo and r.start_ms < end_ms) or (r.start_ms == r.end_ms and lo <= r.start_ms <= end_ms)),
        key=lambda r: (r.start_ms, r.end_ms, r.source, r.ref),
    )


def _overlap(r: GazeRecord, lo: int, hi: int) -> int:
    return max(0, min(r.end_ms, hi) - max(r.start_ms, lo))


def word_role(words: Sequence[Mapping[str, Any]], i: int) -> str | None:
    w = _norm(words[i]["word"])
    if w in DEICTIC_WORDS:
        return "deictic"
    if w in BOUNDARY_WORDS:
        return "boundary"
    for phrase in BOUNDARY_PHRASES:
        if w == phrase[0] and all(
            i + k < len(words) and _norm(words[i + k]["word"]) == phrase[k] for k in range(1, len(phrase))
        ):
            return "boundary"
    return None


def record_for_moment(records: Iterable[GazeRecord], start_ms: int, end_ms: int, lead_ms: int) -> GazeRecord | None:
    lo = start_ms - lead_ms
    best, best_key = None, None
    for r in records:
        ov = _overlap(r, lo, end_ms)
        if ov <= 0:
            continue
        key = (ov * r.quality, r.start_ms, r.ref)
        if best_key is None or key > best_key:
            best, best_key = r, key
    return best


def pair_utterance(
    records: Iterable[GazeRecord], words_fixture: Mapping[str, Any], lead_ms: int, config: EyeTrackingConfig | None = None
) -> dict[str, Any]:
    """The utterance's gaze context and the anchor of each deictic word and
    item boundary, with whether that anchor would be applied or offered as a
    choice (min_anchor_quality)."""
    config = config or EyeTrackingConfig(enabled=True)
    utt = words_fixture["utterance"]
    words = list(words_fixture["words"])
    for i, w in enumerate(words):
        if not utt["start_ms"] <= w["start_ms"] <= w["end_ms"] <= utt["end_ms"]:
            raise ValueError(f"word {i} ({w['word']!r}) lies outside the utterance or ends before it starts")
    context = gaze_context(records, utt["start_ms"], utt["end_ms"], lead_ms)
    anchors = []
    for i, w in enumerate(words):
        role = word_role(words, i)
        if role is None:
            continue
        rec = record_for_moment(context, w["start_ms"], w["end_ms"], lead_ms)
        anchors.append(
            {
                "word": w["word"],
                "index": i,
                "role": role,
                "start_ms": w["start_ms"],
                "ref": rec.ref if rec else None,
                "source": rec.source if rec else None,
                "quality": rec.quality if rec else None,
                "decision": anchor_decision(rec.quality, config) if rec else "no_anchor",
            }
        )
    return {
        "window": {"start_ms": utt["start_ms"] - lead_ms, "end_ms": utt["end_ms"], "lead_ms": lead_ms},
        "context": [r.to_json() for r in context],
        "anchors": anchors,
    }
