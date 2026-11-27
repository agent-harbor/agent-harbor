#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A smoke run of the two Bulgarian cascades on fixtures: one Bulgarian turn
each through the cascaded talker (../conductor/cascade.py), as the call
server builds it (call_server.cascade_talker, the entries of ../call-demo/talkers-bg.json),
against the real services.

    cascade_smoke.py --tts http://127.0.0.1:8773/v1 --out DIR [--model piper-bg --model bgtts]

The question is spoken by macOS's Bulgarian voice (`say -v Daria -o`, then
`afconvert` to 16 kHz mono PCM16) and never played. The talker gets the demo
brief's Bulgarian summary (../call-demo/demo_brief.talker_summary_bg) as its
brief item, then the question as the user's turn: voice-stt on
gpu-server-002 (large-v3, language=bg, the Bulgarian test's identifier
prompt) -> Qwen on gpu-server-001 -> the Bulgarian TTS service. Its reply is
written to <out>/<model>-reply.wav (24 kHz), never played.

Per cascade it records: the user's transcript and the reply's; the time from
the commit (the end of the user's turn) to the transcript (STT), to the
first audio (first-audio latency: STT + the model's first sentence + its
TTS), and to the end; the reply's length. Then the reply's WAV goes back
through voice-stt (large-v3, bg, no prompt) once, as a check that the voice
says what the model wrote. These are development calls (a few requests,
no lock: brief-common-w2.md); m4's load is recorded before and after.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import subprocess
import sys
import time
import wave
from pathlib import Path

HERE = Path(__file__).resolve().parent
POC = HERE.parent
for p in (POC / "conductor", POC / "call-demo", POC / "latency"):
    sys.path.insert(0, str(p))

from call_mode import BULGARIAN  # noqa: E402
from cascade import CascadedTalker  # noqa: E402
from talker_prompts import brief_item  # noqa: E402

STT_URL = "http://gpu-server-002.home.arpa:8771"
LLM_URL = "http://gpu-server-001.home.arpa:8080/v1"
STT_MODEL = "Systran/faster-whisper-large-v3"
QUESTION = "Има ли провален тест в тази промяна?"  # "Has any check failed in this change?": the brief answers it
VOICE = "Daria"


def say_wav(text: str, out: Path) -> bytes:
    """`text` spoken by macOS Daria, as 16 kHz mono PCM16 (the WAV's frames); nothing is played."""
    aiff = out.with_suffix(".aiff")
    subprocess.run(["say", "-v", VOICE, "-o", str(aiff), text], check=True)
    subprocess.run(["afconvert", "-f", "WAVE", "-d", "LEI16@16000", "-c", "1", str(aiff), str(out)], check=True)
    aiff.unlink()
    with wave.open(str(out), "rb") as w:
        assert (w.getframerate(), w.getnchannels(), w.getsampwidth()) == (16000, 1, 2)
        return w.readframes(w.getnframes())


async def one_turn(model: str, tts_url: str, pcm16k: bytes, out_dir: Path) -> dict:
    import demo_brief  # noqa: PLC0415 - ../call-demo, on sys.path above

    t = CascadedTalker(stt_url=STT_URL, llm_url=LLM_URL, tts_url=tts_url, stt_model=STT_MODEL,
                       tts_model=model, voice="dimitar", instructions=BULGARIAN.instructions("Harbor"),
                       stt_language=BULGARIAN.stt_language, stt_prompt=BULGARIAN.stt_prompt(demo_brief.IDENTIFIERS),
                       warm_text="Здравей.", name=f"smoke:{model}")
    await t.connect()
    rec: dict = {"model": model, "question": QUESTION}
    try:
        await t.inject_text(brief_item(demo_brief.talker_summary_bg("urgent")), role="system", respond=False)
        rec["warm"] = await t.warm()
        await t.begin_user_audio()
        await t.append(pcm16k)
        t0 = time.time()
        await t.commit_and_respond()
        audio = bytearray()
        said = []
        async with asyncio.timeout(120):
            async for ev in t.events():
                if ev.kind == "user_transcript":
                    rec["user_transcript"] = ev.text
                    rec["stt_secs"] = round(ev.at - t0, 3)
                elif ev.kind == "audio":
                    if not audio:
                        rec["first_audio_secs"] = round(ev.at - t0, 3)
                    audio += ev.audio
                elif ev.kind == "transcript":
                    said.append(ev.text)
                elif ev.kind == "error":
                    rec.setdefault("errors", []).append(ev.text)
                elif ev.kind == "response_done":
                    rec["status"] = ev.status
                    rec["done_secs"] = round(ev.at - t0, 3)
                    break
        rec["reply"] = "".join(said).strip()
        rec["reply_audio_secs"] = round(len(audio) / 2 / 24000, 3)
        wav = out_dir / f"{model}-reply.wav"
        with wave.open(str(wav), "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(24000)
            w.writeframes(bytes(audio))
        rec["reply_wav"] = wav.name
        # The voice's own words, heard back (16 kHz for STT, as the fixture's).
        wav16 = out_dir / f"{model}-reply-16k.wav"
        subprocess.run(["afconvert", "-f", "WAVE", "-d", "LEI16@16000", "-c", "1", str(wav), str(wav16)], check=True)
        with wave.open(str(wav16), "rb") as w:
            back = w.readframes(w.getnframes())
        rec["reply_heard_back"] = await t.stt.transcribe(back) if back else ""
    finally:
        await t.close()
    return rec


async def main_async(a) -> int:
    import guard  # noqa: PLC0415 - ../latency

    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    pcm = say_wav(QUESTION, out / "question.wav")
    result = {"started": time.strftime("%Y-%m-%d %H:%M:%S %Z"), "stt_url": STT_URL, "stt_model": STT_MODEL,
              "llm_url": LLM_URL, "tts_url": a.tts, "m4_load_before": guard.host_load(), "turns": []}
    for model in a.model or ["piper-bg", "bgtts"]:
        rec = await one_turn(model, a.tts, pcm, out)
        print(json.dumps(rec, ensure_ascii=False), flush=True)
        result["turns"].append(rec)
    result["m4_load_after"] = guard.host_load()
    (out / "smoke.json").write_text(json.dumps(result, indent=1, ensure_ascii=False) + "\n")
    ok = all(r.get("status") == "completed" and r.get("first_audio_secs") for r in result["turns"])
    return 0 if ok else 2


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--tts", required=True, help="the Bulgarian TTS service (.../v1)")
    ap.add_argument("--out", required=True)
    ap.add_argument("--model", action="append", choices=["piper-bg", "bgtts"])
    return asyncio.run(main_async(ap.parse_args(argv)))


if __name__ == "__main__":
    raise SystemExit(main())
