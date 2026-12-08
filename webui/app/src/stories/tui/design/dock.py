# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Direction F · Dock: now and then (draws from grok and codex).

What is happening now lives in a raised dock above the composer: the running
call with a shimmering label, its elapsed time and the tail of its output, the
streaming thought, a sub-agent's progress. When it finishes it lands in the
transcript above with a brief flash, so the session visibly moves from the dock
into history. The transcript is a calm log (grok): prose with a timestamp,
calls as `◆ Verb subject` rows coloured by kind and status. A score strip under
the title draws the whole turn over time, one cell per 0.7 s, coloured by what
the agent was doing; its head pulses while the turn runs and the selected card
is marked on it.

Effects (base intervals, scaled by ui.motionSpeed):
- dock spinner: braille, 80 ms; the label shimmers (a 4-cell highlight sweeping it, 60 ms per cell; codex)
- dock clock: tenths of a second (100 ms); a token counter while text streams
- score head pulses ▃ <-> ▅ every 200 ms
- landing flash: the new transcript row's background fades from the selection tint over 400 ms (40 ms steps)
- a card opens in place: rows unroll over 160 ms
Reduced motion: static ◆ in the dock, no shimmer, no pulse, no flash; clocks tick.
"""

from __future__ import annotations

import session as S
from castkit import Canvas, Motion, Roles, Style, mix, reveal, rust_spans, wrap
from layout import BRAILLE, Line, banded, blank, cursor_cell, kind_mark, muted, paint_doc, spinner, trunc, viewport

COLS, ROWS = 120, 40
TOP, HEIGHT = 3, 27  # transcript rows 3..29
TEXT = 5
WIDTH = 90
ROLE_OPTIONS = {"user_hue": "blue"}

SCORE_X0, SCORE_X1 = 2, 88
TURN_SECONDS = 67


def clock(t: float) -> str:
    s = 13 * 60 + int(max(0.0, t - 6.6) / (S.TURN_END - 6.6) * TURN_SECONDS) if t < 30 else 14 * 60 + 2
    return f"07:{s // 60:02d}:{s % 60:02d}"


def landing(lines: list[Line], t: float, t1: float, r: Roles, m: Motion) -> list[Line]:
    """A row that just landed from the dock: its background fades out of the selection tint."""
    if r.ansi or not m.full or not (t1 <= t < t1 + m.interval(400)):
        return lines
    p = (t - t1) / m.interval(400)
    p = int(p * 10) / 10
    tint = mix(r.select, r.bg, p)
    return [ln if ln.band else banded([ln], tint, r)[0] for ln in lines]


def tool_line(it: S.Item, r: Roles, t: float) -> list[Line]:
    failed = it.status == "failed"
    g = Style(fg=r.marks["red"] if failed else kind_mark(it.kindtag, r))
    open_id, _, _ = S.open_state(t)
    arrow = "  ▾" if open_id == it.id else ("  ▸" if it.body or it.kindtag in ("bash", "agent") else "")
    meta = (it.meta, Style(fg=r.marks["red"]) if failed else muted(r))
    lines = [Line(segs=[(TEXT, [("◆", g), (" ", Style()), (it.verb, Style(bold=True)), (" ", Style()),
                                (trunc(it.subject, 76), muted(r))]),
                        (-116, [meta, (arrow, muted(r))])], item=it.id)]
    if failed:
        lines.append(Line(segs=[(TEXT + 2, [(it.reason, muted(r, italic=True))])], item=it.id))
    if it.kindtag == "agent":
        lines.append(Line(segs=[(TEXT + 2, [("Read src/utils.rs · Write tests/test_utils.rs +31 · Bash ×2 ", muted(r)),
                                              ("✓", Style(fg=r.marks["green"]))])], item=it.id))
    return lines


def open_lines(it: S.Item, t: float, r: Roles, m: Motion) -> list[Line]:
    open_id, at, opening = S.open_state(t)
    if open_id != it.id:
        return []
    rows = []
    for n, sign, code in it.body:
        add = sign == "+"
        rows.append(Line(segs=[(TEXT + 2, [(f"{n:>3} ", muted(r)), ("+ " if add else "  ", Style(fg=r.marks["green"], bold=True))]
                                + rust_spans(code, r, Style()))], item=it.id, tint=(TEXT + 6, 116, r.add_bg) if add else None))
    rows.append(Line(segs=[(TEXT + 2, [("… +8 lines", muted(r)), ("    ⏎ ", Style()), ("full file", muted(r)),
                                       ("   y ", Style()), ("copy diff", muted(r))])], item=it.id))
    p = m.progress(t, at, 160 if opening else 120)
    rows = rows[: int(round(len(rows) * (p if opening else 1 - p)))]
    if r.well is None or not rows:
        return rows
    return banded([Line(item=it.id)] + rows + [Line(item=it.id)], r.well, r, TEXT, 117)


def document(t: float, r: Roles, m: Motion) -> list[Line]:
    lines: list[Line] = []
    sel = S.selected(t)
    for it in S.visible(t):
        chunk: list[Line] = []
        if it.kind == "user":
            rows = [Line(segs=[(TEXT, [(x, Style())])] + ([(-116, [(clock(it.t0) if it.id == "u2" else "07:13:00", muted(r))])] if i == 0 else []))
                    for i, x in enumerate(wrap(it.text, WIDTH))]
            if r.user is not None:
                rows = banded([Line()] + rows + [Line()], r.user, r)
            else:
                rows[0].segs.insert(0, (3, [("❯", Style(fg=r.marks["blue"], bold=True))]))
            chunk = rows
        elif it.kind == "thought":
            if t < it.t1:
                continue  # in the dock
            chunk = [Line(segs=[(TEXT, [("✻", Style(fg=r.marks["magenta"])), (" ", Style()), (f"Thought {it.meta}", Style(bold=True)),
                                        ("  ", Style()), (trunc(it.text, 70), muted(r, italic=True))]),
                                (-116, [("▸", muted(r))])], item=it.id)]
            chunk = landing(chunk, t, it.t1, r, m)
        elif it.kind == "msg":
            rows = reveal(wrap(it.text, WIDTH), S.streamed(it, t))
            chunk = [Line(segs=[(TEXT, [(x, Style())])], item=it.id) for x in rows] or [Line(item=it.id)]
            if it.id != "bye":
                chunk[0].segs.append((-116, [(clock(it.t0), muted(r))]))
        elif it.kind in ("tool", "agent"):
            if t < it.t1:
                continue  # in the dock
            chunk = landing(tool_line(it, r, t), t, it.t1, r, m) + open_lines(it, t, r, m)
        elif it.kind == "notice":
            chunk = [Line(segs=[(TEXT, [("◆", Style(fg=r.marks["green"])), (" ", Style()), (it.verb, Style(bold=True)), (" ", Style()),
                                        (it.subject, muted(r))]), (-116, [(f"{it.meta}  ▸", muted(r))])], item=it.id)]
            chunk += [Line(segs=[(TEXT + 2, [(x, muted(r))])], item=it.id) for x in wrap(it.text, 88)[:2]]
            chunk = landing(chunk, t, it.t0, r, m)
        else:
            chunk = [Line(segs=[(TEXT, [("✓", Style(fg=r.marks["green"], bold=True)), (" ", Style()), (it.text, Style(bold=True)),
                                        ("  " + it.meta, muted(r))])], item=it.id)]
        if sel == it.id:
            out = []
            for i, ln in enumerate(chunk):
                if not ln.band and r.select is not None:
                    ln = banded([ln], r.select, r)[0]
                if i == 0:
                    ln.segs = [(3, [("›", Style(fg=r.marks["blue"], bold=True))])] + ln.segs
                out.append(ln)
            chunk = out
        lines += chunk + [blank()]
    return lines


# --------------------------------------------------------------------------- the score strip

def activity(t: float) -> list[tuple[float, float, str]]:
    """(start, end, kind) spans of the turn, on the session clock."""
    out = []
    for it in S.ITEMS:
        if it.id in ("u1",) or it.t0 > S.TURN_END:
            continue
        kind = {"thought": "thought", "msg": "msg", "notice": "notice"}.get(it.kind, it.kindtag)
        if it.kind in ("tool",) and it.status == "failed":
            kind = "failed"
        end = it.t1 if it.t1 > it.t0 else it.t0 + 0.2
        out.append((it.t0, end, kind))
    return out


def score(c: Canvas, r: Roles, t: float, m: Motion) -> None:
    if t < 6.6:
        c.spans(1, SCORE_X0, [("no activity yet", muted(r))])
        return
    span = S.TURN_END - 6.6
    width = SCORE_X1 - SCORE_X0
    now = min(t, S.TURN_END)
    sel = S.selected(t)
    sel_item = S.BY_ID.get(sel) if sel else None
    acts = activity(t)
    for i in range(width):
        a = 6.6 + span * i / width
        b = 6.6 + span * (i + 1) / width
        if a > now:
            break
        kinds = [k for (x, y, k) in acts if x < b and y > a and x <= now]
        if not kinds:
            continue
        # Tools win over prose; failures win over everything.
        k = "failed" if "failed" in kinds else next((k for k in kinds if k not in ("msg",)), kinds[0])
        colour = {"failed": r.marks["red"], "msg": r.muted, "notice": r.marks["green"]}.get(k, kind_mark(k, r))
        glyph = "▃"
        if sel_item and sel_item.t0 < b and (sel_item.t1 if sel_item.t1 > sel_item.t0 else sel_item.t0 + 0.2) > a:
            glyph, colour = "▆", r.marks["blue"]
        st = Style(fg=colour, faint=r.muted_faint and colour == r.muted)
        c.put(1, SCORE_X0 + i, glyph, st)
    if t < S.TURN_END:
        head = SCORE_X0 + int((now - 6.6) / span * width)
        pulse = "▅" if (m.full and int(t / m.interval(200)) % 2) else "▃"
        c.put(1, min(head, SCORE_X1 - 1), pulse, Style(fg=r.marks["cyan"]))
    c.right(1, 118, [(f"{S.tools_done(t)} tools · +{S.lines_added(t)} · {S.fmt_elapsed(S.turn_elapsed(t))}", muted(r))])


# --------------------------------------------------------------------------- the dock

def shimmer(label: str, t: float, r: Roles, m: Motion, bold: bool = True) -> list:
    if r.ansi or not m.full:
        return [(label, Style(bold=bold))]
    step = int(t / m.interval(60))
    pos = step % (len(label) + 10) - 4
    out = []
    for i, ch in enumerate(label):
        d = abs(i - pos)
        a = max(0.0, 1 - d / 3)
        out.append((ch, Style(fg=mix(r.muted, "#000000" if r.light else "#ffffff", 0.15) if a == 0 else mix(r.fg, "#000000" if r.light else "#ffffff", a * 0.6), bold=bold)))
    return out


def dock_rows(t: float, r: Roles, m: Motion) -> list[Line]:
    live = [it for it in S.ITEMS if it.kind in ("tool", "agent", "thought") and S.running(it, t)]
    tok = int(max(0.0, t - 6.6) * 9.8) if t < S.TURN_END else 223
    if not live:
        if 6.6 <= t < S.TURN_END:
            head = [(TEXT, [(spinner(t, m, BRAILLE, 80) if m.level != "off" else "◆", Style(fg=r.marks["cyan"], bold=True)),
                            (" ", Style())] + shimmer("Responding", t, r, m)),
                    (-116, [(f"{S.fmt_elapsed(S.turn_elapsed(t))} · ↓ {tok} tokens", muted(r))])]
            return [Line(segs=head), Line(), Line()]
        if t >= S.TURN_END:
            return [Line(segs=[(TEXT, [("✓", Style(fg=r.marks["green"], bold=True)), (" Turn complete", Style(bold=True)),
                                       (f"   1m 07s · {S.tools_done(t)} tools · +{S.lines_added(t)} · ↓ 223 tokens · $0.00", muted(r))])]),
                    Line(segs=[(TEXT + 2, [("2 files changed: src/utils.rs, tests/test_utils.rs", muted(r))])]), Line()]
        return [Line(segs=[(TEXT, [("◇", Style(fg=r.marks["cyan"])), (" Ready", Style(bold=True)), ("   nothing running", muted(r))])]),
                Line(), Line()]
    # The agent runs in the background: show the foreground call if there is one.
    it = next((x for x in live if x.kind != "agent"), live[0])
    g = spinner(t, m, BRAILLE, 80, it.t0) if m.level != "off" else "◆"
    if it.kind == "thought":
        label, subject = "Thinking", ""
    else:
        label, subject = f"Running · {it.verb}", it.subject
    right = f"{t - it.t0:.1f}s · ↓ {tok} tokens"
    room = 116 - len(right) - 3 - (TEXT + 2 + len(label) + 2)
    head = [(TEXT, [(g, Style(fg=r.marks["cyan"], bold=True)), (" ", Style())] + shimmer(label, t, r, m)
             + [("  ", Style()), (trunc(subject, room), muted(r))]),
            (-116, [(right, muted(r))])]
    rows = [Line(segs=head)]
    tail: list[str] = []
    if it.kind == "thought":
        text = it.text[: S.streamed(it, t)]
        tail = wrap(text, 100)[-2:]
        rows += [Line(segs=[(TEXT + 2, [(x, muted(r, italic=True))])]) for x in tail]
    elif it.kindtag == "bash":
        tail = [o for at, o in it.output if t >= at][-2:]
        rows += [Line(segs=[(TEXT + 2, [(x, muted(r))])]) for x in tail]
    elif it.kindtag == "agent":
        done = [mm for mm in it.members if t >= mm[0]]
        pills = []
        for at, mtag, verb, subj, mmeta in done:
            pills += [("◆", Style(fg=kind_mark(mtag, r))), (f" {verb}", Style()), (f" {mmeta}" if mmeta else "", muted(r)), ("   ", Style())]
        rows.append(Line(segs=[(TEXT + 2, pills or [("starting…", muted(r))])]))
        rows.append(Line(segs=[(TEXT + 2, [(f"sub-agent · {len(done)} events · {int((t - it.t0) * 1.6)}s", muted(r))])]))
    elif it.kindtag == "write":
        n = min(13, int((t - it.t0) / (it.t1 - it.t0) * 14))
        rows += [Line(segs=[(TEXT + 2, [(f"+{n} lines · ", muted(r)), (S.UTILS_RS[max(0, n - 1)][:90], muted(r))])])]
    while len(rows) < 3:
        rows.append(Line())
    # A background sub-agent keeps a line in the dock while something else runs.
    bg_agent = next((x for x in live if x.kind == "agent"), None)
    if bg_agent and it is not bg_agent:
        rows[2] = Line(segs=[(TEXT + 2, [("◇", Style(fg=r.marks["magenta"])), (" sub-agent in the background: ", muted(r)),
                                         (bg_agent.subject, Style())])])
    return rows


def render(t: float, r: Roles, m: Motion, rest_len: int) -> tuple[Canvas, tuple[int, int]]:
    c = Canvas(COLS, ROWS)
    c.spans(0, 2, [("◆", Style(fg=r.marks["cyan"], bold=True)), (" harbor", Style(bold=True)),
                   ("  claude_code_all_events · main", muted(r))])
    c.right(0, 118, [("Claude Code 2.1 · Sonnet 4.5 · $0.00", muted(r))])
    score(c, r, t, m)
    doc = document(t, r, m)
    off = viewport(doc, HEIGHT, t, m, rest_len)
    paint_doc(c, doc, TOP, HEIGHT, off)
    # The dock: a raised sheet, 5 rows.
    rows = [Line()] + dock_rows(t, r, m) + [Line()]
    if r.sheet is not None:
        rows = banded(rows, r.sheet, r)
    for i, ln in enumerate(rows):
        ln.paint(c, 30 + i)
    # The composer: the user's tint (what you type becomes a user turn).
    nav = S.NAV_START <= t < S.NAV_END
    text = S.composer_text(t)
    comp = [Line(segs=[(TEXT - 2, [("❯", Style(fg=r.marks["blue"], bold=True)), (" ", Style()),
                                   (text[-100:], Style()) if text else ("Message Claude · / for commands · @ to attach files", muted(r))]),
                       (-116, [("⏎ ", Style()), ("send", muted(r))])])]
    if not nav and (text or t < S.TYPE_PROMPT[1]) and cursor_cell(t, m):
        comp[0].segs.append((TEXT + len(text[-100:]), [(" ", Style(reverse=True))]))
    if r.user is not None and not nav:
        comp = banded([Line()] + comp + [Line()], r.user, r)
    else:
        comp = [Line()] + comp + [Line()]
    for i, ln in enumerate(comp):
        ln.paint(c, 35 + i)
    hints = [("esc ", Style()), ("interrupt", muted(r)), ("   ", Style())] if 6.6 <= t < S.TURN_END else []
    c.spans(38, 2, hints + [("⏎ ", Style()), ("open", muted(r)), ("   j k ", Style()), ("move", muted(r)), ("   y ", Style()),
                            ("copy", muted(r)), ("   ? ", Style()), ("keys", muted(r))])
    c.right(38, 118, [("F4 ", Style()), ("Claude TUI", muted(r))])
    return c, (TOP, TOP + HEIGHT - 1)
