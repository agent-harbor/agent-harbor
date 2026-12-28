# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""What every bake-off server container shares (preregistration.md § Candidates:
"Each GPU model runs in its own container with only the inference stack its
card names"; "A weight that doesn't match refuses the run").

- verify_or_exit: before a server loads anything, every file of its candidate
  under the models directory must match pins.json (../pins.py verify); a
  mismatch stops the container.
- hf_snapshot: some stacks resolve weights by Hugging Face repo id at
  revision `main`. This builds a hub-cache snapshot of the pinned revision
  from the verified local files (symlinks; the cache layout of
  https://huggingface.co/docs/huggingface_hub/guides/manage-cache) and points
  refs/main at it, so with HF_HUB_OFFLINE=1 the stack finds exactly the
  pinned files and downloads nothing.
- serve_json: a one-request-at-a-time HTTP server (POST /synthesize, GET
  /health) for the two wrappers this bake-off writes itself (omni-bg,
  supertonic). The bench sends one request at a time, so serial handling
  measures exactly one synthesis per request.

Standard library only (the model libraries are imported by each server.py).
"""

from __future__ import annotations

import io
import json
import os
import sys
import wave
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

BAKEOFF = Path(__file__).resolve().parents[1]  # pins.py and pins.json sit here, in the repo and in the image
if str(BAKEOFF) not in sys.path:
    sys.path.insert(0, str(BAKEOFF))

import pins  # noqa: E402

MAX_BODY = 64 * 1024


def verify_or_exit(candidate: str, root: Path) -> None:
    rep = pins.verify(pins.load(), candidate, root)
    if rep["problems"]:
        sys.exit(f"{candidate}: the weights are not the pinned ones; refusing to start:\n  "
                 + "\n  ".join(rep["problems"]))
    print(f"{candidate}: {len(rep['files'])} files match pins.json", flush=True)


def hf_snapshot(candidate: str, root: Path, hf_home: Path) -> list[str]:
    """Symlink the candidate's verified files into a hub-cache snapshot of each pinned revision."""
    made = []
    for f in pins.load()["candidates"][candidate]["files"]:
        if "repo" not in f:
            continue
        repo_dir = hf_home / "hub" / ("models--" + f["repo"].replace("/", "--"))
        dst = repo_dir / "snapshots" / f["revision"] / f["path"]
        dst.parent.mkdir(parents=True, exist_ok=True)
        if dst.is_symlink() or dst.exists():
            dst.unlink()
        dst.symlink_to(Path(root) / f["local"])
        (repo_dir / "refs").mkdir(parents=True, exist_ok=True)
        (repo_dir / "refs" / "main").write_text(f["revision"])
        made.append(str(dst))
    return made


def offline_env(hf_home: Path) -> dict:
    """The environment every wrapped stack runs in: no hub access, and torch never unpickles code
    (TORCH_FORCE_WEIGHTS_ONLY_LOAD makes every torch.load weights_only, as ../../bg-tts/safe_load.py does)."""
    return {**os.environ, "HF_HOME": str(hf_home), "HF_HUB_OFFLINE": "1", "TRANSFORMERS_OFFLINE": "1",
            "HF_HUB_DISABLE_TELEMETRY": "1", "TORCH_FORCE_WEIGHTS_ONLY_LOAD": "1"}


def wav_bytes(samples, rate: int) -> bytes:
    """A mono PCM16 WAV from float samples in [-1, 1] (numpy array or any sequence)."""
    import numpy as np  # noqa: PLC0415  (both wrapped stacks ship numpy)

    a = np.asarray(samples, dtype=np.float32).reshape(-1)
    pcm = (np.clip(np.nan_to_num(a), -1.0, 1.0) * 32767.0).round().astype("<i2").tobytes()
    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm)
    return buf.getvalue()


def make_server(synth, health: dict, port: int, host: str = "0.0.0.0") -> HTTPServer:
    """POST /synthesize {"text": str, "seed": int} -> audio/wav; GET /health -> `health`.

    `synth(text, seed)` returns WAV bytes. A bad request is a 400, a failed
    synthesis a 500 with the error, so the bench records it and retries once."""

    class Handler(BaseHTTPRequestHandler):
        def _send(self, code: int, body: bytes, ctype: str) -> None:
            self.send_response(code)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def _json(self, code: int, obj) -> None:
            self._send(code, json.dumps(obj).encode(), "application/json")

        def do_GET(self):  # noqa: N802 - http.server's name
            if self.path == "/health":
                self._json(200, health)
            else:
                self._json(404, {"error": "not found"})

        def do_POST(self):  # noqa: N802
            if self.path != "/synthesize":
                return self._json(404, {"error": "not found"})
            n = int(self.headers.get("Content-Length") or 0)
            if n <= 0 or n > MAX_BODY:
                return self._json(400, {"error": f"body of {n} bytes"})
            try:
                req = json.loads(self.rfile.read(n))
                text, seed = req["text"], req.get("seed")
                if not isinstance(text, str) or not text.strip() or (seed is not None and not isinstance(seed, int)):
                    raise ValueError("text must be non-empty text and seed an integer")
            except (ValueError, KeyError, TypeError) as e:
                return self._json(400, {"error": f"{type(e).__name__}: {e}"})
            try:
                self._send(200, synth(text, seed), "audio/wav")
            except Exception as e:  # noqa: BLE001 - one failed text is that request's error, not the server's end
                self._json(500, {"error": f"{type(e).__name__}: {str(e)[:300]}"})

        def log_message(self, fmt, *args):
            print(fmt % args, flush=True)

    return HTTPServer((host, port), Handler)


def serve_json(synth, health: dict, port: int, host: str = "0.0.0.0") -> None:
    """make_server, then serve until the container stops."""
    srv = make_server(synth, health, port, host)
    print(f"serving on {host}:{srv.server_address[1]}", flush=True)
    srv.serve_forever()
