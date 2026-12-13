# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The session the round-4 casts play: round 3's webui_feed_coverage turn
(`session3.py`: the prompt, the calls, the diff), retimed so that the agent
asks its question asynchronously and keeps working, on a 56 s clock.

Timeline: a long prompt is typed (the composer grows upwards) and sent; the
agent thinks, reads, searches, writes, edits, runs a pipeline, fails a check,
deletes a file, then asks where the changelog entry goes as an async question
(a row at the top of the feed) and runs the tests in the background with a
monitor on their output (the dock grows from one line to two, then shrinks);
the feed scrolls, so the prompt is pinned at the top. While the question
waits, the operator clicks TUI in the status bar (the menu opens and expires),
clicks it again and dismisses it with a click outside, scrolls the feed up to
the prompt (the pin goes) and back, opens and closes a card, clicks a path
(the diff opens in the sidebar), then opens the question at the top, picks an
answer and sends it; the agent writes CHANGELOG.md and the turn ends.
"""

from __future__ import annotations

import pipe4 as P
from session3 import LIB_DIFF, PROMPT, SLUG_RS, Ev, fmt_clock, streamed, typed  # noqa: F401  (re-exported)

QUESTION = "Where should the changelog entry for slugify() go?"
OPTIONS = ["A new CHANGELOG.md at the root", "A \"Changes\" section in the README"]
ANSWER = OPTIONS[0]

EVENTS = [
    Ev("u1", "user", 7.2, 7.2, text=PROMPT, clock="10:14"),
    Ev("th1", "thought", 7.5, 8.9, meta="2s",
       text="I need to: add src/slug.rs with a slugify() helper, register it in lib.rs, look at the public API "
            "first, remove the stale project.toml (Cargo.toml is the real manifest), and ask where the changelog "
            "entry should go."),
    Ev("m1", "msg", 9.0, 9.7, text="I'll start with a short plan, then look at the library before adding the helper.",
       clock="10:14"),
    Ev("read", "tool", 9.8, 10.4, tool="read", verb="Read", subject="src/lib.rs", link="src/lib.rs", meta="6 lines",
       output=["pub mod config;", "pub mod utils;", "", "pub fn init() -> Result<(), Box<dyn std::error::Error>> {"]),
    Ev("m2", "msg", 10.5, 11.2, text="lib.rs declares config and utils. Let me check which public functions already "
                                     "exist and what the src layout is.", clock="10:14"),
    Ev("grep", "tool", 11.3, 11.9, tool="search", verb="Ran", subject="grep -rn 'pub fn' src/", meta="3 lines",
       output=["src/main.rs:1:pub fn main() {", "src/lib.rs:4:pub fn init() -> Result<(), Box<dyn std::error::Error>> {",
               "src/lib.rs:8:pub fn version() -> &'static str {"]),
    Ev("ls", "tool", 12.0, 12.4, tool="run", verb="Ran", subject="ls src", meta="3 lines", output=["config.rs", "lib.rs", "main.rs"]),
    Ev("m3", "msg", 12.5, 12.9, text="No slug helper yet. I'll add src/slug.rs.", clock="10:15"),
    Ev("write", "tool", 13.0, 14.2, tool="write", verb="Wrote", subject="src/slug.rs", link="src/slug.rs", meta="+21",
       body=SLUG_RS, change=("A", "src/slug.rs", 21, 0)),
    Ev("edit", "tool", 14.3, 14.8, tool="edit", verb="Edited", subject="src/lib.rs", link="src/lib.rs", meta="+3 −0",
       body=LIB_DIFF, change=("M", "src/lib.rs", 3, 0)),
    Ev("m4", "msg", 14.9, 15.4, text="Registered the module. Let me look at the public API and the package with a "
                                     "few pipelines.", clock="10:15"),
    Ev("pipe", "tool", 15.5, 16.0, tool="search", verb="Ran", subject="grep -rhn 'pub fn' src | sed 's/(.*//' | sort | uniq -c"),
    Ev("long", "tool", 16.1, 16.7, tool="search", verb="Ran", subject="rg --json -n 'pub fn' src | jq … | sort -rn"),
    Ev("bin", "tool", 16.8, 17.4, tool="run", verb="Ran", subject="git archive HEAD src | gzip -9 | base64 | wc -c"),
    Ev("mid", "tool", 17.5, 17.9, tool="run", verb="Ran", subject="cat Cargo.toml | toml get - package.name | tr -d '\"'"),
    Ev("fail", "tool", 18.0, 18.4, tool="run", verb="Ran", subject="test -f CHANGELOG.md && cat CHANGELOG.md",
       failed=True),
    Ev("m5", "msg", 18.5, 19.1, text="There is no CHANGELOG.md. project.toml duplicates Cargo.toml and nothing reads it, "
                                     "so I'll remove it.", clock="10:15"),
    Ev("rm", "tool", 19.2, 19.6, tool="delete", verb="Ran", subject="rm project.toml && ls",
       change=("D", "project.toml", 0, 8)),
    Ev("ask", "ask", 19.9, 19.9, text=QUESTION, clock="10:15"),
    Ev("m6", "msg", 20.0, 20.8, text="I've asked where the changelog entry goes. While you decide, I'll run the tests "
                                     "and watch their output for failures.", clock="10:15"),
    Ev("test", "tool", 21.0, 27.0, tool="run", verb="Ran", subject="cargo test --workspace 2>&1 | tee target/test.log | "
                                                                   "grep -E '^test result'"),
    Ev("watch", "tool", 21.5, 27.2, tool="monitor", verb="Watched", subject="cargo test output for failures",
       meta="0 events", output=["no failures so far"]),
    Ev("m7", "msg", 27.4, 28.4, text="All 12 tests pass. I'll write the changelog entry as soon as you answer.",
       clock="10:16"),
    Ev("u2", "user", 48.8, 48.8, text="Answered: " + ANSWER, clock="10:17"),
    Ev("m8", "msg", 49.2, 49.9, text="I'll create CHANGELOG.md with an Unreleased section.", clock="10:17"),
    Ev("chlog", "tool", 50.0, 51.2, tool="write", verb="Wrote", subject="CHANGELOG.md", link="CHANGELOG.md", meta="+6",
       body=["# Changelog", "", "## Unreleased", "", "- slugify(): URL slugs (src/slug.rs)"],
       change=("A", "CHANGELOG.md", 6, 0)),
    Ev("m9", "msg", 51.4, 52.2, text="Added CHANGELOG.md with the slugify() entry under Unreleased.", clock="10:17"),
    Ev("done", "done", 52.4, 52.4, text="Done", meta="1m 12s"),
]
BY_ID = {e.id: e for e in EVENTS}

# Shell commands, each as its stages (pipe4.py): what the command line draws.
PIPES = {
    "grep": P.single("grep -rn 'pub fn' src/", out=212, stdout=["src/main.rs:1:pub fn main() {",
                     "src/lib.rs:4:pub fn init() -> Result<(), Box<dyn std::error::Error>> {",
                     "src/lib.rs:8:pub fn version() -> &'static str {"]),
    "ls": P.single("ls src", out=28, stdout=["config.rs", "lib.rs", "main.rs"]),
    "pipe": P.PIPE_TEXT, "long": P.PIPE_LONG, "bin": P.PIPE_BIN, "mid": P.PIPE_MID, "fail": P.PIPE_AND,
    "rm": [P.Stage("rm project.toml", out=0), P.Stage("ls", op="&&", out=15, stdout=["Cargo.toml", "src"])],
    "test": P.PIPE_TEST,
}

# Always running in every session, so the dock leaves them out (Agent-Notification-Channel.md).
HIDDEN_MONITORS = ["ah agent monitor"]

TYPE_PROMPT = (0.8, 6.6)
SEND_1 = 7.2
ASK_AT = BY_ID["ask"].t0
TURN1_END = 28.6  # the agent has nothing left but the open question
DURATION = 62.0

# The operator.
MENU_1 = 29.6  # click TUI: the menu opens ...
MENU_TTL = 3.0  # ... and expires after 3 s (the last 0.4 s fade)
MENU_FADE = 0.4
MENU_2 = 33.6  # click TUI again ...
OUTSIDE_AT = 35.4  # ... and click outside: dismissed at once
SCROLL_UP = (36.4, 38.0)  # the wheel scrolls the feed up to the prompt (the pin goes) ...
SCROLL_DOWN = (39.2, 40.0)  # ... and back to the latest
OPEN_AT, CLOSE_AT = 40.6, 42.0  # click stage 2's name in the failed pipeline: its panel; click again: closed
HEX_AT, HEX_CLOSE = 42.2, 43.2  # click the counter after gzip: the pipe's bytes as a hex dump; Esc: closed
HOVER_AT, CLICK_AT = 43.4, 44.0  # point at src/lib.rs, click: the diff opens in the sidebar
SIDEBAR_CLOSE = 46.4  # Esc
Q_OPEN = 47.0  # click the question at the top: it opens into its form
Q_PICK = 47.8  # 1: the first option
Q_SEND = 48.6  # Enter: sent; the row goes
TURN2_END = 52.4
# The sidebar toggles (TUI-PRD; the WebUI's top-bar toggles): at 160 columns the left one hides and shows the
# sessions sidebar, the right one the Changes sidebar; at 120 columns, where only one fits beside the centre,
# opening one hides the other; nested, the right toggle shows and hides the Context Sidebar.
TOGGLE_1, TOGGLE_2, TOGGLE_3, TOGGLE_4 = 54.0, 56.4, 58.0, 60.0
# The multiplexer's sessions rail (TWK-AREQ6): the pointer rests on a rail row and its label shows beside it.
RAIL_HOVER = (25.0, 27.2)
RAIL_ROW = 3  # feat/parser-errors (failed)

MARKS = [
    (0.4, "start"),
    (0.8, "typing a long prompt"),
    (6.4, "composer grown"),
    (SEND_1, "sent"),
    (7.5, "thinking"),
    (9.8, "first call"),
    (17.5, "a call fails"),
    (ASK_AT, "async question"),
    (20.4, "question"),
    (21.0, "tests in the background"),
    (24.0, "dock several"),
    (27.6, "dock one"),
    (MENU_1, "TUI menu"),
    (MENU_1 + 1.2, "menu"),
    (MENU_1 + MENU_TTL, "menu expired"),
    (MENU_2, "TUI menu again"),
    (OUTSIDE_AT, "click outside"),
    (SCROLL_UP[0], "scrolling up"),
    (SCROLL_UP[1] + 0.6, "scrolled to the prompt"),
    (SCROLL_DOWN[1] + 0.4, "pinned"),
    (OPEN_AT + 1.0, "open"),
    (HEX_AT + 0.6, "hex dump"),
    (CLICK_AT + 1.2, "sidebar"),
    (Q_OPEN + 0.5, "answer form"),
    (Q_SEND, "answer sent"),
    (53.4, "turn done"),
    (TOGGLE_1, "sidebar toggle"),
    (TOGGLE_1 + 1.0, "sidebar toggled"),
    (TOGGLE_2, "sidebar toggle again"),
    (TOGGLE_3, "other sidebar toggle"),
    (61.4, "end"),
]
MUX_MARKS = [(RAIL_HOVER[0] + 0.4, "rail label")]  # the multiplexer at 120 columns (at 160 the sidebar shows)
STATIC_MARKS = ("start", "composer grown", "question", "dock several", "menu", "pinned", "open", "hex dump", "sidebar",
                "answer form", "sidebar toggled", "end")


def composer_text(t: float) -> str:
    return typed(t, PROMPT, TYPE_PROMPT) if t < SEND_1 else ""


def visible(t: float) -> list:
    return [e for e in EVENTS if e.t0 <= t]


def running(e: Ev, t: float) -> bool:
    return e.t0 <= t < e.t1


def live(t: float) -> list:
    """What runs now, for the dock: calls and thoughts (and monitors) not yet landed, in start order."""
    return [e for e in EVENTS if e.kind in ("tool", "thought") and running(e, t)]


def writing(t: float):
    return next((e for e in EVENTS if e.kind == "msg" and running(e, t)), None)


def question_open(t: float) -> bool:
    """The question is outstanding (its row is at the top of the feed)."""
    return ASK_AT <= t < Q_SEND


def state(t: float) -> str:
    if t < SEND_1:
        return "idle"
    if t < TURN1_END:
        return "working"
    if t < Q_SEND:
        return "waiting"
    if t < TURN2_END:
        return "working"
    return "done"


def menu(t: float):
    """(opened at, opacity 0..1) of the TUI menu, or None."""
    if MENU_1 <= t < MENU_1 + MENU_TTL:
        left = MENU_1 + MENU_TTL - t
        return MENU_1, min(1.0, left / MENU_FADE)
    if MENU_2 <= t < OUTSIDE_AT:
        return MENU_2, 1.0
    return None


def pointer(t: float):
    """Where the mouse clicks (for the mockup's pointer cell): a target name, or None."""
    for at, what in ((MENU_1, "tui"), (MENU_2, "tui"), (OUTSIDE_AT, "outside"), (OPEN_AT, "stage"), (CLOSE_AT, "stage"),
                     (HEX_AT, "counter"), (TOGGLE_1, "ltoggle"), (TOGGLE_2, "ltoggle"), (TOGGLE_3, "rtoggle"),
                     (TOGGLE_4, "rtoggle"),
                     (CLICK_AT, "link"), (Q_OPEN, "question")):
        if at - 0.25 <= t < at + 0.35:
            return what
    if HOVER_AT <= t < CLICK_AT:
        return "link"
    if RAIL_HOVER[0] <= t < RAIL_HOVER[1]:
        return "rail"
    return None


def scroll_back(t: float, rest: int) -> int:
    """Rows the reader has scrolled up from the latest (0: following); `rest` is how far up the prompt is."""
    a, b = SCROLL_UP
    if a <= t < b:
        return int(rest * (t - a) / (b - a))
    if b <= t < SCROLL_DOWN[0]:
        return rest
    a2, b2 = SCROLL_DOWN
    if a2 <= t < b2:
        return int(rest * (1 - (t - a2) / (b2 - a2)))
    return 0


def open_card(t: float):
    """(event id, the clicked item) of the open panel: ('stage', i) or ('bytes', i), or None."""
    if OPEN_AT <= t < CLOSE_AT:
        return "mid", ("stage", 1)
    if HEX_AT <= t < HEX_CLOSE:
        return "bin", ("bytes", 1)
    return None


def hover_hit(t: float):
    """The clickable item under the pointer just before a click."""
    if OPEN_AT - 0.4 <= t < OPEN_AT:
        return "mid", ("stage", 1)
    if HEX_AT - 0.4 <= t < HEX_AT:
        return "bin", ("bytes", 1)
    return None


def selected(t: float):
    if OPEN_AT <= t < CLOSE_AT + 0.2:
        return "mid"
    if HEX_AT <= t < HEX_CLOSE + 0.2:
        return "bin"
    if HOVER_AT <= t < SIDEBAR_CLOSE:
        return "edit"
    return None


def sidebar_open(t: float) -> bool:
    """A clicked path is open in the right sidebar (which a click on a path shows, as in the WebUI)."""
    return CLICK_AT <= t < SIDEBAR_CLOSE


def sidebars(t: float, wide: bool) -> tuple:
    """(left shown, right shown) in the multiplexer. Wide: the left toggle hides the sessions sidebar at TOGGLE_1 and
    shows it at TOGGLE_2, the right toggle hides the Changes sidebar at TOGGLE_3 and shows it at TOGGLE_4. At 120
    columns only one fits beside the centre: the left starts hidden (folded at that width), TOGGLE_1 opens it and
    hides the right, TOGGLE_3 opens the right and hides the left; a clicked path shows the right."""
    if wide:
        return not (TOGGLE_1 <= t < TOGGLE_2), not (TOGGLE_3 <= t < TOGGLE_4)
    left = TOGGLE_1 <= t < TOGGLE_3
    return left, not left


def nested_right(t: float) -> bool:
    """The nested version's right sidebar: shown by a clicked path, and by its toggle from TOGGLE_1 to TOGGLE_2."""
    return sidebar_open(t) or TOGGLE_1 <= t < TOGGLE_2


def form(t: float):
    """The question's form: None, or the picked option index (-1 before a pick)."""
    if Q_OPEN <= t < Q_SEND:
        return 0 if t >= Q_PICK else -1
    return None


def changes(t: float) -> list:
    return [e.change for e in EVENTS if e.change and t >= e.t1]


def tools_done(t: float) -> int:
    return sum(1 for e in EVENTS if e.kind == "tool" and t >= e.t1)


def elapsed(t: float) -> float:
    work = max(0.0, min(t, TURN1_END) - SEND_1) + max(0.0, min(t, TURN2_END) - Q_SEND)
    return work / ((TURN1_END - SEND_1) + (TURN2_END - Q_SEND)) * 72


def cost(t: float) -> float:
    return round(elapsed(t) / 72 * 0.41, 2)
