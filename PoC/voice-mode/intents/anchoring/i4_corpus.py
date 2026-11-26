#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-I4's pre-registered corpus: a fixture task-details page, synthetic
interaction traces (selection, cursor, viewport) and anchored feedback items,
each with its correct anchor.

    python3 i4_corpus.py            # (re)write corpus/i4-page.json, i4-corpus.json, i4-manifest.json
    python3 i4_corpus.py --check    # exit 1 unless the committed files equal a regeneration

This generator is part of the pre-registration (brief-i4): the manifest
records its sha256, the seed and every parameter below, and the checker
regenerates the corpus from it and compares byte for byte.

## Why a DOM-free geometric page

The baseline signals reach the anchoring step already mapped to semantic
objects: the WebUI's hit test turns a selection, the pointer and the
viewport into the `data-ah-ref` of the element under them (Eye-Tracking.md
"Capture and hit-testing"). What decides which object each signal names is
the page's vertical layout and where the user scrolled, pointed and
selected, not how a browser paints it. So the page is a single scrolling
column of objects, each with a top line `y` and a `height` in lines, and the
viewport is a 40-line window onto it. No browser runs, so the fleet's
browser policy does not arise, and the traces are exactly reproducible.
What this leaves out: the review sidebar's own scroll container beside the
diff, horizontal position (two buttons on one row) and nested objects (a
line range inside a hunk); the page has none of them.

## The behaviour model (how the traces are generated)

Each session is one visit to the page: it loads scrolled to the top, with no
selection and the pointer off the content. The user then gives
ITEMS_PER_SESSION spoken feedback items on distinct targets, in page order
in P_IN_ORDER of the sessions and in random order otherwise. Before each
item there is a pause (PAUSE_MS) in which the user acts, and the item is
then spoken for SPEAK_MS. For each item, independently:

- **Scroll.** If the target already shows at least half of what can show
  (min(height, viewport)), the user stays put with P_STAY_IF_VISIBLE;
  otherwise they scroll so the target is in view at a uniformly random
  position (a target taller than the viewport: the viewport at a random
  offset inside it). While speaking, with P_READ_ON, they scroll on by
  READ_ON_LINES lines (reading ahead while talking).
- **Pointer** (the `cursor` signal: the object under the mouse pointer, or
  the caret where there is one). With P_POINT it moves onto a random line of
  the target's visible part; with P_AWAY it leaves the content (nothing
  under it); otherwise it stays parked where it is on the screen, so after a
  scroll it names whatever object is now under it.
- **Selection.** With P_SELECT the user selects text in the target (the drag
  ends there, so the pointer is on the target too); with P_CLEAR a click
  clears the selection; otherwise the selection stays as it was, possibly on
  an earlier item's target and possibly scrolled out of view (a browser
  keeps a selection when the page scrolls).

Each action happens at a uniformly random time between ACT_FROM_MS after the
previous item ends and a quarter into the item's speech (scrolling ends
before speech starts, and pointing and selecting follow the scroll), so a pointer or selection sometimes arrives only
while the item is being said. The `viewport` signal names the object under
the viewport's centre line. A signal's event is written only when the object
it names changes, as a front-end would report it.

**These probabilities are assumptions, not measurements of users.** The
accuracies measured on these traces describe the anchoring rule under this
model; the per-behaviour breakdown in the export lets a reader re-weight
them. Every number here is pre-registered before any accuracy is computed.

Randomness: only `random.Random(SEED).random()` is used, and every draw is
derived from it here, so the corpus does not depend on how a Python version
implements choice() or uniform().
"""

from __future__ import annotations

import argparse
import hashlib
import json
import random
import sys
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
CORPUS_DIR = HERE / "corpus"
PAGE_PATH = CORPUS_DIR / "i4-page.json"
CORPUS_PATH = CORPUS_DIR / "i4-corpus.json"
MANIFEST = CORPUS_DIR / "i4-manifest.json"

MANIFEST_SCHEMA = "voice-poc.vuc-i4.manifest.v1"
CORPUS_SCHEMA = "voice-poc.vuc-i4.corpus.v1"
PAGE_SCHEMA = "voice-poc.vuc-i4.page.v1"
SESSION_ID = "sess-vuc-i4"
PAGE_ID = "task-details/task-i4"

SEED = 20261125
SESSIONS = 12
ITEMS_PER_SESSION = 6
VIEWPORT_LINES = 40

P_IN_ORDER = 0.7
P_STAY_IF_VISIBLE = 0.5
P_READ_ON = 0.3
READ_ON_LINES = (5, 20)
P_POINT = 0.45
P_AWAY = 0.20  # parked: the remaining 0.35
P_SELECT = 0.25
P_CLEAR = 0.10  # unchanged: the remaining 0.65
PAUSE_MS = (2500, 6000)
SPEAK_MS = (2000, 6000)
ACT_FROM_MS = 200
SCROLL_BEFORE_SPEECH_MS = 500
SESSION_LEAD_MS = 1000
SESSION_TAIL_MS = 1000

# The fixture task-details page, top to bottom: the task header, the agent's
# report, the review actions, then the diff viewer (RS-AREQ20) with hunks of
# several files and two expanded context ranges. (ref, kind, label, height in
# lines, resolver lines or None for a UI element). Heights cover the
# Measurements' 1, 3, 10 and 30-line objects and the sizes between.
PAGE_OBJECTS: tuple[tuple[str, str, str, int, int | None], ...] = (
    ("ui:task-header", "ui_element", "Task header", 3, None),
    ("report:summary-p1", "report", "report, paragraph 1", 4, 4),
    ("report:summary-p2", "report", "report, paragraph 2", 6, 6),
    ("report:summary-p3", "report", "report, paragraph 3", 3, 3),
    ("report:summary-p4", "report", "report, paragraph 4", 8, 8),
    ("ui:approve", "ui_element", "Approve button", 2, None),
    ("hunk:call-1", "diff_hunk", "call.rs hunk 1", 12, 12),
    ("hunk:call-2", "diff_hunk", "call.rs hunk 2", 1, 1),
    ("crates/ah-voice/src/call.rs:61-100", "code", "call.rs 61-100", 40, 40),
    ("hunk:call-3", "diff_hunk", "call.rs hunk 3", 10, 10),
    ("hunk:call-4", "diff_hunk", "call.rs hunk 4", 3, 3),
    ("hunk:call-5", "diff_hunk", "call.rs hunk 5", 25, 25),
    ("hunk:session-1", "diff_hunk", "session.rs hunk 1", 6, 6),
    ("hunk:session-2", "diff_hunk", "session.rs hunk 2", 30, 30),
    ("hunk:session-3", "diff_hunk", "session.rs hunk 3", 1, 1),
    ("hunk:session-4", "diff_hunk", "session.rs hunk 4", 8, 8),
    ("hunk:config-1", "diff_hunk", "config.rs hunk 1", 3, 3),
    ("hunk:config-2", "diff_hunk", "config.rs hunk 2", 15, 15),
    ("crates/ah-voice/src/config.rs:40-59", "code", "config.rs 40-59", 20, 20),
    ("hunk:config-3", "diff_hunk", "config.rs hunk 3", 4, 4),
    ("hunk:spec-1", "diff_hunk", "Voice-Channel.md hunk 1", 10, 10),
    ("hunk:spec-2", "diff_hunk", "Voice-Channel.md hunk 2", 20, 20),
    ("hunk:spec-3", "diff_hunk", "Voice-Channel.md hunk 3", 2, 2),
    ("hunk:test-1", "diff_hunk", "call_test.rs hunk 1", 30, 30),
    ("hunk:test-2", "diff_hunk", "call_test.rs hunk 2", 5, 5),
    ("hunk:test-3", "diff_hunk", "call_test.rs hunk 3", 1, 1),
    ("hunk:test-4", "diff_hunk", "call_test.rs hunk 4", 12, 12),
    ("hunk:ci-1", "diff_hunk", "ci.yml hunk 1", 7, 7),
    ("hunk:ci-2", "diff_hunk", "ci.yml hunk 2", 3, 3),
    ("ui:request-changes", "ui_element", "Request changes button", 2, None),
)

# Feedback texts by kind; the text plays no part in the measurement (the
# anchor comes from the signals alone), it makes the items read as feedback.
TEXTS = {
    "report": ("This claim needs a test behind it.", "Say which host this ran on.", "This is out of date now."),
    "ui_element": ("This should say merge, not approve.", "Move this out of the way."),
    "diff_hunk": (
        "This retry loop never backs off.",
        "Rename this helper to backoff delay.",
        "Log the error before returning.",
        "This should be behind the config flag.",
        "Drop this, it is dead code.",
        "Add a test for the empty case.",
    ),
    "code": ("This whole block can go.", "Explain why this is safe."),
}

# The metric definitions the measurement must follow (i4_measure.py); the
# checker compares the export's copy with this one.
PREREG: dict[str, Any] = {
    "items": SESSIONS * ITEMS_PER_SESSION,
    "min_items": 60,
    "threshold": "none: no pass/fail; each figure is reported with its 95 % CI (approved 2026-11-25 by Zahary Karadjov)",
    "weights": {"selection": 0.7, "cursor": 0.5, "viewport": 0.2},
    "weights_source": "Eye-Tracking.md 'How quality is computed' class defaults, as gaze/quality.py has them",
    "lead_ms": 800,
    "min_anchor_quality": 0.5,
    "moment": "an item's moment is [item start - lead_ms, item end], the E1 pairing rule for a word applied to the item's span",
    "records": "the traces are replayed by gaze/replay.py with eye tracking disabled, so the baseline signals give the records, with gaze/quality.py's quality (hit rate x dwell factor)",
    "per_signal": "a signal's anchor is its record with the highest overlap-with-the-moment x quality (ties: later start, then ref); none overlapping: no anchor, counted wrong",
    "combinations": {
        "object_score": "PRIMARY, Consumers item 3 'the best-scoring object of its moment': each object's score is the sum over every baseline record on it of overlap-with-the-moment x quality; the highest wins (ties: ref)",
        "record_score": "the E1 PoC's word alignment (gaze/pairing.py record_for_moment) over all baseline records: the single record with the highest overlap x quality",
        "preference_order": "Voice-Dictation-Intents 'Anchoring Feedback' order: the first of selection, cursor, viewport that has a record in the moment, then that signal's anchor",
    },
    "correct": "an item is correct when its anchor's ref is the item's target_ref; an anchor below min_anchor_quality is counted by its top choice and also reported as offered",
    "decision_quality": "the applied/offered decision uses the anchor's quality: the chosen record's (per signal, record_score, preference_order) or the highest quality among the records on the chosen object (object_score)",
    "accuracy": "correct / items, with a Wilson 95 % score interval (z = 1.959964); items within a session share state, so the interval treats them as independent, which it understates",
    "breakdown": "accuracy per pointer behaviour and per selection behaviour, so the behaviour model's probabilities can be re-weighted",
}


class _Draws:
    """Every random quantity, derived from Random.random() alone."""

    def __init__(self, seed: int):
        self._rng = random.Random(seed)

    def u(self) -> float:
        return self._rng.random()

    def uniform_int(self, lo: int, hi: int) -> int:
        """An integer in [lo, hi]."""
        if hi < lo:
            raise ValueError(f"empty range [{lo}, {hi}]")
        return lo + min(hi - lo, int(self.u() * (hi - lo + 1)))

    def pick_distinct(self, n: int, k: int) -> list[int]:
        """k distinct indices of range(n), by a partial Fisher-Yates shuffle."""
        idx = list(range(n))
        for i in range(k):
            j = self.uniform_int(i, n - 1)
            idx[i], idx[j] = idx[j], idx[i]
        return idx[:k]


def build_page() -> dict[str, Any]:
    """The page fixture: FixtureResolver's format (gaze/gaze_record.py), with
    each object's geometry (y, height) beside it."""
    objects, y = [], 0
    for ref, kind, label, height, lines in PAGE_OBJECTS:
        o: dict[str, Any] = {"ref": ref, "kind": kind, "label": label, "y": y, "height": height}
        if lines is not None:
            o["lines"] = lines
        objects.append(o)
        y += height
    return {
        "schema": PAGE_SCHEMA,
        "description": "VUC-I4's fixture task-details page: one scrolling column of semantic objects, top line y and height in lines (i4_corpus.py explains why it is geometric).",
        "viewport_lines": VIEWPORT_LINES,
        "page_lines": y,
        "sessions": {SESSION_ID: {"pages": {PAGE_ID: {"objects": objects}}}},
    }


def page_objects(page: dict[str, Any]) -> list[dict[str, Any]]:
    return page["sessions"][SESSION_ID]["pages"][PAGE_ID]["objects"]


def object_at(objects: list[dict[str, Any]], line: int) -> str | None:
    """The object whose lines include `line` (the hit test), or None."""
    for o in objects:
        if o["y"] <= line < o["y"] + o["height"]:
            return o["ref"]
    return None


def _visible(o: dict[str, Any], top: int) -> tuple[int, int]:
    return max(o["y"], top), min(o["y"] + o["height"], top + VIEWPORT_LINES)


def _scroll_to(d: _Draws, o: dict[str, Any], page_lines: int) -> int:
    h = o["height"]
    if h <= VIEWPORT_LINES:
        top = o["y"] - d.uniform_int(0, VIEWPORT_LINES - h)
    else:
        top = o["y"] + d.uniform_int(0, h - VIEWPORT_LINES)
    return max(0, min(page_lines - VIEWPORT_LINES, top))


class _Screen:
    """The page state a front-end would report from, and its events."""

    def __init__(self, objects: list[dict[str, Any]]):
        self.objects = objects
        self.top = 0
        self.pointer: int | None = None  # screen line of the pointer, None: off the content
        self.selection: str | None = None
        self.events: list[dict[str, Any]] = []
        self.named: dict[str, str | None] = {}

    def _emit(self, t: int) -> None:
        now = {
            "viewport": object_at(self.objects, self.top + VIEWPORT_LINES // 2),
            "cursor": None if self.pointer is None else object_at(self.objects, self.top + self.pointer),
            "selection": self.selection,
        }
        for signal in ("selection", "cursor", "viewport"):
            if signal not in self.named or self.named[signal] != now[signal]:
                self.events.append({"type": "baseline", "t_ms": t, "signal": signal, "ref": now[signal]})
                self.named[signal] = now[signal]

    def apply(self, t: int, action: tuple[str, Any]) -> None:
        kind, arg = action
        if kind == "scroll":
            self.top = arg
        elif kind == "pointer":
            self.pointer = arg
        elif kind == "selection":
            self.selection = arg
        else:
            raise ValueError(kind)
        self._emit(t)


def build_corpus(page: dict[str, Any], seed: int = SEED) -> dict[str, Any]:
    objects = page_objects(page)
    by_ref = {o["ref"]: o for o in objects}
    page_lines = page["page_lines"]
    targetable = [o for o in objects if o["ref"] != "ui:task-header"]
    d = _Draws(seed)
    sessions = []
    for s in range(SESSIONS):
        in_order = d.u() < P_IN_ORDER
        targets = [targetable[i] for i in d.pick_distinct(len(targetable), ITEMS_PER_SESSION)]
        if in_order:
            targets.sort(key=lambda o: o["y"])
        screen = _Screen(objects)
        screen._emit(0)
        prev_end = SESSION_LEAD_MS
        items = []
        for k, tgt in enumerate(targets):
            start = prev_end + d.uniform_int(*PAUSE_MS)
            end = start + d.uniform_int(*SPEAK_MS)
            act_lo, act_hi = prev_end + ACT_FROM_MS, start + (end - start) // 4
            actions: list[tuple[int, int, tuple[str, Any]]] = []  # (t, order, action)
            beh: dict[str, Any] = {}
            # Scroll.
            vis_a, vis_b = _visible(tgt, screen.top)
            shows = max(0, vis_b - vis_a) * 2 >= min(tgt["height"], VIEWPORT_LINES)
            if shows and d.u() < P_STAY_IF_VISIBLE:
                beh["scroll"] = "stay"
                new_top = screen.top
            else:
                beh["scroll"] = "scroll"
                new_top = _scroll_to(d, tgt, page_lines)
                t_scroll = d.uniform_int(act_lo, start - SCROLL_BEFORE_SPEECH_MS)
                actions.append((t_scroll, 0, ("scroll", new_top)))
                # The user points and selects only once the target is in view.
                act_lo = t_scroll
            # Pointer, placed against the scrolled-to view.
            r = d.u()
            va, vb = _visible(tgt, new_top)
            t_ptr = d.uniform_int(act_lo, act_hi)
            if r < P_POINT:
                beh["pointer"] = "point"
                actions.append((t_ptr, 1, ("pointer", d.uniform_int(va, vb - 1) - new_top)))
            elif r < P_POINT + P_AWAY:
                beh["pointer"] = "away"
                actions.append((t_ptr, 1, ("pointer", None)))
            else:
                beh["pointer"] = "parked"
            # Selection.
            r = d.u()
            t_sel = d.uniform_int(act_lo, act_hi)
            if r < P_SELECT:
                beh["selection"] = "select"
                actions.append((t_sel, 2, ("selection", tgt["ref"])))
                actions.append((t_sel, 3, ("pointer", d.uniform_int(va, vb - 1) - new_top)))
            elif r < P_SELECT + P_CLEAR:
                beh["selection"] = "clear"
                actions.append((t_sel, 2, ("selection", None)))
            else:
                beh["selection"] = "keep"
            # Reading on while speaking.
            if d.u() < P_READ_ON:
                beh["read_on"] = True
                on = d.uniform_int(*READ_ON_LINES)
                t_on = d.uniform_int(start, end)
                actions.append((t_on, 4, ("scroll", max(0, min(page_lines - VIEWPORT_LINES, new_top + on)))))
            else:
                beh["read_on"] = False
            for t, _, act in sorted(actions, key=lambda a: (a[0], a[1])):
                screen.apply(t, act)
            kind = by_ref[tgt["ref"]]["kind"]
            texts = TEXTS[kind]
            items.append(
                {
                    "id": f"s{s + 1:02d}-i{k + 1}",
                    "start_ms": start,
                    "end_ms": end,
                    "text": texts[d.uniform_int(0, len(texts) - 1)],
                    "target_ref": tgt["ref"],
                    "target_height": tgt["height"],
                    "behaviour": beh,
                }
            )
            prev_end = end
        trace = {
            "schema": "ah.gaze.trace.v1",
            "description": f"VUC-I4 synthetic session {s + 1}: baseline signals only (i4_corpus.py's behaviour model)",
            "session_id": SESSION_ID,
            "page_id": PAGE_ID,
            "start_ms": 0,
            "end_ms": prev_end + SESSION_TAIL_MS,
            "config": {"enabled": False, "lead_ms": PREREG["lead_ms"], "min_anchor_quality": PREREG["min_anchor_quality"]},
            "sources": [],
            "events": screen.events,
        }
        sessions.append({"session": s + 1, "in_order": in_order, "trace": trace, "items": items})
    return {"schema": CORPUS_SCHEMA, "seed": seed, "sessions": sessions}


def dumps(obj: Any) -> bytes:
    return (json.dumps(obj, indent=1, sort_keys=True, ensure_ascii=False) + "\n").encode()


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def generator_params() -> dict[str, Any]:
    return {
        "seed": SEED,
        "sessions": SESSIONS,
        "items_per_session": ITEMS_PER_SESSION,
        "viewport_lines": VIEWPORT_LINES,
        "p_in_order": P_IN_ORDER,
        "p_stay_if_visible": P_STAY_IF_VISIBLE,
        "p_read_on": P_READ_ON,
        "read_on_lines": list(READ_ON_LINES),
        "p_point": P_POINT,
        "p_away": P_AWAY,
        "p_select": P_SELECT,
        "p_clear": P_CLEAR,
        "pause_ms": list(PAUSE_MS),
        "speak_ms": list(SPEAK_MS),
        "act_from_ms": ACT_FROM_MS,
        "scroll_before_speech_ms": SCROLL_BEFORE_SPEECH_MS,
    }


def build_all() -> tuple[bytes, bytes, bytes]:
    """The page, corpus and manifest files' bytes."""
    page = build_page()
    page_b = dumps(page)
    corpus_b = dumps(build_corpus(page))
    manifest = {
        "schema": MANIFEST_SCHEMA,
        "milestone": "VUC-I4 (milestones/2026-11-21-Voice-Use-Cases.milestones.org)",
        "page": {"path": "corpus/i4-page.json", "sha256": sha256(page_b)},
        "corpus": {"path": "corpus/i4-corpus.json", "sha256": sha256(corpus_b)},
        "generator": {"path": "i4_corpus.py", "sha256": sha256(Path(__file__).read_bytes()), "params": generator_params()},
        "prereg": PREREG,
    }
    return page_b, corpus_b, dumps(manifest)


def manifest_problems(manifest: dict[str, Any], page_b: bytes, corpus_b: bytes, generator_b: bytes) -> list[str]:
    """What is wrong with a manifest against the given files and this generator."""
    problems = []
    want_page, want_corpus, want_manifest = build_all()
    if page_b != want_page:
        problems.append("the page file is not the generator's")
    if corpus_b != want_corpus:
        problems.append("the corpus file is not the generator's regeneration")
    if manifest.get("page", {}).get("sha256") != sha256(page_b):
        problems.append("the manifest's page sha256 is not the page file's")
    if manifest.get("corpus", {}).get("sha256") != sha256(corpus_b):
        problems.append("the manifest's corpus sha256 is not the corpus file's")
    if manifest.get("generator", {}).get("sha256") != sha256(generator_b):
        problems.append("the manifest's generator sha256 is not i4_corpus.py's")
    if json.loads(want_manifest) != manifest:
        problems.append("the manifest is not the generator's")
    n = sum(len(s["items"]) for s in json.loads(corpus_b)["sessions"])
    if n != PREREG["items"] or n < PREREG["min_items"]:
        problems.append(f"{n} items; {PREREG['items']} registered, at least {PREREG['min_items']}")
    return problems


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--check", action="store_true", help="compare the committed files with a regeneration")
    args = ap.parse_args(argv)
    page_b, corpus_b, manifest_b = build_all()
    if args.check:
        try:
            got = [p.read_bytes() for p in (PAGE_PATH, CORPUS_PATH, MANIFEST)]
        except OSError as e:
            print(f"FAIL: {e}")
            return 1
        problems = manifest_problems(json.loads(got[2]), got[0], got[1], Path(__file__).read_bytes())
        for p in problems:
            print(f"FAIL: {p}")
        return 1 if problems else 0
    CORPUS_DIR.mkdir(parents=True, exist_ok=True)
    for path, data in ((PAGE_PATH, page_b), (CORPUS_PATH, corpus_b), (MANIFEST, manifest_b)):
        path.write_bytes(data)
    print(f"wrote {PAGE_PATH.name}, {CORPUS_PATH.name}, {MANIFEST.name}; manifest sha256 {sha256(manifest_b)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
