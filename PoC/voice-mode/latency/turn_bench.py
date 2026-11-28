#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""End-of-turn detection: decision latency and false cut-offs per VAD stop
window and Smart Turn mode (VMP-M4, latency_bench_turn_end_detection;
README.md "Turn end").

    ./run.sh turn-end --repeat 2 --stamp S --any-load --export results/<date>-m4-turn-end   # decisions
    ./run.sh turn-end --repeat 1 --stamp S --idle-wait 600 --export results/<date>-m4-turn-end  # latency

What runs. The conductor's own detector (../conductor/turns.py
TurnDetector: Silero VAD and the Smart Turn v3 ONNX model on m4's CPU, its
worker thread, its gate / veto / off logic), in file mode: every utterance
is fed in real-time 20 ms frames, as the conductor's --input-wav feeds them,
through `process()`, with verdicts applied the moment the worker returns
them (the conductor's listener path). No talker, STT or brain: a turn
decision depends on none of them. Nothing is played and no microphone is
opened; the utterances are `say -o` WAVs.

The utterance set (UTTERANCES): requests a developer says to the Manager,
with mid-sentence pauses inserted by `say`'s `[[slnc N]]` (300, 500, 800,
1200 ms), after a word that leaves the sentence plainly unfinished
("hesitation") or after a clause that could be complete ("clause"), plus
utterances with two pauses and utterances without a pause. Each WAV is
labelled from its audio (`label()`): the true end of speech (the end of the
last 20 ms window above RMS 300, the conductor's `voiced_span`) and each
pause (a run of quiet windows of at least 0.15 s inside the speech), which
must match the inserted silences one for one.

Configurations: VAD stop 0.2 / 0.4 / 0.6 s × Smart Turn off / gate / veto.

Metrics (`analyze()`, `summarize_config()`):
- false cut-off: a turn end at a mid-sentence pause that stands (off: every
  VAD pause; gate: a "complete" verdict; veto: a provisional end that Smart
  Turn did not retract). Rate = cut pauses / all mid-sentence pauses.
- decision latency: from the true end of speech to the turn end that
  starts the reply the user hears: off at the VAD pause; gate at the
  verdict (or the silence fallback); veto at the VAD pause when Smart Turn
  confirms it, else at the fallback after the retraction.
- fallback rate: utterances whose end came only from the 3 s silence
  fallback (Smart Turn said "not done" at the true end).
- veto: retractions (at mid-sentence pauses, where they prevent a cut-off,
  and at the true end, where they cost the fallback), and each retraction's
  lag after the provisional end, against the talker's first audible audio
  0.61 s after response.create (VMP-M3): a retraction before then is heard
  by no one; it still costs the talker a started and cancelled response.
- Smart Turn's step (pause → verdict applied) and its inference time, the
  event loop's lag during inference, and the feed lag.

Validity. Turn-decision latency depends on m4's CPU (Smart Turn runs on
it), so latency counts only from runs whose m4 load before and after meet
guard.IdleThreshold (≤ 0.25 × logical CPUs, memory pressure normal) and
whose feeding kept real time (feed lag ≤ 0.1 s). Decisions (false cut-offs,
fallbacks, retractions) are a function of the audio and the models'
outputs; every configuration is run at least twice and the export says
whether the decisions were identical (`determinism()`). Where they were,
the decision results count at any load, which is recorded per run. Without
--any-load the bench waits for an idle m4 before each run (--idle-wait,
then exit 3), rejects a run outside the threshold (kept under
runs/rejected/, it still counts for decisions) and runs it again up to
--attempts times (then exit 4); a --stamp resume re-checks accepted runs.
With --any-load it runs each missing (configuration, repeat) once, at
whatever load, and keeps it (accepted or rejected for latency).

check_turn_results.py checks an export against all of this.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import statistics
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
CONDUCTOR = HERE.parent / "conductor"
sys.path.insert(0, str(CONDUCTOR))

import guard  # noqa: E402

SCHEMA = "voice-poc.latency.turn-end.v1"
BENCH_CACHE = Path(os.environ.get("LATENCY_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/latency"))
OUT = BENCH_CACHE / "turn-end"
VOICE = "Samantha"
FRAME_SECS = 0.02
LEAD_SECS = 0.5  # silence before each utterance (the conductor's file mode feeds 0.5 s first, too)
SETTLE_SECS = 0.3  # silence fed after the turn's last decision, so a late event would be seen
FALLBACK_SECS = 3.0  # the conductor's --turn-fallback-secs default
TALKER_FIRST_AUDIBLE = 0.61  # VMP-M3: response.create → first audible audio, the fastest median
MIN_PAUSE_SECS = 0.15  # a labelled pause: at least this much quiet inside the speech
VAD_STOPS = (0.2, 0.4, 0.6)
MODES = ("off", "gate", "veto")
CONFIGS = [f"vad{v}-{m}" for v in VAD_STOPS for m in MODES]
MIN_DECISION_RUNS = 2
MODE_ORDER = {"off": 0, "gate": 1, "veto": 2}  # tie-break: the fewest moving parts first
PROVISIONAL = "pause, Smart Turn may veto"  # turns.PROVISIONAL (not imported: this module is stdlib-only)

# Fixed before any run (VMP-M4): how the configuration is chosen from the results.
CRITERION = {
    "text": (
        "A configuration is eligible when (1) its false cut-off rate (cut mid-sentence pauses over all of "
        "them) is at most 0.10, (2) at most 0.10 of the utterances end only by the silence fallback, (3) no "
        "utterance's end is missed, and (4) with veto, the 90th percentile of the retraction lag is at most "
        "0.5 s (before the talker's first audible audio, 0.61 s after response.create in VMP-M3). Among the "
        "eligible, the lowest median decision latency from the true end of speech wins; medians within "
        "0.02 s are a tie, broken by the lower false cut-off rate, then the lower VAD stop, then off, gate, "
        "veto in that order. If none is eligible, the lowest false cut-off rate plus fallback rate wins; "
        "among configurations equal on that, the lowest median latency wins, compared exactly (no 0.02 s "
        "tie band), then the lower false cut-off rate, then the lower VAD stop, then off, gate, veto. The "
        "latency is the measured one (idle runs) when every configuration has an accepted run; otherwise "
        "the diagnostic one, and the choice is provisional."),
    "max_false_cutoff_rate": 0.10,
    "max_fallback_rate": 0.10,
    "max_retraction_lag_p90": 0.5,
    "tie_secs": 0.02,
    "fixed": "2026-11-03, before the first bench run",
    # The rule is choose() as it ran; only the text was corrected.
    "text_corrected": ("2026-11-03, after the runs: the no-eligible sentence said \"then the same order\"; it now "
                       "states choose()'s tie-break (exact median latency, without the 0.02 s band). The rule "
                       "itself is unchanged."),
}

# The utterance set. {N} is a pause of N ms ([[slnc N]]).
UTTERANCES = [
    # one pause after a word that leaves the sentence unfinished
    ("h300a", "hesitation", "Can you check which branch the {300} platform repo is on?"),
    ("h300b", "hesitation", "I want to look at the {300} conductor tests in the voice folder."),
    ("h300c", "hesitation", "Show me the last three commits on the {300} agents branch."),
    ("h300d", "hesitation", "Please open the file that defines the {300} turn detector."),
    ("h300e", "hesitation", "How many tests are failing in the {300} latency bench right now?"),
    ("h300f", "hesitation", "Could you tell me why the build on {300} gpu server two failed?"),
    ("h500a", "hesitation", "Find the function that schedules the {500} brain notes."),
    ("h500b", "hesitation", "What is the default value of the {500} note grace setting?"),
    ("h500c", "hesitation", "Run the unit tests for the {500} screen context module."),
    ("h500d", "hesitation", "Which pull requests are waiting for my {500} review today?"),
    ("h500e", "hesitation", "Remind me what we decided about the {500} talker deploy."),
    ("h500f", "hesitation", "Move the voice campaign milestone to the {500} next status."),
    ("h800a", "hesitation", "Can you find out who changed the {800} idle threshold?"),
    ("h800b", "hesitation", "I think the problem is in the {800} speech service."),
    ("h800c", "hesitation", "Tell me how long the brain took to {800} answer the last question."),
    ("h800d", "hesitation", "Show me where the conductor sends the {800} commit to the talker."),
    ("h800e", "hesitation", "What happens when the user speaks while the {800} note is playing?"),
    ("h800f", "hesitation", "Please compare the latency of the {800} gate and the veto."),
    ("h1200a", "hesitation", "Could you look up the {1200} context limit of the talker?"),
    ("h1200b", "hesitation", "I need the numbers from the {1200} load control run."),
    ("h1200c", "hesitation", "Why does the fake talker use the {1200} say command?"),
    ("h1200d", "hesitation", "Open the spec that describes the {1200} voice channel."),
    ("h1200e", "hesitation", "How much disk space is left on {1200} this machine?"),
    ("h1200f", "hesitation", "Start a new task to fix the {1200} flaky scheduler test."),
    # one pause after a clause that could have been the whole request
    ("c300a", "clause", "Open the milestone file {300} and show me the next steps."),
    ("c300b", "clause", "Check the build status {300} for the agents branch."),
    ("c300c", "clause", "Tell me about the latency bench {300} results from last night."),
    ("c500a", "clause", "Restart the talker {500} on gpu server two."),
    ("c500b", "clause", "Show me the diff {500} of the last commit."),
    ("c500c", "clause", "List the open issues {500} in the reprobuild repo."),
    ("c800a", "clause", "Summarize the spec {800} for the voice channel."),
    ("c800b", "clause", "Run the tests {800} in the conductor directory."),
    ("c800c", "clause", "Find the bug {800} in the barge in handling."),
    ("c1200a", "clause", "Read me the error {1200} from the last CI run."),
    ("c1200b", "clause", "Explain the change {1200} that fixed the cancel race."),
    ("c1200c", "clause", "Count the files {1200} in the latency folder."),
    # two pauses
    ("t500-800", "hesitation", "I need you to {500} look at the {800} brain protocol document."),
    ("t300-1200", "hesitation", "Can you {300} find out why the {1200} smart turn model is slow?"),
    ("t800-500", "hesitation", "Show me the {800} logs of the {500} talker container."),
    ("t1200-300", "hesitation", "What does the {1200} fallback timer do when the {300} user is silent?"),
    # no pause
    ("n1", "none", "Which branch is the platform repo on?"),
    ("n2", "none", "How are you doing today?"),
    ("n3", "none", "What time is it?"),
    ("n4", "none", "Run the conductor tests please."),
    ("n5", "none", "Show me the latest milestone status."),
    ("n6", "none", "Thanks that is all for now."),
    ("n7", "none", "Which repositories are in this workspace?"),
    ("n8", "none", "Tell me a joke about compilers."),
    ("n9", "none", "Is the talker on gpu server two running?"),
    ("n10", "none", "Open the voice channel spec."),
]


def inserted_pauses(text: str) -> list[int]:
    return [int(m) for m in re.findall(r"\{(\d+)\}", text)]


def say_text(text: str) -> str:
    return re.sub(r"\s*\{(\d+)\}\s*", r" [[slnc \1]] ", text)


def plain_text(text: str) -> str:
    return re.sub(r"\s*\{\d+\}\s*", " ", text)


def utterance_set() -> list[dict]:
    return [{"id": i, "category": c, "text": plain_text(t), "say": say_text(t), "pauses_ms": inserted_pauses(t)}
            for i, c, t in UTTERANCES]


# --------------------------------------------------------------------------
# WAVs and their labels
# --------------------------------------------------------------------------

def wav_path(u: dict) -> Path:
    digest = hashlib.sha256(f"{VOICE}\n{u['say']}".encode()).hexdigest()[:12]
    return OUT / "wavs" / f"{u['id']}-{digest}.wav"


def make_wav(u: dict) -> Path:
    path = wav_path(u)
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp = path.with_suffix(".tmp.wav")
        subprocess.run(["say", "-v", VOICE, "-o", str(tmp), "--data-format=LEI16@16000", u["say"]], check=True)
        tmp.rename(path)
    return path


def read_pcm(path: Path):
    import wave

    import numpy as np

    with wave.open(str(path), "rb") as w:
        if (w.getsampwidth(), w.getnchannels(), w.getframerate()) != (2, 1, 16000):
            raise SystemExit(f"{path}: need 16 kHz mono 16-bit PCM")
        return np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16)


def label(pcm, pauses_ms: list[int]) -> dict:
    """The true end of speech and the pauses, from the audio (20 ms windows,
    RMS 300: audio_io.voiced_span's threshold). Raises if the pauses found
    are not the inserted ones."""
    import numpy as np

    win = 320
    n = len(pcm) // win
    rms = np.sqrt((pcm[: n * win].astype(np.float32).reshape(n, win) ** 2).mean(axis=1))
    voiced = np.nonzero(rms > 300)[0]
    if not len(voiced):
        raise ValueError("no speech")
    gaps = []
    for a, b in zip(voiced[:-1], voiced[1:]):
        quiet = (b - a - 1) * FRAME_SECS
        if quiet >= MIN_PAUSE_SECS:
            gaps.append({"start": round(float(a + 1) * FRAME_SECS, 3), "end": round(float(b) * FRAME_SECS, 3),
                         "secs": round(float(quiet), 3)})
    if len(gaps) != len(pauses_ms):
        raise ValueError(f"found {len(gaps)} pauses {gaps}, inserted {pauses_ms}")
    for g, ms in zip(gaps, pauses_ms):
        if not (ms / 1000 - 0.06 <= g["secs"] <= ms / 1000 + 0.15):
            raise ValueError(f"pause of {g['secs']} s where {ms} ms were inserted")
        g["inserted_ms"] = ms
    return {"speech_start": round(float(voiced[0]) * FRAME_SECS, 3), "true_end": round(float(voiced[-1] + 1) * FRAME_SECS, 3),
            "secs": round(len(pcm) / 16000, 3), "pauses": gaps}


def prepare() -> list[dict]:
    """The utterance set with its WAVs and labels."""
    out = []
    for u in utterance_set():
        path = make_wav(u)
        pcm = read_pcm(path)
        out.append(dict(u, wav=str(path), sha256=hashlib.sha256(path.read_bytes()).hexdigest(),
                        labels=label(pcm, u["pauses_ms"])))
    return out


# --------------------------------------------------------------------------
# one run: every utterance through one configuration
# --------------------------------------------------------------------------

def parse_config(name: str) -> tuple[float, str]:
    m = re.fullmatch(r"vad([0-9.]+)-(off|gate|veto)", name)
    if not m:
        raise ValueError(f"configuration {name!r}: vad<stop>-<off|gate|veto>")
    return float(m.group(1)), m.group(2)


class LagProbe:
    """How late the event loop wakes a 5 ms sleep: its lag, timestamped."""

    def __init__(self):
        self.samples = []
        self.task = None

    async def _run(self):
        import asyncio

        while True:
            t = time.perf_counter()
            await asyncio.sleep(0.005)
            self.samples.append((time.time(), time.perf_counter() - t - 0.005))

    def start(self):
        import asyncio

        self.task = asyncio.create_task(self._run())

    def take(self):
        s, self.samples = self.samples, []
        return s

    async def stop(self):
        import asyncio
        import contextlib

        self.task.cancel()
        with contextlib.suppress(asyncio.CancelledError):
            await self.task


def _event_record(e, frame):
    kind, t = e[0], e[1]
    rec = {"kind": kind, "t": round(t, 4), "frame": frame}
    if kind in ("turn_complete", "turn_confirmed", "retracted"):
        rec["how"] = e[2]
    elif kind == "pause":
        rec["eos"] = round(e[2], 4)
    elif kind in ("judging", "verdict"):
        j = e[2]
        rec["seq"] = j["seq"]
        if kind == "verdict":
            rec.update({k: (round(j[k], 6) if isinstance(j[k], float) else j[k])
                        for k in ("p", "complete", "secs", "outcome", "error", "submitted", "started", "arrived")
                        if k in j})
    return rec


async def run_utterance(u: dict, vad: float, mode: str, model, worker, probe: LagProbe) -> dict:
    """Feed one utterance in real time through a fresh TurnDetector; its events, timed."""
    import asyncio

    import numpy as np
    from turns import TurnDetector

    pcm = read_pcm(Path(u["wav"]))
    det = TurnDetector(vad_stop_secs=vad, mode=mode, model=model, worker=worker, fallback_secs=FALLBACK_SECS)
    events = []
    det.listener = lambda j: events.extend(_event_record(e, det.frame_no) for e in det.apply(j))
    lead = int(LEAD_SECS / FRAME_SECS)
    frames = [bytes(640)] * lead
    clip = np.pad(pcm, (0, (-len(pcm)) % 320))
    frames += [clip[i:i + 320].tobytes() for i in range(0, len(clip), 320)]
    labels = u["labels"]
    end_frame = lead + round(labels["true_end"] / FRAME_SECS)  # frames fed when the last voiced window ends
    marks = {}
    probe.take()
    t0 = time.monotonic()
    feed_lag = 0.0
    n = 0
    tail = 0
    max_tail = int((FALLBACK_SECS + 1.5) / FRAME_SECS)
    while True:
        frame = frames[n] if n < len(frames) else bytes(640)
        n += 1
        for e in await det.process(frame):
            events.append(_event_record(e, det.frame_no))
        delay = t0 + n * FRAME_SECS - time.monotonic()
        if delay > 0:
            await asyncio.sleep(delay)
        else:
            feed_lag = max(feed_lag, -delay)
        if n == end_frame:
            marks["true_end"] = time.time()
        if n >= max(len(frames), end_frame):
            tail += 1
            last = max((e["t"] for e in events), default=0.0)
            settled = not det.busy and det.pending is None and all("applied" in j for j in det.judgements)
            if (settled and time.time() - last >= SETTLE_SECS) or tail >= max_tail:
                break
    # Judgements still in flight (a timed-out tail) are waited for, so none is lost.
    for _ in range(200):
        if all("applied" in j for j in det.judgements):
            break
        await asyncio.sleep(0.01)
    lags = probe.take()
    windows = [(j["submitted"], j.get("applied", time.time())) for j in det.judgements]
    during = [lag for t, lag in lags if any(a <= t <= b for a, b in windows)]
    return {"utt": u["id"], "t0_frame": lead, "frames": n, "true_end_t": round(marks["true_end"], 4),
            "true_end_frame": end_frame, "events": events, "feed_lag": round(feed_lag, 4),
            "loop_lag_max": round(max((x for _, x in lags), default=0.0), 4),
            "loop_lag_max_inference": round(max(during, default=0.0), 4), "loop_lag_inference_samples": len(during)}


async def run_config(name: str, utts: list[dict], model, worker) -> list[dict]:
    vad, mode = parse_config(name)
    probe = LagProbe()
    probe.start()
    try:
        return [await run_utterance(u, vad, mode, model if mode != "off" else None,
                                    worker if mode != "off" else None, probe) for u in utts]
    finally:
        await probe.stop()


# --------------------------------------------------------------------------
# analysis (pure: also the checker's)
# --------------------------------------------------------------------------

def _pos(frame: int, rec: dict) -> float:
    """Audio position (s from the clip's start) after `frame` frames."""
    return round((frame - rec["t0_frame"]) * FRAME_SECS, 4)


def analyze(labels: dict, rec: dict) -> dict:
    """One utterance's turn decisions, from its events and labels.

    A decision is a turn end ("turn_complete"); its position is that of the
    VAD pause that led to it (the fallback's own). A decision before the true
    end of speech is at the mid-sentence pause that began last before it."""
    true_end = labels["true_end"]
    pauses = labels["pauses"]
    decisions, last_pause, judged = [], None, {}
    for e in rec["events"]:
        k = e["kind"]
        if k == "pause":
            last_pause = e
        elif k == "judging":
            judged[e["seq"]] = _pos(e["frame"], rec)
        elif k == "turn_complete":
            src = last_pause if e["how"] != "silence fallback" and last_pause is not None else e
            decisions.append({"t": e["t"], "how": e["how"], "pos": _pos(src["frame"], rec),
                              "provisional": e["how"] == PROVISIONAL, "status": "final"})
            if decisions[-1]["provisional"]:
                decisions[-1]["status"] = "pending"
        elif k in ("turn_confirmed", "retracted"):
            d = next((d for d in reversed(decisions) if d["status"] == "pending"), None)
            if d is not None:
                d["status"] = "confirmed" if k == "turn_confirmed" else "retracted"
                d["resolved_t"] = e["t"]
                d["resolved_how"] = e["how"]
    for d in decisions:
        d["at"] = "end" if d["pos"] >= true_end - 1e-9 else "mid"
        if d["at"] == "mid":
            starts = [i for i, p in enumerate(pauses) if p["start"] <= d["pos"]]
            d["pause"] = starts[-1] if starts else None
    stands = [d for d in decisions if d["status"] in ("final", "confirmed")]
    per_pause = []
    vad_pauses = [_pos(e["frame"], rec) for e in rec["events"] if e["kind"] == "pause"]
    for i, p in enumerate(pauses):
        here = [d for d in decisions if d["at"] == "mid" and d.get("pause") == i]
        nxt = pauses[i + 1]["start"] if i + 1 < len(pauses) else true_end
        if any(d["status"] in ("final", "confirmed") for d in here):
            outcome = "cut"
        elif any(d["status"] == "retracted" for d in here):
            outcome = "vetoed"
        elif any(p["start"] <= x < nxt for x in vad_pauses):
            outcome = "held"  # the VAD paused, Smart Turn said not done
        else:
            outcome = "no pause"  # shorter than the VAD's stop window
        per_pause.append({"i": i, "inserted_ms": p["inserted_ms"], "outcome": outcome})
    end = next((d for d in stands if d["at"] == "end"), None)
    retractions = [{"at": d["at"], "lag": round(d["resolved_t"] - d["t"], 4), "how": d["resolved_how"]}
                   for d in decisions if d["status"] == "retracted"]
    verdicts = [e for e in rec["events"] if e["kind"] == "verdict"]
    steps = [round(e["t"] - e["submitted"], 4) for e in verdicts if "submitted" in e]
    return {
        "utt": rec["utt"],
        "pauses": per_pause,
        "cut": sum(p["outcome"] == "cut" for p in per_pause),
        "end": None if end is None else {
            "latency": round(end["t"] - rec["true_end_t"], 4),
            "how": end["how"] if end["how"] != PROVISIONAL else "pause (veto)",
            "confirmed_after": round(end["resolved_t"] - end["t"], 4) if "resolved_t" in end else None,
            "fallback": end["how"] == "silence fallback"},
        "retractions": retractions,
        "verdicts": [{"seq": e["seq"], "p": e.get("p"), "complete": e.get("complete"), "outcome": e.get("outcome"),
                      "pos": judged.get(e["seq"])} for e in verdicts],
        "smart_turn_steps": steps,
        "inference_secs": [e["secs"] for e in verdicts if "secs" in e],
    }


def _q(values, q):
    values = sorted(values)
    if not values:
        return None
    k = (len(values) - 1) * q
    lo = int(k)
    hi = min(lo + 1, len(values) - 1)
    return round(values[lo] + (values[hi] - values[lo]) * (k - lo), 4)


def summarize_config(analyses: list[dict]) -> dict:
    """Decisions and latency over one run's utterances."""
    pauses = [p for a in analyses for p in a["pauses"]]
    by_len = {}
    for p in pauses:
        b = by_len.setdefault(str(p["inserted_ms"]), {"pauses": 0, "cut": 0})
        b["pauses"] += 1
        b["cut"] += p["outcome"] == "cut"
    ends = [a["end"] for a in analyses if a["end"] is not None]
    lat = [e["latency"] for e in ends]
    rets = [r for a in analyses for r in a["retractions"]]
    lags = [r["lag"] for r in rets]
    steps = [s for a in analyses for s in a["smart_turn_steps"]]
    infer = [s for a in analyses for s in a["inference_secs"]]
    with_pauses = [a for a in analyses if a["pauses"]]
    return {
        "utterances": len(analyses),
        "mid_pauses": len(pauses),
        "cut": sum(p["outcome"] == "cut" for p in pauses),
        "false_cutoff_rate": round(sum(p["outcome"] == "cut" for p in pauses) / len(pauses), 4) if pauses else None,
        "pause_outcomes": {k: sum(p["outcome"] == k for p in pauses) for k in ("cut", "vetoed", "held", "no pause")},
        "by_pause_ms": by_len,
        "utterances_cut": sum(a["cut"] > 0 for a in with_pauses),
        "utterances_with_pauses": len(with_pauses),
        "missed_end": sum(a["end"] is None for a in analyses),
        "fallback": sum(e["fallback"] for e in ends),
        "fallback_rate": round(sum(e["fallback"] for e in ends) / len(analyses), 4) if analyses else None,
        "latency": {"n": len(lat), "median": _q(lat, 0.5), "p90": _q(lat, 0.9), "min": _q(lat, 0.0),
                    "max": _q(lat, 1.0), "mean": round(statistics.fmean(lat), 4) if lat else None,
                    "median_without_fallback": _q([e["latency"] for e in ends if not e["fallback"]], 0.5)},
        "retractions": {"n": len(rets), "mid": sum(r["at"] == "mid" for r in rets),
                        "end": sum(r["at"] == "end" for r in rets),
                        "by_speech": sum(r["how"] == "speech resumed" for r in rets),
                        "lag_median": _q(lags, 0.5), "lag_p90": _q(lags, 0.9), "lag_max": _q(lags, 1.0),
                        "after_talker_first_audible": sum(x > TALKER_FIRST_AUDIBLE for x in lags)},
        "smart_turn_step": {"n": len(steps), "median": _q(steps, 0.5), "p90": _q(steps, 0.9), "max": _q(steps, 1.0)},
        "inference_secs": {"median": _q(infer, 0.5), "p90": _q(infer, 0.9), "max": _q(infer, 1.0)},
    }


def signature(analysis: dict) -> dict:
    """What must repeat for decisions to be deterministic: every pause's
    outcome, how the end was decided, which turn ends were retracted, and
    every verdict (complete or not; p to 3 decimals)."""
    return {"pauses": [p["outcome"] for p in analysis["pauses"]],
            "end": None if analysis["end"] is None else analysis["end"]["how"],
            "retractions": [(r["at"], r["how"]) for r in analysis["retractions"]],
            "verdicts": [(v["complete"], None if v["p"] is None else round(v["p"], 3)) for v in analysis["verdicts"]]}


def determinism(runs_by_config: dict) -> dict:
    """Per configuration: did every run make the same decisions on every utterance?"""
    out = {}
    for name, runs in runs_by_config.items():
        sigs = [{a["utt"]: signature(a) for a in r["analyses"]} for r in runs]
        differ = sorted({u for s in sigs[1:] for u in s if s[u] != sigs[0].get(u)} |
                        {u for s in sigs[1:] for u in sigs[0] if u not in s})
        dp = 0.0
        for s in sigs[1:]:
            for u, sig in s.items():
                for (_, a), (_, b) in zip(sig["verdicts"], sigs[0].get(u, {}).get("verdicts", [])):
                    if a is not None and b is not None:
                        dp = max(dp, abs(a - b))
        out[name] = {"runs": len(runs), "identical": len(runs) >= MIN_DECISION_RUNS and not differ,
                     "differing_utterances": differ, "max_p_difference": round(dp, 4)}
    return out


# A measured stall counts as one when it is longer than the feed lag m4's
# idle rule allows (guard.IdleThreshold.feed_lag_max): below it, the feeding
# kept real time by the definition every m4 run is held to.
STALL_MIN_SECS = guard.IdleThreshold().feed_lag_max


def _stale_verdicts(rec: dict) -> dict:
    """seq -> (judging event, verdict event, the "resumed" event between
    them) for each verdict of a record that went stale because speech resumed
    before it arrived."""
    events = rec.get("events") or []
    out = {}
    for i, e in enumerate(events):
        if e.get("kind") != "verdict" or not str(e.get("outcome", "")).startswith("stale: speech resumed"):
            continue
        judging = next((x for x in events[:i] if x.get("kind") == "judging" and x.get("seq") == e.get("seq")), None)
        if judging is None:
            continue
        j = events.index(judging)
        resumed = next((x for x in events[j:i] if x.get("kind") in ("resumed", "retracted")
                        and (x.get("kind") == "resumed" or x.get("how") == "speech resumed")), None)
        out[e["seq"]] = (judging, e, resumed)
    return out


def _pause_of(pos, pauses):
    """The labelled pause a position belongs to (analyze()'s attribution)."""
    starts = [i for i, p in enumerate(pauses) if p["start"] <= pos]
    return starts[-1] if starts else None


def explain_by_stall(runs: list[dict], utt: str, labels: dict) -> dict:
    """Whether a disagreement between the runs of one configuration on one
    utterance is explained by a measured event-loop stall (the operator's
    answer to Q1, decided 2026-11-07 by Zahary Karadjov; m1-mini mode only).

    It is, exactly when every condition below holds, from what each run's
    record carries (its events with their wall times and frame numbers, its
    feed lag and its loop lag during inference):
    1. Smart Turn said the same thing in every run: the same verdicts (seq,
       complete or not) at the same audio positions, and, up to the last
       verdict that went stale, the same probability (to 3 decimals): the
       model got the same audio and gave the same answer; only when it
       arrived differs. A later verdict's probability may differ, because a
       pause held instead of cut leaves more of the turn in the audio the
       next judgement gets; its outcome (complete or not) may not.
    2. The runs split into stalled runs and the rest. In a stalled run one or
       more verdicts went stale because speech resumed before they arrived,
       where the same verdict was applied in the other runs; the other runs
       (at least one) agree with each other exactly.
    3. Each stalled run differs from the others only at the pauses those
       stale verdicts judged (the same end, the same retractions).
    4. For each stale verdict:
       a. the run's event loop stalled: the loop lag measured during this
          utterance's judgements, and the utterance's feed lag, both exceed
          STALL_MIN_SECS (m4's feed lag limit);
       b. the stall falls in this verdict's window: between the judgement's
          submission and the resumed speech, frame feeding fell behind real
          time by more than STALL_MIN_SECS (wall time elapsed minus the
          frames fed × 20 ms; frames are fed every 20 ms while the loop keeps
          up). The loop's lag samples are not timestamped in the export, so
          this is the evidence that places the stall inside the window;
       c. the verdict missed by less than the stall: it arrived after speech
          resumed by less than the measured loop stall;
       d. without the stall it would have been in time: in every other run
          the same judgement took less time (submission to arrival) than
          speech took to resume in the stalled run.
    Anything else (a different verdict, a difference elsewhere, a stall too
    short or outside the window, no stall recorded) is unexplained, and the
    determinism rule fails as before.

    Returns {"explained": bool, "why": [reasons it is not], "stalls": [one
    per stale verdict: run, seq, pause, its numbers]}."""
    why, stalls = [], []
    recs = {r["name"]: next((x for x in r.get("records") or [] if x.get("utt") == utt), None) for r in runs}
    analyses = {r["name"]: next((a for a in r.get("analyses") or [] if a["utt"] == utt), None) for r in runs}
    if any(v is None for v in recs.values()) or any(v is None for v in analyses.values()):
        return {"explained": False, "why": [f"{utt}: not in every run"], "stalls": []}

    stale = {n: _stale_verdicts(recs[n]) for n in recs}
    last_stale = max((s for st in stale.values() for s in st), default=0)

    def verdicts(a):
        return [(v["seq"], v["complete"], v["pos"], (None if v["p"] is None else round(v["p"], 3))
                 if v["seq"] <= last_stale else "after") for v in a["verdicts"]]

    first = next(iter(analyses.values()))
    if any(verdicts(a) != verdicts(first) for a in analyses.values()):
        why.append(f"{utt}: Smart Turn's verdicts differ between the runs (not only their timing)")
    stalled = {n: {s: v for s, v in st.items() if any(s not in stale[m] for m in recs if m != n)}
               for n, st in stale.items()}
    stalled = {n: st for n, st in stalled.items() if st}
    others = [n for n in recs if n not in stalled]
    if not stalled:
        why.append(f"{utt}: no run had a verdict go stale that the other runs applied")
    if not others:
        why.append(f"{utt}: no run without a stale verdict to compare with")
    if why:
        return {"explained": False, "why": why, "stalls": []}
    ref = signature(analyses[others[0]])
    for n in others[1:]:
        if signature(analyses[n]) != ref:
            why.append(f"{utt}: the runs without a stale verdict ({others[0]}, {n}) disagree too")
    pauses = labels["pauses"]
    for n, st in stalled.items():
        rec, sig = recs[n], signature(analyses[n])
        judged = {_pause_of(next(v["pos"] for v in analyses[n]["verdicts"] if v["seq"] == s), pauses) for s in st}
        if sig["end"] != ref["end"] or sig["retractions"] != ref["retractions"]:
            why.append(f"{n}/{utt}: the end or the retractions differ, not only the judged pauses")
        diff = {i for i, (a, b) in enumerate(zip(sig["pauses"], ref["pauses"])) if a != b}
        if len(sig["pauses"]) != len(ref["pauses"]) or not diff <= judged:
            why.append(f"{n}/{utt}: pauses {sorted(diff - judged)} differ, which no stale verdict judged")
        stall, feed = rec.get("loop_lag_max_inference"), rec.get("feed_lag")
        for s, (judging, verdict, resumed) in sorted(st.items()):
            where = f"{n}/{utt} verdict {s}"
            if resumed is None or not all(isinstance(x, (int, float)) for x in
                                          (verdict.get("submitted"), verdict.get("arrived"), resumed.get("t"))):
                why.append(f"{where}: the resumed speech or the verdict's times are not recorded")
                continue
            to_resume = resumed["t"] - verdict["submitted"]
            late = verdict["arrived"] - resumed["t"]
            behind = to_resume - (resumed["frame"] - judging["frame"]) * FRAME_SECS
            other_steps = []
            for m in others:
                v = next((x for x in recs[m]["events"] if x.get("kind") == "verdict" and x.get("seq") == s), None)
                if v is not None and isinstance(v.get("arrived"), (int, float)) and isinstance(v.get("submitted"),
                                                                                              (int, float)):
                    other_steps.append(round(v["arrived"] - v["submitted"], 4))
            item = {"run": n, "seq": s, "pause": _pause_of(next(v["pos"] for v in analyses[n]["verdicts"]
                                                                if v["seq"] == s), pauses),
                    "loop_stall": stall, "feed_lag": feed, "feed_behind_in_window": round(behind, 4),
                    "step": round(verdict["arrived"] - verdict["submitted"], 4), "speech_resumed_after": round(to_resume, 4),
                    "late_by": round(late, 4), "inference_secs": verdict.get("secs"), "other_runs_steps": other_steps}
            stalls.append(item)
            if not (isinstance(stall, (int, float)) and stall > STALL_MIN_SECS
                    and isinstance(feed, (int, float)) and feed > STALL_MIN_SECS):
                why.append(f"{where}: no event-loop stall over {STALL_MIN_SECS} s recorded (loop lag {stall}, "
                           f"feed lag {feed})")
                continue
            if behind <= STALL_MIN_SECS:
                why.append(f"{where}: feeding fell only {behind:.3f} s behind between the judgement and the resumed "
                           "speech, so the stall is not shown inside this verdict's window")
            if not 0 < late < stall:
                why.append(f"{where}: the verdict was {late:.3f} s late, not less than the {stall:.3f} s stall")
            if not other_steps or max(other_steps) >= to_resume:
                why.append(f"{where}: the other runs' step for this judgement ({other_steps}) would not have been in "
                           f"time either (speech resumed {to_resume:.3f} s after it)")
    return {"explained": not why, "why": why, "stalls": stalls}


def stall_explanations(runs: list[dict], determinism_table: dict, utterances: list[dict]) -> dict:
    """explain_by_stall for every utterance whose decisions differ, per
    configuration (runs with their analyses). {config: {utt: explanation}}."""
    labels = {u["id"]: u["labels"] for u in utterances if "labels" in u}
    out = {}
    for name, d in determinism_table.items():
        rs = [r for r in runs if r.get("config") == name]
        for utt in d.get("differing_utterances") or []:
            out.setdefault(name, {})[utt] = (explain_by_stall(rs, utt, labels[utt]) if utt in labels else
                                            {"explained": False, "why": [f"{utt}: no labels"], "stalls": []})
    return out


# --------------------------------------------------------------------------
# validity and the export
# --------------------------------------------------------------------------

def run_reasons(run: dict, threshold: guard.IdleThreshold) -> list[str]:
    """Why a run's latency does not count (guard.IdleThreshold's conductor-host part, and feed lag)."""
    out = threshold.host_reasons(run.get("load_before"), "before") + threshold.host_reasons(run.get("load_after"), "after")
    # On m1-mini (guard.EverydayThreshold) the load and feed lag must be recorded, with no limit.
    return out + threshold.feed_lag_reasons(run.get("feed_lag_max"), prefix="")


def config_rows(runs: list[dict]) -> dict:
    """Decision and latency summaries per configuration from the runs (with analyses)."""
    by = {}
    for r in runs:
        by.setdefault(r["config"], []).append(r)
    det = determinism(by)
    rows = {}
    for name in CONFIGS:
        rs = sorted(by.get(name, []), key=lambda r: (r["repeat"], r.get("attempt", 1)))
        if not rs:
            continue
        decisions = summarize_config(rs[0]["analyses"])
        accepted = [r for r in rs if r["accepted"]]
        lat_runs = accepted or rs
        pooled = summarize_config([a for r in lat_runs for a in r["analyses"]])
        rows[name] = {
            "vad_stop": parse_config(name)[0], "mode": parse_config(name)[1],
            "runs": len(rs), "accepted_runs": len(accepted),
            "decisions_deterministic": det[name]["identical"],
            "decisions": {k: decisions[k] for k in ("utterances", "mid_pauses", "cut", "false_cutoff_rate",
                                                    "pause_outcomes", "by_pause_ms", "utterances_cut",
                                                    "utterances_with_pauses", "missed_end", "fallback",
                                                    "fallback_rate", "retractions")},
            "latency_status": "measured" if accepted else "diagnostic",
            "latency": pooled["latency"], "smart_turn_step": pooled["smart_turn_step"],
            "inference_secs": pooled["inference_secs"],
            "latency_loads": [r["load_before"]["loadavg"][0] for r in lat_runs if r.get("load_before")],
            "loop_lag_max_inference": max((r["loop_lag_max_inference"] for r in lat_runs), default=None),
            "feed_lag_max": max((r["feed_lag_max"] for r in lat_runs), default=None),
        }
    return {"rows": rows, "determinism": det}


def choose(rows: dict, complete_latency: bool, everyday: bool = False) -> dict:
    """The CRITERION applied to the rows."""
    c = CRITERION

    def eligible(name):
        r = rows[name]
        d = r["decisions"]
        why = []
        if d["false_cutoff_rate"] is None or d["false_cutoff_rate"] > c["max_false_cutoff_rate"]:
            why.append(f"false cut-off rate {d['false_cutoff_rate']}")
        if d["fallback_rate"] is None or d["fallback_rate"] > c["max_fallback_rate"]:
            why.append(f"fallback rate {d['fallback_rate']}")
        if d["missed_end"]:
            why.append(f"{d['missed_end']} missed ends")
        lag = d["retractions"]["lag_p90"]
        if r["mode"] == "veto" and lag is not None and lag > c["max_retraction_lag_p90"]:
            why.append(f"retraction lag p90 {lag}")
        if r["latency"]["median"] is None:
            why.append("no latency")
        return why

    reasons = {n: eligible(n) for n in rows}
    ok = [n for n in rows if not reasons[n]]

    def order(n):
        r = rows[n]
        return (r["decisions"]["false_cutoff_rate"], r["vad_stop"], MODE_ORDER[r["mode"]])

    if ok:
        best = min(rows[n]["latency"]["median"] for n in ok)
        tied = [n for n in ok if rows[n]["latency"]["median"] <= best + c["tie_secs"] + 1e-9]
        pick = min(tied, key=order)
        how = "eligible, lowest median latency"
    else:
        def bad(n):
            d = rows[n]["decisions"]
            return (d["false_cutoff_rate"] or 1) + (d["fallback_rate"] or 1)

        least = min(bad(n) for n in rows)
        pick = min((n for n in rows if abs(bad(n) - least) < 1e-9), key=lambda n: (rows[n]["latency"]["median"] or 99,
                                                                                  *order(n)))
        how = "none eligible: lowest false cut-off + fallback rate"
    return {"config": pick, "how": how, "eligible": ok, "ineligible": {n: w for n, w in reasons.items() if w},
            "provisional": not complete_latency,
            "latency_basis": ("measured (everyday-use runs on m1-mini)" if everyday else "measured (idle runs)")
            if complete_latency else "diagnostic (runs above the idle threshold)"}


def build_export(runs: list[dict], utts: list[dict], meta: dict, threshold: guard.IdleThreshold) -> dict:
    for r in runs:
        r["reasons"] = run_reasons(r, threshold)
        r["accepted"] = not r["reasons"]
    table = config_rows(runs)
    rows = table["rows"]
    complete_latency = all(rows.get(n, {}).get("accepted_runs") for n in CONFIGS)
    complete_decisions = all(rows.get(n, {}).get("runs", 0) >= MIN_DECISION_RUNS for n in CONFIGS)
    return {
        "schema": SCHEMA, "meta": meta, "criterion": CRITERION, "threshold": threshold.as_dict(),
        "host_mode": "m1-mini" if isinstance(threshold, guard.EverydayThreshold) else "m4",
        "configs": CONFIGS, "utterances": utts,
        "runs": runs,
        "determinism": table["determinism"],
        "rows": rows,
        "status": {"decisions": "complete" if complete_decisions else "incomplete",
                   "deterministic": all(table["determinism"].get(n, {}).get("identical") for n in CONFIGS),
                   "latency": "measured" if complete_latency else "blocked"},
        "choice": choose(rows, complete_latency, isinstance(threshold, guard.EverydayThreshold))
        if len(rows) == len(CONFIGS) else None,
    }


def _f(v, digits=2):
    return "–" if v is None else f"{v:.{digits}f}"


def markdown(export: dict, stem: str) -> str:
    rows, st, ch = export["rows"], export["status"], export["choice"]
    loads = [r["load_before"]["loadavg"][0] for r in export["runs"] if r.get("load_before")]
    acc = [r for r in export["runs"] if r["accepted"]]
    everyday = export.get("host_mode") == "m1-mini"
    lines = [
        "# End-of-turn detection (VMP-M4)", "",
        f"Bench `{export['meta'].get('stamp')}` on {export['meta'].get('host')}, exported "
        f"{export['meta'].get('generated')}. Generated by `turn_bench.py` from `{Path(stem).name}.json`; "
        f"`check_turn_results.py{' --host-mode m1-mini' if everyday else ''}` recomputes every number here.", ""]
    if everyday:
        lines += [f"**{guard.EVERYDAY_LABEL}**", ""]
    lines += [
        "## Validity", "",
        (f"- {len(export['runs'])} runs (one configuration over all {len(export['utterances'])} utterances each), "
         f"{len(acc)} with their load, memory pressure and feed lag recorded (m1-mini everyday mode: no load "
         "limit; a run is discarded only when it fails outright). m1-mini load before the runs: "
         f"{_f(min(loads, default=None))}–{_f(max(loads, default=None))}; memory pressure before / after: "
         + ", ".join(sorted({f"{(r.get('load_before') or {}).get('memory_pressure')}/"
                             f"{(r.get('load_after') or {}).get('memory_pressure')}" for r in export["runs"]}))
         + "." if everyday else
         f"- {len(export['runs'])} runs (one configuration over all {len(export['utterances'])} utterances each), "
         f"{len(acc)} within the idle threshold (m4 1-min load ≤ "
         f"{export['threshold']['load_fraction']} × CPUs before and after, memory pressure normal, feed lag ≤ "
         f"{export['threshold']['feed_lag_max']} s). m4 load before the runs: "
         f"{_f(min(loads, default=None))}–{_f(max(loads, default=None))}."),
        f"- Decisions: {st['decisions']}; identical in every run of every configuration: "
        f"{'yes' if st['deterministic'] else 'NO'} (determinism below). Decisions are a function of the audio "
        "and the models' outputs, so where they repeat they count at any load.",
        f"- Latency: **{st['latency']}**. " + (
            "Every configuration has completed runs with their load recorded; the latency columns are everyday-use "
            "figures from all of them (the load of each run is in the Runs table)."
            if st["latency"] == "measured" and everyday else
            "Every configuration has a run within the idle threshold; the latency columns are from those runs."
            if st["latency"] == "measured" else
            "Not every configuration has a run within the idle threshold: the latency columns of those without one "
            "are diagnostic (marked), from runs above it, and the choice below is provisional."), "",
        "## Decisions and latency per configuration", "",
        "Latency: true end of speech → the turn end that starts the reply the user hears (s). "
        "Cut-offs: mid-sentence pauses where the turn ended and stayed ended.", "",
        "| Configuration | false cut-offs | 300 / 500 / 800 / 1200 ms | fallback ends | latency median | p90 | "
        "max | latency | Smart Turn step median | retractions (mid / end) | retraction lag p90 | deterministic |",
        "|-|-|-|-|-|-|-|-|-|-|-|-|"]
    for n in export["configs"]:
        r = rows.get(n)
        if r is None:
            lines.append(f"| {n} | – | – | – | – | – | – | – | – | – | – | – |")
            continue
        d, lat = r["decisions"], r["latency"]
        bp = " / ".join(f"{d['by_pause_ms'].get(k, {}).get('cut', 0)}/{d['by_pause_ms'].get(k, {}).get('pauses', 0)}"
                        for k in ("300", "500", "800", "1200"))
        rt = d["retractions"]
        lines.append(
            f"| {n} | {d['cut']}/{d['mid_pauses']} ({_f(100 * d['false_cutoff_rate'], 0)} %) | {bp} | "
            f"{d['fallback']}/{d['utterances']} | {_f(lat['median'])} | {_f(lat['p90'])} | {_f(lat['max'])} | "
            f"{r['latency_status']} | {_f(r['smart_turn_step']['median'], 3)} | "
            f"{rt['mid']} / {rt['end']} | {_f(rt['lag_p90'], 3)} | {'yes' if r['decisions_deterministic'] else 'no'} |")
    lines += ["", "## Determinism", "",
              "| Configuration | runs | identical | differing utterances | max Smart Turn p difference |",
              "|-|-|-|-|-|"]
    for n in export["configs"]:
        d = export["determinism"].get(n)
        if d:
            lines.append(f"| {n} | {d['runs']} | {'yes' if d['identical'] else 'no'} | "
                         f"{', '.join(d['differing_utterances']) or '–'} | {d['max_p_difference']:.4f} |")
    crit = export["criterion"]
    lines += ["", "## Choice", "", f"Criterion (fixed {crit['fixed']}): {crit['text']}", ""]
    if crit.get("text_corrected"):
        lines += [f"Text corrected {crit['text_corrected']}", ""]
    if ch:
        lines += [f"**Chosen: {ch['config']}** ({ch['how']}; latency {ch['latency_basis']}"
                  f"{'; PROVISIONAL until the idle runs land' if ch['provisional'] else ''}).", "",
                  f"Eligible: {', '.join(ch['eligible']) or 'none'}.", ""]
        for n, why in ch["ineligible"].items():
            lines.append(f"- {n}: {'; '.join(why)}")
    lines += ["", "## Runs", "",
              f"| Run | config | repeat | attempt | {'m1-mini' if everyday else 'm4'} load before / after | "
              + ("memory pressure before / after | " if everyday else "") + "feed lag | "
              "loop lag max during inference | latency counts |", "|-|-|-|-|-|-|-|-|" + ("-|" if everyday else "")]
    for r in export["runs"]:
        mem = (f"{r['load_before'].get('memory_pressure')} / {r['load_after'].get('memory_pressure')} | "
               if everyday else "")
        lines.append(f"| {r['name']} | {r['config']} | {r['repeat']} | {r.get('attempt', 1)} | "
                     f"{_f(r['load_before']['loadavg'][0])} / {_f(r['load_after']['loadavg'][0])} | {mem}"
                     f"{_f(r['feed_lag_max'], 3)} | {_f(r['loop_lag_max_inference'], 3)} | "
                     f"{'yes' if r['accepted'] else 'no: ' + '; '.join(r['reasons'])} |")
    return "\n".join(lines) + "\n"


def write_export(export: dict, stem: Path) -> tuple[Path, Path]:
    stem = Path(stem)
    stem.parent.mkdir(parents=True, exist_ok=True)
    js, md = stem.with_suffix(".json"), stem.with_suffix(".md")
    # One run per line (bench.dump_results), as the latency export is: indented, the
    # raw events of 18 runs exceed the repository's 1 MB file limit (check-added-large-files).
    from bench import dump_results

    js.write_text(dump_results(export))
    md.write_text(markdown(export, str(stem)))
    return md, js


# --------------------------------------------------------------------------
# the bench
# --------------------------------------------------------------------------

def run_files(stamp: str) -> list[Path]:
    runs = OUT / "runs"
    return sorted(runs.glob(f"{stamp}-*.json")) + sorted((runs / "rejected").glob(f"{stamp}-*.json"))


def load_runs(stamp: str, utts: list[dict]) -> list[dict]:
    labels = {u["id"]: u["labels"] for u in utts}
    out = []
    for f in run_files(stamp):
        r = json.loads(f.read_text())
        r["analyses"] = [analyze(labels[x["utt"]], x) for x in r["records"]]
        out.append(r)
    return out


def last_attempt(name: str) -> int:
    n = 0
    for f in (OUT / "runs" / "rejected").glob(f"{name}-a*.json"):
        m = re.fullmatch(re.escape(name) + r"-a(\d+)", f.stem)
        if m:
            n = max(n, int(m.group(1)))
    return n


class HostsBusy(RuntimeError):
    pass


def wait_until_idle(args, threshold) -> dict:
    started, last_print = time.time(), None
    while True:
        host = guard.host_load()
        stop = threshold.stop_reasons(host)
        if stop:
            raise HostsBusy("; ".join(stop))
        reasons = threshold.host_reasons(host, "now")
        if not reasons:
            return host
        waited = time.time() - started
        if waited > args.idle_wait:
            raise HostsBusy(f"not idle after {waited:.0f} s: {'; '.join(reasons)}")
        if last_print is None or time.time() - last_print >= 60:
            print(f"    waiting for idle ({waited:.0f}s): {'; '.join(reasons)}", flush=True)
            last_print = time.time()
        time.sleep(15)


def one_run(args, name, k, attempt, utts, model, worker, before) -> dict:
    import asyncio

    started = time.time()
    records = asyncio.run(run_config(name, utts, model, worker))
    run = {"name": f"{args.stamp}-{name}-r{k}", "stamp": args.stamp, "config": name, "repeat": k, "attempt": attempt,
           "started": round(started, 3), "wall": round(time.time() - started, 2), "load_before": before,
           "detector_sha256": hashlib.sha256((CONDUCTOR / "turns.py").read_bytes()).hexdigest(),
           "load_after": guard.host_load(), "feed_lag_max": max(r["feed_lag"] for r in records),
           "loop_lag_max": max(r["loop_lag_max"] for r in records),
           "loop_lag_max_inference": max(r["loop_lag_max_inference"] for r in records),
           "loop_lag_inference_samples": sum(r["loop_lag_inference_samples"] for r in records),
           "records": records}
    return run


def bench(args, utts) -> int:
    from turns import SmartTurnModel, SmartTurnWorker

    threshold = guard.threshold_for(args.host_mode)
    model, worker = SmartTurnModel(), SmartTurnWorker()
    runs_dir = OUT / "runs"
    (runs_dir / "rejected").mkdir(parents=True, exist_ok=True)
    blocked, missing = None, []
    configs = args.configs.split(",") if args.configs else CONFIGS
    plan = [(k, c) for k in range(1, args.repeat + 1) for c in configs]  # repeats interleaved
    try:
        for i, (k, name) in enumerate(plan, start=1):
            run_name = f"{args.stamp}-{name}-r{k}"
            path = runs_dir / f"{run_name}.json"
            if path.exists():
                r = json.loads(path.read_text())
                reasons = run_reasons(r, threshold)
                if not reasons:
                    continue
                # Accepted under an older threshold: it no longer counts for latency (kept for decisions).
                path.rename(runs_dir / "rejected" / f"{run_name}-a{max(r.get('attempt', 1), last_attempt(run_name) + 1)}.json")
            if args.any_load and last_attempt(run_name):
                continue  # a run at any load exists: decisions have it
            first = last_attempt(run_name) + 1
            accepted = False
            for attempt in range(first, first + (1 if args.any_load else args.attempts)):
                before = guard.host_load() if args.any_load else wait_until_idle(args, threshold)
                print(f"[{i}/{len(plan)}] {run_name} attempt {attempt} (load {before['loadavg'][0]:.2f})", flush=True)
                run = one_run(args, name, k, attempt, utts, model, worker, before)
                reasons = run_reasons(run, threshold)
                labels = {u["id"]: u["labels"] for u in utts}
                s = summarize_config([analyze(labels[x["utt"]], x) for x in run["records"]])
                print(f"    {run['wall']:.0f}s: false cut-offs {s['cut']}/{s['mid_pauses']}, fallback "
                      f"{s['fallback']}, latency median {_f(s['latency']['median'])} p90 {_f(s['latency']['p90'])}, "
                      f"retractions {s['retractions']['n']}; load after {run['load_after']['loadavg'][0]:.2f}"
                      f"{'' if not reasons else '; latency does not count: ' + '; '.join(reasons)}", flush=True)
                target = path if not reasons else runs_dir / "rejected" / f"{run_name}-a{attempt}.json"
                target.write_text(json.dumps(run, default=str))
                if not reasons:
                    accepted = True
                    break
            if not accepted and not args.any_load:
                missing.append(run_name)
    except HostsBusy as e:
        blocked = str(e)
    finally:
        worker.close()
    if args.export:
        export_now(args, utts)
    if blocked:
        print(f"BLOCKED: {blocked}. Resume with --stamp {args.stamp}.", flush=True)
        return 3
    if missing:
        print(f"INCOMPLETE: no run within the idle threshold for {', '.join(missing)}. "
              f"Resume with --stamp {args.stamp}.", flush=True)
        return 4
    return 0


def export_now(args, utts):
    runs = load_runs(args.stamp, utts)
    meta = {"stamp": args.stamp, "host": os.uname().nodename, "generated": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
            "voice": VOICE, "fallback_secs": FALLBACK_SECS, "lead_secs": LEAD_SECS,
            "talker_first_audible": TALKER_FIRST_AUDIBLE, "versions": versions()}
    export = build_export(runs, [{k: v for k, v in u.items() if k != "wav"} for u in utts], meta,
                          guard.threshold_for(args.host_mode))
    for r in export["runs"]:
        r.pop("analyses", None)
    md, js = write_export(export, args.export)
    print(f"exported {md} and {js}: decisions {export['status']['decisions']}, deterministic "
          f"{export['status']['deterministic']}, latency {export['status']['latency']}"
          + (f"; choice {export['choice']['config']}" + (" (provisional)" if export["choice"]["provisional"] else "")
             if export["choice"] else ""), flush=True)


def versions() -> dict:
    out = {}
    try:
        from importlib.metadata import version

        for p in ("pipecat-ai", "onnxruntime", "numpy"):
            out[p] = version(p)
    except Exception as e:  # recorded, never fatal
        out["error"] = str(e)
    return out


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--repeat", type=int, default=2, help="runs of each configuration (default %(default)s)")
    ap.add_argument("--stamp", required=True, help="run-name prefix; with an existing one, runs are resumed")
    ap.add_argument("--configs", help=f"only these (comma-separated; default all: {','.join(CONFIGS)})")
    ap.add_argument("--any-load", action="store_true",
                    help="decisions: run each missing (configuration, repeat) once at whatever load and keep it")
    ap.add_argument("--idle-wait", type=float, default=900,
                    help="seconds to wait for an idle m4 before a run; then exit 3 (default %(default)s)")
    ap.add_argument("--attempts", type=int, default=4, help="runs of a case until one is within the threshold")
    ap.add_argument("--host-mode", choices=guard.HOST_MODES, default="m4",
                    help="m4 (idle host, guard.IdleThreshold; the default) or m1-mini (everyday load, "
                         "guard.EverydayThreshold: load, memory pressure and feed lag recorded with no limit, so "
                         "every run that completes counts; the bench stops if memory pressure turns critical)")
    ap.add_argument("--export", type=Path, metavar="STEM", help="write STEM.json and STEM.md from the stamp's runs")
    ap.add_argument("--summarize", action="store_true", help="only write the export from the saved runs")
    ap.add_argument("--labels", action="store_true", help="only generate the WAVs and print their labels")
    ap.add_argument("--utts", help="only these utterances (comma-separated; a smoke test: such a stamp is not "
                                   "an export)")
    args = ap.parse_args(argv)
    utts = prepare()
    if args.utts:
        keep = args.utts.split(",")
        utts = [u for u in utts if u["id"] in keep]
    if args.labels:
        for u in utts:
            print(u["id"], u["labels"])
        return 0
    if args.summarize:
        if not args.export:
            raise SystemExit("--summarize needs --export")
        export_now(args, utts)
        return 0
    from loguru import logger

    logger.remove()  # pipecat's analyzers log at DEBUG through loguru
    logger.add(sys.stderr, level="WARNING")
    try:
        lock = guard.BenchLock(BENCH_CACHE / "bench.lock", sys.argv).acquire()
    except guard.BenchBusy as e:
        print(f"refusing to start: {e}", file=sys.stderr, flush=True)
        return 2
    try:
        return bench(args, utts)
    finally:
        lock.release()


if __name__ == "__main__":
    sys.exit(main())
