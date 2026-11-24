# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Source detection, selection and quality (VUC-E1; Eye-Tracking.md "Source
detection and selection", "Source classes", "How quality is computed",
"Configuration").

    python3 -m unittest discover -s PoC/voice-mode/gaze/tests

Doubles, and why each is justified:
- FixtureAdapter is a fake gaze source with a declared class, calibration,
  permission and (optionally) a measured hit-rate curve. This track has no
  eye tracker, camera or real gaze, by the plan's measurement rules (no
  camera, gaze only replayed); a real adapter's probe would report the same
  fields from hardware. The expected quality it reports is computed by the
  real quality.expected_quality, so only the hardware is faked.
"""

from __future__ import annotations

import unittest

from gaze_test_log import LoggedTestCase

from quality import (
    CLASS_DEFAULT_HIT_RATE,
    calibration_factor,
    confidence_factor,
    dwell_factor,
    expected_quality,
    hit_rate,
    measured_rate,
    record_quality,
)
from sources import EyeTrackingConfig, FixtureAdapter, anchor_decision, detect

ON = EyeTrackingConfig(enabled=True)


def fleet(**overrides):
    """A tracker, an OS gaze API and a webcam, all available and calibrated."""
    base = {
        "tracker": FixtureAdapter("tracker", "dedicated_tracker", needs_calibration=True, permission="vendor runtime"),
        "osgaze": FixtureAdapter("osgaze", "os_gaze", permission="OS entitlement"),
        "cam": FixtureAdapter("cam", "webcam", needs_calibration=True, permission="camera"),
    }
    for name, changes in overrides.items():
        for k, v in changes.items():
            setattr(base[name], k, v)
    return list(base.values())


class DetectionTest(LoggedTestCase):
    def test_vuc_e1_source_detection_picks_best(self):
        """Detection lists the fixture sources and picks the highest quality."""
        det = detect(fleet(), ON)
        self.log("detection", det.summary())
        self.assertEqual([c.status.name for c in det.candidates], ["tracker", "osgaze", "cam"])
        self.assertEqual([c.status.expected_quality for c in det.candidates], [0.8, 0.6, 0.4])
        self.assertEqual(det.chosen.name, "tracker")
        self.assertIn("highest expected quality", det.reason)
        summary = det.summary()
        self.assertEqual(summary["chosen"], "tracker")
        self.assertEqual(
            [(c["name"], c["permission"], c["calibration"]) for c in summary["candidates"]],
            [("tracker", "vendor runtime", "current"), ("osgaze", "OS entitlement", "not needed"), ("cam", "camera", "current")],
        )

        # The best unavailable source is listed (last) but not chosen.
        det = detect(fleet(tracker={"available": False}), ON)
        self.log("tracker unavailable", det.summary())
        self.assertEqual(det.chosen.name, "osgaze")
        self.assertEqual([c.status.name for c in det.candidates], ["osgaze", "cam", "tracker"])

        # A measured hit rate replaces the class default.
        det = detect(fleet(cam={"measured_curve": {1: 0.5, 10: 0.9, 30: 0.95}}), ON)
        self.log("measured webcam", det.summary())
        self.assertEqual(det.chosen.name, "cam")
        self.assertEqual(det.chosen.expected_quality, 0.9)

        # Nothing available: the baseline.
        det = detect(fleet(tracker={"available": False}, osgaze={"available": False}, cam={"available": False}), ON)
        self.assertTrue(det.uses_baseline)
        self.assertEqual(det.summary()["chosen"], "baseline")
        self.assertTrue(detect([], ON).uses_baseline)

    def test_stale_calibration_lowers_expected_quality(self):
        """Edge case: a stale calibration. The tracker's 0.8 halves to 0.4, so the
        OS gaze source (0.6) wins."""
        det = detect(fleet(tracker={"calibration_current": False}), ON)
        self.log("stale tracker", det.summary())
        self.assertEqual(det.chosen.name, "osgaze")
        tracker = next(c for c in det.candidates if c.status.name == "tracker")
        self.assertEqual(tracker.status.expected_quality, 0.4)
        self.assertEqual(det.summary()["candidates"][1]["calibration"], "stale")
        # A source that needs no calibration is never stale.
        self.assertEqual(expected_quality("os_gaze", needs_calibration=False, calibration_current=False), 0.6)

    def test_configuration_pins_or_turns_off(self):
        det = detect(fleet(), EyeTrackingConfig(enabled=True, source="webcam"))
        self.assertEqual(det.chosen.name, "cam")
        self.assertIn("pinned", det.reason)
        det = detect(fleet(cam={"available": False}), EyeTrackingConfig(enabled=True, source="webcam"))
        self.log("pinned but missing", det.summary())
        self.assertTrue(det.uses_baseline)
        self.assertIn("pinned source webcam is not available", det.reason)
        det = detect(fleet(), EyeTrackingConfig(enabled=True, source="off"))
        self.assertTrue(det.uses_baseline)
        self.assertIn("off", det.reason)
        # The spec's default is enabled = false (the user opts in).
        det = detect(fleet(), EyeTrackingConfig())
        self.assertTrue(det.uses_baseline)
        self.assertIn("not enabled", det.reason)
        # Two pinned-class adapters: the better one.
        two_cams = fleet() + [FixtureAdapter("cam2", "webcam", measured_curve={10: 0.55})]
        self.assertEqual(detect(two_cams, EyeTrackingConfig(enabled=True, source="webcam")).chosen.name, "cam2")

    def test_min_anchor_quality_and_ties(self):
        det = detect(fleet(), EyeTrackingConfig(enabled=True, min_anchor_quality=0.5))
        self.assertEqual([c.anchors for c in det.candidates], ["applied", "applied", "offered as a choice"])
        self.assertEqual(anchor_decision(0.5, ON), "apply")
        self.assertEqual(anchor_decision(0.4999, ON), "offer_choice")
        # A webcam below min_anchor_quality still beats the baseline.
        det = detect([FixtureAdapter("cam", "webcam")], EyeTrackingConfig(enabled=True, min_anchor_quality=0.9))
        self.assertEqual(det.chosen.name, "cam")
        # Equal expected quality: class order, then name; the same answer every time.
        tied = [
            FixtureAdapter("z-cam", "webcam", measured_curve={10: 0.8}),
            FixtureAdapter("b-tracker", "dedicated_tracker"),
            FixtureAdapter("a-tracker", "dedicated_tracker"),
        ]
        for order in (tied, tied[::-1], tied[1:] + tied[:1]):
            self.assertEqual(detect(order, ON).chosen.name, "a-tracker")
        with self.assertRaises(ValueError):
            detect([FixtureAdapter("a", "webcam"), FixtureAdapter("a", "os_gaze")], ON)
        with self.assertRaises(ValueError):
            FixtureAdapter("sel", "selection")

    def test_config_from_toml(self):
        self.assertEqual(EyeTrackingConfig.from_toml(""), EyeTrackingConfig())
        cfg = EyeTrackingConfig.from_toml(
            '[eye_tracking]\nenabled = true\nsource = "os_gaze"\nmin_anchor_quality = 0.65\nlead_ms = 500\n'
        )
        self.assertEqual(cfg, EyeTrackingConfig(True, "os_gaze", 0.65, 500))
        for bad in (
            'source = "tobii"',
            "min_anchor_quality = 1.5",
            "min_anchor_quality = true",
            "lead_ms = -1",
            "lead_ms = 0.5",
            'enabled = "yes"',
            "colour = 1",
        ):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                EyeTrackingConfig.from_toml("[eye_tracking]\n" + bad + "\n")


class QualityTest(LoggedTestCase):
    def test_class_defaults_and_scaling(self):
        self.assertEqual(CLASS_DEFAULT_HIT_RATE, {
            "dedicated_tracker": 0.8, "webcam": 0.4, "os_gaze": 0.6,
            "selection": 0.7, "cursor": 0.5, "viewport": 0.2,
        })  # fmt: skip
        self.assertEqual(dwell_factor(0), 0.5)
        self.assertEqual(dwell_factor(250), 0.75)
        self.assertEqual(dwell_factor(5000), 1.0)
        self.assertEqual(dwell_factor(-10), 0.5)
        self.assertEqual(confidence_factor([]), 1.0)
        self.assertAlmostEqual(confidence_factor([0.8, 0.6]), 0.7)
        self.assertEqual(confidence_factor([1.7]), 1.0)
        self.assertEqual(calibration_factor(True, False), 0.5)
        self.assertEqual(calibration_factor(False, False), 1.0)
        q = record_quality("dedicated_tracker", lines=10, dwell_ms=250, confidences=[0.8], needs_calibration=True)
        self.assertEqual(q, round(0.8 * 0.75 * 0.8, 4))
        stale = record_quality(
            "dedicated_tracker", lines=10, dwell_ms=250, confidences=[0.8], needs_calibration=True, calibration_current=False
        )
        self.assertEqual(stale, round(q / 2, 4))
        self.log("tracker quality, current and stale", [q, stale])

    def test_quality_is_clamped(self):
        for source in CLASS_DEFAULT_HIT_RATE:
            for dwell in (0, 1, 499, 500, 10**9):
                for conf in ([], [0.0], [1.0], [5.0], [-3.0]):
                    q = record_quality(source, lines=None, dwell_ms=dwell, confidences=conf, measured={source: {1: 7.0}})
                    self.assertTrue(0.0 <= q <= 1.0, (source, dwell, conf, q))
        self.assertEqual(measured_rate({1: float("nan")}, 3), 0.0)

    def test_measured_curve_by_object_height(self):
        curve = {1: 0.3, 3: 0.5, 10: 0.8, 30: 0.95}
        self.assertEqual([measured_rate(curve, n) for n in (None, 1, 2, 3, 9, 10, 29, 30, 300)],
                         [0.3, 0.3, 0.3, 0.5, 0.5, 0.8, 0.8, 0.95, 0.95])  # fmt: skip
        self.assertEqual(hit_rate("webcam", 3, {"webcam": curve}), 0.5)
        self.assertEqual(hit_rate("webcam", 3, {"dedicated_tracker": curve}), 0.4)
        with self.assertRaises(ValueError):
            hit_rate("eeg", 3)
        with self.assertRaises(ValueError):
            measured_rate({}, 3)


if __name__ == "__main__":
    unittest.main()
