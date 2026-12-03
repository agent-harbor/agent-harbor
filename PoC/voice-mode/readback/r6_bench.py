#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-R6: closing phrases, the pause x hold sweep (vuc_r6_closing_phrases;
specs/Voice-Read-Back.md § Closing phrases).

    python3 r6_bench.py run --stamp S --repeat 2            # m1-mini, the conductor venv, real time
    python3 r6_bench.py export --stamp S --export results/<date>-m1-mini-r6-closing-phrases \\
        --prereg-commit <sha>

What it measures. Each of the 70 frozen dictations (r6_corpus.py, its
manifest committed before any run) is fed in real time, in 20 ms frames
after 0.5 s of lead silence, to one conductor TurnDetector (turns.py, mode
"off", Silero VAD, start_secs 0.2) per value in the union of the swept
pauses and holds (200, 300, 400, 500, 600, 800 and 1200 ms), exactly as
end_silence_bench feeds VUC-R2's. A detector with stop_secs = v reports a
pause when the conductor would measure a silence of v ms. Meanwhile, at
every pause of the 200 ms detector, the audio so far is sent to voice-stt
(T1's STT on gpu-server-002, no prompt) for its words with timestamps, as a
live dictation would transcribe while the user pauses; a hold event with no
transcript reaching its end of speech sends one at once.

Every VAD event (frame, wall time), every STT request (frame, sent, reply
time, words) and the wall time at which each segment's last voiced frame was
fed are recorded. Nothing is decided during the run: `analyze()` replays a
run for each (pause, hold) pair through closing_phrases.decide_stream, with
the pause detector's silences as pauses, the hold detector's as holds, and
at each hold the newest transcript requested by then that covers it. The
decision's wall time is the later of the hold event and that transcript's
reply, so the extra wait includes the STT; it is measured from the moment
the phrase's last voiced frame was fed.

Why the VAD times the pauses: Whisper's word timestamps put a 250 ms gap at
220 ms and a 1000 ms gap at 680 ms in the development check, too coarse for
a 200 ms pause; the VAD's end of speech is within about 20 ms. So the STT
gives the words and the VAD the timing (the brief's fallback).

The counts, the pick and the threshold are r6_corpus.PREREG's (in the
committed manifest). check_closing_phrase_results.py recomputes everything
from the export's stored events and STT words.

Load guard (m1-mini, the operator's standing rule; end_silence_bench's
LoadGuard): checked before every run and at least every --guard-every
seconds between dictations; the run pauses while the 1-minute load is above
16, memory pressure is critical, or warning with under 20 % free, or swap
has grown over 1 GB since the first check. Each reading is recorded. Nothing
is played and no microphone is opened.

This bench starts, restarts or stops no service. voice-stt not answering
refuses the run (exit 3).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import socket
import statistics
import sys
import time
from pathlib import Path
from urllib.parse import urlparse

HERE = Path(__file__).resolve().parent
LATENCY = HERE.parent / "latency"
CONDUCTOR = HERE.parent / "conductor"
for _p in (HERE, LATENCY, CONDUCTOR, HERE.parent / "keys"):
    sys.path.insert(0, str(_p))

import closing_phrases as cp  # noqa: E402
import corpus_manifest as cm  # noqa: E402
import end_silence_bench as es  # noqa: E402
import guard  # noqa: E402
from inference_node_key import auth_headers  # noqa: E402
import r6_corpus as corpus  # noqa: E402

SCHEMA = "voice-poc.readback.r6-closing-phrases.v1"
STT_URL = "http://gpu-server-002.home.arpa:8771"  # T1's STT (stt_prompt_bench.STT_URL)
STT_MODEL = "deepdml/faster-whisper-large-v3-turbo-ct2"
SERVER_HOST = "gpu-server-002.home.arpa"
WORK = Path(os.environ.get("VUC_R6_WORK", Path.home() / "vuc-work.noindex/r6"))
FRAME_SECS = 0.02
LEAD_SECS = 0.5  # as end_silence_bench and the conductor's file mode
START_SECS = 0.2  # the detectors' vad_start_secs: speech resumed this long before the VAD says so
TAIL_SECS = 2.2  # silence fed after the audio: the 1.2 s hold plus the VAD's lag, with margin
PAUSES = tuple(corpus.PAUSE_VALUES_MS)
HOLDS = tuple(corpus.HOLD_VALUES_MS)
VALUES = tuple(sorted(set(PAUSES) | set(HOLDS)))
TRIGGER = min(VALUES)  # the detector whose pauses send the audio so far to the STT
UNREACHABLE_EXIT = 3
TH = corpus.PREREG["threshold"]


class SttUnreachable(RuntimeError):
    """voice-stt does not answer; the bench refuses to run (it starts nothing)."""


# --------------------------------------------------------------------------
# replaying a run (pure, standard library: also the checker's)
# --------------------------------------------------------------------------

def _pos(frame: int) -> float:
    """Audio position (s from the clip's start) after `frame` frames."""
    return round(frame * FRAME_SECS - LEAD_SECS, 4)


def silences(events: list[dict], stop_ms: int) -> list[dict]:
    """A detector's silences: from each pause event's end of speech (the event
    minus stop_secs) to where speech resumed (the next speech event minus
    START_SECS), in audio seconds, with the pause event's frame and wall time."""
    out: list[dict] = []
    for e in events:
        if e["kind"] == "pause":
            out.append({"start": round(_pos(e["frame"]) - stop_ms / 1000, 4), "end": None, "frame": e["frame"],
                        "t": e["t"]})
        elif e["kind"] in ("speech_started", "resumed") and out and out[-1]["end"] is None:
            out[-1]["end"] = round(max(_pos(e["frame"]) - START_SECS, out[-1]["start"]), 4)
    return out


def _sil(s: dict) -> cp.Silence:
    return cp.Silence(s["start"], s["end"])


def words_of(req: dict) -> list[cp.Word]:
    return [cp.Word(w[0], w[1], w[2]) for w in req.get("words") or []]


def request_for(hold: dict, hold_ms: int, requests: list[dict]) -> dict | None:
    """The transcript a live system has at a hold: the newest request sent at
    or before the hold's event whose audio reaches the hold's end of speech;
    else the first one sent after it (the decision waits for it)."""
    eos_frame = hold["frame"] - round(hold_ms / 1000 / FRAME_SECS)
    ok = [r for r in requests if r.get("error") is None and r["frame"] >= eos_frame]
    before = [r for r in ok if r["frame"] <= hold["frame"]]
    if before:
        return max(before, key=lambda r: (r["frame"], r["sent"]))
    after = [r for r in ok if r["frame"] > hold["frame"]]
    return min(after, key=lambda r: (r["frame"], r["sent"])) if after else None


def decide_record(rec: dict, pause_ms: int, hold_ms: int) -> dict:
    """One dictation of one run at one (pause, hold): the detector's decision,
    the hold event and transcript it used, and its wall time."""
    pauses = silences(rec["events"][str(pause_ms)], pause_ms)
    holds = silences(rec["events"][str(hold_ms)], hold_ms)
    used: dict[int, dict | None] = {}

    def words_for(i: int):
        used[i] = request_for(holds[i], hold_ms, rec["requests"])
        return words_of(used[i]) if used[i] else []

    cfg = cp.Config(end_command_pause_ms=pause_ms, end_command_hold_ms=hold_ms)
    d = cp.decide_stream([_sil(h) for h in holds], [_sil(p) for p in pauses], words_for, cfg)
    out = {"decision": d.as_dict(), "hold_frame": None, "decision_wall": None, "request_frame": None}
    if d.kind != cp.NONE:
        h, r = holds[d.hold_index], used.get(d.hold_index)
        out["hold_frame"] = h["frame"]
        out["request_frame"] = r["frame"] if r else None
        out["decision_wall"] = round(max(h["t"], r["done"] if r else h["t"]), 4)
    return out


def classify(entry: dict, exp: dict, got: dict, marks: list[float | None]) -> dict:
    """The pre-registered outcome of one decision (r6_corpus.PREREG metrics)."""
    d = got["decision"]
    cls = entry["class"]
    tol = corpus.TOLERANCE_S
    ended = d["kind"] != cp.NONE
    e_end = entry["labels"]["segments"][exp["segment"]]["end"] if exp["segment"] is not None else None
    at = ended and e_end is not None and abs(d["phrase_end"] - e_end) <= tol
    early = ended and (e_end is None or d["phrase_end"] < e_end - tol)
    uninvited = exp["kind"] in ("end", "confirm_first") and d["kind"] == "go_ahead_now"
    wait = None
    if at and marks[exp["segment"]] is not None:
        wait = round(got["decision_wall"] - marks[exp["segment"]], 4)
    return {
        "kind": d["kind"],
        "expected_kind": exp["kind"],
        "at_phrase": at,
        "false_end": cls in ("in_text", "trap") and early,
        "missed_end": cls == "closing" and not at,
        "early_in_closing": cls == "closing" and early,
        "go_ahead_uninvited": uninvited,
        "other_wrong_kind": cls == "closing" and at and d["kind"] != exp["kind"] and not uninvited,
        "trap_right": cls == "trap" and at and d["kind"] == exp["kind"],
        "wait": wait if cls in ("closing", "trap") else None,
    }


def analyze_run(run: dict, manifest: dict, pause_ms: int, hold_ms: int) -> list[dict]:
    by_id = {e["id"]: e for e in manifest["items"]}
    exp = manifest["expected_by_hold"]
    out = []
    for rec in run["records"]:
        entry = by_id[rec["id"]]
        got = decide_record(rec, pause_ms, hold_ms)
        out.append({"id": rec["id"], "class": entry["class"], **got,
                    **classify(entry, exp[rec["id"]][str(hold_ms)], got, rec["marks"])})
    return out


def _stats(xs: list[float]) -> dict:
    return es._stats(xs)


def summarize(analyses: list[dict], manifest: dict) -> dict:
    """One run's counts at one pair."""
    by_id = {e["id"]: e for e in manifest["items"]}
    n = {c: sum(a["class"] == c for a in analyses) for c in ("closing", "in_text", "trap")}
    missed_by_pause: dict = {}
    false_by_form: dict = {}
    for a in analyses:
        e = by_id[a["id"]]
        if a["class"] == "closing":
            b = missed_by_pause.setdefault(str(e["pre_pause_ms"]), {"items": 0, "missed": 0})
            b["items"] += 1
            b["missed"] += a["missed_end"]
        else:
            key = f"form {e['form']}" if a["class"] == "in_text" else "trap"
            b = false_by_form.setdefault(key, {"items": 0, "false": 0})
            b["items"] += 1
            b["false"] += a["false_end"]
    waits = [a["wait"] for a in analyses if a["class"] == "closing" and a["wait"] is not None]
    trap_waits = [a["wait"] for a in analyses if a["class"] == "trap" and a["wait"] is not None]
    return {
        "items": n,
        "false_ends": sum(a["false_end"] for a in analyses),
        "non_closing": n["in_text"] + n["trap"],
        "missed_ends": sum(a["missed_end"] for a in analyses),
        "closing": n["closing"],
        "early_in_closing": sum(a["early_in_closing"] for a in analyses),
        "go_ahead_uninvited": sum(a["go_ahead_uninvited"] for a in analyses),
        "other_wrong_kind": sum(a["other_wrong_kind"] for a in analyses),
        "traps_right": sum(a["trap_right"] for a in analyses),
        "missed_by_pre_pause_ms": dict(sorted(missed_by_pause.items(), key=lambda kv: int(kv[0]))),
        "false_by_form": dict(sorted(false_by_form.items())),
        "waits": waits,
        "trap_waits": trap_waits,
    }


COUNTS = ("false_ends", "missed_ends", "early_in_closing", "go_ahead_uninvited", "other_wrong_kind")


def signature(a: dict) -> dict:
    """What must repeat for two runs to agree on a dictation: its kind and the hold that decided it."""
    return {"kind": a["kind"], "hold_frame": a["hold_frame"]}


def passes(row: dict) -> dict:
    """Each part of the threshold for one pair's row."""
    p90 = row["wait"]["p90"]
    return {"false_ends": row["false_ends_max"] <= TH["max_false_ends"],
            "missed_ends": row["missed_ends_max"] <= TH["max_missed_ends"],
            "go_ahead_uninvited": row["go_ahead_uninvited_max"] <= TH["max_go_ahead_uninvited"],
            "other_wrong_kind": row["other_wrong_kind_max"] <= TH["max_other_wrong_kind"],
            "extra_wait_p90": p90 is not None and p90 <= TH["max_extra_wait_p90_s"] + 1e-9}


def build_rows(runs: list[dict], manifest: dict) -> tuple[dict, dict]:
    """rows["<pause>/<hold>"] (counts: the largest over the runs; waits pooled)
    and determinism per pair."""
    rows, det = {}, {}
    for p in PAUSES:
        for h in HOLDS:
            k = f"{p}/{h}"
            per_run = [analyze_run(r, manifest, p, h) for r in runs]
            sums = [summarize(a, manifest) for a in per_run]
            row = {"pause_ms": p, "hold_ms": h, "runs": len(sums)}
            for c in COUNTS + ("traps_right",):
                row[f"{c}_per_run"] = [s[c] for s in sums]
                row[f"{c}_max"] = max((s[c] for s in sums), default=None)
            row["traps_right_min"] = min((s["traps_right"] for s in sums), default=None)
            worst = max(range(len(sums)), key=lambda i: (sums[i]["missed_ends"], sums[i]["false_ends"])) \
                if sums else None
            row["non_closing"] = sums[0]["non_closing"] if sums else None
            row["closing"] = sums[0]["closing"] if sums else None
            row["missed_by_pre_pause_ms"] = sums[worst]["missed_by_pre_pause_ms"] if sums else {}
            row["false_by_form"] = sums[worst]["false_by_form"] if sums else {}
            row["wait"] = _stats([w for s in sums for w in s["waits"]])
            row["trap_wait"] = _stats([w for s in sums for w in s["trap_waits"]])
            row["passes"] = passes(row) if sums else {}
            row["meets"] = bool(sums) and all(row["passes"].values())
            rows[k] = row
            sigs = [{a["id"]: signature(a) for a in pr} for pr in per_run]
            differ = sorted({i for s in sigs[1:] for i in set(s) | set(sigs[0]) if s.get(i) != sigs[0].get(i)}) \
                if sigs else []
            det[k] = {"runs": len(sigs), "identical": len(sigs) >= 2 and not differ, "differing": differ}
    return rows, det


def pick(rows: dict) -> dict:
    """The pre-registered pick: among the pairs meeting every part of the
    threshold, the smallest hold, then the smallest pause."""
    meets = sorted(((r["hold_ms"], r["pause_ms"]) for r in rows.values() if r["meets"]))
    if not meets:
        return {"pause_ms": None, "hold_ms": None, "meets": [],
                "how": "none: no pair meets every part of the threshold; the spec's 400 / 800 ms stay until the "
                       "operator decides (the pre-registered finding)"}
    h, p = meets[0]
    return {"pause_ms": p, "hold_ms": h, "meets": [f"{pp}/{hh}" for hh, pp in meets],
            "how": corpus.PREREG["pick_order"]}


def run_validity(run: dict, manifest: dict) -> list[str]:
    """Why a run would not count: load or memory not recorded, a failure, a
    dictation missing, or an STT request that failed."""
    out = list(es.run_validity(run))
    ids = sorted(e["id"] for e in manifest["items"])
    if sorted(r["id"] for r in run.get("records") or []) != ids:
        out.append("does not cover the corpus exactly once")
    errs = sum(1 for r in run.get("records") or [] for q in r.get("requests") or [] if q.get("error"))
    if errs:
        out.append(f"{errs} STT request(s) failed")
    for r in run.get("records") or []:
        if sorted(r.get("events", {}), key=int) != [str(v) for v in VALUES]:
            out.append(f"{r['id']}: events for {sorted(r.get('events', {}))}, not every value")
            break
    return out


def build_export(runs: list[dict], manifest: dict, manifest_sha: str, meta: dict) -> dict:
    clean = [dict(r) for r in runs]
    for r in clean:
        r["reasons"] = run_validity(r, manifest)
    counted = [r for r in clean if not r["reasons"]]
    rows, det = build_rows(counted, manifest)
    pk = pick(rows)
    return {"schema": SCHEMA, "meta": meta, "host_mode": "m1-mini", "prereg": manifest["prereg"],
            "manifest": {"path": str(corpus.MANIFEST.relative_to(HERE)), "sha256": manifest_sha,
                         "corpus_sha256": manifest["corpus_sha256"], "count": manifest["count"]},
            "pauses_ms": list(PAUSES), "holds_ms": list(HOLDS), "values_ms": list(VALUES),
            "runs": clean, "counted_runs": len(counted), "rows": rows, "determinism": det, "pick": pk,
            "verdict": "PASS" if pk["hold_ms"] is not None else "FAIL",
            "load": es.load_range(clean)}


# --------------------------------------------------------------------------
# markdown
# --------------------------------------------------------------------------

def _f(v, d=2):
    return "–" if v is None else f"{v:.{d}f}"


def markdown(export: dict, stem: str) -> str:
    pre, rows, pk, ld, m = export["prereg"], export["rows"], export["pick"], export["load"], export["meta"]
    th = pre["threshold"]
    lines = [
        "# Closing phrases: the pause x hold sweep (VUC-R6)", "",
        "<!-- cspell:ignore prereg -->", "",
        f"Bench `{m.get('stamp')}` on {m.get('host')}, exported {m.get('generated')}; voice-stt `{m.get('stt_url')}` "
        f"({m.get('stt_model')}). Generated by `r6_bench.py` from `{Path(stem).name}.json`; "
        "`check_closing_phrase_results.py` recomputes every number here from the runs' raw VAD events and STT "
        "words. Corpus: `readback/corpus/r6-manifest.json` (sha256 "
        f"`{export['manifest']['sha256'][:16]}…`, corpus sha256 `{export['manifest']['corpus_sha256'][:16]}…`), "
        f"pre-registered in commit `{m.get('prereg_commit')}`.", "",
        f"**{guard.EVERYDAY_LABEL}** The counts are a function of the audio, the VAD and the STT; the waits are "
        "wall time fed in real time.", "",
        "## Threshold and pick", "",
        f"Threshold (approved {th['approved']}): {th['text']}", "",
        f"Pick order (pre-registered): {pre['pick_order']}.", ""]
    if pk["hold_ms"] is not None:
        lines.append(f"**Picked: pause {pk['pause_ms']} ms, hold {pk['hold_ms']} ms: PASS** (pairs meeting the "
                     f"threshold: {', '.join(pk['meets'])}).")
    else:
        lines.append(f"**Picked: none: FAIL** ({pk['how']}).")
    lines += [
        "", "## Per pair", "",
        "Counts are the largest over the runs. False ends of 40 non-closing (30 in-text + 10 traps); missed ends "
        "of 30 closing; go ahead now uninvited (must be 0); other wrong kinds of 30; extra wait: the phrase's last "
        "voiced frame fed → decision (s, wall time; median [p10, p90] over every run's closing items decided at "
        "the phrase).", "",
        "| pause ms | hold ms | false ends / 40 | missed / 30 | go ahead now uninvited | other wrong kind / 30 | "
        "extra wait median [p10, p90] | traps right / 10 | meets |",
        "|-|-|-|-|-|-|-|-|-|"]
    for k, r in rows.items():
        w = r["wait"]
        fails = [x for x, ok in r["passes"].items() if not ok]
        lines.append(f"| {r['pause_ms']} | {r['hold_ms']} | {r['false_ends_max']}/{r['non_closing']} | "
                     f"{r['missed_ends_max']}/{r['closing']} | {r['go_ahead_uninvited_max']} | "
                     f"{r['other_wrong_kind_max']}/{r['closing']} | {_f(w['median'])} [{_f(w['p10'])}, "
                     f"{_f(w['p90'])}] | {r['traps_right_min']}/10 | "
                     f"{'yes' if r['meets'] else 'no: ' + ', '.join(fails)} |")
    lines += ["", "## Where the misses and false ends are", "",
              "Missed ends by the scripted pause before the true phrase (closing items, 6 per length); false ends "
              "by in-text form and in the traps (the run with the most misses).", "",
              "| pause ms | hold ms | missed at 250 / 350 / 500 / 700 / 1000 ms | false: form 1 / 2 / 3 / 4 / trap |",
              "|-|-|-|-|"]
    for r in rows.values():
        mp = r["missed_by_pre_pause_ms"]
        fb = r["false_by_form"]
        lines.append(f"| {r['pause_ms']} | {r['hold_ms']} | "
                     + " / ".join(f"{mp.get(str(x), {}).get('missed', 0)}" for x in corpus.PAUSES_MS) + " | "
                     + " / ".join(f"{fb.get(x, {}).get('false', 0)}/{fb.get(x, {}).get('items', 0)}"
                                  for x in ("form 1", "form 2", "form 3", "form 4", "trap")) + " |")
    lines += ["", "## Determinism", "", "| pair | runs | identical | differing dictations |", "|-|-|-|-|"]
    for k, d in export["determinism"].items():
        lines.append(f"| {k} | {d['runs']} | {'yes' if d['identical'] else 'no'} | {', '.join(d['differing']) or '–'} |")
    lines += ["", "## Load (m1-mini)", "",
              f"1-minute load {_f(ld['load1_min'])}–{_f(ld['load1_max'])} over {ld['samples']} readings (before, "
              f"during and after the runs); memory pressure {', '.join(ld['memory_pressure'])}; free memory "
              f"{ld['memory_free_pct_min']}–{ld['memory_free_pct_max']} %; swap used {_f(ld['swap_used_mb_min'], 0)}–"
              f"{_f(ld['swap_used_mb_max'], 0)} MB; guard pauses: {ld['guard_pauses']}.", "",
              "| run | repeat | wall (s) | load before / after | memory before / after | gpu-server-002 load before / "
              "after | STT requests | STT reply median s | feed lag max s | counts |", "|-|-|-|-|-|-|-|-|-|-|"]
    for r in export["runs"]:
        b, a = r.get("load_before") or {}, r.get("load_after") or {}
        sb, sa = r.get("server_before") or {}, r.get("server_after") or {}
        reqs = [q for x in r.get("records") or [] for q in x.get("requests") or []]
        secs = [q["done"] - q["sent"] for q in reqs if q.get("done") is not None]
        lines.append(
            f"| {r['name']} | {r['repeat']} | {_f(r.get('wall'), 0)} | {_f((b.get('loadavg') or [None])[0])} / "
            f"{_f((a.get('loadavg') or [None])[0])} | {b.get('memory_pressure')} {b.get('memory_free_pct')} % / "
            f"{a.get('memory_pressure')} {a.get('memory_free_pct')} % | {(sb.get('loadavg') or ['?'])[0]} / "
            f"{(sa.get('loadavg') or ['?'])[0]} | {len(reqs)} | {_f(statistics.median(secs) if secs else None, 3)} | "
            f"{_f(r.get('feed_lag_max'), 3)} | {'yes' if not r['reasons'] else 'no: ' + '; '.join(r['reasons'])} |")
    return "\n".join(lines) + "\n"


def write_export(export: dict, stem: Path) -> tuple[Path, Path]:
    stem = Path(stem)
    stem.parent.mkdir(parents=True, exist_ok=True)
    js, md = Path(f"{stem}.json"), Path(f"{stem}.md")
    js.write_text(json.dumps(export, separators=(",", ":")) + "\n")
    md.write_text(markdown(export, str(stem)))
    return md, js


# --------------------------------------------------------------------------
# the run (m1-mini, the conductor venv)
# --------------------------------------------------------------------------

def tcp_probe(url: str, timeout: float = 5.0) -> None:
    u = urlparse(url)
    try:
        with socket.create_connection((u.hostname, u.port or 80), timeout=timeout):
            pass
    except OSError as e:
        raise SttUnreachable(f"voice-stt at {url} is unreachable ({type(e).__name__}: {e})") from e


async def transcribe_words(stt, pcm16: bytes) -> tuple[str, list]:
    """The conductor client's request (stt.HttpSTT: its URL, model, language
    and session, whose pool drops idle connections before the server does),
    asking for verbose_json with word timestamps; (text,
    [[word, start, end], ...])."""
    import aiohttp
    from stt import wav_bytes

    form = aiohttp.FormData()
    form.add_field("file", wav_bytes(pcm16), filename="dictation.wav", content_type="audio/wav")
    form.add_field("model", stt.model)
    form.add_field("response_format", "verbose_json")
    form.add_field("timestamp_granularities[]", "word")
    if stt.language:
        form.add_field("language", stt.language)
    # The inference node's key, when this host has one (IN-AREQ9; keys/inference_node_key.py).
    async with stt.session().post(stt.url, data=form, headers=auth_headers(stt.url),
                                  timeout=aiohttp.ClientTimeout(total=60)) as r:
        if r.status != 200:
            raise RuntimeError(f"STT {r.status}: {(await r.text())[:200]}")
        body = await r.json(content_type=None)
    words = [[w["word"], round(float(w["start"]), 3), round(float(w["end"]), 3)] for w in body.get("words") or []]
    return (body.get("text") or "").strip(), words


async def run_item(entry: dict, wav_dir: Path, stt, make_detector=None) -> dict:
    """Feed one dictation in real time to a detector per value, sending the
    audio so far to the STT at each trigger pause (and at an uncovered hold)."""
    import asyncio

    import numpy as np

    if make_detector is None:
        from turns import TurnDetector

        def make_detector(v):
            return TurnDetector(vad_stop_secs=v / 1000, vad_start_secs=START_SECS, mode="off", smart_turn=False)

    pcm = es.tb.read_pcm(Path(wav_dir) / entry["wav"])
    dets = {str(v): make_detector(v) for v in VALUES}
    events = {k: [] for k in dets}
    lead = round(LEAD_SECS / FRAME_SECS)
    clip = np.pad(pcm, (0, (-len(pcm)) % 320))
    frames = [bytes(640)] * lead + [clip[i:i + 320].tobytes() for i in range(0, len(clip), 320)]
    total = len(frames) + round(TAIL_SECS / FRAME_SECS)
    seg_end_frames = [lead + round(s["end"] / FRAME_SECS) for s in entry["labels"]["segments"]]
    marks: list[float | None] = [None] * len(seg_end_frames)
    requests: list[dict] = []
    tasks = []

    async def request(frame: int, why: str):
        upto = min(len(pcm), max(0, (frame - lead) * 320))
        q = {"frame": frame, "why": why, "samples": upto, "sent": round(time.time(), 4), "done": None,
             "text": None, "words": [], "error": None}
        requests.append(q)
        try:
            q["text"], q["words"] = await transcribe_words(stt, pcm[:upto].tobytes())
        except Exception as e:  # noqa: BLE001 - recorded; a failed request makes the run not count
            q["error"] = f"{type(e).__name__}: {str(e)[:200]}"
        q["done"] = round(time.time(), 4)

    t0 = time.monotonic()
    feed_lag = process_max = 0.0
    n = 0
    while n < total:
        frame = frames[n] if n < len(frames) else bytes(640)
        n += 1
        p0 = time.perf_counter()
        for k, det in dets.items():
            for e in await det.process(frame):
                if e[0] not in ("speech_started", "resumed", "pause"):
                    continue
                rec = {"kind": e[0], "frame": det.frame_no, "t": round(e[1], 4)}
                events[k].append(rec)
                if e[0] != "pause":
                    continue
                if int(k) == TRIGGER and n > lead:
                    tasks.append(asyncio.ensure_future(request(n, "pause")))
                elif int(k) in HOLDS:
                    eos = n - round(int(k) / 1000 / FRAME_SECS)
                    if not any(q["frame"] >= eos for q in requests):
                        tasks.append(asyncio.ensure_future(request(n, f"hold {k}")))
        process_max = max(process_max, time.perf_counter() - p0)
        for i, f in enumerate(seg_end_frames):
            if n == f:
                marks[i] = round(time.time(), 4)
        delay = t0 + n * FRAME_SECS - time.monotonic()
        if delay > 0:
            await asyncio.sleep(delay)
        else:
            feed_lag = max(feed_lag, -delay)
    if tasks:
        await asyncio.gather(*tasks)
    return {"id": entry["id"], "frames": n, "lead_frames": lead, "events": events, "requests": requests,
            "marks": marks, "seg_end_frames": seg_end_frames, "feed_lag": round(feed_lag, 4),
            "process_max": round(process_max, 4)}


def stamp_dir(stamp: str) -> Path:
    return WORK / "runs" / stamp


def manifest_or_exit(wav_dir: Path, path: Path) -> dict:
    problems = corpus.check(wav_dir, path)
    if problems:
        for p in problems:
            print(f"FAIL: {p}", file=sys.stderr)
        raise SystemExit(2)
    return cm.load_manifest(path)


def run(args) -> int:
    import asyncio

    manifest = manifest_or_exit(args.wav_dir, args.manifest)
    try:
        tcp_probe(args.stt_url)
    except SttUnreachable as e:
        print(f"REFUSED: {e}; this bench starts no service.", file=sys.stderr)
        return UNREACHABLE_EXIT
    from stt import HttpSTT

    sd = stamp_dir(args.stamp)
    sd.mkdir(parents=True, exist_ok=True)
    lg = es.LoadGuard(sd / "guard-first.json")
    for k in range(1, args.repeat + 1):
        name = f"{args.stamp}-r{k}"
        path = sd / f"{name}.json"
        if path.exists():
            continue
        checks, pauses = [], []
        before = lg.wait_clear(checks, pauses)
        server_before = guard.server_load(SERVER_HOST)
        print(f"  {name}: load {before['loadavg'][0]}, {before.get('memory_pressure')}, "
              f"{before.get('memory_free_pct')} % free", flush=True)
        started = last = time.time()
        records, error = [], None

        async def go():
            nonlocal last
            stt = HttpSTT(args.stt_url, args.stt_model)
            try:
                await transcribe_words(stt, bytes(16000))  # warm-up; fails loudly if voice-stt is not serving
                for e in manifest["items"]:
                    if time.time() - last >= args.guard_every:
                        lg.wait_clear(checks, pauses)
                        last = time.time()
                    records.append(await run_item(e, args.wav_dir, stt))
            finally:
                await stt.close()

        try:
            asyncio.run(go())
        except Exception as e:  # noqa: BLE001 - recorded: a run that fails outright is kept as failed
            error = f"{type(e).__name__}: {e}"
        after = guard.host_load()
        r = {"name": name, "stamp": args.stamp, "repeat": k, "started": round(started, 3),
             "wall": round(time.time() - started, 2), "load_before": before, "load_after": after,
             "server_before": server_before, "server_after": guard.server_load(SERVER_HOST),
             "guard_checks": checks, "guard_pauses": pauses, "records": records,
             "feed_lag_max": max((x["feed_lag"] for x in records), default=None),
             "process_max": max((x["process_max"] for x in records), default=None),
             "detector_sha256": hashlib.sha256((CONDUCTOR / "turns.py").read_bytes()).hexdigest(),
             "bench_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
             "closing_phrases_sha256": hashlib.sha256((HERE / "closing_phrases.py").read_bytes()).hexdigest(),
             "versions": es.versions()}
        if error:
            r["error"] = error
        path.write_text(json.dumps(r))
        print(f"  {name}: done in {r['wall']:.0f} s, load after {after['loadavg'][0]}"
              + (f", FAILED {error}" if error else ""), flush=True)
        if error:
            return 1
    return 0


def export(args) -> int:
    manifest = cm.load_manifest(args.manifest)
    sd = stamp_dir(args.stamp)
    runs = [json.loads(f.read_text()) for f in sorted(sd.glob(f"{args.stamp}-r*.json"))]
    meta = {"stamp": args.stamp, "host": (runs[0]["load_before"].get("host") if runs else "?").split(".")[0],
            "generated": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "versions": runs[0].get("versions") if runs else None,
            "stt_url": args.stt_url, "stt_model": args.stt_model, "prereg_commit": args.prereg_commit,
            "frame_secs": FRAME_SECS, "lead_secs": LEAD_SECS, "tail_secs": TAIL_SECS, "start_secs": START_SECS,
            "guard_rule": es.stamp_guard_rule(es.lg_first(sd)),
            "guard_limits": es.GUARD_RULES[es.stamp_guard_rule(es.lg_first(sd))], "bench_sha256": sorted({r.get("bench_sha256") for r in runs}, key=str)}
    ex = build_export(runs, manifest, cm.sha256_of(Path(args.manifest)), meta)
    md, js = write_export(ex, Path(args.export))
    pk = ex["pick"]
    print(f"wrote {md} and {js}; pick: pause {pk['pause_ms']}, hold {pk['hold_ms']} ({ex['verdict']})")
    return 0


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--manifest", type=Path, default=corpus.MANIFEST)
    ap.add_argument("--wav-dir", type=Path, default=corpus.WAV_DIR)
    ap.add_argument("--stt-url", default=STT_URL)
    ap.add_argument("--stt-model", default=STT_MODEL)
    sub = ap.add_subparsers(dest="cmd", required=True)
    rp = sub.add_parser("run")
    rp.add_argument("--stamp", required=True)
    rp.add_argument("--repeat", type=int, default=2)
    rp.add_argument("--guard-every", type=float, default=120)
    ep = sub.add_parser("export")
    ep.add_argument("--stamp", required=True)
    ep.add_argument("--export", required=True)
    ep.add_argument("--prereg-commit", required=True)
    args = ap.parse_args(argv)
    return {"run": run, "export": export}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main())
