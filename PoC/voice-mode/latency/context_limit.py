#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The talker's context limit: the largest screen context in its
instructions with which it still answers, and whether a context that runs
it out of GPU memory fails cleanly (VMP-M6a).

    ./run.sh context-limit --contexts 2000,3000,4000,6000,8000 --repeat 3 \
        --export results/2026-11-03-gpu-server-002-context-limit

Each trial is two sessions on the deployed talker, one after the other:
1. the context session: the conductor's talker instructions plus the
   bench's screen context of N tokens (bench.context_file, the same text the
   bench's ctx<N> variants use), commit prefill, the bench's "question"
   utterance (say -o, 16 kHz, resampled to 24 kHz as the conductor does), one
   reply. Recorded: the reply's status and error, every x.talker.timing
   event (context_prefill gives the KV length, first_audio the time to the
   first audio, gpu_state_released the release after an OOM), and GET
   /health's gpu_memory before the session, after the reply while still
   connected, and after the client left.
2. the follow-up session: the same instructions without context and the
   "smalltalk" utterance, as the next bench run would be. It must answer
   with no oom_recovery or replay (a clean talker), and GPU memory must be
   back at its level before the context session.

The guard is the bench's: the bench lock on this host, a talker with no
other client before each session and only this one during it, and
gpu-server-002 within guard.IdleThreshold's load and GPU-idle limits before
each trial (the bench waits for them, here too). GPU 0 must have exactly one
compute process, the talker, so an OOM can only be the talker's own. m4's
load is recorded but not required: what is measured is GPU memory on
gpu-server-002, which m4's CPU load does not change (README.md, "Context
limit"); the first-audio times are recorded but are not results.

Nothing is played aloud and no microphone is opened.
"""

# cspell:ignore loadavg

from __future__ import annotations

import argparse
import asyncio
import base64
import json
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "conductor"))
sys.path.insert(0, str(HERE.parent / "keys"))

import bench  # noqa: E402
import guard  # noqa: E402
from inference_node_key import auth_headers  # noqa: E402

# numpy, soundfile, scipy and websockets are imported in the functions that
# use them (utterance_pcm24, one_session), not here: check_context_limit.py
# imports this module for its verdict functions and, like the sibling
# checkers, runs on the standard library alone (python3 with no venv).

SCHEMA = "voice-poc.latency.context-limit.v1"
DEFAULT_CONTEXTS = (2000, 3000, 4000, 6000, 8000)
# Fixed before any run (check_context_limit.py re-checks against these).
CRITERION = {
    # GPU memory after a session is "back at its level before" when the
    # allocated bytes differ by at most this much (the allocator's counter
    # of live tensors; the model's weights and warm caches are constant).
    "memory_tolerance_bytes": 32 * 1024 * 1024,
    # A context "answers" when every repeat's reply completed with audio.
    # Its failure is "clean" when the reply failed with CUDA OOM, the talker
    # reported gpu_state_released, memory was back after the client left,
    # and the follow-up session was clean.
    "limit": "largest context whose every repeat answered",
}
UTTERANCE = "question"
FOLLOW_UP = "smalltalk"


def instructions(tokens: int) -> str:
    """The conductor's talker instructions with `tokens` of the bench's
    screen context (conductor.py: TALKER_INSTRUCTIONS, SCREEN_CONTEXT)."""
    import conductor  # noqa: PLC0415  (light: its heavy imports are lazy)

    text = conductor.TALKER_INSTRUCTIONS.format(name="Harbor", persona="")
    if tokens:
        text += conductor.SCREEN_CONTEXT.format(text=bench.context_file(tokens).read_text())
    return text


def utterance_pcm24(name: str) -> np.ndarray:
    """The bench's utterance WAV (said by `say -o`, 16 kHz), as 24 kHz PCM16."""
    import numpy as np  # noqa: PLC0415  (heavy: see the note at the imports)
    import soundfile as sf  # noqa: PLC0415
    from scipy.signal import resample_poly  # noqa: PLC0415

    wav = bench.wavs(name)[0]
    bench.make_wav(wav, bench.UTTERANCES[name][0][1])
    pcm16k, sr = sf.read(str(wav), dtype="int16")
    if sr != 16000:
        raise ValueError(f"{wav}: {sr} Hz, expected 16000")
    return np.clip(resample_poly(pcm16k.astype(np.float64), 3, 2), -32768, 32767).astype("<i2")


def gpu0_apps(host: str) -> dict:
    """The compute processes on GPU 0 of the talker host (read-only
    nvidia-smi over ssh): {"pids": [...], "used_mib": [...]}, or an error."""
    cmd = ("nvidia-smi --query-gpu=index,pci.bus_id --format=csv,noheader; echo apps; "
           "nvidia-smi --query-compute-apps=gpu_bus_id,pid,used_memory --format=csv,noheader,nounits")
    try:
        r = subprocess.run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5", host, cmd],
                           capture_output=True, text=True, timeout=20)
    except (OSError, subprocess.TimeoutExpired) as e:
        return {"error": str(e) or type(e).__name__}
    if r.returncode != 0:
        return {"error": (r.stderr.strip() or f"ssh exit {r.returncode}")[:200]}
    gpus, apps = r.stdout.split("apps", 1)
    bus0 = next((ln.split(",")[1].strip() for ln in gpus.strip().splitlines() if ln.split(",")[0].strip() == "0"),
                None)
    out = {"pids": [], "used_mib": []}
    for ln in apps.strip().splitlines():
        bus, pid, used = (x.strip() for x in ln.split(","))
        if bus == bus0:
            out["pids"].append(int(pid))
            out["used_mib"].append(int(used))
    return out


async def one_session(url: str, instr: str, pcm: np.ndarray) -> dict:
    """One conversation: instructions, one committed audio item, one reply.
    Also reads GET /health once the reply is done, while still connected."""
    import websockets  # noqa: PLC0415  (heavy: see the note at the imports)

    r = {"timings": [], "status": None, "error": None, "text": "", "audio_s": 0.0, "clients_max": 0}
    # The inference node's key on the upgrade, when this host has one (IN-AREQ9;
    # keys/inference_node_key.py), taken before t0 so no timed span changes.
    headers = auth_headers(url)
    t0 = time.monotonic()
    async with websockets.connect(url, max_size=32 * 1024 * 1024, open_timeout=30,
                                  additional_headers=headers) as ws:
        await ws.send(json.dumps({"type": "session.update", "session": {
            "instructions": instr, "turn_detection": None, "x_prefill": "commit"}}))
        for i in range(0, len(pcm), 480):  # 20 ms frames, as the conductor sends them
            await ws.send(json.dumps({"type": "input_audio_buffer.append",
                                      "audio": base64.b64encode(pcm[i:i + 480].tobytes()).decode()}))
        await ws.send(json.dumps({"type": "input_audio_buffer.commit"}))
        await ws.send(json.dumps({"type": "response.create"}))
        while True:
            ev = json.loads(await asyncio.wait_for(ws.recv(), 180))
            n = ev.get("clients") if ev["type"] == "x.talker.clients" else (ev.get("session") or {}).get("x_clients")
            if isinstance(n, int):
                r["clients_max"] = max(r["clients_max"], n)
            if ev["type"] == "x.talker.timing":
                r["timings"].append({k: v for k, v in ev.items() if k not in ("type", "event_id")})
            elif ev["type"] == "response.audio_transcript.delta":
                r["text"] += ev["delta"]
            elif ev["type"] == "response.audio.delta":
                r["audio_s"] += len(base64.b64decode(ev["delta"])) / 2 / 24000
            elif ev["type"] == "error":
                r.setdefault("errors", []).append(ev["error"])
            elif ev["type"] == "response.done":
                resp = ev["response"]
                r["status"] = resp["status"]
                r["error"] = ((resp.get("status_details") or {}).get("error") or {}).get("message")
                break
        r["secs"] = round(time.monotonic() - t0, 3)
        r["audio_s"] = round(r["audio_s"], 3)
        r["health_connected"] = await asyncio.to_thread(guard.talker_health, url)
    return r


async def wait_clients(url: str, n: int, timeout: float) -> dict:
    """Poll GET /health until the talker reports `n` clients (its disconnect
    handling, the release among it, is done before the count drops)."""
    end = time.monotonic() + timeout
    while True:
        h = await asyncio.to_thread(guard.talker_health, url)
        if h.get("clients") == n or time.monotonic() > end:
            return h
        await asyncio.sleep(0.5)


def trial_reasons(threshold: guard.IdleThreshold, server: dict, health: dict, apps: dict) -> list[str]:
    """Why a trial may not start (empty: it may)."""
    out = threshold.server_reasons(server, "before", check_gpu=True)
    out += threshold.talker_reasons(health, 0)
    if not isinstance(health.get("gpu_memory"), dict) or "allocated" not in health["gpu_memory"]:
        out.append("the talker does not report gpu_memory (a talker older than VMP-M6a)")
    if "error" in apps:
        out.append(f"GPU 0 processes unknown ({apps['error']})")
    elif len(apps["pids"]) != 1:
        out.append(f"GPU 0 has {len(apps['pids'])} compute processes, not only the talker")
    return out


async def trial(args, ctx: int, rep: int, pcm_q: np.ndarray, pcm_f: np.ndarray) -> dict:
    threshold = guard.IdleThreshold()
    end = time.monotonic() + args.idle_wait
    while True:
        server_before = guard.server_load(args.talker_ssh)
        health_before = guard.talker_health(args.talker)
        apps = gpu0_apps(args.talker_ssh)
        reasons = trial_reasons(threshold, server_before, health_before, apps)
        if not reasons or time.monotonic() > end:
            break
        print(f"  waiting: {'; '.join(reasons)}", flush=True)
        await asyncio.sleep(10)
    t = {"context": ctx, "rep": rep, "started": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
         "load_before": guard.host_load(), "server_before": server_before, "gpu0_apps": apps,
         "health_before": health_before, "reasons": reasons}
    if reasons:
        return t
    t["session"] = await one_session(args.talker, instructions(ctx), pcm_q)
    t["health_after"] = await wait_clients(args.talker, 0, 60)
    t["follow_up"] = await one_session(args.talker, instructions(0), pcm_f)
    t["health_final"] = await wait_clients(args.talker, 0, 60)
    t.update(load_after=guard.host_load(), server_after=guard.server_load(args.talker_ssh))
    return t


# --------------------------------------------------------------------------
# the verdicts (shared with check_context_limit.py, which recomputes them)
# --------------------------------------------------------------------------

def allocated(health: dict | None) -> int | None:
    v = ((health or {}).get("gpu_memory") or {}).get("allocated")
    return v if isinstance(v, int) else None


def stages(session: dict | None) -> list[str]:
    return [e.get("stage") for e in (session or {}).get("timings") or []]


def kv_tokens(session: dict | None) -> int | None:
    v = next((e.get("tokens") for e in (session or {}).get("timings") or [] if e.get("stage") == "context_prefill"),
             None)
    return v if isinstance(v, int) else None


def verdict(t: dict, tolerance: int) -> dict:
    """What one trial shows: answered, failed with OOM (and whether
    cleanly), the follow-up clean, memory back at its level."""
    s, f = t.get("session") or {}, t.get("follow_up") or {}
    before, after, final = allocated(t.get("health_before")), allocated(t.get("health_after")), allocated(
        t.get("health_final"))
    back = None not in (before, after, final) and abs(after - before) <= tolerance and abs(final - before) <= tolerance
    answered = s.get("status") == "completed" and (s.get("audio_s") or 0) > 0
    oom = s.get("status") == "failed" and guard.is_oom(s.get("error"))
    follow_clean = (f.get("status") == "completed" and (f.get("audio_s") or 0) > 0
                    and not set(guard.RECOVERY_STAGES) & set(stages(f)))
    return {
        "answered": answered,
        "oom": oom,
        "released": "gpu_state_released" in stages(s),
        "memory_back": back,
        "follow_up_clean": follow_clean,
        "clean": (answered or (oom and "gpu_state_released" in stages(s))) and back and follow_clean,
        "kv_tokens": kv_tokens(s),
        "first_audio": next((e.get("secs") for e in s.get("timings") or [] if e.get("stage") == "first_audio"), None),
        "allocated_before": before, "allocated_after": after, "allocated_final": final,
    }


def summarize(trials: list[dict], tolerance: int) -> dict:
    """Per context: repeats, answered, OOM, clean; and the limit."""
    per: dict[str, dict] = {}
    for t in trials:
        v = verdict(t, tolerance)
        p = per.setdefault(str(t["context"]), {"runs": 0, "answered": 0, "oom": 0, "clean": 0,
                                                "follow_up_clean": 0, "memory_back": 0, "kv_tokens": None})
        p["runs"] += 1
        for k in ("answered", "oom", "clean", "follow_up_clean", "memory_back"):
            p[k] += bool(v[k])
        if v["kv_tokens"] is not None:
            p["kv_tokens"] = max(p["kv_tokens"] or 0, v["kv_tokens"])
    answering = [int(c) for c, p in per.items() if p["runs"] and p["answered"] == p["runs"]]
    failing = [int(c) for c, p in per.items() if p["answered"] < p["runs"]]
    return {"contexts": per, "limit": max(answering) if answering else None,
            "first_failing": min(failing) if failing else None,
            "all_clean": all(p["clean"] == p["runs"] for p in per.values())}


def markdown(doc: dict) -> str:
    s = doc["summary"]
    lines = [f"# Talker context limit ({doc['started'][:10]}, {doc['talker_host']})", "",
             "<!-- cspell:ignore minicpm -->", "",
             f"Talker deploy started {doc['deploy'].get('started')}, sources {doc['deploy'].get('sources')}. "
             f"Generated by `latency/context_limit.py`; checked by `latency/check_context_limit.py`.", "",
             "## Validity", "",
             "Every trial started with the talker free (0 clients), GPU 0 holding only the talker, and "
             "gpu-server-002 within `guard.IdleThreshold`. m4's load is recorded but not required: the "
             "subject is GPU memory on gpu-server-002 (see latency/README.md, \"Context limit\"), and the "
             "first-audio times below (response.create, which waits for the context's prefill, to the first "
             "audio) are diagnostics, not results.", "",
             "| context | rep | m4 load before | gpu-server-002 load before | GPU 0 processes |",
             "|-|-|-|-|-|"]
    for t in doc["trials"]:
        lines.append(f"| {t['context']} | {t['rep']} | {t['load_before']['loadavg'][0]:.2f} | "
                     f"{t['server_before'].get('loadavg', ['?'])[0]} | {len(t['gpu0_apps'].get('pids', []))} |")
    lines += ["", "## Results", "",
              "| context | runs | answered | CUDA OOM | clean | follow-up clean | memory back | KV tokens |",
              "|-|-|-|-|-|-|-|-|"]
    for c, p in s["contexts"].items():
        lines.append(f"| {c} | {p['runs']} | {p['answered']} | {p['oom']} | {p['clean']} | {p['follow_up_clean']} | "
                     f"{p['memory_back']} | {p['kv_tokens'] if p['kv_tokens'] is not None else '-'} |")
    lines += ["", f"Limit: {s['limit']} tokens of context (largest whose every repeat answered); "
                  f"first failing: {s['first_failing']}; every trial clean: {s['all_clean']}.", "",
              "## Trials", "",
              "| context | rep | status | reply audio (s) | first audio (s) | "
              "MiB allocated before / after / after follow-up | follow-up stages |", "|-|-|-|-|-|-|-|"]
    tol = doc["criterion"]["memory_tolerance_bytes"]
    for t in doc["trials"]:
        v = verdict(t, tol)
        mib = "/".join("-" if x is None else f"{x / 2**20:.0f}"
                       for x in (v["allocated_before"], v["allocated_after"], v["allocated_final"]))
        fa = "-" if v["first_audio"] is None else f"{v['first_audio']:.2f}"
        status = (t.get("session") or {}).get("status")
        if v["oom"]:
            status += " (CUDA OOM" + (", released)" if v["released"] else ")")
        follow = ", ".join(sorted({x for x in stages(t.get("follow_up")) if x != "queue_wait"}))
        lines.append(f"| {t['context']} | {t['rep']} | {status} | {(t.get('session') or {}).get('audio_s')} | {fa} | "
                     f"{mib} | {follow} |")
    return "\n".join(lines) + "\n"


async def run(args) -> dict:
    deploy = guard.talker_health(args.talker)
    pcm_q, pcm_f = utterance_pcm24(UTTERANCE), utterance_pcm24(FOLLOW_UP)
    doc = {"schema": SCHEMA, "started": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
           "talker": args.talker, "talker_host": args.talker_ssh, "deploy": deploy,
           "criterion": CRITERION, "threshold": guard.IdleThreshold().as_dict(),
           "contexts": list(args.contexts), "repeat": args.repeat,
           "utterance": UTTERANCE, "follow_up_utterance": FOLLOW_UP, "trials": []}
    for ctx in args.contexts:
        for rep in range(1, args.repeat + 1):
            t = await trial(args, ctx, rep, pcm_q, pcm_f)
            doc["trials"].append(t)
            if t["reasons"]:
                print(f"ctx {ctx} r{rep}: NOT RUN: {'; '.join(t['reasons'])}", flush=True)
                doc["stopped"] = t["reasons"]
                return doc
            v = verdict(t, CRITERION["memory_tolerance_bytes"])
            print(f"ctx {ctx} r{rep}: {t['session']['status']} kv {v['kv_tokens']} first audio {v['first_audio']} "
                  f"MiB {[None if x is None else round(x / 2**20) for x in (v['allocated_before'], v['allocated_after'], v['allocated_final'])]} "
                  f"follow-up {sorted(set(stages(t['follow_up'])) - {'queue_wait'})} clean {v['clean']}",
                  flush=True)
    doc["summary"] = summarize(doc["trials"], CRITERION["memory_tolerance_bytes"])
    return doc


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--contexts", type=lambda s: [int(x) for x in s.split(",")], default=list(DEFAULT_CONTEXTS))
    ap.add_argument("--repeat", type=int, default=3)
    ap.add_argument("--talker", default=bench.GPU_TALKER + "/v1/realtime")
    ap.add_argument("--talker-ssh", default="gpu-server-002")
    ap.add_argument("--idle-wait", type=float, default=600, help="seconds to wait for a free, idle talker host")
    ap.add_argument("--export", type=Path, required=True, help="results stem: writes STEM.json and STEM.md")
    args = ap.parse_args(argv)
    lock = guard.BenchLock(bench.BENCH_CACHE / "bench.lock", sys.argv)
    try:
        lock.acquire()
    except guard.BenchBusy as e:
        print(f"refusing to start: {e}", file=sys.stderr)
        return 2
    try:
        doc = asyncio.run(run(args))
    finally:
        lock.release()
    args.export.parent.mkdir(parents=True, exist_ok=True)
    args.export.with_suffix(".json").write_text(json.dumps(doc, indent=1) + "\n")
    if "summary" not in doc:
        return 3
    args.export.with_suffix(".md").write_text(markdown(doc))
    print(json.dumps(doc["summary"], indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
