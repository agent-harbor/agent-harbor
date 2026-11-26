# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The gaze record's validation (VUC-E1; Eye-Tracking.md "The gaze record").

    python3 -m unittest discover -s PoC/voice-mode/gaze/tests

Standard library only (no pytest in this directory's environment).

Doubles, and why each is justified:
- The ref resolver is FixtureResolver over tests/fixtures/page-review.json,
  standing in for the pages a front-end shows. The real resolver needs the
  REST server's session state (FES-M16, not built: no Rust builds in this
  track), and what is under test is the refusal rule, which takes any
  resolver.
"""

from __future__ import annotations

import copy
import unittest

from gaze_test_log import LoggedTestCase, fixture

from gaze_record import (
    FixtureResolver,
    GazeRecordRefused,
    ResolutionContext,
    classify_field_name,
    validate_context,
    validate_record,
)

CTX = ResolutionContext("sess-fixture-1", "review/task-42")
OTHER_PAGE = ResolutionContext("sess-fixture-1", "review/task-43")
OTHER_SESSION = ResolutionContext("sess-fixture-2", "review/task-42")

GOOD = {
    "start_ms": 1000,
    "end_ms": 1600,
    "ref": "crates/ah-voice/src/call.rs:120-134",
    "kind": "code",
    "label": "call.rs 120-134",
    "dwell_ms": 600,
    "scrolled": False,
    "source": "dedicated_tracker",
    "quality": 0.72,
}


class GazeRecordTest(LoggedTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.resolver = FixtureResolver.from_json(fixture("page-review.json"))

    def refused(self, record, code, ctx=CTX):
        with self.assertRaises(GazeRecordRefused) as cm:
            validate_record(record, self.resolver, ctx)
        self.log(f"refused {cm.exception.code}: {cm.exception.detail}")
        self.assertEqual(cm.exception.code, code, cm.exception.detail)

    def with_(self, **changes):
        r = copy.deepcopy(GOOD)
        r.update(changes)
        return r

    def test_vuc_e1_gaze_record_refuses_coordinates(self):
        """Records with coordinates or images are refused; the plain record is accepted."""
        ok = validate_record(GOOD, self.resolver, CTX)
        self.assertEqual(ok.to_json(), GOOD)
        self.log("accepted the plain record", ok.to_json())

        coordinate_fields = [
            {"x": 512, "y": 300},
            {"gaze_x": 0.41},
            {"screenY": 300},
            {"ScreenPoint": [512, 300]},
            {"point": {"x": 512, "y": 300}},
            {"bbox": [10, 20, 30, 40]},
            {"viewport_rect": "0,0,1440,900"},
            {"gazeDirection": [0.1, 0.2, 0.97]},
            {"lookAtPoint": [0.0, 0.1, 0.3]},
        ]
        for extra in coordinate_fields:
            with self.subTest(extra=extra):
                self.refused({**GOOD, **extra}, "coordinates")

        image_fields = [
            {"image": "iVBORw0KGgo="},
            {"frame": b"\x89PNG\r\n"},
            {"screenshot_url": "https://example.invalid/s.png"},
            {"thumbnail": "data:image/png;base64,iVBORw0KGgo="},
            {"camera_frame": [[0, 0, 0]]},
        ]
        for extra in image_fields:
            with self.subTest(extra=extra):
                self.refused({**GOOD, **extra}, "image")

        # Coordinates or images inside the record's own fields.
        self.refused(self.with_(label="x=512, y=300"), "coordinates")
        self.refused(self.with_(label="look at 512px"), "coordinates")
        self.refused(self.with_(ref="data:image/png;base64,iVBORw0KGgo="), "image")
        self.refused(self.with_(ref="https://example.invalid/shots/screen.png"), "image")
        self.refused(self.with_(ref="file:///tmp/frame.JPG?x=1"), "image")
        self.refused(self.with_(label=b"\x89PNG"), "image")
        self.refused(self.with_(quality=[0.1, 0.2]), "coordinates")
        # A coordinate field ranks ahead of a merely unknown one.
        self.refused({**GOOD, "confidence": 0.9, "x": 1}, "coordinates")

    def test_unresolvable_refs_are_refused(self):
        self.refused(self.with_(ref="crates/ah-voice/src/nowhere.rs:1-2"), "unresolvable_ref")
        # Resolvable on its own page and session only.
        self.refused(GOOD, "unresolvable_ref", ctx=OTHER_PAGE)
        self.refused(GOOD, "unresolvable_ref", ctx=OTHER_SESSION)
        hunk_43 = self.with_(ref="hunk:91aa", kind="diff_hunk", label="lib.rs hunk 1")
        self.assertEqual(validate_record(hunk_43, self.resolver, OTHER_PAGE).ref, "hunk:91aa")
        self.refused(hunk_43, "unresolvable_ref", ctx=CTX)
        self.refused(self.with_(kind="diff_hunk"), "kind_mismatch")

    def test_fields_and_values(self):
        self.refused({**GOOD, "confidence": 0.9}, "unknown_field")
        for name in GOOD:
            with self.subTest(missing=name):
                r = dict(GOOD)
                del r[name]
                self.refused(r, "missing_field")
        bad = [
            {"quality": 1.2},
            {"quality": -0.01},
            {"quality": float("nan")},
            {"quality": True},
            {"start_ms": -1},
            {"end_ms": 900},
            {"dwell_ms": 601},
            {"dwell_ms": -5},
            {"start_ms": 1000.5},
            {"scrolled": "yes"},
            {"kind": "image_region"},
            {"source": "eeg"},
            {"label": "   "},
            {"label": "L" * 121},
            {"ref": 42},
        ]
        for change in bad:
            with self.subTest(change=change):
                self.refused(self.with_(**change), "bad_value")
        self.refused(["not", "a", "record"], "bad_value")
        # Boundary values are accepted.
        for change in ({"quality": 0.0}, {"quality": 1}, {"dwell_ms": 0}, {"start_ms": 1600, "dwell_ms": 0}):
            with self.subTest(ok=change):
                validate_record(self.with_(**change), self.resolver, CTX)

    def test_field_name_classification(self):
        self.assertEqual(classify_field_name("key"), "unknown")
        self.assertEqual(classify_field_name("index"), "unknown")
        self.assertEqual(classify_field_name("confidence"), "unknown")
        self.assertEqual(classify_field_name("pos"), "coordinates")
        self.assertEqual(classify_field_name("video_blob"), "image")

    def test_overlapping_records_in_a_context(self):
        """Edge case: overlapping records. Two records of one gaze source may
        not overlap (gaze is at one place at a time); baseline signals may."""
        hunk = self.with_(start_ms=1500, end_ms=1900, dwell_ms=400, ref="hunk:7c1e", kind="diff_hunk", label="h")
        with self.assertRaises(GazeRecordRefused) as cm:
            validate_context([GOOD, hunk], self.resolver, CTX)
        self.log("refused", cm.exception.detail)
        self.assertIn("overlap", cm.exception.detail)
        # Touching is not overlapping.
        validate_context([GOOD, {**hunk, "start_ms": 1600, "dwell_ms": 300}], self.resolver, CTX)
        # A webcam record overlapping a tracker record (two sources) passes, and
        # so do overlapping baseline signals.
        sel = self.with_(source="selection", start_ms=0, end_ms=3000, dwell_ms=3000)
        view = self.with_(source="viewport", start_ms=500, end_ms=2500, dwell_ms=2000)
        cam = {**hunk, "source": "webcam"}
        out = validate_context([GOOD, cam, sel, view, {**sel, "start_ms": 100, "dwell_ms": 2900}], self.resolver, CTX)
        self.assertEqual([r.source for r in out], ["selection", "selection", "viewport", "dedicated_tracker", "webcam"])


if __name__ == "__main__":
    unittest.main()
