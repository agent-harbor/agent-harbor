# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Round 4, version (b) · Native multiplexer (`ah-mux-ah` owns the screen): the
WebUI's task details page (TUI-Activity-Design-Directions.md §23+).

Round 3's regions (`mux.py`: the top bar, the sessions sidebar, the Changes
sidebar) with round 4's centre (`feed4.py`) and status bar. No activity strip:
the row under the top bar is space. Every state mark outside the dock is
static (no flashing lamps in the sidebar).
"""

from __future__ import annotations

import session4 as S
from castkit import Canvas, Motion
from feed4 import column, pointer, sidebar_toggle, status_bar, tui_menu
from harbor import Theme
from harbor4 import OPEN, degrade, state_mark
from mux import left_sidebar, right_sidebar, top_bar


def static_mark(th: Theme, m: Motion):
    return lambda t, state, surface=None, t0=0.0: state_mark(t, state, th, m, surface, t0, animate=False)


def render(t: float, th: Theme, m: Motion, cols: int = 160, rows: int = 48):
    c = Canvas(cols, rows)
    for r in range(rows):
        c.fill(r, 0, cols, th.page)
    wide = cols >= 150
    left_on, right_on = S.sidebars(t, wide)
    L = 30 if left_on else 0
    R = (44 if wide else 38) if right_on else 0
    targets: dict = {}
    mark = static_mark(th, m)
    top_bar(c, cols, t, th, m, S, mark, lead=3, trail=3)
    sidebar_toggle(c, 0, 0, "left", left_on, th, th.chrome, targets)
    sidebar_toggle(c, 0, cols - 3, "right", right_on, th, th.chrome, targets)
    if L:
        left_sidebar(c, t, th, S, L, rows, True, mark, square=True)
    nav = S.MENU_1 <= t < S.Q_OPEN
    region = column(c, t, th, m, L, cols - R - L, 2, rows - 2, targets, focus=not nav)
    if R:
        right_sidebar(c, t, th, S, cols - R, cols, R, rows, mark, square=True, open_glyph=OPEN)
    status_bar(c, rows - 1, cols, t, th, m, targets, mux=True)
    tui_menu(c, rows - 2, t, th, m, targets)
    pointer(c, t, targets)
    return degrade(c, th), region
