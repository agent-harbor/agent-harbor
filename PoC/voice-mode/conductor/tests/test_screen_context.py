# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Screen context in the conversation (README.md "Screen context"; screen.py):
the compact summary and its identifiers, the talker item's token cap, when the
screen is read, and what the talker, the brain and STT get from a reading.

The conversation tests run the real Conductor, the real ScreenContext and the
real RealtimeTalker against fake_talker.py over a WebSocket.

Doubles, and why each is justified:
- FakeSources replaces the screen sources (../screen-context/source.py:
  CGWindowList, ScreenCaptureKit and Vision OCR). The real ones need the
  Screen Recording permission and an unlocked screen, and they read whatever
  is on the user's screen, so no test could know the expected text; what is
  under test is what the conductor does with a reading, which needs known
  lines and exact control of when a reading finishes (`gate`). The real
  sources are measured by ../screen-context/run.sh (--only chrome reads a
  window the bench opens itself).
- ScriptedDetector (test_conductor.py) replaces Silero VAD + Smart Turn: the
  tests need speech to start and end at exact frames.
- fake_talker.py (through test_realtime.Server) stands in for the GPU talker:
  the same Realtime protocol over a real WebSocket, and it records every
  conversation item it receives in order (Session.items), which is how the
  tests see what the talker got and when.
- PromptSTT returns a scripted transcript and records the prompt it was
  given; transcription quality is under test in
  ../latency/stt_prompt_bench.py, against the real voice-stt.
- FakeBrainClient returns a scripted note and records each request's events.
- test_a_failing_talker_item_still_reaches_the_brain replaces
  conductor.capped_item with one that raises (pytest's monkeypatch): capped_item
  is total now, so no real reading can make it fail, and the test is of the
  conductor's guard around it, not of capped_item.
"""

import asyncio
import io
import time

import pytest

from audio_io import FRAME_BYTES, ClockOutput
from brain_client import FakeBrainClient
import conductor as conductor_module
from conductor import Conductor, parse_args
from screen import (AxReading, ScreenContext, Snapshot, TokenCounter, Window, capped_item, compact_summary,
                    identifiers, stt_prompt)
from talkers import RealtimeTalker
from test_conductor import ScriptedDetector, until
from test_realtime import Server
from timeline import Timeline

EDITOR = Window(app="Visual Studio Code", title="screen.py — conductor", window_id=4242, pid=77)

# What OCR reads off an editor showing screen.py: more than 40 identifiers.
LINES = [
    "EXPLORER  conductor  screen.py  conductor.py  stt.py",
    "def capped_item(snap: Snapshot, max_tokens: int, count: Callable[[str], int]) -> CappedItem:",
    "    ids = snap.ids[:max_ids]  # voice-campaign branch, crate ah-voice-core",
    "    truncated: list[str] = []",
    "    text = render(ids, sel, title, app)",
    "    while not fits(text): drop_lowest_ranked(ids)",
    "    return CappedItem(text=text, tokens=count(text), ids_kept=n)",
    "commit 3f9a2c1d7e  merge origin/agents into voice-campaign",
] + [f"    handler_{i} = registry.lookup_{i}(event_queue_{i})" for i in range(30)] + [
    "Ln 42, Col 17  Spaces: 4  UTF-8  Python",
]


class FakeSources:
    """Scripted screen readings (header): the window, OCR lines, an AX reading."""

    def __init__(self, window=EDITOR, lines=LINES, ax=None, gate=None):
        self.win = window
        self.lines = list(lines)
        self.ax_reading = ax
        self.gate = gate  # asyncio.Event: OCR waits for it
        self.ocr_calls = 0
        self.ocr_started = asyncio.Event()

    async def window(self):
        return self.win

    async def ocr(self, window):
        self.ocr_calls += 1
        self.ocr_started.set()
        if self.gate is not None:
            await self.gate.wait()
        return list(self.lines)

    async def ax(self, window):
        return self.ax_reading

    async def close(self):
        pass


class PromptSTT:
    def __init__(self, texts):
        self.texts = list(texts)
        self.prompts = []

    async def transcribe(self, pcm, prompt=None):
        self.prompts.append(prompt)
        await asyncio.sleep(0.05)
        return self.texts.pop(0)


# An editor title whose project part is 3000 words: focus_from_title makes the focus as long.
LONG_PROJECT = " ".join(f"part{i}" for i in range(3000))
LONG_EDITOR = Window(app="Visual Studio Code", title=f"a.py — {LONG_PROJECT}", window_id=4343, pid=77)


def snapshot(lines=LINES, window=EDITOR, ax=None, trigger="speech_start"):
    return Snapshot(trigger=trigger, window=window, lines=list(lines), ax=ax, sources=("window", "ocr"))


# ----------------------------------------------------------------- the summary


def test_identifiers_rank_code_like_first_and_drop_noise():
    ids = identifiers(LINES)
    # Seen twice and code-like (CamelCase, kebab-case) first, in the order first seen; a code-like
    # token outranks a plain word seen as often ("conductor", once).
    assert ids[:2] == ["CappedItem", "voice-campaign"]
    assert ids.index("ah-voice-core") < ids.index("conductor")
    assert {"capped_item", "CappedItem", "max_tokens", "ah-voice-core", "screen.py", "origin/agents"} <= set(ids)
    # Dropped: keywords and common words, short tokens, numbers, commit-hash-like strings.
    for noise in ("def", "return", "int", "str", "Ln", "42", "3f9a2c1d7e", "text"):
        assert noise not in ids, noise
    # Deduplicated, and the same lines always give the same order.
    assert len(ids) == len(set(ids)) and identifiers(list(LINES)) == ids
    assert identifiers(["x" * 81 + "_y", "short_id"]) == ["short_id"]  # a blob is not an identifier


def test_summary_has_app_window_focus_selection_and_at_most_40_identifiers():
    snap = snapshot()
    assert len(snap.ids) > 40
    text = snap.compact()
    lines = text.splitlines()
    assert lines[0] == "app: Visual Studio Code"
    assert lines[1] == "window: screen.py — conductor"
    assert lines[2] == "focus: conductor/screen.py:42"  # the title's file, the status bar's line
    visible = lines[-1].removeprefix("visible: ").split()
    assert visible == snap.ids[:40]
    assert not any(line.startswith("selection:") for line in lines)  # no AX: no selection
    # Fields the reading lacks are left out, not printed empty.
    assert compact_summary("Finder", None, None, []) == "app: Finder"


def test_ax_seam_gives_selection_focus_and_exact_text_first():
    ax = AxReading(focus="conductor/screen.py:118", selection="def stt_prompt(ids, max_chars)",
                   texts=("stt_prompt STT_PROMPT_CHARS faster_whisper",))
    snap = snapshot(ax=ax)
    text = snap.compact()
    assert "focus: conductor/screen.py:118" in text  # AX wins over the title heuristic
    assert "selection: def stt_prompt(ids, max_chars)" in text
    # AX text comes first, so of equally ranked identifiers its own lead.
    ids = snap.ids
    assert ids.index("stt_prompt") < ids.index("STT_PROMPT_CHARS") < ids.index("faster_whisper") < \
        ids.index("capped_item")
    assert snap.full()["selection"] == ax.selection


# ----------------------------------------------------------------- the token cap


def test_talker_item_is_at_most_2000_tokens_and_deterministic():
    count = TokenCounter()
    huge = Snapshot(trigger="speech_start",
                    window=Window(app="Google Chrome", title="T" * 3000),
                    lines=[" ".join(f"segment_{i}_{j}_{'z' * 60}" for j in range(40)) for i in range(40)],
                    ax=AxReading(selection="selected words " * 400), sources=("window", "ocr", "ax"))
    item = capped_item(huge, 2000, count)
    assert item.tokens == count(item.text) <= 2000
    again = capped_item(huge, 2000, count)
    assert (again.text, again.tokens, again.truncated) == (item.text, item.tokens, item.truncated)
    assert item.text.startswith("[screen update] What is on the user's screen now:\napp: Google Chrome")
    # A normal reading is far under the cap and loses nothing.
    small = capped_item(snapshot(), 2000, count)
    assert small.truncated == [] and small.ids_kept == 40 and small.tokens < 400


def test_truncation_drops_lowest_ranked_identifiers_then_selection_then_title():
    count = TokenCounter(encoding=None)  # UTF-8 bytes: exact arithmetic for the caps below
    assert count.name == "utf-8 bytes"
    snap = snapshot(ax=AxReading(selection="the selected words " * 10))
    full = capped_item(snap, 10_000, count)
    assert full.truncated == [] and full.ids_kept == 40
    # A little short: only identifiers go, from the end of the ranking.
    some = capped_item(snap, full.tokens - 30, count)
    assert some.truncated == ["identifiers"] and 0 < some.ids_kept < 40
    visible = some.text.splitlines()[-1].removeprefix("visible: ").split()
    assert visible == snap.ids[:some.ids_kept]
    assert some.tokens <= full.tokens - 30
    # Shorter than everything but the fields: no identifiers, then the selection is cut.
    head = capped_item(snap, 10_000, count, max_ids=0)
    sel_cut = capped_item(snap, head.tokens - 20, count)
    assert sel_cut.truncated == ["identifiers", "selection"] and sel_cut.ids_kept == 0
    assert "selection: the selected" in sel_cut.text and sel_cut.text.split("selection: ")[1].split("\n")[0].endswith("…")
    assert "window: screen.py — conductor" in sel_cut.text  # the title is still whole
    # Shorter still: the selection is gone and the title is cut.
    no_sel = capped_item(Snapshot(trigger="x", window=EDITOR), 10_000, count, max_ids=0)
    title_cut = capped_item(snap, no_sel.tokens - 5, count)
    assert title_cut.truncated == ["identifiers", "selection", "window"]
    assert "selection:" not in title_cut.text and "window: screen.py" in title_cut.text
    assert title_cut.text.split("window: ")[1].split("\n")[0].endswith("…")
    for item in (some, sel_cut, title_cut):
        assert item.tokens == count(item.text)


def test_an_editor_title_with_a_huge_project_part_is_cut_within_the_cap():
    # The review's crash: the focus comes from the title ("<project>/a.py:3") and was never cut, so
    # capped_item raised ValueError instead of truncating.
    snap = snapshot(lines=["Ln 3, Col 1  Python"], window=LONG_EDITOR)
    assert snap.focus == f"{LONG_PROJECT}/a.py:3"
    for count in (TokenCounter(), TokenCounter(encoding=None)):
        assert count(snap.compact()) > 2000
        item = capped_item(snap, 2000, count)
        assert item.tokens == count(item.text) <= 2000
        assert item.truncated[-2:] == ["window", "focus"] and "app" not in item.truncated
        lines = item.text.splitlines()
        assert lines[1] == "app: Visual Studio Code"  # the app, last in the order, is whole
        focus = next(x for x in lines if x.startswith("focus: "))
        assert focus.endswith("…") and LONG_PROJECT.startswith(focus.removeprefix("focus: ").removesuffix("…"))
        again = capped_item(snap, 2000, count)
        assert (again.text, again.truncated) == (item.text, item.truncated)


def _adversarial():
    many = [" ".join(f"ident_{i}_{j}" for j in range(100)) for i in range(100)]  # 10 000 identifiers
    return {
        "huge selection": (Snapshot(trigger="x", window=EDITOR, lines=LINES,
                                    ax=AxReading(selection=" ".join(f"word{i}" for i in range(20_000)))),
                           {"selection_chars": 10 ** 9}),
        "huge app name": (Snapshot(trigger="x", window=Window(app=" ".join(f"App{i}" for i in range(20_000)))), {}),
        "10k identifiers": (Snapshot(trigger="x", window=EDITOR, lines=many), {"max_ids": 10 ** 9}),
        "huge focus line": (Snapshot(trigger="x", window=EDITOR, lines=LINES,
                                     ax=AxReading(focus="/".join(f"dir{i}" for i in range(20_000)) + ":1")), {}),
        "everything huge": (Snapshot(trigger="x", window=Window(app="A " * 5000, title=f"b.rs — {LONG_PROJECT}"),
                                     lines=many, ax=AxReading(focus="f " * 5000, selection="s " * 20_000)),
                            {"max_ids": 10 ** 9, "selection_chars": 10 ** 9}),
    }


@pytest.mark.parametrize("case", list(_adversarial()))
def test_adversarial_readings_fit_the_cap(case):
    snap, kw = _adversarial()[case]
    for count in (TokenCounter(), TokenCounter(encoding=None)):
        assert count(capped_item(snap, 10 ** 9, count, **kw).text) > 2000, case  # the case is over the cap
        item = capped_item(snap, 2000, count, **kw)
        assert item.tokens == count(item.text) <= 2000, case
        assert item.text.startswith("[screen update]") and "item" not in item.truncated, case
        assert capped_item(snap, 2000, count, **kw).text == item.text, case
    if case == "10k identifiers":
        assert item.truncated == ["identifiers"] and 0 < item.ids_kept < 10_000
        assert item.text.splitlines()[-1].removeprefix("visible: ").split() == snap.ids[:item.ids_kept]


def test_any_cap_is_met_even_below_the_bare_item():
    count = TokenCounter(encoding=None)
    snap = snapshot(ax=AxReading(focus="x/y.py:1", selection="sel"))
    bare = count("[screen update] What is on the user's screen now:\napp: unknown")
    for cap in (0, 1, 5, 20, bare - 1, bare, bare + 3):
        item = capped_item(snap, cap, count)
        assert item.tokens == count(item.text) <= cap, cap
        # The whole item is cut only below the template and a minimal app line (a cut app name,
        # "Vis…", is shorter than "unknown", so a cap just under `bare` still keeps the fields' form).
        assert ("item" in item.truncated) == (cap <= 20), cap
    assert capped_item(snap, 0, count).text == ""
    with pytest.raises(ValueError):
        capped_item(snap, -1, count)


def test_content_leaves_out_the_trigger():
    start, speech = snapshot(trigger="start"), snapshot(trigger="speech_start")
    assert start.content() == speech.content() and "trigger" not in start.content()
    assert start.full() != speech.full() and start.full() == {**start.content(), "trigger": "start"}


def test_stt_prompt_is_whole_identifiers_within_600_characters():
    ids = identifiers(LINES)
    prompt = stt_prompt(ids)
    assert len(prompt) <= 600
    parts = prompt.split(", ")
    assert parts == ids[:len(parts)]  # best-ranked first, none cut in half
    assert stt_prompt([]) is None
    assert stt_prompt(["a" * 700]) is None
    assert stt_prompt(ids, max_chars=len(ids[0])) == ids[0]


# ----------------------------------------------------------------- when to read


async def test_speech_start_reads_the_screen_once():
    got = []

    async def on_snapshot(s):
        got.append(s)

    ctx = ScreenContext(FakeSources(), on_snapshot)
    ctx.speech_started()
    await ctx.wait_idle()
    assert [s.trigger for s in got] == ["speech_start"]
    assert got[0].sources == ("window", "ocr") and got[0].lines == LINES


async def test_requests_during_a_reading_coalesce_into_one_more():
    gate = asyncio.Event()
    src = FakeSources(gate=gate)
    got = []

    async def on_snapshot(s):
        got.append(s.trigger)

    ctx = ScreenContext(src, on_snapshot)
    ctx.speech_started()
    await src.ocr_started.wait()
    for i in range(25):  # a storm: barge-ins, focus flapping, ...
        ctx.request("focus_change" if i % 2 else "speech_start")
    gate.set()
    await ctx.wait_idle()
    # The running reading, then exactly one more with the latest trigger.
    assert got == ["speech_start", "speech_start"]
    assert src.ocr_calls == 2 and ctx.coalesced == 24
    assert len(ctx.requests) == 26


async def test_focus_change_is_debounced():
    now = [1000.0]
    src = FakeSources()
    got = []

    async def on_snapshot(s):
        got.append(s)

    ctx = ScreenContext(src, on_snapshot, debounce=0.5, clock=lambda: now[0])

    async def poll(window, dt=0.2):
        src.win = window
        await ctx.check_focus()
        await ctx.wait_idle()
        now[0] += dt

    a = EDITOR
    b = Window(app="iTerm2", title="zsh — voice-campaign", window_id=7, pid=8)
    # Flapping between two windows every poll: never settles, never read.
    for i in range(20):
        await poll(a if i % 2 else b)
    assert got == []
    # The focus stays on b: one reading, once b has been in front for 0.5 s.
    for _ in range(6):
        await poll(b)
    assert [(s.trigger, s.window) for s in got] == [("focus_change", b)]
    # Still b: nothing more. A title change in the same window is a focus change.
    for _ in range(6):
        await poll(b)
    assert len(got) == 1
    b2 = Window(app="iTerm2", title="vim stt.py", window_id=7, pid=8)
    for _ in range(6):
        await poll(b2)
    assert [s.window for s in got] == [b, b2]
    # Back and forth within the debounce window to the window already read: no reading.
    await poll(a, dt=0.1)
    for _ in range(6):
        await poll(b2)
    assert len(got) == 2


async def test_a_focus_held_shorter_than_the_debounce_is_not_read():
    # Polls driven by hand on an injected clock: deterministic, no sleeps.
    now = [1000.0]
    src = FakeSources()
    got = []

    async def on_snapshot(s):
        got.append((now[0], s.window))

    ctx = ScreenContext(src, on_snapshot, debounce=2.5, poll=1.0, clock=lambda: now[0])

    async def poll(window):
        src.win = window
        await ctx.check_focus()
        await ctx.wait_idle()
        now[0] += 1.0

    a, b = EDITOR, Window(app="iTerm2", title="zsh — voice-campaign", window_id=7, pid=8)
    for _ in range(4):  # a: seen at 1000, read at the first poll >= 2.5 s later
        await poll(a)
    assert got == [(1003.0, a)]
    # b held for 2 s (three polls: longer than one poll, shorter than the debounce), then a again.
    for _ in range(3):
        await poll(b)
    for _ in range(4):
        await poll(a)
    assert got == [(1003.0, a)]  # b was never read; a is the last reading's window
    # The defaults (poll 1 s, debounce 0.5 s): the poll after the one that saw the change, 1 s.
    got.clear()
    ctx.debounce = 0.5
    await poll(b)
    assert got == []
    await poll(b)
    assert got == [(1012.0, b)]
    # A debounce longer than a poll and shorter than two: two polls.
    ctx.debounce = 1.5
    got.clear()
    await poll(a)
    await poll(a)
    assert got == []
    await poll(a)
    assert got == [(1015.0, a)]


async def test_a_failing_on_snapshot_does_not_drop_the_next_reading():
    gate = asyncio.Event()
    src = FakeSources(gate=gate)
    got = []

    async def on_snapshot(s):
        got.append(s.trigger)
        if len(got) == 1:
            raise RuntimeError("boom")

    ctx = ScreenContext(src, on_snapshot)
    ctx.speech_started()
    await src.ocr_started.wait()
    ctx.request("focus_change")
    gate.set()
    await ctx.wait_idle()
    assert got == ["speech_start", "focus_change"]
    assert ctx.failures == [("speech_start", "RuntimeError: boom")]


# ----------------------------------------------------------------- in the conversation


async def converse(script, frames, sources, brain, stt, extra_args=(), at_frame=None,
                   canned="Let me check that for you."):
    """As test_conductor.converse, with screen sources: feed `frames` frames,
    then silence until the conductor settles and any reading finished."""
    at_frame = at_frame or {}
    async with Server("subset", canned=canned) as server:
        server.args.speed = 20.0
        talker = RealtimeTalker(server.url, instructions="x")
        await talker.connect()
        tl = Timeline(out=io.StringIO())
        args = parse_args(["--input-wav", "x.wav", "--note-grace", "0.3", "--brain-wait-talker", "1.0",
                           "--screen", "mac", *extra_args])
        c = Conductor(args, talker, stt, brain, tl, ScriptedDetector(script), screen_sources=sources)
        clock = ClockOutput(c.player)
        clock.start()
        tasks = [asyncio.create_task(c.talker_loop()), asyncio.create_task(c.brain_loop()),
                 asyncio.create_task(c.ticker())]
        silence = bytes(FRAME_BYTES)
        for i in range(frames):
            if i in at_frame:
                await at_frame[i](c)
            await c.on_frame(silence)
            await asyncio.sleep(0.02)
        for _ in range(500):
            if c.settled() and c.screen_pending is None and (c.screen.running is None or c.screen.running.done()):
                break
            await c.on_frame(silence)
            await asyncio.sleep(0.02)
        clock.stop()
        for t in tasks:
            t.cancel()
        await talker.close()
        return c, [what for _, what in tl.events], server.sessions[0].items


def screen_items(items):
    return [i for i, it in enumerate(items) if it[0] == "text" and it[1] == "system"
            and it[2].startswith("[screen update]")]


async def test_talker_gets_the_compact_item_and_the_brain_gets_all_of_it():
    brain = FakeBrainClient(["It is defined in screen.py."], delay=0.1)
    c, lines, items = await converse({0: "start", 40: "end"}, 60, FakeSources(), brain,
                                     PromptSTT(["Where is capped item defined?"]))
    snap = c.screen.readings[0]
    # The talker: one system item, the compact summary, at most 40 identifiers.
    sent = screen_items(items)
    assert len(sent) == 1
    text = items[sent[0]][2]
    assert text == capped_item(snap, 2000, c.screen_tokens).text
    assert text.splitlines()[-1].removeprefix("visible: ").split() == snap.ids[:40]
    assert c.screen_items[0]["tokens"] <= 2000 and c.screen_items[0]["trigger"] == "speech_start"
    # Read at speech start, but given to the talker only once the user was silent and the talker
    # idle: after the turn and its reply, never on the reply's path.
    rec = c.screen_items[0]
    assert rec["finished"] < c.turns[1]["turn_end"] < rec["sent"]
    assert sent[0] > next(i for i, it in enumerate(items) if it[0] == "assistant")
    # The brain: the full reading (every identifier, every line) before the user's words.
    events = brain.requests[0]
    screen = [e for e in events if e["type"] == "screen"]
    assert len(screen) == 1
    assert screen[0]["identifiers"] == snap.ids and len(screen[0]["identifiers"]) > 40
    assert screen[0]["text"] == "\n".join(LINES)
    assert screen[0]["app"] == "Visual Studio Code" and screen[0]["focus"] == "conductor/screen.py:42"
    kinds = [e["type"] for e in events]
    assert kinds.index("screen") < kinds.index("user")
    report = c.report({})
    assert report["screen"]["items"][0]["sent"] and report["screen"]["requests"][0][1] == "speech_start"


async def test_no_screen_item_while_the_talker_replies():
    gate = asyncio.Event()
    src = FakeSources(gate=gate)
    state = {}

    async def reply_under_way(c):
        # The reading started at speech start and is held; release it only
        # once the talker is answering, so it finishes mid-reply.
        # (Started: a reply exists and the talker is still generating or playing it. Not
        # `c.active`, which clears when generation ends, often before playback does.)
        await until(lambda: any(r["kind"] == "reply" for r in c.responses.values()) and c.talker_busy,
                    "the talker started its reply")
        assert c.screen_pending is None
        gate.set()
        await until(lambda: c.screen.readings, "the reading finished")
        state["busy_when_read"] = c.talker_busy
        state["pending"] = c.screen_pending is not None
        state["sent_before_done"] = "sent" in c.screen_items[0]

    brain = FakeBrainClient([None], delay=0.1)
    c, lines, items = await converse({0: "start", 30: "end"}, 120, src, brain, PromptSTT(["Hello there."]),
                                     at_frame={31: reply_under_way}, canned="Hi! What can I do for you today?")
    assert state == {"busy_when_read": True, "pending": True, "sent_before_done": False}
    sent = screen_items(items)
    assert len(sent) == 1
    reply = next(i for i, it in enumerate(items) if it[0] == "assistant")
    assert reply < sent[0]  # it reached the talker after the reply, not in the middle of it
    rec = c.screen_items[0]
    reply_done = max(r["done"] for r in c.responses.values() if r.get("done"))
    assert rec["sent"] >= reply_done
    assert lines.index(next(x for x in lines if x.startswith("talker finished speaking"))) < \
        lines.index(next(x for x in lines if x.startswith("screen update to the talker")))


async def test_an_unchanged_screen_is_not_sent_again():
    brain = FakeBrainClient([None, None], delay=0.05)
    c, lines, items = await converse({0: "start", 25: "end", 90: "start", 115: "end"}, 140, FakeSources(), brain,
                                     PromptSTT(["Hi.", "Thanks."]), canned="Okay.")
    assert [r["trigger"] for r in c.screen_items] == ["speech_start", "speech_start"]
    assert c.screen_items[1].get("unchanged") is True and "sent" not in c.screen_items[1]
    assert len(screen_items(items)) == 1
    # Nor to the brain: one screen event over both requests.
    assert sum(e["type"] == "screen" for r in brain.requests for e in r) == 1


async def test_stt_gets_the_on_screen_identifiers_as_its_prompt():
    stt = PromptSTT(["Where is capped item defined?"])
    c, _, _ = await converse({0: "start", 40: "end"}, 60, FakeSources(), FakeBrainClient([None], delay=0.05), stt,
                             extra_args=["--screen-stt-prompt"])
    assert stt.prompts == [stt_prompt(c.screen.readings[0].ids[:40])]
    assert stt.prompts[0].startswith("CappedItem, voice-campaign, ")
    assert c.turns[1]["stt_prompt_chars"] == len(stt.prompts[0])
    # Without the flag, no prompt.
    stt2 = PromptSTT(["Hi."])
    await converse({0: "start", 30: "end"}, 50, FakeSources(), FakeBrainClient([None], delay=0.05), stt2)
    assert stt2.prompts == [None]


async def test_a_focus_change_between_turns_reaches_the_talker():
    src = FakeSources()
    terminal = Window(app="iTerm2", title="zsh — voice-campaign", window_id=7, pid=8)

    async def switch(c):
        await until(lambda: c.screen_items and "sent" in c.screen_items[0], "the first reading was sent")
        await until(lambda: not c.talker_busy, "the talker finished its reply")
        src.win, src.lines = terminal, ["$ git status", "On branch voice-campaign", "modified: conductor/screen.py"]
        for _ in range(4):  # the watcher's polls; the debounce is 0 here
            await c.screen.check_focus()
            await c.screen.wait_idle()
            await asyncio.sleep(0.01)
        await until(lambda: len(c.screen_items) == 2 and "sent" in c.screen_items[1], "the focus reading was sent")

    c, lines, items = await converse({0: "start", 25: "end"}, 60, src, FakeBrainClient([None], delay=0.05),
                                     PromptSTT(["Hi."]), extra_args=["--screen-debounce", "0"],
                                     at_frame={50: switch}, canned="Okay.")
    assert [r["trigger"] for r in c.screen_items] == ["speech_start", "focus_change"]
    sent = screen_items(items)
    assert len(sent) == 2 and "app: iTerm2" in items[sent[1]][2]
    assert "On branch voice-campaign" not in items[sent[1]][2]  # the talker gets identifiers, not lines
    assert "voice-campaign" in items[sent[1]][2]


def test_snapshot_without_ocr_still_has_the_window():
    snap = Snapshot(trigger="start", window=EDITOR, errors={"ocr": "the screen is locked: captures are blank"})
    assert snap.compact() == "app: Visual Studio Code\nwindow: screen.py — conductor\nfocus: conductor/screen.py"
    assert snap.full()["errors"] == {"ocr": "the screen is locked: captures are blank"}
    assert time.time() > 0


async def test_the_talker_item_obeys_screen_max_tokens():
    # A reading over the cap (the long editor title, and the focus made from it) through the real
    # conductor: what the fake talker received is within --screen-max-tokens, and a different cap
    # gives a different item, so the option is what sets the cap.
    got = {}
    for cap in (2000, 600):
        brain = FakeBrainClient([None], delay=0.05)
        c, _, items = await converse({0: "start", 25: "end"}, 45, FakeSources(window=LONG_EDITOR), brain,
                                     PromptSTT(["Hi."]), extra_args=["--screen-max-tokens", str(cap)],
                                     canned="Okay.")
        sent = screen_items(items)
        assert len(sent) == 1, cap
        text = items[sent[0]][2]
        assert c.screen_tokens(text) <= cap, cap
        assert "focus" in c.screen_items[0]["truncated"] and "error" not in c.screen_items[0]
        # The brain still has the whole title.
        screen = [e for r in brain.requests for e in r if e["type"] == "screen"]
        assert [e["window"] for e in screen] == [LONG_EDITOR.title]
        got[cap] = text
    assert got[600] != got[2000] and TokenCounter()(got[2000]) > 600


async def test_a_failing_talker_item_still_reaches_the_brain(monkeypatch):
    def boom(*a, **kw):
        raise RuntimeError("capped_item broke")

    monkeypatch.setattr(conductor_module, "capped_item", boom)
    brain = FakeBrainClient([None], delay=0.05)
    c, lines, items = await converse({0: "start", 25: "end"}, 45, FakeSources(), brain, PromptSTT(["Hi."]),
                                     canned="Okay.")
    snap = c.screen.readings[0]
    screen = [e for r in brain.requests for e in r if e["type"] == "screen"]
    assert len(screen) == 1 and screen[0]["identifiers"] == snap.ids and screen[0]["text"] == "\n".join(LINES)
    assert screen_items(items) == []  # the talker got nothing for it
    assert c.screen_items[0]["error"] == "RuntimeError: capped_item broke" and "text" not in c.screen_items[0]
    assert c.screen.failures == []  # handled in _on_screen, not escaped from it
    assert any(x.startswith("screen item for the talker failed") for x in lines)
    assert c.report({})["screen"]["failures"] == []


async def test_the_same_screen_with_another_trigger_is_not_sent_to_the_brain_again():
    async def reread(c):
        c.screen.request("start")  # the same screen, read for another reason between the turns
        await c.screen.wait_idle()

    brain = FakeBrainClient([None, None], delay=0.05)
    c, _, items = await converse({0: "start", 25: "end", 90: "start", 115: "end"}, 140, FakeSources(), brain,
                                 PromptSTT(["Hi.", "Thanks."]), at_frame={60: reread}, canned="Okay.")
    assert [r["trigger"] for r in c.screen_items] == ["speech_start", "start", "speech_start"]
    assert len(brain.requests) == 2
    assert [sum(e["type"] == "screen" for e in r) for r in brain.requests] == [1, 0]
    assert len(screen_items(items)) == 1
