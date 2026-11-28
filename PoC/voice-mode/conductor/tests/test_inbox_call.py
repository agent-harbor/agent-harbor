# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The multi-item call of the inbox voice mode's experiment
(specs/Voice-Channel.md § The Inbox Voice Mode, approved 2026-11-26 by
Zahary Karadjov, call-demo question 8): one call through several briefs,
in two arms chosen per staged call.

- "long": one talker conversation and one thinking-assistant session for
  every item; each next item enters as a new brief item and a transition.
- "reset" (the working design): a fresh talker and a fresh thinking-
  assistant session per item, with a "so far" stitch at the head of each
  later item, the earlier items' transcripts in a file the assistant may
  read on demand (not primed with them), and the next item prepared while
  the current one is discussed.

An item ends after a confirmed decision on it, or when the user says
"next" or "skip"; the call ends after the last item. Each item gets its own
verdict, and the record keeps the items' boundaries for the report.

Doubles, and why (as in test_call_server.py and test_call_smoke.py): the
fake talker over a real WebSocket for the GPU talker; EnergyDetector for
turn detection on tone fixtures; one FakeSTT and one FakeBrainClient shared
by every item's parts, as one STT service and one brain process serve a
real call. Nothing is played and no microphone is opened.
"""

import asyncio
import io
import json
import sys
from pathlib import Path

import pytest

import call_mode
from brain_client import FakeBrainClient
from call_server import Brief, CallServer, Parts
from conductor import parse_args
from talkers import RealtimeTalker
from test_call_smoke import EnergyDetector, tone_wav
from test_conductor import FakeSTT
from test_realtime import Server
from timeline import Timeline

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "call-demo"))
import smoke  # noqa: E402


def item_brief(n):
    return Brief(kind="call_request", title=f"Item {n} title", situation=f"Situation of item {n}.",
                 questions=[{"question": f"Decide item {n}?", "options": ["A. yes", "B. no"],
                             "recommendation": "A"}],
                 markdown=f"# Call brief: Item {n} title\n\nFigure {n}1{n}7 belongs to item {n}.\n",
                 summary=f"Summary of item {n}.")


class MultiHarness:
    """A call server over three item briefs, parts made per item (reset) or once (long)."""

    def __init__(self, talker_server, stt_texts, *, brain=None, records=None, **server_kw):
        self.talker_server = talker_server
        self.stt = FakeSTT(stt_texts)
        self.brain = brain if brain is not None else FakeBrainClient([], delay=0.05, verdict="# Verdict\n")
        self.parts_made = []
        self.call_server = CallServer(self.parts, lambda kind: item_brief(1), log=lambda *_: None,
                                      items_provider=lambda kind: [item_brief(n) for n in (1, 2, 3)],
                                      records=records, **server_kw)

    async def parts(self, kind, brief, choice):
        talker = RealtimeTalker(self.talker_server.url, instructions="x")
        await talker.connect()
        self.parts_made.append(brief.title)
        return Parts(args=parse_args(["--note-grace", "0.3"]), talker=talker, stt=self.stt, brain=self.brain,
                     detector=EnergyDetector(10), timeline=Timeline(out=io.StringIO()))

    async def __aenter__(self):
        from aiohttp import ClientSession
        from aiohttp.test_utils import TestServer

        self.server = TestServer(self.call_server.app())
        await self.server.start_server()
        self.http = ClientSession()
        self.url = str(self.server.make_url("/call-demo/ws")).replace("http", "ws", 1)
        return self

    async def __aexit__(self, *exc):
        await self.http.close()
        await self.server.close()


def test_next_phrases():
    for text in ("Next.", "Okay, next item.", "next one please", "Skip this one.", "Let's move on.",
                 "move on to the next item"):
        assert call_mode.wants_next(text), text
    for text in ("What happens next?", "The next step is the merge.", "Don't skip the tests.", ""):
        assert not call_mode.wants_next(text), text


def test_window_4b_a_move_on_the_recognizer_clipped_still_moves_on():
    """Window 4b, call 6: "go on to the next item" was heard as "on the next item"; the
    call stayed on item 1 and its talker said "There are no further decisions"."""
    for text in ("on the next item", "On to the next item.", "Go on to the next one.", "Let's go on to the next item.",
                 "Moving on.", "OK, on to the next one", "move on to the next question"):
        assert call_mode.wants_next(text), text
    for text in ("on the next item we need the logs", "Is there a next item?", "On the next call, ask me again.",
                 "Go on.", "on the next step"):
        assert not call_mode.wants_next(text), text


def test_the_so_far_stitch_names_the_items_done_their_decisions_and_what_is_open():
    text = call_mode.so_far_text([
        {"title": "Who may withdraw terms", "decisions": ["Require the partner role."], "open": []},
        {"title": "Compiler ticks", "decisions": [], "open": ["Whether the switch slips."]},
    ], next_n=3, of=3)
    assert text.startswith("[so far]")
    assert "Who may withdraw terms: decided: Require the partner role." in text
    assert "Compiler ticks: no decision" in text and "open: Whether the switch slips." in text
    assert "item 3 of 3" in text


def test_the_next_item_opening_follows_the_opening_rule():
    text = call_mode.next_item_text(2, 3)
    who, why = text.index("what this item is about"), text.index("why it matters")
    ask = text.index("its first question")
    assert who < why < ask and "item 2 of 3" in text and "no question in that sentence" in text
    assert "identifier" in text


def fixtures(tmp_path, n_items):
    # Each item: one question, then "next" (the last item's "next" ends the call).
    out, texts = [], []
    for i in range(1, n_items + 1):
        q, nxt = f"Tell me about item {i}?", "Okay, next item."
        out.append([(q, tone_wav(tmp_path / f"i{i}q.wav")), (nxt, tone_wav(tmp_path / f"i{i}n.wav"))])
        texts += [q, nxt]
    return out, texts


@pytest.mark.parametrize("arm", ["long", "reset"])
async def test_a_call_goes_through_every_item_in_the_order_it_records(arm, tmp_path):
    items, texts = fixtures(tmp_path, 3)
    async with Server("subset", canned="Here it is.") as talker:
        talker.args.speed = 20.0
        async with MultiHarness(talker, texts, records=tmp_path / "rec") as h:
            report = await smoke.run_call(h.url, talker="cascade", fixtures=None, items=items, arm=arm,
                                          order=[2, 0, 1], turn_timeout=20, end_timeout=20, answer_after=0.1)
            # The verdicts come after the end, on their own task.
            async with asyncio.timeout(20):
                while not (tmp_path / "rec").exists() or not all(
                        (d / f"verdict-{n}.md").is_file() for d in (tmp_path / "rec").iterdir() for n in (1, 2, 3)):
                    await asyncio.sleep(0.05)
                while h.call_server.verdicts:
                    await asyncio.sleep(0.05)
    assert report["problems"] == [], report["problems"]
    assert report["ended"] == "agent_completed"
    assert [e["n"] for e in report["items"]] == [1, 2, 3]
    assert [e["title"] for e in report["items"]] == ["Item 3 title", "Item 1 title", "Item 2 title"]
    call_dir = next((tmp_path / "rec").iterdir())
    data = json.loads((call_dir / "call.json").read_text())
    assert data["arm"] == arm and data["order"] == [2, 0, 1]
    assert [i["title"] for i in data["items"]] == ["Item 3 title", "Item 1 title", "Item 2 title"]
    for i in data["items"]:
        assert i["ended_rel"] >= i["started_rel"] >= 0 and i["end_reason"] == "user_next"
        assert "Figure" in i["brief"]
    # Every trace entry and page event of the call says which item it belongs to.
    assert {e.get("item") for e in data["trace"] if e["stage"] == "stt_result"} == {1, 2, 3}
    assert {e.get("item") for e in data["transcript"]} == {1, 2, 3}
    sessions = talker.sessions
    if arm == "long":
        # One talker conversation: the later items enter as new briefs and a transition.
        assert len(sessions) == 1
        texts_in = [i[2] for i in sessions[0].items if i[0] == "text"]
        assert [t for t in texts_in if t.startswith("[call brief]")] == [
            "[call brief] Summary of item 3.", "[call brief] Summary of item 1.", "[call brief] Summary of item 2."]
        assert sum(1 for t in texts_in if t.startswith("[next item]")) == 2
        # Window 4b: a call's first item is a fresh assistant session (one brain serves
        # call after call), prepared while it rang.
        assert [b["fresh"] for b in h.brain.items] == [True, False, False]
        assert h.brain.prepared == 1
    else:
        # A fresh talker per item; each later one starts with the "so far" stitch.
        assert len(sessions) == 3
        for k, s in enumerate(sessions):
            texts_in = [i[2] for i in s.items if i[0] == "text"]
            briefs = [t for t in texts_in if t.startswith("[call brief]")]
            assert len(briefs) == 1
            if k:
                assert texts_in[0].startswith("[so far]") or any(t.startswith("[so far]") for t in texts_in)
        assert [b["fresh"] for b in h.brain.items] == [True, True, True]
        # The earlier items' transcripts are on file for the assistant, not primed.
        history = h.brain.items[2]["history"]
        text = Path(history).read_text()
        # The call's items 1 and 2 (the fixtures speak in the call's order), not item 3's.
        assert "Tell me about item 1?" in text and "Tell me about item 2?" in text
        assert "Tell me about item 3?" not in text
        assert h.brain.prepared >= 3  # the first at the ring; the next item's assistant session was prepared ahead
    # One verdict per item.
    assert sorted(v["item"] for v in h.brain.verdicts) == [1, 2, 3]
    for n in (1, 2, 3):
        assert (call_dir / f"verdict-{n}.md").is_file()


async def test_a_confirmed_decision_ends_the_item(tmp_path):
    class DecidingBrain(FakeBrainClient):
        async def send(self, events, on_first=None, on_event=None, request_id=None, amends=None, change=None):
            done = await super().send(events, on_first, on_event, request_id, amends, change)
            if len(self.requests) == 1:
                done["decision"] = "Option A."
            return done

    items = [[("A, please. OK.", tone_wav(tmp_path / "a.wav"))], [("Okay, next item.", tone_wav(tmp_path / "n.wav"))]]
    async with Server("subset", canned="So: A. OK?") as talker:
        talker.args.speed = 20.0
        brain = DecidingBrain([], delay=0.05, verdict="# Verdict\n")
        async with MultiHarness(talker, ["A, please. OK.", "Okay, next item.", "Okay, next item."], brain=brain,
                                records=tmp_path / "rec") as h:
            h.call_server.items_provider = lambda kind: [item_brief(1), item_brief(2)]
            report = await smoke.run_call(h.url, talker="cascade", fixtures=None, items=items, arm="reset",
                                          order=[0, 1], turn_timeout=20, end_timeout=20, answer_after=0.1)
    data = json.loads((next((tmp_path / "rec").iterdir()) / "call.json").read_text())
    assert data["items"][0]["end_reason"] == "decided"
    assert data["items"][0]["decisions"] == ["Option A."]
    assert report["ended"] == "agent_completed"


def test_the_items_come_from_the_brief_directories_brief_from_session_wrote(tmp_path):
    from call_server import dirs_items_provider

    dirs = []
    for n, qid in ((1, "BO-Q1"), (2, "MC-Q2")):
        d = tmp_path / f"brief-{n}"
        d.mkdir()
        (d / "brief.md").write_text(f"# Call brief: Item {n}\n\n## Situation\n\nItem {n} waits.\n")
        (d / "summary.txt").write_text(f"Item {n} summary.")
        (d / "situation.json").write_text(json.dumps({"id": f"s-{qid}", "title": f"Item {n}", "input": {
            "what_happened": f"{qid}: Decide {n}?", "options": [{"id": "A", "description": "Yes."}],
            "recommendation": {"option": "A", "reason": "fine"}}}))
        dirs.append(str(d))
    provide = dirs_items_provider(dirs)
    briefs = provide("call_request")
    assert [b.title for b in briefs] == ["Item 1", "Item 2"]
    assert [b.summary for b in briefs] == ["Item 1 summary.", "Item 2 summary."]
    assert "MC-Q2" in briefs[1].identifiers


def test_the_smoke_runs_fixtures_read_per_item_from_a_directory(tmp_path):
    for n in (1, 2):
        d = tmp_path / f"item{n}"
        d.mkdir()
        (d / "questions.txt").write_text(f"Who may do it {n}?\n\nOkay, next item.\n")
        for j in (1, 2):
            tone_wav(d / f"q{j}.wav")
    items = smoke.item_fixtures(tmp_path)
    assert [[q for q, _w in item] for item in items] == [["Who may do it 1?", "Okay, next item."],
                                                         ["Who may do it 2?", "Okay, next item."]]
    assert all(Path(w).name == f"q{j}.wav" for item in items for j, (_q, w) in enumerate(item, 1))


async def test_the_single_item_call_is_unchanged_without_items():
    # No items_provider: no item events, no item tags (the D1 call as it was).
    async with Server("subset", canned="Hello.") as talker:
        talker.args.speed = 20.0
        from test_call_server import Harness, next_json

        async with Harness(talker) as h:
            page = await h.page()
            await page.send_json({"type": "stage", "kind": "urgent"})
            ring = await next_json(page, "ring")
            assert "items" not in ring
            await page.send_json({"type": "answer", "call_id": ring["call_id"]})
            await next_json(page, "transcript")
            await page.send_json({"type": "hangup"})
            await next_json(page, "ended")
            await page.close()


def test_the_talker_knows_which_item_it_is_on_and_says_goodbye_only_after_the_last():
    # Window 4a (2026-11-27): after item 1's decision the talker said "Goodbye."
    middle, last = call_mode.item_context(1, 3), call_mode.item_context(3, 3)
    assert "item 1 of 3" in middle and "do not say goodbye" in middle.lower() and "next one" in middle
    assert "item 3 of 3" in last and "last" in last and "do not say goodbye" not in last.lower()
    assert call_mode.item_context(2, 3) in call_mode.next_item_text(2, 3)


@pytest.mark.parametrize("reply,ok,decided", [
    ("So: require the operator grant. OK?", "Yes, that's right.", "require the operator grant"),
    ("So: Option A, the cached registration. OK?", "Yes, okay.", "Option A, the cached registration"),
    ("So: Option A. OK?", "No, B.", None),
    # MiniCPM-o's form in the 4a rerun: "So," and a closing "OK" without a question mark.
    ("So, we're going with option A. Only operators can withdraw terms. OK", "Yes, that's right.",
     "we're going with option A. Only operators can withdraw terms"),
    ("It is about withdrawals.", "Yes.", None),
])
def test_a_yes_to_the_talkers_read_back_is_a_decision(reply, ok, decided):
    # Window 4a ran without a brain, and no read-back's OK was ever recorded: the
    # decision came only from the brain's DECISION line. The talker's own read-back
    # ("So: ... OK?") and a plain yes now record it too.
    assert call_mode.read_back_decision(reply, ok) == decided


async def test_a_confirmed_read_back_ends_the_item_without_a_brain(tmp_path):
    items = [[("Lets go with A.", tone_wav(tmp_path / "a.wav")), ("Yes, thats right.", tone_wav(tmp_path / "y.wav"))],
             [("Okay, next item.", tone_wav(tmp_path / "n.wav"))]]
    async with Server("subset", canned="So: Option A. OK?") as talker:
        talker.args.speed = 20.0
        async with MultiHarness(talker, ["Lets go with A.", "Yes, that's right.", "Okay, next item."],
                                records=tmp_path / "rec") as h:
            h.call_server.items_provider = lambda kind: [item_brief(1), item_brief(2)]
            report = await smoke.run_call(h.url, talker="cascade", fixtures=None, items=items, arm="reset",
                                          order=[0, 1], turn_timeout=20, end_timeout=20, answer_after=0.1)
    data = json.loads((next((tmp_path / "rec").iterdir()) / "call.json").read_text())
    assert data["items"][0]["end_reason"] == "decided"
    assert data["items"][0]["decisions"] == ["Option A"]
    assert any(d.get("source") == "read-back" for d in data["decisions"])
    assert report["ended"] == "agent_completed"
    # The first item's opening tells the talker how many items there are.
    first_items = [i[2] for i in talker.sessions[0].items if i[0] == "text"]
    assert any("item 1 of 2" in t for t in first_items)
