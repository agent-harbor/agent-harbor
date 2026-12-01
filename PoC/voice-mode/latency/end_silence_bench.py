#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""End of input for a read-back: the `end_silence_ms` sweep (VUC-R2,
vuc_r2_end_silence_sweep; specs/Voice-Read-Back.md, "When the Read-Back Comes").

    python3 end_silence_bench.py make-corpus [--freeze]        # the WAVs, their labels and hashes
    python3 end_silence_bench.py run --stamp S --repeat 2        # the runs (real time, m1-mini)
    python3 end_silence_bench.py export --stamp S --export results/<date>-m1-mini-end-silence

The rule. The input ends at the surface's explicit end (key release, a
button, a spoken "done") or at a silence of `end_silence_ms`, whichever
comes first. The corpora have no explicit end, so this bench measures the
silence half: for each `end_silence_ms` in the pre-registered values, how
many mid-input pauses end the input (an early read-back) and how long the
user waits after the true end of speech before the input ends.

Everything the run is judged by is pre-registered in end_silence_prereg.json
(committed before the run): the values, the threshold and its approval, the
metric definitions, and both corpora with their hashes. This module reads
it; check_end_silence_results.py checks an export against it.

Silence is measured with the conductor's own VAD: ../conductor/turns.py
TurnDetector in mode "off" (Smart Turn not loaded), whose Silero VAD
(pipecat's SileroVADAnalyzer, VADParams(stop_secs, start_secs=0.2), the
default confidence and volume thresholds) reports a pause after `stop_secs`
of non-speech; in mode "off" each such pause is a turn end. With
`stop_secs = end_silence_ms / 1000` that pause is exactly "a silence of
end_silence_ms" as the conductor would measure it. One TurnDetector per
value, all fed the same 20 ms frames in real time, as the conductor's
--input-wav feeds them (pipecat's Silero wrapper resets its model state
every 5 s of wall time, so real-time feeding is what makes the VAD's view
the conductor's). Nothing is played and no microphone is opened: the
utterances are `say -o` WAVs.

Corpora:
- "turn": the voice prototypes' 50 utterances with 44 mid-sentence pauses of
  300-1200 ms (turn_bench.UTTERANCES, VMP-M4), regenerated with the same
  `say` voice and arguments, and compared with the 2026-11-05 m1-mini
  export's hashes and labels.
- "dictation": 40 review-feedback and task-specification utterances with 80
  thinking pauses of 1000-3000 ms (`[[slnc N]]`), defined in the
  pre-registration with their hashes.

Metrics (`analyze()`, `summarize()`, `rows()`):
- early read-back: a labelled mid-input pause at which the VAD reported a
  silence of end_silence_ms, so the input would have ended there. Counted
  per pause, independently (a second pause in the same utterance counts
  too), as VMP-M4 counted its false cut-offs; also reported per input
  ("inputs ended early").
- extra wait: wall time from the moment the true end of speech is fed to
  the moment the detector reports the end of input; median, p10, p90 over
  the utterances of every run. The same in audio time (`wait_audio`).
- a value's count is the largest over the runs (repeats), so a run that
  disagrees can only make the pick more conservative.

The pick (`pick()`): the smallest value with at most `max_early` early
read-backs over the turn corpus's 44 pauses. The dictation corpus's counts
are reported beside it and do not change the pick.

Load guard (m1-mini, the operator's standing rule): before every run and at
least every `--guard-every` seconds between utterances, the run pauses while
the 1-minute load is above 16, the memory pressure is critical, or warning
with less than 20 % free, or swap has grown more than 1 GB since the first
check of the stamp. Each check is recorded in the run.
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
sys.path.insert(0, str(HERE))

import guard  # noqa: E402
import turn_bench as tb  # noqa: E402

SCHEMA = "voice-poc.latency.end-silence.v1"
PREREG_PATH = HERE / "end_silence_prereg.json"
BENCH_CACHE = Path(os.environ.get("LATENCY_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/latency"))
OUT = BENCH_CACHE / "end-silence"
FRAME_SECS = 0.02
LEAD_SECS = 0.5  # silence before each utterance, as the conductor's file mode and turn_bench feed it
SETTLE_SECS = 0.3  # silence fed after the last end, so a late event would be seen
TAIL_MARGIN_SECS = 1.5  # beyond the largest end_silence_ms: an end later than this is missed
CORPORA = ("turn", "dictation")
INSERTED_MIN_SECS = 0.9  # dictation: a quiet gap this long is an inserted thinking pause, shorter ones are say's own
DICTATION_TOLERANCE = (0.06, 0.8)  # an inserted pause measures ms - 0.06 .. ms + 0.8 s (a sentence's own pause adds)


def load_prereg(path: Path = PREREG_PATH) -> dict:
    return json.loads(Path(path).read_text())


def prereg_sha256(path: Path = PREREG_PATH) -> str:
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def values(prereg: dict) -> list[int]:
    return list(prereg["values_ms"])


# --------------------------------------------------------------------------
# corpora
# --------------------------------------------------------------------------

def dictation_set(prereg: dict) -> list[dict]:
    """The dictation utterances in turn_bench's shape (id, category, text, say, pauses_ms)."""
    return [{"id": u["id"], "category": u["kind"], "text": tb.plain_text(u["text"]), "say": tb.say_text(u["text"]),
             "pauses_ms": tb.inserted_pauses(u["text"])} for u in prereg["dictation_corpus"]["utterances"]]


def corpus_set(prereg: dict, corpus: str) -> list[dict]:
    if corpus == "turn":
        return tb.utterance_set()
    if corpus == "dictation":
        return dictation_set(prereg)
    raise ValueError(f"corpus {corpus!r}: one of {', '.join(CORPORA)}")


def dictation_wav_path(u: dict, voice: str) -> Path:
    digest = hashlib.sha256(f"{voice}\n{u['say']}".encode()).hexdigest()[:12]
    return OUT / "wavs" / f"{u['id']}-{digest}.wav"


def make_dictation_wav(u: dict, voice: str, out: Path | None = None) -> Path:
    """`say -o` only: nothing is played (the same arguments as turn_bench.make_wav)."""
    path = out or dictation_wav_path(u, voice)
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp = path.with_suffix(".tmp.wav")
        subprocess.run(["say", "-v", voice, "-o", str(tmp), "--data-format=LEI16@16000", u["say"]], check=True)
        tmp.rename(path)
    return path


def quiet_gaps(pcm) -> tuple[list[dict], float, float]:
    """Quiet runs of at least turn_bench.MIN_PAUSE_SECS inside the speech
    (20 ms windows, RMS 300, as turn_bench.label), the speech start and the true end."""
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
        if quiet >= tb.MIN_PAUSE_SECS:
            gaps.append({"start": round(float(a + 1) * FRAME_SECS, 3), "end": round(float(b) * FRAME_SECS, 3),
                         "secs": round(float(quiet), 3)})
    return gaps, round(float(voiced[0]) * FRAME_SECS, 3), round(float(voiced[-1] + 1) * FRAME_SECS, 3)


def label_dictation(pcm, pauses_ms: list[int]) -> dict:
    """Like turn_bench.label, for speech with sentences: `say` makes its own
    short pauses (between sentences, at commas), so the gaps of at least
    INSERTED_MIN_SECS are the inserted ones, which must match the inserted
    pauses one for one within DICTATION_TOLERANCE; the shorter gaps are
    kept as "natural" pauses (an end there is an early read-back too)."""
    gaps, start, end = quiet_gaps(pcm)
    inserted = [g for g in gaps if g["secs"] >= INSERTED_MIN_SECS]
    natural = [g for g in gaps if g["secs"] < INSERTED_MIN_SECS]
    if len(inserted) != len(pauses_ms):
        raise ValueError(f"found {len(inserted)} long pauses {inserted}, inserted {pauses_ms}")
    lo, hi = DICTATION_TOLERANCE
    for g, ms in zip(inserted, pauses_ms):
        if not (ms / 1000 - lo <= g["secs"] <= ms / 1000 + hi):
            raise ValueError(f"pause of {g['secs']} s where {ms} ms were inserted")
        g["inserted_ms"] = ms
    return {"speech_start": start, "true_end": end, "secs": round(len(pcm) / 16000, 3), "pauses": inserted,
            "natural": natural}


def prepare(prereg: dict, corpus: str) -> list[dict]:
    """A corpus with its WAVs, hashes and labels (WAVs made when missing)."""
    out = []
    if corpus == "turn":
        for u in tb.utterance_set():
            path = tb.make_wav(u)
            out.append(dict(u, wav=str(path), sha256=hashlib.sha256(path.read_bytes()).hexdigest(),
                            labels=tb.label(tb.read_pcm(path), u["pauses_ms"])))
        return out
    voice = prereg["dictation_corpus"]["voice"]
    for u in dictation_set(prereg):
        path = make_dictation_wav(u, voice)
        out.append(dict(u, wav=str(path), sha256=hashlib.sha256(path.read_bytes()).hexdigest(),
                        labels=label_dictation(tb.read_pcm(path), u["pauses_ms"])))
    return out


def corpus_check(prereg: dict, corpus: str, utts: list[dict]) -> dict:
    """The regenerated corpus against its registered hashes (and, for the
    turn corpus, the 2026-11-05 export's labels: true end and pause lengths)."""
    reg = prereg[f"{corpus}_corpus"]
    want = reg.get("sha256") or {}
    ref_labels = reg.get("reference_labels") or {}
    per, ok_hash, ok_labels = {}, 0, 0
    for u in utts:
        h = want.get(u["id"])
        same_hash = h == u["sha256"]
        rec = {"sha256_match": same_hash}
        ref = ref_labels.get(u["id"])
        if ref is not None:
            lab = u["labels"]
            rec["true_end_diff"] = round(lab["true_end"] - ref["true_end"], 3)
            rec["pause_secs_diff"] = [round(p["secs"] - q, 3) for p, q in zip(lab["pauses"], ref["pause_secs"])]
            rec["labels_match"] = rec["true_end_diff"] == 0 and not any(rec["pause_secs_diff"])
            ok_labels += rec["labels_match"]
        ok_hash += same_hash
        per[u["id"]] = rec
    return {"corpus": corpus, "utterances": len(utts), "sha256_match": ok_hash,
            "labels_match": ok_labels if ref_labels else None, "per_utterance": per}


# --------------------------------------------------------------------------
# one utterance: every value's detector fed the same frames in real time
# --------------------------------------------------------------------------

async def run_utterance(u: dict, values_ms: list[int], corpus: str, make_detector=None) -> dict:
    """Feed one utterance in real time through a fresh TurnDetector (mode
    off) per value; each detector's VAD events, by frame and wall time."""
    import asyncio

    import numpy as np

    if make_detector is None:
        from turns import TurnDetector

        def make_detector(v):
            return TurnDetector(vad_stop_secs=v / 1000, mode="off", smart_turn=False)

    pcm = tb.read_pcm(Path(u["wav"]))
    dets = {str(v): make_detector(v) for v in values_ms}
    events = {k: [] for k in dets}
    lead = int(LEAD_SECS / FRAME_SECS)
    frames = [bytes(640)] * lead
    clip = np.pad(pcm, (0, (-len(pcm)) % 320))
    frames += [clip[i:i + 320].tobytes() for i in range(0, len(clip), 320)]
    end_frame = lead + round(u["labels"]["true_end"] / FRAME_SECS)
    max_tail = int((max(values_ms) / 1000 + TAIL_MARGIN_SECS) / FRAME_SECS)
    settle = int(SETTLE_SECS / FRAME_SECS)
    true_end_t = None
    t0 = time.monotonic()
    feed_lag = process_max = 0.0
    over_budget = n = tail = 0
    while True:
        frame = frames[n] if n < len(frames) else bytes(640)
        n += 1
        p0 = time.perf_counter()
        for k, det in dets.items():
            for e in await det.process(frame):
                rec = {"kind": e[0], "t": round(e[1], 4), "frame": det.frame_no}
                if e[0] == "pause":
                    rec["eos"] = round(e[2], 4)
                if e[0] in ("speech_started", "resumed", "pause"):  # turn_complete repeats pause in mode off
                    events[k].append(rec)
        took = time.perf_counter() - p0
        process_max = max(process_max, took)
        over_budget += took > FRAME_SECS
        if n == end_frame:
            true_end_t = time.time()
        delay = t0 + n * FRAME_SECS - time.monotonic()
        if delay > 0:
            await asyncio.sleep(delay)
        else:
            feed_lag = max(feed_lag, -delay)
        if n >= max(len(frames), end_frame):
            tail += 1
            last_ends = [max((e["frame"] for e in ev if e["kind"] == "pause" and e["frame"] >= end_frame),
                             default=None) for ev in events.values()]
            if all(x is not None for x in last_ends) and n - max(last_ends) >= settle or tail >= max_tail:
                break
    return {"utt": u["id"], "corpus": corpus, "t0_frame": lead, "frames": n, "true_end_frame": end_frame,
            "true_end_t": round(true_end_t, 4), "events": events, "feed_lag": round(feed_lag, 4),
            "process_max": round(process_max, 4), "frames_over_budget": over_budget}


# --------------------------------------------------------------------------
# analysis (pure, standard library: also the checker's)
# --------------------------------------------------------------------------

def _pos(frame: int, rec: dict) -> float:
    """Audio position (s from the clip's start) after `frame` frames."""
    return round((frame - rec["t0_frame"]) * FRAME_SECS, 4)


def analyze(labels: dict, rec: dict, value_ms: int) -> dict:
    """One utterance at one end_silence_ms: which pauses ended the input
    early, and the end of input after the true end (the extra wait).

    An end is a VAD pause event (mode off: a turn end). One before the true
    end of speech is early, and belongs to the labelled gap (inserted or
    natural) that began last before it; one before any gap is "inside
    speech" (the VAD missed speech). The end of input is the first end at
    or after the true end."""
    true_end = labels["true_end"]
    inserted = [dict(g, natural=False, i=i) for i, g in enumerate(labels["pauses"])]
    natural = [dict(g, natural=True) for g in labels.get("natural") or []]
    gaps = sorted(inserted + natural, key=lambda g: g["start"])
    ends = [e for e in rec["events"][str(value_ms)] if e["kind"] == "pause"]
    early_inserted, early_natural, inside = set(), 0, 0
    for e in ends:
        pos = _pos(e["frame"], rec)
        if pos >= true_end - 1e-9:
            continue
        before = [g for g in gaps if g["start"] <= pos]
        if not before:
            inside += 1
        elif before[-1]["natural"]:
            early_natural += 1
        else:
            early_inserted.add(before[-1]["i"])
    end = next((e for e in ends if _pos(e["frame"], rec) >= true_end - 1e-9), None)
    return {
        "utt": rec["utt"],
        "pauses": [{"i": g["i"], "inserted_ms": g["inserted_ms"], "outcome": "early" if g["i"] in early_inserted
                    else "held"} for g in inserted],
        "early": len(early_inserted),
        "early_natural": early_natural,
        "early_inside_speech": inside,
        "end": None if end is None else {"frame": end["frame"], "wait": round(end["t"] - rec["true_end_t"], 4),
                                         "wait_audio": round(_pos(end["frame"], rec) - true_end, 4)},
    }


def _q(xs, q):
    return tb._q(xs, q)


def _stats(xs) -> dict:
    return {"n": len(xs), "median": _q(xs, 0.5), "p10": _q(xs, 0.1), "p90": _q(xs, 0.9), "min": _q(xs, 0.0),
            "max": _q(xs, 1.0), "mean": round(statistics.fmean(xs), 4) if xs else None}


def summarize(analyses: list[dict]) -> dict:
    """One run's counts at one value."""
    pauses = [p for a in analyses for p in a["pauses"]]
    by_len: dict = {}
    for p in pauses:
        b = by_len.setdefault(str(p["inserted_ms"]), {"pauses": 0, "early": 0})
        b["pauses"] += 1
        b["early"] += p["outcome"] == "early"
    ends = [a["end"] for a in analyses if a["end"] is not None]
    early = sum(p["outcome"] == "early" for p in pauses)
    return {
        "utterances": len(analyses),
        "pauses": len(pauses),
        "early": early,
        "early_rate": round(early / len(pauses), 4) if pauses else None,
        "by_pause_ms": dict(sorted(by_len.items(), key=lambda kv: int(kv[0]))),
        "early_natural": sum(a["early_natural"] for a in analyses),
        "early_inside_speech": sum(a["early_inside_speech"] for a in analyses),
        "inputs_ended_early": sum(a["early"] + a["early_natural"] + a["early_inside_speech"] > 0 for a in analyses),
        "missed_end": sum(a["end"] is None for a in analyses),
        "wait": _stats([e["wait"] for e in ends]),
        "wait_audio": _stats([e["wait_audio"] for e in ends]),
    }


def analyses_of(run: dict, labels: dict, values_ms: list[int]) -> dict:
    """{value: [analysis per utterance]} for one run."""
    return {str(v): [analyze(labels[x["utt"]], x, v) for x in run["records"]] for v in values_ms}


def signature(a: dict) -> dict:
    """What must repeat for a run's decisions to be the same: each pause's
    outcome, the early ends at natural pauses and inside speech, and the
    frame at which the input ended."""
    return {"pauses": [p["outcome"] for p in a["pauses"]], "natural": a["early_natural"],
            "inside": a["early_inside_speech"], "end_frame": None if a["end"] is None else a["end"]["frame"]}


def build_rows(runs: list[dict], labels: dict, values_ms: list[int]) -> tuple[dict, dict]:
    """rows[corpus][value] and determinism[corpus][value], over every run of each corpus.

    A value's counts are the largest over its runs (pre-registered: a run
    that disagrees can only make the pick more conservative); the waits are
    pooled over every run's utterances."""
    rows: dict = {}
    det: dict = {}
    for corpus in CORPORA:
        cruns = [r for r in runs if r["corpus"] == corpus]
        if not cruns:
            continue
        per_run = [analyses_of(r, labels, values_ms) for r in cruns]
        rows[corpus], det[corpus] = {}, {}
        for v in values_ms:
            k = str(v)
            sums = [summarize(pr[k]) for pr in per_run]
            pooled = [a for pr in per_run for a in pr[k]]
            ends = [a["end"] for a in pooled if a["end"] is not None]
            worst = max(range(len(sums)), key=lambda i: (sums[i]["early"], sums[i]["inputs_ended_early"]))
            sigs = [{a["utt"]: signature(a) for a in pr[k]} for pr in per_run]
            differ = sorted({u for s in sigs[1:] for u in set(s) | set(sigs[0]) if s.get(u) != sigs[0].get(u)})
            rows[corpus][k] = {
                "runs": len(sums),
                "early_max": max(s["early"] for s in sums),
                "early_per_run": [s["early"] for s in sums],
                "pauses": sums[0]["pauses"],
                "by_pause_ms": sums[worst]["by_pause_ms"],
                "early_natural_max": max(s["early_natural"] for s in sums),
                "early_inside_speech_max": max(s["early_inside_speech"] for s in sums),
                "inputs_ended_early_max": max(s["inputs_ended_early"] for s in sums),
                "utterances": sums[0]["utterances"],
                "missed_end_max": max(s["missed_end"] for s in sums),
                "wait": _stats([e["wait"] for e in ends]),
                "wait_audio": _stats([e["wait_audio"] for e in ends]),
            }
            det[corpus][k] = {"runs": len(sums), "identical": len(sums) >= 2 and not differ,
                              "differing_utterances": differ}
    return rows, det


def pick(rows: dict, prereg: dict) -> dict:
    """The pre-registered pick: the smallest value with at most max_early
    early read-backs over the turn corpus's pauses; the dictation corpus's
    view beside it."""
    th = prereg["threshold"]
    vs = values(prereg)
    turn, dic = rows.get("turn") or {}, rows.get("dictation") or {}
    if any(str(v) not in turn for v in vs):
        return {"value_ms": None, "how": "incomplete: not every value has turn-corpus runs"}
    meets = [v for v in vs if turn[str(v)]["early_max"] <= th["max_early"]]
    chosen = meets[0] if meets else None
    out = {"value_ms": chosen, "meets": meets,
           "how": (f"smallest value with at most {th['max_early']} early read-back(s) over the "
                   f"{turn[str(vs[0])]['pauses']} turn-corpus pauses") if chosen is not None else
                  f"none: every value has more than {th['max_early']} early read-back(s) over the turn corpus"}
    if dic and all(str(v) in dic for v in vs):
        # The dictation corpus disagrees when, at the pick, its early read-back rate is above the rate
        # the rule allows on the turn corpus (max_early / turn pauses); its own smallest such value is shown.
        allowed = th["max_early"] / turn[str(vs[0])]["pauses"]
        ok = [v for v in vs if dic[str(v)]["early_max"] / dic[str(v)]["pauses"] <= allowed + 1e-12]
        at = dic[str(chosen)] if chosen is not None else None
        out["dictation"] = {
            "allowed_rate": round(allowed, 4),
            "early_at_pick": None if at is None else at["early_max"],
            "pauses": dic[str(vs[0])]["pauses"],
            "rate_at_pick": None if at is None else round(at["early_max"] / at["pauses"], 4),
            "smallest_value_within_rate": ok[0] if ok else None,
            "disagrees": None if at is None else at["early_max"] / at["pauses"] > allowed + 1e-12,
        }
    return out


def run_validity(run: dict) -> list[str]:
    """Why a run would not count (m1-mini everyday mode: only a run that
    failed outright is discarded; its load must be recorded)."""
    out = []
    for when in ("load_before", "load_after"):
        snap = run.get(when) or {}
        if not snap.get("loadavg") or snap.get("memory_pressure") in (None, "unknown"):
            out.append(f"m1-mini load or memory pressure {when.split('_')[1]} not recorded")
    if run.get("error"):
        out.append(f"failed: {run['error']}")
    return out


def load_range(runs: list[dict]) -> dict:
    """m1-mini's 1-minute load and memory readings over every guard check and before/after of the runs."""
    snaps = [s for r in runs for s in ([r.get("load_before")] + [c["host"] for c in r.get("guard_checks") or []]
                                       + [r.get("load_after")]) if s and s.get("loadavg")]
    l1 = [s["loadavg"][0] for s in snaps]
    free = [s["memory_free_pct"] for s in snaps if isinstance(s.get("memory_free_pct"), (int, float))]
    swap = [s["swap_used_mb"] for s in snaps if isinstance(s.get("swap_used_mb"), (int, float))]
    return {"samples": len(snaps), "load1_min": min(l1, default=None), "load1_max": max(l1, default=None),
            "memory_pressure": sorted({str(s.get("memory_pressure")) for s in snaps}),
            "memory_free_pct_min": min(free, default=None), "memory_free_pct_max": max(free, default=None),
            "swap_used_mb_min": min(swap, default=None), "swap_used_mb_max": max(swap, default=None),
            "guard_pauses": sum(len(r.get("guard_pauses") or []) for r in runs)}


def build_export(runs: list[dict], utts: dict, prereg: dict, prereg_sha: str, meta: dict,
                 corpus_checks: dict) -> dict:
    """The export: runs (raw records), corpora, rows, determinism, pick."""
    vs = values(prereg)
    labels = {u["id"]: u["labels"] for c in CORPORA for u in utts.get(c, [])}
    clean = [{k: v for k, v in r.items() if k != "analyses"} for r in runs]
    for r in clean:
        r["reasons"] = run_validity(r)
    counted = [r for r in clean if not r["reasons"]]
    rows, det = build_rows(counted, labels, vs)
    return {
        "schema": SCHEMA,
        "meta": meta,
        "prereg": prereg,
        "prereg_sha256": prereg_sha,
        "host_mode": "m1-mini",
        "values_ms": vs,
        "corpora": {c: utts.get(c, []) for c in CORPORA},
        "corpus_checks": corpus_checks,
        "runs": clean,
        "rows": rows,
        "determinism": det,
        "pick": pick(rows, prereg),
        "load": load_range(clean),
    }


# --------------------------------------------------------------------------
# markdown
# --------------------------------------------------------------------------

def _f(v, digits=2):
    return "–" if v is None else f"{v:.{digits}f}"


def markdown(export: dict, stem: str) -> str:
    pre, rows, pk, ld = export["prereg"], export["rows"], export["pick"], export["load"]
    vs = export["values_ms"]
    turn, dic = rows.get("turn", {}), rows.get("dictation", {})
    tl = [str(x) for x in (300, 500, 800, 1200)]
    dl = [str(x) for x in (1000, 1500, 2000, 2500, 3000)]
    lines = [
        "# End of input: the end_silence_ms sweep (VUC-R2)", "",
        "<!-- cspell:ignore endsil prereg -->", "",
        f"Bench `{export['meta'].get('stamp')}` on {export['meta'].get('host')}, exported "
        f"{export['meta'].get('generated')}. Generated by `end_silence_bench.py` from `{Path(stem).name}.json`; "
        "`check_end_silence_results.py` recomputes every number here from the runs' raw VAD events and the "
        f"pre-registration (`end_silence_prereg.json`, sha256 `{export['prereg_sha256'][:16]}…`).", "",
        f"**{guard.EVERYDAY_LABEL}** The counts are a function of the audio and the VAD; the waits are wall "
        "time fed in real time.", "",
        "## The rule and the pick", "",
        f"Rule ({pre['rule']['source']}): {pre['rule']['text']}", "",
        f"Threshold (pre-registered; approved {pre['threshold']['approved']}): {pre['threshold']['text']}", "",
    ]
    if pk.get("value_ms") is not None:
        lines.append(f"**Picked: end_silence_ms = {pk['value_ms']}** ({pk['how']}).")
    else:
        lines.append(f"**Picked: none** ({pk['how']}).")
    d = pk.get("dictation")
    if d:
        lines += ["", f"Dictation corpus at the pick: {d['early_at_pick']}/{d['pauses']} early read-backs (rate "
                  f"{_f(d['rate_at_pick'], 3)}; the rule allows at most a rate of {_f(d['allowed_rate'], 3)} on the turn corpus). "
                  + ("**It disagrees**: " if d["disagrees"] else "It agrees: ")
                  + ("its own smallest value within that rate is "
                     + (f"{d['smallest_value_within_rate']} ms." if d["smallest_value_within_rate"] is not None
                        else "none of the swept values.")) + " It does not change the pick."]
    lines += [
        "", "## Early read-backs and extra wait per value", "",
        "Early read-backs: labelled mid-input pauses where the VAD measured a silence of end_silence_ms (per "
        "pause; largest over the runs). Extra wait: true end of speech → end of input (s, wall time; median "
        "[p10, p90] over every run's utterances).", "",
        "| end_silence_ms | turn: early / 44 | 300 / 500 / 800 / 1200 ms | turn: inputs ended early | turn: wait "
        "median [p10, p90] | dictation: early / 80 | 1000 / 1500 / 2000 / 2500 / 3000 ms | dictation: at say's "
        "own pauses | dictation: inputs ended early | dictation: wait median [p10, p90] | meets the threshold |",
        "|-|-|-|-|-|-|-|-|-|-|-|"]
    for v in vs:
        k = str(v)
        t, dd = turn.get(k), dic.get(k)

        def bp(r, ls):
            return " / ".join(f"{r['by_pause_ms'].get(x, {}).get('early', 0)}/{r['by_pause_ms'].get(x, {}).get('pauses', 0)}"
                              for x in ls) if r else "–"

        def w(r):
            return (f"{_f(r['wait']['median'])} [{_f(r['wait']['p10'])}, {_f(r['wait']['p90'])}]" if r else "–")

        lines.append(
            f"| {v} | {t['early_max'] if t else '–'}/{t['pauses'] if t else '–'} | {bp(t, tl)} | "
            f"{t['inputs_ended_early_max'] if t else '–'}/{t['utterances'] if t else '–'} | {w(t)} | "
            f"{dd['early_max'] if dd else '–'}/{dd['pauses'] if dd else '–'} | {bp(dd, dl)} | "
            f"{dd['early_natural_max'] if dd else '–'} | "
            f"{dd['inputs_ended_early_max'] if dd else '–'}/{dd['utterances'] if dd else '–'} | {w(dd)} | "
            f"{'yes' if v in (pk.get('meets') or []) else 'no'} |")
    lines += ["", "## Determinism", "", "| corpus | end_silence_ms | runs | identical | differing utterances | "
              "early per run |", "|-|-|-|-|-|-|"]
    for c in CORPORA:
        for v in vs:
            dt = (export["determinism"].get(c) or {}).get(str(v))
            r = (rows.get(c) or {}).get(str(v))
            if dt:
                lines.append(f"| {c} | {v} | {dt['runs']} | {'yes' if dt['identical'] else 'no'} | "
                             f"{', '.join(dt['differing_utterances']) or '–'} | "
                             f"{', '.join(map(str, r['early_per_run']))} |")
    cc = export["corpus_checks"]
    lines += ["", "## Corpora", ""]
    for c in CORPORA:
        x = cc.get(c) or {}
        lines.append(f"- {c}: {x.get('utterances')} utterances, {x.get('sha256_match')} with the registered "
                     "sha256" + (f", {x.get('labels_match')} with the reference export's labels (true end and "
                                 "pause lengths)" if x.get("labels_match") is not None else "") + ".")
    lines += ["", "## Load (m1-mini)", "",
              f"1-minute load {_f(ld['load1_min'])}–{_f(ld['load1_max'])} over {ld['samples']} readings (before, "
              f"during and after the runs); memory pressure {', '.join(ld['memory_pressure'])}; free memory "
              f"{ld['memory_free_pct_min']}–{ld['memory_free_pct_max']} %; swap used {_f(ld['swap_used_mb_min'], 0)}–"
              f"{_f(ld['swap_used_mb_max'], 0)} MB; guard pauses: {ld['guard_pauses']}.", "",
              "| Run | corpus | repeat | wall (s) | load before / after | memory pressure before / after | free % "
              "before / after | feed lag max | process max (s) | counts |", "|-|-|-|-|-|-|-|-|-|-|"]
    for r in export["runs"]:
        b, a = r.get("load_before") or {}, r.get("load_after") or {}
        lines.append(
            f"| {r['name']} | {r['corpus']} | {r['repeat']} | {_f(r.get('wall'), 0)} | "
            f"{_f((b.get('loadavg') or [None])[0])} / {_f((a.get('loadavg') or [None])[0])} | "
            f"{b.get('memory_pressure')} / {a.get('memory_pressure')} | {b.get('memory_free_pct')} / "
            f"{a.get('memory_free_pct')} | {_f(r.get('feed_lag_max'), 3)} | {_f(r.get('process_max'), 3)} | "
            f"{'yes' if not r['reasons'] else 'no: ' + '; '.join(r['reasons'])} |")
    return "\n".join(lines) + "\n"


def write_export(export: dict, stem: Path) -> tuple[Path, Path]:
    stem = Path(stem)
    stem.parent.mkdir(parents=True, exist_ok=True)
    js, md = stem.with_suffix(".json"), stem.with_suffix(".md")
    # Compact, one top-level key per line block: the raw events stay well under the repository's 1 MB limit.
    js.write_text(json.dumps(export, separators=(",", ":"), sort_keys=False) + "\n")
    md.write_text(markdown(export, str(stem)))
    return md, js


# --------------------------------------------------------------------------
# the load guard (m1-mini)
# --------------------------------------------------------------------------

def guard_reasons(snap: dict, first: dict, limits: dict, history: list[dict] | None = None) -> list[str]:
    """Why the run must pause now (the operator's standing m1-mini rule).
    Every reason that holds is returned, not only the first.

    The swap condition depends on the rule version (GUARD_RULES): with
    `swap_window_secs` (since-2026-11-26) swap must not have grown by more
    than `swap_growth_mb_max` within that window, against the lowest reading
    in it (`history`: earlier snapshots of this stamp, oldest first); without
    it (the original rule) swap must not have grown that much since the
    stamp's first check."""
    out = []
    l1 = (snap.get("loadavg") or [0])[0]
    if l1 > limits["load1_max"]:
        out.append(f"1-minute load {l1} > {limits['load1_max']}")
    mp, free = snap.get("memory_pressure"), snap.get("memory_free_pct")
    if mp == "critical":
        out.append("memory pressure critical")
    if mp == "warning" and isinstance(free, (int, float)) and free < limits["free_pct_min_when_warning"]:
        out.append(f"memory pressure warning with {free} % free (< {limits['free_pct_min_when_warning']} %)")
    s1 = snap.get("swap_used_mb")
    if not isinstance(s1, (int, float)):
        return out
    window = limits.get("swap_window_secs")
    if window is None:
        s0 = first.get("swap_used_mb")
        if isinstance(s0, (int, float)) and s1 - s0 > limits["swap_growth_mb_max"]:
            out.append(f"swap grew {round(s1 - s0)} MB since the first check (> {limits['swap_growth_mb_max']})")
        return out
    now = snap.get("at") or time.time()
    inside = [h["swap_used_mb"] for h in (history or []) + [first]
              if isinstance(h.get("swap_used_mb"), (int, float)) and isinstance(h.get("at"), (int, float))
              and now - window <= h["at"] <= now]
    if inside and s1 - min(inside) > limits["swap_growth_mb_max"]:
        out.append(f"swap grew {round(s1 - min(inside))} MB within the last {window // 60:.0f} minutes "
                   f"(> {limits['swap_growth_mb_max']})")
    return out


def guard_rules(reasons: list[str]) -> list[str]:
    """Which rules the reasons name (load, memory, swap), without their changing figures."""
    return sorted({r.split()[0] if not r.startswith("memory") else "memory" for r in reasons})


# The guard's rule versions. A stamp keeps the version it started with (it is
# written into its guard-first.json; a file without one is the original), so
# a run resumed after a rule change is judged by the rule it was run under.
GUARD_RULES = {
    # The operator's standing rule until 2026-11-26.
    "since-first-check": {"load1_max": 16, "free_pct_min_when_warning": 20, "swap_growth_mb_max": 1024},
    # Option (a), decided 2026-11-26 by Zahary Karadjov: swap grown by more
    # than 1 GB within the last 10 minutes; the other conditions unchanged.
    "rolling-10-min": {"load1_max": 16, "free_pct_min_when_warning": 20, "swap_growth_mb_max": 1024,
                       "swap_window_secs": 600},
}
ORIGINAL_GUARD_RULE = "since-first-check"
GUARD_RULE = "rolling-10-min"  # what a new stamp starts with
GUARD_LIMITS = GUARD_RULES[ORIGINAL_GUARD_RULE]  # the original limits, as R2 and R6 recorded them


def stamp_guard_rule(first: dict) -> str:
    """The rule version a stamp's first check names (none: the original)."""
    return first.get("guard_rule") or ORIGINAL_GUARD_RULE


class LoadGuard:
    """The m1-mini load guard of one stamp: its first check (kept in
    `first_path`, with the rule version it started under) and every reading
    since, for the rolling swap window."""

    def __init__(self, first_path: Path, recheck_secs: float = 30, rule: str = GUARD_RULE):
        self.first_path = first_path
        self.recheck_secs = recheck_secs
        if first_path.exists():
            self.first = json.loads(first_path.read_text())
        else:
            if rule not in GUARD_RULES:
                raise ValueError(f"unknown guard rule {rule!r}")
            self.first = dict(guard.host_load(), guard_rule=rule)
            first_path.parent.mkdir(parents=True, exist_ok=True)
            first_path.write_text(json.dumps(self.first))
        self.rule = stamp_guard_rule(self.first)
        self.limits = GUARD_RULES[self.rule]
        self.history: list[dict] = []

    def reasons(self, snap: dict) -> list[str]:
        """Every reason to pause now, by this stamp's rule; the reading joins the history."""
        out = guard_reasons(snap, self.first, self.limits, self.history)
        self.history.append(snap)
        window = self.limits.get("swap_window_secs")
        if window is not None:
            cutoff = (snap.get("at") or time.time()) - window
            self.history = [h for h in self.history if (h.get("at") or 0) >= cutoff]
        return out

    def wait_clear(self, checks: list, pauses: list) -> dict:
        """Check now; while a reason holds, wait and check again. Returns the clearing snapshot."""
        paused_at = None
        while True:
            snap = guard.host_load()
            reasons = self.reasons(snap)
            checks.append({"host": snap, "reasons": reasons, "guard_rule": self.rule})
            if not reasons:
                if paused_at is not None:
                    pauses.append({"from": paused_at, "to": snap["at"], "reasons": checks[-2]["reasons"]})
                return snap
            if paused_at is None:
                paused_at = snap["at"]
                print(f"    guard: pausing ({'; '.join(reasons)})", flush=True)
            elif guard_rules(reasons) != guard_rules(checks[-2]["reasons"]):
                # A new line whenever the rules holding the pause change (a load
                # pause that turns into a swap pause must be visible in the log).
                print(f"    guard: still paused, now ({'; '.join(reasons)})", flush=True)
            time.sleep(self.recheck_secs)


# --------------------------------------------------------------------------
# the bench
# --------------------------------------------------------------------------

def lg_first(sd: Path) -> dict:
    """A stamp's first guard check, from its directory ({} when it has none)."""
    p = Path(sd) / "guard-first.json"
    return json.loads(p.read_text()) if p.exists() else {}


def stamp_dir(stamp: str) -> Path:
    return OUT / "runs" / stamp


def versions() -> dict:
    out = {}
    for mod in ("pipecat-ai", "onnxruntime", "numpy"):
        try:
            from importlib.metadata import version

            out[mod] = version(mod)
        except Exception:  # noqa: BLE001 - a missing package is recorded, not fatal
            out[mod] = None
    return out


def make_corpus(args) -> int:
    prereg = load_prereg(args.prereg)
    checks = {}
    for corpus in CORPORA:
        utts = prepare(prereg, corpus)
        checks[corpus] = corpus_check(prereg, corpus, utts)
        (OUT / f"corpus-{corpus}.json").write_text(json.dumps(utts, indent=1))
        print(f"{corpus}: {len(utts)} utterances, {checks[corpus]['sha256_match']} with the registered sha256"
              + (f", {checks[corpus]['labels_match']} with the reference labels"
                 if checks[corpus]["labels_match"] is not None else ""))
        if args.freeze and corpus == "dictation":
            reg = prereg["dictation_corpus"]
            if reg.get("sha256"):
                print("dictation: already frozen; not rewriting the pre-registration")
            else:
                reg["sha256"] = {u["id"]: u["sha256"] for u in utts}
                for ru, u in zip(reg["utterances"], utts):
                    ru["secs"] = u["labels"]["secs"]
                    ru["true_end"] = u["labels"]["true_end"]
                    for p, g in zip(ru["pauses"], u["labels"]["pauses"]):
                        p["start"], p["secs"] = g["start"], g["secs"]
                    ru["natural_pauses"] = len(u["labels"]["natural"])
                Path(args.prereg).write_text(json.dumps(prereg, indent=1, ensure_ascii=False) + "\n")
                checks[corpus] = corpus_check(prereg, corpus, utts)
                print(f"dictation: frozen into {args.prereg}")
    (OUT / "corpus-checks.json").write_text(json.dumps(checks, indent=1))
    return 0


def run(args) -> int:
    import asyncio

    prereg = load_prereg(args.prereg)
    vs = values(prereg)
    sd = stamp_dir(args.stamp)
    sd.mkdir(parents=True, exist_ok=True)
    lg = LoadGuard(sd / "guard-first.json")
    utts = {c: json.loads((OUT / f"corpus-{c}.json").read_text()) for c in CORPORA}
    for c in CORPORA:  # the frozen WAVs must still be the registered ones
        bad = [u["id"] for u in utts[c] if hashlib.sha256(Path(u["wav"]).read_bytes()).hexdigest() != u["sha256"]]
        if bad:
            print(f"{c}: WAVs changed since make-corpus: {', '.join(bad)}")
            return 2
    reg = prereg["dictation_corpus"].get("sha256") or {}
    if any(reg.get(u["id"]) != u["sha256"] for u in utts["dictation"]):
        print("dictation: the WAVs are not the pre-registered ones (make-corpus --freeze first, then commit)")
        return 2
    for k in range(1, args.repeat + 1):
        for corpus in CORPORA:
            name = f"{args.stamp}-{corpus}-r{k}"
            path = sd / f"{name}.json"
            if path.exists():
                continue
            checks, pauses = [], []
            before = lg.wait_clear(checks, pauses)
            print(f"  {name}: load {before['loadavg'][0]}, {before.get('memory_pressure')}, "
                  f"{before.get('memory_free_pct')} % free", flush=True)
            started, last = time.time(), time.time()
            records, error = [], None
            try:
                for u in utts[corpus]:
                    if time.time() - last >= args.guard_every:
                        lg.wait_clear(checks, pauses)
                        last = time.time()
                    records.append(asyncio.run(run_utterance(u, vs, corpus)))
            except Exception as e:  # noqa: BLE001 - recorded: a run that fails outright is kept as failed
                error = f"{type(e).__name__}: {e}"
            after = guard.host_load()
            r = {"name": name, "stamp": args.stamp, "corpus": corpus, "repeat": k, "started": round(started, 3),
                 "wall": round(time.time() - started, 2), "load_before": before, "load_after": after,
                 "guard_checks": checks, "guard_pauses": pauses, "records": records,
                 "feed_lag_max": max((x["feed_lag"] for x in records), default=None),
                 "process_max": max((x["process_max"] for x in records), default=None),
                 "frames_over_budget": sum(x["frames_over_budget"] for x in records),
                 "detector_sha256": hashlib.sha256((CONDUCTOR / "turns.py").read_bytes()).hexdigest(),
                 "bench_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest()}
            if error:
                r["error"] = error
            path.write_text(json.dumps(r))
            print(f"  {name}: done in {r['wall']:.0f} s, load after {after['loadavg'][0]}"
                  + (f", FAILED {error}" if error else ""), flush=True)
            if error:
                return 1
    return 0


def export(args) -> int:
    prereg = load_prereg(args.prereg)
    sd = stamp_dir(args.stamp)
    runs = [json.loads(f.read_text()) for f in sorted(sd.glob(f"{args.stamp}-*.json"))]
    utts = {c: json.loads((OUT / f"corpus-{c}.json").read_text()) for c in CORPORA}
    for c in CORPORA:
        for u in utts[c]:
            u.pop("wav", None)
    # Recomputed here from the corpora (their sha256 are the WAVs' own, which `run` verified against the
    # pre-registration before the first run), so a check made before --freeze cannot go stale.
    checks = {c: corpus_check(prereg, c, utts[c]) for c in CORPORA}
    meta = {"stamp": args.stamp, "host": os.uname().nodename.split(".")[0],
            "generated": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "versions": versions(),
            "frame_secs": FRAME_SECS, "lead_secs": LEAD_SECS, "tail_margin_secs": TAIL_MARGIN_SECS,
            "guard_rule": stamp_guard_rule(lg_first(stamp_dir(args.stamp))),
            "guard_limits": GUARD_RULES[stamp_guard_rule(lg_first(stamp_dir(args.stamp)))],
            "bench_sha256": sorted({r.get("bench_sha256") for r in runs}, key=str)}
    ex = build_export(runs, utts, prereg, prereg_sha256(args.prereg), meta, checks)
    md, js = write_export(ex, Path(args.export))
    pk = ex["pick"]
    print(f"wrote {md} and {js}; pick: {pk.get('value_ms')} ({pk.get('how')})")
    return 0


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--prereg", default=str(PREREG_PATH))
    sub = ap.add_subparsers(dest="cmd", required=True)
    mc = sub.add_parser("make-corpus")
    mc.add_argument("--freeze", action="store_true", help="write the dictation hashes into the pre-registration "
                                                          "(only when it has none)")
    rp = sub.add_parser("run")
    rp.add_argument("--stamp", required=True)
    rp.add_argument("--repeat", type=int, default=2)
    rp.add_argument("--guard-every", type=float, default=120)
    ep = sub.add_parser("export")
    ep.add_argument("--stamp", required=True)
    ep.add_argument("--export", required=True)
    args = ap.parse_args(argv)
    OUT.mkdir(parents=True, exist_ok=True)
    return {"make-corpus": make_corpus, "run": run, "export": export}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main())
