#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Bulgarian TTS service: Piper bg_BG-dimitar and BgTTS-38M-V2 behind
Kokoro-FastAPI's HTTP shape, on the CPU.

The cascaded talker (../conductor/cascade.py) speaks through Kokoro-FastAPI
(https://github.com/remsky/Kokoro-FastAPI, OpenAI's speech endpoint,
https://platform.openai.com/docs/api-reference/audio/createSpeech). This
service answers the same requests, so the talker needs no new TTS code for
the Bulgarian cascades:

    POST /v1/audio/speech   {"model": "piper-bg" | "bgtts", "voice": "dimitar",
                             "input": "<text>", "response_format": "pcm" | "wav",
                             "speed": 1.0, "stream": true|false}
        -> 200, 24 kHz mono PCM16 (little-endian; "wav": the same in a WAV file)
        -> 400 {"error": ...} for a bad request, 503 while the model loads, 500 if synthesis fails
    GET  /health            -> {"status": "healthy", "models": {...}} (503 "loading" until every model is ready)
    GET  /v1/models         -> {"data": [{"id": "piper-bg"}, {"id": "bgtts"}]}
    GET  /v1/audio/voices   -> {"voices": ["dimitar"]}

`stream` is accepted and ignored: each request is one sentence (the talker
splits the reply), and its audio is sent as soon as it is whole. `speed`
other than 1 is refused rather than silently ignored.

Licences (README.md § Licences and provenance):
- **Piper's engine is GPL-3.0-or-later** (piper-tts,
  https://github.com/OHF-Voice/piper1-gpl; espeak-ng, GPL-3.0). It runs as
  its own process, the stock `piper` program, which this service talks to
  over pipes (piper_proc.py). Nothing GPL is imported into this process;
  the container installs piper-tts in a separate venv. The bg_BG-dimitar
  voice is CC0.
- BgTTS-38M-V2 is Apache-2.0 (self-declared on its card; training data not
  documented), its codec MioCodec MIT, WavLM base+ MIT. They run in this
  process, loaded without unpickling code (safe_load.py, bgtts_engine.py).

CPU only: on gpu-server-002 it runs in its own container with no GPU device
(deploy.sh). Every model file is pinned by revision and sha256 (pins.py).

    python server.py --models DIR [--piper-bin piper] [--port 8773] [--only piper-bg]
"""

from __future__ import annotations

import argparse
import asyncio
import io
import json
import os
import time
import wave
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from aiohttp import web

import pins
from resample import float_to_pcm16, resample_pcm16

RATE = 24000  # Kokoro-FastAPI's PCM rate, which the cascaded talker expects
VOICE = "dimitar"
VOICE_ALIASES = {"dimitar": VOICE, "bg_BG-dimitar-medium": VOICE, "default": VOICE}
MODELS = ("piper-bg", "bgtts")
FORMATS = ("pcm", "wav")
MAX_INPUT_CHARS = 2000
MAX_BODY_BYTES = 64 * 1024


class RequestError(ValueError):
    """A request the service refuses (HTTP 400)."""


def parse_request(body) -> dict:
    """The validated speech request: model, voice, text and format (RequestError when invalid)."""
    if not isinstance(body, dict):
        raise RequestError("the body must be a JSON object")
    model = body.get("model")
    if model not in MODELS:
        raise RequestError(f"model must be one of {', '.join(MODELS)}, got {model!r}")
    voice = VOICE_ALIASES.get(body.get("voice") or VOICE)
    if voice is None:
        raise RequestError(f"voice must be {VOICE!r}, got {body.get('voice')!r}")
    text = body.get("input")
    if not isinstance(text, str) or not text.strip():
        raise RequestError("input must be non-empty text")
    if len(text) > MAX_INPUT_CHARS:
        raise RequestError(f"input is {len(text)} characters; at most {MAX_INPUT_CHARS}")
    fmt = body.get("response_format", "pcm")
    if fmt not in FORMATS:
        raise RequestError(f"response_format must be one of {', '.join(FORMATS)}, got {fmt!r}")
    speed = body.get("speed", 1.0)
    if not isinstance(speed, (int, float)) or isinstance(speed, bool) or abs(float(speed) - 1.0) > 1e-9:
        raise RequestError("only speed 1.0 is supported")
    return {"model": model, "voice": voice, "text": text, "format": fmt}


def wav_bytes(pcm: bytes, rate: int = RATE) -> bytes:
    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm)
    return buf.getvalue()


class PiperEngine:
    """Piper bg_BG-dimitar through its own process (piper_proc.PiperProcess), resampled to 24 kHz."""

    name = "piper-bg"

    def __init__(self, piper_bin: str, models_root: Path, work_dir: Path | None = None):
        from piper_proc import PiperProcess  # noqa: PLC0415 - no GPL code: it runs `piper` as a child

        d = Path(models_root) / pins.PINS["piper-bg"]["dir"]
        self.proc = PiperProcess(piper_bin, d / "bg_BG-dimitar-medium.onnx", d / "bg_BG-dimitar-medium.onnx.json",
                                 work_dir=work_dir)
        self.models_root = Path(models_root)

    async def load(self) -> None:
        problems = pins.verify(self.models_root, ("piper-bg",))
        if problems:
            raise RuntimeError("Piper files are not the pinned ones: " + "; ".join(problems))
        await self.proc.start()
        await self.proc.synthesize("Готов.")  # the first line loads the voice

    async def synthesize(self, text: str) -> bytes:
        pcm, rate = await self.proc.synthesize(text)
        return resample_pcm16(pcm, rate, RATE) if pcm else b""

    async def raw(self, text: str):
        """Piper's own output (PCM16, its rate): BgTTS's speaker reference."""
        return await self.proc.synthesize(text)

    async def close(self) -> None:
        await self.proc.stop()


class BgTtsService:
    """BgTTS-38M-V2 (bgtts_engine.BgTtsEngine) on one worker thread, its speaker from Piper dimitar."""

    name = "bgtts"

    def __init__(self, models_root: Path, piper: PiperEngine, threads: int = 4):
        from bgtts_engine import BgTtsEngine  # noqa: PLC0415 - torch is loaded only when BgTTS is served

        self.engine = BgTtsEngine(models_root, threads=threads)
        self.piper = piper
        self.pool = ThreadPoolExecutor(max_workers=1, thread_name_prefix="bgtts")

    async def load(self) -> None:
        import numpy as np  # noqa: PLC0415

        from bgtts_engine import REFERENCE_TEXT  # noqa: PLC0415

        loop = asyncio.get_running_loop()
        await loop.run_in_executor(self.pool, self.engine.load)
        pcm, rate = await self.piper.raw(REFERENCE_TEXT)
        ref = np.frombuffer(pcm, dtype="<i2").astype(np.float32) / 32768.0
        await loop.run_in_executor(self.pool, self.engine.set_speaker, ref, rate)
        await self.synthesize("Готов.")

    async def synthesize(self, text: str) -> bytes:
        audio = await asyncio.get_running_loop().run_in_executor(self.pool, self.engine.synth, text)
        return float_to_pcm16(audio)

    async def close(self) -> None:
        self.pool.shutdown(wait=False)


class TtsService:
    """The HTTP front. `engines`: model name -> an object with async load(), synthesize(text) -> 24 kHz PCM16, close()."""

    def __init__(self, engines: dict, log=print):
        self.engines = engines
        self.state = {name: "loading" for name in engines}
        self.errors: dict[str, str] = {}
        self.log = log
        self.started = time.time()
        self.requests = 0

    def app(self) -> web.Application:
        app = web.Application(client_max_size=MAX_BODY_BYTES)
        app.router.add_post("/v1/audio/speech", self.speech)
        app.router.add_get("/health", self.health)
        app.router.add_get("/v1/models", self.models)
        app.router.add_get("/v1/audio/voices", self.voices)
        app.on_startup.append(self._startup)
        app.on_cleanup.append(self._cleanup)
        return app

    async def _startup(self, _app):
        self._loading = asyncio.create_task(self.load_all())

    async def load_all(self):
        """Load each engine in order (BgTTS's speaker comes from Piper, so Piper goes first)."""
        for name, engine in self.engines.items():
            t0 = time.monotonic()
            try:
                await engine.load()
                self.state[name] = "ready"
                self.log(f"{name}: ready in {time.monotonic() - t0:.1f} s")
            except Exception as e:  # noqa: BLE001 - reported by /health and on every request for it
                self.state[name] = "failed"
                self.errors[name] = f"{type(e).__name__}: {e}"[:500]
                self.log(f"{name}: failed to load: {self.errors[name]}")

    async def _cleanup(self, _app):
        task = getattr(self, "_loading", None)
        if task is not None and not task.done():
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)
        for engine in self.engines.values():
            await engine.close()

    async def health(self, _request):
        ready = bool(self.engines) and all(s == "ready" for s in self.state.values())
        body = {"status": "healthy" if ready else ("unhealthy" if "failed" in self.state.values() else "loading"),
                "models": dict(self.state), "rate": RATE, "requests": self.requests,
                "uptime_s": round(time.time() - self.started, 1)}
        if self.errors:
            body["errors"] = dict(self.errors)
        return web.json_response(body, status=200 if ready else 503)

    async def models(self, _request):
        return web.json_response({"object": "list", "data": [{"id": m, "object": "model", "owned_by": "voice-tts-bg",
                                                                "state": self.state[m]} for m in self.engines]})

    async def voices(self, _request):
        return web.json_response({"voices": [VOICE]})

    async def speech(self, request):
        try:
            try:
                body = json.loads(await request.read())
            except (json.JSONDecodeError, UnicodeDecodeError) as e:
                raise RequestError(f"the body is not JSON: {e}") from e
            req = parse_request(body)
        except RequestError as e:
            return web.json_response({"error": str(e)}, status=400)
        except web.HTTPRequestEntityTooLarge:
            return web.json_response({"error": f"the body is over {MAX_BODY_BYTES} bytes"}, status=413)
        name = req["model"]
        if name not in self.engines:
            return web.json_response({"error": f"model {name} is not served here"}, status=400)
        if self.state[name] != "ready":
            return web.json_response({"error": f"model {name} is {self.state[name]}",
                                      **({"detail": self.errors[name]} if name in self.errors else {})}, status=503)
        self.requests += 1
        t0 = time.monotonic()
        try:
            pcm = await self.engines[name].synthesize(req["text"])
        except Exception as e:  # noqa: BLE001 - one failed sentence is that request's error, not the service's end
            self.log(f"{name}: synthesis failed: {type(e).__name__}: {e}")
            return web.json_response({"error": f"synthesis failed: {type(e).__name__}"}, status=500)
        secs = time.monotonic() - t0
        headers = {"X-Sample-Rate": str(RATE), "X-Synthesis-Seconds": f"{secs:.3f}",
                   "X-Audio-Seconds": f"{len(pcm) / 2 / RATE:.3f}"}
        if req["format"] == "wav":
            return web.Response(body=wav_bytes(pcm), content_type="audio/wav", headers=headers)
        return web.Response(body=pcm, content_type="audio/pcm", headers=headers)


def build_engines(models_root: Path, piper_bin: str, only=None, threads: int = 4, work_dir: Path | None = None) -> dict:
    wanted = list(only or MODELS)
    for m in wanted:
        if m not in MODELS:
            raise SystemExit(f"--only: {m!r} is not one of {', '.join(MODELS)}")
    piper = PiperEngine(piper_bin, models_root, work_dir=work_dir)
    engines: dict = {"piper-bg": piper}  # always: BgTTS's speaker reference is Piper's voice
    if "bgtts" in wanted:
        engines["bgtts"] = BgTtsService(models_root, piper, threads=threads)
    return engines


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, default=8773)
    ap.add_argument("--models", required=True, help="the pinned model files (python pins.py fetch --root DIR)")
    ap.add_argument("--piper-bin", default=os.environ.get("PIPER_BIN", "piper"),
                    help="the piper-tts program (GPL-3.0; run as a child process, never imported)")
    ap.add_argument("--only", action="append", choices=list(MODELS), help="serve only this model (repeatable)")
    ap.add_argument("--threads", type=int, default=int(os.environ.get("BG_TTS_THREADS", "4")),
                    help="torch CPU threads for BgTTS")
    ap.add_argument("--work-dir", help="where Piper's per-sentence WAVs are written and removed (default: a temp dir)")
    a = ap.parse_args(argv)
    engines = build_engines(Path(a.models), a.piper_bin, a.only, a.threads,
                            Path(a.work_dir) if a.work_dir else None)
    service = TtsService(engines, log=lambda m: print(m, flush=True))
    print(f"voice-tts-bg on http://{a.host}:{a.port} (models: {', '.join(engines)})", flush=True)
    web.run_app(service.app(), host=a.host, port=a.port, print=None)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
