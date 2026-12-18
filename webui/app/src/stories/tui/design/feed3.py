# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The pieces both round-3 versions share: the activity feed (as the WebUI's
task details feed, made terminal-native), the live area, the tide strip, the
composer (the Instructions Card) and the diff view the sidebar opens.

The feed follows specs/Design-System/WebUI/activity-feed.md: human messages
are bubbles (hulls in the user's tint), agent prose has no mark, tool work
between messages is a work strip (a hull of the card surface) with one row
per call, a failure says `exit 1` and its stderr line starts with `!`, paths
are clickable (underlined; the sidebar opens them), cards open one level in
place and text above never moves, the time and the model sit in the right
column on the first event of a run.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Optional

import session3 as S
from castkit import Canvas, Motion, Style, mix, rust_spans, wrap
from harbor import KIND_MARK, Theme, hull, knot, lamp, waterline


@dataclass
class Row:
    segs: list = field(default_factory=list)  # (col, spans); negative col right-aligns at -col
    fill: Optional[tuple] = None  # (x0, x1, bg)
    hull: Optional[tuple] = None  # (role top|mid|bot|one, x0, x1, bg, outer)
    tint: Optional[tuple] = None  # (x0, x1, bg) over the fill
    item: Optional[str] = None

    def paint(self, c: Canvas, r: int) -> None:
        if self.fill and self.fill[2] is not None:
            c.fill(r, self.fill[0], self.fill[1], self.fill[2])
        if self.hull and self.hull[3] is not None:
            role, x0, x1, bg, outer = self.hull
            c.fill(r, x0, x1, bg)
            if bg != outer:
                if role == "one":
                    c.put(r, x0, "▐", Style(fg=bg, bg=outer))
                    c.put(r, x1 - 1, "▐", Style(fg=outer, bg=bg))
                elif role == "top":
                    c.put(r, x0, "▗", Style(fg=bg, bg=outer))
                    c.put(r, x1 - 1, "▖", Style(fg=bg, bg=outer))
                elif role == "bot":
                    c.put(r, x0, "▝", Style(fg=bg, bg=outer))
                    c.put(r, x1 - 1, "▘", Style(fg=bg, bg=outer))
                else:
                    c.put(r, x0, "▐", Style(fg=bg, bg=outer))
                    c.put(r, x1 - 1, "▐", Style(fg=outer, bg=bg))
        if self.tint and self.tint[2] is not None:
            c.fill(r, self.tint[0], self.tint[1], self.tint[2])
        for col, spans in self.segs:
            if col < 0:
                c.right(r, -col, spans)
            else:
                c.spans(r, col, spans)


def hullify(rows: list, x0: int, x1: int, bg, outer) -> list:
    n = len(rows)
    for i, row in enumerate(rows):
        role = "one" if n == 1 else ("top" if i == 0 else ("bot" if i == n - 1 else "mid"))
        row.hull = (role, x0, x1, bg, outer)
    return rows


def ink_on(th: Theme, fg, bg):
    """ANSI dark fallback: default text on an ANSI 0 band becomes ANSI 7."""
    if th.ansi and not th.light and bg == 0 and fg is None:
        return 7
    return fg


def mstyle(th: Theme, **kw) -> Style:
    return Style(fg=th.muted, **kw)


def trunc(text: str, width: int) -> str:
    return text if len(text) <= width else text[: max(0, width - 3)] + "..."


# ----------------------------------------------------------------------------- the feed

def tool_row(e: S.Ev, t: float, th: Theme, x: int, w: int, surface, hover: bool) -> list:
    mark = KIND_MARK["failed"] if e.failed else KIND_MARK[e.tool]
    mcol = th.kind["failed"] if e.failed else th.kind[e.tool]
    text = th.text if not th.ansi else ink_on(th, None, surface)
    muted = th.muted
    open_id, _, _ = S.open_card(t)
    has_body = bool(e.output or e.body)
    disc = ("⌄" if open_id == e.id else "›") if has_body else " "
    meta_st = Style(fg=th.fail_ink if e.failed else muted, bold=e.failed)
    room = w - 26 - len(e.verb)
    subj = trunc(e.subject, room)
    if e.link and e.link in subj:
        pre, _, post = subj.partition(e.link)
        linkst = Style(fg=th.link if hover else text, underline=True, bold=hover)
        subject = [(pre, Style(fg=text)), (e.link, linkst), (post, Style(fg=text))]
    elif e.tool in ("run", "search", "delete") and " " in subj:
        # A command: its name coloured by its exit status (green ok, red failed), the rest as text.
        name, _, rest = subj.partition(" ")
        subject = [(name, Style(fg=th.fail_ink if e.failed else th.ok_ink, bold=True)),
                   (" " + rest, Style(fg=text))]
    else:
        subject = [(subj, Style(fg=text))]
    rows = [Row(segs=[(x + 3, [(mark, Style(fg=mcol, bold=True)), (" ", Style()), (e.verb, Style(fg=muted)), (" ", Style())] + subject),
                      (-(x + w - 3), [(e.meta, meta_st), ("  " + disc, Style(fg=muted))])], item=e.id)]
    if e.failed:
        rows.append(Row(segs=[(x + 5, [("! ", Style(fg=th.state["failed"], bold=True)), (e.output[0], Style(fg=muted))])], item=e.id))
    return rows


def open_rows(e: S.Ev, t: float, th: Theme, x: int, w: int, m: Motion) -> list:
    open_id, at, opening = S.open_card(t)
    if open_id != e.id:
        return []
    out = []
    for line in e.output:
        out.append(Row(segs=[(x + 7, [(line, Style(fg=th.text if not th.ansi else ink_on(th, None, th.card)))])],
                       tint=(x + 5, x + w - 3, th.inset), item=e.id))
    out.append(Row(segs=[(x + 7, [(f"{len(e.output)} lines ∙ 88 B", Style(fg=th.muted)), ("   y ", Style(fg=th.text)),
                                  ("copy", Style(fg=th.muted)), ("   Esc ", Style(fg=th.text)), ("close", Style(fg=th.muted))])], item=e.id))
    p = m.progress(t, at, 160 if opening else 120)
    return out[: int(round(len(out) * (p if opening else 1 - p)))]


def document(t: float, th: Theme, m: Motion, x: int, w: int) -> list:
    rows: list = []
    strip: list = []
    sel = S.selected(t)
    hover_link = S.HOVER_AT <= t < S.NAV_END
    last_run_clock = None

    def flush():
        nonlocal strip
        if strip:
            rows.extend(hullify(strip, x + 1, x + w - 1, th.card, th.page))
            rows.append(Row())
            strip = []

    for e in S.visible(t):
        if e.kind == "tool":
            if S.running(e, t):
                continue  # in the live area until it lands
            r = tool_row(e, t, th, x, w, th.card, hover=(hover_link and e.id == "edit"))
            r += open_rows(e, t, th, x, w, m)
            if sel == e.id and th.hover is not None:
                for rr in r[:1]:
                    rr.tint = (x + 2, x + w - 2, th.hover)
            if sel == e.id:
                r[0].segs.insert(0, (x, [("›", Style(fg=th.link, bold=True))]))
            strip.extend(r)
            continue
        flush()
        if e.kind == "user":
            lines = wrap(e.text, min(w - 26, 84))
            b = []
            for i, ln in enumerate(lines):
                segs = [(x + 4, [(ln, Style(fg=ink_on(th, th.text, th.user)))])]
                if i == 0:
                    segs.append((-(x + w - 4), [(e.clock + " ∙ you", Style(fg=th.muted if not th.ansi else ink_on(th, None, th.user)))]))
                b.append(Row(segs=segs, item=e.id))
            if th.user is None:
                b[0].segs.insert(0, (x + 2, [("›", Style(fg=th.link, bold=True))]))
            rows.extend(hullify(b, x + 1, x + w - 1, th.user, th.page))
            rows.append(Row())
            last_run_clock = None
        elif e.kind == "thought":
            if S.running(e, t):
                continue
            room = w - 34
            rows.append(Row(segs=[(x + 3, [(KIND_MARK["thought"], Style(fg=th.kind["thought"])), (" Thought " + e.meta, Style(fg=th.muted)),
                                           ("  ", Style()), (trunc(e.text, room), Style(fg=th.muted, italic=True))]),
                                  (-(x + w - 3), [("+4 lines  ›", Style(fg=th.muted))])], item=e.id))
            rows.append(Row())
        elif e.kind == "msg":
            n = S.streamed(e, t)
            lines = []
            for para in e.text.split("\n"):
                lines += wrap(para, min(w - 27, 76))
            shown, left = [], n
            for ln in lines:
                if left <= 0:
                    break
                shown.append(ln[:left])
                left -= len(ln) + 1
            for i, ln in enumerate(shown):
                segs = [(x + 3, [(ln, Style(fg=th.text))])]
                if i == 0 and last_run_clock is None:
                    segs.append((-(x + w - 3), [("10:14 ∙ sonnet-4.5" if e.t0 < 30 else "10:16 ∙ sonnet-4.5", Style(fg=th.muted))]))
                    last_run_clock = True
                rows.append(Row(segs=segs, item=e.id))
            if sel == e.id:
                rows[-len(shown)].segs.insert(0, (x, [("›", Style(fg=th.link, bold=True))]))
            rows.append(Row())
        elif e.kind == "done":
            rows.append(Row(segs=[(x + 3, [(KIND_MARK["done"], Style(fg=th.state["done"], bold=True)), (" Done", Style(fg=th.text, bold=True)),
                                           (f"  ∙  {e.meta}  ∙  {S.tools_done(t)} tools  ∙  +30 −8", Style(fg=th.muted))])], item=e.id))
            rows.append(Row())
    flush()
    return rows


# ----------------------------------------------------------------------------- live area

def live_rows(t: float, th: Theme, m: Motion, x: int, w: int) -> list:
    """Three rows on the raised surface: what runs now (the knot), or the session's state (the lamp)."""
    e = S.live_event(t)
    bg = th.raised
    tx = ink_on(th, th.text, bg)
    mu = th.muted
    rows = [Row(), Row(), Row()]
    st = S.state(t)
    if e is not None:
        k = knot(t, m, e.t0)
        if e.kind == "thought":
            head, subj = "Thinking", ""
            txt = e.text[: S.streamed(e, t)]
            tail = wrap(txt, w - 12)[-2:] if txt else []
            body = [(ln, Style(fg=mu, italic=True)) for ln in tail]
        else:
            head, subj = e.verb.replace("Ran", "Running").replace("Read", "Reading").replace("Wrote", "Writing").replace("Edited", "Editing"), e.subject
            frac = (t - e.t0) / (e.t1 - e.t0)
            outs = e.output[: int(frac * (len(e.output) + 1))] if e.output else []
            if e.body:
                outs = [b[3] if isinstance(b, tuple) else b for b in e.body[: int(frac * len(e.body))]][-2:]
            body = [(ln, Style(fg=mu)) for ln in outs[-2:]]
        rows[0].segs = [(x + 3, [(k, Style(fg=th.state["working"], bold=True)), (" ", Style()), (head, Style(fg=tx, bold=True)),
                                 ("  ", Style()), (trunc(subj, w - 44), Style(fg=mu))]),
                        (-(x + w - 3), [(f"{t - e.t0:4.1f}s", Style(fg=tx)), ("  ∙  Pause ", Style(fg=mu)), ("stop", Style(fg=mu))])]
        for i, (ln, s) in enumerate(body):
            rows[1 + i].segs = [(x + 6, [(trunc(ln, w - 10), s)])]
    else:
        q = lamp(t, st, m, S.SEND_1 if st == "working" else S.TURN1_END)
        if st == "idle":
            rows[0].segs = [(x + 3, [(q, Style(fg=th.state["idle"])), (" Ready", Style(fg=tx, bold=True)),
                                     ("  ∙  write the task below; Enter sends, Shift+Enter breaks the line", Style(fg=mu))])]
        elif st == "working":
            k = knot(t, m, S.SEND_1)
            msg = next((ev for ev in S.EVENTS if ev.kind == "msg" and S.running(ev, t)), None)
            rows[0].segs = [(x + 3, [(k, Style(fg=th.state["working"], bold=True)), (" ", Style()),
                                     ("Writing" if msg else "Working", Style(fg=tx, bold=True)),
                                     (f"  ∙  {S.streamed(msg, t) // 4 if msg else 0} tokens" if msg else "", Style(fg=mu))]),
                            (-(x + w - 3), [(S.fmt_clock(S.elapsed(t)), Style(fg=tx)), ("  ∙  Pause ", Style(fg=mu)), ("stop", Style(fg=mu))])]
        elif st == "waiting":
            rows[0].segs = [(x + 3, [(q, Style(fg=th.state["waiting"], bold=True)), (" Waiting for you", Style(fg=tx, bold=True)),
                                     ("  ∙  1 question" + ("  ∙  Alt+] next in inbox" if w >= 100 else ""), Style(fg=mu))]),
                            (-(x + w - 3), [(S.fmt_clock(S.elapsed(t)), Style(fg=mu))])]
        else:
            rows[0].segs = [(x + 3, [("✓", Style(fg=th.state["done"], bold=True)), (" Turn complete", Style(fg=tx, bold=True)),
                                     (f"  ∙  1m 12s  ∙  {S.tools_done(t)} tools  ∙  +30 −8  ∙  $0.41", Style(fg=mu))])]
        # The session's own steps as a waterline: tools done of this turn's calls.
    while len(rows) > 1 and not rows[-1].segs:
        rows.pop()
    if st == "waiting" and e is None:
        bg = th.waiting_bg
    return hullify(rows, x + 1, x + w - 1, bg, th.page)


# ----------------------------------------------------------------------------- tide strip

def tide_strip(c: Canvas, row: int, x0: int, x1: int, t: float, th: Theme, m: Motion) -> None:
    """The session over time on one row: each event's kind mark at its time, the head the lamp."""
    track = th.inset
    c.fill(row, x0, x1, track)
    width = x1 - x0 - 2
    total = 72.0
    sel = S.selected(t)
    now = S.elapsed(t)
    # The part of the session that has happened is a lighter water.
    if th.hover is not None and not th.ansi:
        c.fill(row, x0 + 1, x0 + 1 + min(width, int(now / total * width) + 1), th.hover)
    for e in S.EVENTS:
        if e.t0 > t:
            continue
        pos = S.elapsed(e.t0)
        col = x0 + 1 + min(width - 1, int(pos / total * width))
        if e.kind == "tool":
            ch, fg = (KIND_MARK["failed"], th.kind["failed"]) if e.failed else (KIND_MARK[e.tool], th.kind[e.tool])
        elif e.kind == "thought":
            ch, fg = KIND_MARK["thought"], th.kind["thought"]
        elif e.kind == "user":
            ch, fg = "›", th.link
        elif e.kind == "done":
            ch, fg = KIND_MARK["done"], th.state["done"]
        else:
            ch, fg = "∙", th.muted
        st = Style(fg=fg, bold=True, bg=th.link if sel == e.id else None)
        if sel == e.id:
            st = Style(fg=th.page, bg=th.link, bold=True) if not th.ansi else Style(fg=th.link if th.link is not None else 0, bg=-1, bold=True, reverse=True)
        c.put(row, col, ch, st)
    state = S.state(t)
    if state in ("working",):
        col = x0 + 1 + min(width - 1, int(now / total * width) + 1)
        c.put(row, col, lamp(t, "working", m, S.SEND_1), Style(fg=th.state["working"], bold=True))


# ----------------------------------------------------------------------------- composer

def composer(c: Canvas, bottom: int, x: int, w: int, t: float, th: Theme, m: Motion, rows_total: int,
             focus: bool = True, compact: bool = False) -> int:
    """The Instructions Card: the input (wraps and grows upwards, its bottom edge fixed at `bottom - 1`)
    and its bottom row at `bottom`. Returns the first row it uses."""
    text = S.composer_text(t)
    inner = min(w - 10, 72)
    lines = wrap(text, inner) if text else [""]
    cap = max(3, rows_total // 2 - 6)
    shown = lines[-cap:]
    top = bottom - len(shown)
    bg = th.input
    for i, ln in enumerate(shown):
        r = top + i
        segs = []
        if i == 0:
            segs.append((x + 3, [("›", Style(fg=th.link, bold=True))]))
        if ln:
            segs.append((x + 5, [(ln, Style(fg=ink_on(th, th.text, bg)))]))
        elif not text:
            segs.append((x + 6, [("Message the agent...", Style(fg=th.muted if not th.ansi else ink_on(th, None, bg)))]))
        if i == len(shown) - 1 and focus and (m.level == "off" or not m.full or int(t / m.interval(530)) % 2 == 0):
            segs.append((x + 5 + len(ln), [(" ", Style(reverse=True, fg=ink_on(th, th.text, bg), bg=bg))]))
        Row(segs=segs, hull=("one" if len(shown) == 1 else ("top" if i == 0 else ("bot" if i == len(shown) - 1 else "mid")),
                             x + 1, x + w - 1, bg, th.page)).paint(c, r)
    # The card's bottom row: the view switch, the indicator chips, Go/Stop.
    st = S.state(t)
    tabs = [(" Activity ", Style(fg=ink_on(th, th.text, th.hover), bg=th.hover, bold=True)), (" Native ", Style(fg=th.muted)),
            (" LLM ", Style(fg=th.muted))]
    ctx = 0.12 + S.elapsed(t) / 72 * 0.2
    mu = th.muted
    bar = (waterline(ctx, 6, th, th.state["working"], th.hover) if not th.ansi
           else [("[" + "#" * round(ctx * 6) + "." * (6 - round(ctx * 6)) + "]", Style(fg=mu))])
    groups = [  # in the order CARD-5..25 drops them as the card narrows: changes, halts, rate, all
        [("  sonnet-4.5", Style(fg=th.text)), (f"  ${S.cost(t):.2f}", Style(fg=th.text))],
        [("  $1.80/h", Style(fg=mu))],
        [("  ", Style())] + bar + [(f" {int(ctx * 100)}% ctx", Style(fg=mu))],
        [("  ∙  0 halts prevented", Style(fg=mu))],
        [("  ∙  2 changes recorded", Style(fg=mu))],
    ]
    go = ("Pause ", "Stop") if st == "working" and not text else ("⏎ ", "Go")
    room = w - 6 - sum(len(a) for a, _ in tabs) - len(go[0]) - len(go[1]) - 2
    chips = []
    if not compact:
        keep = len(groups)
        while keep and sum(len(a) for g in groups[:keep] for a, _ in g) > room:
            keep -= 1
        for g in (groups[:keep] if keep >= 3 else []):
            chips += g
    seg = [(x + 2, tabs + chips), (-(x + w - 3), [(go[0], Style(fg=th.text, bold=True)), (go[1], Style(fg=mu))])]
    Row(segs=seg).paint(c, bottom)
    return top


# ----------------------------------------------------------------------------- diff view (the sidebar)

def diff_rows(th: Theme, x: int, w: int, bg) -> list:
    """src/lib.rs as the edit changed it: a sticky header, then a unified diff with old/new gutters."""
    tx = ink_on(th, th.text, bg)
    rows = [Row(segs=[(x + 2, [("M", Style(fg=th.edit_ink, bold=True)), ("  ", Style()), ("src/lib.rs", Style(fg=tx, bold=True)),
                               ("  Modified", Style(fg=th.muted))]),
                      (-(x + w - 2), [("+3 ", Style(fg=th.add_ink)), ("−0", Style(fg=th.del_ink))])]),
            Row(segs=[(x + 2, [("@@ -1,6 +1,9 @@", Style(fg=th.muted))])])]
    for old, new, sign, code in S.LIB_DIFF:
        add = sign == "+"
        g = f"{old or '':>3} {new:>3} "
        rows.append(Row(segs=[(x + 1, [(g, Style(fg=th.muted)),
                                       ("+ " if add else "  ", Style(fg=th.add_ink, bold=True))] + rust_spans(trunc(code, w - 13), _RustRoles(th, bg), Style(fg=tx)))],
                        tint=(x + 9, x + w - 1, th.add_bg) if add else None))
    rows.append(Row())
    rows.append(Row(segs=[(x + 2, [("[ ", Style(fg=tx)), ("previous file", Style(fg=th.muted)),
                                   ("   ] ", Style(fg=tx)), ("next", Style(fg=th.muted)),
                                   ("   f ", Style(fg=tx)), ("full file", Style(fg=th.muted))])]))
    return rows


class _RustRoles:
    """The few roles castkit.rust_spans reads, from a round-3 theme."""

    def __init__(self, th: Theme, bg):
        self.ansi = th.ansi
        self.light = th.light
        self.muted = th.muted
        self.muted_faint = False
        self.inks = {"magenta": th.link, "blue": th.link, "green": th.add_ink}
