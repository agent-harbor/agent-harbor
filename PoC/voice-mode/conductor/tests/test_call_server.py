# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-D1.2: the staged call's server (call_server.py), over a real
WebSocket, as the WebUI page uses it: staging, ringing, answering,
declining, audio both ways, hanging up, and what is captured when.

Doubles, and why each is justified:
- fake_talker.py (test_realtime.Server) stands in for the GPU talker over a
  real WebSocket, and records whether any session was opened at all, which is
  how "a declined call never connects the talker" is checked.
- ScriptedDetector, FakeSTT: as in test_call_mode.py; turn detection and
  recognition are not under test.
The page is a real aiohttp WebSocket client sending silence frames. Nothing
is played and no microphone is opened.
"""

import asyncio
import time
import contextlib
import io

import pytest
from aiohttp import ClientSession, WSMsgType
from aiohttp.test_utils import TestServer

from audio_io import FRAME_BYTES
from call_server import Brief, CallServer, Parts
from conductor import parse_args
from talkers import RealtimeTalker
from test_conductor import FakeSTT, ScriptedDetector
from test_realtime import Server
from timeline import Timeline


def brief(kind):
    return Brief(kind=kind, title="Fixture title", situation="Fixture situation.",
                 questions=[{"question": "A or B?", "options": ["A", "B"], "recommendation": "B"}],
                 markdown="# Call brief: Fixture title\n", summary="Fixture summary.",
                 why_now="Fixture why now." if kind == "urgent" else None)


class Harness:
    def __init__(self, talker_server, stt_texts=(), script=None, detector=None, brain=None, **server_kw):
        self.talker_server = talker_server
        self.brain = brain  # a factory of the call's brain (FakeBrainClient), or None
        self.stt_texts = list(stt_texts)
        self.script = script or {}
        self.detector = detector  # a factory; default ScriptedDetector(script)
        self.factory_calls = 0
        self.talkers_asked = []
        self.call_server = CallServer(self.parts, brief, log=lambda *_: None, **server_kw)

    async def parts(self, kind, _brief, talker_choice):
        self.factory_calls += 1
        self.talkers_asked.append(talker_choice)
        talker = RealtimeTalker(self.talker_server.url, instructions="x")
        await talker.connect()
        args = parse_args(["--note-grace", "0.3"])
        return Parts(args=args, talker=talker, stt=FakeSTT(self.stt_texts),
                     brain=self.brain() if self.brain else None,
                     detector=self.detector() if self.detector else ScriptedDetector(self.script),
                     timeline=Timeline(out=io.StringIO()))

    async def __aenter__(self):
        self.server = TestServer(self.call_server.app())
        await self.server.start_server()
        self.http = ClientSession()
        return self

    async def __aexit__(self, *exc):
        await self.http.close()
        await self.server.close()

    async def page(self):
        ws = await self.http.ws_connect(self.server.make_url("/call-demo/ws"))
        hello = await ws.receive_json(timeout=5)
        assert hello["type"] == "hello" and hello["kinds"] == ["urgent", "call_request"]
        return ws


async def next_json(ws, type_, timeout=10, audio=None):
    """The next JSON message of `type_`; binary messages are collected into `audio`."""
    async with asyncio.timeout(timeout):
        while True:
            msg = await ws.receive()
            if msg.type == WSMsgType.BINARY:
                if audio is not None:
                    audio.append(msg.data)
                continue
            if msg.type != WSMsgType.TEXT:
                raise AssertionError(f"page connection ended: {msg.type}")
            data = msg.json()
            if data["type"] == type_:
                return data


async def test_vuc_d1_ring_reaches_every_page_and_decline_captures_nothing():
    async with Server("subset") as talker, Harness(talker) as h:
        a, b = await h.page(), await h.page()
        resp = await h.http.post(h.server.make_url("/call-demo/ring"), json={"kind": "urgent"})
        assert resp.status == 200
        ring_a, ring_b = await next_json(a, "ring"), await next_json(b, "ring")
        assert ring_a == ring_b and ring_a["kind"] == "urgent" and ring_a["why_now"] == "Fixture why now."
        # Audio sent while ringing goes nowhere.
        await a.send_bytes(bytes(FRAME_BYTES) * 10)
        await a.send_json({"type": "decline", "call_id": ring_a["call_id"]})
        for ws in (a, b):
            ended = await next_json(ws, "ring_ended")
            assert ended == {"type": "ring_ended", "call_id": ring_a["call_id"], "outcome": "declined"}
        # Nothing was captured: no audio reached the talker (warmed while it rang).
        assert all(i[0] != "user_audio" for sess in talker.sessions for i in sess.items)
        assert h.call_server.calls[0]["outcome"] == "declined"
        await a.close()
        await b.close()


async def test_vuc_d1_answer_hear_and_hang_up():
    async with Server("subset", canned="Let me check that.") as talker:
        talker.args.speed = 20.0
        async with Harness(talker, stt_texts=["What failed?"], script={5: "start", 30: "end"}) as h:
            page, other = await h.page(), await h.page()
            await page.send_json({"type": "stage", "kind": "call_request", "delay_s": 0})
            ring = await next_json(page, "ring")
            assert "why_now" not in ring and ring["brief"].startswith("# Call brief")
            await page.send_json({"type": "answer", "call_id": ring["call_id"]})
            assert (await next_json(other, "ring_ended"))["outcome"] == "answered_elsewhere"
            audio = []
            assert (await next_json(page, "state", audio=audio))["state"] == "connected"
            opening = await next_json(page, "transcript", audio=audio)
            assert opening["role"] == "assistant" and opening["kind"] == "opening"
            # The opening's audio arrives as 20 ms frames of 24 kHz PCM16.
            assert audio and all(len(f) == 960 for f in audio)
            # The user asks; the talker answers; the brief went first.
            for _ in range(60):
                await page.send_bytes(bytes(FRAME_BYTES // 2))  # half frames are re-assembled
                await page.send_bytes(bytes(FRAME_BYTES // 2))
                await asyncio.sleep(0.01)
            user = await next_json(page, "transcript")
            assert user == {"type": "transcript", "role": "user", "turn": 1, "text": "What failed?"}
            items = talker.sessions[0].items
            assert items[0] == ("text", "system", "[call brief] Fixture summary.")
            await page.send_json({"type": "hangup"})
            assert (await next_json(page, "ended")) == {"type": "ended", "reason": "client_closed"}
            assert h.call_server.ring is None
            assert h.call_server.calls[0]["ended"] == "client_closed"
            await page.close()
            await other.close()


async def test_vuc_d1_the_thinking_assistants_finding_reaches_the_answering_page():
    # Window 2 (2026-11-26): the record held two findings, the page's box none.
    # Two pages are open, as in that window; the finding goes to the one that answered.
    from brain_client import FakeBrainClient

    async with Server("subset", canned="Let me check that.") as talker:
        talker.args.speed = 20.0
        async with Harness(talker, stt_texts=["Has it merged?"], script={5: "start", 30: "end"},
                           brain=lambda: FakeBrainClient(["It merged at noon."], delay=0.2)) as h:
            other, page = await h.page(), await h.page()
            await page.send_json({"type": "stage", "kind": "urgent"})
            ring = await next_json(page, "ring")
            await page.send_json({"type": "answer", "call_id": ring["call_id"]})
            await next_json(page, "transcript")  # the opening
            for _ in range(60):
                await page.send_bytes(bytes(FRAME_BYTES))
                await asyncio.sleep(0.01)
            async def silence():
                while True:
                    await page.send_bytes(bytes(FRAME_BYTES))
                    await asyncio.sleep(0.02)
            mic = asyncio.create_task(silence())
            finding = await next_json(page, "finding", timeout=20)
            mic.cancel()
            assert finding == {"type": "finding", "turn": 1, "text": "It merged at noon."}
            await page.send_json({"type": "hangup"})
            await next_json(page, "ended")
            await page.close()
            await other.close()


async def test_vuc_d1_the_talker_is_warmed_while_the_call_rings():
    # Operator, 2026-11-26: warm the talker when the call starts ringing, so the
    # opening is not cold. The talker connects and prefills the brief at ring
    # time; nothing is captured until Answer, and the brief is not sent twice.
    async with Server("subset", canned="Hello.") as talker:
        talker.args.speed = 20.0
        async with Harness(talker) as h:
            page = await h.page()
            await page.send_bytes(bytes(FRAME_BYTES) * 5)  # audio before the answer goes nowhere
            await page.send_json({"type": "stage", "kind": "urgent"})
            ring = await next_json(page, "ring")
            async with asyncio.timeout(5):
                while not (talker.sessions and talker.sessions[0].items):
                    await asyncio.sleep(0.02)
            assert h.factory_calls == 1
            assert talker.sessions[0].items == [("text", "system", "[call brief] Fixture summary.")]
            await page.send_bytes(bytes(FRAME_BYTES) * 5)
            await page.send_json({"type": "answer", "call_id": ring["call_id"]})
            opening = await next_json(page, "transcript")
            assert opening["kind"] == "opening"
            items = talker.sessions[0].items
            assert [i for i in items if i[0] == "user_audio"] == []
            assert items.count(("text", "system", "[call brief] Fixture summary.")) == 1
            assert h.factory_calls == 1 and h.call_server.warm_log[-1]["ok"] is True
            await page.send_json({"type": "hangup"})
            await next_json(page, "ended")
            await page.close()


async def test_vuc_d1_the_opening_is_timed_from_the_answer_even_while_warming_finishes():
    # An Answer that comes before warming ends waits for it; that wait is part of
    # the opening's time, as the user hears it.
    async with Server("subset", canned="Hello.") as talker:
        talker.args.speed = 20.0
        async with Harness(talker) as h:
            original = h.parts

            async def slow(kind, b, choice):
                await asyncio.sleep(0.5)
                return await original(kind, b, choice)

            h.call_server.parts_factory = slow
            page = await h.page()
            await page.send_json({"type": "stage", "kind": "urgent"})
            ring = await next_json(page, "ring")
            await page.send_json({"type": "answer", "call_id": ring["call_id"]})
            timing = await next_json(page, "timing")
            assert timing["what"] == "opening" and timing["secs"] >= 0.45
            await page.send_json({"type": "hangup"})
            await page.close()


async def test_vuc_d1_every_page_sees_the_call_being_prepared():
    # The operator's plan for the next window: a cold-start guard, with the warming
    # state shown on the page, so an answer before the call is ready is not a surprise.
    async with Server("subset") as talker:
        async with Harness(talker) as h:
            original = h.parts

            async def slow(kind, b, choice):
                await asyncio.sleep(0.3)
                return await original(kind, b, choice)

            h.call_server.parts_factory = slow
            page = await h.page()
            await page.send_json({"type": "stage", "kind": "urgent"})
            first = await next_json(page, "warming")
            assert first["state"] == "preparing" and first["talker"] == "cascade"  # the default (window 4b)
            ready = await next_json(page, "warming")
            assert ready["state"] == "ready" and ready["secs"] >= 0.25
            await page.close()


async def test_vuc_d1_a_declined_ring_releases_the_warmed_talker():
    async with Server("subset") as talker, Harness(talker) as h:
        page = await h.page()
        await page.send_json({"type": "stage", "kind": "urgent"})
        ring = await next_json(page, "ring")
        async with asyncio.timeout(5):
            while not talker.sessions:
                await asyncio.sleep(0.02)
        await page.send_json({"type": "decline", "call_id": ring["call_id"]})
        await next_json(page, "ring_ended")
        async with asyncio.timeout(5):
            while talker.sessions[0].ws.close_code is None:
                await asyncio.sleep(0.02)
        assert [i for i in talker.sessions[0].items if i[0] == "user_audio"] == []
        await page.close()


async def test_vuc_d1_warming_can_be_turned_off_for_the_before_and_after():
    async with Server("subset") as talker, Harness(talker, warm=False) as h:
        page = await h.page()
        await page.send_json({"type": "stage", "kind": "urgent"})
        ring = await next_json(page, "ring")
        await asyncio.sleep(0.3)
        assert h.factory_calls == 0 and talker.sessions == []
        await page.send_json({"type": "decline", "call_id": ring["call_id"]})
        await page.close()


async def test_vuc_d1_every_page_knows_how_many_pages_are_open():
    # Window 2: the page was open twice and both rang. Each page is told how many
    # are open, so a second tab can say so.
    async with Server("subset") as talker, Harness(talker) as h:
        a = await h.http.ws_connect(h.server.make_url("/call-demo/ws"))
        assert (await a.receive_json(timeout=5))["pages"] == 1
        b = await h.http.ws_connect(h.server.make_url("/call-demo/ws"))
        assert (await b.receive_json(timeout=5))["pages"] == 2
        assert (await next_json(a, "pages")) == {"type": "pages", "count": 2}
        await b.close()
        assert (await next_json(a, "pages")) == {"type": "pages", "count": 1}
        await a.close()


async def test_vuc_d1_the_record_keeps_the_brief_and_the_hosts_load(tmp_path):
    import json as _json

    from host_load import HostSampler

    async def run(host):
        return "1.50 1.00 0.50 1/1 1\n0, 87, 20100, 24576\n"

    def sampler(sink):
        return HostSampler(["gpu-x"], every=0.1, sink=sink, run=run, local_name="here")

    async with Server("subset") as talker, Harness(talker, records=tmp_path / "rec", host_sampler=sampler) as h:
        page = await h.page()
        await page.send_json({"type": "stage", "kind": "urgent"})
        ring = await next_json(page, "ring")
        await page.send_json({"type": "answer", "call_id": ring["call_id"]})
        await next_json(page, "transcript")
        await asyncio.sleep(0.25)
        await page.send_json({"type": "hangup"})
        await next_json(page, "ended")
        path = tmp_path / "rec" / ring["call_id"] / "call.json"
        async with asyncio.timeout(10):
            while not path.exists():
                await asyncio.sleep(0.05)
        data = _json.loads(path.read_text())
        assert data["brief"] == "# Call brief: Fixture title\n"
        hosts = [s["host"] for s in data["host_load"]]
        assert hosts.count("here") >= 2 and "gpu-x" in hosts
        gpu = next(s for s in data["host_load"] if s["host"] == "gpu-x")
        assert gpu["load1"] == 1.5 and gpu["gpus"][0]["util"] == 87.0 and gpu["rel"] >= 0
        assert data["warm"]["ok"] is True
        await page.close()


async def answered_call_ended(h):
    """One staged call answered and hung up on a fresh page; its call id."""
    page = await h.page()
    await page.send_json({"type": "stage", "kind": "urgent"})
    ring = await next_json(page, "ring")
    await page.send_json({"type": "answer", "call_id": ring["call_id"]})
    await next_json(page, "transcript")  # the opening
    await page.send_json({"type": "hangup"})
    assert (await next_json(page, "ended"))["reason"] == "client_closed"
    await page.close()
    return ring["call_id"]


async def wait_for(cond, what, secs=10):
    async with asyncio.timeout(secs):
        while not cond():
            await asyncio.sleep(0.05)


async def test_vuc_d1_the_thinking_assistant_writes_the_calls_verdict(tmp_path):
    """The operator's addendum (2026-11-26): at the end of every staged call the
    thinking assistant's final verdict is kept as verdict.md beside call.json,
    0600; the brain only answers, the call server writes it into the record."""
    import json as _json
    import stat

    from brain_client import FakeBrainClient

    brains = []

    def brain():
        brains.append(FakeBrainClient([], verdict="# Verdict\n\n## Decision\n\nWait (option A).\n"))
        return brains[-1]

    async with Server("subset", canned="Shall we wait?") as talker:
        talker.args.speed = 20.0
        async with Harness(talker, brain=brain, records=tmp_path / "rec") as h:
            call_id = await answered_call_ended(h)
            path = tmp_path / "rec" / call_id / "verdict.md"
            await wait_for(path.exists, "verdict.md is written")
            assert path.read_text() == "# Verdict\n\n## Decision\n\nWait (option A).\n"
            assert stat.S_IMODE(path.stat().st_mode) == 0o600
            # It was asked with the call's transcript and its decisions.
            (asked,) = brains[0].verdicts
            assert any(e["role"] == "assistant" and e["kind"] == "opening" and e["text"]
                       for e in asked["transcript"])
            assert asked["decisions"] == []
            data_path = tmp_path / "rec" / call_id / "call.json"
            await wait_for(lambda: "verdict" in _json.loads(data_path.read_text()), "call.json records it")
            assert _json.loads(data_path.read_text())["verdict"]["status"] == "written"
            assert brains[0].closed


async def test_vuc_d1_a_failed_verdict_is_recorded_and_the_call_still_ends(tmp_path):
    import json as _json

    from brain_client import FakeBrainClient

    async with Server("subset", canned="Shall we wait?") as talker:
        talker.args.speed = 20.0
        async with Harness(talker, brain=lambda: FakeBrainClient([], verdict=RuntimeError("agent gone")),
                           records=tmp_path / "rec") as h:
            call_id = await answered_call_ended(h)
            assert h.call_server.ring is None  # the end did not wait for the verdict
            data_path = tmp_path / "rec" / call_id / "call.json"
            await wait_for(lambda: data_path.exists() and "verdict" in _json.loads(data_path.read_text()),
                           "call.json records the failure")
            verdict = _json.loads(data_path.read_text())["verdict"]
            assert verdict["status"] == "failed" and "agent gone" in verdict["error"]
            assert not (tmp_path / "rec" / call_id / "verdict.md").exists()


async def test_vuc_d1_a_call_without_a_brain_has_no_verdict(tmp_path):
    async with Server("subset", canned="Shall we wait?") as talker:
        talker.args.speed = 20.0
        async with Harness(talker, records=tmp_path / "rec") as h:
            call_id = await answered_call_ended(h)
            await wait_for(lambda: (tmp_path / "rec" / call_id / "call.json").exists(), "call.json")
            assert not (tmp_path / "rec" / call_id / "verdict.md").exists()


async def test_vuc_d1_the_model_is_kept_warm_while_a_page_is_open():
    # Window 3b, call 1: the cascade's model on gpu-server-001 had gone cold (26 s to
    # warm), and the operator answered before it was ready. While a page is open, the
    # server keeps it warm: at once, then every keep_warm_every seconds; not without a page.
    calls = []

    async def keep_warm():
        calls.append(time.monotonic())

    async with Server("subset") as talker, Harness(talker, keep_warm=keep_warm, keep_warm_every=0.1) as h:
        await asyncio.sleep(0.15)
        assert calls == []
        page = await h.page()
        await asyncio.sleep(0.35)
        assert 3 <= len(calls) <= 6
        await page.close()
        await asyncio.sleep(0.15)
        n = len(calls)
        await asyncio.sleep(0.3)
        assert len(calls) == n


async def test_the_page_is_offered_the_configured_talkers_and_may_stage_any_of_them(tmp_path):
    # VMP's Bulgarian cascades (2026-11-27): the page offers whatever talkers the
    # server is configured with, and the parts factory gets the chosen id.
    import json as _json

    from talker_choices import load_choices

    path = tmp_path / "talkers.json"
    path.write_text(_json.dumps([{"id": "cascade-bg-piper", "label": "Cascade (bg, Piper)", "kind": "cascade"}]))
    async with Server("subset") as talker, Harness(talker, talkers=load_choices(path)) as h:
        page = await h.http.ws_connect(h.server.make_url("/call-demo/ws"))
        hello = await page.receive_json(timeout=5)
        assert hello["talkers"] == [{"id": "cascade", "label": "Cascaded (Whisper → Qwen → Kokoro)"},
                                    {"id": "minicpm", "label": "MiniCPM-o speech-to-speech (experimental)"},
                                    {"id": "cascade-bg-piper", "label": "Cascade (bg, Piper)"}]
        await page.send_json({"type": "stage", "kind": "urgent", "talker": "cascade-bg-bgtts"})
        assert "talker must be one of" in (await next_json(page, "error"))["message"]
        await page.send_json({"type": "stage", "kind": "urgent", "talker": "cascade-bg-piper"})
        ring = await next_json(page, "ring")
        assert ring["talker"] == "cascade-bg-piper" and ring["talker_label"] == "Cascade (bg, Piper)"
        await page.send_json({"type": "answer", "call_id": ring["call_id"]})
        await next_json(page, "state")
        assert h.talkers_asked == ["cascade-bg-piper"]
        await page.send_json({"type": "hangup"})
        await page.close()


async def test_vuc_d1_page_gone_ends_the_call_and_frees_the_talker():
    async with Server("subset") as talker, Harness(talker) as h:
        page = await h.page()
        await page.send_json({"type": "stage", "kind": "urgent"})
        ring = await next_json(page, "ring")
        await page.send_json({"type": "answer", "call_id": ring["call_id"]})
        await next_json(page, "state")
        await page.close()
        async with asyncio.timeout(10):
            while h.call_server.ring is not None or not h.call_server.calls[0].get("ended"):
                await asyncio.sleep(0.05)
        assert h.call_server.calls[0]["ended"] == "client_closed"
        # A new call can be staged once the old one is gone.
        again = await h.page()
        await again.send_json({"type": "stage", "kind": "urgent"})
        assert (await next_json(again, "ring"))["call_id"] != ring["call_id"]
        await again.close()


async def test_vuc_d1_one_call_at_a_time_and_bad_stagings_are_refused():
    async with Server("subset") as talker, Harness(talker) as h:
        resp = await h.http.post(h.server.make_url("/call-demo/ring"), json={"kind": "urgent"})
        assert resp.status == 409 or resp.status == 400
        assert "no page" in (await resp.json())["error"]
        page = await h.page()
        for body in ({"kind": "video"}, {"kind": "urgent", "delay_s": -1}, {"kind": "urgent", "delay_s": "x"},
                     {"kind": "urgent", "delay_s": 3600}):
            resp = await h.http.post(h.server.make_url("/call-demo/ring"), json=body)
            assert resp.status == 400, body
        assert (await h.http.post(h.server.make_url("/call-demo/ring"), json={"kind": "urgent"})).status == 200
        resp = await h.http.post(h.server.make_url("/call-demo/ring"), json={"kind": "urgent"})
        assert resp.status == 409
        await page.close()


async def test_vuc_d1_unanswered_ring_ends_by_itself():
    async with Server("subset") as talker, Harness(talker, ring_timeout=0.3) as h:
        page = await h.page()
        await page.send_json({"type": "stage", "kind": "urgent"})
        ring = await next_json(page, "ring")
        ended = await next_json(page, "ring_ended")
        assert ended == {"type": "ring_ended", "call_id": ring["call_id"], "outcome": "unanswered"}
        # The talker warmed while it rang is released, and nothing was captured.
        async with asyncio.timeout(5):
            while not talker.sessions or talker.sessions[0].ws.close_code is None:
                await asyncio.sleep(0.02)
        assert [i for i in talker.sessions[0].items if i[0] == "user_audio"] == []
        await page.close()


async def test_vuc_d1_a_talker_in_use_refuses_the_call():
    async with Server("subset") as talker, Harness(talker) as h:
        original = h.parts

        async def shared(kind, b, choice):
            parts = await original(kind, b, choice)
            parts.talker.session["x_clients"] = 2
            return parts

        h.call_server.parts_factory = shared
        page = await h.page()
        await page.send_json({"type": "stage", "kind": "urgent"})
        ring = await next_json(page, "ring")
        await page.send_json({"type": "answer", "call_id": ring["call_id"]})
        error = await next_json(page, "error")
        assert "in use" in error["message"]
        assert (await next_json(page, "ended"))["reason"] == "transport_lost"
        assert talker.sessions[0].items == []  # no brief, no audio: the call never opened
        await page.close()


def test_vuc_d1_the_server_serves_the_demo_brief():
    """The page and the talker get exactly VUC-D1.1's brief (../call-demo/demo_brief.py)."""
    import sys
    from pathlib import Path

    from call_server import demo_brief_provider

    call_demo = Path(__file__).resolve().parents[2] / "call-demo"
    provide = demo_brief_provider(call_demo)
    sys.path.insert(0, str(call_demo))
    import demo_brief

    for kind in ("urgent", "call_request"):
        b = provide(kind)
        assert b.markdown == demo_brief.markdown(kind)
        assert b.summary == demo_brief.talker_summary(kind)
        assert b.identifiers == list(demo_brief.IDENTIFIERS)
        assert b.terms == list(demo_brief.TERMS)
        assert (b.why_now is not None) == (kind == "urgent")
        assert "`" not in b.situation
        assert b.questions[0]["recommendation"] == demo_brief.QUESTIONS[0].recommendation


def test_a_brief_written_from_a_session_is_served_from_its_directory(tmp_path):
    """call-demo/brief_from_session.py writes situation.json, brief.md and
    summary.txt; the server stages a call from them, for either kind."""
    import json as _json

    from call_server import dir_brief_provider

    (tmp_path / "brief.md").write_text(
        "# Call brief: llm-ha: Fallback logins\n\n## Situation\n\nThe proxy needs a fallback.\n\n"
        "## Questions\n\n1. How should the fallback get logins?\n")
    (tmp_path / "summary.txt").write_text("This call is about the fallback proxy.")
    (tmp_path / "situation.json").write_text(_json.dumps({
        "id": "llm-ha-HA-Q1", "title": "llm-ha: Fallback logins", "kind": "call_request",
        "input": {"what_happened": "HA-Q1: How should the fallback proxy get the rotating logins?",
                  "options": [{"id": "A", "description": "Second login per account: its own login."},
                              {"id": "B", "description": "Shadow copy: a copy after each refresh."}],
                  "recommendation": {"option": "A", "reason": "the session recommends it"},
                  "repos": [{"name": "agent-harbor", "head": "1541b88988d0"}]}}))
    b = dir_brief_provider(tmp_path)("call_request")
    assert b.title == "llm-ha: Fallback logins" and b.summary == "This call is about the fallback proxy."
    assert b.markdown.startswith("# Call brief: llm-ha")
    assert b.situation == "The proxy needs a fallback."
    assert b.questions == [{"question": "How should the fallback proxy get the rotating logins?",
                            "options": ["A. Second login per account: its own login.",
                                        "B. Shadow copy: a copy after each refresh."],
                            "recommendation": "A", "reason": "the session recommends it"}]
    assert "HA-Q1" in b.identifiers and b.why_now is None
    urgent = dir_brief_provider(tmp_path)("urgent")
    assert urgent.why_now  # an urgent call always says why now
    # An older brief has no terms.json: no terms, so the call keeps the glossary STT prompt.
    assert b.terms == []
    (tmp_path / "terms.json").write_text(_json.dumps(["Manager Agent", "Session Status"]))
    assert dir_brief_provider(tmp_path)("call_request").terms == ["Manager Agent", "Session Status"]


def test_a_malformed_terms_file_is_refused(tmp_path):
    """terms.json is a list of strings (brief_from_session.save); anything else is a
    broken brief directory, reported rather than half-used."""
    import json as _json

    from call_server import dir_brief_provider

    (tmp_path / "brief.md").write_text("# Call brief: x\n\n## Situation\n\ny\n")
    (tmp_path / "summary.txt").write_text("This call is about x.")
    (tmp_path / "situation.json").write_text(_json.dumps({"id": "x", "input": {}}))
    for bad in ('{"terms": []}', '["ok", 3]', "not json"):
        (tmp_path / "terms.json").write_text(bad)
        with pytest.raises(ValueError, match="terms.json"):
            dir_brief_provider(tmp_path)


async def test_vuc_d1_the_talker_is_chosen_per_call_and_the_record_is_written(tmp_path):
    import json as _json
    import stat

    async with Server("subset") as talker, Harness(talker, records=tmp_path / "rec") as h:
        page = await h.page()
        await page.send_json({"type": "stage", "kind": "urgent", "talker": "karaoke"})
        assert "talker must be one of" in (await next_json(page, "error"))["message"]
        await page.send_json({"type": "stage", "kind": "urgent", "talker": "cascade"})
        ring = await next_json(page, "ring")
        assert ring["talker"] == "cascade"
        await page.send_json({"type": "answer", "call_id": ring["call_id"]})
        await next_json(page, "state")
        assert h.talkers_asked == ["cascade"]
        await page.send_json({"type": "hangup"})
        await next_json(page, "ended")
        async with asyncio.timeout(10):
            while not (tmp_path / "rec" / ring["call_id"] / "call.json").exists():
                await asyncio.sleep(0.05)
        call_dir = tmp_path / "rec" / ring["call_id"]
        assert stat.S_IMODE(call_dir.stat().st_mode) == 0o700
        data = _json.loads((call_dir / "call.json").read_text())
        assert data["talker"] == "cascade" and data["kind"] == "urgent" and data["ended"] == "client_closed"
        await page.close()


async def test_vuc_d1_the_answering_page_measures_its_playback_and_the_connection(tmp_path):
    """The page's player underruns and the WebSocket's round trip reach the call
    record (window 2's blips). Only the page that answered is heard."""
    import json as _json

    async with Server("subset") as talker, Harness(talker, records=tmp_path / "rec") as h:
        other, page = await h.page(), await h.page()
        await page.send_json({"type": "stage", "kind": "urgent"})
        ring = await next_json(page, "ring")
        await page.send_json({"type": "answer", "call_id": ring["call_id"]})
        await next_json(page, "state")
        await page.send_json({"type": "ping", "id": 7, "t": 123.5})
        assert await next_json(page, "pong") == {"type": "pong", "id": 7, "t": 123.5}
        await other.send_json({"type": "ping", "id": 8, "t": 1.0})  # not in the call: ignored
        await other.send_json({"type": "player_stats", "player": {"underruns": 99}})
        stats = {"type": "player_stats",
                 "player": {"underruns": 2, "underrun_secs": 0.09, "context_rate": 24000, "base_latency": 0.005,
                            "output_latency": 0.02, "lead_secs": 0.16},
                 "samples": [{"age_ms": 500, "buffered_secs": 0.12}, {"age_ms": 0, "buffered_secs": 0.0}],
                 "ws": {"rtt_ms": {"median": 2.0, "p90": 5.0, "max": 9.0, "n": 4},
                        "jitter_ms": {"p90": 30.0, "max": 120.0, "n": 50}}}
        await page.send_json(stats)
        await page.send_json(dict(stats, samples=[{"age_ms": 0, "buffered_secs": 0.2}],
                                  player=dict(stats["player"], underruns=3)))
        await page.send_json({"type": "hangup"})
        await next_json(page, "ended")
        path = tmp_path / "rec" / ring["call_id"] / "call.json"
        async with asyncio.timeout(10):
            while not path.exists():
                await asyncio.sleep(0.05)
        audio = _json.loads(path.read_text())["audio"]
        assert audio["player"]["underruns"] == 3 and audio["player"]["context_rate"] == 24000  # the latest
        assert [s["buffered_secs"] for s in audio["player"]["samples"]] == [0.12, 0.0, 0.2]  # all, in order
        assert all(s["rel"] >= 0 for s in audio["player"]["samples"])
        assert audio["ws"]["rtt_ms"]["p90"] == 5.0 and audio["ws"]["jitter_ms"]["max"] == 120.0
        assert "talker_chunks" in audio and "server_player" in audio  # the server's own, beside the page's
        with contextlib.suppress(Exception):
            msg = await other.receive_json(timeout=0.3)
            assert msg.get("type") != "pong"
        await page.close()
        await other.close()


async def test_vuc_d1_a_declined_call_leaves_no_record(tmp_path):
    async with Server("subset") as talker, Harness(talker, records=tmp_path / "rec") as h:
        page = await h.page()
        await page.send_json({"type": "stage", "kind": "urgent"})
        ring = await next_json(page, "ring")
        assert ring["talker"] == "cascade"
        await page.send_json({"type": "decline", "call_id": ring["call_id"]})
        await next_json(page, "ring_ended")
        assert not (tmp_path / "rec").exists() or not any((tmp_path / "rec").iterdir())
        await page.close()


async def test_vuc_d1_the_server_serves_the_static_page_bundle(tmp_path):
    """On m1-mini nothing is built and no dev server runs: the call server
    serves the WebUI's prebuilt bundle itself, on the same localhost origin
    as /call-demo/ws, with the single-page fallback for client routes."""
    bundle = tmp_path / "bundle"
    (bundle / "assets").mkdir(parents=True)
    (bundle / "index.html").write_text("<html>index</html>")
    (bundle / "assets" / "app.js").write_text("console.log(1)")
    (tmp_path / "secret.txt").write_text("outside")
    async with Server("subset") as talker, Harness(talker, static_dir=bundle) as h:
        for path, body in (("/labs/call-demo", "<html>index</html>"), ("/", "<html>index</html>"),
                           ("/assets/app.js", "console.log(1)")):
            resp = await h.http.get(h.server.make_url(path))
            assert resp.status == 200 and await resp.text() == body, path
        resp = await h.http.get(h.server.make_url("/assets/missing.js"))
        assert resp.status == 404
        for path in ("/../secret.txt", "/assets/../../secret.txt", "/%2e%2e/secret.txt"):
            resp = await h.http.get(h.server.make_url(path))
            assert "outside" not in await resp.text(), path
        # The WebSocket and the ring endpoint still win over the fallback.
        page = await h.page()
        await page.close()


async def test_window_4b_a_shutdown_with_a_page_open_ends_at_once():
    """Window 4b: SIGTERM closed the port, but the server lived on, as aiohttp waits
    for open handlers and an open page's WebSocket is one; both servers needed
    SIGKILL. A shutdown closes every page (going away) and ends within seconds."""
    async with Server("subset") as talker:
        h = Harness(talker)
        await h.__aenter__()
        try:
            ws = await h.page()
            started = time.monotonic()
            async with asyncio.timeout(10):
                closing = asyncio.create_task(h.server.close())
                msg = await ws.receive()
                while msg.type in (WSMsgType.TEXT, WSMsgType.BINARY):
                    msg = await ws.receive()
                await closing
            assert time.monotonic() - started < 5
            assert ws.close_code == 1001  # going away
            assert h.call_server.pages == set()
        finally:
            await h.http.close()


class CascadeHarness(Harness):
    """A Harness whose talker is the cascade on test_cascade's stubs (local STT, chat and
    TTS servers), so the call's opening can be made while it rings."""

    def __init__(self, stubs, **kw):
        super().__init__(None, **kw)
        self.stubs = stubs

    async def parts(self, kind, _brief, talker_choice):
        from cascade import CascadedTalker

        self.factory_calls += 1
        self.talkers_asked.append(talker_choice)
        base = str(self.stubs.server.make_url("")).rstrip("/")
        talker = CascadedTalker(stt_url=base, llm_url=f"{base}/v1", tts_url=f"{base}/v1", instructions="x")
        await talker.connect()
        args = parse_args(["--note-grace", "0.3"])
        return Parts(args=args, talker=talker, stt=FakeSTT(self.stt_texts), brain=None,
                     detector=ScriptedDetector(self.script), timeline=Timeline(out=io.StringIO()))


async def test_q17_a_the_opening_is_made_while_it_rings_and_plays_at_the_answer():
    """Question 17, A (approved 2026-11-28): while the call rings, the engine makes the
    opening's words and speech; `warming` reports the opening's state, and the opening
    plays on Answer without the model being asked again; its timing says prepared."""
    from test_cascade import Stubs

    async with Stubs(sample=b"\x00\x40") as stubs, CascadeHarness(stubs) as h:
        page = await h.page()
        await page.send_json({"type": "stage", "kind": "urgent", "talker": "cascade"})
        first = await next_json(page, "warming")
        assert first["state"] == "preparing" and first["opening"] == "preparing"
        ring = await next_json(page, "ring")
        states = []
        async with asyncio.timeout(10):
            while not states or states[-1].get("opening") != "ready":
                states.append(await next_json(page, "warming"))
        assert states[-1]["state"] == "ready"
        assert len(stubs.chat_bodies) == 2  # the warm-up token, then the opening itself
        opening_prompt = stubs.chat_bodies[1]["messages"][-1]["content"]
        assert "[call brief]" in opening_prompt and "[call opens]" in opening_prompt
        await page.send_json({"type": "answer", "call_id": ring["call_id"]})
        timing = await next_json(page, "timing")
        assert timing["what"] == "opening" and timing["prepared"] is True and timing["secs"] < 1.0
        assert len(stubs.chat_bodies) == 2  # nothing more was asked at the answer
        await page.send_json({"type": "hangup"})
        await page.close()


async def test_q17_a_a_talker_that_cannot_prepare_reports_no_opening_and_opens_live():
    """MiniCPM-o has no separate TTS: its opening is `none`, and the call opens live."""
    async with Server("subset") as talker, Harness(talker) as h:
        page = await h.page()
        await page.send_json({"type": "stage", "kind": "urgent", "talker": "minicpm"})
        seen = {}
        async with asyncio.timeout(10):
            while "ring" not in seen or seen.get("warming", {}).get("state") != "ready":
                m = await page.receive_json()
                if m["type"] == "warming":
                    assert m["opening"] == "none"
                if m["type"] in ("warming", "ring"):
                    seen[m["type"]] = m
        ring = seen["ring"]
        await page.send_json({"type": "answer", "call_id": ring["call_id"]})
        timing = await next_json(page, "timing")
        assert timing["prepared"] is False
        await page.send_json({"type": "hangup"})
        await page.close()
