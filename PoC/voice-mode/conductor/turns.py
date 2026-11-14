# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Turn detection: Silero VAD for speech/pause, Smart Turn v3 for "done?".

The same models as Pipecat's TurnAnalyzerUserTurnStopStrategy (pipecat/bot.py
uses them inside a pipeline; here they are driven directly). Every 20 ms
frame goes to the VAD. When the VAD reports a pause, what happens depends on
the Smart Turn mode (README.md "Turn end: gate or veto"):

- ``off``:  the turn ends at every VAD pause.
- ``gate``: Smart Turn judges the turn's audio so far; the turn ends only when
  it says "complete". "Incomplete" keeps the turn open.
- ``veto``: the turn ends at the VAD pause at once (the reply pipeline starts)
  and Smart Turn judges it meanwhile. "Complete" confirms that end;
  "incomplete" retracts it and re-opens the turn, as does speech that resumes
  before the verdict.

In both Smart Turn modes the turn also ends after ``fallback_secs`` of silence
(Smart Turn's ``stop_secs``), whatever the model said.

Smart Turn's inference never runs on the caller's event loop and never holds
up the frames: at the pause, the turn's audio is copied and handed to a
worker thread (`SmartTurnWorker`); frames keep flowing while it runs, and its
verdict is applied when it arrives (`apply`). The ONNX model releases the GIL
while it runs, so a thread is enough; the latency bench records the event
loop's lag during real inference (../latency/turn_bench.py).

`process(frame)` returns the events that frame caused; a verdict's events
come from `apply(judgement)`, which the owner calls when `listener` hands it
a finished judgement (without a listener, `process` applies finished
judgements at the next frame):

("speech_started", t) ("resumed", t) ("pause", t, eos)
("judging", t, judgement) ("verdict", t, judgement)
("turn_complete", t, how)        how: "pause", "smart turn", "silence fallback",
                                      PROVISIONAL (veto: may still be retracted)
("turn_confirmed", t, how)       veto: the provisional end stands ("smart turn", "silence fallback")
("retracted", t, how)            veto: the provisional end is withdrawn ("smart turn", "speech resumed")

where eos is the end of speech (pause time minus the VAD's silence window).
"""

from __future__ import annotations

import asyncio
import time
from collections import deque
from concurrent.futures import ThreadPoolExecutor

import numpy as np

RATE = 16000
FRAME_SECS = 0.02
MODES = ("off", "gate", "veto")
PROVISIONAL = "pause, Smart Turn may veto"
# Smart Turn's input, as Pipecat builds it (pipecat/audio/turn/smart_turn/
# base_smart_turn.py, BaseSmartTurn._process_speech_segment): from
# pre_speech_ms (500) + the VAD's start window before the moment the VAD
# reported speech, to now, at most max_duration_secs (8) of it.
PRE_SPEECH_SECS = 0.5
MAX_SEGMENT_SECS = 8.0


class SmartTurnModel:
    """Smart Turn v3 (the ONNX model bundled in pipecat-ai, CPU, one thread).

    `predict(segment)` takes float32 audio in [-1, 1] at 16 kHz and returns
    the probability that the turn is complete (> 0.5: complete). It is
    stateless, so one model can serve many detectors, one call at a time
    (`SmartTurnWorker` has one thread).
    """

    def __init__(self):
        from pipecat.audio.turn.smart_turn.local_smart_turn_v3 import LocalSmartTurnAnalyzerV3

        self.analyzer = LocalSmartTurnAnalyzerV3(sample_rate=RATE)
        self.analyzer.set_sample_rate(RATE)

    def predict(self, segment: np.ndarray) -> float:
        return float(self.analyzer._predict_endpoint(segment)["probability"])


class SmartTurnWorker:
    """The thread Smart Turn runs on (one: a stream is judged one pause at a time)."""

    def __init__(self):
        self.executor = ThreadPoolExecutor(max_workers=1, thread_name_prefix="smart-turn")

    def submit(self, model, segment):
        """An asyncio future of (started, done, probability), wall times."""
        return asyncio.get_running_loop().run_in_executor(self.executor, _infer, model, segment)

    def close(self):
        self.executor.shutdown(wait=False, cancel_futures=True)


def _infer(model, segment):
    started = time.time()
    p = model.predict(segment)
    return started, time.time(), p


class TurnDetector:
    def __init__(self, rate=RATE, vad_stop_secs=0.2, vad_start_secs=0.2, fallback_secs=3.0,
                 pre_roll_secs=0.5, smart_turn=True, mode=None, model=None, worker=None, vad=None):
        mode = mode or ("gate" if smart_turn else "off")
        if mode not in MODES:
            raise ValueError(f"Smart Turn mode {mode!r}: one of {', '.join(MODES)}")
        from pipecat.audio.vad.vad_analyzer import VADState

        self.VADState = VADState
        self.rate = rate
        self.mode = mode
        self.use_smart_turn = mode != "off"
        self.stop_secs, self.start_secs, self.fallback_secs = vad_stop_secs, vad_start_secs, fallback_secs
        if vad is None:
            from pipecat.audio.vad.silero import SileroVADAnalyzer
            from pipecat.audio.vad.vad_analyzer import VADParams

            vad = SileroVADAnalyzer(sample_rate=rate, params=VADParams(stop_secs=vad_stop_secs,
                                                                       start_secs=vad_start_secs))
            vad.set_sample_rate(rate)
        self.vad = vad
        self.model = (model or SmartTurnModel()) if self.use_smart_turn else None
        self.own_worker = worker is None and self.use_smart_turn
        self.worker = SmartTurnWorker() if self.own_worker else worker
        self.frame_no = 0
        self.speaking = False  # VAD: speech right now
        self.turn_open = False  # speech since the last completed turn
        self.provisional = None  # veto: the judgement a provisional turn end waits for
        self.pending = None  # gate: the judgement whose verdict may end the turn
        self.last_probability = None
        self.judgements = []  # every judgement, for reports and the bench
        self.listener = None  # listener(judgement): called on the loop when a verdict is ready
        self.ready = []  # finished judgements not yet applied (no listener)
        self.seq = 0
        frames = int(pre_roll_secs * rate / 320) + int(vad_start_secs * rate / 320) + 1
        self.pre_roll = deque(maxlen=frames)  # the conductor's pre-roll for the talker
        # Smart Turn's input: the frames before speech was reported, then the turn's.
        self.before = deque(maxlen=round((PRE_SPEECH_SECS + vad_start_secs) / FRAME_SECS))
        self.segment = deque(maxlen=round(MAX_SEGMENT_SECS / FRAME_SECS))
        self.silent_frames = 0  # since the VAD last said speech, while a turn is open
        self.held = []  # veto: frames since the provisional end (the re-opened turn's audio)
        self.since_pause = []  # frames after the judged pause frame, while its verdict is awaited

    # -- frames -------------------------------------------------------------
    async def process(self, frame: bytes):
        events = []
        while self.ready:
            events += self.apply(self.ready.pop(0))
        now = time.time()
        self.frame_no += 1
        state = await self.vad.analyze_audio(frame)
        speaking = state == self.VADState.SPEAKING
        if speaking and not self.speaking:
            self.speaking = True
            if self.provisional is not None:
                # The user went on before Smart Turn answered: the end is withdrawn.
                self.provisional["outcome"] = "stale: speech resumed"
                events.append(("retracted", now, "speech resumed"))
                self._reopen()
                events.append(("resumed", now))
            elif self.turn_open:
                if self.pending is not None:
                    self.pending["outcome"] = "stale: speech resumed"
                    self.pending = None
                events.append(("resumed", now))
            else:
                self.turn_open = True
                self.segment.clear()
                self.segment.extend(self.before)
                events.append(("speech_started", now - self.start_secs))
            self._keep(frame)
        elif not speaking and self.speaking and state == self.VADState.QUIET:
            self.speaking = False
            events.append(("pause", now, now - self.stop_secs))
            self.segment.append(frame)  # the judged audio ends with this frame
            if self.mode == "off":
                events.append(("turn_complete", now, "pause"))
                self._end()
            else:
                j = self._judge(now)
                if self.mode == "veto":
                    self.provisional = j
                    self.turn_open = False
                    self.held = []
                    events.append(("turn_complete", now, PROVISIONAL))
                else:
                    self.pending = j
                events.append(("judging", now, j))
            self._keep(frame, in_segment=True)
        else:
            self._keep(frame)
        events += self._fallback(now)
        return events

    def _keep(self, frame, in_segment=False):
        """Record the frame where it belongs: the judged segment while a turn is
        open (or provisionally ended), the audio before speech otherwise."""
        if self.turn_open or self.provisional is not None:
            if not in_segment:
                self.segment.append(frame)
            if self.provisional is not None:
                self.held.append(frame)
            if not in_segment and (self.provisional is not None or self.pending is not None):
                self.since_pause.append(frame)
        elif not in_segment:
            self.before.append(frame)
        self.pre_roll.append(frame)

    def _fallback(self, now):
        """Smart Turn's silence fallback: the turn ends after fallback_secs of silence."""
        if not self.use_smart_turn or not (self.turn_open or self.provisional is not None):
            return []
        if self.speaking:
            self.silent_frames = 0
            return []
        self.silent_frames += 1
        if self.silent_frames * FRAME_SECS < self.fallback_secs:
            return []
        if self.provisional is not None:
            self.provisional["outcome"] = "stale: silence fallback"
            self._end()
            return [("turn_confirmed", now, "silence fallback")]
        if self.pending is not None:
            self.pending["outcome"] = "stale: silence fallback"
        self._end()
        return [("turn_complete", now, "silence fallback")]

    # -- Smart Turn ---------------------------------------------------------
    def _judge(self, now):
        """Hand the turn's audio so far to the worker; the verdict comes back through `listener`."""
        self.seq += 1
        self.since_pause = []
        pcm = np.frombuffer(b"".join(self.segment), dtype=np.int16)
        segment = pcm.astype(np.float32) / 32768.0
        j = {"seq": self.seq, "submitted": now, "frame": self.frame_no, "audio_secs": len(pcm) / self.rate,
             "mode": self.mode}
        self.judgements.append(j)
        future = self.worker.submit(self.model, segment)
        future.add_done_callback(lambda f, j=j: self._done(j, f))
        return j

    def _done(self, j, future):
        """On the event loop, when the worker has finished (or failed)."""
        try:
            started, done, p = future.result()
            j.update(started=started, done=done, secs=done - started, p=p, complete=p > 0.5)
        except asyncio.CancelledError:
            j.update(error="cancelled", complete=True)
        except Exception as e:  # a broken model must not leave the turn open for ever
            j.update(error=f"{type(e).__name__}: {e}", complete=True)
        j["arrived"] = time.time()
        if self.listener is not None:
            self.listener(j)
        else:
            self.ready.append(j)

    def apply(self, j):
        """A finished judgement's events, and the turn state they leave."""
        now = time.time()
        j["applied"] = now
        events = [("verdict", now, j)]
        if "p" in j:
            self.last_probability = j["p"]
        how = "smart turn" if "error" not in j else "smart turn failed"
        if j is self.provisional:
            if j["complete"]:
                j["outcome"] = "confirmed"
                self._end(after_pause=True)
                events.append(("turn_confirmed", now, how))
            else:
                j["outcome"] = "vetoed"
                self._reopen()
                events.append(("retracted", now, how))
        elif j is self.pending:
            if j["complete"]:
                j["outcome"] = "complete"
                self._end(after_pause=True)
                events.append(("turn_complete", now, how))
            else:
                j["outcome"] = "incomplete"
                self.pending = None
        else:
            j.setdefault("outcome", "stale")
        return events

    # -- turn state -----------------------------------------------------------
    def _end(self, after_pause=False):
        """The turn is over. The next turn's pre-speech audio starts after it,
        as Pipecat clears its buffer at the end of a turn. When a verdict ends
        it, the turn ended at the pause it judged, not when the verdict
        arrived: the frames since that pause are the next turn's pre-speech
        audio, so Smart Turn's input does not depend on how long inference
        took (the inline version, which held the frames while it ran, gave
        the same)."""
        tail = self.since_pause if after_pause else []
        self.turn_open = False
        self.provisional = None
        self.pending = None
        self.silent_frames = 0
        self.segment.clear()
        self.before.clear()
        self.before.extend(tail)
        self.held = []
        self.since_pause = []

    def _reopen(self):
        """Veto: the provisional end is withdrawn and the same turn goes on."""
        self.provisional = None
        self.turn_open = True

    def take_held(self) -> list:
        """Veto, after a retraction: the frames since the provisional end, which
        the owner did not stream while the turn was closed."""
        frames, self.held = self.held, []
        return frames

    def take_pre_roll(self) -> list:
        """The audio just before speech was detected, including the current frame."""
        frames = list(self.pre_roll)
        self.pre_roll.clear()
        return frames

    @property
    def busy(self):
        """A turn is open, or its end may still be retracted."""
        return self.turn_open or self.provisional is not None

    def close(self):
        if self.own_worker and self.worker is not None:
            self.worker.close()
