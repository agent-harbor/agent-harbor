#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for the app-icon master and contact-sheet renderer (scripts/app_icon).

Run from the repository root: `just test-app-icon`, or
`python3 -m unittest scripts/app_icon/test_app_icon.py`.

No mocks: every test renders real pixels with Pillow and measures them.
milestones/App-Icon-Dock-Legibility.milestones.org names these tests.
"""

from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from scripts.app_icon import contact_sheet, icon as ai

HERE = Path(__file__).resolve().parent
ROUND3 = HERE / "candidates" / "r29-round3.json"

# The colouring shipped before operator request R29: electron-app/assets/icon.svg
# at agents 2db9f3aade. Its #40C6FF to #D9D9FE gradient, projected onto each
# dot centre, plus the one solid #00FFF7 dot (c2).
SHIPPED_BEFORE_R29 = ai.Colouring(
    key="shipped-before-r29", name="Shipped before R29", tile=None,
    dots=("#55C9FF", "#00FFF7", "#68CBFF", "#86CFFF", "#40C6FF", "#5ECAFF",
          "#98D1FE", "#B6D5FE", "#70CCFF", "#8ED0FE", "#ABD3FE", "#A0D2FE"),
)


class ContrastMathTest(unittest.TestCase):
    def test_wcag_reference_values(self):
        # Black on white is the WCAG maximum; identical colours the minimum.
        self.assertAlmostEqual(ai.contrast_ratio("#000000", "#FFFFFF"), 21.0, places=6)
        self.assertAlmostEqual(ai.contrast_ratio("#777777", "#777777"), 1.0, places=6)
        # #767676 on white is the well-known 4.54:1 AA threshold grey.
        self.assertAlmostEqual(ai.contrast_ratio("#767676", "#FFFFFF"), 4.54, places=2)

    def test_rejects_malformed_colours(self):
        with self.assertRaises(ValueError):
            ai.hex_rgb("#FFF")
        with self.assertRaises(ValueError):
            ai.Colouring(key="x", name="x", tile=None, dots=("#FFFFFF", "#000000", "#123456"))


class RenderTest(unittest.TestCase):
    def test_render_size_and_transparent_corner(self):
        c = ai.Colouring(key="t", name="t", tile=("#0F172A",), dots=("#FFFFFF",))
        img = ai.render(c, 64)
        self.assertEqual(img.size, (64, 64))
        self.assertEqual(img.mode, "RGBA")
        # Outside Apple's grid tile the icon is transparent.
        self.assertEqual(img.getpixel((0, 0))[3], 0)
        # The tile itself is opaque.
        self.assertEqual(img.getpixel((32, 10))[3], 255)

    def test_dot_centres_carry_the_dot_colour(self):
        c = ai.Colouring(key="t", name="t", tile=("#000000",), dots=("#FFFFFF",))
        img = ai.on_backdrop(ai.render(c, 512), "#000000")
        centres, field = ai.sample_points(c, 512)
        for x, y in centres:
            self.assertEqual(img.getpixel((int(x), int(y))), (255, 255, 255))
        for x, y in field:
            self.assertEqual(img.getpixel((int(x), int(y))), (0, 0, 0))

    def test_svg_has_twelve_dots(self):
        svg = ai.icon_svg(SHIPPED_BEFORE_R29)
        self.assertEqual(svg.count("<circle"), 12)
        self.assertTrue(svg.startswith("<svg"))


class ContactSheetTest(unittest.TestCase):
    def test_contact_sheet_renders_every_candidate(self):
        candidates = contact_sheet.load_candidates(ROUND3)
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            self.assertEqual(contact_sheet.main([str(ROUND3), str(out)]), 0)
            self.assertTrue((out / "contact-sheet.png").stat().st_size > 0)
            metrics = json.loads((out / "metrics.json").read_text())
            for c in candidates:
                self.assertIn(c.key, metrics)
                self.assertEqual(set(metrics[c.key]["mark_contrast_32px"]), set(ai.DOCKS))
                self.assertTrue((out / f"{c.key}.svg").exists())
                for px in contact_sheet.SIZES:
                    self.assertTrue((out / f"{c.key}-{px}.png").exists())
            # The tile-less baseline also gets its macOS 26 grey-tile row.
            self.assertIn("current-macos26", metrics)

    def test_shipped_icon_measures_below_threshold(self):
        # The problem the operator reported (R29, 2026-11-05): on a light Dock
        # the shipped icon's pastel dots are barely distinguishable from the
        # Dock behind them. The metric must show that clearly (1.36:1).
        measured = ai.dock_contrast(SHIPPED_BEFORE_R29, 32)
        self.assertLess(measured["light"], 2.0)
        # And inside the grey tile macOS 26 adds, in light appearance.
        jailed = ai.on_backdrop(
            ai.render_jailed(SHIPPED_BEFORE_R29, 32, ai.JAIL_TILES["light"]), ai.DOCKS["light"])
        self.assertLess(ai.mark_contrast(jailed, SHIPPED_BEFORE_R29, jailed=True), 2.0)

    def test_final_candidates_meet_aa_at_dock_size(self):
        # Every candidate offered to the operator in the final round is
        # legible at 32 px on both Docks.
        for c in contact_sheet.load_candidates(ROUND3):
            if c.tile is None:
                continue  # the shipped baseline, shown for comparison
            for dock, value in ai.dock_contrast(c, 32).items():
                with self.subTest(candidate=c.key, dock=dock):
                    self.assertGreaterEqual(value, 4.5)


if __name__ == "__main__":
    unittest.main()
