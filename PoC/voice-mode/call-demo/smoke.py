# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The staged call's smoke run (VUC-D1.7, vuc_d1_smoke_gpu).

Plays the operator's part through the page's own WebSocket
(../conductor/call_server.py): stages an urgent call with the chosen talker,
answers it, waits for the talker's opening, then asks each fixture question
by streaming its WAV in real time (20 ms frames of 16 kHz PCM16, as the page
sends the microphone), followed by silence, and waits for the reply. The last
fixture says goodbye, and the call must end `user_requested`. Nothing is
played; the talker's audio is counted, not heard.

Fixtures: `say -o` (macOS) writes each question as a WAV at run time, the
voice prototypes' convention (no recording of a person, nothing played), or
WAVs given with --wav-dir (q1.wav, q2.wav, ...).

    smoke.py --talker minicpm [--server ws://127.0.0.1:8790/call-demo/ws] [--out report.json]

Exit 0 when every check passes, 2 when one fails (the report says which).
"""

from __future__ import annotations

import argparse
import asyncio
import json
import shutil
import subprocess
import sys
import tempfile
import time
import wave
from pathlib import Path

FRAME_BYTES = 640  # 20 ms of 16 kHz PCM16

# The brief's questions (demo_brief.py), one per delegation case, then the end.
QUESTIONS = [
    "Which job is it on?",  # answered by the brief (Expected questions)
    "Has any check failed?",  # answered by the brief
    "Why is the runner pool saturated?",  # not known: an acknowledgement, then the agent's finding if any
    "Okay, goodbye.",  # ends the call
]


def say_wavs(questions, directory: Path) -> list[Path]:
    """Write each question as a 16 kHz mono WAV with macOS `say -o` (nothing is played)."""
    if not shutil.which("say"):
        raise SystemExit("no `say` here: pass --wav-dir with q1.wav, q2.wav, ...")
    paths = []
    for i, text in enumerate(questions, 1):
        path = directory / f"q{i}.wav"
        subprocess.run(["say", "-v", "Samantha", "--file-format=WAVE", "--data-format=LEI16@16000",
                        "-o", str(path), text], check=True)
        paths.append(path)
    return paths


def item_fixtures(directory: Path, make_wavs=None) -> list[list[tuple[str, Path]]]:
    """An inbox call's fixtures: item1/, item2/, ... each with questions.txt (one per
    line; the last ends the item: "Okay, next item." or the OK to a read-back) and
    q1.wav, q2.wav, ... (written by `make_wavs(questions, dir)` when missing, e.g. say_wavs)."""
    directory = Path(directory)
    items = []
    n = 1
    while (directory / f"item{n}" / "questions.txt").is_file():
        d = directory / f"item{n}"
        questions = [q.strip() for q in (d / "questions.txt").read_text().splitlines() if q.strip()]
        wavs = [d / f"q{j}.wav" for j in range(1, len(questions) + 1)]
        if not all(w.is_file() for w in wavs):
            if make_wavs is None:
                raise SystemExit(f"{d}: q1.wav... missing, and no `say` to write them")
            wavs = make_wavs(questions, d)
        items.append(list(zip(questions, wavs, strict=True)))
        n += 1
    if not items:
        raise SystemExit(f"{directory}: no item1/questions.txt")
    return items


def read_pcm(path: Path) -> bytes:
    with wave.open(str(path), "rb") as w:
        if (w.getframerate(), w.getnchannels(), w.getsampwidth()) != (16000, 1, 2):
            raise ValueError(f"{path}: not 16 kHz mono PCM16")
        return w.readframes(w.getnframes())


async def run_call(url, *, talker, fixtures, turn_timeout=60.0, end_timeout=30.0, opening_timeout=60.0,
                   answer_after=3.0, items=None, arm=None, order=None):
    """One staged call through the page's WebSocket; the report (see check()).

    An inbox call (a server started with --brief-dirs): `items` is one fixture
    list per item, in the call's order; each item's last fixture ends the item
    (a "next" phrase, or the user's OK that confirms a decision), and the call
    ends after the last item. `arm` ("long" or "reset") and `order` (the briefs'
    order) are staged with it."""
    import aiohttp

    report = {"talker": talker, "started": time.time(), "opening": {"text": "", "secs": None}, "turns": [],
              "timings": [], "findings": [], "ended": None, "audio_bytes": 0, "errors": []}
    if items is not None:
        report.update(arm=arm, order=order, items=[], openings=[])
    events: asyncio.Queue = asyncio.Queue()

    async with aiohttp.ClientSession() as http, http.ws_connect(url) as ws:

        async def pump():
            async for msg in ws:
                if msg.type == aiohttp.WSMsgType.BINARY:
                    report["audio_bytes"] += len(msg.data)
                elif msg.type == aiohttp.WSMsgType.TEXT:
                    await events.put(json.loads(msg.data))
            await events.put({"type": "closed"})

        reader = asyncio.create_task(pump())

        async def wait_for(pred, timeout):
            async with asyncio.timeout(timeout):
                while True:
                    e = await events.get()
                    if e["type"] == "timing":
                        report["timings"].append(e)
                        if e["what"] == "opening":
                            report["opening"]["secs"] = e["secs"]
                    elif e["type"] == "finding":
                        report["findings"].append(e["text"])
                    elif e["type"] == "error":
                        report["errors"].append(e["message"])
                    elif e["type"] == "ended":
                        report["ended"] = e["reason"]
                    elif e["type"] == "item" and "items" in report:
                        report["items"].append({"n": e["n"], "of": e["of"], "title": e["title"]})
                    elif (e["type"] == "transcript" and e.get("kind") == "opening" and "openings" in report):
                        report["openings"].append(e.get("text", ""))
                    if pred(e):
                        return e

        await wait_for(lambda e: e["type"] == "hello", 10)
        stage = {"type": "stage", "kind": "urgent", "talker": talker}
        if items is not None:
            stage.update({k: v for k, v in (("arm", arm), ("order", order)) if v is not None})
        await ws.send_json(stage)
        ring = await wait_for(lambda e: e["type"] in ("ring", "error"), 30)
        if ring["type"] != "ring":
            raise RuntimeError(f"the call was not staged: {ring}")
        # A person takes a moment to answer; the server warms the talker meanwhile.
        rang = time.monotonic()
        await asyncio.sleep(answer_after)
        report["rang_secs"] = round(time.monotonic() - rang, 3)
        await ws.send_json({"type": "answer", "call_id": ring["call_id"]})
        opening = await wait_for(lambda e: e["type"] in ("transcript", "ended") and e.get("role") != "user",
                                 opening_timeout)
        report["opening"]["text"] = opening.get("text", "")
        # Let the opening finish playing before the first question.
        await wait_for(lambda e: e == {"type": "state", "state": "listening"} or e["type"] == "ended", opening_timeout)

        # The microphone: one 20 ms frame every 20 ms for the whole call, as a browser
        # sends it; silence unless a question is being "spoken". Turn detection counts
        # frames, so a turn Smart Turn holds open ends only when the silence keeps coming.
        speech: asyncio.Queue = asyncio.Queue()
        sent_all = {}

        async def microphone():
            loop = asyncio.get_running_loop()
            t0, n = loop.time(), 0
            silence = bytes(FRAME_BYTES)
            while not ws.closed:
                try:
                    frame = speech.get_nowait()
                except asyncio.QueueEmpty:
                    frame = silence
                if isinstance(frame, asyncio.Event):  # the end of one question's frames
                    frame.set()
                    continue
                await ws.send_bytes(frame)
                n += 1
                await asyncio.sleep(max(0.0, t0 + n * 0.02 - loop.time()))

        mic = asyncio.create_task(microphone())
        plan = items if items is not None else [fixtures]
        for k, item_fixtures in enumerate(plan):
            if report["ended"]:
                break
            if k:
                # The next item's opening, then let it be heard.
                try:
                    await wait_for(lambda e: (e["type"] == "transcript" and e.get("kind") == "opening")
                                   or e["type"] == "ended", opening_timeout)
                    await wait_for(lambda e: e == {"type": "state", "state": "listening"} or e["type"] == "ended",
                                   opening_timeout)
                except TimeoutError:
                    report["errors"].append(f"item {k + 1}: no opening")
            for j, (question, wav) in enumerate(item_fixtures):
                ends_item = items is not None and j == len(item_fixtures) - 1
                turn = {"question": question, "user": "", "reply": ""}
                if items is not None:
                    turn["item"] = k + 1
                report["turns"].append(turn)
                pcm = read_pcm(Path(wav))
                pcm += bytes(-len(pcm) % FRAME_BYTES)
                done = asyncio.Event()
                for i in range(0, len(pcm), FRAME_BYTES):
                    speech.put_nowait(pcm[i:i + FRAME_BYTES])
                speech.put_nowait(done)
                sent_all[question] = done
                await done.wait()
                # The talker can answer from the audio before the STT's transcript of
                # the question arrives (the prepared-opening measurement, 2026-11-29):
                # a reply, and the listening state after it, that come first are this turn's.
                early = {}

                def user_or_early(e, early=early):
                    if e["type"] == "transcript" and e["role"] == "assistant" and e.get("kind") == "reply":
                        early.setdefault("reply", e)
                    elif e == {"type": "state", "state": "listening"} and "reply" in early:
                        early["heard"] = True
                    return (e["type"] == "transcript" and e["role"] == "user") or e["type"] == "ended"

                try:
                    user = await wait_for(user_or_early, turn_timeout)
                    turn["user"] = user.get("text", "")
                    if report["ended"]:
                        break
                    if ends_item:
                        # The item ends: the next item's announcement, or the call's end after the last.
                        last = k == len(plan) - 1
                        await wait_for(lambda e: e["type"] == "ended" or (not last and e["type"] == "item"
                                                                          and e["n"] == k + 2), turn_timeout)
                        continue
                    reply = early.get("reply") or await wait_for(
                        lambda e: (e["type"] == "transcript" and e["role"] == "assistant"
                                   and e.get("kind") == "reply") or e["type"] == "ended", turn_timeout)
                    turn["reply"] = reply.get("text", "")
                except TimeoutError:
                    report["errors"].append(f"turn {question!r}: timed out")
                if report["ended"]:
                    break
                if early.get("heard"):
                    continue  # the early reply has already been heard
                # Listen (silence keeps flowing) until the reply has been heard.
                try:
                    await wait_for(lambda e: e == {"type": "state", "state": "listening"} or e["type"] == "ended",
                                   turn_timeout)
                except TimeoutError:
                    report["errors"].append(f"turn {question!r}: the reply never finished")
        if report["ended"] is None:
            try:
                await wait_for(lambda e: e["type"] == "ended", end_timeout)
            except TimeoutError:
                report["errors"].append("the call did not end after the goodbye")
                await ws.send_json({"type": "hangup"})
                await wait_for(lambda e: e["type"] == "ended", 10)
        mic.cancel()
        reader.cancel()
    report["problems"] = check(report)
    return report


def check(report) -> list[str]:
    """What the smoke run requires (VUC-D1, vuc_d1_smoke_gpu); empty when it passes."""
    problems = []
    if not report["opening"]["text"] or report["opening"]["secs"] is None:
        problems.append("no opening reply (or it was never heard)")
    if "items" in report:
        # An inbox call: every item announced and opened; each item's last turn ends
        # it (no reply awaited), the others are answered; the call completes.
        by_item = {}
        for turn in report["turns"]:
            by_item.setdefault(turn["item"], []).append(turn)
        for n, turns in by_item.items():
            for turn in turns[:-1]:
                if not turn["user"]:
                    problems.append(f"item {n}: no transcript for {turn['question']!r}")
                if not turn["reply"]:
                    problems.append(f"item {n}: no reply to {turn['question']!r}")
        expected = len(by_item)
        if len(report["items"]) != expected:
            problems.append(f"{len(report['items'])} of {expected} items were announced")
        if len([o for o in report["openings"] if o]) != expected:
            problems.append(f"{len(report['openings'])} openings for {expected} items")
        if report["ended"] != "agent_completed":
            problems.append(f"the call did not complete its items (it ended {report['ended']!r})")
        return problems + list(report.get("errors", []))
    for turn in report["turns"][:-1]:  # the last says goodbye
        if not turn["user"]:
            problems.append(f"no transcript for {turn['question']!r}")
        if not turn["reply"]:
            problems.append(f"no reply to {turn['question']!r}")
    if report["ended"] != "user_requested":
        problems.append(f"the call did not end user_requested (it ended {report['ended']!r})")
    return problems + list(report.get("errors", []))


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--server", default="ws://127.0.0.1:8790/call-demo/ws")
    ap.add_argument("--talker", required=True, help="a talker id the server offers (minicpm, cascade, or one of "
                                                    "its --talkers file's, e.g. cascade-bg-piper)")
    ap.add_argument("--wav-dir", help="q1.wav, q2.wav, ... instead of say -o")
    ap.add_argument("--out", help="write the report (JSON) here")
    ap.add_argument("--answer-after", type=float, default=3.0, metavar="SECS",
                    help="how long the call rings before the smoke client answers, as a person would")
    ap.add_argument("--items-dir", help="an inbox call (a server with --brief-dirs): item1/questions.txt, "
                                        "item2/... with q1.wav... (written with `say` on macOS when missing)")
    ap.add_argument("--arm", choices=["reset", "long"], help="the inbox call's arm (default: the server's, reset)")
    ap.add_argument("--order", help="the briefs' order, e.g. 2,0,1 (default: random, recorded by the server)")
    opts = ap.parse_args(argv)
    if opts.items_dir:
        items = item_fixtures(Path(opts.items_dir), make_wavs=say_wavs if shutil.which("say") else None)
        order = [int(i) for i in opts.order.split(",")] if opts.order else None
        report = asyncio.run(run_call(opts.server, talker=opts.talker, fixtures=None, items=items, arm=opts.arm,
                                      order=order, answer_after=opts.answer_after))
        text = json.dumps(report, indent=1)
        if opts.out:
            Path(opts.out).write_text(text)
        print(text)
        print("PASS" if not report["problems"] else f"FAIL: {report['problems']}", file=sys.stderr)
        return 0 if not report["problems"] else 2
    with tempfile.TemporaryDirectory() as tmp:
        wavs = ([Path(opts.wav_dir) / f"q{i}.wav" for i in range(1, len(QUESTIONS) + 1)] if opts.wav_dir
                else say_wavs(QUESTIONS, Path(tmp)))
        report = asyncio.run(run_call(opts.server, talker=opts.talker, fixtures=list(zip(QUESTIONS, wavs)),
                                      answer_after=opts.answer_after))
    text = json.dumps(report, indent=1)
    if opts.out:
        Path(opts.out).write_text(text)
    print(text)
    print("PASS" if not report["problems"] else f"FAIL: {report['problems']}", file=sys.stderr)
    return 0 if not report["problems"] else 2


if __name__ == "__main__":
    sys.exit(main())
