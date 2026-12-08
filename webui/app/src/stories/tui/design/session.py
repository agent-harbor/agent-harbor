# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The session every design-direction cast plays: claude_code_all_events, as the
TUI/Agent Activity captures and the first mockups show it, on a ~42 s clock.

Content times are when data arrives (they do not scale with ui.motionSpeed);
effect timing lives in the directions and in `castkit.Motion`.

Timeline: the composer idles, the prompt is typed and sent, the agent thinks,
writes and runs 11 tools (two fail), dispatches a sub-agent that works in the
background while the reply streams, the turn ends; the operator then moves the
selection up to the Update card, opens it, closes it, and types /exit.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Optional

PROMPT = (
    "Create a utils module for the project. Read the existing config, search for related "
    "patterns, then create and refine the module. Delegate test file creation to a sub-agent."
)

PROJECT_TOML = [
    "[package]",
    'name = "example-project"',
    'version = "0.1.0"',
    'edition = "2021"',
    "",
    "[dependencies]",
    'serde = { version = "1", features = ["derive"] }',
    'tokio = { version = "1", features = ["full"] }',
]

UTILS_RS = [
    "//! Utility functions for the example project.",
    "",
    "use std::fmt;",
    "",
    "/// Format a greeting message.",
    "pub fn format_greeting(name: &str) -> String {",
    '    format!("Hello, {}!", name)',
    "}",
    "",
    "/// Wrap an error with context.",
    "pub fn wrap_error<E: fmt::Display>(context: &str, err: E) -> String {",
    '    format!("{}: {}", context, err)',
    "}",
]

# (line number, sign, text) for the Update's diff: " " context, "+" added.
UPDATE_DIFF = [
    (1, " ", "//! Utility functions for the example project."),
    (2, "+", "//!"),
    (3, "+", "//! # Examples"),
    (4, "+", "//!"),
    (5, "+", "//! ```"),
    (6, "+", "//! use example_project::utils::format_greeting;"),
    (7, "+", '//! assert_eq!(format_greeting("World"), "Hello, World!");'),
    (8, "+", "//! ```"),
    (9, " ", ""),
    (10, " ", "use std::fmt;"),
    (11, " ", ""),
    (12, " ", "/// Format a greeting message."),
    (13, " ", "pub fn format_greeting(name: &str) -> String {"),
]

THOUGHT_1 = (
    "The user wants me to create a utils module. I should: read project.toml for the crate "
    "layout, look for existing helpers, write src/utils.rs, document it, lint it, and hand the "
    "tests to a sub-agent."
)

SUMMARY = (
    "The utils module is complete. Here is a summary of what was done:\n"
    "\n"
    "1. Read project.toml to understand project structure\n"
    "2. Searched for existing public functions in the codebase\n"
    "3. Listed source files to determine module layout\n"
    "4. Created src/utils.rs with format_greeting() and wrap_error() functions\n"
    "5. Edited the file to add module-level documentation with examples\n"
    "6. Ran clippy with no warnings\n"
    "7. Dispatched a sub-agent to create tests/test_utils.rs with 5 tests\n"
    "8. The sub-agent verified all tests pass (5 unit tests + 1 doc test)\n"
    "\n"
    "Files created:\n"
    "- src/utils.rs (utility functions)\n"
    "- tests/test_utils.rs (unit tests)"
)


@dataclass
class Item:
    id: str
    kind: str  # user | thought | msg | tool | agent | notice | end
    t0: float  # appears / starts
    t1: float  # done (streaming finished, tool returned)
    text: str = ""
    verb: str = ""
    subject: str = ""
    kindtag: str = ""  # read | search | list | write | update | bash | agent
    status: str = "ok"  # ok | failed
    meta: str = ""  # the hidden amount at rest: "8 lines", "+13", "+7 −0"
    reason: str = ""  # a failed call's one-line reason
    body: list = field(default_factory=list)  # lines shown when open
    output: list = field(default_factory=list)  # (t, line) output arriving while running
    members: list = field(default_factory=list)  # sub-agent: (t, kindtag, verb, subject, meta)
    clock: str = "07:13"
    selectable: bool = True


def _tool(id, t0, t1, tag, verb, subject, meta="", status="ok", reason="", body=None, output=None):
    return Item(id=id, kind="tool", t0=t0, t1=t1, kindtag=tag, verb=verb, subject=subject, meta=meta,
                status=status, reason=reason, body=body or [], output=output or [])


ITEMS: list[Item] = [
    Item("u1", "user", 6.6, 6.6, text=PROMPT, clock="07:13"),
    Item("th1", "thought", 7.0, 9.0, text=THOUGHT_1, meta="3s"),
    Item("m1", "msg", 9.2, 10.1, text="I'll create a utils module for the project. Let me start by examining the existing configuration and codebase structure."),
    _tool("read", 10.3, 11.0, "read", "Read", "project.toml", "8 lines", body=PROJECT_TOML),
    Item("m2", "msg", 11.2, 12.0, text="Good, this is a Rust project using serde and tokio. Let me search for existing utility functions in the codebase."),
    _tool("search", 12.2, 12.8, "search", "Search", '"pub fn" in src/', "failed", status="failed",
          reason="Grep isn't available in this session; search file contents with grep via the Bash tool instead."),
    Item("m3", "msg", 13.0, 13.7, text="Found existing public functions. Let me check the full directory structure before creating the utils module."),
    _tool("list", 13.9, 14.4, "list", "List", "src/**/*.rs", "failed", status="failed",
          reason="Glob isn't available in this session; find files with find via the Bash tool instead."),
    Item("m4", "msg", 14.6, 15.5, text="The project has three source files. I'll create src/utils.rs with helper functions for string formatting and error handling."),
    _tool("write", 15.7, 16.9, "write", "Write", "src/utils.rs", "+13", body=UTILS_RS),
    Item("m5", "msg", 17.1, 17.9, text="Created src/utils.rs. I notice I forgot to add a module-level example. Let me edit the file to add one."),
    _tool("update", 18.1, 18.9, "update", "Update", "src/utils.rs", "+7 −0", body=UPDATE_DIFF),
    Item("m6", "msg", 19.1, 19.8, text="Added module documentation with an example. Let me run clippy to make sure everything compiles cleanly."),
    _tool("bash", 20.0, 21.3, "bash", "Bash", 'printf "Compiling example-project v0.1.0\\nFinished dev profile\\n"', "2 lines",
          output=[(20.6, "Compiling example-project v0.1.0"), (21.0, "Finished dev profile")]),
    Item("th2", "thought", 21.5, 22.3, text="Clippy passes. Now I need to dispatch a sub-agent to create the unit tests for the utils module.", meta="1s"),
    Item("m7", "msg", 22.5, 23.3, text="Clippy reports no warnings. Now I'll dispatch a sub-agent to create the unit tests for the utils module."),
    Item("agent", "agent", 23.5, 28.6, kindtag="agent", verb="Agent", subject="Create unit tests for src/utils.rs", meta="5 events · 8s",
         members=[(24.2, "read", "Read", "src/utils.rs", ""), (25.0, "write", "Write", "tests/test_utils.rs", "+31"),
                  (25.9, "bash", "Bash", "cargo test --test test_utils", "5 passed"),
                  (26.8, "bash", "Bash", "cargo test", "6 passed"), (27.6, "msg", "Reply", "Created tests/test_utils.rs with 5 unit tests", "")]),
    Item("m8", "msg", 24.0, 28.2, text=SUMMARY),
    Item("notice", "notice", 28.8, 28.8, verb="Sub-agent finished", subject="Create unit tests for src/utils.rs", meta="8s",
         text="Created tests/test_utils.rs with 5 unit tests covering both format_greeting and wrap_error functions. All targeted tests and the full test suite pass.",
         body=["- format_greeting: normal input, empty string, special characters", "- wrap_error: io::Error and string error types"]),
    Item("u2", "user", 39.4, 39.4, text="/exit", clock="07:14"),
    Item("bye", "msg", 39.7, 39.8, text="Bye!", selectable=False),
    Item("end", "end", 40.1, 40.1, text="Session ended", meta="end of turn · 1m 07s", selectable=False),
]
BY_ID = {i.id: i for i in ITEMS}

TURN_END = 29.2  # the agent's turn is over
DURATION = 42.5

# Typing: the prompt from 1.2 s to 6.2 s, then /exit from 38.4 s.
TYPE_PROMPT = (1.2, 6.2)
TYPE_EXIT = (38.4, 39.1)

# Navigation: selection moves up one card per key, Enter opens, Enter closes, Esc leaves.
NAV_START = 31.0
NAV_KEYS = 0.32  # seconds between key presses
NAV_PATH = ["notice", "m8", "agent", "m7", "th2", "bash", "m6", "update"]
OPEN_AT = NAV_START + NAV_KEYS * len(NAV_PATH) + 0.5  # ~34.06
CLOSE_AT = OPEN_AT + 2.8
NAV_END = CLOSE_AT + 0.7

MARKS = [
    (0.8, "welcome"),
    (1.2, "typing the prompt"),
    (6.6, "prompt sent"),
    (7.0, "thinking"),
    (10.3, "first tool"),
    (12.8, "a call fails"),
    (20.0, "a command runs"),
    (23.5, "sub-agent dispatched"),
    (24.0, "reply streams"),
    (30.5, "rest"),
    (OPEN_AT, "card opened"),
    (OPEN_AT + 1.2, "open"),
    (CLOSE_AT, "card closed"),
    (38.4, "typing /exit"),
    (41.6, "end"),
]
STATIC_MARKS = ("welcome", "rest", "open", "end")  # settled frames the contrast test checks


def typed(t: float, text: str, span: tuple[float, float]) -> str:
    """The part of `text` typed by `t`: a steady rate with a little rhythm (pauses after spaces)."""
    a, b = span
    if t <= a:
        return ""
    if t >= b:
        return text
    # Weight spaces and punctuation as 2.2 keystrokes, so words come in bursts.
    weights = [2.2 if c in " ,." else 1.0 for c in text]
    total = sum(weights)
    budget = (t - a) / (b - a) * total
    n = 0
    for w in weights:
        if budget < w:
            break
        budget -= w
        n += 1
    return text[:n]


def composer_text(t: float) -> str:
    if t < TYPE_PROMPT[1] + 0.4:
        return typed(t, PROMPT, TYPE_PROMPT)
    if TYPE_EXIT[0] <= t < 39.4:
        return typed(t, "/exit", TYPE_EXIT)
    return ""


def streamed(item: Item, t: float) -> int:
    """How many characters of a streaming item have arrived by `t` (3-character tokens every 20 ms)."""
    if t < item.t0:
        return 0
    if t >= item.t1 or item.t1 <= item.t0:
        return len(item.text)
    n = int(len(item.text) * (t - item.t0) / (item.t1 - item.t0))
    return n - n % 3


def visible(t: float) -> list[Item]:
    return [i for i in ITEMS if i.t0 <= t]


def running(item: Item, t: float) -> bool:
    return item.t0 <= t < item.t1


def selected(t: float) -> Optional[str]:
    if not NAV_START <= t < NAV_END:
        return None
    k = int((t - NAV_START) / NAV_KEYS)
    return NAV_PATH[min(k, len(NAV_PATH) - 1)]


def open_state(t: float) -> tuple[Optional[str], float, bool]:
    """(open card id, time it opened or closed, whether it is opening (True) or closing (False))."""
    if OPEN_AT <= t < CLOSE_AT:
        return "update", OPEN_AT, True
    if CLOSE_AT <= t < CLOSE_AT + 0.5:
        return "update", CLOSE_AT, False
    return None, 0.0, True


def turn_elapsed(t: float) -> int:
    """Seconds on the turn's clock (the recorded turn took 1m 07s; the cast compresses it)."""
    if t < 6.6:
        return 0
    span = TURN_END - 6.6
    return int(min(1.0, (t - 6.6) / span) * 67)


def fmt_elapsed(s: int) -> str:
    return f"{s // 60}m {s % 60:02d}s" if s >= 60 else f"{s}s"


def tools_done(t: float) -> int:
    n = sum(1 for i in ITEMS if i.kind == "tool" and t >= i.t1)
    for i in ITEMS:
        if i.kind == "agent":
            n += sum(1 for m in i.members if t >= m[0] and m[1] != "msg") + (1 if t >= i.t1 else 0)
    return n


def lines_added(t: float) -> int:
    add = 0
    for i in ITEMS:
        if i.kind == "tool" and t >= i.t1 and i.meta.startswith("+"):
            add += int(i.meta.split()[0][1:])
        if i.kind == "agent":
            add += sum(int(m[4][1:]) for m in i.members if t >= m[0] and m[4].startswith("+"))
    return add
