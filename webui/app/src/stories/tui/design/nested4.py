# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Round 4, version (a) · Nested: Agent Harbor inside another multiplexer, the
screen is the session (TUI-Activity-Design-Directions.md §23+).

Rows: the title bar (the session's state mark, title, workspace, agent, clock),
the session column of `feed4.py` (the open question and the pinned message at
the top, the feed, the dock, the composer with its send button), and the
status bar with the TUI and LLM buttons in its centre. A clicked path opens in
the Context Sidebar on the right (CLK-AREQ8); the TUI button's menu opens
above it.
"""

from __future__ import annotations

import session4 as S
from castkit import Canvas, Motion, Style
from feed3 import ink_on
from feed4 import column, pointer, sidebar_toggle, status_bar, tui_menu
from harbor import Theme
from harbor4 import degrade, state_mark
from nested import TITLE, context_sidebar


def render(t: float, th: Theme, m: Motion, cols: int = 120, rows: int = 40):
    c = Canvas(cols, rows)
    for r in range(rows):
        c.fill(r, 0, cols, th.page)
    st = S.state(t)
    targets: dict = {}
    # The title bar: the state is a static mark here; what moves is in the dock.
    c.fill(0, 0, cols, th.chrome)
    g, gst = state_mark(t, st, th, m, th.chrome, animate=False)
    c.spans(0, 1, [(g, gst), (" ", Style()), (TITLE, Style(fg=ink_on(th, th.heading, th.chrome), bold=True)),
                   ("  ∙  demo-project  ∙  claude", Style(fg=th.muted if not th.ansi else ink_on(th, None, th.chrome)))])
    right_on = S.nested_right(t)
    c.right(0, cols - 4, [(S.fmt_clock(S.elapsed(t)), Style(fg=th.muted if not th.ansi else ink_on(th, None, th.chrome)))])
    sidebar_toggle(c, 0, cols - 3, "right", right_on, th, th.chrome, targets)
    sw = cols * 46 // 100 if right_on else 0
    nav = S.MENU_1 <= t < S.Q_OPEN
    region = column(c, t, th, m, 0, cols - sw, 1, rows - 2, targets, focus=not nav)
    if sw:
        context_sidebar(c, cols - sw, cols, 1, rows - 1, th, close_hint=False)
    status_bar(c, rows - 1, cols, t, th, m, targets, mux=False)
    tui_menu(c, rows - 2, t, th, m, targets)
    pointer(c, t, targets)
    return degrade(c, th), region
