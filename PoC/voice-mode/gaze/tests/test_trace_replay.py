# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The trace replay harness and utterance pairing (VUC-E1; Eye-Tracking.md
"Architecture", "Capture and hit-testing", "Pairing utterances with gaze").

    python3 -m unittest discover -s PoC/voice-mode/gaze/tests

Doubles, and why each is justified:
- The traces are synthetic (tests/fixtures/trace-review.json and the ones
  built below). The plan forbids real gaze in this track (Introduction: "Gaze
  is replayed from recorded or synthetic traces"), and there is no tracker
  or camera here. Each sample already holds the front-end's hit-test answer
  (a ref), which is exactly what a real front-end would keep: coordinates
  never leave it.
- The sources are FixtureAdapters declared in each trace (see
  test_source_detection.py); detection itself is the real code.
- The ref resolver is FixtureResolver over tests/fixtures/page-review.json
  (see test_gaze_record.py).
- The word timestamps are a fixture (tests/fixtures/words-review.json)
  instead of an ASR run: no microphone, and gpu-server-002's voice-stt is
  down; what is under test is the alignment of given timestamps.

The expected records of trace-review.json were derived by hand from the
quality formula (quality.py) before being written to
trace-review.expected.json:
  call.rs 120-134: 1000-1600, dwell 600, conf 0.9 -> 0.8 x 1.0 x 0.9 = 0.72
  hunk 7c1e: 1750-2300 less a 100 ms excursion, dwell 450, conf 0.8
             -> 0.8 x (0.5 + 0.5 x 450/500) x 0.8 = 0.608
  the gaze-record section: 2400-3400, dwell 1000, scrolled, no conf -> 0.8
"""

from __future__ import annotations

import copy
import json
import unittest

from gaze_test_log import LoggedTestCase, fixture

from gaze_record import FixtureResolver, ResolutionContext, validate_context
from pairing import gaze_context, pair_utterance, record_for_moment
from replay import TraceError, replay
from sources import EyeTrackingConfig

CALL = "crates/ah-voice/src/call.rs:120-134"
CALL_ALL = "crates/ah-voice/src/call.rs:1-60"
HUNK = "hunk:7c1e"
SPEC = "specs/Eye-Tracking.md#the-gaze-record"
REPORT = "report:summary-p2"
UI = "ui:approve"
CTX = ResolutionContext("sess-fixture-1", "review/task-42")

TRACKER = {"name": "tracker", "class": "dedicated_tracker", "needs_calibration": True, "calibration_current": True}
CAM = {"name": "cam", "class": "webcam", "needs_calibration": True, "calibration_current": True}


def trace(events, sources=(TRACKER,), end_ms=4000, config=None):
    t = {
        "schema": "ah.gaze.trace.v1",
        "session_id": CTX.session_id,
        "page_id": CTX.page_id,
        "start_ms": 0,
        "end_ms": end_ms,
        "sources": [dict(s) for s in sources],
        "events": events,
    }
    if config is not None:
        t["config"] = config
    return t


def run(source, ref, a, b, every=50, **extra):
    return {"type": "samples", "source": source, "ref": ref, "from_ms": a, "to_ms": b, "every_ms": every, **extra}


def brief(result):
    """(source class, ref, start, end, dwell, scrolled, quality) per record."""
    return [(r.source, r.ref, r.start_ms, r.end_ms, r.dwell_ms, r.scrolled, r.quality) for r in result.records]


def timeline(result):
    return [(s.source or "baseline", s.start_ms, s.end_ms) for s in result.segments]


class TraceReplayTest(LoggedTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.resolver = FixtureResolver.from_json(fixture("page-review.json"))

    def replay(self, t, config=None):
        result = replay(t, self.resolver, config)
        self.log("segments", [s.to_json() for s in result.segments])
        self.log("records", [r.to_json() for r in result.records])
        # Whatever the replay emits must pass the context rules too.
        validate_context([r.to_json() for r in result.records], self.resolver, CTX)
        return result

    def test_vuc_e1_trace_replay(self):
        """A replayed trace gives the expected records, the same every time."""
        t = fixture("trace-review.json")
        expected = fixture("trace-review.expected.json")
        result = self.replay(t)
        got = result.to_json()
        self.assertEqual(got["segments"], expected["segments"])
        self.assertEqual(got["records"], expected["records"])
        self.assertEqual(
            brief(result),
            [
                ("dedicated_tracker", CALL, 1000, 1600, 600, False, 0.72),
                ("dedicated_tracker", HUNK, 1750, 2300, 450, False, 0.608),
                ("dedicated_tracker", SPEC, 2400, 3400, 1000, True, 0.8),
            ],
        )
        # Deterministic: a second replay, and one of the events in reverse
        # order (no two events share an instant and priority), give the same JSON.
        again = json.dumps(replay(copy.deepcopy(t), self.resolver).to_json(), sort_keys=True)
        self.assertEqual(json.dumps(got, sort_keys=True), again)
        shuffled = dict(t, events=list(reversed(t["events"])))
        self.assertEqual(json.dumps(replay(shuffled, self.resolver).to_json(), sort_keys=True), again)

        # Pairing with the utterance's span plus lead_ms, by word timestamps.
        pairing = pair_utterance(result.records, fixture("words-review.json"), 800, EyeTrackingConfig(enabled=True))
        self.log("pairing", pairing)
        self.assertEqual(pairing, expected["pairing"])
        self.assertEqual(pairing["window"], {"start_ms": 1200, "end_ms": 3600, "lead_ms": 800})
        self.assertEqual(
            [(a["word"], a["role"], a["ref"], a["decision"]) for a in pairing["anchors"]],
            [("this", "deictic", HUNK, "apply"), ("and", "boundary", SPEC, "apply"), ("here", "deictic", SPEC, "apply")],
        )

    def test_empty_trace(self):
        """Edge case: an empty trace gives no records, with or without sources."""
        r = self.replay(trace([]))
        self.assertEqual(r.records, ())
        self.assertEqual(timeline(r), [("tracker", 0, 4000)])
        r = self.replay(trace([], sources=()))
        self.assertEqual(r.records, ())
        self.assertEqual(timeline(r), [("baseline", 0, 4000)])
        r = self.replay(trace([], sources=(), end_ms=0))
        self.assertEqual((r.records, timeline(r)), ((), [("baseline", 0, 0)]))

    def test_overlapping_records(self):
        """Edge case: overlapping records. A short excursion inside a fixation
        does not produce a record of its own that overlaps it; a gap longer
        than the excursion bound ends the fixation; baseline signals that hold
        at the same time give overlapping records, which are allowed."""
        r = self.replay(
            trace(
                [
                    run("tracker", HUNK, 1000, 1300),
                    {"type": "sample", "t_ms": 1350, "source": "tracker", "ref": UI},
                    {"type": "sample", "t_ms": 1400, "source": "tracker", "ref": None},
                    run("tracker", HUNK, 1450, 1700),
                    # A 250 ms excursion is a look elsewhere: a new record.
                    run("tracker", REPORT, 1750, 1950),
                    run("tracker", HUNK, 2000, 2300),
                ]
            )
        )
        self.assertEqual(
            [(x[1], x[2], x[3], x[4]) for x in brief(r)],
            [(HUNK, 1000, 1700, 550), (REPORT, 1750, 1950, 200), (HUNK, 2000, 2300, 300)],
        )
        # The baseline: selection and viewport hold at once.
        r = self.replay(
            trace(
                [
                    {"type": "baseline", "t_ms": 0, "signal": "selection", "ref": CALL_ALL},
                    {"type": "baseline", "t_ms": 500, "signal": "viewport", "ref": SPEC},
                    {"type": "baseline", "t_ms": 1500, "signal": "selection", "ref": None},
                    {"type": "baseline", "t_ms": 2000, "signal": "cursor", "ref": CALL},
                ],
                end_ms=3000,
            ),
            EyeTrackingConfig(enabled=False),
        )
        self.assertEqual(
            brief(r),
            [
                ("selection", CALL_ALL, 0, 1500, 1500, False, 0.7),
                ("viewport", SPEC, 500, 3000, 2500, False, 0.2),
                ("cursor", CALL, 2000, 3000, 1000, False, 0.5),
            ],
        )

    def test_scrolled_object(self):
        """Edge case: a scrolled object. Following an object while it scrolls is
        one fixation with scrolled = true; content scrolling past a still gaze
        is no fixation at all."""
        refs = [CALL, HUNK, REPORT, UI, CALL_ALL, SPEC]
        past = [{"type": "sample", "t_ms": 2000 + 50 * i, "source": "tracker", "ref": refs[i % 6], "scrolled": True} for i in range(8)]
        r = self.replay(
            trace(
                [run("tracker", SPEC, 1000, 1200), run("tracker", SPEC, 1250, 1500, scrolled=True)]
                + past
                + [run("tracker", REPORT, 2450, 2850)]
            )
        )
        self.assertEqual(
            brief(r),
            [
                ("dedicated_tracker", SPEC, 1000, 1500, 500, True, 0.8),
                ("dedicated_tracker", REPORT, 2450, 2850, 400, False, 0.72),
            ],
        )

    def test_stale_calibration(self):
        """Edge case: a stale calibration halves the quality of the records it
        covers, and does not re-run detection."""
        r = self.replay(
            trace(
                [
                    run("tracker", HUNK, 1000, 1400),
                    {"type": "calibration", "t_ms": 1500, "source": "tracker", "current": False},
                    run("tracker", SPEC, 1600, 2000),
                    {"type": "calibration", "t_ms": 2100, "source": "tracker", "current": True},
                    run("tracker", CALL, 2200, 2600),
                    run("tracker", REPORT, 2700, 3100),
                    {"type": "calibration", "t_ms": 2900, "source": "tracker", "current": False},
                ],
                sources=(TRACKER, CAM),
            )
        )
        self.assertEqual(timeline(r), [("tracker", 0, 4000)])
        self.assertEqual([(x[1], x[6]) for x in brief(r)], [(HUNK, 0.72), (SPEC, 0.36), (CALL, 0.72), (REPORT, 0.36)])
        # A trace whose tracker starts stale: detection picks by expected
        # quality (0.4 for the stale tracker, against the webcam's 0.4: the
        # class order breaks the tie for the tracker).
        stale = dict(TRACKER, calibration_current=False)
        r = self.replay(trace([run("tracker", HUNK, 1000, 1400)], sources=(stale, CAM)))
        self.assertEqual(r.segments[0].source, "tracker")
        self.assertEqual(brief(r)[0][6], 0.36)

    def test_source_disappears_mid_trace(self):
        """Edge case: a source disappearing mid-trace. The tracker is lost
        during a fixation: the fixation ends at its last sample, the webcam
        takes over, then the baseline when the webcam goes too, and the
        tracker again when it comes back."""
        r = self.replay(
            trace(
                [
                    {"type": "baseline", "t_ms": 0, "signal": "selection", "ref": CALL_ALL},
                    {"type": "baseline", "t_ms": 0, "signal": "viewport", "ref": SPEC},
                    run("cam", REPORT, 1000, 1400, every=100, confidence=0.5),  # ignored: the tracker is chosen
                    run("tracker", HUNK, 1000, 1400),
                    {"type": "source_lost", "t_ms": 1420, "source": "tracker"},
                    run("tracker", HUNK, 1450, 1600),  # after the loss: ignored
                    run("cam", REPORT, 1500, 1900, every=100, confidence=0.8),
                    {"type": "source_lost", "t_ms": 2000, "source": "cam"},
                    {"type": "baseline", "t_ms": 2500, "signal": "selection", "ref": UI},
                    {"type": "source_found", "t_ms": 3000, "source": "tracker"},
                    run("tracker", CALL, 3000, 3500),
                ],
                sources=(TRACKER, CAM),
            )
        )
        self.assertEqual(timeline(r), [("tracker", 0, 1420), ("cam", 1420, 2000), ("baseline", 2000, 3000), ("tracker", 3000, 4000)])
        self.assertEqual(
            brief(r),
            [
                ("dedicated_tracker", HUNK, 1000, 1400, 400, False, 0.72),
                ("webcam", REPORT, 1500, 1900, 400, False, 0.288),
                ("selection", CALL_ALL, 2000, 2500, 500, False, 0.7),
                ("viewport", SPEC, 2000, 3000, 1000, False, 0.2),
                ("selection", UI, 2500, 3000, 500, False, 0.7),
                ("dedicated_tracker", CALL, 3000, 3500, 500, False, 0.8),
            ],
        )
        self.assertIn("no gaze source is available", r.segments[2].reason)
        # A fixation cut short by the loss (under min_fixation_ms) is dropped.
        r = self.replay(trace([run("tracker", HUNK, 1000, 1050), {"type": "source_lost", "t_ms": 1060, "source": "tracker"}]))
        self.assertEqual((r.records, timeline(r)), ((), [("tracker", 0, 1060), ("baseline", 1060, 4000)]))

    def test_trace_refuses_coordinates_and_unknown_refs(self):
        cases = [
            ({"type": "sample", "t_ms": 10, "source": "tracker", "ref": HUNK, "x": 512, "y": 300}, "coordinate"),
            ({"type": "sample", "t_ms": 10, "source": "tracker", "ref": HUNK, "gaze_point": [1, 2]}, "coordinate"),
            ({"type": "sample", "t_ms": 10, "source": "tracker", "ref": HUNK, "frame": "..."}, "image"),
            ({"type": "sample", "t_ms": 10, "source": "tracker", "ref": "hunk:91aa"}, "not on page"),
            ({"type": "sample", "t_ms": 10, "source": "ghost", "ref": HUNK}, "unknown source"),
            ({"type": "sample", "t_ms": 9999, "source": "tracker", "ref": HUNK}, "outside the trace"),
            ({"type": "samples", "source": "tracker", "ref": HUNK, "from_ms": 5, "to_ms": 1, "every_ms": 1}, "to_ms"),
            ({"type": "baseline", "t_ms": 0, "signal": "gaze", "ref": HUNK}, "signal"),
            ({"type": "teleport", "t_ms": 0}, "unknown event type"),
            ({"type": "sample", "t_ms": 10, "source": "tracker", "ref": HUNK, "confidence": 2}, "confidence"),
        ]
        for event, needle in cases:
            with self.subTest(event=event), self.assertRaises(TraceError) as cm:
                replay(trace([event]), self.resolver)
            self.log(f"refused: {cm.exception}")
            self.assertIn(needle, str(cm.exception))
        with self.assertRaises(TraceError):
            replay(dict(trace([]), schema="ah.gaze.trace.v0"), self.resolver)
        with self.assertRaises(TraceError):
            replay(dict(trace([]), screenshot="s.png"), self.resolver)
        with self.assertRaises(TraceError):
            replay(trace([], sources=(dict(TRACKER, pixel_pitch=0.2),)), self.resolver)


class PairingTest(LoggedTestCase):
    def setUp(self) -> None:
        super().setUp()
        resolver = FixtureResolver.from_json(fixture("page-review.json"))
        self.records = replay(fixture("trace-review.json"), resolver).records

    def test_window_edges(self):
        # The window [2400 - 800, 2500] = [1600, 2500]: call.rs ends exactly at
        # 1600 (touching, excluded); the hunk and the spec overlap it.
        ctx = gaze_context(self.records, 2400, 2500, 800)
        self.log("context", [r.ref for r in ctx])
        self.assertEqual([r.ref for r in ctx], [HUNK, SPEC])
        # A record straddling the lead's start is kept whole, not clipped.
        ctx = gaze_context(self.records, 2000, 2100, 800)
        self.assertEqual([(r.ref, r.start_ms, r.dwell_ms) for r in ctx], [(CALL, 1000, 600), (HUNK, 1750, 450)])
        self.assertEqual(gaze_context(self.records, 5000, 6000, 800), [])
        self.assertEqual([r.ref for r in gaze_context(self.records, 1700, 1700, 0)], [])
        with self.assertRaises(ValueError):
            gaze_context(self.records, 10, 5, 0)
        with self.assertRaises(ValueError):
            gaze_context(self.records, 10, 50, -1)

    def test_anchors(self):
        # No record in a word's moment: no anchor.
        words = {
            "utterance": {"start_ms": 5000, "end_ms": 6000},
            "words": [{"word": "This,", "start_ms": 5100, "end_ms": 5200}, {"word": "also", "start_ms": 5300, "end_ms": 5400}],
        }
        out = pair_utterance(self.records, words, 800)
        self.log("no anchors", out)
        self.assertEqual([(a["role"], a["decision"]) for a in out["anchors"]], [("deictic", "no_anchor"), ("boundary", "no_anchor")])
        # Below min_anchor_quality: offered as a choice.
        out = pair_utterance(self.records, fixture("words-review.json"), 800, EyeTrackingConfig(enabled=True, min_anchor_quality=0.7))
        self.assertEqual([a["decision"] for a in out["anchors"]], ["offer_choice", "apply", "apply"])
        # "and" not followed by "on" is not a boundary.
        words = {"utterance": {"start_ms": 2000, "end_ms": 2400}, "words": [{"word": "and", "start_ms": 2000, "end_ms": 2100}]}
        self.assertEqual(pair_utterance(self.records, words, 800)["anchors"], [])
        # With no lead, "this" at 2050-2200 can only be the hunk.
        self.assertEqual(record_for_moment(self.records, 2050, 2200, 0).ref, HUNK)
        bad = {"utterance": {"start_ms": 2000, "end_ms": 2400}, "words": [{"word": "this", "start_ms": 1900, "end_ms": 2100}]}
        with self.assertRaises(ValueError):
            pair_utterance(self.records, bad, 800)


if __name__ == "__main__":
    unittest.main()
