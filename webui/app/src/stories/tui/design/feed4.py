# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The pieces both round-4 versions share (TUI-Activity-Design-Directions.md §23+).

The session column, top to bottom: the open questions (rows at the very top,
as the WebUI's TDP-AREQ22), the pinned user message (FST-B-30), the feed in
Dock's manner (§12: quiet prose with its time, one row per call, a bold verb
and the subject in secondary text, a blank row between turns of the story),
the dock (one line per thing that runs now, one line when there is one), the
composer with its send button inside. Then the status bar (with the TUI and
LLM buttons in its centre) and the TUI menu it opens.

Motion: the swell in the dock, the waiting mark's colour, a landed row's
background fading out of the hover tint (400 ms), an opened card's well
fading in (160 ms), the TUI menu fading out in the last 400 ms of its life.
Nothing blinks (the cursor is steady) and nothing changes size over time.
"""

from __future__ import annotations

import pipe4 as P
import session4 as S
from castkit import DEFAULT, Canvas, Motion, Style, mix, wrap
from feed3 import Row, ink_on, trunc
from harbor import Theme, best_ink
from harbor4 import CLOSED, KIND_MARK, OPEN, ease, fade, meta_ink, meta_style, state_mark, swell, sym

MODEL = "sonnet-4.5"
# Reverse video of the terminal's own default pair (never of a band's colour): the no-colour rung's surface.
REV = Style(reverse=True, fg=DEFAULT, bg=DEFAULT)
ING = {"Read": "Reading", "Ran": "Running", "Wrote": "Writing", "Edited": "Editing", "Watched": "Watching"}


def surface(rows: list, x0: int, x1: int, bg, th: Theme) -> list:
    """A surface under `rows`: a plain band over [x0, x1) with square ends, so its left and right edges match."""
    for r in rows:
        r.fill = (x0, x1, bg)
    return rows


def meta(th: Theme, *surfaces, **kw) -> Style:
    """The right column's style on `surfaces` (the first is the one it sits on most)."""
    return meta_style(th, [th.page if s is None and not th.ansi else s for s in surfaces] or [th.page], **kw)


def mono(th: Theme) -> bool:
    return getattr(th, "mono", False)


def rgb_theme(th: Theme) -> bool:
    return not th.ansi


def key_style(th: Theme, bg) -> Style:
    return Style(fg=ink_on(th, th.text, bg), bold=True)


# ----------------------------------------------------------------------------- the feed (Dock's manner)

def _landing(rows: list, t: float, t1: float, th: Theme, m: Motion, x: int, w: int) -> None:
    """A row that just landed from the dock: its background fades out of the hover tint (400 ms)."""
    if not rgb_theme(th) or not m.full or not (t1 <= t < t1 + m.interval(400)):
        return
    p = int((t - t1) / m.interval(400) * 10) / 10
    tint = fade(th, th.hover, th.page, p)
    for r in rows:
        if r.tint is None and r.hull is None:
            r.tint = (x + 1, x + w - 1, tint)


def command_rows(e, t: float, th: Theme, m: Motion, x: int, w: int) -> list:
    """A shell command or pipeline (§30): `◆ Ran $ …` wrapped at its operators, the state in words on the right;
    the stage names and the byte counters are clickable items (their cells are the rows' `hits`)."""
    stages = S.PIPES[e.id]
    words, failed = P.summary(stages)
    ink = P.Ink(th, None)
    opened = S.open_card(t)
    open_hit = opened[1] if opened and opened[0] == e.id else None
    hov = S.hover_hit(t)
    hover = hov[1] if hov and hov[0] == e.id else None
    recovered = failed and words.startswith("stage")
    mark = KIND_MARK["failed"] if failed and not recovered else KIND_MARK[e.tool]
    mcol = th.kind["failed"] if failed and not recovered else (th.kind["delete"] if recovered else th.kind.get(e.tool, th.kind["search"]))
    right = meta(th, th.page, th.hover)
    word_st = Style(fg=th.fail_ink, bold=True) if failed else right
    disc = OPEN if open_hit else CLOSED
    tail = [(words, word_st), ("  " + disc, right)]
    x0 = x + 5 + len(e.verb) + 1
    width = (x + w - 3) - x0 - sum(len(a) for a, _ in tail) - 2
    lines = P.layout(stages, width, ink, t, m, open_hit=open_hit, hover_hit=hover)
    rows = []
    for k, line in enumerate(lines):
        segs, hits, col = [], {}, x0
        for text, st, hit in line:
            if hit:
                hits[hit] = col
            col += len(text)
        segs.append((x0, [(text, st) for text, st, _ in line]))
        if k == 0:
            segs.insert(0, (x + 3, [(mark, Style(fg=mcol, bold=True)), (" ", Style()), (e.verb, Style(fg=th.text, bold=True))]))
            segs.append((-(x + w - 3), tail))
        r = Row(segs=segs, item=e.id)
        r.hits = hits
        rows.append(r)
    return rows


def tool_rows(e, t: float, th: Theme, m: Motion, x: int, w: int, hover_link: bool) -> list:
    if e.id in S.PIPES:
        return command_rows(e, t, th, m, x, w)
    mark = KIND_MARK["failed"] if e.failed else KIND_MARK[e.tool]
    mcol = th.kind["failed"] if e.failed else th.kind.get(e.tool, th.kind["search"])
    mu = th.muted
    has_body = bool(e.output or e.body)
    disc = CLOSED if has_body else " "
    subj = trunc(e.subject, w - 24 - len(e.verb) - len(e.meta))
    if e.link and e.link in subj:
        pre, _, post = subj.partition(e.link)
        subject = [(pre, Style(fg=mu)), (e.link, Style(fg=th.link if hover_link else mu, underline=True, bold=hover_link)),
                   (post, Style(fg=mu))]
    elif e.failed and " " in subj:
        name, _, rest = subj.partition(" ")
        subject = [(name, Style(fg=th.fail_ink, bold=True)), (" " + rest, Style(fg=mu))]
    else:
        subject = [(subj, Style(fg=mu))]
    right = meta(th, th.page, th.hover)
    meta_st = Style(fg=th.fail_ink, bold=True) if e.failed else right
    rows = [Row(segs=[(x + 3, [(mark, Style(fg=mcol, bold=True)), (" ", Style()), (e.verb, Style(fg=th.text, bold=True)),
                               (" ", Style())] + subject),
                      (-(x + w - 3), [(e.meta, meta_st), ("  " + disc, right)])], item=e.id)]
    if e.failed:
        rows.append(Row(segs=[(x + 5, [("! ", Style(fg=th.state["failed"], bold=True)), (e.output[0], Style(fg=mu))])],
                        item=e.id))
    return rows


def open_rows(e, t: float, th: Theme, m: Motion, x: int, w: int) -> list:
    """An opened stage or pipe, as in Tide: one empty row under the line, then a well (the inset surface, a padding
    row above and below, the same margin on both sides), then one empty row. Its colour fades in (160 ms); nothing
    above it moves. A stage: its exit, duration, bytes in and out, its output with line numbers, stderr marked `!`.
    A pipe: its bytes as text with line numbers, or as a hex dump with an ASCII column."""
    opened = S.open_card(t)
    if not opened or opened[0] != e.id:
        return []
    kind, i = opened[1]
    stages = S.PIPES[e.id]
    at = S.OPEN_AT if kind == "stage" else S.HEX_AT
    inset = th.inset if th.inset is not None else th.raised  # ANSI 0 on a 16-colour dark palette
    well = fade(th, th.page, inset, m.progress(t, at, 160)) if rgb_theme(th) else inset
    text = ink_on(th, th.text, inset)
    mu, _ = meta_ink(th, inset if inset is not None else th.page)
    mu_st = Style(fg=mu if not (th.ansi and inset is None) else th.muted)
    band = (x + 3, x + w - 3, well)
    inner = w - 12
    body: list = []

    def numbered(lines, errs=()):
        digits = len(str(max(1, len(lines) + len(errs))))
        n = 0
        for ln in lines:
            n += 1
            body.append([(f"  {n:>{digits}}  ", mu_st), (P_trunc(ln, inner - digits - 4), Style(fg=text))])
        for ln in errs:
            n += 1
            body.append([("! ", Style(fg=th.state["failed"] if rgb_theme(th) else text, bold=True)), (f"{n:>{digits}}  ", mu_st),
                         (P_trunc(ln, inner - digits - 4), Style(fg=text))])

    if kind == "stage":
        st = stages[i]
        prev = stages[i - 1] if i and stages[i].op == "|" else None
        state = {"success": f"exit {st.exit}", "failure": f"exit {st.exit}", "skipped": "not executed",
                 "running": "running"}[st.status]
        bad = st.status == "failure"
        facts = [] if st.status == "skipped" else [f"{st.ms} ms", f"in {P.format_bytes(prev.out) if prev and prev.out is not None else '0 B'}",
                                                     f"out {P.format_bytes(st.out or 0)}"]
        head = [(f"stage {i + 1}  ", Style(fg=text, bold=True)), (P_trunc(st.cmd, inner - 40), mu_st)]
        right = [(state, Style(fg=th.fail_ink if bad and not th.ansi else text, bold=True))] + \
                [(f"  ∙  {f}", mu_st) for f in facts]
        body.append(("head", head, right))
        out = st.stdout or ([ln for ln in (st.data or b"").decode("utf-8", "replace").splitlines()] if st.data and P.is_text(st.data) else [])
        if st.status == "skipped":
            body.append([("  not run: ", mu_st), (f"{stages[i - 1].cmd.split()[0]} exited {stages[i - 1].exit}", Style(fg=text))])
        elif out or st.stderr:
            numbered(out[:6], st.stderr)
        else:
            body.append([("  no output", mu_st)])
    else:
        st = stages[i]
        data = st.data or b""
        nxt = stages[i + 1].cmd.split()[0] if i + 1 < len(stages) else ""
        binary = not P.is_text(data)
        head = [(f"pipe {i + 1}", Style(fg=text, bold=True)), (f"  {st.cmd.split()[0]} | {nxt}", mu_st)]
        right = [(f"{len(data):,} bytes", Style(fg=text, bold=True)), ("  ∙  binary" if binary else "  ∙  text", mu_st)]
        body.append(("head", head, right))
        shown = 8
        if binary:
            per = 16 if inner >= 78 else 8
            dump = P.hexdump(data[: P.PREVIEW], per)
            for off, hexpart, asc in dump[:shown]:
                body.append([(f"  {off}  ", mu_st), (hexpart, Style(fg=text)), ("  ", Style()), (asc, mu_st)])
            left = len(data) - min(len(data), shown * per)
        else:
            lines = data.decode("utf-8").splitlines()
            numbered(lines[:shown])
            left = len("\n".join(lines[shown:]).encode())
        if left > 0:
            body.append([(f"  ... {left:,} more bytes", mu_st)])
    rows = [Row(item=e.id), Row(fill=band, item=e.id)]
    for b in body:
        if isinstance(b, tuple):
            _, head, right = b
            rows.append(Row(segs=[(x + 6, head), (-(x + w - 6), right)], fill=band, item=e.id))
            rows.append(Row(fill=band, item=e.id))
        else:
            rows.append(Row(segs=[(x + 5, b)], fill=band, item=e.id))
    rows += [Row(fill=band, item=e.id), Row(item=e.id)]
    return rows


def P_trunc(text: str, width: int) -> str:
    return trunc(text, max(4, width))


def document(t: float, th: Theme, m: Motion, x: int, w: int, with_open: bool = True) -> list:
    blocks: list = []  # (kind, rows)
    sel = S.selected(t)
    hover_link = S.HOVER_AT <= t < S.SIDEBAR_CLOSE
    after_user = True
    mu = th.muted
    for e in S.visible(t):
        rows: list = []
        if e.kind == "tool":
            if S.running(e, t):
                continue  # in the dock until it lands
            rows = tool_rows(e, t, th, m, x, w, hover_link and e.id == "edit")
            _landing(rows, t, e.t1, th, m, x, w)
            if with_open:
                rows += open_rows(e, t, th, m, x, w)
        elif e.kind == "user":
            lines = wrap(e.text, min(w - 26, 84))
            for i, ln in enumerate(lines):
                segs = [(x + 3, [(ln, Style(fg=ink_on(th, th.text, th.user)))])]
                if i == 0:
                    segs.append((-(x + w - 3), [(e.clock + " ∙ you", meta(th, th.user))]))
                rows.append(Row(segs=segs, item=e.id))
            if th.user is None:
                rows[0].segs.insert(0, (x + 1, [("›", Style(fg=th.link, bold=True))]))
            surface(rows, x + 1, x + w - 1, th.user, th)
            after_user = True
        elif e.kind == "thought":
            if S.running(e, t):
                continue
            rows = [Row(segs=[(x + 3, [(KIND_MARK["thought"], Style(fg=th.kind["thought"], bold=True)), (" ", Style()),
                                       ("Thought", Style(fg=th.text, bold=True)), (f" {e.meta}  ", Style(fg=mu)),
                                       (trunc(e.text, w - 34), Style(fg=mu, italic=True))]),
                              (-(x + w - 3), [("+4 lines  " + CLOSED, meta(th, th.page, th.hover))])], item=e.id)]
            _landing(rows, t, e.t1, th, m, x, w)
        elif e.kind == "msg":
            lines = []
            for para in e.text.split("\n"):
                lines += wrap(para, min(w - 22, 76))
            left = S.streamed(e, t)
            for i, ln in enumerate(lines):
                if left <= 0:
                    break
                segs = [(x + 3, [(ln[:left], Style(fg=th.text))])]
                if i == 0:
                    stamp = f"{MODEL} ∙ {e.clock}" if after_user else e.clock
                    segs.append((-(x + w - 3), [(stamp, meta(th, th.page, th.hover))]))
                rows.append(Row(segs=segs, item=e.id))
                left -= len(ln) + 1
            after_user = False
        elif e.kind == "ask":
            answered = not S.question_open(t)
            rows = [Row(segs=[(x + 3, [(KIND_MARK["agent"], Style(fg=th.state["waiting"], bold=True)), (" ", Style()),
                                       ("Asked you", Style(fg=th.text, bold=True)), (" ", Style()), (trunc(e.text, w - 36), Style(fg=mu))]),
                              (-(x + w - 3), [("answered" if answered else "open", meta(th, th.page, th.hover))])], item=e.id)]
        elif e.kind == "done":
            rows = [Row(segs=[(x + 3, [("✓", Style(fg=th.state["done"], bold=True)), (" ", Style()),
                                       ("Done", Style(fg=th.text, bold=True)),
                                       (f"  ∙  {e.meta}  ∙  {S.tools_done(t)} tools  ∙  +30 −8", Style(fg=mu))])], item=e.id)]
        if not rows:
            continue
        if sel == e.id:
            if th.hover is not None:
                rows[0].tint = (x + 1, x + w - 1, th.hover)
            rows[0].segs.insert(0, (x + 1, [("›", Style(fg=th.link, bold=True))]))
        blocks.append(("tool" if e.kind == "tool" else e.kind, rows))
    out: list = []
    prev = None
    for kind, rows in blocks:
        last_blank = out and not out[-1].segs and out[-1].fill is None and out[-1].tint is None
        if out and not (kind == "tool" and prev == "tool") and not last_blank:
            out.append(Row())
        out += rows
        prev = kind
    out.append(Row())
    return out


# ----------------------------------------------------------------------------- the top of the column

def question_rows(t: float, th: Theme, m: Motion, x: int, w: int) -> list:
    """The open question (TDP-AREQ22): one row at the very top; open, it grows down over the feed into its form."""
    if not S.question_open(t):
        return []
    bg = th.waiting_bg
    tx = ink_on(th, th.text, bg)
    mu = th.muted if not th.ansi else ink_on(th, None, bg)
    f = S.form(t)
    lk = th.link if rgb_theme(th) else tx  # the link colour is no text colour on a 16-colour band
    if mono(th) or bg is None:
        chip = REV(bold=True)
    elif th.ansi:
        chip = Style(fg=ink_on(th, None, bg), bold=True)
    else:
        chip = Style(fg=ink_on(th, best_ink(th, bg, th.state["waiting"]), bg), bold=True)
    head = Row(segs=[(x + 3, [(" Question " if chip.reverse else "Question", chip), ("  claude  ", Style(fg=mu)),
                              (trunc(S.QUESTION, w - 30), Style(fg=tx, bold=True))]),
                     (-(x + w - 3), [(OPEN if f is not None else CLOSED, meta(th, bg))])], item="question")
    rows = [head]
    if f is not None:
        rows.append(Row())
        for i, opt in enumerate(S.OPTIONS):
            picked = f == i
            rows.append(Row(segs=[(x + 3, [("›" if picked else " ", Style(fg=th.link, bold=True)), (" ", Style()),
                                           (str(i + 1), Style(fg=lk if picked else tx, bold=True)), ("  ", Style()),
                                           (opt, Style(fg=tx, bold=picked))])]))
        rows.append(Row(segs=[(x + 7, [("or write another answer in the composer", Style(fg=mu))]),
                              (-(x + w - 3), [(sym(th, "⏎ ", ""), Style(fg=lk if f >= 0 else mu, bold=True)),
                                              ("Send", Style(fg=lk if f >= 0 else mu, bold=True))])]))
        rows.append(Row())
    return surface(rows, x + 1, x + w - 1, bg, th)


def pinned_row(e, th: Theme, x: int, w: int) -> Row:
    """The user message in effect, stuck to the top of the feed (FST-B-30): one line, its time."""
    text = trunc(e.text, w - 26)
    if th.user is None:
        pad = " " * (w - 2)
        return Row(segs=[(x + 1, [(pad, REV)]), (x + 2, [("› ", REV(bold=True)), (text, REV)]),
                         (-(x + w - 2), [(e.clock + " ∙ you ", REV)])], item="pin")
    row = Row(segs=[(x + 3, [(text, Style(fg=ink_on(th, th.text, th.user)))]),
                    (-(x + w - 3), [(e.clock + " ∙ you", meta(th, th.user))])],
              item="pin")
    return surface([row], x + 1, x + w - 1, th.user, th)[0]


# ----------------------------------------------------------------------------- the dock

def _hidden(e) -> bool:
    return any(e.subject.startswith(h) for h in S.HIDDEN_MONITORS)


def dock_rows(t: float, th: Theme, m: Motion, x: int, w: int) -> list:
    """One line per thing running now (calls, the thought, background commands, monitors); one line of the
    session's state when nothing runs. The per-session monitors (ah agent monitor) are left out."""
    bg = th.raised
    tx = ink_on(th, th.text, bg)
    mu = th.muted if not th.ansi else ink_on(th, None, bg)
    rows = []
    running = [e for e in S.live(t) if not _hidden(e)]
    more = len(running) - 4 if len(running) > 4 else 0
    for e in running[: 3 if more else 4]:
        secs = f"{int(t - e.t0)}s"
        if e.kind == "thought":
            g, gst = swell(t, m, e.t0), Style(fg=th.state["working"], bold=True)
            label, subj = "Thinking", ""
            tail = e.text[: S.streamed(e, t)]
            detail = [(trunc(tail[-(w - 40):] if len(tail) > w - 40 else tail, w - 30), Style(fg=mu, italic=True))]
        else:
            if e.tool == "monitor":
                g, gst = KIND_MARK["monitor"], Style(fg=th.kind.get("monitor", th.kind["search"]), bold=True)
            else:
                g, gst = swell(t, m, e.t0), Style(fg=th.state["working"], bold=True)
            label, subj = ING.get(e.verb, e.verb), e.subject
            frac = (t - e.t0) / max(0.01, e.t1 - e.t0)
            out = e.output[: max(1, int(frac * len(e.output)))] if e.output else []
            if e.body and not e.output:
                n = int(frac * len(e.body))
                out = [f"+{n} lines"]
            detail = [("  ∙  " + out[-1], Style(fg=mu))] if out else []
            detail = [(trunc("".join(s for s, _ in detail), w - 30 - len(label) - len(subj)), Style(fg=mu))] if detail else []
        if e.id in S.PIPES:  # a running command: its live line, the counters growing
            frac = max(0.0, min(1.0, (t - e.t0) / max(0.01, e.t1 - e.t0)))
            live = [P.Stage(st.cmd, op=st.op, status="running", exit=None, out=st.out) for st in S.PIPES[e.id]]
            line = P.layout(live, w - 24 - len(label), P.Ink(th, bg), t, m, frac=frac, wrap=False)[0]
            subj, detail = "", [(text, st) for text, st, _ in line]
        rows.append(Row(segs=[(x + 3, [(g, gst), (" ", Style()), (label, Style(fg=tx, bold=True)), ("  ", Style()),
                                       (subj, Style(fg=mu))] + detail),
                              (-(x + w - 3), [(secs, meta(th, bg))])]))
    if more:
        rows.append(Row(segs=[(x + 5, [(f"+{more + 1} more", Style(fg=mu))])]))
    if not rows:
        st = S.state(t)
        g, gst = state_mark(t, st, th, m, bg, S.SEND_1)
        msg = S.writing(t)
        if st == "idle":
            body = [(" Ready", Style(fg=tx, bold=True))]
        elif st == "working":
            body = [(" Writing" if msg else " Working", Style(fg=tx, bold=True)),
                    (f"  ∙  {S.streamed(msg, t) // 4} tokens" if msg else "", Style(fg=mu))]
        elif st == "waiting":
            body = [(" Waiting for you", Style(fg=tx, bold=True)), ("  ∙  1 question, at the top", Style(fg=mu))]
        else:
            body = [(" Turn complete", Style(fg=tx, bold=True)), ("  ∙  your turn", Style(fg=mu))]
        right = [(S.fmt_clock(S.elapsed(t)), meta(th, bg))] if st in ("working", "waiting") else []
        rows.append(Row(segs=[(x + 3, [(g, gst)] + body), (-(x + w - 3), right)]))
    # One padding row of the band above and below while anything runs or the session waits; at rest, one line.
    if running or S.state(t) in ("working", "waiting"):
        rows = [Row()] + rows + [Row()]
    return surface(rows, x + 1, x + w - 1, bg, th)


# ----------------------------------------------------------------------------- the composer

def composer(c: Canvas, bottom: int, x: int, w: int, t: float, th: Theme, m: Motion, focus: bool, targets: dict) -> int:
    """The composer: a surface with a padding row above and below its lines (which wrap and grow upwards, the
    bottom edge fixed at `bottom`), the send button inside on the last line. Returns its top row."""
    text = S.composer_text(t)
    lines = (wrap(text, min(w - 20, 76)) if text else [""])[-6:]
    bg = th.input
    tx = ink_on(th, th.text, bg)
    mu = th.muted if not th.ansi else ink_on(th, None, bg)
    rows = [Row()]
    for i, ln in enumerate(lines):
        segs = []
        if i == 0:
            segs.append((x + 3, [("›", Style(fg=th.link, bold=True))]))
        if ln:
            segs.append((x + 5, [(ln, Style(fg=tx))]))
        elif not text:
            segs.append((x + 5, [("Message the agent", Style(fg=mu))]))
        if i == len(lines) - 1:
            if focus and text:
                segs.append((x + 5 + len(ln), [(" ", Style(reverse=True, fg=tx, bg=bg))]))
            elif focus:
                segs.insert(1, (x + 5, [("M", Style(reverse=True, fg=mu, bg=bg))]))
            working = S.state(t) == "working"
            if text or not working:
                ink = (th.link if rgb_theme(th) else tx) if text else mu
                button = [(sym(th, "⏎ ", ""), Style(fg=ink, bold=True)), ("Send", Style(fg=ink, bold=True))]
            else:
                button = [("Stop", Style(fg=tx, bold=True))]
            segs.append((-(x + w - 3), button))
            targets["send"] = (bottom - 1, x + w - 6)
        rows.append(Row(segs=segs))
    rows.append(Row())
    if bg is None:
        rows = rows[1:-1]
    surface(rows, x + 1, x + w - 1, bg, th)
    top = bottom - len(rows) + 1
    for i, r in enumerate(rows):
        r.paint(c, top + i)
    return top


# ----------------------------------------------------------------------------- the session column

def column(c: Canvas, t: float, th: Theme, m: Motion, x: int, w: int, top: int, bottom: int, targets: dict,
           focus: bool = True):
    """Questions, the pinned message, the feed, the dock and the composer in [x, x+w) between rows top and bottom.
    Returns the feed's scroll region."""
    comp_top = composer(c, bottom, x, w, t, th, m, focus, targets)
    dock = dock_rows(t, th, m, x, w)
    dock_top = comp_top - len(dock)  # directly on the composer: one unit, as in Dock
    for i, r in enumerate(dock):
        r.paint(c, dock_top + i)
    qrows = question_rows(t, th, m, x, w)
    ftop = top + (1 if qrows else 0)
    fbot = dock_top - 2
    height = fbot - ftop + 1
    base = document(t, th, m, x, w, with_open=False)
    doc = document(t, th, m, x, w)
    follow = max(0, len(base) - height)
    u1 = next((i for i, r in enumerate(base) if r.item == "u1"), 0)
    pipe = next((i for i, r in enumerate(base) if r.item == "bin"), None)
    rest = max(0, follow - u1)
    mid = max(0, min(rest, follow - (pipe - 6))) if pipe is not None else 0
    if S.SCROLL_UP[0] <= t < S.SCROLL_DOWN[0]:
        back = S.scroll_back(t, rest)
    elif S.SCROLL_DOWN[0] <= t < S.SCROLL_DOWN[1]:
        p = (t - S.SCROLL_DOWN[0]) / (S.SCROLL_DOWN[1] - S.SCROLL_DOWN[0])
        back = int(rest + (mid - rest) * p)
    elif S.SCROLL_DOWN[1] <= t < S.Q_SEND:
        back = mid
    else:
        back = 0
    off = follow - back
    sel = S.selected(t)
    first = next((i for i, r in enumerate(base) if r.item == sel), None) if sel else None
    if first is not None and not off + 1 <= first < off + height - 2:
        off = max(0, min(follow, first - 4))
    users = [(i, r.item) for i, r in enumerate(base) if r.item in ("u1", "u2") and (i == 0 or base[i - 1].item != r.item)]
    pin = None
    for i, item in users:
        if i < off:
            pin = S.BY_ID[item]
    if pin is not None:
        pinned_row(pin, th, x, w).paint(c, ftop)
        ftop += 1
        height -= 1
        off += 1
    for i, rr in enumerate(doc[off: off + height]):
        rr.paint(c, ftop + i)
        for hit, col in getattr(rr, "hits", {}).items():
            if rr.item == "mid" and hit == ("stage", 1):
                targets["stage"] = (ftop + i, col + 1)
            if rr.item == "bin" and hit == ("bytes", 1):
                targets["counter"] = (ftop + i, col + 2)
        if rr.item == "edit" and "link" not in targets:
            targets["link"] = (ftop + i, x + 16)
    targets["outside"] = (ftop + height // 2, x + w // 2 + 10)
    # The question header, then its form over the feed (the feed does not move).
    for i, r in enumerate(qrows):
        r.paint(c, top + i)
    if qrows:
        targets["question"] = (top, x + 30)
    return ftop, fbot


# ----------------------------------------------------------------------------- the status bar

def status_bar(c: Canvas, row: int, cols: int, t: float, th: Theme, m: Motion, targets: dict, mux: bool) -> None:
    """The session viewer's row (Session-Viewer-Status-Bar.md, SVSB-AREQ14, SVSB-AREQ19): the leader caption,
    shortcuts and the focus's hints on the left; the TUI and LLM buttons centred; the indicators on the right."""
    bg = th.chrome
    tx = ink_on(th, th.text, bg)
    mu = th.muted if not th.ansi else ink_on(th, None, bg)
    c.fill(row, 0, cols, bg)
    k = key_style(th, bg)
    st = S.state(t)
    waiting = S.question_open(t)
    hint = None
    if S.menu(t):
        hint = [("F4 ", k), ("switch", Style(fg=mu)), ("  Esc ", k), ("close", Style(fg=mu))]
    elif S.form(t) is not None:
        hint = [("1 2 ", k), ("pick", Style(fg=mu)), ("  Esc ", k), ("close", Style(fg=mu))]
    elif S.HOVER_AT <= t < S.CLICK_AT:
        hint = [("Enter ", Style(fg=th.link if rgb_theme(th) else tx, bold=True)), ("opens src/lib.rs in the sidebar", Style(fg=tx))]
    elif S.sidebar_open(t):
        hint = [("Esc ", k), ("close the sidebar", Style(fg=mu))]
    elif S.open_card(t):
        hint = [("y ", k), ("copy", Style(fg=mu)), ("  Esc ", k), ("close", Style(fg=mu))]
    elif S.SCROLL_UP[0] <= t < S.Q_SEND:
        hint = [("End ", k), ("latest", Style(fg=mu))]
    elif S.composer_text(t):
        hint = [("Shift+Enter ", k), ("newline", Style(fg=mu))]
    elif st == "working":
        hint = [("Esc ", k), ("interrupt", Style(fg=mu))]
    # (priority, spans): the higher is kept longer (SVSB-AREQ15).
    left = [(5, [("Ctrl+6", k), (" then key", Style(fg=mu))])]
    if mux:  # New conversation only under Agent Harbor's own multiplexer (SVSB-AREQ18)
        left.append((20, [("n ", k), ("New conversation", Style(fg=mu))]))
    left.append((40, [("? ", k), ("All shortcuts", Style(fg=mu))]))
    if waiting:
        g, gst = state_mark(t, "waiting", th, m, bg)
        left.append((95, [(g, gst), (" 1", Style(fg=tx, bold=True))]))
    left.append((90, [("Alt+] ", k), ("Next in inbox", Style(fg=mu))]))
    if hint:
        left.append((99, hint))
    ctx = 0.12 + S.elapsed(t) / 72 * 0.2
    right = [(75, [(MODEL, Style(fg=tx))]), (80, [(f"${S.cost(t):.2f}", Style(fg=tx))]), (50, [("$1.80/h", Style(fg=mu))]),
             (85, [(f"{int(ctx * 100)}% ctx", Style(fg=mu))]), (70, [("0 halts prevented", Style(fg=mu))]),
             (65, [(f"{len(S.changes(t))} changes recorded", Style(fg=mu))])]
    # The centre: the view buttons, anchored at the row's middle so nothing moves when the sides change.
    menu_open = S.menu(t) is not None
    if mono(th) or th.ansi:
        on_st = REV(bold=True)
    else:
        on_st = Style(fg=ink_on(th, th.text, th.hover), bg=th.hover, bold=True)
    centre = [(" TUI ", on_st), ("  ", Style()), (" LLM ", Style(fg=mu))]
    cw = sum(len(s) for s, _ in centre)
    c0 = (cols - cw) // 2
    c.spans(row, c0, centre)
    targets["tui"] = (row, c0 + 2)
    targets["tui_col"] = c0
    if menu_open:
        joined = mix(th.hover, th.text, 0.06) if rgb_theme(th) and not mono(th) and th.light else on_st.bg
        c.put(row, c0, " TUI ", on_st(underline=True, bg=joined))

    def width(group):
        return sum(sum(len(s) for s, _ in sp) for _, sp in group) + 3 * max(0, len(group) - 1)

    def fit(group, room):
        group = list(group)
        while group and width(group) > room:
            group.remove(min(group, key=lambda g: g[0]))
        return group

    left = fit(left, c0 - 5)
    right = fit(right, cols - (c0 + cw) - 5)

    def spans(group, docked_first=False):
        out = []
        for i, (_, sp) in enumerate(group):
            if i:
                out.append(("  " if (docked_first and i == 1) else " ∙ ", Style(fg=mu)))
            out += sp
        return out

    c.spans(row, 1, spans(left, docked_first=left[:1] and left[0][0] == 5))
    c.right(row, cols - 1, spans(right))


def tui_menu(c: Canvas, row_bottom: int, t: float, th: Theme, m: Motion, targets: dict) -> None:
    """The menu the TUI button opens right above itself, in the button's own colour so the two read as one
    shape: Agent Harbor (current) or the agent's own TUI. It expires 3 s after it opened (fading out in its
    last 400 ms); a click anywhere outside it closes it at once."""
    state = S.menu(t)
    if state is None:
        return
    _, opacity = state
    if not m.full:
        opacity = 1.0
    rgb = rgb_theme(th) and not mono(th)
    # The button's surface; on a light theme a shade deeper, which would otherwise melt into the composer.
    menu_bg = (mix(th.hover, th.text, 0.06) if th.light else th.hover) if rgb else th.raised
    sel = mix(menu_bg, th.link, 0.14 if th.light else 0.18) if rgb else None

    def f(col):
        return fade(th, col, th.page, 1 - opacity)

    width = 30
    x0 = targets["tui_col"] - 2
    items = [("Agent Harbor", "current", True), ("Claude Code TUI", "F4", False)]
    top = row_bottom - len(items) + 1
    for r in range(top - 1, row_bottom + 1):
        c.fill(r, x0, x0 + width, f(menu_bg) if menu_bg is not None else None)
    rows = [Row()]
    for label, note, cur in items:
        bg = sel if cur and sel is not None else menu_bg
        txt = best_ink(th, bg, ink_on(th, th.text, bg)) if rgb else ink_on(th, th.text, bg)
        mu = best_ink(th, bg, th.muted) if rgb else (th.muted if not th.ansi else ink_on(th, None, bg))
        rev = cur and not rgb
        if rev:
            segs = [(x0 + 2, [("› ", REV(bold=True)), (label, REV(bold=True))]), (-(x0 + width - 2), [(note, REV)])]
        else:
            segs = [(x0 + 2, [("›" if cur else " ", Style(fg=f(th.link) if rgb else None, bold=True)), (" ", Style()),
                              (label, Style(fg=f(txt), bold=True))]),
                    (-(x0 + width - 2), [(note, Style(fg=f(mu), bold=not cur))])]
        r = Row(segs=segs)
        if rev:
            r.segs.insert(0, (x0 + 1, [(" " * (width - 2), REV)]))
        elif cur and sel is not None:
            r.tint = (x0 + 1, x0 + width - 1, f(sel))
        rows.append(r)
    surface(rows, x0, x0 + width, f(menu_bg) if menu_bg is not None else None, th)
    for i, r in enumerate(rows):
        r.paint(c, top - 1 + i)


def sidebar_toggle(c: Canvas, row: int, col: int, side: str, on: bool, th: Theme, bg, targets: dict) -> None:
    """A sidebar's toggle (the WebUI's top-bar toggles, mirror images): ` ◧ ` / ` ◨ `, on the hover surface in the
    link colour while its sidebar shows, the meta ink on the bar while it is hidden; reverse video without colour."""
    glyph = "◧" if side == "left" else "◨"
    if on:
        st = REV(bold=True) if (mono(th) or th.ansi) else Style(fg=best_ink(th, th.hover, th.link), bg=th.hover, bold=True)
    else:
        st = meta(th, bg)
    c.put(row, col, f" {glyph} ", st)
    targets["ltoggle" if side == "left" else "rtoggle"] = (row, col + 1)


def pointer(c: Canvas, t: float, targets: dict) -> None:
    """The mockup's mouse: the cell under the pointer in reverse video while it clicks or hovers."""
    what = S.pointer(t)
    if what and what in targets:
        r, col = targets[what]
        ch, st = c.cells[r][col]
        c.cells[r][col] = (ch, st(reverse=not st.reverse))
