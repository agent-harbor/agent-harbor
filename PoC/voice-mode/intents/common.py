# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""What the VUC-I1 and VUC-I2 benches and checkers share: percentiles, the
run's provenance (git commit, pre-registration commit, host and server
load), an LLM client that keeps llama.cpp's per-call timings, and a
standard-library client of voice-stt.

voice-stt's client here is a plain multipart POST to the OpenAI-compatible
/v1/audio/transcriptions route with the fields the conductor's client sends
(../conductor/stt.py HttpSTT.transcribe: file, model, response_format json,
language en, prompt). It is standard library only because the conductor
venv (aiohttp, numpy) is not on m4; the request is the same. Route:
https://platform.openai.com/docs/api-reference/audio/createTranscription

Standard library only.
"""

from __future__ import annotations

import json
import math
import os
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
REPO = HERE.parents[2]
sys.path.insert(0, str(HERE.parent / "brief"))
sys.path.insert(0, str(HERE.parent / "latency"))
sys.path.insert(0, str(HERE.parent / "keys"))

import guard  # noqa: E402  (host_load, server_load: read-only probes)
import llm  # noqa: E402
from inference_node_key import auth_headers  # noqa: E402

LLM_HOST = "gpu-server-001.home.arpa"
STT_HOST = "gpu-server-002.home.arpa"
STT_URL = "http://gpu-server-002.home.arpa:8771"
STT_MODEL = "deepdml/faster-whisper-large-v3-turbo-ct2"  # T1's (latency/stt_prompt_bench.STT_MODEL)
UNREACHABLE_EXIT = 3


def pct(vals: list[float], q: float) -> float | None:
    """The q-quantile by linear interpolation between closest ranks (as
    latency/stt_prompt_bench.pct); None for no values."""
    v = sorted(vals)
    if not v:
        return None
    k = (len(v) - 1) * q
    lo, hi = math.floor(k), math.ceil(k)
    return round(v[lo] + (v[hi] - v[lo]) * (k - lo), 4)


def spread(vals: list[float]) -> dict:
    return {"n": len(vals), "median": pct(vals, 0.5), "p10": pct(vals, 0.1), "p90": pct(vals, 0.9)}


def git(*args: str) -> str:
    """git in this checkout. GIT_NO_LAZY_FETCH: an unknown commit (a forged
    pre-registration SHA) must fail at once, not start a fetch from the
    promisor remote (https://git-scm.com/docs/git#Documentation/git.txt-GITNOLAZYFETCH)."""
    env = {**os.environ, "GIT_NO_LAZY_FETCH": "1"}
    return subprocess.run(["git", "-C", str(REPO), *args], capture_output=True, text=True, check=True,
                          env=env).stdout.strip()


def head_commit() -> dict:
    return {"sha": git("rev-parse", "HEAD"), "dirty": bool(git("status", "--porcelain", "--", str(HERE)))}


def prereg_commit(manifest: Path) -> str:
    """The commit that added the manifest: the pre-registration."""
    rel = manifest.resolve().relative_to(REPO)
    out = git("log", "--diff-filter=A", "--format=%H", "--", str(rel)).splitlines()
    if not out:
        raise RuntimeError(f"{rel} is not committed: pre-register it before any measured run")
    return out[-1]


def manifest_at(sha: str, manifest: Path) -> dict:
    rel = manifest.resolve().relative_to(REPO)
    return json.loads(git("show", f"{sha}:{rel}"))


def commit_time(sha: str) -> int:
    return int(git("show", "-s", "--format=%ct", sha))


def loads(*servers: str) -> dict:
    return {"host": guard.host_load(), **{s: guard.server_load(s) for s in servers}}


class TimedClient(llm.Client):
    """llm.Client that keeps the last reply's llama.cpp `timings` (prompt and
    generation tokens and rates), so a latency figure can be explained."""

    def __init__(self, **kw):
        super().__init__(**kw)
        self.last_timings: dict = {}

    def _post(self, body: dict) -> dict:
        data = super()._post(body)
        self.last_timings = data.get("timings") or {}
        return data


def tcp_probe(url: str, timeout: float = 5.0) -> None:
    u = urlparse(url)
    with socket.create_connection((u.hostname, u.port or 80), timeout=timeout):
        pass


def transcribe(wav: Path, prompt: str | None, url: str = STT_URL, model: str = STT_MODEL,
               timeout: float = 60.0) -> str:
    """One WAV through voice-stt; the text, stripped."""
    boundary = uuid.uuid4().hex
    parts = []

    def field(name: str, value: str) -> None:
        parts.append(f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n{value}\r\n'.encode())

    parts.append(f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="turn.wav"\r\n'
                 "Content-Type: audio/wav\r\n\r\n".encode() + wav.read_bytes() + b"\r\n")
    field("model", model)
    field("response_format", "json")
    field("language", "en")
    if prompt:
        field("prompt", prompt)
    body = b"".join(parts) + f"--{boundary}--\r\n".encode()
    # The inference node's key, when this host has one (IN-AREQ9; keys/inference_node_key.py).
    req = urllib.request.Request(f"{url.rstrip('/')}/v1/audio/transcriptions", data=body,
                                 headers={"content-type": f"multipart/form-data; boundary={boundary}",
                                          **auth_headers(url)})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return (json.load(r).get("text") or "").strip()


def now() -> float:
    return round(time.time(), 3)


def hostname() -> str:
    return os.uname().nodename
