#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Bulgarian STT runs against gpu-server-002's voice-stt (:8771)
(preregistration.md § STT): the fixture under 12 conditions, and the TTS
candidates' round trip through the best one.

    python3 bg_stt.py dev [--n 6]                       # a few development calls, no lock, never exported
    python3 bg_stt.py stt --prereg-commit SHA           # the measured run (needs the gpu2 lock)
    python3 bg_stt.py roundtrip --prereg-commit SHA --stt-run RUN.json --tts-run T.json ...

Conditions: {turbo, large-v3} × {language=bg, auto-detect} × {no prompt, the
group's identifier prompt, that prompt + the Bulgarian hint} (fixture.PROMPTS).
turbo is deepdml/faster-whisper-large-v3-turbo-ct2 (voice-stt's default),
large-v3 is Systran/faster-whisper-large-v3, both served by speaches.

A measured run refuses to start unless: the corpus on disk matches the
committed manifest (fixture.check); the pre-registration commit is an
ancestor of HEAD and the pre-registered files are unchanged since it; this
track holds the gpu2 lock (~/vuc-work.noindex/gpu2-lock with an owner file
naming "bg"); and voice-stt lists both models. This bench never takes the
lock itself and starts, restarts or stops nothing on gpu-server-002.

Requests are sequential, in one seeded shuffle of every (utterance,
condition) pair. A request that fails is retried once after 2 s; a second
failure is recorded as an error, and scoring treats its transcript as empty.
Each request records its wall time, the language speaches reports
(response_format=verbose_json) and m4's 1-minute load; both hosts' loads are
recorded at the start, every LOAD_EVERY requests and at the end.

Standard library only (with ../latency/guard.py).
"""

from __future__ import annotations

import argparse
import json
import os
import random
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path
from urllib.parse import urlparse

HERE = Path(__file__).resolve().parent
for _p in (HERE, HERE.parent / "latency", HERE.parent / "conductor", HERE.parent / "keys"):
    if str(_p) not in sys.path:
        sys.path.insert(0, str(_p))

import fixture  # noqa: E402
import guard  # noqa: E402
from inference_node_key import auth_headers  # noqa: E402

SCHEMA_RUN = "voice-poc.bulgarian.stt-run.v1"
STT_URL = "http://gpu-server-002.home.arpa:8771"
SERVER_HOST = "gpu-server-002.home.arpa"
MODELS = {"turbo": "deepdml/faster-whisper-large-v3-turbo-ct2", "large-v3": "Systran/faster-whisper-large-v3"}
LANGS = ("bg", "auto")
CONDITIONS = tuple(f"{m}|{lang}|{p}" for m in MODELS for lang in LANGS for p in fixture.PROMPTS)
SEED = 20261126
LOAD_EVERY = 120
TIMEOUT = 120
WORK = Path(os.environ.get("VUC_BG_WORK", Path.home() / "vuc-work.noindex/bg"))
LOCK = Path(os.environ.get("VUC_GPU2_LOCK", Path.home() / "vuc-work.noindex/gpu2-lock"))
LOCK_OWNER = LOCK.with_name(LOCK.name + ".owner")
TRACK = "bg"
# The files the pre-registration commit freezes (paths relative to this directory).
PREREGISTERED = ("preregistration.md", "fixture.py", "scoring.py", "bg_stt.py", "tts.py", "stress.py",
                 "corpora/bg-fixture-manifest.json", "stress/stress-pairs.json")
UNREACHABLE_EXIT = 3
REFUSED_EXIT = 4


def parse(condition: str) -> dict:
    m, lang, p = condition.split("|")
    return {"model": MODELS[m], "language": None if lang == "auto" else lang, "prompt_kind": p}


def prompt_for(group: str, prompt_kind: str) -> str | None:
    return fixture.group_prompts(group)[prompt_kind]


def multipart(fields: dict, wav: bytes) -> tuple[bytes, str]:
    """A multipart/form-data body (RFC 7578) with the WAV as `file`."""
    b = uuid.uuid4().hex
    parts = []
    for k, v in fields.items():
        parts.append(f'--{b}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode())
    parts.append(f'--{b}\r\nContent-Disposition: form-data; name="file"; filename="u.wav"\r\n'
                 "Content-Type: audio/wav\r\n\r\n".encode() + wav + b"\r\n")
    parts.append(f"--{b}--\r\n".encode())
    return b"".join(parts), f"multipart/form-data; boundary={b}"


def transcribe(url: str, wav: bytes, model: str, language: str | None, prompt: str | None) -> dict:
    """POST /v1/audio/transcriptions (OpenAI-compatible, speaches): text and detected language."""
    fields = {"model": model, "response_format": "verbose_json"}
    if language:
        fields["language"] = language
    if prompt:
        fields["prompt"] = prompt
    body, ctype = multipart(fields, wav)
    # The inference node's key, when this host has one (IN-AREQ9; keys/inference_node_key.py).
    req = urllib.request.Request(url.rstrip("/") + "/v1/audio/transcriptions", data=body,
                                 headers={"Content-Type": ctype, **auth_headers(url)}, method="POST")
    with urllib.request.urlopen(req, timeout=TIMEOUT) as r:
        d = json.loads(r.read().decode())
    return {"text": (d.get("text") or "").strip(), "language": d.get("language")}


def request_once_retry(url, wav, cond: dict, prompt) -> dict:
    err = None
    for attempt in (1, 2):
        t0 = time.perf_counter()
        try:
            out = transcribe(url, wav, cond["model"], cond["language"], prompt)
            out.update(secs=round(time.perf_counter() - t0, 4), attempts=attempt)
            return out
        except (urllib.error.URLError, OSError, ValueError) as e:
            err = f"{type(e).__name__}: {str(e)[:200]}"
            if attempt == 1:
                time.sleep(2)
    return {"text": "", "language": None, "secs": None, "attempts": 2, "error": err}


def models_listed(url: str) -> list[str]:
    # The inference node's key, when this host has one (IN-AREQ9; keys/inference_node_key.py).
    req = urllib.request.Request(url.rstrip("/") + "/v1/models", headers=auth_headers(url))
    with urllib.request.urlopen(req, timeout=10) as r:
        return [m["id"] for m in json.loads(r.read().decode())["data"]]


def service_or_exit(url: str) -> None:
    u = urlparse(url)
    try:
        socket.create_connection((u.hostname, u.port or 80), timeout=5).close()
        listed = models_listed(url)
    except (OSError, ValueError, KeyError) as e:
        raise SystemExit(f"voice-stt at {url} does not answer ({type(e).__name__}: {e}); "
                         "this bench starts nothing there, so it stops") from e
    missing = [m for m in MODELS.values() if m not in listed]
    if missing:
        raise SystemExit(f"voice-stt does not list {missing}; stopping")


def lock_problems(lock: Path = LOCK, owner: Path = LOCK_OWNER, track: str = TRACK) -> list[str]:
    """Why this track does not hold the gpu2 lock (empty when it does)."""
    if not lock.is_dir():
        return [f"{lock} does not exist: the gpu2 lock is not held (the driver says when to take it)"]
    try:
        who = owner.read_text().strip()
    except OSError:
        return [f"{owner} is missing: cannot tell who holds the gpu2 lock"]
    if not who.split()[:1] == [track]:
        return [f"the gpu2 lock is held by {who!r}, not {track!r}"]
    return []


def git(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(["git", "-C", str(HERE), *args], capture_output=True, text=True)


def prereg_problems(sha: str) -> list[str]:
    """The pre-registration commit must be in HEAD's history, and the
    pre-registered files unchanged since it (committed and in the work tree)."""
    if git("merge-base", "--is-ancestor", sha, "HEAD").returncode != 0:
        return [f"{sha} is not an ancestor of HEAD"]
    problems = []
    for rel in PREREGISTERED:
        shown = git("show", f"{sha}:./{rel}")
        if shown.returncode != 0:
            problems.append(f"{rel} is not in {sha}")
        elif (HERE / rel).read_text() != shown.stdout:
            problems.append(f"{rel} changed since the pre-registration commit {sha}")
    return problems


def head_sha() -> str:
    return git("rev-parse", "HEAD").stdout.strip()


def loads() -> dict:
    return {"m4": guard.host_load(), "server": guard.server_load(SERVER_HOST)}


def run_plan(plan: list[dict], url: str, meta: dict) -> dict:
    """Send every planned request in order; the run record (raw, unscored)."""
    rec = {"schema": SCHEMA_RUN, **meta, "stt_url": url, "loads": [{"at_request": 0, **loads()}],
           "started": round(time.time(), 3), "requests": []}
    wavs: dict[str, bytes] = {}
    for seq, p in enumerate(plan):
        if p["wav_path"] not in wavs:
            wavs[p["wav_path"]] = Path(p["wav_path"]).read_bytes()
        cond = parse(p["condition"])
        prompt = prompt_for(p["group"], cond["prompt_kind"])
        load1 = os.getloadavg()[0]
        out = request_once_retry(url, wavs[p["wav_path"]], cond, prompt)
        rec["requests"].append({**{k: v for k, v in p.items() if k != "wav_path"}, "seq": seq, "prompt": prompt,
                                "m4_load1": round(load1, 2), **out})
        if (seq + 1) % LOAD_EVERY == 0:
            rec["loads"].append({"at_request": seq + 1, **loads()})
            print(f"{seq + 1}/{len(plan)}", flush=True)
    rec["loads"].append({"at_request": len(plan), **loads()})
    rec["finished"] = round(time.time(), 3)
    return rec


def stt_plan(wav_dir: Path, seed: int = SEED) -> list[dict]:
    plan = [{"kind": "fixture", "id": it["id"], "group": it["group"], "set": it["set"], "condition": c,
             "wav_path": str(wav_dir / fixture.cm.wav_name(it))} for it in fixture.items() for c in CONDITIONS]
    random.Random(seed).shuffle(plan)
    return plan


def roundtrip_plan(tts_runs: list[dict], condition: str, tts_root: Path, seed: int = SEED) -> list[dict]:
    by = {it["id"]: it for it in fixture.items()}
    plan = []
    for run in tts_runs:
        for j in run["items"]:
            if not j.get("wav"):
                continue  # no audio (e.g. MMS-TTS given only Latin): scored as an empty transcript
            it = by[j["id"]]
            plan.append({"kind": "roundtrip", "candidate": run["candidate"], "id": j["id"], "form": j["form"],
                         "group": it["group"], "set": it["set"], "condition": condition, "sha256": j["sha256"],
                         "wav_path": str(tts_root / run["candidate"] / j["wav"])})
    random.Random(seed).shuffle(plan)
    return plan


def refuse(problems: list[str]) -> int:
    print("refusing to run:\n  " + "\n  ".join(problems), file=sys.stderr)
    return REFUSED_EXIT


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    d = sub.add_parser("dev")
    d.add_argument("--n", type=int, default=6)
    for name in ("stt", "roundtrip"):
        s = sub.add_parser(name)
        s.add_argument("--prereg-commit", required=True)
        s.add_argument("--out")
        if name == "roundtrip":
            s.add_argument("--stt-run", required=True)
            s.add_argument("--tts-run", action="append", required=True)
    ap.add_argument("--stt-url", default=STT_URL)
    ap.add_argument("--wav-dir", default=str(fixture.WAV_DIR))
    a = ap.parse_args(argv)
    wav_dir = Path(a.wav_dir)

    problems = fixture.check(wav_dir=wav_dir)
    if problems:
        return refuse(problems)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    if a.cmd == "dev":
        service_or_exit(a.stt_url)
        plan = stt_plan(wav_dir, seed=int(time.time()))[: a.n]
        rec = run_plan(plan, a.stt_url, {"mode": "development", "note": "not a measured run; never exported"})
        out = WORK / "runs" / f"dev-{stamp}.json"
    else:
        problems = prereg_problems(a.prereg_commit) + lock_problems()
        if problems:
            return refuse(problems)
        service_or_exit(a.stt_url)
        meta = {"mode": "measured", "prereg_commit": a.prereg_commit, "head": head_sha(), "seed": SEED,
                "conditions": list(CONDITIONS), "manifest_sha256": fixture.cm.load_manifest(fixture.MANIFEST)
                ["corpus_sha256"], "lock_owner": LOCK_OWNER.read_text().strip()}
        if a.cmd == "stt":
            plan = stt_plan(wav_dir)
            out = Path(a.out) if a.out else WORK / "runs" / f"stt-{stamp}.json"
        else:
            import export  # noqa: PLC0415 - the best-condition rule lives with the scoring of the export

            stt_run = json.loads(Path(a.stt_run).read_text())
            best = export.best_condition(export.stt_scores(stt_run))
            tts_runs = [json.loads(Path(p).read_text()) for p in a.tts_run]
            plan = roundtrip_plan(tts_runs, best["condition"], WORK / "tts")
            meta.update(best_condition=best, stt_run_sha256=fixture.cm.sha256_of(Path(a.stt_run)),
                        tts_runs=[{"candidate": r["candidate"], "sha256": fixture.cm.sha256_of(Path(p))}
                                  for r, p in zip(tts_runs, a.tts_run)])
            out = Path(a.out) if a.out else WORK / "runs" / f"roundtrip-{stamp}.json"
        rec = run_plan(plan, a.stt_url, meta)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(rec, indent=1, ensure_ascii=False) + "\n")
    errors = sum(1 for r in rec["requests"] if r.get("error"))
    print(f"wrote {out} ({len(rec['requests'])} requests, {errors} errors)")
    if a.cmd == "dev":
        import scoring  # noqa: PLC0415

        by = {it["id"]: it for it in fixture.items()}
        for r in rec["requests"]:
            sc = scoring.score(by[r["id"]], r["text"])
            print(f"{r['id']} {r['condition']} lang={r['language']} {r['secs']}s cer={sc['char_edits']}/"
                  f"{sc['ref_chars']} ids {sc['ids_hit']}/{sc['ids']}: {r['text']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
