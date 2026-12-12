# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Round 4, version (b) · Native multiplexer (`ah-mux-ah` owns the screen): the
WebUI's task details page (TUI-Activity-Design-Directions.md §23+).

Round 3's regions (`mux.py`: the top bar, the sessions sidebar, the Changes
sidebar) with round 4's centre (`feed4.py`) and status bar. No activity strip:
the row under the top bar is space. Every state mark outside the dock is
static (no flashing lamps in the sidebar). A hidden sessions sidebar folds to
a rail of marks (TWK-AREQ6); the pointer on a rail row shows its label.
"""

from __future__ import annotations

import session4 as S
from castkit import Canvas, Motion, Style, mix
from feed3 import ink_on, trunc
from feed4 import REV, column, mono, pointer, rgb_theme, sidebar_toggle, status_bar, tui_menu
from harbor import Theme, best_ink
from harbor4 import OPEN, degrade, state_mark
from mux import BRANCHES, CONVERSATIONS, left_sidebar, right_sidebar, top_bar

RAIL = 4  # the folded sessions sidebar's columns


def rail_label(c: Canvas, t: float, th: Theme, targets: dict) -> None:
    """The label of the rail row under the pointer, beside the rail on the menu's surface: the session's name and
    state, on the TUI menu's current-item surface. It shows at once and goes when the pointer leaves (no motion);
    reverse video without colour."""
    if S.pointer(t) != "rail" or "rail" not in targets:
        return
    r, _ = targets["rail"]
    name, _, state, _ = (CONVERSATIONS + BRANCHES)[S.RAIL_ROW]
    text = f" {trunc(name, 40)} · {state or S.state(t)} "
    x0 = RAIL
    if mono(th) or th.ansi:
        c.put(r, x0, text, REV(bold=True))
        return
    # The TUI menu's current item: its surface tinted toward the link colour, apart from the feed behind it.
    bg = mix(mix(th.hover, th.text, 0.06) if th.light else th.hover, th.link, 0.14 if th.light else 0.18)
    if not rgb_theme(th):
        bg = th.raised
    c.fill(r, x0, x0 + len(text), bg)
    c.put(r, x0, text, Style(fg=best_ink(th, bg, ink_on(th, th.text, bg)), bold=True))


def static_mark(th: Theme, m: Motion):
    return lambda t, state, surface=None, t0=0.0: state_mark(t, state, th, m, surface, t0, animate=False)


def render(t: float, th: Theme, m: Motion, cols: int = 160, rows: int = 48):
    c = Canvas(cols, rows)
    for r in range(rows):
        c.fill(r, 0, cols, th.page)
    wide = cols >= 150
    left_on, right_on = S.sidebars(t, wide)
    L = 30 if left_on else RAIL
    R = (44 if wide else 38) if right_on else 0
    targets: dict = {}
    mark = static_mark(th, m)
    top_bar(c, cols, t, th, m, S, mark, lead=3, trail=3)
    sidebar_toggle(c, 0, 0, "left", left_on, th, th.chrome, targets)
    sidebar_toggle(c, 0, cols - 3, "right", right_on, th, th.chrome, targets)
    if left_on:
        left_sidebar(c, t, th, S, L, rows, True, mark, square=True)
    else:
        left_sidebar(c, t, th, S, L, rows, False, mark, square=True)
        targets["rail"] = (3 + 2 * S.RAIL_ROW, 1)
    nav = S.MENU_1 <= t < S.Q_OPEN
    region = column(c, t, th, m, L, cols - R - L, 2, rows - 2, targets, focus=not nav)
    if R:
        right_sidebar(c, t, th, S, cols - R, cols, R, rows, mark, square=True, open_glyph=OPEN)
    status_bar(c, rows - 1, cols, t, th, m, targets, mux=True)
    tui_menu(c, rows - 2, t, th, m, targets)
    rail_label(c, t, th, targets)
    pointer(c, t, targets)
    return degrade(c, th), region
