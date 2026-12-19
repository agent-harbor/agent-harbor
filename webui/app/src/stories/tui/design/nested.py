# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Round 3, version (a) · Nested: Agent Harbor inside another multiplexer
(tmux, zellij, a terminal split), so the screen is the session itself.

Rows: a title bar (the session's lamp, title, clock and totals), the tide
strip (the session over time), the feed, the live area (what runs now), the
Instructions Card (the composer, which grows upwards, and its bottom row),
and the session viewer's status bar (specs/Session-Viewer-Status-Bar.md).
A clicked path opens in the Context Sidebar (F2; Agent-Activity-TUI-PRD,
CLK-AREQ8): the session keeps the left part, the opened view takes the right.

Effects (base intervals, scaled by ui.motionSpeed):
- the lamp's light characteristics: Fl(2) 2.4 s working, Q 1 s waiting, F done (20 ms grid)
- the knot: 8 frames, 90 ms (11 fps)
- a card unrolls over 160 ms, rolls up over 120 ms; the sidebar slides in over 160 ms
- the composer's cursor blinks at 530 ms; the composer grows by whole lines at once (no animation)
Reduced: the lamp is steady, the knot is ▚, nothing slides or unrolls; clocks tick.
"""

from __future__ import annotations

import session3 as S
from castkit import Canvas, Motion, Style
from feed3 import composer, diff_rows, document, ink_on, live_rows, tide_strip
from harbor import Theme, lamp

TITLE = "Add a slugify helper"


def bar(c: Canvas, row: int, w: int, th: Theme, left: list, right: list) -> None:
    c.fill(row, 0, w, th.chrome)
    c.spans(row, 1, left)
    c.right(row, w - 1, right)


def keys(th: Theme, pairs: list, bg) -> list:
    out = []
    for i, (k, label) in enumerate(pairs):
        if i:
            out.append(("  ∙  ", Style(fg=th.muted)))
        out.append((k + " ", Style(fg=ink_on(th, th.text, bg), bold=True)))
        out.append((label, Style(fg=th.muted)))
    return out


def sidebar_width(t: float, m: Motion, cols: int) -> int:
    full = cols * 46 // 100
    if not S.sidebar_open(t):
        return 0
    return int(full * m.progress(t, S.CLICK_AT, 160))


def context_sidebar(c: Canvas, x: int, cols: int, top: int, bottom: int, th: Theme, close_hint: bool = True) -> None:
    """The Context Sidebar from column `x`, rows [top, bottom): its tabs and the opened file's diff."""
    for r in range(top, bottom):
        c.fill(r, x, cols, th.card)
    tabs = [(" Context ", Style(fg=th.muted)),
            (" src/lib.rs ", Style(fg=ink_on(th, th.text, th.hover), bg=th.hover, bold=True))]
    c.spans(top, x + 1, tabs)
    if close_hint:
        c.right(top, cols - 1, [("Esc ", Style(fg=ink_on(th, th.text, th.card), bold=True)), ("close", Style(fg=th.muted))])
    for i, rr in enumerate(diff_rows(th, x, cols - x, th.card)):
        rr.paint(c, top + 2 + i)


def render(t: float, th: Theme, m: Motion, cols: int = 120, rows: int = 40):
    c = Canvas(cols, rows)
    for r in range(rows):
        c.fill(r, 0, cols, th.page)
    st = S.state(t)
    # Title bar.
    q = lamp(t, st, m, S.SEND_1 if st == "working" else S.TURN1_END)
    bar(c, 0, cols, th,
        [(q, Style(fg=th.state[st], bold=True)), (" ", Style()), (TITLE, Style(fg=ink_on(th, th.heading, th.chrome), bold=True)),
         ("  ∙  demo-project  ∙  claude", Style(fg=th.muted))],
        [(S.fmt_clock(S.elapsed(t)), Style(fg=ink_on(th, th.text, th.chrome))),
         (f"  ∙  {S.tools_done(t)} tools  ∙  {len(S.changes(t))} files", Style(fg=th.muted))])
    tide_strip(c, 1, 0, cols, t, th, m)
    sw = sidebar_width(t, m, cols)
    w = cols - sw
    # The bottom: status bar, the card, the live area above it.
    card_bottom = rows - 2
    top = composer(c, card_bottom, 0, w, t, th, m, rows, focus=not (S.NAV_START <= t < S.NAV_END), compact=True)
    live = live_rows(t, th, m, 0, w)
    live_top = top - 1 - len(live)
    for i, r in enumerate(live):
        r.paint(c, live_top + i)
    # The feed.
    feed_top, feed_bottom = 3, live_top - 2
    height = feed_bottom - feed_top + 1
    doc = document(t, th, m, 0, w)
    off = max(0, len(doc) - height)
    if S.NAV_START <= t < S.CLICK_AT:
        rest = document(S.NAV_START - 0.01, th, m, 0, w)
        off = max(0, len(rest) - height)
    sel = S.selected(t)
    if sel:
        first = next((i for i, rr in enumerate(doc) if rr.item == sel), None)
        if first is not None and first < off + 1:
            off = max(0, first - 2)
    for i, rr in enumerate(doc[off : off + height]):
        rr.paint(c, feed_top + i)
    # The context sidebar with the opened diff.
    if sw:
        context_sidebar(c, cols - sw, cols, 2, rows - 1, th)
    # Status bar (the session viewer's): left the actions, right the session's figures.
    left = [("n", "New"), ("?", "Shortcuts")]
    waiting = S.state(t) == "waiting"
    att = [(lamp(t, "waiting", m, S.TURN1_END) if waiting else "◦", Style(fg=th.state["waiting" if waiting else "idle"], bold=True)),
           (" 1 waiting  " if waiting else " 0 waiting  ", Style(fg=ink_on(th, th.text, th.chrome) if waiting else th.muted))]
    hint = S.HOVER_AT <= t < S.CLICK_AT
    right_items = ([("Enter", "open src/lib.rs in the sidebar")] if hint else []) or None
    c.fill(rows - 1, 0, cols, th.chrome)
    c.spans(rows - 1, 1, att + keys(th, [("Alt+]", "next"), ("n", "new"), ("?", "keys"), ("F2", "context"), ("F4", "Claude TUI")], th.chrome))
    if right_items:
        c.right(rows - 1, cols - 1, [("Enter ", Style(fg=th.link, bold=True)), ("opens src/lib.rs in the sidebar", Style(fg=ink_on(th, th.text, th.chrome)))])
    else:
        c.right(rows - 1, cols - 1, [("sonnet-4.5", Style(fg=ink_on(th, th.text, th.chrome))),
                                     (f"  ∙  ${S.cost(t):.2f}  ∙  $1.80/h", Style(fg=th.muted))])
    del left
    return c, (feed_top, feed_bottom)
