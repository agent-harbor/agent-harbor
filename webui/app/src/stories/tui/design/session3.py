# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The session the round-3 casts play: webui_feed_coverage
(tests/scenarios/webui-state/webui_feed_coverage.yaml), the same turn the WebUI's
Pages/TaskDetails "Recorded feed coverage" stories show, on a 48 s clock.

Timeline: a long prompt is typed (the composer wraps and grows upwards, its
bottom edge fixed) and sent; the agent thinks, reads, searches, writes,
edits, runs a pipeline, fails a check, deletes a file and asks a question
(the session waits for the user); the operator opens the pipeline's card,
closes it, then clicks `src/lib.rs` and the diff opens in the sidebar;
then answers, the agent writes CHANGELOG.md and the turn ends.
"""

from __future__ import annotations

from dataclasses import dataclass, field

PROMPT = (
    "Add a slugify helper to the project, wire it into the library, check the existing public API, "
    "clean up the stale project.toml, and ask me before deciding where the changelog entry goes."
)
REPLY = "A new CHANGELOG.md at the root, please, with an Unreleased section."

LIB_DIFF = [
    (1, 1, " ", "pub mod config;"),
    (None, 2, "+", "pub mod slug;"),
    (2, 3, " ", "pub mod utils;"),
    (None, 4, "+", ""),
    (None, 5, "+", "pub use slug::slugify;"),
    (3, 6, " ", ""),
    (4, 7, " ", "pub fn init() -> Result<(), Box<dyn std::error::Error>> {"),
    (5, 8, " ", "    Ok(())"),
    (6, 9, " ", "}"),
]

SLUG_RS = [
    "//! URL slugs.",
    "",
    "/// Lower-case `input`, keep ASCII letters and digits, and join the",
    "/// remaining words with single dashes.",
    "pub fn slugify(input: &str) -> String {",
    "    input",
    "        .split(|c: char| !c.is_ascii_alphanumeric())",
]


@dataclass
class Ev:
    id: str
    kind: str  # user | thought | msg | tool | done
    t0: float
    t1: float
    text: str = ""
    tool: str = ""  # read | search | run | write | edit | delete
    verb: str = ""
    subject: str = ""  # a path or a command
    link: str = ""  # the clickable identifier inside `subject` (a path)
    meta: str = ""
    failed: bool = False
    output: list = field(default_factory=list)
    body: list = field(default_factory=list)
    clock: str = "10:14"
    change: tuple = ()  # (marker, path, add, del) for the changes sidebar


EVENTS = [
    Ev("u1", "user", 9.4, 9.4, text=PROMPT, clock="10:14"),
    Ev("th1", "thought", 9.8, 11.4, meta="2s",
       text="I need to: add src/slug.rs with a slugify() helper, register it in lib.rs, look at the public API "
            "first, remove the stale project.toml (Cargo.toml is the real manifest), and ask where the changelog "
            "entry should go. A short plan first."),
    Ev("m1", "msg", 11.6, 12.5, text="I'll start with a short plan, then look at the library before adding the helper."),
    Ev("read", "tool", 12.7, 13.4, tool="read", verb="Read", subject="src/lib.rs", link="src/lib.rs", meta="6 lines",
       output=["pub mod config;", "pub mod utils;", "", "pub fn init() -> Result<(), Box<dyn std::error::Error>> {"]),
    Ev("m2", "msg", 13.6, 14.4, text="lib.rs declares config and utils. Let me check which public functions already exist "
                                     "and what the src layout is."),
    Ev("grep", "tool", 14.6, 15.3, tool="search", verb="Ran", subject="grep -rn 'pub fn' src/", meta="3 lines",
       output=["src/main.rs:1:pub fn main() {", "src/lib.rs:4:pub fn init() -> Result<(), Box<dyn std::error::Error>> {",
               "src/lib.rs:8:pub fn version() -> &'static str {"]),
    Ev("ls", "tool", 15.4, 15.9, tool="run", verb="Ran", subject="ls src", meta="3 lines",
       output=["config.rs", "lib.rs", "main.rs"]),
    Ev("m3", "msg", 16.1, 16.5, text="No slug helper yet. I'll add src/slug.rs."),
    Ev("write", "tool", 16.7, 18.1, tool="write", verb="Wrote", subject="src/slug.rs", link="src/slug.rs", meta="+21",
       body=SLUG_RS, change=("A", "src/slug.rs", 21, 0)),
    Ev("edit", "tool", 18.3, 18.9, tool="edit", verb="Edited", subject="src/lib.rs", link="src/lib.rs", meta="+3 −0",
       body=LIB_DIFF, change=("M", "src/lib.rs", 3, 0)),
    Ev("m4", "msg", 19.1, 19.8, text="Registered the module. Let me count the public functions across the sources with "
                                     "a quick pipeline."),
    Ev("pipe", "tool", 20.0, 20.9, tool="search", verb="Ran", subject="grep -rhn 'pub fn' src | sed 's/(.*//' | sort | uniq -c",
       meta="4 lines", output=["1 1:pub fn main", "1 4:pub fn init", "1 5:pub fn slugify", "1 8:pub fn version"]),
    Ev("fail", "tool", 21.1, 21.7, tool="run", verb="Ran", subject="test -f CHANGELOG.md && cat CHANGELOG.md",
       meta="exit 1", failed=True, output=["Error: Exit code 1"]),
    Ev("m5", "msg", 21.9, 22.7, text="There is no CHANGELOG.md. project.toml duplicates Cargo.toml and nothing reads it, "
                                     "so I'll remove it."),
    Ev("rm", "tool", 22.9, 23.5, tool="delete", verb="Ran", subject="rm project.toml && ls", meta="2 lines",
       output=["Cargo.toml", "src"], change=("D", "project.toml", 0, 8)),
    Ev("m6", "msg", 23.7, 26.0, text="Done:\n- Added src/slug.rs with slugify() and a unit test\n- Registered it in "
                                     "src/lib.rs and re-exported slugify\n- Removed the stale project.toml (Cargo.toml "
                                     "is the manifest)\nWhere should the changelog entry for slugify() go: a new "
                                     "CHANGELOG.md, or a \"Changes\" section in the README?"),
    Ev("u2", "user", 41.6, 41.6, text=REPLY, clock="10:16"),
    Ev("m7", "msg", 42.0, 42.8, text="I'll create CHANGELOG.md with an Unreleased section."),
    Ev("chlog", "tool", 43.0, 44.2, tool="write", verb="Wrote", subject="CHANGELOG.md", link="CHANGELOG.md", meta="+6",
       body=["# Changelog", "", "## Unreleased", "", "- slugify(): URL slugs (src/slug.rs)"],
       change=("A", "CHANGELOG.md", 6, 0)),
    Ev("m8", "msg", 44.4, 45.2, text="Added CHANGELOG.md with the slugify() entry under Unreleased."),
    Ev("done", "done", 45.4, 45.4, text="Done", meta="1m 12s"),
]
BY_ID = {e.id: e for e in EVENTS}

TYPE_PROMPT = (1.0, 8.8)
SEND_1 = 9.4
TURN1_END = 26.2  # the agent asked: waiting for the user
TYPE_REPLY = (38.2, 41.0)
SEND_2 = 41.6
TURN2_END = 45.4
DURATION = 48.0

# The operator: select upwards to the pipeline, open it, close it; then click src/lib.rs (the Edited row).
NAV_START, NAV_KEYS = 28.0, 0.3
NAV_PATH = ["m6", "rm", "m5", "fail", "pipe"]
OPEN_AT = NAV_START + NAV_KEYS * len(NAV_PATH) + 0.4  # 29.9
CLOSE_AT = OPEN_AT + 2.6  # 32.5
HOVER_AT = 33.2  # the pointer is over src/lib.rs (underline + hint)
CLICK_AT = 34.0  # opens the diff in the sidebar
NAV_END = 37.6  # Esc: back to the composer

MARKS = [
    (0.6, "start"),
    (1.0, "typing a long prompt"),
    (8.6, "composer grown"),
    (SEND_1, "sent"),
    (9.8, "thinking"),
    (12.7, "first call"),
    (16.7, "a file written"),
    (21.1, "a call fails"),
    (26.2, "waiting for you"),
    (27.4, "rest"),
    (OPEN_AT, "card opened"),
    (OPEN_AT + 1.4, "open"),
    (CLICK_AT, "link clicked"),
    (CLICK_AT + 1.6, "sidebar"),
    (TYPE_REPLY[0], "answering"),
    (SEND_2, "answer sent"),
    (47.2, "end"),
]
STATIC_MARKS = ("start", "composer grown", "rest", "open", "sidebar", "end")


def typed(t: float, text: str, span: tuple[float, float]) -> str:
    a, b = span
    if t <= a:
        return ""
    if t >= b:
        return text
    weights = [2.0 if ch in " ,." else 1.0 for ch in text]
    budget = (t - a) / (b - a) * sum(weights)
    n = 0
    for w in weights:
        if budget < w:
            break
        budget -= w
        n += 1
    return text[:n]


def composer_text(t: float) -> str:
    if t < SEND_1:
        return typed(t, PROMPT, TYPE_PROMPT)
    if TYPE_REPLY[0] <= t < SEND_2:
        return typed(t, REPLY, TYPE_REPLY)
    return ""


def streamed(e: Ev, t: float) -> int:
    if t < e.t0:
        return 0
    if t >= e.t1 or e.t1 <= e.t0:
        return len(e.text)
    n = int(len(e.text) * (t - e.t0) / (e.t1 - e.t0))
    return n - n % 3


def visible(t: float) -> list:
    return [e for e in EVENTS if e.t0 <= t]


def running(e: Ev, t: float) -> bool:
    return e.t0 <= t < e.t1


def live_event(t: float):
    """The call or thought running at `t` (shown in the live area), if any."""
    return next((e for e in EVENTS if e.kind in ("tool", "thought") and running(e, t)), None)


def state(t: float) -> str:
    """The session's state for its lamp."""
    if t < SEND_1:
        return "idle"
    if t < TURN1_END:
        return "working"
    if t < SEND_2:
        return "waiting"
    if t < TURN2_END:
        return "working"
    return "done"


def selected(t: float):
    if NAV_START <= t < CLICK_AT:
        k = int((t - NAV_START) / NAV_KEYS)
        return NAV_PATH[min(k, len(NAV_PATH) - 1)]
    if CLICK_AT <= t < NAV_END:
        return "edit"
    if HOVER_AT <= t < CLICK_AT:
        return "edit"
    return None


def open_card(t: float):
    """(id, at, opening) of the card unrolling or open in place."""
    if OPEN_AT <= t < CLOSE_AT:
        return "pipe", OPEN_AT, True
    if CLOSE_AT <= t < CLOSE_AT + 0.4:
        return "pipe", CLOSE_AT, False
    return None, 0.0, True


def sidebar_open(t: float) -> bool:
    return t >= CLICK_AT


def changes(t: float) -> list:
    return [e.change for e in EVENTS if e.change and t >= e.t1]


def tools_done(t: float) -> int:
    return sum(1 for e in EVENTS if e.kind == "tool" and t >= e.t1)


def elapsed(t: float) -> float:
    """The session's working clock (seconds), scaled to the recorded 1m 12s."""
    work = max(0.0, min(t, TURN1_END) - SEND_1) + max(0.0, min(t, TURN2_END) - SEND_2)
    return work / ((TURN1_END - SEND_1) + (TURN2_END - SEND_2)) * 72


def fmt_clock(s: float) -> str:
    s = int(s)
    return f"{s // 60}:{s % 60:02d}"


def cost(t: float) -> float:
    return round(elapsed(t) / 72 * 0.41, 2)
