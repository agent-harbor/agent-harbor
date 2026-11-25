# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-D1.7: the smoke client (../call-demo/smoke.py) against the real call
server, before it runs against the GPU servers in a granted window.

Doubles, and why (as in test_call_server.py): the fake talker over a real
WebSocket stands in for the GPU talker; ScriptedDetector ends each turn at a
known frame, so the test does not depend on VAD judging synthetic tones;
FakeSTT returns the words the fixtures would say. The fixtures are tones
written to WAV files here: no `say` on this host, and nothing is played.
"""

import sys
import wave
from pathlib import Path

import numpy as np

from test_call_server import Harness
from test_realtime import Server

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "call-demo"))
import smoke  # noqa: E402

FRAMES_PER_WAV = 40  # 0.8 s of 16 kHz audio per fixture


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
    # Each fixture is followed by 1.5 s of silence (75 frames): turn 1 ends at its last
    # frame; turn 2 starts after it.
    step = FRAMES_PER_WAV + smoke.TRAILING_SILENCE_FRAMES
    script = {0: "start", FRAMES_PER_WAV - 1: "end", step: "start", step + FRAMES_PER_WAV - 1: "end"}
    async with Server("subset", canned="It is on Merge matrices.") as talker:
        talker.args.speed = 20.0
        async with Harness(talker, stt_texts=questions, script=script) as h:
            url = str(h.server.make_url("/call-demo/ws")).replace("http", "ws", 1)
            report = await smoke.run_call(url, talker="minicpm", fixtures=list(zip(questions, wavs)),
                                          turn_timeout=20, end_timeout=20)
    assert report["ended"] == "user_requested"
    assert report["problems"] == []
    assert [t["user"] for t in report["turns"]] == questions
    assert all(t["reply"] for t in report["turns"])
    assert report["opening"]["text"] and report["opening"]["secs"] is not None
    assert any(t["what"] == "reply" for t in report["timings"])


def test_vuc_d1_smoke_checks_report_what_failed():
    report = {"ended": "client_closed", "opening": {"text": "", "secs": None},
              "turns": [{"question": "Q", "user": "Q", "reply": ""},
                        {"question": "Goodbye.", "user": "Goodbye.", "reply": ""}], "timings": []}
    problems = smoke.check(report)
    assert any("did not end user_requested" in p for p in problems)
    assert any("no opening" in p for p in problems)
    assert any("no reply" in p for p in problems)
