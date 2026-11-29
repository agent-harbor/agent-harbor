# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-D1.7: the smoke client (../call-demo/smoke.py) against the real call
server, before it runs against the GPU servers in a granted window.

Doubles, and why (as in test_call_server.py): the fake talker over a real
WebSocket stands in for the GPU talker; EnergyDetector starts a turn on the
first non-silent frame and ends it after a set number of silent frames, so
the test does not depend on VAD judging synthetic tones, while the turn still
follows the audio the client actually streams; FakeSTT returns the words the
fixtures would say. The fixtures are tones
written to WAV files here: no `say` on this host, and nothing is played.
"""

import sys
import wave
from pathlib import Path

import numpy as np

import time

from audio_io import FRAME_BYTES
from test_call_server import Harness
from test_realtime import Server

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "call-demo"))
import smoke  # noqa: E402

FRAMES_PER_WAV = 40  # 0.8 s of 16 kHz audio per fixture


class EnergyDetector:
    """A turn starts on a non-silent frame and ends after `end_after` silent frames."""

    def __init__(self, end_after):
        self.end_after = end_after
        self.speaking = self.turn_open = False
        self.quiet = 0
        self.last_probability = 0.9

    async def process(self, frame):
        now = time.time()
        loud = any(frame)
        if loud and not self.turn_open:
            self.speaking = self.turn_open = True
            self.quiet = 0
            return [("speech_started", now)]
        if self.turn_open:
            self.quiet = 0 if loud else self.quiet + 1
            if self.quiet >= self.end_after:
                self.speaking = self.turn_open = False
                return [("pause", now, now - 0.2), ("turn_complete", now, "smart turn")]
        return []

    def take_pre_roll(self):
        return [bytes(FRAME_BYTES)]


def tone_wav(path: Path):
    t = np.arange(16000 * FRAMES_PER_WAV // 50) / 16000
    pcm = (0.3 * np.sin(2 * np.pi * 300 * t) * 32767).astype(np.int16).tobytes()
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(16000)
        w.writeframes(pcm)
    return path


async def test_vuc_d1_smoke_client_runs_a_call_and_checks_it(tmp_path):
    questions = ["Which job is it on?", "Okay, goodbye."]
    wavs = [tone_wav(tmp_path / f"q{i}.wav") for i in range(len(questions))]
    async with Server("subset", canned="It is on Merge matrices.") as talker:
        talker.args.speed = 20.0
        async with Harness(talker, stt_texts=questions, detector=lambda: EnergyDetector(30)) as h:
            url = str(h.server.make_url("/call-demo/ws")).replace("http", "ws", 1)
            report = await smoke.run_call(url, talker="minicpm", fixtures=list(zip(questions, wavs)),
                                          turn_timeout=20, end_timeout=20)
    assert report["ended"] == "user_requested"
    assert report["problems"] == []
    assert [t["user"] for t in report["turns"]] == questions
    assert all(t["reply"] for t in report["turns"])
    assert report["opening"]["text"] and report["opening"]["secs"] is not None
    assert any(t["what"] == "reply" for t in report["timings"])


async def test_vuc_d1_smoke_answers_after_a_human_pause(tmp_path):
    # Warming happens while the call rings; a client that answers at once would
    # measure no ring at all. The smoke run waits as a person does before answering.
    questions = ["Okay, goodbye."]
    wavs = [tone_wav(tmp_path / "q0.wav")]
    async with Server("subset", canned="Bye.") as talker:
        talker.args.speed = 20.0
        async with Harness(talker, stt_texts=questions, detector=lambda: EnergyDetector(30)) as h:
            url = str(h.server.make_url("/call-demo/ws")).replace("http", "ws", 1)
            report = await smoke.run_call(url, talker="minicpm", fixtures=list(zip(questions, wavs)),
                                          turn_timeout=20, end_timeout=20, answer_after=0.4)
    assert report["rang_secs"] >= 0.4


def test_vuc_d1_smoke_checks_report_what_failed():
    report = {"ended": "client_closed", "opening": {"text": "", "secs": None},
              "turns": [{"question": "Q", "user": "Q", "reply": ""},
                        {"question": "Goodbye.", "user": "Goodbye.", "reply": ""}], "timings": []}
    problems = smoke.check(report)
    assert any("did not end user_requested" in p for p in problems)
    assert any("no opening" in p for p in problems)
    assert any("no reply" in p for p in problems)


async def test_vuc_d1_smoke_keeps_the_microphone_open_so_a_held_turn_ends(tmp_path):
    """A turn Smart Turn holds open ends only by the silence fallback, which counts
    frames: the client must keep streaming silence like a microphone, not go quiet
    after its 1.5 s of trailing silence (found in window 1, 2026-11-26)."""
    questions = ["Which job is it on?", "Okay, goodbye."]
    wavs = [tone_wav(tmp_path / f"q{i}.wav") for i in range(len(questions))]
    # Every turn ends only 200 silent frames (4 s) after its speech: past any fixed
    # trailing silence a client might send, as when Smart Turn holds a turn open.
    async with Server("subset", canned="Goodbye.") as talker:
        talker.args.speed = 20.0
        async with Harness(talker, stt_texts=questions, detector=lambda: EnergyDetector(200)) as h:
            url = str(h.server.make_url("/call-demo/ws")).replace("http", "ws", 1)
            report = await smoke.run_call(url, talker="minicpm", fixtures=list(zip(questions, wavs)),
                                          turn_timeout=20, end_timeout=20)
    assert report["ended"] == "user_requested", report


async def test_a_reply_that_comes_before_its_transcript_is_still_the_turns_reply(tmp_path):
    """The talker can answer from the audio before the STT's transcript of the
    question reaches the page (the prepared-opening measurement, 2026-11-29, before
    round 2: the reply and the listening state came first). The smoke client counts
    that reply for the turn instead of waiting for another.

    A scripted page server, not the call server: the order depends on STT timing,
    which the real server can't be made to reverse on demand. It speaks the page
    protocol smoke.py reads: hello, ring, the opening, then per question
    reply -> listening -> the user's transcript."""
    from aiohttp import web

    questions = ["Has any check failed?", "Okay, goodbye."]
    wavs = [tone_wav(tmp_path / f"q{i}.wav") for i in range(len(questions))]

    async def page(request):
        ws = web.WebSocketResponse()
        await ws.prepare(request)
        await ws.send_json({"type": "hello"})
        asked, loud, quiet = 0, False, 0
        async for msg in ws:
            if msg.type == web.WSMsgType.TEXT:
                m = msg.json()
                if m["type"] == "stage":
                    await ws.send_json({"type": "ring", "call_id": "c1", "kind": "urgent", "title": "t"})
                elif m["type"] == "answer":
                    await ws.send_json({"type": "timing", "turn": 0, "what": "opening", "secs": 0.1})
                    await ws.send_json({"type": "transcript", "role": "assistant", "turn": 0, "kind": "opening",
                                        "text": "Hi."})
                    await ws.send_json({"type": "state", "state": "listening"})
                continue
            if msg.type != web.WSMsgType.BINARY:
                break
            if any(msg.data):
                loud, quiet = True, 0
                continue
            quiet += 1
            if not (loud and quiet == 10):
                continue
            loud = False
            q = questions[asked]
            asked += 1
            if asked == len(questions):
                await ws.send_json({"type": "transcript", "role": "user", "turn": asked, "text": q})
                await ws.send_json({"type": "ended", "reason": "user_requested"})
                break
            await ws.send_json({"type": "transcript", "role": "assistant", "turn": asked, "kind": "reply",
                                "text": "No, none failed."})
            await ws.send_json({"type": "state", "state": "listening"})
            await ws.send_json({"type": "transcript", "role": "user", "turn": asked, "text": q})
        return ws

    app = web.Application()
    app.router.add_get("/call-demo/ws", page)
    runner = web.AppRunner(app)
    await runner.setup()
    site = web.TCPSite(runner, "127.0.0.1", 0)
    await site.start()
    port = site._server.sockets[0].getsockname()[1]
    try:
        report = await smoke.run_call(f"ws://127.0.0.1:{port}/call-demo/ws", talker="cascade",
                                      fixtures=list(zip(questions, wavs)), turn_timeout=3, end_timeout=3,
                                      answer_after=0)
    finally:
        await runner.cleanup()
    assert report["turns"][0]["reply"] == "No, none failed.", report
    assert report["errors"] == [], report
    assert report["problems"] == [], report
