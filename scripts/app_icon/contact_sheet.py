#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Render an app-icon contact sheet for a visual design review.

Every colouring in a candidates file is shown at the Dock sizes on a light and
a dark Dock, followed by a Dock strip that places it between neighbouring app
icons. Each row carries its measured contrast. A tile-less colouring gets a
second row showing it inside the grey tile macOS 26 adds.

    python3 -m scripts.app_icon.contact_sheet CANDIDATES.json OUT_DIR \
        [--neighbour PNG]... [--font TTF] [--bold-font TTF] [--title TEXT]

Writes OUT_DIR/contact-sheet.png, OUT_DIR/metrics.json, and for each
candidate OUT_DIR/<key>.svg and OUT_DIR/<key>-<px>.png. Neighbour icons are
optional; pass any square PNGs (real app icons give the best context).

The process is described in docs/contributors/how-to-iterate-on-visual-designs.md.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

from scripts.app_icon import icon as ai

# Pixels: 32 pt at 1x, 32 pt at 2x, 64 pt at 2x and 128 pt at 2x.
SIZES = [32, 64, 128, 256]
# A typical Dock icon: 32 pt on a 2x display.
DOCK_STRIP_PX = 64
# WCAG 2.2 AA for text; graphics need 3:1. The sheet colours a figure green
# when it meets the stricter one.
GOOD_CONTRAST = 4.5


def load_candidates(path: Path) -> list[ai.Colouring]:
    spec = json.loads(path.read_text())
    colourings = [ai.Colouring.from_json(c) for c in spec["candidates"]]
    keys = [c.key for c in colourings]
    if len(set(keys)) != len(keys):
        raise ValueError(f"{path}: duplicate candidate keys")
    return colourings


def build_rows(colourings, out: Path):
    """Render every colouring (and the macOS 26 variant of tile-less ones),
    save the per-size PNGs and SVGs, and return the rows plus metrics."""
    rows, metrics = [], {}
    for c in colourings:
        (out / f"{c.key}.svg").write_text(ai.icon_svg(c))
        plain = {px: ai.render(c, px) for px in SIZES + [DOCK_STRIP_PX]}
        for px, img in plain.items():
            img.save(out / f"{c.key}-{px}.png")
        variants = [(c.key, c.name, c.note, {a: plain for a in ai.DOCKS}, False)]
        if c.tile is None:
            jailed = {}
            for appearance, colour in ai.JAIL_TILES.items():
                jailed[appearance] = {
                    px: ai.render_jailed(c, px, colour) for px in SIZES + [DOCK_STRIP_PX]
                }
                for px, img in jailed[appearance].items():
                    img.save(out / f"{c.key}-macos26-{appearance}-{px}.png")
            variants.append((
                f"{c.key}-macos26", f"{c.name}, macOS 26",
                "Approximation: macOS 26 shrinks a full-bleed icon onto a grey tile of its own.",
                jailed, True,
            ))
        for key, label, note, rasters, jailed_variant in variants:
            mark, edge = {}, {}
            for appearance, dock in ai.DOCKS.items():
                img32 = ai.on_backdrop(rasters[appearance][32], dock)
                mark[appearance] = round(ai.mark_contrast(img32, c, jailed=jailed_variant), 2)
                if c.tile is not None or jailed_variant:
                    edge[appearance] = round(ai.tile_contrast(img32, dock), 2)
            metrics[key] = {"label": label, "note": note,
                            "mark_contrast_32px": mark, "tile_contrast_32px": edge}
            rows.append((label, note, rasters, mark, edge))
        metrics[c.key]["colours"] = {"tile": list(c.tile) if c.tile else None,
                                     "dots": list(c.dots), "tile_stroke": c.tile_stroke,
                                     "mark_scale": c.mark_scale if c.tile else None}
    return rows, metrics


def _font(path: str | None, size: int):
    return ImageFont.truetype(path, size) if path else ImageFont.load_default(size)


def _wrap(text: str, width: int):
    line = ""
    for word in text.split():
        if line and len(line) + len(word) + 1 > width:
            yield line
            line = word
        else:
            line = f"{line} {word}".strip()
    if line:
        yield line


def draw_sheet(rows, neighbours, title: str, fonts) -> Image.Image:
    font, small, bold, big = fonts
    label_w, gap = 330, 16
    panel_w = sum(SIZES) + gap * (len(SIZES) + 2) + (len(neighbours) + 1) * (DOCK_STRIP_PX + 10) + gap
    row_h = max(SIZES) + 2 * gap + 24
    sheet = Image.new("RGB", (label_w + 2 * panel_w + gap, 100 + len(rows) * row_h + 24),
                      (250, 250, 251))
    d = ImageDraw.Draw(sheet)
    d.text((gap, 18), title, font=big, fill=(20, 20, 24))
    d.text((gap, 56),
           "Sizes 32 px (32 pt @1x), 64 px (32 pt @2x), 128, 256, then a 64 px Dock strip "
           "between neighbouring apps. First figure: WCAG contrast of dot centres vs the "
           f"empty field on the 32 px render (green: {GOOD_CONTRAST}:1 or better); "
           "'tile': tile edge vs Dock.", font=small, fill=(80, 80, 90))
    for i, appearance in enumerate(ai.DOCKS):
        d.text((label_w + i * panel_w + gap, 78), f"{appearance} Dock", font=small,
               fill=(80, 80, 90))
    y = 100
    for label, note, rasters, mark, edge in rows:
        ty = y + 8
        for line in _wrap(label, 26):
            d.text((gap, ty), line, font=bold, fill=(20, 20, 24))
            ty += 24
        ty += 4
        for line in _wrap(note, 40):
            d.text((gap, ty), line, font=small, fill=(70, 70, 80))
            ty += 17
        for appearance, value in mark.items():
            extra = f", tile {edge[appearance]:.1f}:1" if appearance in edge else ""
            d.text((gap, ty + 4), f"{appearance}: {value:.2f}:1{extra}", font=font,
                   fill=(20, 120, 50) if value >= GOOD_CONTRAST else (190, 40, 40))
            ty += 20
        for i, (appearance, dock) in enumerate(ai.DOCKS.items()):
            panel = Image.new("RGB", (panel_w - gap, row_h - 8), ai.hex_rgb(dock))
            r = rasters[appearance]
            x = gap
            for px in SIZES:
                panel.paste(r[px], (x, (row_h - 8 - px) // 2), r[px])
                x += px + gap
            x += gap
            half = len(neighbours) // 2
            for n in neighbours[:half] + [r[DOCK_STRIP_PX]] + neighbours[half:]:
                panel.paste(n, (x, (row_h - 8 - DOCK_STRIP_PX) // 2), n)
                x += DOCK_STRIP_PX + 10
            sheet.paste(panel, (label_w + i * panel_w, y))
        y += row_h
    return sheet


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("candidates", type=Path)
    ap.add_argument("out", type=Path)
    ap.add_argument("--neighbour", action="append", default=[], type=Path,
                    help="a neighbouring app icon PNG for the Dock strip (repeatable)")
    ap.add_argument("--font", help="TTF for body text (default: Pillow's built-in font)")
    ap.add_argument("--bold-font", help="TTF for headings (default: --font)")
    ap.add_argument("--title", default="Agent Harbor app icon")
    args = ap.parse_args(argv)

    colourings = load_candidates(args.candidates)
    args.out.mkdir(parents=True, exist_ok=True)
    neighbours = [
        Image.open(p).convert("RGBA").resize((DOCK_STRIP_PX, DOCK_STRIP_PX), Image.LANCZOS)
        for p in args.neighbour
    ]
    bold_path = args.bold_font or args.font
    fonts = (_font(args.font, 15), _font(args.font, 13), _font(bold_path, 20), _font(bold_path, 28))

    rows, metrics = build_rows(colourings, args.out)
    draw_sheet(rows, neighbours, args.title, fonts).save(args.out / "contact-sheet.png")
    (args.out / "metrics.json").write_text(json.dumps(metrics, indent=2) + "\n")
    print(args.out / "contact-sheet.png")
    return 0


if __name__ == "__main__":
    sys.exit(main())
