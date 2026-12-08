# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Direction D · Tide: surfaces, not lines (draws from opencode).

Three depths and nothing else: the page (the agent's work), raised sheets with
half-row soft edges (▄ ▀ in the sheet's colour: the user's turns and the
composer, so what you type becomes a user sheet) and a sunken well for opened
details. Agent prose carries no mark at all; tools are one muted row each with
a kind glyph (→ read, ✱ search, + write, ± update, $ run, ◇ agent). While the
agent works, a comet scanner runs in the status row.

Effects (base intervals, scaled by ui.motionSpeed; see `Motion`):
- running tool: braille spinner, 80 ms (12.5 fps)
- thinking: the card_running star spinner, 120 ms; the thought streams as a one-row ticker
- status scanner: 8 cells, head + 4-cell fading tail, bouncing, one step per 60 ms (16.7 fps)
- a new tool row rises from the background: 3 steps over 120 ms (RGB only)
- a card opens in its well: rows unroll over 160 ms, close over 120 ms
- composer cursor blinks at 530 ms; losing focus fades its sheet over 160 ms
Reduced motion: static marks (✻, the kind glyph), no scanner (a static "working"),
no rising or unrolling; elapsed times still tick.
"""

from __future__ import annotations

import session as S
from castkit import Canvas, Motion, Roles, Style, mix, rust_spans, wrap, reveal
from layout import (BRAILLE, STAR, Line, banded, blank, cursor_cell, fade, kind_mark, muted,
                    paint_doc, spinner, trunc, viewport)

COLS, ROWS = 120, 40
TOP, HEIGHT = 2, 31  # transcript rows 2..32
TEXT = 5  # the text edge
WIDTH = 92  # prose wrap
GLYPH = {"read": "→", "search": "✱", "list": "✱", "write": "+", "update": "±", "bash": "$", "agent": "◇"}


def sheet_lines(r: Roles, body: list[Line], color, x0=2, x1=118) -> list[Line]:
    if color is None:
        return [blank()] + body + [blank()]
    top = Line(edge="▄", edge_fg=color, x0=x0, x1=x1)
    bottom = Line(edge="▀", edge_fg=color, x0=x0, x1=x1)
    return [top] + banded(body, color, r, x0, x1) + [bottom]


def user_turn(it: S.Item, r: Roles) -> list[Line]:
    rows = wrap(it.text, WIDTH)
    body = []
    for i, text in enumerate(rows):
        segs = [(TEXT, [(text, Style())])]
        if r.sheet is None:
            segs.insert(0, (3, [("❯", Style(fg=r.marks["blue"], bold=True))]))
        if i == 0:
            segs.append((-114, [(it.clock, muted(r))]))
        body.append(Line(segs=segs, item=it.id))
    lines = sheet_lines(r, body, r.sheet)
    for ln in lines:
        ln.item = it.id
    return lines


def tool_row(it: S.Item, t: float, r: Roles, m: Motion) -> list[Line]:
    live = S.running(it, t)
    tag = it.kindtag
    if live:
        g = spinner(t, m, BRAILLE, 80, it.t0) if m.level != "off" else GLYPH[tag]
        gst = Style(fg=r.marks["cyan"], bold=True)
    elif it.status == "failed":
        g, gst = "✗", Style(fg=r.marks["red"], bold=True)
    else:
        g, gst = GLYPH[tag], Style(fg=kind_mark(tag, r))
    meta = it.meta
    if live:
        secs = t - it.t0
        if tag == "write":
            meta = f"+{min(13, int(secs / (it.t1 - it.t0) * 14))}"
        elif tag == "agent":
            meta = f"{sum(1 for mm in it.members if t >= mm[0])} events · {int(secs * 1.6)}s"
        else:
            meta = f"{secs:.1f}s"
    elif it.status == "failed":
        meta = "failed"
    subject = trunc(it.subject, 78)
    open_id, _, _ = S.open_state(t)
    arrow = "▾" if open_id == it.id else "▸"
    segs = [(TEXT, [(g, gst), (" ", Style()), (it.verb, muted(r)), ("  ", Style()), (subject, Style())])]
    right = [(meta, Style(fg=r.marks["red"]) if it.status == "failed" and not live else muted(r))]
    if not live and (it.body or tag in ("bash", "agent")):
        right += [("  ", Style()), (arrow, muted(r))]
    segs.append((-116, right))
    lines = [Line(segs=segs, item=it.id)]
    if it.status == "failed" and not live:
        lines.append(Line(segs=[(TEXT + 2, [(it.reason, muted(r, italic=True))])], item=it.id))
    if tag == "bash" and live:
        for at, out in it.output:
            if t >= at:
                lines.append(Line(segs=[(TEXT + 2, [(out, muted(r))])], item=it.id))
    if tag == "agent":
        if live:
            arrived = [mm for mm in it.members if t >= mm[0]]
            for at, mtag, verb, subj, mmeta in arrived[-3:]:
                mg = GLYPH.get(mtag, "·")
                lines.append(Line(segs=[(TEXT + 2, [(mg, Style(fg=kind_mark(mtag, r))), (" ", Style()),
                                                      (verb, muted(r)), ("  ", Style()), (subj, muted(r)),
                                                      ("  " + mmeta if mmeta else "", muted(r))])], item=it.id))
        else:
            lines.append(Line(segs=[(TEXT + 2, [("Read src/utils.rs · Write tests/test_utils.rs +31 · Bash ×2 ", muted(r)),
                                                  ("✓", Style(fg=r.marks["green"]))])], item=it.id))
    p = m.progress(t, it.t0, 120)
    return fade(lines, p, r)


def open_body(it: S.Item, t: float, r: Roles, m: Motion) -> list[Line]:
    open_id, at, opening = S.open_state(t)
    if open_id != it.id:
        return []
    rows: list[Line] = []
    for n, sign, code in it.body:
        add = sign == "+"
        sg = (sign + " ", Style(fg=r.marks["green"], bold=True) if add else Style())
        segs = [(TEXT + 1, [(f"{n:>4} ", muted(r)), sg] + rust_spans(code, r, Style()))]
        rows.append(Line(segs=segs, item=it.id, tint=(TEXT + 6, 116, r.add_bg) if add else None))
    rows.append(Line(segs=[(TEXT + 1, [("     … +8 lines", muted(r)), ("    ⏎ ", Style()), ("full file", muted(r)),
                                       ("   y ", Style()), ("copy diff", muted(r))])], item=it.id))
    p = m.progress(t, at, 160 if opening else 120)
    rows = rows[: int(round(len(rows) * (p if opening else 1 - p)))]
    if not rows:
        return []
    if r.well is None:
        return rows
    body = banded(rows, r.well, r, TEXT - 1, 117)
    top = Line(edge="▄", edge_fg=r.well, x0=TEXT - 1, x1=117, item=it.id)
    bottom = Line(edge="▀", edge_fg=r.well, x0=TEXT - 1, x1=117, item=it.id)
    return [top] + body + [bottom]


def thought_row(it: S.Item, t: float, r: Roles, m: Motion) -> list[Line]:
    live = S.running(it, t)
    if live:
        g = spinner(t, m, STAR, 120, it.t0) if m.full else "✻"
        n = S.streamed(it, t)
        ticker = it.text[:n][-74:]
        return [Line(segs=[(TEXT, [(g, Style(fg=r.marks["magenta"], bold=True)), (" ", Style()),
                                   ("Thinking", muted(r)), ("  ", Style()), (ticker, muted(r, italic=True))]),
                           (-116, [(f"{t - it.t0:.1f}s", muted(r))])], item=it.id)]
    first = trunc(it.text, 72)
    return [Line(segs=[(TEXT, [("✻", Style(fg=r.marks["magenta"])), (" ", Style()), (f"Thought {it.meta}", muted(r)),
                               ("  ", Style()), (first, muted(r, italic=True))]),
                       (-116, [("+1 line" if it.id == "th2" else "+2 lines", muted(r)), ("  ▸", muted(r))])], item=it.id)]


def msg_rows(it: S.Item, t: float, r: Roles) -> list[Line]:
    rows = wrap(it.text, WIDTH)
    shown = reveal(rows, S.streamed(it, t))
    return [Line(segs=[(TEXT, [(text, Style())])], item=it.id) for text in shown] or [Line(item=it.id)]


def notice_rows(it: S.Item, t: float, r: Roles, m: Motion) -> list[Line]:
    lines = [Line(segs=[(TEXT, [("◆", Style(fg=r.marks["green"])), (" ", Style()), (it.verb, muted(r)), ("  ", Style()),
                                (it.subject, Style())]),
                        (-116, [(f"{it.meta} · {it.clock}", muted(r)), ("  ▸", muted(r))])], item=it.id)]
    for text in wrap(it.text, 84)[:2]:
        lines.append(Line(segs=[(TEXT + 2, [(text, muted(r))])], item=it.id))
    lines.append(Line(segs=[(TEXT + 2, [("… +3 lines", muted(r))])], item=it.id))
    return fade(lines, m.progress(t, it.t0, 120), r)


def end_rows(it: S.Item, r: Roles) -> list[Line]:
    return [Line(segs=[(TEXT, [("✓", Style(fg=r.marks["green"], bold=True)), (" ", Style()), (it.text, Style()),
                               ("  ", Style()), (it.meta, muted(r))])], item=it.id)]


def document(t: float, r: Roles, m: Motion) -> list[Line]:
    lines: list[Line] = []
    for it in S.visible(t):
        if it.kind == "user":
            chunk = user_turn(it, r)
            chunk = fade(chunk, m.progress(t, it.t0, 160), r)
        elif it.kind == "thought":
            chunk = thought_row(it, t, r, m)
        elif it.kind == "msg":
            chunk = msg_rows(it, t, r)
        elif it.kind in ("tool", "agent"):
            chunk = tool_row(it, t, r, m) + open_body(it, t, r, m)
        elif it.kind == "notice":
            chunk = notice_rows(it, t, r, m)
        else:
            chunk = end_rows(it, r)
        sel = S.selected(t)
        if sel == it.id:
            chunk = select(chunk, r)
        lines += chunk + [blank()]
    return lines


def select(chunk: list[Line], r: Roles) -> list[Line]:
    out = []
    for i, ln in enumerate(chunk):
        if ln.edge or ln.band:
            out.append(ln)
            continue
        if r.select is not None:
            ln = banded([ln], r.select, r)[0]
        if i == 0:
            ln.segs = [(3, [("›", Style(fg=r.marks["blue"], bold=True))])] + ln.segs
        out.append(ln)
    return out


def scanner(t: float, r: Roles, m: Motion) -> list:
    """opencode's comet: 8 cells, the head and a 4-cell tail, bouncing."""
    n = 8
    if not m.full:
        return [("⬝" * n, muted(r))]
    step = int(t / m.interval(60))
    period = 2 * (n - 1)
    pos = step % period
    head, direction = (pos, 1) if pos < n else (period - pos, -1)
    cells = []
    for i in range(n):
        d = (head - i) * direction
        if 0 <= d <= 4:
            if r.ansi:
                st = Style(fg=r.marks["cyan"], bold=d == 0, faint=d >= 3)
            else:
                st = Style(fg=mix(r.bg, r.marks["cyan"], 1.0 - d * 0.18))
            cells.append(("■", st))
        else:
            cells.append(("⬝", muted(r)))
    return cells


def render(t: float, r: Roles, m: Motion, rest_len: int) -> tuple[Canvas, tuple[int, int]]:
    c = Canvas(COLS, ROWS)
    # Title row: plain, no band.
    c.spans(0, 2, [("harbor", Style(bold=True)), ("  claude_code_all_events · Claude Code 2.1.322 · Sonnet 4.5 · main", muted(r))])
    el = S.turn_elapsed(t)
    c.right(0, 118, [("07:13", muted(r)), (f" · {S.fmt_elapsed(el)}" if el else "", muted(r))])
    doc = document(t, r, m)
    off = viewport(doc, HEIGHT, t, m, rest_len)
    paint_doc(c, doc, TOP, HEIGHT, off)
    # Composer: a sheet; it loses its band while the operator navigates the transcript.
    nav = S.NAV_START <= t < S.NAV_END
    focus = 1.0
    if nav:
        focus = 1 - m.progress(t, S.NAV_START, 160)
    elif S.NAV_END <= t < S.NAV_END + 0.5:
        focus = m.progress(t, S.NAV_END, 160)
    sheet = r.sheet
    if sheet is not None and isinstance(sheet, str) and focus < 1:
        sheet = mix(r.bg, sheet, focus)
    elif sheet is not None and focus < 0.5:
        sheet = None
    text = S.composer_text(t)
    body_spans = [("❯", Style(fg=r.marks["blue"], bold=True)), ("  ", Style())]
    if text:
        body_spans.append((text[-100:], Style()))
    else:
        body_spans.append(("Message Claude · / for commands · @ to attach files", muted(r)))
    rows = [Line(segs=[(TEXT - 1, body_spans)])]
    if focus >= 0.5 and (text or t < S.TYPE_PROMPT[1]):
        cur_col = TEXT + 2 + len(text[-100:])
        if cursor_cell(t, m):
            rows[0].segs.append((cur_col, [(" ", Style(reverse=True))]))
    rows.append(Line(segs=[(TEXT - 1, [("Claude Code", Style(fg=None if r.ansi else r.inks["blue"], bold=r.ansi)), (" · Sonnet 4.5 · bypass permissions", muted(r))]),
                           (-116, [("⏎ ", Style()), ("send", muted(r))])]))
    comp = sheet_lines(r, rows, sheet) if sheet is not None else [blank()] + rows + [blank()]
    for i, ln in enumerate(comp):
        ln.paint(c, 34 + i)
    # Status row.
    working = 6.6 <= t < S.TURN_END
    if working:
        c.spans(38, 2, scanner(t, r, m) + [("  esc ", Style()), ("interrupt", muted(r))])
    elif t >= S.TURN_END:
        c.spans(38, 2, [("✓", Style(fg=r.marks["green"], bold=True)), (" Completed", Style()),
                        (f"  ·  {S.tools_done(t)} tools  ·  +{S.lines_added(t)}  ·  1m 07s  ·  $0.00", muted(r))])
    else:
        c.spans(38, 2, [("●", Style(fg=r.marks["green"])), (" Ready", muted(r))])
    keys = [("⏎ ", Style()), ("open", muted(r)), ("   y ", Style()), ("copy", muted(r)), ("   ? ", Style()),
            ("keys", muted(r)), ("   F4 ", Style()), ("Claude TUI", muted(r))]
    c.right(38, 118, keys)
    return c, (TOP, TOP + HEIGHT - 1)
