# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Screen context for the conversation (README.md "Screen context").

What is on the user's screen, as a short text the talker and the brain can
use to resolve "this", "that file" and misheard identifiers
(specs/Voice-Channel.md: "Desktop context: active app/window title, capture
mode, screen/window snapshot references, and user-approved OCR/vision
summaries"). ../screen-context/README.md measured what each source costs.

The parts:

- `Snapshot`: one reading of the screen: app, window title, focus (file:line),
  selection, the visible text lines and the identifiers ranked from them.
  `compact()` is the summary the talker gets (one field per line, at most 40
  identifiers), `full()` what the brain gets (every field, every identifier,
  every line).
- `capped_item()`: the talker's mid-session system item, at most
  `max_tokens` tokens for any reading, truncated deterministically
  (identifiers from the lowest-ranked, then the selection, the window
  title, the focus and the app name).
- `stt_prompt()`: the on-screen identifiers as Whisper's `prompt`.
- `ScreenSources`: where readings come from: the front window (always),
  OCR of it (Screen Recording) and the Accessibility tree (the AX seam:
  `ax()` returns None until the Accessibility source exists and is
  permitted; the summary then comes from the window and OCR alone).
  `HelperSources` runs ../screen-context/source.py, a warm process in the
  screen-context environment (pyobjc), so OCR CPU stays off the
  conductor's event loop.
- `ScreenContext`: when to read the screen. On speech start at once; on a
  focus change once the polls have seen the focus stay put for `debounce`
  seconds (at least one poll: max(poll, debounce), 1 s at the defaults). At
  most one reading runs at a time and requests meanwhile coalesce into one
  more, so neither alt-tabbing nor a burst of speech starts storms.

Pure logic apart from `HelperSources` and `TokenCounter`'s tokenizer file;
tests/test_screen_context.py covers it through the real Conductor.
"""

from __future__ import annotations

import asyncio
import json
import os
import re
import time
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path
from typing import Awaitable, Callable, Protocol

# ---------------------------------------------------------------------------
# identifiers (moved here from ../screen-context/bench.py, which imports them,
# so the benchmark measures exactly what the conductor sends)
# ---------------------------------------------------------------------------

STOP = set("""
and the for with from that this not are was were but you your have has had all any can
def return import class self none true false else elif while try except finally raise
pass break continue lambda yield async await global nonlocal assert del print len str
int float dict list set tuple bool range open file line lines text name path out res
let mut pub use crate impl struct enum match const static fn type where mod
""".split())

HASHLIKE = re.compile(r"^(?=.*\d)[0-9a-fA-F]{6,40}$")  # commit ids, addresses
# A word, optionally joined to more by . : / - (paths, a.b attributes, crate
# and branch names such as voice-campaign).
IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*(?:[.:/-][A-Za-z0-9_]+)*")
CODE_LIKE = re.compile(r"[_.A-Z0-9/-]")  # after the first character: snake_case, CamelCase, a.b, paths
MAX_IDENT_CHARS = 80  # a longer match is a URL or a minified blob, not something anyone says


def identifiers(lines: list[str], limit: int | None = None) -> list[str]:
    """Identifier-like tokens of `lines`, deduplicated and ranked.

    Rank: occurrences, plus 2 for a code-like token (snake_case, CamelCase,
    a.b, paths, kebab-case), most first; ties keep the order first seen, so
    the ranking is deterministic. Dropped: shorter than 3 characters,
    keywords and common words (STOP), numbers, commit-hash-like strings and
    tokens longer than MAX_IDENT_CHARS. `limit` keeps the top ones."""
    seen: Counter = Counter()
    order: dict[str, int] = {}
    for line in lines:
        for m in IDENT.findall(line):
            if (len(m) < 3 or len(m) > MAX_IDENT_CHARS or m.lower() in STOP or m.isdigit()
                    or HASHLIKE.match(m)):
                continue
            seen[m] += 1
            order.setdefault(m, len(order))
    ranked = sorted(seen, key=lambda k: (-(seen[k] + 2 * bool(CODE_LIKE.search(k[1:]))), order[k]))
    return ranked if limit is None else ranked[:limit]


def focus_from_title(app: str | None, title: str | None, lines: list[str]) -> str | None:
    """`dir/file:line` from an editor's title ("file.py — project") and its
    status bar ("Ln 42, Col 17"), until the AX source gives the focused
    element directly."""
    if not title:
        return None
    m = re.match(r"(?:● )?([^—–-]+?\.[A-Za-z0-9]+)\s+[—–-]\s+(.+)", title)
    ln = next((re.search(r"Ln (\d+), Col (\d+)", line) for line in lines if "Ln " in line), None)
    if m:
        return f"{m.group(2).strip()}/{m.group(1).strip()}" + (f":{ln.group(1)}" if ln else "")
    return None


def compact_summary(app: str | None, title: str | None, focus: str | None, ids: list[str],
                    selection: str | None = None, selection_chars: int = 200) -> str:
    """The summary format (../screen-context/README.md "Tokens"): one field
    per line, fields omitted when unknown."""
    parts = [f"app: {app or 'unknown'}"]
    if title:
        parts.append(f"window: {title}")
    if focus:
        parts.append(f"focus: {focus}")
    if selection:
        parts.append(f"selection: {_one_line(selection)[:selection_chars]}")
    if ids:
        parts.append("visible: " + " ".join(ids))
    return "\n".join(parts)


def _one_line(text: str) -> str:
    return " ".join(text.split())


# ---------------------------------------------------------------------------
# a reading of the screen
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class Window:
    """The front window: what changes on a focus change."""

    app: str | None
    title: str | None = None
    window_id: int | None = None
    pid: int | None = None
    bundle: str | None = None

    @property
    def key(self):
        return (self.app, self.window_id, self.title)


@dataclass(frozen=True)
class AxReading:
    """What the Accessibility tree gives (the AX seam; no source yet): the
    focused element's file:line if it knows one, the selected text, and the
    visible text, most relevant first."""

    focus: str | None = None
    selection: str | None = None
    texts: tuple[str, ...] = ()


@dataclass
class Snapshot:
    trigger: str  # "speech_start" | "focus_change" | "start"
    window: Window | None
    lines: list[str] = field(default_factory=list)  # OCR (or AX) text, reading order
    ax: AxReading | None = None
    sources: tuple[str, ...] = ()  # which sources contributed: window, ocr, ax
    errors: dict = field(default_factory=dict)  # source -> why it gave nothing
    started: float = 0.0
    finished: float = 0.0

    @property
    def text_lines(self) -> list[str]:
        """AX text first (exact), then OCR lines."""
        return list(self.ax.texts if self.ax else ()) + list(self.lines)

    @property
    def ids(self) -> list[str]:
        return identifiers(self.text_lines)

    @property
    def focus(self) -> str | None:
        if self.ax is not None and self.ax.focus:
            return self.ax.focus
        w = self.window
        return focus_from_title(w.app if w else None, w.title if w else None, self.lines)

    @property
    def selection(self) -> str | None:
        return self.ax.selection if self.ax is not None else None

    def compact(self, max_ids: int = 40, selection_chars: int = 200) -> str:
        w = self.window or Window(app=None)
        return compact_summary(w.app, w.title, self.focus, self.ids[:max_ids], self.selection, selection_chars)

    def content(self) -> dict:
        """What the reading says about the screen: every field, identifier
        and line, the sources and errors, but not why it was taken (the
        trigger), so two readings of the same screen compare equal."""
        w = self.window or Window(app=None)
        return {"app": w.app, "window": w.title, "focus": self.focus, "selection": self.selection,
                "identifiers": self.ids, "text": "\n".join(self.text_lines), "sources": list(self.sources),
                "errors": dict(self.errors)}

    def full(self) -> dict:
        """Everything, for the brain (no identifier limit, every line): the
        content and the trigger."""
        return {**self.content(), "trigger": self.trigger}


# ---------------------------------------------------------------------------
# the talker's item: at most max_tokens, deterministic truncation
# ---------------------------------------------------------------------------

ITEM_TEMPLATE = "[screen update] What is on the user's screen now:\n{text}"
ELLIPSIS = "…"


class TokenCounter:
    """Tokens of a text: tiktoken cl100k_base (as ../screen-context/bench.py
    counts) when its file loads, else UTF-8 bytes. Bytes are an upper bound
    for any byte-level BPE tokenizer (every token is at least one byte), so
    a text within the cap by bytes is within it by tokens."""

    def __init__(self, encoding: str | None = "cl100k_base"):
        self.name = "utf-8 bytes"
        self._enc = None
        if encoding:
            try:
                os.environ.setdefault("TIKTOKEN_CACHE_DIR", str(
                    Path(os.environ.get("CONDUCTOR_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/conductor"))
                    / "tiktoken"))
                import tiktoken

                self._enc = tiktoken.get_encoding(encoding)
                self.name = f"tiktoken {encoding}"
            except Exception:  # noqa: BLE001 - no network or no package: the bytes bound still holds
                self._enc = None

    def __call__(self, text: str) -> int:
        if self._enc is not None:
            return len(self._enc.encode(text, disallowed_special=()))
        return len(text.encode("utf-8"))


@dataclass
class CappedItem:
    text: str  # the whole item, template included
    tokens: int
    ids_kept: int
    ids_dropped: int
    truncated: list[str]  # which fields were cut, in the order the cut happened


def capped_item(snap: Snapshot, max_tokens: int, count: Callable[[str], int], max_ids: int = 40,
                selection_chars: int = 200, template: str = ITEM_TEMPLATE) -> CappedItem:
    """The talker's system item for `snap`, at most `max_tokens` tokens.

    Total: every snapshot gives an item within any cap >= 0 (a negative cap
    is a caller's error, ValueError). Deterministic: the same snapshot, cap
    and counter give the same text. While over the cap, in this order:

    1. drop identifiers from the lowest-ranked;
    2. cut the selection, 3. the window title, 4. the focus, 5. the app
       name, each to the longest prefix (plus "…") that fits, or drop it;
    6. only if even the bare template and "app: unknown" exceed the cap (a
       cap of a few tokens), cut the whole item to its longest prefix that
       fits ("" at worst).

    A field is cut only once everything before it in that order is gone, so
    the most useful parts (app, focus, window, top identifiers) are the last
    to go. `focus` is cut on its own because an editor title's project part
    makes it as long as the title ("a.py — <3000 words>"), and the AX focus
    can be any length. `truncated` names the steps taken: "identifiers",
    "selection", "window", "focus", "app", "item"."""
    if max_tokens < 0:
        raise ValueError(f"max_tokens must be >= 0, not {max_tokens}")
    w = snap.window or Window(app=None)
    fields = {"app": w.app, "window": w.title, "focus": snap.focus,
              "selection": _one_line(snap.selection)[:selection_chars] if snap.selection else None}
    ids = snap.ids[:max_ids]
    n = len(ids)
    truncated: list[str] = []

    def render(n_=None, **override):
        f = {**fields, **override}
        return template.format(text=compact_summary(f["app"], f["window"], f["focus"], ids[:n if n_ is None else n_],
                                                    f["selection"], selection_chars=10 ** 9))

    def fits(text):
        return count(text) <= max_tokens

    def longest_prefix(value, build, suffix=ELLIPSIS):
        """Largest k with fits(build(value[:k] + suffix)), by bisection; 0 if
        none. Only a k that was checked is kept, so the result always fits."""
        lo, hi = 0, len(value)
        while lo < hi:
            mid = (lo + hi + 1) // 2
            if fits(build(value[:mid] + suffix)):
                lo = mid
            else:
                hi = mid - 1
        return lo

    text = render()
    if not fits(text) and n:
        # Largest n that fits (token counts grow with n); 0 if none does.
        lo, hi = 0, n
        while lo < hi:
            mid = (lo + hi + 1) // 2
            if fits(render(mid)):
                lo = mid
            else:
                hi = mid - 1
        n = lo
        truncated.append("identifiers")
        text = render()
    for name in ("selection", "window", "focus", "app"):
        value = fields[name]
        if fits(text):
            break
        if not value:
            continue
        k = longest_prefix(value, lambda v: render(**{name: v}))
        fields[name] = value[:k] + ELLIPSIS if k else None
        truncated.append(name)
        text = render()
    if not fits(text):
        whole = text
        k = longest_prefix(whole, lambda v: v, suffix="")
        text = whole[:k]
        truncated.append("item")
    return CappedItem(text=text, tokens=count(text), ids_kept=n, ids_dropped=len(ids) - n, truncated=truncated)


# ---------------------------------------------------------------------------
# identifiers as the STT prompt
# ---------------------------------------------------------------------------

STT_PROMPT_CHARS = 600


def stt_prompt(ids: list[str], max_chars: int = STT_PROMPT_CHARS) -> str | None:
    """Whisper's `prompt` from on-screen identifiers, best-ranked first.

    Whisper conditions on at most 224 prompt tokens (half its 448-token
    context; faster-whisper keeps the last 223,
    https://github.com/SYSTRAN/faster-whisper/blob/master/faster_whisper/transcribe.py
    get_prompt), and code identifiers run about 3 characters per token, so
    600 characters stay inside it and nothing is cut silently. Whole
    identifiers only, comma separated (a list, not prose, so the model does
    not continue a sentence). None when there are none."""
    out, size = [], 0
    for ident in ids:
        add = len(ident) + (2 if out else 0)
        if size + add > max_chars:
            break
        out.append(ident)
        size += add
    return ", ".join(out) if out else None


# ---------------------------------------------------------------------------
# sources
# ---------------------------------------------------------------------------


class ScreenSources(Protocol):
    async def window(self) -> Window | None: ...

    async def ocr(self, window: Window) -> list[str] | None: ...

    async def ax(self, window: Window) -> AxReading | None: ...

    async def close(self) -> None: ...


class SourceError(RuntimeError):
    pass


class HelperSources:
    """../screen-context/source.py as a warm child process, JSON lines over
    stdin/stdout (one request, one reply). macOS only; it needs the Screen
    Recording permission for titles and OCR, and reports a locked screen as
    an error rather than blank text."""

    def __init__(self, argv: list[str] | None = None, timeout: float = 10.0):
        here = Path(__file__).resolve().parent
        self.argv = argv or [str(here.parent / "screen-context" / "run.sh"), "source"]
        self.timeout = timeout
        self.proc = None
        self.lock = asyncio.Lock()

    async def _call(self, req: dict) -> dict:
        async with self.lock:
            if self.proc is None or self.proc.returncode is not None:
                self.proc = await asyncio.create_subprocess_exec(
                    *self.argv, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
                    stderr=asyncio.subprocess.DEVNULL)
            self.proc.stdin.write((json.dumps(req) + "\n").encode())
            await self.proc.stdin.drain()
            while True:  # a reply is one JSON object per line; skip anything else the shell prints
                line = await asyncio.wait_for(self.proc.stdout.readline(), self.timeout)
                if not line or line.lstrip().startswith(b"{"):
                    break
        if not line:
            raise SourceError("screen source exited")
        reply = json.loads(line)
        if reply.get("error"):
            raise SourceError(reply["error"])
        return reply

    async def window(self) -> Window | None:
        r = await self._call({"op": "window"})
        w = r.get("window")
        return Window(app=w.get("app"), title=w.get("title"), window_id=w.get("window_id"), pid=w.get("pid"),
                      bundle=w.get("bundle")) if w else None

    async def ocr(self, window: Window) -> list[str] | None:
        if window.window_id is None:
            return None
        return (await self._call({"op": "ocr", "window_id": window.window_id})).get("lines")

    async def ax(self, window: Window) -> AxReading | None:
        # The AX seam: no Accessibility source yet (VMP-M6 measures it first,
        # ../screen-context/run.sh --only ax). Window and OCR carry the summary.
        return None

    async def close(self) -> None:
        if self.proc is not None and self.proc.returncode is None:
            self.proc.stdin.close()
            try:
                await asyncio.wait_for(self.proc.wait(), 3)
            except TimeoutError:
                self.proc.kill()


# ---------------------------------------------------------------------------
# when to read the screen
# ---------------------------------------------------------------------------


class ScreenContext:
    """Refreshes the snapshot on speech start and on a settled focus change.

    - `speech_started()`: a reading now, so the turn the user is starting
      can refer to what they are looking at.
    - `watch()`: polls the front window every `poll` seconds (CGWindowList is
      fresh without an AppKit run loop; the AX/NSWorkspace notifications are
      the production trigger). The poll that first sees a change of app,
      window or title starts the debounce; the first later poll at least
      `debounce` seconds after it that still sees the same window requests a
      reading, if that window differs from the last reading's. So the
      effective debounce is `debounce` rounded up to whole polls and at least
      one poll: max(poll, debounce) when debounce <= poll, 1 s at the
      defaults (poll 1 s, debounce 0.5 s).
    - One reading at a time: a request while one runs is remembered (one,
      the latest trigger) and runs right after, so N requests during a
      reading give at most one more.
    `on_snapshot(snapshot)` is awaited after every reading. If it raises,
    the error is kept in `failures` ((trigger, error) pairs) and a request
    that arrived meanwhile still runs: one bad reading does not end the
    task or drop the next one.
    """

    def __init__(self, sources: ScreenSources, on_snapshot: Callable[[Snapshot], Awaitable[None]],
                 debounce: float = 0.5, poll: float = 1.0, use_ocr: bool = True,
                 clock: Callable[[], float] = time.time):
        self.sources = sources
        self.on_snapshot = on_snapshot
        self.debounce = debounce
        self.poll = poll
        self.use_ocr = use_ocr
        self.clock = clock
        self.latest: Snapshot | None = None
        self.running: asyncio.Task | None = None
        self.again: str | None = None  # trigger of the request that arrived during a reading
        self.requests: list[tuple[float, str]] = []  # every request: (time, trigger)
        self.readings: list[Snapshot] = []
        self.coalesced = 0
        self.failures: list[tuple[str, str]] = []  # (trigger, error) of each on_snapshot that raised
        self._seen_key = None  # the front window the watcher saw last
        self._changed_at: float | None = None  # when it changed, while the debounce runs

    # -- requests -------------------------------------------------------------
    def speech_started(self) -> None:
        self.request("speech_start")

    def request(self, trigger: str) -> None:
        self.requests.append((self.clock(), trigger))
        if self.running is not None and not self.running.done():
            if self.again is not None:
                self.coalesced += 1
            self.again = trigger
            return
        self.running = asyncio.create_task(self._read(trigger))

    async def wait_idle(self) -> None:
        while self.running is not None and not self.running.done():
            await asyncio.shield(self.running)

    # -- focus watcher ------------------------------------------------------------
    async def watch(self) -> None:
        while True:
            await self.check_focus()
            await asyncio.sleep(self.poll)

    async def check_focus(self) -> None:
        """One poll of the front window (watch() calls it every `poll` s)."""
        try:
            w = await self.sources.window()
        except Exception:  # noqa: BLE001 - a failed poll is retried at the next one
            return
        key = w.key if w else None
        now = self.clock()
        if key != self._seen_key:
            self._seen_key = key
            self._changed_at = now
            return
        if self._changed_at is not None and now - self._changed_at >= self.debounce:
            self._changed_at = None
            last = self.latest.window.key if self.latest and self.latest.window else None
            if key != last:
                self.request("focus_change")

    # -- one reading --------------------------------------------------------------
    async def _read(self, trigger: str) -> None:
        while True:
            snap = await self.read_once(trigger)
            self.latest = snap
            self.readings.append(snap)
            try:
                await self.on_snapshot(snap)
            except Exception as e:  # noqa: BLE001 - recorded; the coalesced request below still runs
                self.failures.append((trigger, f"{type(e).__name__}: {e}"))
            finally:
                trigger, self.again = self.again, None
            if trigger is None:
                return

    async def read_once(self, trigger: str) -> Snapshot:
        snap = Snapshot(trigger=trigger, window=None, started=self.clock())
        sources = []
        try:
            snap.window = await self.sources.window()
            sources.append("window")
        except Exception as e:  # noqa: BLE001
            snap.errors["window"] = str(e) or type(e).__name__
        if snap.window is not None:
            try:
                snap.ax = await self.sources.ax(snap.window)
                if snap.ax is not None:
                    sources.append("ax")
            except Exception as e:  # noqa: BLE001
                snap.errors["ax"] = str(e) or type(e).__name__
            if self.use_ocr:
                try:
                    lines = await self.sources.ocr(snap.window)
                    if lines is not None:
                        snap.lines = list(lines)
                        sources.append("ocr")
                except Exception as e:  # noqa: BLE001
                    snap.errors["ocr"] = str(e) or type(e).__name__
        snap.sources = tuple(sources)
        snap.finished = self.clock()
        return snap
