#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-R1: read-back latency (vuc_r1_readback_latency; specs/Voice-Read-Back.md
§ Measurements), from the true end of speech to the read-back shown and to
its first audio sample, with a per-stage breakdown.

    python3 r1_bench.py run --stamp S                     # m1-mini, the conductor venv, real time
    python3 r1_bench.py run --stamp dev --rule vad600 --limit 3 --repeat 1   # a development run (never exported)
    python3 r1_bench.py export --stamp S --prereg-commit <sha> --export results/<date>-m1-mini-r1-latency

Everything a run is judged by is pre-registered in r1_prereg.json (the
threshold, the end rules and which decides the verdict, the round order,
the stage definitions, the validity rule), committed with this file and the
checker before any measured run.

What one record is. One utterance of VUC-T1's frozen corpus (120 say -o
WAVs, latency/corpora/vuc-t1-manifest.json) is fed in real time, 20 ms
frames after 0.5 s of lead silence, to the conductor's TurnDetector (mode
"off", Silero VAD, stop window of the run's end rule). Every pause event is
a turn end: the audio so far goes to voice-stt with the context group's
prompt, the transcript to T4 (compound term recognition), the result is
composed into R3's ReadBack, shown in the CLI (a pseudo-terminal) and in the
fixture page, and then spoken by voice-tts to a WAV. Speech that resumes
withdraws that read-back; the one that counts is started by the last turn
end. Every stage's start and end is stored on one monotonic clock;
analysis (pure, standard library, shared with check_r1_results.py) derives
the stages and the totals from them.

Nothing is played aloud and no microphone is opened. This bench starts,
restarts or stops no service: voice-stt or voice-tts not answering refuses
the run (exit 3). The load guard (end_silence_bench.LoadGuard) is checked
before every run and at least every --guard-every seconds between
utterances, and every reading is recorded.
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
REPO = HERE.parent.parent.parent
for _p in (HERE, LATENCY, CONDUCTOR, HERE.parent / "keys"):
    if str(_p) not in sys.path:
        sys.path.insert(0, str(_p))

import corpus_manifest as cm  # noqa: E402
import end_silence_bench as es  # noqa: E402
import guard  # noqa: E402
from inference_node_key import auth_headers  # noqa: E402
import r1_readback as R  # noqa: E402
import vuc_t1_corpus as t1  # noqa: E402

SCHEMA = "voice-poc.readback.r1-latency.v1"
PREREG_PATH = HERE / "r1_prereg.json"
PREREG = json.loads(PREREG_PATH.read_text())
TH = PREREG["threshold"]
RULES = {k: v["stop_ms"] for k, v in PREREG["end_rules"]["rules"].items()}
PRIMARY = PREREG["end_rules"]["primary"]
ORDER = tuple(PREREG["rounds"]["order"])
MIN_RUNS = PREREG["rounds"]["min_counted_runs_per_rule"]
MANIFEST = t1.MANIFEST
WAV_DIR = t1.WAV_DIR
T1_EXPORT = LATENCY / "results" / "2026-11-22-m1-mini-vuc-t1.json"
STT_URL = "http://gpu-server-002.home.arpa:8771/v1"  # T1's STT (stt_prompt_bench.STT_URL)
STT_MODEL = "deepdml/faster-whisper-large-v3-turbo-ct2"
TTS_URL = "http://gpu-server-002.home.arpa:8772/v1/audio/speech"  # speech/backends.json "gpu"
TTS_MODEL, TTS_VOICE, TTS_RATE = "kokoro", "af_heart", 24000
SERVER_HOST = "gpu-server-002.home.arpa"
WORK = Path(os.environ.get("VUC_R1_WORK", Path.home() / "vuc-work.noindex/r1"))
FRAME_SECS = 0.02
LEAD_SECS = 0.5
START_SECS = 0.2
SETTLE_SECS = 0.3  # silence fed after the audio and the last pipeline, so a late event would be seen
MAX_TAIL_SECS = 12.0  # after the audio: a record still open then fails
AUDIBLE_RMS = 300  # a 20 ms window above it is audible (first_audio.AUDIBLE_RMS)
UNREACHABLE_EXIT = 3
STAGES = ("turn_end", "handoff", "stt", "correction", "compose", "render", "tts_first_byte")
TOTALS = ("shown", "first_audio")
PIPELINE_FILES = tuple(PREREG["pipeline"]["files"])


class Unreachable(RuntimeError):
    """voice-stt or voice-tts does not answer; the bench refuses to run (it starts nothing)."""


# --------------------------------------------------------------------------
# corpus
# --------------------------------------------------------------------------

def load_manifest(path: Path = MANIFEST) -> dict:
    return cm.load_manifest(path)


def groups_by_key(manifest: dict) -> dict:
    """(context, group index) -> {"name", "material", "prompt"} from the manifest."""
    return {(c, i): g for c, gs in manifest["contexts"].items() for i, g in enumerate(gs)}


def true_end_secs(pcm) -> float:
    """The true end of speech (s): the end of the last 20 ms window with RMS above 300 (VUC-R2's)."""
    return es.quiet_gaps(pcm)[2]


# --------------------------------------------------------------------------
# analysis (pure, standard library: also the checker's)
# --------------------------------------------------------------------------

def _d(a, b):
    return None if a is None or b is None else round(b - a, 6)


def counted_pipeline(rec: dict) -> dict | None:
    """The read-back that counts: the pipeline started by the last turn end
    (none withdrawn after it)."""
    pipes = rec.get("pipelines") or []
    return pipes[-1] if pipes else None


def stages(rec: dict) -> dict:
    """Every stage and total of one record from its stored times (None where missing)."""
    p = counted_pipeline(rec) or {}
    t = p.get("t") or {}
    te = rec.get("true_end_t")
    out = {
        "turn_end": _d(te, t.get("turn_end")),
        "handoff": _d(t.get("turn_end"), t.get("stt_sent")),
        "stt": _d(t.get("stt_sent"), t.get("stt_done")),
        "correction": _d(t.get("correction_start"), t.get("correction_done")),
        "compose": _d(t.get("compose_start"), t.get("compose_done")),
        "render": _d(t.get("render_start"), t.get("render_done")),
        "tts_first_byte": _d(t.get("tts_sent"), t.get("tts_first")),
        "shown": _d(te, t.get("render_done")),
        "first_audio": _d(te, t.get("tts_first")),
        "first_audible": _d(te, t.get("tts_first_audible")),
    }
    parts = [out[k] for k in ("turn_end", "stt", "correction", "compose", "render")]
    out["other"] = None if out["shown"] is None or None in parts else round(out["shown"] - sum(parts), 6)
    return out


def time_order_problems(rec: dict) -> list[str]:
    """The stored times of the counted pipeline must be in pipeline order."""
    p = counted_pipeline(rec)
    if p is None:
        return ["no turn end"]
    t = p.get("t") or {}
    keys = ("turn_end", "stt_sent", "stt_done", "correction_start", "correction_done", "compose_start",
            "compose_done", "render_start", "render_done", "tts_sent", "tts_first", "tts_done")
    missing = [k for k in keys if t.get(k) is None]
    if missing:
        return [f"missing {', '.join(missing)}"]
    out = [f"{a} after {b}" for a, b in zip(keys, keys[1:]) if t[a] > t[b]]
    if rec.get("true_end_t") is None:
        out.append("no true end time")
    return out


def record_problems(rec: dict) -> list[str]:
    """Why a record would not count."""
    out = [f"{rec.get('id')}: {p}" for p in time_order_problems(rec)]
    for i, p in enumerate(rec.get("pipelines") or []):
        if p.get("error"):
            out.append(f"{rec.get('id')}: pipeline {i} failed: {p['error']}")
    if rec.get("error"):
        out.append(f"{rec.get('id')}: {rec['error']}")
    return out


def run_validity(run: dict, manifest: dict) -> list[str]:
    """Why a run would not count (r1_prereg.json "validity")."""
    out = list(es.run_validity(run))
    if run.get("limited"):
        out.append("a development run (--limit or --ids)")
    if run.get("rule") not in RULES:
        out.append(f"unknown end rule {run.get('rule')!r}")
    ids = sorted(e["id"] for e in manifest["items"])
    if sorted(r.get("id") for r in run.get("records") or []) != ids:
        out.append("does not cover the corpus exactly once")
    probs = [p for r in run.get("records") or [] for p in record_problems(r)]
    if probs:
        out.append(f"{len(probs)} record problem(s), first: {probs[0]}")
    return out


def _stats(xs: list[float]) -> dict:
    return es._stats(xs)


def rule_summary(runs: list[dict], manifest: dict) -> dict:
    """One rule's pooled statistics over its counted runs."""
    ctx = {e["id"]: e["context"] for e in manifest["items"]}
    recs = [r for run in runs for r in run["records"]]
    st = [(r, stages(r)) for r in recs]
    out = {"runs": len(runs), "records": len(recs)}
    for k in STAGES + TOTALS + ("first_audible", "other"):
        out[k] = _stats([s[k] for _, s in st if s[k] is not None])
    out["by_context"] = {}
    for c in t1.CONTEXTS:
        sel = [s for r, s in st if ctx[r["id"]] == c]
        out["by_context"][c] = {k: _stats([s[k] for s in sel if s[k] is not None]) for k in TOTALS}
    out["early_readbacks"] = sum(max(0, len(r.get("pipelines") or []) - 1) for r in recs)
    out["records_with_early_readback"] = sorted({r["id"] for r in recs if len(r.get("pipelines") or []) > 1})
    out["corrections_applied"] = sum(len((counted_pipeline(r) or {}).get("corrections") or []) for r in recs)
    by_id: dict[str, set] = {}
    for r in recs:
        by_id.setdefault(r["id"], set()).add((counted_pipeline(r) or {}).get("transcript"))
    out["transcripts_differing_between_rounds"] = sorted(i for i, v in by_id.items() if len(v) > 1)
    return out


def t1_agreement(runs: list[dict], t1_records: list[dict]) -> dict:
    """The share of counted transcripts equal to T1's round-1 own-prompt transcript (a diagnostic)."""
    ref = {r["id"]: r["transcript"] for r in t1_records if r.get("condition") == "own"}
    recs = [r for run in runs for r in run["records"]]
    same = sum((counted_pipeline(r) or {}).get("transcript") == ref.get(r["id"]) for r in recs)
    return {"records": len(recs), "equal_to_t1": same}


def verdict(summary: dict) -> dict:
    """The pre-registered threshold's four parts on one rule's summary."""
    sh, fa = summary["shown"], summary["first_audio"]

    def le(v, lim):
        return v is not None and v <= lim + 1e-9

    parts = {"shown_p50": le(sh["median"], TH["shown_p50_s"]), "shown_p90": le(sh["p90"], TH["shown_p90_s"]),
             "first_audio_p50": le(fa["median"], TH["first_audio_p50_s"]),
             "first_audio_p90": le(fa["p90"], TH["first_audio_p90_s"])}
    return {"parts": parts, "meets": all(parts.values())}


def build_export(runs: list[dict], manifest: dict, manifest_sha: str, meta: dict,
                 t1_records: list[dict] | None = None) -> dict:
    clean = [dict(r) for r in runs]
    for r in clean:
        r["reasons"] = run_validity(r, manifest)
    rules = {}
    for rule in RULES:
        counted = [r for r in clean if r.get("rule") == rule and not r["reasons"]]
        s = rule_summary(counted, manifest)
        s["verdict"] = verdict(s)
        s["enough_runs"] = len(counted) >= MIN_RUNS
        if t1_records is not None:
            s["t1_agreement"] = t1_agreement(counted, t1_records)
        rules[rule] = s
    prim = rules[PRIMARY]
    if not prim["enough_runs"]:
        v = "INCOMPLETE"
    else:
        v = "PASS" if prim["verdict"]["meets"] else "FAIL"
    return {"schema": SCHEMA, "meta": meta, "host_mode": "m1-mini", "prereg": PREREG,
            "manifest": {"path": PREREG["corpus"]["manifest"], "sha256": manifest_sha,
                         "corpus_sha256": manifest["corpus_sha256"], "count": manifest["count"]},
            "primary": PRIMARY, "runs": clean, "rules": rules, "verdict": v, "load": es.load_range(clean)}


# --------------------------------------------------------------------------
# markdown
# --------------------------------------------------------------------------

def _f(v, d=2):
    return "–" if v is None else f"{v:.{d}f}"


def _s(st: dict, d=2) -> str:
    return f"{_f(st['median'], d)} [{_f(st['p10'], d)}, {_f(st['p90'], d)}]"


def markdown(export: dict, stem: str) -> str:
    m, th, ld = export["meta"], TH, export["load"]
    lines = [
        "# Read-back latency (VUC-R1)", "",
        "<!-- cspell:ignore prereg -->", "",
        f"Bench `{m.get('stamp')}` on {m.get('host')}, exported {m.get('generated')}. Generated by `r1_bench.py` "
        f"from `{Path(stem).name}.json`; `check_r1_results.py` recomputes every number here from the stored "
        "timestamps and re-runs correction, composition and both renders on every stored transcript. Corpus: "
        f"VUC-T1's `latency/corpora/vuc-t1-manifest.json` (sha256 `{export['manifest']['sha256'][:16]}…`, all "
        f"{export['manifest']['count']} utterances); pipeline, stage definitions and checker pre-registered in "
        f"commit `{m.get('prereg_commit')}` (`readback/r1_prereg.json`).", "",
        f"**{guard.EVERYDAY_LABEL}** voice-stt and voice-tts on gpu-server-002 (clients only); nothing played.", "",
        "## Verdict", "",
        f"Threshold (approved {th['approved']}): {th['text']}.", "",
        f"Decided on the end rule `{export['primary']}` "
        f"({PREREG['end_rules']['rules'][export['primary']]['why']}): **{export['verdict']}**.", "",
        "| end rule | decides | runs | records | shown p50 [p10, p90] s | first audio p50 [p10, p90] s | "
        "shown p50 / p90 | first audio p50 / p90 |",
        "|-|-|-|-|-|-|-|-|"]
    for rule, s in export["rules"].items():
        p = s["verdict"]["parts"]
        ok = {True: "ok", False: "**over**"}
        lines.append(f"| {rule} ({RULES[rule]} ms) | {'yes' if rule == export['primary'] else 'no'} | {s['runs']} | "
                     f"{s['records']} | {_s(s['shown'])} | {_s(s['first_audio'])} | {ok[p['shown_p50']]} / "
                     f"{ok[p['shown_p90']]} | {ok[p['first_audio_p50']]} / {ok[p['first_audio_p90']]} |")
    lines += ["", "## Per stage", "",
              "Median [p10, p90], seconds, over every counted record. The stages run in this order; `other` is the "
              "read-back shown minus turn end, STT, correction, compose and render (the event loop's time between "
              "stages, the handoff included).", "",
              "| stage | " + " | ".join(export["rules"]) + " |", "|-|" + "-|" * len(export["rules"])]
    for k in STAGES + ("other",) + TOTALS + ("first_audible",):
        d = 4 if k in ("handoff", "correction", "compose", "render") else 3
        lines.append(f"| {k} | " + " | ".join(_s(s[k], d) for s in export["rules"].values()) + " |")
    lines += ["", "## Per context", "", "| end rule | context | shown p50 [p10, p90] s | first audio p50 [p10, p90] s |",
              "|-|-|-|-|"]
    for rule, s in export["rules"].items():
        for c, v in s["by_context"].items():
            lines.append(f"| {rule} | {c} | {_s(v['shown'])} | {_s(v['first_audio'])} |")
    lines += ["", "## Diagnostics", "",
              "| end rule | early read-backs (withdrawn) | T4 corrections applied | transcripts differing between "
              "rounds | equal to T1's own-prompt transcript |", "|-|-|-|-|-|"]
    for rule, s in export["rules"].items():
        ag = s.get("t1_agreement") or {}
        lines.append(f"| {rule} | {s['early_readbacks']} ({', '.join(s['records_with_early_readback']) or '–'}) | "
                     f"{s['corrections_applied']} | {len(s['transcripts_differing_between_rounds'])} | "
                     f"{ag.get('equal_to_t1', '–')} of {ag.get('records', '–')} |")
    lines += ["", "## Load", "",
              f"m1-mini: 1-minute load {_f(ld['load1_min'])}–{_f(ld['load1_max'])} over {ld['samples']} readings "
              f"(before, during and after the runs); memory pressure {', '.join(ld['memory_pressure'])}; free memory "
              f"{ld['memory_free_pct_min']}–{ld['memory_free_pct_max']} %; swap used {_f(ld['swap_used_mb_min'], 0)}–"
              f"{_f(ld['swap_used_mb_max'], 0)} MB; guard pauses: {ld['guard_pauses']}.", "",
              "| run | rule | wall (s) | load before / after | memory before / after | gpu-server-002 load before / "
              "after | feed lag max s | counts |", "|-|-|-|-|-|-|-|-|"]
    for r in export["runs"]:
        b, a = r.get("load_before") or {}, r.get("load_after") or {}
        sb, sa = r.get("server_before") or {}, r.get("server_after") or {}
        lines.append(
            f"| {r['name']} | {r.get('rule')} | {_f(r.get('wall'), 0)} | {_f((b.get('loadavg') or [None])[0])} / "
            f"{_f((a.get('loadavg') or [None])[0])} | {b.get('memory_pressure')} {b.get('memory_free_pct')} % / "
            f"{a.get('memory_pressure')} {a.get('memory_free_pct')} % | {(sb.get('loadavg') or ['?'])[0]} / "
            f"{(sa.get('loadavg') or ['?'])[0]} | {_f(r.get('feed_lag_max'), 3)} | "
            f"{'yes' if not r['reasons'] else 'no: ' + '; '.join(r['reasons'])} |")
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
        raise Unreachable(f"{url} is unreachable ({type(e).__name__}: {e})") from e


class Terminal:
    """The CLI's terminal: a pseudo-terminal in raw mode (no newline
    translation). show() writes the read-back to its slave side and returns
    once the master side has read every byte, i.e. the terminal has it."""

    def __init__(self):
        import tty

        self.master, self.slave = os.openpty()
        tty.setraw(self.slave)

    def show(self, text: str) -> int:
        data = text.encode()
        got = 0
        for i in range(0, len(data), 512):
            chunk = data[i:i + 512]
            os.write(self.slave, chunk)
            want = got + len(chunk)
            while got < want:
                got += len(os.read(self.master, want - got))
        return got

    def close(self):
        os.close(self.slave)
        os.close(self.master)


def show_page(page: str, path: Path) -> None:
    tmp = path.with_suffix(".tmp")
    tmp.write_text(page)
    os.replace(tmp, path)


def first_audible_offset(pcm: bytes, rate: int = TTS_RATE) -> int | None:
    """Byte offset of the first 20 ms window with RMS above AUDIBLE_RMS (None: none)."""
    import array
    import math

    a = array.array("h")
    a.frombytes(pcm[: len(pcm) - len(pcm) % 2])
    win = rate // 50
    for i in range(0, len(a) - win + 1, win):
        if math.sqrt(sum(x * x for x in a[i:i + win]) / win) > AUDIBLE_RMS:
            return i * 2
    return None


async def speak(session, text: str, clock, url: str = TTS_URL) -> tuple[dict, bytes]:
    """voice-tts's streamed PCM for `text`: (times, pcm). The first body byte
    is the first audio sample (raw PCM16, no header)."""
    import aiohttp

    body = {"model": TTS_MODEL, "input": text, "voice": TTS_VOICE, "response_format": "pcm", "stream": True}
    t = {"tts_sent": clock()}
    arrivals, pcm = [], bytearray()
    # The inference node's key, when this host has one (IN-AREQ9; keys/inference_node_key.py).
    async with session.post(url, json=body, headers=auth_headers(url), timeout=aiohttp.ClientTimeout(total=60)) as r:
        if r.status != 200:
            raise RuntimeError(f"TTS {r.status}: {(await r.text())[:200]}")
        async for chunk in r.content.iter_any():
            if not chunk:
                continue
            now = clock()
            if "tts_first" not in t:
                t["tts_first"] = now
            pcm += chunk
            arrivals.append((now, len(pcm)))
    t["tts_done"] = clock()
    off = first_audible_offset(bytes(pcm))
    if off is not None:
        t["tts_first_audible"] = next(a for a, size in arrivals if size > off)
    return t, bytes(pcm)


def write_wav(path: Path, pcm: bytes, rate: int = TTS_RATE) -> None:
    import wave

    path.parent.mkdir(parents=True, exist_ok=True)
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm[: len(pcm) - len(pcm) % 2])


class Pipeline:
    """What runs at a turn end, sharing one STT client, one TTS session, the
    terminal and the page across a run."""

    def __init__(self, stt, tts_session, terminal: Terminal, page_path: Path, template: str,
                 correctors: dict, groups: dict, wav_dir: Path | None, tts_url: str = TTS_URL):
        self.stt, self.tts_session, self.terminal = stt, tts_session, terminal
        self.page_path, self.template = page_path, template
        self.correctors, self.groups, self.wav_dir, self.tts_url = correctors, groups, wav_dir, tts_url

    async def __call__(self, entry: dict, pcm16: bytes, clock, turn_end_t: float, index: int) -> dict:
        g = self.groups[(entry["context"], entry["group"])]
        p = {"t": {"turn_end": turn_end_t}, "audio_bytes": len(pcm16), "error": None}
        t = p["t"]
        try:
            t["stt_sent"] = clock()
            text = await self.stt.transcribe(pcm16, prompt=g.get("prompt"))
            t["stt_done"] = clock()
            t["correction_start"] = clock()
            result = self.correctors[(entry["context"], entry["group"])].correct(text)
            t["correction_done"] = clock()
            t["compose_start"] = clock()
            rb = R.compose(entry["id"], entry["context"], g["name"], result)
            t["compose_done"] = clock()
            t["render_start"] = clock()
            cli = R.render_cli(rb)
            self.terminal.show(cli)
            page = R.render_page(rb, self.template)
            show_page(page, self.page_path)
            t["render_done"] = clock()
            spoken = R.spoken_text(rb)
            tt, audio = await speak(self.tts_session, spoken, clock, self.tts_url)
            t.update(tt)
            p.update({
                "transcript": text, "corrected": rb.corrected,
                "corrections": [c.as_dict() for c in result.corrections], "understood": rb.understood,
                "destination": rb.destination, "cli_sha256": hashlib.sha256(cli.encode()).hexdigest(),
                "page_sha256": hashlib.sha256(page.encode()).hexdigest(), "spoken": spoken,
                "tts_bytes": len(audio), "tts_audio_secs": round(len(audio) / 2 / TTS_RATE, 3),
                "tts_sha256": hashlib.sha256(audio).hexdigest()})
            if self.wav_dir is not None:
                write_wav(self.wav_dir / f"{entry['id']}-{index}.wav", audio)
        except Exception as e:  # noqa: BLE001 - recorded; a failed pipeline makes the run not count
            p["error"] = f"{type(e).__name__}: {str(e)[:200]}"
        return p


async def run_item(entry: dict, wav_dir: Path, stop_ms: int, pipeline, make_detector=None) -> dict:
    """Feed one utterance in real time; start the pipeline at every turn end."""
    import asyncio

    import numpy as np

    if make_detector is None:
        from turns import TurnDetector

        def make_detector(v):
            return TurnDetector(vad_stop_secs=v / 1000, vad_start_secs=START_SECS, mode="off", smart_turn=False)

    pcm = es.tb.read_pcm(Path(wav_dir) / entry["wav"])
    true_end = true_end_secs(pcm)
    det = make_detector(stop_ms)
    lead = round(LEAD_SECS / FRAME_SECS)
    clip = np.pad(pcm, (0, (-len(pcm)) % 320))
    frames = [bytes(640)] * lead + [clip[i:i + 320].tobytes() for i in range(0, len(clip), 320)]
    end_frame = lead + round(true_end / FRAME_SECS)
    t0 = time.perf_counter()

    def clock():
        return round(time.perf_counter() - t0, 6)

    events, tasks, withdrawn = [], [], []
    rec = {"id": entry["id"], "context": entry["context"], "group": entry["group"], "stop_ms": stop_ms,
           "true_end_secs": true_end, "lead_frames": lead, "true_end_frame": end_frame, "true_end_t": None,
           "events": events}
    feed_lag = process_max = 0.0
    n = quiet_since = 0
    max_frames = len(frames) + round(MAX_TAIL_SECS / FRAME_SECS)
    while True:
        frame = frames[n] if n < len(frames) else bytes(640)
        n += 1
        p0 = time.perf_counter()
        for e in await det.process(frame):
            if e[0] not in ("speech_started", "resumed", "pause"):
                continue
            now = clock()
            events.append({"kind": e[0], "frame": det.frame_no, "t": now})
            if e[0] == "pause":
                upto = min(len(pcm), max(0, (n - lead) * 320))
                tasks.append(asyncio.ensure_future(pipeline(entry, pcm[:upto].tobytes(), clock, now, len(tasks))))
            elif e[0] == "resumed" and tasks:
                withdrawn.append(len(tasks) - 1)
        process_max = max(process_max, time.perf_counter() - p0)
        if n == end_frame:
            rec["true_end_t"] = clock()
        delay = t0 + n * FRAME_SECS - time.perf_counter()
        if delay > 0:
            await asyncio.sleep(delay)
        else:
            feed_lag = max(feed_lag, -delay)
        if n >= len(frames) and not det.speaking and tasks and all(t.done() for t in tasks):
            quiet_since += 1
            if quiet_since * FRAME_SECS >= SETTLE_SECS:
                break
        else:
            quiet_since = 0
        if n >= max_frames:
            rec["error"] = "no settled turn end within the tail"
            break
    pipes = list(await asyncio.gather(*tasks)) if tasks else []
    for i, p in enumerate(pipes):
        p["withdrawn"] = i in withdrawn
    rec.update({"pipelines": pipes, "frames": n, "feed_lag": round(feed_lag, 4),
                "process_max": round(process_max, 4)})
    return rec


def stamp_dir(stamp: str) -> Path:
    return WORK / "runs" / stamp


def file_hashes() -> dict:
    return {f: hashlib.sha256((REPO / f).read_bytes()).hexdigest() for f in PIPELINE_FILES + (
        "PoC/voice-mode/readback/r1_prereg.json",)}


def manifest_or_exit(wav_dir: Path, path: Path) -> dict:
    problems = t1.check(wav_dir, path)
    if problems:
        for p in problems:
            print(f"FAIL: {p}", file=sys.stderr)
        raise SystemExit(2)
    return load_manifest(path)


class Gpu2Lock:
    """The gpu-server-002 mutex of the VUC campaign: a directory on the
    driver's host (`mkdir` takes it, `rmdir` releases it) with an owner file
    naming the track. The bench sends STT or TTS work only while it holds
    the lock: it takes it (retrying every `retry_secs`) before a run's
    warm-up, checks it before every utterance (outside every measured
    interval), releases it while the load guard pauses and at the end of
    each run. `run_cmd(cmd) -> (returncode, stdout)` runs a shell command on
    the lock's host (ssh; a local shell when the host is this one)."""

    def __init__(self, host: str, path: str, track: str, retry_secs: float = 60, run_cmd=None, log=print):
        self.host, self.path, self.track, self.retry_secs = host, path, track, retry_secs
        self.run_cmd = run_cmd or self._ssh
        self.log = log
        self.events: list[dict] = []

    def _ssh(self, cmd: str) -> tuple[int, str]:
        import subprocess

        argv = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", self.host, cmd]
        try:
            r = subprocess.run(argv, capture_output=True, text=True, timeout=60)
        except (OSError, subprocess.TimeoutExpired) as e:
            return 255, str(e)
        return r.returncode, r.stdout

    def _owner_cmd(self) -> str:
        return f"cat {self.path}.owner 2>/dev/null"

    def held(self) -> bool:
        """The lock directory exists and its owner file names this track."""
        code, out = self.run_cmd(f"test -d {self.path} && {self._owner_cmd()}")
        return code == 0 and out.split(" ", 1)[0] == self.track

    def try_take(self) -> bool:
        owner = f"{self.track} {time.strftime('%Y-%m-%dT%H:%M:%S%z')} {socket.gethostname()} r1_bench pid {os.getpid()}"
        code, _ = self.run_cmd(f"mkdir {self.path} && printf '%s\\n' '{owner}' > {self.path}.owner")
        return code == 0

    def acquire(self) -> None:
        """Take the lock, waiting while someone else holds it (or it is already ours)."""
        if self.held():
            return
        waited = False
        while not self.try_take():
            if not waited:
                _, out = self.run_cmd(self._owner_cmd())
                self.log(f"    gpu2 lock: held by {out.strip() or '?'}; retrying every {self.retry_secs:.0f} s")
                waited = True
            time.sleep(self.retry_secs)
        self.events.append({"took": round(time.time(), 3)})
        self.log("    gpu2 lock: taken")

    def release(self) -> None:
        """Release the lock if this track holds it."""
        if self.held():
            self.run_cmd(f"rmdir {self.path}")
            self.events.append({"released": round(time.time(), 3)})
            self.log("    gpu2 lock: released")


def guard_with_lock(lg, checks: list, pauses: list, lock: Gpu2Lock | None) -> dict:
    """The load guard, releasing the gpu2 lock for as long as it pauses."""
    snap = guard.host_load()
    reasons = lg.reasons(snap)
    if reasons:
        print(f"    guard: {'; '.join(reasons)}", flush=True)
        if lock is not None:
            lock.release()
    clear = lg.wait_clear(checks, pauses)
    if lock is not None:
        lock.acquire()
    return clear


def plan(args) -> list[tuple[str, int]]:
    """(rule, repeat) in the pre-registered order, or one rule for a development run."""
    if args.rule:
        return [(args.rule, k) for k in range(1, args.repeat + 1)]
    seen: dict[str, int] = {}
    out = []
    for r in ORDER:
        seen[r] = seen.get(r, 0) + 1
        out.append((r, seen[r]))
    return out


def run(args) -> int:
    import asyncio

    manifest = manifest_or_exit(args.wav_dir, args.manifest)
    try:
        tcp_probe(args.stt_url)
        tcp_probe(args.tts_url)
    except Unreachable as e:
        print(f"REFUSED: {e}; this bench starts no service.", file=sys.stderr)
        return UNREACHABLE_EXIT
    from stt import HttpSTT

    groups = groups_by_key(manifest)
    correctors = {k: R.corrector(g["material"]) for k, g in groups.items()}
    template = R.PAGE_TEMPLATE.read_text()
    items = manifest["items"]
    limited = bool(args.limit or args.ids)
    if args.ids:
        items = [e for e in items if e["id"] in set(args.ids.split(","))]
    if args.limit:
        items = items[: args.limit]
    sd = stamp_dir(args.stamp)
    sd.mkdir(parents=True, exist_ok=True)
    lg = es.LoadGuard(sd / "guard-first.json")
    lock = None if args.no_lock else Gpu2Lock(args.lock_host, args.lock_dir, args.lock_track)
    for rule, k in plan(args):
        name = f"{args.stamp}-{rule}-r{k}"
        path = sd / f"{name}.json"
        if path.exists():
            continue
        checks, pauses = [], []
        before = guard_with_lock(lg, checks, pauses, lock)
        server_before = guard.server_load(SERVER_HOST)
        print(f"  {name}: load {before['loadavg'][0]}, {before.get('memory_pressure')}, "
              f"{before.get('memory_free_pct')} % free", flush=True)
        started = last = time.time()
        records, error = [], None
        wav_out = sd / "wavs" / name if not args.no_wavs else None

        async def go():
            nonlocal last
            import aiohttp

            from stt import KEEPALIVE_SECS

            stt = HttpSTT(args.stt_url, args.stt_model)
            term = Terminal()
            # Idle connections are dropped before the server's 5 s keep-alive does,
            # as the conductor's STT client does (stt.KEEPALIVE_SECS: the stale-connection race).
            conn = aiohttp.TCPConnector(keepalive_timeout=KEEPALIVE_SECS)
            async with aiohttp.ClientSession(connector=conn) as tts_session:
                try:
                    if lock is not None:
                        lock.acquire()  # no STT or TTS work without the gpu2 lock
                    await stt.warm()  # fails loudly if voice-stt is not serving
                    await speak(tts_session, "Ready.", time.perf_counter, args.tts_url)  # and voice-tts
                    pipe = Pipeline(stt, tts_session, term, sd / f"{name}-page.html", template, correctors, groups,
                                    wav_out, args.tts_url)
                    for e in items:
                        if time.time() - last >= args.guard_every:
                            guard_with_lock(lg, checks, pauses, lock)
                            last = time.time()
                        if lock is not None:
                            lock.acquire()  # a lock lost meanwhile is waited for, never ignored
                        records.append(await run_item(e, args.wav_dir, RULES[rule], pipe))
                finally:
                    await stt.close()
                    term.close()

        try:
            asyncio.run(go())
        except Exception as e:  # noqa: BLE001 - recorded: a run that fails outright is kept as failed
            error = f"{type(e).__name__}: {e}"
        finally:
            if lock is not None:
                lock.release()
        after = guard.host_load()
        r = {"name": name, "stamp": args.stamp, "rule": rule, "stop_ms": RULES[rule], "repeat": k,
             "limited": limited, "started": round(started, 3), "wall": round(time.time() - started, 2),
             "load_before": before, "load_after": after, "server_before": server_before,
             "server_after": guard.server_load(SERVER_HOST), "guard_checks": checks, "guard_pauses": pauses,
             "records": records, "feed_lag_max": max((x["feed_lag"] for x in records), default=None),
             "process_max": max((x["process_max"] for x in records), default=None),
             "file_sha256": file_hashes(), "versions": es.versions(),
             "gpu2_lock": lock.events if lock is not None else "not used (--no-lock)",
             "stt_url": args.stt_url, "stt_model": args.stt_model, "tts_url": args.tts_url}
        if error:
            r["error"] = error
        path.write_text(json.dumps(r))
        probs = [p for x in records for p in record_problems(x)]
        print(f"  {name}: done in {r['wall']:.0f} s, load after {after['loadavg'][0]}, {len(records)} records, "
              f"{len(probs)} problems" + (f", FAILED {error}" if error else ""), flush=True)
        if error:
            return 1
    return 0


def export(args) -> int:
    manifest = load_manifest(args.manifest)
    sd = stamp_dir(args.stamp)
    runs = [json.loads(f.read_text()) for f in sorted(sd.glob(f"{args.stamp}-*-r*.json"))]
    runs.sort(key=lambda r: r["started"])
    t1_records = json.loads(T1_EXPORT.read_text())["records"] if T1_EXPORT.exists() else None
    meta = {"stamp": args.stamp, "host": (runs[0]["load_before"].get("host") if runs else "?").split(".")[0],
            "generated": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "versions": runs[0].get("versions") if runs else None,
            "prereg_commit": args.prereg_commit, "deviation_commits": args.deviation_commit or [],
            "frame_secs": FRAME_SECS, "lead_secs": LEAD_SECS,
            "start_secs": START_SECS, "guard_rule": es.stamp_guard_rule(es.lg_first(sd)),
            "guard_limits": es.GUARD_RULES[es.stamp_guard_rule(es.lg_first(sd))], "tts_model": TTS_MODEL, "tts_voice": TTS_VOICE,
            "t1_export": str(T1_EXPORT.relative_to(REPO)) if t1_records is not None else None}
    ex = build_export(runs, manifest, cm.sha256_of(Path(args.manifest)), meta, t1_records)
    md, js = write_export(ex, Path(args.export))
    print(f"wrote {md} and {js}: {ex['verdict']}")
    return 0


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--manifest", type=Path, default=MANIFEST)
    ap.add_argument("--wav-dir", type=Path, default=WAV_DIR)
    ap.add_argument("--stt-url", default=STT_URL)
    ap.add_argument("--stt-model", default=STT_MODEL)
    ap.add_argument("--tts-url", default=TTS_URL)
    sub = ap.add_subparsers(dest="cmd", required=True)
    rp = sub.add_parser("run")
    rp.add_argument("--stamp", required=True)
    rp.add_argument("--rule", choices=sorted(RULES), help="one rule only (a development run)")
    rp.add_argument("--repeat", type=int, default=1, help="with --rule: how many runs")
    rp.add_argument("--limit", type=int, help="the first N utterances only (a development run)")
    rp.add_argument("--ids", help="these utterance ids only, comma separated (a development run)")
    rp.add_argument("--guard-every", type=float, default=120)
    rp.add_argument("--lock-host", default="m4", help="the host holding the gpu2 lock directory")
    rp.add_argument("--lock-dir", default="~/vuc-work.noindex/gpu2-lock")
    rp.add_argument("--lock-track", default="r1")
    rp.add_argument("--no-lock", action="store_true", help="development runs only: a few requests need no lock")
    rp.add_argument("--no-wavs", action="store_true", help="keep no WAVs of the spoken read-backs")
    ep = sub.add_parser("export")
    ep.add_argument("--stamp", required=True)
    ep.add_argument("--export", required=True)
    ep.add_argument("--prereg-commit", required=True)
    ep.add_argument("--deviation-commit", action="append",
                    help="a later commit some runs were measured with, changing r1_bench.py only (repeatable)")
    args = ap.parse_args(argv)
    return {"run": run, "export": export}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main())
