#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for the app-icon master and contact-sheet renderer (scripts/app_icon).

Run from the repository root: `just test-app-icon`, or
`python3 -m unittest scripts/app_icon/test_app_icon.py`.

No mocks: every test renders real pixels with Pillow and measures them, and
reads the committed assets and specs/Brand-Style-Guide.md themselves.
milestones/App-Icon-Dock-Legibility.milestones.org names these tests.
"""

from __future__ import annotations

import json
import re
import tempfile
import unittest
from pathlib import Path

from PIL import Image, ImageChops

from scripts.app_icon import contact_sheet, generate, icon as ai

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
ROUND3 = HERE / "candidates" / "r29-round3.json"
SPEC = REPO / "specs" / "Brand-Style-Guide.md"
DOCK_PX = 32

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


def _areq_section(areq: str) -> str:
    text = SPEC.read_text()
    match = re.search(rf"^### {areq}:.*?(?=^### |^## )", text, re.M | re.S)
    if match is None:
        raise AssertionError(f"{areq} not found in {SPEC}")
    return match.group(0)


def spec_threshold() -> float:
    """BSG-AREQ2's minimum contrast at Dock size, read from the spec so that
    raising it there raises it here."""
    match = re.search(r"at least \*\*([0-9.]+):1\*\*", _areq_section("BSG-AREQ2"))
    if match is None:
        raise AssertionError("BSG-AREQ2 states no 'at least **N:1**' threshold")
    return float(match.group(1))


def dock_size_failures(icon32: Image.Image, c: ai.Colouring, threshold: float) -> list[str]:
    """The Docks on which a 32 px icon falls below `threshold`."""
    failures = []
    for dock, colour in ai.DOCKS.items():
        value = ai.mark_contrast(ai.on_backdrop(icon32.convert("RGBA"), colour), c)
        if value < threshold:
            failures.append(f"{dock} Dock {value:.2f}:1 < {threshold}:1")
    return failures


def _load(path: Path) -> Image.Image:
    with Image.open(path) as img:
        return img.convert("RGBA")


def _ico_frames(path: Path) -> dict[int, Image.Image]:
    with Image.open(path) as ico:
        return {w: ico.ico.getimage((w, h)).convert("RGBA") for w, h in ico.info["sizes"]}


def _max_channel_diff(a: Image.Image, b: Image.Image) -> int:
    if a.size != b.size:
        return 256
    return max(hi for _, hi in ImageChops.difference(a.convert("RGBA"), b.convert("RGBA")).getextrema())


class MasterTest(unittest.TestCase):
    def test_master_matches_brand_style_guide(self):
        # BSG-AREQ1's table fixes the palette; the master must use exactly it.
        rows = {}
        for line in _areq_section("BSG-AREQ1").splitlines():
            cells = [c.strip() for c in line.strip().strip("|").split("|")]
            if len(cells) == 2:
                rows[cells[0]] = cells[1]
        hexes = lambda cell: tuple(h.upper() for h in re.findall(r"#[0-9A-Fa-f]{6}", cell))  # noqa: E731
        master = generate.load_master()
        self.assertEqual(hexes(rows["Tile"]), master.tile)
        self.assertEqual(hexes(rows["Tile rim"]), (master.tile_stroke,))
        self.assertEqual(hexes(rows["Dots"]), master.dots)
        scale = re.search(r"([0-9.]+) %", rows["Mark size"])
        self.assertIsNotNone(scale)
        self.assertAlmostEqual(float(scale.group(1)) / 100, master.mark_scale)


class AssetsTest(unittest.TestCase):
    def test_committed_icon_assets_match_master(self):
        # Regenerate into a scratch tree and compare every committed asset's
        # pixels. A hand-edited bitmap, or a master changed without
        # regenerating, fails here. One level of difference per channel is
        # allowed for resampling differences between Pillow builds.
        with tempfile.TemporaryDirectory() as tmp:
            fresh = Path(tmp)
            generate.generate(fresh)
            for asset in generate.ASSETS:
                with self.subTest(asset=asset.path):
                    committed, expected = REPO / asset.path, fresh / asset.path
                    self.assertTrue(committed.exists(), "run python3 -m scripts.app_icon.generate")
                    if asset.kind == "svg":
                        self.assertEqual(committed.read_text(), expected.read_text())
                    elif asset.kind == "png":
                        self.assertLessEqual(
                            _max_channel_diff(_load(committed), _load(expected)), 1)
                    elif asset.kind == "ico":
                        got, want = _ico_frames(committed), _ico_frames(expected)
                        self.assertEqual(sorted(got), sorted(want))
                        for px in want:
                            self.assertLessEqual(_max_channel_diff(got[px], want[px]), 1, px)
                    else:
                        got = generate.read_icns(committed)
                        want = generate.read_icns(expected)
                        self.assertEqual([t for t, _ in got], [t for t, _ in want])
                        for (t, a), (_, b) in zip(got, want):
                            self.assertLessEqual(_max_channel_diff(a, b), 1, t)

    def test_icns_has_every_dock_representation(self):
        # macOS picks the block nearest the size it draws; a missing 1x block
        # makes a 1x Dock scale a larger render down instead.
        for asset in generate.ASSETS:
            if asset.kind != "icns":
                continue
            with self.subTest(asset=asset.path):
                blocks = generate.read_icns(REPO / asset.path)
                self.assertEqual([(t, im.size[0]) for t, im in blocks],
                                 list(generate.ICNS_BLOCKS))
                for _, im in blocks:
                    self.assertEqual(im.size[0], im.size[1])

    def test_app_bundles_use_the_generated_icns(self):
        # The Dock shows whatever .icns the app bundle carries. Every macOS
        # bundle path must take the generated one, or a pin would ship a
        # stale icon however correct the master is.
        icns = "electron-app/assets/icon.icns"
        self.assertIn(icns, [a.path for a in generate.ASSETS])
        consumers = {
            "electron-app/electron-builder.yml": "icon: assets/icon.icns",
            "nix/macos-app.nix": "../electron-app/assets/icon.icns",
            "Justfile": icns,  # the background-app recipe (ah-background bundle)
        }
        for path, needle in consumers.items():
            with self.subTest(consumer=path):
                self.assertIn(needle, (REPO / path).read_text())

    def test_ico_has_every_windows_size(self):
        for asset in generate.ASSETS:
            if asset.kind != "ico":
                continue
            with self.subTest(asset=asset.path):
                self.assertEqual(sorted(_ico_frames(REPO / asset.path)), sorted(asset.sizes))
                self.assertTrue(set(generate.ICO_SIZES) <= set(asset.sizes))


class OperatorPickTest(unittest.TestCase):
    def test_final_check_solid_beats_gradient(self):
        # R29's final check: the operator picked brand cyan on navy (B), whose
        # dots graded cyan to blue; solid Brand Primary dots were adopted
        # because they read better at Dock size. Keep that claim true.
        check = {c.key: c for c in contact_sheet.load_candidates(
            HERE / "candidates" / "r29-final-check.json")}
        gradient = ai.dock_contrast(check["b-brand-navy"], DOCK_PX)
        solid = ai.dock_contrast(check["b-pure-cyan-navy"], DOCK_PX)
        for dock in ai.DOCKS:
            self.assertGreater(solid[dock], gradient[dock], dock)
        # The adopted master is that solid variant.
        master = generate.load_master()
        adopted = check["b-pure-cyan-navy"]
        self.assertEqual((master.tile, master.dots, master.tile_stroke, master.mark_scale),
                         (adopted.tile, adopted.dots, adopted.tile_stroke, adopted.mark_scale))


class DockLegibilityTest(unittest.TestCase):
    """BSG-AREQ2: the icon is legible at Dock size."""

    def test_app_icon_contrast_at_dock_size(self):
        threshold = spec_threshold()
        master = generate.load_master()
        # The master, rendered fresh.
        self.assertEqual(dock_size_failures(ai.render(master, DOCK_PX), master, threshold), [])
        # The pixels that ship: the Linux 32 px PNG, the .ico frame and the
        # .icns 32 pt @1x block the Dock reads on a 1x display.
        shipped = {
            "icons/32x32.png": _load(REPO / "electron-app/assets/icons/32x32.png"),
            "icon.ico 32": _ico_frames(REPO / "electron-app/assets/icon.ico")[DOCK_PX],
            "icon.icns icp5": dict(generate.read_icns(REPO / "electron-app/assets/icon.icns"))[b"icp5"],
        }
        for name, img in shipped.items():
            with self.subTest(raster=name):
                self.assertEqual(img.size, (DOCK_PX, DOCK_PX))
                self.assertEqual(dock_size_failures(img, master, threshold), [])

    def test_contrast_check_rejects_the_previous_icon(self):
        # The same check, on the icon the operator reported (R29), must fail:
        # otherwise it could not have caught the problem.
        failures = dock_size_failures(
            ai.render(SHIPPED_BEFORE_R29, DOCK_PX), SHIPPED_BEFORE_R29, spec_threshold())
        self.assertTrue(any(f.startswith("light Dock") for f in failures), failures)


if __name__ == "__main__":
    unittest.main()
