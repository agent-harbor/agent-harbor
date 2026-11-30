#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The TTS decode integration study's client, run from m4 by the driver
while the study container serves (README.md, "Running it"):

    venv/bin/python integ_runner.py run --prereg-commit SHA --raw RUN/raw.json --audio RUN/audio
    venv/bin/python integ_runner.py stt --raw RUN/raw.json            # after the talker is back
    python3 integ_analysis.py export RUN/raw.json --prereg-commit SHA --out results/<date>-tts-decode-integ
    python3 check_integ_results.py results/<date>-tts-decode-integ.json
    python3 listening.py sheet --raw RUN/raw.json                       # the operator's listening check

`run`, everything prereg.json "run" registers, in order:
1. refuses unless the pre-registration is approved (prerun_check's rule),
   its commit is an ancestor of HEAD and every registered file is
   unchanged since it, and the driver holds the
   gpu2 lock (it is never taken, written or released here);
2. runs the pre-run check inside the study image (prerun_check.py, no GPU)
   and refuses unless it passes;
3. reads the serving process's start and install records
   (<work>/integ-events.jsonl on gpu-server-002, read-only);
4. the blocks: before each, writes the block's arm into <work>/arm (the
   study's one registered change) and reads it back, checks GET /health
   (no client, the registered sources); then one connection per block:
   session.update with first_audio.py's instructions, greedy text
   decoding (x_text_decoding), no turn detection; the "Hello!" warm-up,
   unmeasured; the registered prompts as text items. Every reply's audio
   is saved as a 24 kHz PCM16 WAV under --audio (the deltas as received),
   with its delta arrivals; gpu-server-002's load1 every 5 s and the
   container's cgroup CPU counters around the block (read-only);
5. the context checks: the graph arm, a session whose instructions carry
   the registered screen context (latency/context_limit.py's
   instructions(), the conductor's), one text prompt, its timings
   (context_prefill, oom_recovery, gpu_state_released) and /health after;
6. the study's records and the talker's log lines (read-only), into the
   raw record.
`stt` transcribes every measured reply's WAV once through voice-stt
(:8771, the registered model and language), sequentially, after the run,
so that the transcription never competes with the talker for the host.

Nothing is played aloud and no microphone is opened. Kills nothing: the
only processes it starts are its own ssh clients.
"""

# cspell:ignore prereg jsonl loadavg minicpm

from __future__ import annotations

import argparse
import asyncio
import base64
import hashlib
import json
import shlex
import subprocess
import sys
import time
import urllib.error
import urllib.request
import uuid
import wave
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[3]
LATENCY = HERE.parents[1] / "latency"
for _p in (HERE, LATENCY):
    if str(_p) not in sys.path:
        sys.path.insert(0, str(_p))

import talker_cpushares_ab as ab

import integ_analysis as ia
import prerun_check  # the approval rule, shared with the check in the image

SR = 24000
EVENTS = "integ-events.jsonl"  # integ_decode.EVENTS
STT_TIMEOUT = 120

PROBE = r"""set -e
set -- $(docker inspect -f '{{{{.Id}}}} {{{{.HostConfig.CpuShares}}}} {{{{.State.StartedAt}}}}' {container})
d=/sys/fs/cgroup/system.slice/docker-$1.scope
echo "id $1"; echo "shares $2"; echo "started $3"
echo "weight $(cat $d/cpu.weight)"
sed 's/^/psi /' $d/cpu.pressure
grep '^usage_usec ' $d/cpu.stat
echo "load $(cat /proc/loadavg)"
echo "now $(date +%s.%N)"
"""


def git(*args: str) -> str:
    r = subprocess.run(["git", "-C", str(REPO), *args], capture_output=True, text=True, check=False)
    if r.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)}: {r.stderr.strip()[:300]}")
    return r.stdout


def registration_problems(prereg: dict, commit: str) -> list[str]:
    """The pre-registration commit is an ancestor of HEAD, its prereg.json
    is the one on disk, and every file it registers is unchanged since."""
    p = []
    try:
        git("merge-base", "--is-ancestor", commit, "HEAD")
    except RuntimeError as e:
        return [f"{commit} is not an ancestor of HEAD: {e}"]
    files = [ia.PREREG_REL, *prereg["registered_files"]]
    for rel in files:
        at = subprocess.run(["git", "-C", str(REPO), "show", f"{commit}:{rel}"], capture_output=True,
                            check=False).stdout
        now = (REPO / rel).read_bytes() if (REPO / rel).is_file() else b""
        if not at:
            p.append(f"{rel} is not in {commit}")
        elif at != now:
            p.append(f"{rel} changed since {commit}")
    return p


def ssh(host: str, cmd: str, timeout: float = 60) -> subprocess.CompletedProcess:
    return subprocess.run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", host, cmd],
                          capture_output=True, text=True, timeout=timeout, check=False)


def ssh_out(host: str, cmd: str, timeout: float = 60) -> str:
    r = ssh(host, cmd, timeout)
    if r.returncode != 0:
        raise RuntimeError(f"ssh {host} failed ({r.returncode}): {r.stderr.strip()[:300]}")
    return r.stdout


def prerun_command(prereg: dict) -> str:
    """The registered pre-run check (README.md), as one shell line for gpu-server-002."""
    img, base = prereg["image"]["tag"], prereg["image"]["base_tag"]
    return (f"docker run --rm --entrypoint python -v $HOME/voice-poc/hf:/hf:ro "
            f"-e INTEG_IMAGE_LAYERS=\"$(docker image inspect -f '{{{{json .RootFS.Layers}}}}' {img})\" "
            f"-e INTEG_BASE_ID=\"$(docker image inspect -f '{{{{.Id}}}}' {base})\" "
            f"-e INTEG_BASE_LAYERS=\"$(docker image inspect -f '{{{{json .RootFS.Layers}}}}' {base})\" "
            f"{img} /integ/prerun_check.py")


def run_prerun(host: str, prereg: dict) -> dict:
    r = ssh(host, prerun_command(prereg), timeout=300)
    try:
        result = json.loads(r.stdout)
    except ValueError:
        result = None
    return {"exit_code": r.returncode, "result": result, "stderr": r.stderr[-2000:],
            "error": None if result is not None else f"no JSON from the pre-run check: {r.stdout[-500:]!r}"}


def probe(host: str, container: str) -> dict:
    return ab.parse_probe(ssh_out(host, PROBE.format(container=shlex.quote(container))))


def events(host: str, work: str) -> list[dict]:
    """The serving process's records since its latest start record."""
    out = ssh_out(host, f"cat {work}/{EVENTS}", timeout=60)
    recs = [json.loads(ln) for ln in out.splitlines() if ln.strip()]
    starts = [i for i, r in enumerate(recs) if r.get("event") == "start"]
    return recs[starts[-1]:] if starts else recs


def set_arm(host: str, work: str, arm: str) -> str:
    if arm not in ia.ARMS:
        raise ValueError(f"arm {arm!r} is not registered")
    return ssh_out(host, f"printf %s {arm} > {work}/arm && cat {work}/arm").strip()


def write_wav(path: Path, pcm: bytes) -> str:
    path.parent.mkdir(parents=True, exist_ok=True)
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(SR)
        w.writeframes(pcm)
    return hashlib.sha256(path.read_bytes()).hexdigest()


async def one_reply(ws, events_q: asyncio.Queue, prompt: str) -> dict:
    """Ask `prompt` as a text user item and read the reply until
    response.done (ab.one_reply's protocol), keeping the PCM and the
    x.talker.timing events."""
    await ws.send(json.dumps({"type": "conversation.item.create", "item": {
        "type": "message", "role": "user", "content": [{"type": "input_text", "text": prompt}]}}))
    t0 = time.monotonic()
    await ws.send(json.dumps({"type": "response.create"}))
    r = {"prompt": prompt, "chunks": [], "text": "", "status": None, "rid": None, "timings": [], "_pcm": []}
    while True:
        ev = await asyncio.wait_for(events_q.get(), 180)
        t = ev["_t"] - t0
        if ev["type"] == "response.created":
            r["rid"] = ev["response"]["id"]
        elif ev["type"] == "response.audio_transcript.delta":
            r["text"] += ev["delta"]
        elif ev["type"] == "response.audio.delta":
            pcm = base64.b64decode(ev["delta"])
            r["_pcm"].append(pcm)
            r["chunks"].append([round(t, 4), round(len(pcm) // 2 / SR, 5)])
        elif ev["type"] == "x.talker.timing":
            r["timings"].append({k: v for k, v in ev.items() if k not in ("_t", "event_id", "type")})
        elif ev["type"] == "response.done":
            r["done_client"] = round(t, 4)
            r["status"] = ev["response"]["status"]
            r["rid"] = ev["response"]["id"]
            break
        elif ev["type"] == "error":
            r.setdefault("errors", []).append(ev["error"])
    return r


class Session:
    """One WebSocket connection to the study server, with its reader."""

    def __init__(self, url: str):
        self.url, self.clients_max = url, 0

    async def __aenter__(self):
        import websockets

        self.ws = await websockets.connect(self.url, max_size=32 * 1024 * 1024, open_timeout=30).__aenter__()
        self.q: asyncio.Queue = asyncio.Queue()

        async def read():
            async for raw in self.ws:
                ev = json.loads(raw)
                ev["_t"] = time.monotonic()
                n = ev.get("clients") if ev["type"] == "x.talker.clients" else (ev.get("session") or {}).get(
                    "x_clients")
                if isinstance(n, int):
                    self.clients_max = max(self.clients_max, n)
                await self.q.put(ev)

        self.reader = asyncio.create_task(read())
        return self

    async def __aexit__(self, *exc):
        self.reader.cancel()
        await self.ws.__aexit__(*exc)

    async def update(self, instructions: str, decoding: str) -> None:
        await self.ws.send(json.dumps({"type": "session.update", "session": {
            "instructions": instructions, "turn_detection": None, "modalities": ["audio", "text"],
            "x_text_decoding": decoding}}))

    async def ask(self, prompt: str) -> dict:
        return await one_reply(self.ws, self.q, prompt)


def keep_audio(r: dict, audio: Path, name: str) -> dict:
    pcm = b"".join(r.pop("_pcm"))
    r["wav"] = f"{name}.wav"
    r["wav_sha256"] = write_wav(audio / r["wav"], pcm)
    return r


async def run_block(args, prereg: dict, plan: dict, prompts: list[str], instructions: str) -> dict:
    held, owner = ab.lock_held_by_driver()
    if not held:
        raise SystemExit(f"stopping before block {plan['block']}: the driver does not hold the gpu2 lock ({owner!r})")
    arm_file = set_arm(args.host, args.work, plan["arm"])
    h = ab.health(args.health)
    blk = {"block": plan["block"], "arm": plan["arm"], "arm_file": arm_file, "lock_held_by_driver": held,
           "lock_owner": owner, "health_before": h, "replies": []}
    if h.get("clients") != 0:
        raise SystemExit(f"stopping before block {plan['block']}: health {h}")
    samples: list = []
    sampler = asyncio.create_task(ab.sample_load(args.host, samples))
    await asyncio.sleep(0.5)
    blk["cgroup_start"] = probe(args.host, args.container)
    run = prereg["run"]
    async with Session(args.talker) as s:
        await s.update(instructions, run["text_decoding"])
        w = await s.ask(run["warmup"])
        w.pop("_pcm")
        w.pop("chunks")
        blk["warmup"] = w
        for idx in plan["prompt_indices"]:
            r = await s.ask(prompts[idx])
            r["prompt_index"] = idx
            keep_audio(r, args.audio, f"b{plan['block']}-{plan['arm']}-p{idx}")
            blk["replies"].append(r)
            print(f"  block {plan['block']} {plan['arm']} [{idx}] {r['status']} audio "
                  f"{sum(x for _, x in r['chunks']):.2f}s done {r.get('done_client')}s :: {r['text'][:50]!r}",
                  flush=True)
        blk["clients_max"] = s.clients_max
    blk["cgroup_end"] = probe(args.host, args.container)
    sampler.cancel()
    try:
        await sampler
    except asyncio.CancelledError:
        pass
    blk["load_samples"] = samples
    return blk


async def context_checks(args, prereg: dict) -> list[dict]:
    import context_limit

    reg = prereg["bars"]
    out = []
    arm_file = set_arm(args.host, args.work, reg["context_arm"])
    for tokens in prereg["run"]["context_tokens"]:
        for rep in range(1, reg["context_runs"] + 1):
            h = ab.health(args.health)
            if h.get("clients") != 0:
                raise SystemExit(f"stopping before the context check {tokens}/{rep}: health {h}")
            async with Session(args.talker) as s:
                await s.update(context_limit.instructions(tokens), prereg["run"]["text_decoding"])
                r = await s.ask(prereg["run"]["context_prompt"])
                r.pop("_pcm")
                clients = s.clients_max
            out.append({"tokens": tokens, "rep": rep, "arm_file": arm_file, "health_before": h,
                        "reply": r, "clients_max": clients, "health_after": ab.health(args.health)})
            print(f"  context {tokens} rep {rep}: {r['status']} "
                  f"{[t.get('stage') for t in r['timings']]}", flush=True)
    return out


async def run(args) -> dict:
    prereg, sha = ia.load_prereg()
    problems = prerun_check.approval_problems(prereg) + registration_problems(prereg, args.prereg_commit)
    if problems:
        raise SystemExit("refusing to run: " + "; ".join(problems))
    held, owner = ab.lock_held_by_driver()
    if not held:
        raise SystemExit(f"refusing to run: the driver does not hold the gpu2 lock ({owner!r})")
    prompts, instructions = ab.fixture_prompts()
    if prompts != prereg["run"]["prompts"] or instructions != prereg["run"]["instructions"]:
        raise SystemExit("first_audio.py's prompts or instructions are not the registered ones")
    pre = run_prerun(args.host, prereg)
    if pre["exit_code"] != 0 or not (pre["result"] or {}).get("ok"):
        raise SystemExit(f"refusing to run: the pre-run check failed: {pre}")
    recs = events(args.host, args.work)
    install = next((e for e in recs if e.get("event") == "install"), None)
    if install is None:
        raise SystemExit("the serving process has no install record yet (still loading?)")
    raw = {"schema": ia.RAW_SCHEMA, "prereg": prereg, "prereg_sha256": sha, "prereg_commit": args.prereg_commit,
           "client_host": args.client_host, "started": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
           "prerun": pre, "container_start": probe(args.host, args.container), "health_start": ab.health(args.health),
           "install": install, "blocks": [], "client_modules": {
               m: hashlib.sha256((LATENCY / m).read_bytes()).hexdigest() for m in
               ("talker_cpushares_ab.py", "context_limit.py", "first_audio.py")}}
    try:
        for plan in ia.plan_blocks(prereg):
            raw["blocks"].append(await run_block(args, prereg, plan, prompts, instructions))
        raw["context_checks"] = await context_checks(args, prereg)
    finally:
        raw["ended"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        raw["events"] = events(args.host, args.work)
        start = raw["container_start"]["now"]
        log = ssh_out(args.host, f"docker logs --since {int(start) - 600} {shlex.quote(args.container)} 2>&1",
                      timeout=120)
        raw["log_lines"] = [ln for ln in log.splitlines() if ab.is_evidence_line(ln)]
        raw["container_end"] = probe(args.host, args.container)
        mem = ssh(args.host, f"cat {args.work}/memory-attribution.json")
        raw["memory_stage"] = json.loads(mem.stdout) if mem.returncode == 0 and mem.stdout.strip() else None
        args.raw.parent.mkdir(parents=True, exist_ok=True)
        args.raw.write_text(json.dumps(raw, indent=1) + "\n")
        print(f"wrote {args.raw}", flush=True)
    return raw


# --------------------------------------------------------------------------
# STT
# --------------------------------------------------------------------------


def multipart(fields: dict, data: bytes) -> tuple[bytes, str]:
    """A multipart/form-data body (RFC 7578) with the WAV as `file`."""
    b = uuid.uuid4().hex
    parts = [f'--{b}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode() for k, v in fields.items()]
    parts.append(f'--{b}\r\nContent-Disposition: form-data; name="file"; filename="r.wav"\r\n'
                 "Content-Type: audio/wav\r\n\r\n".encode() + data + b"\r\n")
    parts.append(f"--{b}--\r\n".encode())
    return b"".join(parts), f"multipart/form-data; boundary={b}"


def transcribe(url: str, data: bytes, model: str, language: str) -> dict:
    """POST /v1/audio/transcriptions (OpenAI-compatible, speaches), retried once after 2 s."""
    err = None
    for attempt in (1, 2):
        body, ctype = multipart({"model": model, "language": language, "response_format": "json"}, data)
        req = urllib.request.Request(url.rstrip("/") + "/v1/audio/transcriptions", data=body,
                                     headers={"Content-Type": ctype}, method="POST")
        t0 = time.perf_counter()
        try:
            with urllib.request.urlopen(req, timeout=STT_TIMEOUT) as r:
                d = json.loads(r.read().decode())
            return {"text": (d.get("text") or "").strip(), "secs": round(time.perf_counter() - t0, 3),
                    "attempts": attempt}
        except (urllib.error.URLError, OSError, ValueError) as e:
            err = f"{type(e).__name__}: {str(e)[:200]}"
            if attempt == 1:
                time.sleep(2)
    return {"text": "", "error": err, "attempts": 2}


def stt(args) -> dict:
    raw = json.loads(args.raw.read_text())
    reg = raw["prereg"]["perceptual"]
    results = {}
    for blk in raw["blocks"]:
        for r in blk["replies"]:
            path = args.audio / r["wav"]
            data = path.read_bytes()
            if hashlib.sha256(data).hexdigest() != r["wav_sha256"]:
                raise SystemExit(f"{path} is not the WAV the run wrote")
            results[r["wav"]] = transcribe(args.stt_url, data, reg["stt_model"], reg["stt_language"])
            print(f"  {r['wav']}: {results[r['wav']].get('text', '')[:60]!r}", flush=True)
    raw["stt"] = {"url": args.stt_url, "model": reg["stt_model"], "language": reg["stt_language"],
                  "at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "results": results}
    args.raw.write_text(json.dumps(raw, indent=1) + "\n")
    print(f"wrote {args.raw}", flush=True)
    return raw


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--prereg-commit", required=True)
    r.add_argument("--raw", type=Path, required=True)
    r.add_argument("--audio", type=Path, required=True)
    r.add_argument("--talker", default="ws://gpu-server-002.home.arpa:8779/v1/realtime")
    r.add_argument("--health", default="http://gpu-server-002.home.arpa:8779/health")
    r.add_argument("--host", default="gpu-server-002")
    r.add_argument("--container", default="vuc-integ")
    r.add_argument("--work", default="~/vuc-integ/work", help="the study's work directory on the host")
    r.add_argument("--client-host", default="m4")
    s = sub.add_parser("stt")
    s.add_argument("--raw", type=Path, required=True)
    s.add_argument("--audio", type=Path, required=True)
    s.add_argument("--stt-url", default="http://gpu-server-002.home.arpa:8771")
    args = ap.parse_args(argv)
    if args.cmd == "run":
        asyncio.run(run(args))
    else:
        stt(args)
    return 0


if __name__ == "__main__":
    sys.exit(main())
