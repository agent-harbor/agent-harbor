# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Writes the round-3 casts (TUI-Activity-Design-Directions.md §16+):

    design/nested/<theme>[-reduced].cast.gz          version (a), 120x40
    design/mux/<theme>-<cols>x<rows>[-reduced].cast.gz version (b), 160x48 and 120x40
    design/vocabulary.json                             the glyph and indicator table

    python3 generate3.py [nested|mux ...] [--themes graphite,nocturne,...]

Themes are the GUI themes of webui/shared/src/lib/themes.ts in true colour
(the TUI's default, TCT-AREQ3), plus `ansi-dark` / `ansi-light`, the terminal
palette fallback.
"""

from __future__ import annotations

import argparse
import importlib
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import harbor  # noqa: E402
import session3 as S  # noqa: E402
from castkit import Motion, run  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
THEMES = ["graphite", "nocturne", "solar-light", "light", "ansi-dark", "ansi-light"]
REDUCED = ["graphite"]
SIZES = {"nested": [(120, 40)], "mux": [(160, 48), (120, 40)]}


def generate(version: str, theme: str, size: tuple, motion: Motion) -> tuple:
    mod = importlib.import_module(version)
    th = harbor.theme_for(theme)
    cols, rows = size
    out = os.path.join(HERE, version)
    os.makedirs(out, exist_ok=True)
    name = theme if version == "nested" else f"{theme}-{cols}x{rows}"
    if motion.level != "full":
        name += f"-{motion.level}"
    path = os.path.join(out, name + ".cast.gz")
    raw, gz = run(lambda t: mod.render(t, th, motion, cols, rows), S.DURATION, S.MARKS, path,
                  f"{version} · {th.name} · {cols}x{rows}", motion, cols=cols, rows=rows,
                  theme=None if th.ansi else {"fg": th.text, "bg": th.page})
    return path, raw, gz


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("versions", nargs="*", default=["nested", "mux"])
    ap.add_argument("--themes", default=",".join(THEMES))
    ap.add_argument("--sizes", default="")
    args = ap.parse_args()
    with open(os.path.join(HERE, "vocabulary.json"), "w", encoding="utf-8") as f:
        json.dump([dict(glyph=g, name=n, meaning=mn, fallback=fb, missing=miss) for g, n, mn, fb, miss in harbor.VOCABULARY],
                  f, ensure_ascii=False, indent=2)
        f.write("\n")
    for version in args.versions:
        sizes = SIZES[version]
        if args.sizes:
            sizes = [tuple(map(int, s.split("x"))) for s in args.sizes.split(",")]
        for size in sizes:
            themes = args.themes.split(",")
            if size == (120, 40) and version == "mux":
                themes = [x for x in themes if x in ("graphite", "solar-light")]
            for theme in themes:
                path, raw, gz = generate(version, theme, size, Motion())
                print(f"{os.path.relpath(path, HERE)}  {raw // 1024} KB, {gz // 1024} KB gzipped", flush=True)
            for theme in REDUCED:
                if theme in themes and size == sizes[0]:
                    path, raw, gz = generate(version, theme, size, Motion(level="reduced"))
                    print(f"{os.path.relpath(path, HERE)}  {raw // 1024} KB, {gz // 1024} KB gzipped", flush=True)


if __name__ == "__main__":
    main()
