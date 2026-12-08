# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Direction E · Ribbon: identity through gradient, tools as chips (draws from crush).

Each turn opens with a ribbon: the author's chip and a trail of background that
fades from the agent's gradient into the page; while the turn is live a glint
runs along it. Tools are soft tinted chips (the kind's colour mixed into the
background, its ink on top) in an aligned stack; a running chip decodes its
label from scrambled glyphs and then breathes. Inline code in the prose gets a
chip too. The user's turns and the composer share one tinted band.

Effects (base intervals, scaled by ui.motionSpeed):
- ribbon glint: a 6-cell highlight crossing the trail, one cell per 40 ms, every 2.4 s, live turns only
- running chip: label decodes over 8 frames of 40 ms (25 fps), then breathes (tint 30 % <-> 44 %) every 400 ms
- welcome: a half-block gradient wordmark over the empty transcript; it fades out over 240 ms when the prompt is sent
- status spinner: 12 scrambled glyphs under a moving gradient, 50 ms (20 fps) (crush's)
- wordmark dust: a few braille dots re-sprinkle every 240 ms while the agent works
- a card opens in place: rows unroll over 160 ms; selection makes the chip solid
Reduced motion: no glint, no decode (the label at once), no breathing, the
status spinner is a static ●; elapsed times still tick.
"""

from __future__ import annotations

import random
import re

import session as S
from castkit import DEFAULT, Canvas, Motion, Roles, Style, contrast, mix, reveal, rust_spans, solve, wrap
from layout import Line, banded, blank, cursor_cell, fade, muted, paint_doc, trunc, viewport

COLS, ROWS = 120, 40
TOP, HEIGHT = 2, 32
TEXT = 4
SUBJ = 14  # subject column after a chip
WIDTH = 96
ROLE_OPTIONS = {"user_hue": "yellow"}

KIND = {"read": "cyan", "search": "cyan", "list": "cyan", "write": "green", "update": "green",
        "bash": "yellow", "agent": "magenta", "thought": "magenta", "done": "green", "failed": "red"}
ANSI_DARK_CHIP = {"cyan": 6, "green": 2, "yellow": 3, "magenta": 7, "red": 7, "blue": 6}
SCRAMBLE = "0123456789abcdefABCDEF#$%&*+=?@^_~<>"
CODE_RE = re.compile(r"(src/[\w/]+\.rs|tests/[\w/]+\.rs|project\.toml|\w+\(\))")


def chip(r: Roles, kind: str, label: str, solid: bool = False, strength: float = 0.30) -> tuple[str, Style]:
    """A soft chip: the kind's colour mixed into the background, its ink on top. ANSI: reverse video."""
    hue = KIND.get(kind, "blue")
    if r.ansi:
        # Reverse video over the default background, even on a band.
        if r.light:
            return label, Style(fg=1 if kind == "failed" else 0, bg=DEFAULT, reverse=True, bold=True)
        return label, Style(fg=ANSI_DARK_CHIP[hue], bg=DEFAULT, reverse=True, bold=True)
    if solid:
        return label, Style(fg=r.bg, bg=r.inks[hue], bold=True)
    tint = mix(r.bg, r.marks[hue], strength)
    ink = r.inks[hue]
    if contrast(ink, tint) < min(4.5, contrast(r.fg, r.bg)):
        ink = solve(ink, [tint], min(4.5, contrast(r.fg, r.bg)), "#000000" if r.light else "#ffffff")
    return label, Style(fg=ink, bg=tint, bold=True)


def decode(label: str, t: float, t0: float, m: Motion) -> str:
    """The label resolving from scrambled glyphs, left to right over 8 frames of 40 ms."""
    if not m.full:
        return label
    k = int((t - t0) / m.interval(40))
    if k >= 8:
        return label
    rnd = random.Random(int(t0 * 1000) + k)
    shown = int(len(label) * k / 8)
    return "".join(ch if i < shown or ch == " " else rnd.choice(SCRAMBLE) for i, ch in enumerate(label))


def prose(text: str, r: Roles) -> list:
    """Prose spans with inline code as chips."""
    out = []
    for part in CODE_RE.split(text):
        if not part:
            continue
        if CODE_RE.fullmatch(part):
            if r.ansi:
                out.append((part, Style(fg=r.inks["cyan"]) if not r.light else Style(underline=True)))
            else:
                out.append((part, Style(fg=r.inks["magenta"], bg=r.sheet)))
        else:
            out.append((part, Style()))
    return out


def ribbon_row(r: Roles, t: float, m: Motion, who: str, t0: float, t_end: float, right: list) -> Line:
    """The turn's ribbon: the author's chip, a gradient trail; a glint runs along it while live."""
    if who == "You":
        if r.ansi:
            c = ("  You  ", Style(fg=3 if not r.light else 0, bg=DEFAULT, reverse=True, bold=True))
        else:
            tint = mix(r.bg, r.marks["yellow"], 0.34)
            ink = solve(r.on_sheet, [tint], min(4.5, contrast(r.fg, r.bg)), "#000000" if r.light else "#ffffff")
            c = ("  You  ", Style(fg=ink, bg=tint, bold=True))
        return Line(segs=[(TEXT, [c]), (-116, right)], item=None)
    if r.ansi:
        c = ("  ◆ Claude  ", Style(fg=6 if not r.light else 0, bg=DEFAULT, reverse=True, bold=True))
        return Line(segs=[(TEXT, [c, ("  Sonnet 4.5 · 07:13", muted(r))]), (-116, right)])
    g0, g1 = r.grad[0], r.grad[1]
    head = mix(r.bg, g0, 0.42)
    c = ("  ◆ Claude  ", Style(fg=r.on_sheet, bg=head, bold=True))
    segs = [(TEXT, [c, ("  Sonnet 4.5 · 07:13  ", muted(r))])]
    trail_x0, trail_x1 = TEXT + 34, 98
    n = trail_x1 - trail_x0
    live = t0 <= t < t_end and m.full
    glint = -100
    if live:
        cycle = m.interval(2400)
        phase = (t - t0) % cycle
        glint = int(phase / m.interval(40)) - 6
    cells = []
    for i in range(n):
        a = 0.30 * (1 - i / n) ** 1.6
        col = mix(g0, g1, i / n)
        if 0 <= i - glint < 6:
            a = min(0.6, a + 0.22)
        cells.append((" ", Style(bg=mix(r.bg, col, a))))
    segs.append((trail_x0, cells))
    segs.append((-116, right))
    return Line(segs=segs)


def tool_lines(it: S.Item, t: float, r: Roles, m: Motion, sel: bool) -> list[Line]:
    live = S.running(it, t)
    kind = "failed" if (it.status == "failed" and not live) else it.kindtag
    label = f" {it.verb:<8}"
    strength = 0.30
    if live:
        label = " " + decode(f"{it.verb:<8}", t, it.t0, m)
        if m.full and t - it.t0 > m.interval(320):
            strength = 0.44 if int((t - it.t0) / m.interval(400)) % 2 else 0.30
    c = chip(r, kind, label[:9], solid=sel, strength=strength)
    meta = it.meta
    if live:
        secs = t - it.t0
        meta = f"+{min(13, int(secs / (it.t1 - it.t0) * 14))}" if it.kindtag == "write" else f"{secs:.1f}s"
    elif it.status == "failed":
        meta = "✗ failed"
    open_id, _, _ = S.open_state(t)
    arrow = ("  ▾" if open_id == it.id else "  ▸") if (it.body or it.kindtag in ("bash", "agent")) and not live else ""
    meta_st = Style(fg=r.marks["red"]) if it.status == "failed" and not live else muted(r)
    lines = [Line(segs=[(TEXT, [c]), (SUBJ, [(trunc(it.subject, 80), Style())]),
                        (-116, [(meta, meta_st), (arrow, muted(r))])], item=it.id)]
    if it.status == "failed" and not live:
        lines.append(Line(segs=[(SUBJ, [("↳ " + it.reason, muted(r, italic=True))])], item=it.id))
    if it.kindtag == "bash" and live:
        for at, out in it.output:
            if t >= at:
                lines.append(Line(segs=[(SUBJ, [(out, muted(r))])], item=it.id))
    if it.kindtag == "agent":
        pills = []
        for at, mtag, verb, subj, mmeta in it.members:
            if t < at or mtag == "msg":
                continue
            pills += [(verb, muted(r)), (" " + mmeta if mmeta.startswith("+") else "", muted(r)),
                      (" ✓", Style(fg=r.marks["green"])), ("   ", Style())]
        if live:
            pills.append((f"{sum(1 for mm in it.members if t >= mm[0])} events · {int((t - it.t0) * 1.6)}s", muted(r)))
        lines.append(Line(segs=[(SUBJ, pills or [("starting…", muted(r))])], item=it.id))
    return fade(lines, m.progress(t, it.t0, 120), r)


def open_lines(it: S.Item, t: float, r: Roles, m: Motion) -> list[Line]:
    open_id, at, opening = S.open_state(t)
    if open_id != it.id:
        return []
    rows = [Line(segs=[(TEXT + 2, [("src/utils.rs", Style(bold=True)), ("  rust · +7 −0", muted(r))]),
                       (-114, [("⏎ ", Style()), ("full file", muted(r)), ("   y ", Style()), ("copy diff", muted(r))])],
                 item=it.id)]
    for n, sign, code in it.body:
        add = sign == "+"
        sg = (" + " if add else "   ", Style(fg=r.marks["green"], bold=True))
        rows.append(Line(segs=[(TEXT + 2, [(f"{n:>3}", muted(r)), sg] + rust_spans(code, r, Style()))], item=it.id,
                         tint=(TEXT + 5, 116, r.add_bg) if add else None))
    rows.append(Line(segs=[(TEXT + 2, [("… +8 lines", muted(r))])], item=it.id))
    p = m.progress(t, at, 160 if opening else 120)
    rows = rows[: int(round(len(rows) * (p if opening else 1 - p)))]
    if r.well is None or not rows:
        return rows
    pad = Line(item=it.id)
    return banded([pad] + rows + [Line(item=it.id)], r.well, r, TEXT, 117)


def user_lines(it: S.Item, t: float, r: Roles, m: Motion) -> list[Line]:
    rows = [ribbon_row(r, t, m, "You", it.t0, it.t0, [(it.clock, muted(r))])]
    for text in wrap(it.text, WIDTH):
        rows.append(Line(segs=[(TEXT + 1, [(text, Style())])]))
    rows.append(Line())
    if r.user is not None:
        rows = banded([Line()] + rows, r.user, r)
    for ln in rows:
        ln.item = it.id
    return fade(rows, m.progress(t, it.t0, 160), r)


def document(t: float, r: Roles, m: Motion) -> list[Line]:
    lines: list[Line] = []
    sel = S.selected(t)
    prev_kind = None
    for it in S.visible(t):
        chunk: list[Line] = []
        is_sel = sel == it.id
        if it.kind == "user":
            chunk = user_lines(it, t, r, m) + [blank()]
            if it.id == "u1":
                done = t >= S.TURN_END
                right = [(f"{S.fmt_elapsed(S.turn_elapsed(t))} · {S.tools_done(t)} tools · +{S.lines_added(t)}", muted(r))] if t >= 7.0 else []
                if t >= 7.0:
                    chunk += [ribbon_row(r, t, m, "Claude", 7.0, S.TURN_END, right if done else [(S.fmt_elapsed(S.turn_elapsed(t)), muted(r))]), blank()]
        elif it.kind == "thought":
            live = S.running(it, t)
            label = " " + decode("Think   ", t, it.t0, m) if live else " Thought "
            c = chip(r, "thought", label[:9], solid=is_sel)
            if live:
                text = it.text[: S.streamed(it, t)]
                text = text if len(text) <= 84 else "…" + text[-83:]
                right = [(f"{t - it.t0:.1f}s", muted(r))]
            else:
                text = trunc(it.text, 82)
                right = [(it.meta, muted(r)), ("  ▸", muted(r))]
            chunk = [Line(segs=[(TEXT, [c]), (SUBJ, [(text, muted(r, italic=True))]), (-116, right)], item=it.id)]
        elif it.kind == "msg":
            rows = reveal(wrap(it.text, WIDTH), S.streamed(it, t))
            chunk = [Line(segs=[(TEXT + 1, prose(x, r))], item=it.id) for x in rows] or [Line(item=it.id)]
            if prev_kind in ("tool", "agent", "thought"):
                chunk = [blank()] + chunk
            chunk += [blank()]
        elif it.kind in ("tool", "agent"):
            chunk = tool_lines(it, t, r, m, is_sel) + open_lines(it, t, r, m)
        elif it.kind == "notice":
            c = chip(r, "done", " Done    ", solid=is_sel)
            chunk = [Line(segs=[(TEXT, [c]), (SUBJ, [(it.verb + " · ", muted(r)), (it.subject, Style())]),
                                (-116, [(f"{it.meta} · {it.clock}", muted(r)), ("  ▸", muted(r))])], item=it.id)]
            for x in wrap(it.text, 92)[:2]:
                chunk.append(Line(segs=[(SUBJ, [(x, muted(r))])], item=it.id))
            chunk = fade(chunk, m.progress(t, it.t0, 120), r) + [blank()]
        else:
            c = chip(r, "done", " Ended   ")
            chunk = [Line(segs=[(TEXT, [c]), (SUBJ, [(it.text, Style()), ("  " + it.meta, muted(r))])], item=it.id)]
        if is_sel:
            chunk = [ln if ln.item != it.id else _select(ln, r, first=(i == 0)) for i, ln in enumerate(chunk)]
        lines += chunk
        prev_kind = it.kind
    return lines


def _select(ln: Line, r: Roles, first: bool) -> Line:
    if ln.band or ln.edge:
        return ln
    if r.select is not None:
        ln = banded([ln], r.select, r)[0]
    if first:
        ln.segs = [(2, [("›", Style(fg=r.marks["blue"], bold=True))])] + ln.segs
    return ln


GLYPHS = {
    "h": ["#....", "#....", "####.", "#...#", "#...#", "#...#"],
    "a": [".....", ".###.", "#...#", "#...#", "#..##", ".##.#"],
    "r": [".....", "#.##.", "##..#", "#....", "#....", "#...."],
    "b": ["#....", "#....", "####.", "#...#", "#...#", "####."],
    "o": [".....", ".###.", "#...#", "#...#", "#...#", ".###."],
}


def welcome(c: Canvas, r: Roles, t: float, m: Motion) -> None:
    """Before the first prompt: the wordmark in half blocks (6 pixel rows in 3 cell rows), the gradient
    running across it, and the session it will show; it fades out when the prompt is sent."""
    fade_out = m.progress(t, 6.6, 240)
    if t >= 6.6 and fade_out >= 1:
        return
    word = "harbor"
    width = len(word) * 6 - 1
    x0, y0 = (COLS - width) // 2, 13
    stops = [r.marks["magenta"], r.marks["blue"], r.marks["cyan"]] if not r.ansi else None
    for li, ch in enumerate(word):
        g = GLYPHS[ch]
        for cx in range(5):
            x = x0 + li * 6 + cx
            for row in range(3):
                top, bot = g[2 * row][cx] == "#", g[2 * row + 1][cx] == "#"
                if not (top or bot):
                    continue
                glyph = "█" if top and bot else ("▀" if top else "▄")
                if stops:
                    u = (x - x0) / width * 2
                    k = min(1, int(u))
                    col = mix(stops[k], stops[k + 1], u - k)
                    if fade_out > 0:
                        col = mix(col, r.bg, fade_out)
                    st = Style(fg=col)
                else:
                    st = Style(fg=6 if not r.light else 4)
                c.put(y0 + row, x, glyph, st)
    sub = "the activity of claude_code_all_events · Claude Code 2.1.322 · Sonnet 4.5"
    c.put(y0 + 4, (COLS - len(sub)) // 2, sub, muted(r) if fade_out == 0 or r.ansi else Style(fg=mix(r.muted, r.bg, fade_out)))


def wordmark(c: Canvas, r: Roles, t: float, m: Motion) -> None:
    """The wordmark in the gradient's inks, then a trail like a turn's ribbon (glinting while the agent works)."""
    word = "agent harbor"
    if r.ansi:
        c.put(0, TEXT, word, Style(fg=6 if not r.light else None, bold=True))
    else:
        stops = [r.inks["magenta"], r.inks["blue"], r.inks["cyan"]]
        for i, ch in enumerate(word):
            x = i / (len(word) - 1) * 2
            k = min(1, int(x))
            c.put(0, TEXT + i, ch, Style(fg=mix(stops[k], stops[k + 1], x - k), bold=True))
        x0, x1 = TEXT + len(word) + 2, 74
        live = 6.6 <= t < S.TURN_END and m.full
        glint = int(((t - 6.6) % m.interval(2400)) / m.interval(40)) - 6 if live else -100
        n = x1 - x0
        for i in range(n):
            a = 0.26 * (1 - i / n) ** 1.4
            if 0 <= i - glint < 6:
                a = min(0.6, a + 0.2)
            c.put(0, x0 + i, " ", Style(bg=mix(r.bg, mix(r.grad[0], r.grad[2], i / n), a)))
    c.right(0, 118, [("claude_code_all_events · main", muted(r))])


def status_spinner(t: float, r: Roles, m: Motion) -> list:
    if not m.full:
        return [("●", Style(fg=r.marks["magenta"] if not r.ansi else (6 if not r.light else 4)))]
    k = int(t / m.interval(50))
    rnd = random.Random(k)
    out = []
    for i in range(12):
        ch = rnd.choice(SCRAMBLE) if rnd.random() < 0.55 else "."
        if r.ansi:
            out.append((ch, Style(fg=6 if not r.light else 4)))
        else:
            phase = ((i + k) % 24) / 12
            a = phase if phase <= 1 else 2 - phase
            out.append((ch, Style(fg=mix(r.grad[0], r.grad[1], a))))
    return out


def render(t: float, r: Roles, m: Motion, rest_len: int) -> tuple[Canvas, tuple[int, int]]:
    c = Canvas(COLS, ROWS)
    wordmark(c, r, t, m)
    doc = document(t, r, m)
    off = viewport(doc, HEIGHT, t, m, rest_len)
    paint_doc(c, doc, TOP, HEIGHT, off)
    welcome(c, r, t, m)
    # Composer: the user's band (what you type becomes a user turn).
    nav = S.NAV_START <= t < S.NAV_END
    text = S.composer_text(t)
    band = r.user if not nav else None
    rows = [Line(), Line(segs=[(TEXT, [("❯", Style(fg=r.marks["yellow"] if not r.light else r.marks["blue"], bold=True)), ("  ", Style()),
                                      (text[-100:], Style()) if text else ("Message Claude · / for commands · @ to attach files", muted(r))]),
                               (-116, [("⏎ ", Style()), ("send", muted(r))])]), Line()]
    if not nav and (text or t < S.TYPE_PROMPT[1]) and cursor_cell(t, m):
        rows[1].segs.append((TEXT + 3 + len(text[-100:]), [(" ", Style(reverse=True))]))
    if band is not None:
        rows = banded(rows, band, r)
    for i, ln in enumerate(rows):
        ln.paint(c, 35 + i)
    working = 6.6 <= t < S.TURN_END
    if working:
        c.spans(38, TEXT, status_spinner(t, r, m) + [("  Working", Style()), (f"  {S.fmt_elapsed(S.turn_elapsed(t))} · esc to interrupt", muted(r))])
    elif t >= S.TURN_END:
        lab, st = chip(r, "done", " ✓ Completed ")
        c.spans(38, TEXT, [(lab, st), (f"  Sonnet 4.5 · {S.tools_done(t)} tools · +{S.lines_added(t)} · 1m 07s · $0.00", muted(r))])
    else:
        c.spans(38, TEXT, [("Ready", muted(r))])
    c.right(38, 118, [("⏎ ", Style()), ("open", muted(r)), ("   y ", Style()), ("copy", muted(r)), ("   ? ", Style()),
                      ("keys", muted(r)), ("   F4 ", Style()), ("Claude TUI", muted(r))])
    return c, (TOP, TOP + HEIGHT - 1)
