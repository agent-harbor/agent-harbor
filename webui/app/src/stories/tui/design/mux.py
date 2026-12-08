# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Round 3, version (b) · Native multiplexer (`ah-mux-ah` owns the screen): the
WebUI's task details page made terminal-native (specs/WebUI-Task-Details-Page.md,
specs/Design-System/WebUI/task-details.md).

Regions, as on that page: the top bar (crumbs, title, the state lamp with the
deliverables' waterline, priority, the agents, search); the activity strip
along its edge (the tide strip); the left sidebar (fleet tiles, filter, the
conversations and branches, each with its own lamp flashing its state, History);
the centre (the feed, the live area, the Instructions Card with its view switch
and indicator chips); the right sidebar (the Changes tabs, the Code tab's
changed files, the opened diff); the status bar (attention, inbox, shortcuts,
contextual hints). At 120 columns the left sidebar folds to a rail of lamps.

Effects as in nested.py; every session row's lamp runs its own characteristic,
so the sidebar shows the fleet's states at a glance (working Fl(2), waiting Q,
failed Oc, done F).
"""

from __future__ import annotations

import session3 as S
from castkit import Canvas, Motion, Style
from feed3 import Row, composer, diff_rows, document, ink_on, live_rows, tide_strip, trunc
from harbor import Theme, lamp, waterline

TITLE = "Add a slugify helper"
# (title, mono, state or None for this session, lamp phase offset)
CONVERSATIONS = [("Add a slugify helper", False, None, 0.0), ("Plan the 0.7 release", False, "waiting", 0.3)]
BRANCHES = [("fix/flaky-config-test", True, "working", 0.9), ("feat/parser-errors", True, "failed", 0.0),
            ("chore/bump-tokio", True, "done", 0.0)]


def deliverables(t: float) -> int:
    done = [S.BY_ID[i].t1 for i in ("grep", "write", "edit", "rm")] + [S.TURN1_END]
    return sum(1 for x in done if t >= x)


def render(t: float, th: Theme, m: Motion, cols: int = 160, rows: int = 48):
    c = Canvas(cols, rows)
    for r in range(rows):
        c.fill(r, 0, cols, th.page)
    st = S.state(t)
    mu = th.muted
    wide = cols >= 150
    L = 30 if wide else 4
    R = 44 if wide else 38
    C0, C1 = L, cols - R
    # ------------------------------------------------------------------ top bar
    c.fill(0, 0, cols, th.chrome)
    q = lamp(t, st, m, S.SEND_1 if st == "working" else S.TURN1_END)
    left = [("agent harbor", Style(fg=mu, bold=True)), ("  ›  demo-project  ›  ", Style(fg=mu)),
            (TITLE, Style(fg=ink_on(th, th.heading, th.chrome), bold=True)), ("   ", Style()),
            (q, Style(fg=th.state[st], bold=True)), (" ", Style())]
    left += waterline(deliverables(t) / 5, 5, th, th.state[st], th.hover) if not th.ansi else []
    left += [(f" {deliverables(t)} of 5", Style(fg=ink_on(th, th.text, th.chrome))),
             ("   ▪▪", Style(fg=th.state["waiting"])), ("▫", Style(fg=mu)), (" high", Style(fg=mu)),
             ("   claude", Style(fg=ink_on(th, th.text, th.chrome)))]
    c.spans(0, 1, left)
    c.right(0, cols - 1, [("Ctrl+K ", Style(fg=ink_on(th, th.text, th.chrome), bold=True)), ("search", Style(fg=mu))])
    # ------------------------------------------------------------------ activity strip
    tide_strip(c, 1, 0, cols, t, th, m)
    # ------------------------------------------------------------------ left sidebar
    for r in range(2, rows - 1):
        c.fill(r, 0, L, th.card)
    sessions = [(n, mono, s or st, ph, s is None) for n, mono, s, ph in CONVERSATIONS] + \
               [(n, mono, s, ph, False) for n, mono, s, ph in BRANCHES]
    if wide:
        c.spans(2, 2, [("3", Style(fg=ink_on(th, th.text, th.card), bold=True)), (" sessions  ", Style(fg=mu)),
                       ("42", Style(fg=ink_on(th, th.text, th.card), bold=True)), (" tok/s", Style(fg=mu))])
        c.right(2, L - 2, [("+ ", Style(fg=th.link, bold=True)), ("New", Style(fg=ink_on(th, th.text, th.card)))])
        Row(segs=[(3, [("Filter branches...", Style(fg=mu))]), (-(L - 3), [("?", Style(fg=mu))])],
            hull=("one", 1, L - 1, th.input, th.card)).paint(c, 3)
        r = 5
        for group, items in (("Conversations", sessions[:2]), ("Active branches", sessions[2:])):
            c.put(r, 2, group, Style(fg=mu, bold=True))
            r += 1
            for name, mono, s, ph, this in items:
                g = lamp(t + ph, s, m)
                tx = th.link if this else ink_on(th, th.text, th.card)
                row = Row(segs=[(3, [(g, Style(fg=th.state[s], bold=True)), (" ", Style()), (trunc(name, L - 9), Style(fg=tx, bold=this))])])
                if this:
                    row.hull = ("one", 1, L - 1, th.hover, th.card)
                    row.segs = [(3, [(g, Style(fg=th.state[s], bold=True)), (" ", Style()),
                                     (trunc(name, L - 9), Style(fg=ink_on(th, th.text, th.hover), bold=True))])]
                row.paint(c, r)
                r += 1
            r += 1
        c.spans(r, 2, [("History", Style(fg=mu, bold=True)), ("  ›  4", Style(fg=mu))])
    else:
        # A rail of lamps: one per session, the selected one on the hover surface.
        for i, (name, mono, s, ph, this) in enumerate(sessions):
            r = 3 + 2 * i
            if this:
                c.fill(r, 0, L, th.hover)
            c.put(r, 1, lamp(t + ph, s, m), Style(fg=th.state[s], bold=True))
    # ------------------------------------------------------------------ centre
    w = C1 - C0
    nav = S.NAV_START <= t < S.NAV_END
    top = composer(c, rows - 3, C0, w, t, th, m, rows, focus=not nav, compact=False)
    live = live_rows(t, th, m, C0, w)
    live_top = top - 1 - len(live)
    for i, rr in enumerate(live):
        rr.paint(c, live_top + i)
    feed_top, feed_bottom = 3, live_top - 2
    height = feed_bottom - feed_top + 1
    doc = document(t, th, m, C0, w)
    off = max(0, len(doc) - height)
    if S.NAV_START <= t < S.CLICK_AT:
        off = max(0, len(document(S.NAV_START - 0.01, th, m, C0, w)) - height)
    sel = S.selected(t)
    if sel:
        first = next((i for i, rr in enumerate(doc) if rr.item == sel), None)
        if first is not None and first < off + 1:
            off = max(0, first - 2)
    for i, rr in enumerate(doc[off : off + height]):
        rr.paint(c, feed_top + i)
    # ------------------------------------------------------------------ right sidebar
    x = C1
    for r in range(2, rows - 1):
        c.fill(r, x, cols, th.card)
    ch = S.changes(t)
    tabs = [("Reqs", 0), ("Specs", 0), ("Impl", 0), ("Tests", 0), ("Code", len(ch))]
    col = x + 2
    for name, n in tabs:
        cur = name == "Code"
        bg = th.hover if cur else None
        c.put(2, col, f" {name}", Style(fg=ink_on(th, th.text, bg if bg is not None else th.card) if cur else mu, bg=bg, bold=cur))
        col += len(name) + 1
        if n:
            c.put(2, col, f" {n} ", Style(fg=th.page, bg=th.link, bold=True) if not th.ansi else Style(fg=th.link if th.link is not None else 0, bg=-1, bold=True, reverse=True))
            col += len(str(n)) + 2
        elif cur:
            c.put(2, col, " ", Style(bg=bg))
            col += 1
        col += 1
    Row(segs=[(x + 3, [("Filter code...", Style(fg=mu))]), (-(cols - 3), [("?", Style(fg=mu))])],
        hull=("one", x + 1, cols - 1, th.input, th.card)).paint(c, 3)
    word = {"idle": "not started", "working": "running", "waiting": "waiting for you", "done": "done"}[st]
    c.spans(5, x + 2, [(q, Style(fg=th.state[st], bold=True)), (f" {word}", Style(fg=ink_on(th, th.text, th.card)))])
    adds = sum(a for _, _, a, _ in ch)
    dels = sum(d for _, _, _, d in ch)
    r = 6
    if ch:
        c.spans(r, x + 2, [(f"{len(ch)} files changed  ", Style(fg=ink_on(th, th.text, th.card))),
                           (f"+{adds} ", Style(fg=th.add_ink)), (f"−{dels}", Style(fg=th.del_ink)), ("  ⌄", Style(fg=mu))])
        r += 1
        for marker, path, a, d in ch:
            this = path == "src/lib.rs" and S.sidebar_open(t)
            mcol = {"A": th.add_ink, "M": th.edit_ink, "D": th.del_ink}[marker]
            seg = [(x + 3, [(marker, Style(fg=mcol, bold=True)), ("  ", Style()),
                            (path, Style(fg=ink_on(th, th.text, th.hover if this else th.card), bold=this))]),
                   (-(cols - 3), [(f"+{a} " if a else "", Style(fg=th.add_ink)), (f"−{d}" if d else ("−0" if marker == "M" else ""), Style(fg=th.del_ink))])]
            row = Row(segs=seg)
            if this:
                row.hull = ("one", x + 1, cols - 1, th.hover, th.card)
            row.paint(c, r)
            r += 1
    else:
        c.put(r, x + 2, "No changes yet", Style(fg=mu))
        r += 1
    r += 1
    if S.sidebar_open(t):
        for i, rr in enumerate(diff_rows(th, x, R, th.card)):
            rr.paint(c, r + i)
    else:
        c.put(r, x + 2, "Context files", Style(fg=mu, bold=True))
        for i, (name, why) in enumerate((("AGENTS.md", "agents"), ("src/lib.rs", "requested"))):
            if name == "src/lib.rs" and t < S.BY_ID["read"].t1:
                continue
            c.spans(r + 1 + i, x + 3, [(name, Style(fg=ink_on(th, th.text, th.card), underline=True)), (f"  {why}", Style(fg=mu))])
    # ------------------------------------------------------------------ status bar
    b = rows - 1
    c.fill(b, 0, cols, th.chrome)
    waiting = st == "waiting"
    sp = [(lamp(t, "waiting", m, S.TURN1_END) if waiting else "◦", Style(fg=th.state["waiting" if waiting else "idle"], bold=True)),
          (" 1 waits for you" if waiting else " nothing waits", Style(fg=ink_on(th, th.text, th.chrome) if waiting else mu))]
    for k, label in (("Alt+]", "next in inbox"), ("Ctrl+N", "new conversation"), ("?", "all shortcuts")):
        sp += [("   " + k + " ", Style(fg=ink_on(th, th.text, th.chrome), bold=True)), (label, Style(fg=mu))]
    c.spans(b, 1, sp)
    if S.HOVER_AT <= t < S.CLICK_AT:
        hint = [("Enter ", Style(fg=th.link, bold=True)), ("opens src/lib.rs in the sidebar", Style(fg=ink_on(th, th.text, th.chrome)))]
    elif nav:
        hint = [("Enter ", Style(fg=ink_on(th, th.text, th.chrome), bold=True)), ("open  ", Style(fg=mu)),
                ("Esc ", Style(fg=ink_on(th, th.text, th.chrome), bold=True)), ("back", Style(fg=mu))]
    else:
        hint = [("Enter ", Style(fg=ink_on(th, th.text, th.chrome), bold=True)), ("send  ", Style(fg=mu)),
                ("Shift+Enter ", Style(fg=ink_on(th, th.text, th.chrome), bold=True)), ("newline", Style(fg=mu))]
    c.right(b, cols - 1, hint)
    return c, (feed_top, feed_bottom)
