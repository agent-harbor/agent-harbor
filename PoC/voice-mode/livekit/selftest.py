# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Headless end-to-end test: WAV in -> VAD/STT/turn detector/brain/TTS -> WAV out. No sound.

Runs the same AgentSession as agent.py, but feeds microphone audio from WAV files in real
time and plays the agent into a simulated speaker that honours interruptions. Scenario:

  1. a plain question;
  2. a sentence with a 0.9 s mid-sentence pause (the turn detector should wait for the rest);
  3. a barge-in: the user talks over the agent's reply to (2), the agent should stop.

Writes <out>/conversation.wav (stereo: left = user, right = agent) and reply-N.wav files,
prints per-turn latency from the true end of speech, and the peak RSS.

    python selftest.py [--out DIR] [--turn-detector en|multilingual|audio|vad]
"""

from __future__ import annotations

import argparse
import asyncio
import json
import logging
import os
import resource
import subprocess
import sys
import time
from pathlib import Path

import numpy as np
import soundfile as sf
from livekit import rtc
from livekit.agents import utils
from livekit.agents.inference_runner import _InferenceRunner
from livekit.agents.testing import fake_job_context
from livekit.agents.voice.io import AudioInput, AudioOutput, AudioOutputCapabilities

import agent as app
from local_speech import KokoroTTS, WhisperSTT

IN_SR, OUT_SR = 16000, 24000
FRAME = IN_SR // 50  # 20 ms

UTTERANCES = {
    "question": "Hey, can you tell me what the weather is usually like in Sofia in October?",
    "pause": "I was wondering [[slnc 900]] what the capital of Bulgaria is.",
    "bargein": "Wait, stop. Actually, just tell me a short joke instead.",
}


class InProcessInference:
    """Runs the turn-detector ONNX runner in-process (the worker normally uses a subprocess)."""

    def __init__(self) -> None:
        self._runners: dict[str, _InferenceRunner] = {}

    async def warm_up(self) -> None:
        for method, cls in _InferenceRunner.registered_runners.items():
            runner = cls()
            await asyncio.to_thread(runner.initialize)
            self._runners[method] = runner

    async def do_inference(self, method: str, data: bytes) -> bytes | None:
        return await asyncio.to_thread(self._runners[method].run, data)


class WavMic(AudioInput):
    """Real-time paced 20 ms frames; silence unless an utterance is queued."""

    def __init__(self, t0: float) -> None:
        super().__init__(label="wav-mic")
        self.t0 = t0
        self.n = 0
        self.pending = np.zeros(0, dtype=np.int16)
        self.speech_end_sample: int | None = None  # absolute sample index of true speech end
        self.speech_end_event = asyncio.Event()
        self.track = np.zeros(0, dtype=np.int16)

    def say(self, pcm: np.ndarray, voiced_len: int) -> None:
        self.pending = pcm
        self.speech_end_sample = self.n + voiced_len
        self.speech_end_event.clear()

    def time_of(self, sample: int) -> float:
        return self.t0 + sample / IN_SR

    async def __anext__(self) -> rtc.AudioFrame:
        await asyncio.sleep(max(0.0, self.time_of(self.n + FRAME) - time.time()))
        chunk, self.pending = self.pending[:FRAME], self.pending[FRAME:]
        if len(chunk) < FRAME:
            chunk = np.concatenate([chunk, np.zeros(FRAME - len(chunk), dtype=np.int16)])
        self.track = np.concatenate([self.track, chunk])
        self.n += FRAME
        if self.speech_end_sample is not None and self.n >= self.speech_end_sample:
            self.speech_end_event.set()
        return rtc.AudioFrame(chunk.tobytes(), IN_SR, 1, FRAME)


class SimSpeaker(AudioOutput):
    """Plays segments on a simulated clock, honours clear_buffer (barge-in)."""

    def __init__(self, t0: float) -> None:
        super().__init__(
            label="sim-speaker",
            capabilities=AudioOutputCapabilities(pause=False),
            sample_rate=OUT_SR,
        )
        self.t0 = t0
        self.timeline: list[tuple[float, np.ndarray]] = []  # (play wall time, samples)
        self.seg_start: float | None = None
        self.seg_samples = 0
        self.finish_task: asyncio.Task | None = None
        self.segments: list[dict] = []

    async def capture_frame(self, frame: rtc.AudioFrame) -> None:
        await super().capture_frame(frame)
        if self.seg_start is None:
            if self.finish_task is not None:  # previous segment still "playing": queue behind it
                await asyncio.shield(self.finish_task)
            self.seg_start = time.time()
            self.seg_samples = 0
            self.segments.append({"start": self.seg_start, "interrupted": False})
            self.on_playback_started(created_at=self.seg_start)
        pcm = np.frombuffer(frame.data, dtype=np.int16)
        self.timeline.append((self.seg_start + self.seg_samples / OUT_SR, pcm.copy()))
        self.seg_samples += len(pcm)

    def flush(self) -> None:
        super().flush()
        if self.seg_start is None:
            return
        start, dur = self.seg_start, self.seg_samples / OUT_SR
        self.seg_start = None

        async def finish() -> None:
            await asyncio.sleep(max(0.0, start + dur - time.time()))
            self.segments[-1]["end"] = start + dur
            self.finish_task = None
            self.on_playback_finished(playback_position=dur, interrupted=False)

        self.finish_task = asyncio.create_task(finish())

    def clear_buffer(self) -> None:
        now = time.time()
        if self.finish_task is not None:
            self.finish_task.cancel()
            self.finish_task = None
        elif self.seg_start is None:
            return
        # drop everything scheduled to play after now
        kept = []
        for t, pcm in self.timeline:
            if t >= now:
                continue
            if t + len(pcm) / OUT_SR > now:
                pcm = pcm[: int((now - t) * OUT_SR)]
            kept.append((t, pcm))
        self.timeline = kept
        start = self.segments[-1]["start"] if self.segments else now
        self.segments[-1].update(end=now, interrupted=True)
        self.seg_start = None
        self.on_playback_finished(playback_position=now - start, interrupted=True)


def ensure_wavs(d: Path) -> dict[str, tuple[np.ndarray, int]]:
    d.mkdir(parents=True, exist_ok=True)
    out = {}
    for name, text in UTTERANCES.items():
        p = d / f"{name}.wav"
        if not p.exists():  # file output only; never plays audio
            subprocess.run(
                ["say", "-o", str(p), "--data-format=LEI16@16000", text], check=True
            )
        pcm, sr = sf.read(p, dtype="int16")
        assert sr == IN_SR, sr
        loud = np.nonzero(np.abs(pcm.astype(np.int32)) > 300)[0]
        voiced_len = int(loud[-1]) + 1 if len(loud) else len(pcm)
        out[name] = (pcm, voiced_len)
    return out


def peak_rss_mb() -> float:
    r = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    return r / 1e6 if sys.platform == "darwin" else r / 1e3


async def run(args: argparse.Namespace) -> None:
    out = Path(args.out).expanduser()
    wavs = ensure_wavs(out / "input")

    t = time.perf_counter()
    vad = app.load_vad()
    stt, kokoro = WhisperSTT(), KokoroTTS()
    stt.warm_up()
    kokoro.warm_up()
    inference = InProcessInference()
    await inference.warm_up()
    print(f"models loaded and warm in {time.perf_counter() - t:.1f} s")

    with fake_job_context(inference_executor=inference):
        session = app.make_session(
            vad=vad, stt=stt, kokoro=kokoro, turn_detector=app.make_turn_detector(args.turn_detector)
        )
        timer = app.TurnTimer()
        app.attach_timer(
            session, timer, None if args.no_gpu_warmer else app.GpuWarmer(stt, kokoro)
        )
        t0 = time.time() + 0.2
        mic, spk = WavMic(t0), SimSpeaker(t0)
        session.input.audio = mic
        session.output.audio = spk

        agent_states: list[tuple[float, str]] = []
        commits: list[tuple[float, str]] = []
        session.on("agent_state_changed", lambda ev: agent_states.append((ev.created_at, ev.new_state)))
        session.on(
            "conversation_item_added",
            lambda ev: getattr(ev.item, "role", None)
            and commits.append((time.time(), f"{ev.item.role}: {ev.item.text_content}")),
        )

        await session.start(agent=app.VoiceAgent(timer), record=False)

        async def speak(name: str) -> None:
            pcm, voiced = wavs[name]
            mic.say(pcm, voiced)
            await mic.speech_end_event.wait()
            # the true end of speech overrides the VAD-derived estimate
            timer.speech_end = mic.time_of(mic.speech_end_sample)
            print(f"[{time.time() - t0:6.2f}s] user finished {name!r}")

        async def wait_state(state: str, timeout: float = 30.0) -> None:
            deadline = time.time() + timeout
            while session.agent_state != state and time.time() < deadline:
                await asyncio.sleep(0.02)

        await asyncio.sleep(1.0)
        # 1. plain question; wait until the agent has answered and gone quiet
        await speak("question")
        await wait_state("speaking")
        await wait_state("listening", 60)
        await asyncio.sleep(1.0)
        # 2. mid-sentence pause; 3. barge in 1.5 s into the reply
        await speak("pause")
        await wait_state("speaking")
        await asyncio.sleep(1.5)
        print(f"[{time.time() - t0:6.2f}s] user barges in")
        await speak("bargein")
        await wait_state("speaking")
        await wait_state("listening", 60)
        await asyncio.sleep(1.0)
        await session.aclose()

    # ---- results
    print("\nconversation:")
    for at, text in commits:
        print(f"  [{at - t0:6.2f}s] {text}")
    print("\nagent playback segments:")
    for s in spk.segments:
        print(
            f"  {s['start'] - t0:6.2f}s - {s.get('end', float('nan')) - t0:6.2f}s"
            + ("  INTERRUPTED" if s["interrupted"] else "")
        )
    print("\nper-turn latency from true end of speech (ms):")
    for row in timer.history:
        print("  " + json.dumps(row))

    user = mic.track.astype(np.float32) / 32768.0
    user = np.interp(np.arange(int(len(user) * OUT_SR / IN_SR)) * IN_SR / OUT_SR, np.arange(len(user)), user)
    end = max([len(user)] + [int((t - t0) * OUT_SR) + len(p) for t, p in spk.timeline])
    stereo = np.zeros((end, 2), dtype=np.float32)
    stereo[: len(user), 0] = user
    for t, p in spk.timeline:
        i = int((t - t0) * OUT_SR)
        stereo[i : i + len(p), 1] += p.astype(np.float32) / 32768.0
    sf.write(out / "conversation.wav", stereo, OUT_SR, subtype="PCM_16")
    for n, s in enumerate(spk.segments, 1):
        a, b = int((s["start"] - t0) * OUT_SR), int((s.get("end", s["start"]) - t0) * OUT_SR)
        sf.write(out / f"reply-{n}.wav", stereo[a:b, 1], OUT_SR, subtype="PCM_16")
    print(f"\nwrote {out}/conversation.wav (L=user, R=agent) and {len(spk.segments)} reply-N.wav")
    print(f"peak RSS: {peak_rss_mb():.0f} MB (this process; agent.py adds a ~0.2 GB turn-detector subprocess)")


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--out", default=os.path.expanduser("~/.cache/agent-harbor/voice-poc/livekit/selftest"))
    p.add_argument("--turn-detector", default=app.TURN_DETECTOR)
    p.add_argument("--no-gpu-warmer", action="store_true")
    p.add_argument("-v", "--verbose", action="store_true", help="log STT/TTS timings")
    args = p.parse_args()
    logging.basicConfig(level=logging.WARNING)
    if args.verbose:
        logging.getLogger("local-speech").setLevel(logging.DEBUG)
    asyncio.run(run(args))


if __name__ == "__main__":
    main()
