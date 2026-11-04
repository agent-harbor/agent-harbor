# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""OpenAI-compatible speech server on Apple Silicon (MLX).

  POST /v1/audio/transcriptions   MLX Whisper (multipart: file, model, language, prompt, response_format)
  POST /v1/audio/speech           Kokoro-82M or Pocket TTS via mlx-audio (JSON: model, input, voice,
                                  speed, response_format pcm|wav, stream)
  GET  /v1/models, /v1/audio/voices, /health

Audio out is mono 16-bit 24 kHz. `response_format=pcm` is raw little-endian
PCM16 and is always streamed as it is generated (chunked transfer), like
OpenAI's API. `wav` is buffered into one file unless `stream=true`, which
sends a streaming WAV header (unknown length) followed by PCM.

All MLX work runs on one thread: MLX streams are thread-bound, and the GPU is
shared with the rest of the machine anyway. Models load on first use (or
`--preload`) and stay loaded.
"""

from __future__ import annotations

import argparse
import asyncio
import io
import logging
import os
import re
import struct
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from typing import Iterator

import numpy as np
import soundfile as sf
import uvicorn
from fastapi import FastAPI, File, Form, HTTPException, Request, UploadFile
from fastapi.responses import JSONResponse, PlainTextResponse, Response, StreamingResponse
from pydantic import BaseModel

log = logging.getLogger("speech")

STT_MODELS = {
    # mlx-community checkpoints for mlx-whisper.
    "tiny": "mlx-community/whisper-tiny",
    "small": "mlx-community/whisper-small-mlx",
    "small.en": "mlx-community/whisper-small.en-mlx",
    "distil": "mlx-community/distil-whisper-large-v3",
    "turbo": "mlx-community/whisper-large-v3-turbo",
    "turbo-q4": "mlx-community/whisper-large-v3-turbo-q4",
    "large-v3": "mlx-community/whisper-large-v3-mlx",
}
TTS_MODELS = {
    "kokoro": "mlx-community/Kokoro-82M-bf16",
    "pocket": "mlx-community/pocket-tts",
}
# Names OpenAI clients send by default map to the defaults.
STT_ALIASES = ("whisper-1", "gpt-4o-transcribe", "gpt-4o-mini-transcribe", "default")
TTS_ALIASES = ("tts-1", "tts-1-hd", "gpt-4o-mini-tts", "default")
# OpenAI voice names -> the closest Kokoro voice (Kokoro v1.0 ships af_alloy etc.).
KOKORO_OPENAI_VOICES = {
    "alloy": "af_alloy", "ash": "am_adam", "ballad": "bm_george", "coral": "af_heart",
    "echo": "am_echo", "fable": "bm_fable", "nova": "af_nova", "onyx": "am_onyx",
    "sage": "af_sarah", "shimmer": "af_bella", "verse": "am_michael",
}
POCKET_VOICES = ("alba", "marius", "javert", "jean", "fantine", "cosette", "eponine", "azelma")
POCKET_OPENAI_VOICES = {"alloy": "alba", "nova": "alba", "shimmer": "fantine", "coral": "cosette",
                        "echo": "marius", "onyx": "javert", "fable": "jean", "ash": "marius"}
OUT_RATE = 24000
STT_RATE = 16000
SENTENCE_SPLIT = r"(?<=[.!?;:])\s+|\n+"


class Engine:
    """Owns every MLX model; all calls go through one worker thread."""

    def __init__(self, stt_default: str, tts_default: str):
        self.stt_default = stt_default
        self.tts_default = tts_default
        self.pool = ThreadPoolExecutor(max_workers=1, thread_name_prefix="mlx")
        self.tts: dict[str, object] = {}
        self.stt_loaded: set[str] = set()
        self.started = time.time()

    # -- names ---------------------------------------------------------------
    def stt_repo(self, name: str | None) -> str:
        name = (name or "").strip()
        if not name or name in STT_ALIASES:
            name = self.stt_default
        return STT_MODELS.get(name, name)

    def tts_kind_repo(self, name: str | None) -> tuple[str, str]:
        name = (name or "").strip()
        if not name or name in TTS_ALIASES:
            name = self.tts_default
        repo = TTS_MODELS.get(name, name)
        kind = "pocket" if "pocket" in repo.lower() else "kokoro" if "kokoro" in repo.lower() else "other"
        return kind, repo

    # -- STT (worker thread) -------------------------------------------------
    def _transcribe(self, audio: np.ndarray, repo: str, language: str | None, prompt: str | None,
                    temperature: float) -> dict:
        import mlx_whisper

        t = time.perf_counter()
        result = mlx_whisper.transcribe(
            audio, path_or_hf_repo=repo, language=language or None, initial_prompt=prompt or None,
            temperature=temperature, condition_on_previous_text=False, verbose=None)
        self.stt_loaded.add(repo)
        log.info("stt %s %.2fs audio in %.3fs: %r", repo, len(audio) / STT_RATE,
                 time.perf_counter() - t, result.get("text", "")[:80])
        return result

    async def transcribe(self, *args) -> dict:
        return await asyncio.get_running_loop().run_in_executor(self.pool, self._transcribe, *args)

    # -- TTS (worker thread) -------------------------------------------------
    def _tts_model(self, repo: str):
        if repo not in self.tts:
            from mlx_audio.tts.utils import load_model

            t = time.perf_counter()
            self.tts[repo] = load_model(repo)
            log.info("loaded %s in %.1fs", repo, time.perf_counter() - t)
        return self.tts[repo]

    def _synthesize(self, text: str, kind: str, repo: str, voice: str | None, speed: float,
                    stop: threading.Event) -> Iterator[np.ndarray]:
        model = self._tts_model(repo)
        if kind == "pocket":
            v = POCKET_OPENAI_VOICES.get(voice or "", voice or "alba")
            if v not in POCKET_VOICES:
                raise ValueError(f"unknown Pocket TTS voice {voice!r}; one of {', '.join(POCKET_VOICES)}")
            # Pocket streams within a sentence; split sentences ourselves so
            # each one starts producing audio as soon as possible.
            for sentence in [s for s in re.split(SENTENCE_SPLIT, text) if s.strip()]:
                for res in model.generate(sentence, voice=v, stream=True, streaming_interval=0.25):
                    if stop.is_set():
                        return
                    yield np.asarray(res.audio, dtype=np.float32).reshape(-1)
            return
        v = KOKORO_OPENAI_VOICES.get(voice or "", voice or "af_heart")
        for res in model.generate(text=text, voice=v, speed=speed, lang_code=v[0],
                                  split_pattern=SENTENCE_SPLIT):
            if stop.is_set():
                return
            yield np.asarray(res.audio, dtype=np.float32).reshape(-1)

    async def synthesize(self, text: str, kind: str, repo: str, voice: str | None, speed: float):
        """Async iterator of float32 chunks, produced on the worker thread."""
        loop = asyncio.get_running_loop()
        queue: asyncio.Queue = asyncio.Queue()
        stop = threading.Event()

        def produce():
            try:
                for chunk in self._synthesize(text, kind, repo, voice, speed, stop):
                    loop.call_soon_threadsafe(queue.put_nowait, chunk)
            except Exception as e:  # handed to the consumer
                loop.call_soon_threadsafe(queue.put_nowait, e)
            finally:
                loop.call_soon_threadsafe(queue.put_nowait, None)

        fut = loop.run_in_executor(self.pool, produce)
        try:
            while (item := await queue.get()) is not None:
                if isinstance(item, Exception):
                    raise item
                yield item
        finally:
            stop.set()  # finished, or the client went away: stop generating
            del fut  # produce() catches everything and ends at the next chunk

    def warm(self, stt: list[str], tts: list[str]):
        for name in stt:
            self.pool.submit(self._transcribe, np.zeros(STT_RATE, np.float32), self.stt_repo(name),
                             "en", None, 0.0).result()
        for name in tts:
            kind, repo = self.tts_kind_repo(name)
            self.pool.submit(lambda: list(self._synthesize("Ready.", kind, repo, None, 1.0,
                                                           threading.Event()))).result()


def to_pcm16(chunk: np.ndarray) -> bytes:
    return (np.clip(chunk, -1.0, 1.0) * 32767).astype("<i2").tobytes()


def wav_header(rate: int, data_bytes: int | None) -> bytes:
    """44-byte PCM16 mono WAV header; unknown length (streaming) uses 0xFFFFFFFF."""
    size = 0xFFFFFFFF if data_bytes is None else data_bytes
    riff = 0xFFFFFFFF if data_bytes is None else 36 + data_bytes
    return (b"RIFF" + struct.pack("<I", riff) + b"WAVEfmt " +
            struct.pack("<IHHIIHH", 16, 1, 1, rate, rate * 2, 2, 16) + b"data" + struct.pack("<I", size))


def decode_audio(data: bytes) -> np.ndarray:
    """Any format libsndfile reads (wav, flac, ogg, mp3) -> mono float32 16 kHz."""
    try:
        audio, rate = sf.read(io.BytesIO(data), dtype="float32", always_2d=True)
    except Exception as e:
        raise HTTPException(400, f"cannot decode audio ({e}); send wav, flac, ogg or mp3") from e
    audio = audio.mean(axis=1)
    if rate != STT_RATE:
        n = int(round(len(audio) * STT_RATE / rate))
        audio = np.interp(np.linspace(0, len(audio) - 1, n), np.arange(len(audio)), audio).astype(np.float32)
    return audio


class SpeechRequest(BaseModel):
    model: str | None = None
    input: str
    voice: str | None = None
    speed: float = 1.0
    response_format: str = "wav"
    stream: bool = False
    instructions: str | None = None  # accepted (gpt-4o-mini-tts), ignored


def build_app(engine: Engine) -> FastAPI:
    app = FastAPI(title="voice-poc speech (MLX)")

    @app.get("/health")
    async def health():
        return {"status": "ok", "stt_default": engine.stt_repo(None), "tts_default": engine.tts_kind_repo(None)[1],
                "loaded": sorted(engine.stt_loaded | set(engine.tts)), "uptime_s": round(time.time() - engine.started)}

    @app.get("/v1/models")
    async def models():
        ids = [*STT_MODELS, *STT_MODELS.values(), *TTS_MODELS, *TTS_MODELS.values(), *STT_ALIASES, *TTS_ALIASES]
        return {"object": "list", "data": [{"id": i, "object": "model", "owned_by": "local-mlx"}
                                           for i in dict.fromkeys(ids)]}

    @app.get("/v1/audio/voices")
    async def voices(model: str | None = None):
        kind, _ = engine.tts_kind_repo(model)
        vs = POCKET_VOICES if kind == "pocket" else sorted(set(KOKORO_OPENAI_VOICES.values()) | {"af_heart"})
        return {"object": "list", "data": [{"id": v} for v in vs], "openai_aliases": True}

    @app.post("/v1/audio/transcriptions")
    async def transcriptions(file: UploadFile = File(...), model: str | None = Form(None),
                             language: str | None = Form(None), prompt: str | None = Form(None),
                             response_format: str = Form("json"), temperature: float = Form(0.0)):
        t = time.perf_counter()
        audio = decode_audio(await file.read())
        repo = engine.stt_repo(model)
        try:
            result = await engine.transcribe(audio, repo, language, prompt, temperature)
        except Exception as e:
            log.exception("transcription failed")
            raise HTTPException(500, f"transcription failed: {e}") from e
        text = (result.get("text") or "").strip()
        headers = {"X-Processing-Time": f"{time.perf_counter() - t:.3f}"}
        if response_format == "text":
            return PlainTextResponse(text, headers=headers)
        if response_format == "verbose_json":
            return JSONResponse({"task": "transcribe", "language": result.get("language"),
                                 "duration": len(audio) / STT_RATE, "text": text,
                                 "segments": [{k: s.get(k) for k in ("id", "start", "end", "text",
                                                                    "avg_logprob", "no_speech_prob")}
                                              for s in result.get("segments", [])]}, headers=headers)
        if response_format != "json":
            raise HTTPException(400, "response_format must be json, text or verbose_json")
        return JSONResponse({"text": text}, headers=headers)

    @app.post("/v1/audio/speech")
    async def speech(req: SpeechRequest, request: Request):
        fmt = req.response_format.lower()
        if fmt not in ("pcm", "wav"):
            raise HTTPException(400, "response_format must be pcm or wav (24 kHz mono 16-bit)")
        if not req.input.strip():
            raise HTTPException(400, "input is empty")
        kind, repo = engine.tts_kind_repo(req.model)
        if kind == "other":
            raise HTTPException(400, f"unsupported TTS model {req.model!r}; use kokoro or pocket")
        chunks = engine.synthesize(req.input, kind, repo, req.voice, req.speed)
        headers = {"X-Sample-Rate": str(OUT_RATE), "X-Model": repo}

        if fmt == "wav" and not req.stream:
            pcm = b"".join([to_pcm16(c) async for c in chunks])
            return Response(wav_header(OUT_RATE, len(pcm)) + pcm, media_type="audio/wav", headers=headers)

        # Pull the first chunk before answering so errors become HTTP errors.
        try:
            first = await chunks.__anext__()
        except StopAsyncIteration:
            first = None
        except ValueError as e:
            raise HTTPException(400, str(e)) from e

        async def body():
            if fmt == "wav":
                yield wav_header(OUT_RATE, None)
            if first is not None:
                yield to_pcm16(first)
            async for c in chunks:
                if await request.is_disconnected():
                    break
                yield to_pcm16(c)

        media = "audio/wav" if fmt == "wav" else "audio/pcm"
        return StreamingResponse(body(), media_type=media, headers=headers)

    return app


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--host", default=os.environ.get("SPEECH_HOST", "127.0.0.1"))
    ap.add_argument("--port", type=int, default=int(os.environ.get("SPEECH_PORT", "8771")))
    ap.add_argument("--stt-model", default=os.environ.get("STT_MODEL", "small"),
                    help=f"default Whisper: one of {', '.join(STT_MODELS)} or an HF repo id")
    ap.add_argument("--tts-model", default=os.environ.get("TTS_MODEL", "kokoro"),
                    help="default TTS: kokoro, pocket or an mlx-audio HF repo id")
    ap.add_argument("--preload", default=os.environ.get("SPEECH_PRELOAD", "default"),
                    help="comma list of models to load at start ('default' = the two defaults, '' = none)")
    args = ap.parse_args()
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(name)s %(levelname)s %(message)s")

    engine = Engine(args.stt_model, args.tts_model)
    preload = [p.strip() for p in args.preload.split(",") if p.strip()]
    if preload == ["default"]:
        preload = [args.stt_model, args.tts_model]
    stt = [p for p in preload if engine.stt_repo(p) and "whisper" in engine.stt_repo(p)]
    tts = [p for p in preload if p not in stt]
    t = time.perf_counter()
    engine.warm(stt, tts)
    log.info("warm in %.1fs (stt %s, tts %s); listening on http://%s:%d/v1", time.perf_counter() - t,
             stt, tts, args.host, args.port)
    uvicorn.run(build_app(engine), host=args.host, port=args.port, log_level="warning")


if __name__ == "__main__":
    main()
