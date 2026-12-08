# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Writes the design-direction casts: design/<direction>/<variant>[-<motion>].cast.

    python3 generate.py [direction ...] [--motion full|reduced|off] [--speed slow|normal|fast]

Variants: the five terminal palettes of terminal-palettes.ts with truecolor
roles derived from each (as a TUI that queried OSC 10/11/4 would), and
`ansi-dark` / `ansi-light` (16 colours, repainted by the stories' palette
picker). A reduced-motion cast is written for Catppuccin Mocha and ansi-dark.
"""

from __future__ import annotations

import argparse
import importlib
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import session as S  # noqa: E402
from castkit import VARIANTS, Motion, roles_for, run  # noqa: E402

DIRECTIONS = ("tide", "ribbon", "dock")
HERE = os.path.dirname(os.path.abspath(__file__))


def generate(name: str, variant: str, motion: Motion) -> tuple[str, tuple[int, int]]:
    mod = importlib.import_module(name)
    roles = roles_for(variant, **getattr(mod, "ROLE_OPTIONS", {}))
    rest_len = len(mod.document(S.NAV_START - 0.01, roles, motion))
    out_dir = os.path.join(HERE, name)
    os.makedirs(out_dir, exist_ok=True)
    suffix = "" if motion.level == "full" and motion.speed == "normal" else f"-{motion.level}"
    if motion.speed != "normal":
        suffix += f"-{motion.speed}"
    path = os.path.join(out_dir, f"{variant}{suffix}.cast.gz")
    size = run(lambda t: mod.render(t, roles, motion, rest_len), S.DURATION, S.MARKS, path,
               f"{name} · {variant}", motion)
    return path, size


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("directions", nargs="*", default=list(DIRECTIONS))
    ap.add_argument("--variants", default=",".join(VARIANTS))
    args = ap.parse_args()
    for name in args.directions:
        for variant in args.variants.split(","):
            path, (raw, size) = generate(name, variant, Motion())
            print(f"{os.path.relpath(path, HERE)}  {raw // 1024} KB, {size // 1024} KB gzipped")
        for variant in ("catppuccin-mocha", "ansi-dark"):
            if variant in args.variants.split(","):
                path, (raw, size) = generate(name, variant, Motion(level="reduced"))
                print(f"{os.path.relpath(path, HERE)}  {raw // 1024} KB, {size // 1024} KB gzipped")


if __name__ == "__main__":
    main()
