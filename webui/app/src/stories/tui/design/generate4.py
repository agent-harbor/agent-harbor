# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Writes the round-4 casts (TUI-Activity-Design-Directions.md §23+):

    design/nested4/<name>.cast.gz   version (a), 120x40
    design/mux4/<name>-<cols>x<rows>.cast.gz   version (b), 160x48 and 120x40
    design/vocabulary4.json         the glyphs, indicators and their ASCII forms

<name> is a GUI theme in true colour (graphite, nocturne, solar-light, light),
`ansi-dark` / `ansi-light` (16 colours, the terminal palette), and the other
rungs of the fallback ladder for Graphite: `graphite-256`, `mono` (no colour),
`ascii` (no Unicode, 16 colours); `graphite-reduced` is ui.motion = reduced.

    python3 generate4.py [nested4|mux4 ...] [--only name,name] [-j N]
"""

from __future__ import annotations

import argparse
import importlib
import json
import os
import sys
from concurrent.futures import ProcessPoolExecutor

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import harbor4  # noqa: E402
import session4 as S  # noqa: E402
from castkit import Motion, run  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
# name -> (theme variant, ladder level, motion level)
CASTS = {
    "graphite": ("graphite", "truecolor", "full"),
    "nocturne": ("nocturne", "truecolor", "full"),
    "solar-light": ("solar-light", "truecolor", "full"),
    "light": ("light", "truecolor", "full"),
    "ansi-dark": ("ansi-dark", "16", "full"),
    "ansi-light": ("ansi-light", "16", "full"),
    "graphite-reduced": ("graphite", "truecolor", "reduced"),
    "graphite-256": ("graphite", "256", "full"),
    "mono": ("graphite", "mono", "full"),
    "ascii": ("graphite", "ascii", "full"),
}
SIZES = {"nested4": [(120, 40)], "mux4": [(160, 48), (120, 40)]}
NARROW = ["graphite", "solar-light"]  # the 120x40 multiplexer


def jobs(versions: list, only: list) -> list:
    out = []
    for version in versions:
        for size in SIZES[version]:
            names = list(CASTS) if size == SIZES[version][0] else NARROW
            out += [(version, name, size) for name in names if not only or name in only]
    return out


def generate(job: tuple) -> str:
    version, name, (cols, rows) = job
    variant, level, motion = CASTS[name]
    mod = importlib.import_module(version)
    th = harbor4.theme4(variant, level)
    m = Motion(level=motion)
    out = os.path.join(HERE, version)
    os.makedirs(out, exist_ok=True)
    file = name if version == "nested4" else f"{name}-{cols}x{rows}"
    path = os.path.join(out, file + ".cast.gz")
    theme = None  # the colours a cell without its own is drawn in: the theme's, or the terminal's
    if level == "truecolor" and not th.ansi:
        theme = {"fg": th.text, "bg": th.page}
    elif level == "256":
        fg, bg = harbor4.quantize_pair(th.text, th.page, 4.5)
        theme = {"fg": harbor4.CUBE_HEX[fg], "bg": harbor4.CUBE_HEX[bg]}
    marks = sorted(S.MARKS + (S.MUX_MARKS if version == "mux4" and cols < 150 else []))
    raw, gz = run(lambda t: mod.render(t, th, m, cols, rows), S.DURATION, marks, path,
                  f"{version} · {name} · {cols}x{rows}", m, cols=cols, rows=rows, theme=theme)
    return f"{os.path.relpath(path, HERE)}  {raw // 1024} KB, {gz // 1024} KB gzipped"


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("versions", nargs="*", default=["nested4", "mux4"])
    ap.add_argument("--only", default="")
    ap.add_argument("-j", type=int, default=1)
    args = ap.parse_args()
    with open(os.path.join(HERE, "vocabulary4.json"), "w", encoding="utf-8") as f:
        json.dump([dict(glyph=g, name=n, meaning=mn, fallback=fb, missing=miss) for g, n, mn, fb, miss in harbor4.VOCABULARY4],
                  f, ensure_ascii=False, indent=2)
        f.write("\n")
    todo = jobs(args.versions, [x for x in args.only.split(",") if x])
    if args.j > 1:
        with ProcessPoolExecutor(args.j) as pool:
            for line in pool.map(generate, todo):
                print(line, flush=True)
    else:
        for job in todo:
            print(generate(job), flush=True)


if __name__ == "__main__":
    main()
