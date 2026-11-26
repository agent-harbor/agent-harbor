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
import io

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
        assert hello == {"type": "hello", "kinds": ["urgent", "call_request"]}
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
        assert h.factory_calls == 0 and talker.sessions == []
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
        assert h.factory_calls == 0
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
        assert (b.why_now is not None) == (kind == "urgent")
        assert "`" not in b.situation
        assert b.questions[0]["recommendation"] == demo_brief.QUESTIONS[0].recommendation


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


async def test_vuc_d1_a_declined_call_leaves_no_record(tmp_path):
    async with Server("subset") as talker, Harness(talker, records=tmp_path / "rec") as h:
        page = await h.page()
        await page.send_json({"type": "stage", "kind": "urgent"})
        ring = await next_json(page, "ring")
        assert ring["talker"] == "minicpm"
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
