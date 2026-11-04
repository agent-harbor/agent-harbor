#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Smart Turn gate before and after VMP-M4, on the same VAD script.

    ~/.cache/agent-harbor/voice-poc/conductor/venv/bin/python latency/gate_compare.py [--json OUT]

(from PoC/voice-mode, with the conductor's venv; offline: no audio device,
no bench lock, no real-time pacing; about a minute of CPU on m4).

`InlineGate` is the inline gate VMP-M2 measured (conductor/turns.py at
fadea0ad5, the same file as at c580f4809): Pipecat's
LocalSmartTurnAnalyzerV3 fed every frame through `append_audio`, and
`analyze_end_of_turn` awaited at the VAD pause, before that frame is
appended. Its code is that version's `process()`, with two substitutions:
the VAD states come from a script, and the clock Pipecat's analyzer reads
(`time.monotonic`, which places the judged segment's start 0.7 s before
speech was reported) is a frame clock that advances 20.001 ms per frame. A
real-time feed is never early, so that boundary frame falls outside the
window as it does live; the 1 µs makes the comparison independent of
floating-point rounding at exactly 0.7 s.

`turns.TurnDetector(mode="gate")` is the current gate, run on the same VAD
states with each verdict applied before the next frame (the verdict's timing
does not change its input: `TurnDetector._end(after_pause=True)`).

For each utterance and VAD stop window: the Silero VAD states are computed
once (0.5 s of silence before the clip, as the conductor's file mode and
turn_bench feed it, and 4 s after), then both gates run on them with the
real Smart Turn v3 model. Reported per judged pause: the judged frames of
each, Smart Turn's probability on each, and on the current segment without
its last frame (the pause frame), which isolates that frame's effect.

Utterance sets: VMP-M4's (turn_bench.UTTERANCES, VAD stop 0.2 / 0.4 / 0.6 s)
and VMP-M2/M3/M5's (bench.py's and brain_bench.py's WAVs in the latency
cache, VAD stop 0.2 / 0.4 s, each clip alone).
"""

from __future__ import annotations

import argparse
import asyncio
import json
import sys
import types
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "conductor"))
sys.path.insert(0, str(HERE))

FRAME = 320
FRAME_SECS = 0.02
CLOCK_STEP = 0.020001  # s per frame for Pipecat's clock (see the module docstring)
LEAD_FRAMES = 25  # 0.5 s of silence first
TAIL_FRAMES = 200  # 4 s of silence after: past the 3 s fallback
M2_UTTS = ("question", "smalltalk", "long", "story", "nevermind", "brain-branch", "brain-repos")


class ScriptedStates:
    """A VAD that answers recorded states, one per call."""

    def __init__(self, states):
        self.states = list(states)
        self.n = 0

    async def analyze_audio(self, frame):
        s = self.states[self.n]
        self.n += 1
        return s


class FrameClock:
    def __init__(self):
        self.t = 1000.0

    def monotonic(self):
        return self.t


class InlineGate:
    """fadea0ad5's TurnDetector with smart_turn=True (see the module docstring)."""

    def __init__(self, vad, analyzer, clock, vad_start_secs=0.2):
        from pipecat.audio.turn.base_turn_analyzer import EndOfTurnState
        from pipecat.audio.vad.vad_analyzer import VADState

        self.VADState, self.EndOfTurnState = VADState, EndOfTurnState
        self.vad, self.turn, self.clock = vad, analyzer, clock
        self.turn.update_vad_start_secs(vad_start_secs)
        self.speaking = self.turn_open = False
        self.frame_no = 0
        self.judgements = []  # {"frame", "p", "first", "last", "complete"}
        self.events = []  # (frame, kind, how)

    async def process(self, frame):
        self.frame_no += 1
        self.clock.t += CLOCK_STEP
        state = await self.vad.analyze_audio(frame)
        speaking = state == self.VADState.SPEAKING
        if speaking and not self.speaking:
            self.speaking = True
            if self.turn_open:
                self.events.append((self.frame_no, "resumed", None))
            else:
                self.turn_open = True
                self.events.append((self.frame_no, "speech_started", None))
        elif not speaking and self.speaking and state == self.VADState.QUIET:
            self.speaking = False
            self.events.append((self.frame_no, "pause", None))
            result, metrics = await self.turn.analyze_end_of_turn()
            n = len(self.turn.last_segment) // FRAME
            last = self.frame_no - 1
            self.judgements.append({"frame": self.frame_no, "p": float(metrics.probability),
                                    "first": last - n + 1, "last": last, "complete": result == self.EndOfTurnState.COMPLETE})
            if result == self.EndOfTurnState.COMPLETE:
                self.events.append((self.frame_no, "turn_complete", "smart turn"))
                self._end()
        fallback = self.turn.append_audio(frame, self.speaking)
        if fallback == self.EndOfTurnState.COMPLETE and self.turn_open and not self.speaking:
            self.events.append((self.frame_no, "turn_complete", "silence fallback"))
            self._end()

    def _end(self):
        self.turn_open = False
        self.turn.clear()


class RecordingAnalyzer:
    """Pipecat's analyzer whose model is `predict(segment) -> p` (> 0.5:
    complete, as LocalSmartTurnAnalyzerV3 decides), keeping the segment it judged.

    `analyzer` is a LocalSmartTurnAnalyzerV3 (its ONNX session is never
    used here); it is cleared first, so one serves every run."""

    def __new__(cls, analyzer, predict):
        analyzer.clear()
        analyzer.last_segment = np.zeros(0, dtype=np.float32)

        def endpoint(segment):
            analyzer.last_segment = segment
            p = float(predict(segment))
            return {"prediction": 1 if p > 0.5 else 0, "probability": p}

        analyzer._predict_endpoint = endpoint
        return analyzer


def new_analyzer():
    """A LocalSmartTurnAnalyzerV3 as fadea0ad5 built it (stop_secs: the 3 s fallback)."""
    from pipecat.audio.turn.smart_turn.base_smart_turn import SmartTurnParams
    from pipecat.audio.turn.smart_turn.local_smart_turn_v3 import LocalSmartTurnAnalyzerV3

    a = LocalSmartTurnAnalyzerV3(sample_rate=16000, params=SmartTurnParams(stop_secs=3.0))
    a.set_sample_rate(16000)
    return a


class RecordingModel:
    """A turns.SmartTurnModel-like `predict`, keeping each segment."""

    def __init__(self, predict):
        self._predict = predict
        self.segments = []

    def predict(self, segment):
        self.segments.append(segment)
        return float(self._predict(segment))


class ImmediateWorker:
    """Runs the model at submit; the future is already done, so its verdict
    is applied on the loop's next pass, before the next frame."""

    def submit(self, model, segment):
        import turns

        f = asyncio.get_running_loop().create_future()
        f.set_result(turns._infer(model, segment))
        return f

    def close(self):
        pass


def frames_of(pcm):
    clip = np.pad(pcm, (0, (-len(pcm)) % FRAME))
    return ([bytes(FRAME * 2)] * LEAD_FRAMES + [clip[i:i + FRAME].tobytes() for i in range(0, len(clip), FRAME)]
            + [bytes(FRAME * 2)] * TAIL_FRAMES)


async def vad_states(frames, stop):
    from pipecat.audio.vad.silero import SileroVADAnalyzer
    from pipecat.audio.vad.vad_analyzer import VADParams

    vad = SileroVADAnalyzer(sample_rate=16000, params=VADParams(stop_secs=stop, start_secs=0.2))
    vad.set_sample_rate(16000)
    return [await vad.analyze_audio(f) for f in frames]


async def run_inline(frames, states, predict, analyzer, clock=None):
    """InlineGate over the frames, with Pipecat's analyzer reading `clock`."""
    import time

    from pipecat.audio.turn.smart_turn import base_smart_turn

    clock = clock or FrameClock()
    real = base_smart_turn.time
    base_smart_turn.time = types.SimpleNamespace(monotonic=clock.monotonic, perf_counter=time.perf_counter,
                                                 time=time.time)
    try:
        gate = InlineGate(ScriptedStates(states), RecordingAnalyzer(analyzer, predict), clock)
        for f in frames:
            await gate.process(f)
    finally:
        base_smart_turn.time = real
    return gate


async def run_current(frames, states, predict):
    """turns.TurnDetector(mode="gate") over the frames; its judgements (and
    each one's probability without the pause frame) and its events."""
    from turns import TurnDetector

    rec = RecordingModel(predict)
    det = TurnDetector(mode="gate", vad=ScriptedStates(states), model=rec, worker=ImmediateWorker())
    events = []
    det.listener = lambda j: events.extend((det.frame_no, e[0], e[2] if e[0] == "turn_complete" else None)
                                           for e in det.apply(j))
    for f in frames:
        events += [(det.frame_no, e[0], e[2] if e[0] == "turn_complete" else None) for e in await det.process(f)]
        await asyncio.sleep(0)
    judged = []
    for j, seg in zip(det.judgements, rec.segments):
        n = len(seg) // FRAME
        no_pause = float(predict(seg[:-FRAME]))
        judged.append({"frame": j["frame"], "p": j["p"], "first": j["frame"] - n + 1, "last": j["frame"],
                       "complete": j["p"] > 0.5, "p_without_pause_frame": no_pause,
                       "complete_without_pause_frame": no_pause > 0.5})
    det.close()
    return judged, [e for e in events if e[1] in ("speech_started", "resumed", "pause", "turn_complete")]


async def compare_one(name, pcm, stop, model, analyzer):
    frames = frames_of(pcm)
    states = await vad_states(frames, stop)
    inline = await run_inline(frames, states, model.predict, analyzer)
    current, cur_events = await run_current(frames, states, model.predict)
    old = {j["frame"]: j for j in inline.judgements}
    pairs = []
    for j in current:
        o = old.get(j["frame"])
        pairs.append({"utt": name, "vad": stop, "pause_frame": j["frame"] - LEAD_FRAMES,
                      "inline": None if o is None else {k: o[k] for k in ("p", "first", "last", "complete")},
                      "current": {k: j[k] for k in ("p", "first", "last", "complete")},
                      "p_without_pause_frame": j["p_without_pause_frame"],
                      "complete_without_pause_frame": j["complete_without_pause_frame"]})
    unpaired = [j["frame"] for j in inline.judgements if j["frame"] not in {c["frame"] for c in current}]
    return {"utt": name, "vad": stop, "pairs": pairs, "inline_only": unpaired,
            "same_events": [(f, k, h) for f, k, h in inline.events] == [(f, k, h) for f, k, h in cur_events],
            "inline_events": inline.events, "current_events": cur_events}


def summarize(results):
    out = {}
    for r in results:
        key = f"vad{r['vad']}"
        s = out.setdefault(key, {"judged": 0, "flips_pause_frame": 0, "flips_inline": 0, "max_dp_inline": 0.0,
                                 "max_dp_pause_frame": 0.0, "event_sequences_differ": [], "worst": None})
        for p in r["pairs"]:
            s["judged"] += 1
            s["flips_pause_frame"] += p["complete_without_pause_frame"] != p["current"]["complete"]
            dpf = abs(p["p_without_pause_frame"] - p["current"]["p"])
            s["max_dp_pause_frame"] = max(s["max_dp_pause_frame"], dpf)
            if p["inline"] is not None:
                s["flips_inline"] += p["inline"]["complete"] != p["current"]["complete"]
                dp = abs(p["inline"]["p"] - p["current"]["p"])
                if dp >= s["max_dp_inline"]:
                    s["max_dp_inline"] = dp
                    s["worst"] = {"utt": p["utt"], "pause_frame": p["pause_frame"], "inline": p["inline"]["p"],
                                  "current": p["current"]["p"]}
        if not r["same_events"] or r["inline_only"]:
            s["event_sequences_differ"].append(r["utt"])
    for s in out.values():
        s["max_dp_inline"] = round(s["max_dp_inline"], 4)
        s["max_dp_pause_frame"] = round(s["max_dp_pause_frame"], 4)
    return out


async def main_async(args):
    from loguru import logger

    import turn_bench
    from turns import SmartTurnModel

    logger.remove()
    model = SmartTurnModel()
    analyzer = new_analyzer()
    sets = {"m4": [], "m2": []}
    for u in turn_bench.utterance_set():
        sets["m4"].append((u["id"], turn_bench.read_pcm(turn_bench.wav_path(u))))
    for stem in M2_UTTS:
        path = turn_bench.BENCH_CACHE / "utts" / f"{stem}.wav"
        if path.exists():
            sets["m2"].append((stem, turn_bench.read_pcm(path)))
        else:
            print(f"missing {path} (made by bench.py / brain_bench.py)", file=sys.stderr)
    report = {}
    for which, stops in (("m4", (0.2, 0.4, 0.6)), ("m2", (0.2, 0.4))):
        results = [await compare_one(name, pcm, stop, model, analyzer)
                   for stop in stops for name, pcm in sets[which]]
        report[which] = {"summary": summarize(results), "results": results}
        print(f"{which} utterances ({len(sets[which])}):")
        for k, s in report[which]["summary"].items():
            print(f"  {k}: {s['judged']} judged pauses; verdicts flipped by dropping the pause frame "
                  f"{s['flips_pause_frame']} (max |dp| {s['max_dp_pause_frame']:.3f}); inline vs current: "
                  f"{s['flips_inline']} flipped, max |dp| {s['max_dp_inline']:.3f} {s['worst']}; "
                  f"event sequences differ: {s['event_sequences_differ'] or 'none'}")
    if args.json:
        Path(args.json).write_text(json.dumps(report, indent=1, default=str) + "\n")
    return report


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--json", help="write every pair and the summaries here")
    asyncio.run(main_async(ap.parse_args(argv)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
