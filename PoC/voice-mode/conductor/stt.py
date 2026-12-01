# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Whole-utterance speech recognition for the brain's copy of the user's words.

`--stt <url>`: OpenAI `POST /v1/audio/transcriptions` (the speech service,
gpu-server-002, OpenAI, Groq, ...). `--stt local[:model]`: MLX Whisper in
this process (Apple Silicon). `--stt auto` (default): $VOICE_STT_URL, else the
local speech service at http://127.0.0.1:8771 if it answers, else local.
"""

import asyncio
import io
import os
import time
import wave

import numpy as np

from node_auth import NodeAuth

RATE = 16000
LOCAL_MODELS = {
    "small": "mlx-community/whisper-small-mlx",
    "turbo": "mlx-community/whisper-large-v3-turbo",
    "tiny": "mlx-community/whisper-tiny",
}
DEFAULT_SPEECH_URL = "http://127.0.0.1:8771"
# How long an idle pooled connection to the speech service may be reused.
# The service is uvicorn, which closes an idle keep-alive connection after
# 5 s (its timeout_keep_alive default,
# https://www.uvicorn.org/settings/#timeouts); aiohttp keeps one for 15 s
# (TCPConnector keepalive_timeout,
# https://docs.aiohttp.org/en/stable/client_reference.html#tcpconnector).
# A request sent as the server closes the connection then fails with
# ServerDisconnectedError: VUC-R6 lost two of 585 requests that way,
# each exactly 5.0 s after the previous reply. Dropping idle connections
# well before the server does removes the race.
KEEPALIVE_SECS = 3.0


def wav_bytes(pcm16: bytes, rate=RATE) -> bytes:
    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm16)
    return buf.getvalue()


def transcriptions_url(url):
    url = url.rstrip("/")
    if url.endswith("/audio/transcriptions"):
        return url
    if url.endswith("/v1"):
        return url + "/audio/transcriptions"
    return url + "/v1/audio/transcriptions"


class HttpSTT:
    def __init__(self, url, model=None, api_key=None, language="en", keepalive_secs=KEEPALIVE_SECS,
                 node_auth: NodeAuth | None = None):
        """`node_auth`: the inference node's key (node_auth.py), sent when `url` is on the
        node; None reads it from the dev-credentials set."""
        self.url = transcriptions_url(url)
        self.node_auth = node_auth if node_auth is not None else NodeAuth.from_credentials()
        self.model = model or os.environ.get("STT_MODEL", "whisper-1")
        self.api_key = api_key or os.environ.get("STT_API_KEY")
        if self.api_key is None and "api.openai.com" in url:
            self.api_key = os.environ.get("OPENAI_API_KEY")
        self.language = language
        self.name = f"{self.url} ({self.model})"
        self.keepalive_secs = keepalive_secs
        self._session = None

    def session(self):
        """The client session, made on first use (inside the event loop),
        whose pool drops idle connections after `keepalive_secs`."""
        import aiohttp

        if self._session is None:
            self._session = aiohttp.ClientSession(connector=aiohttp.TCPConnector(keepalive_timeout=self.keepalive_secs))
        return self._session

    async def warm(self):
        await self.transcribe(np.zeros(RATE // 2, dtype=np.int16).tobytes())

    async def transcribe(self, pcm16: bytes, prompt: str | None = None) -> str:
        """The utterance's text. `prompt`: text the model conditions on (the
        API's `prompt` field; Whisper's initial prompt), such as on-screen
        identifiers (screen.stt_prompt)."""
        import aiohttp

        form = aiohttp.FormData()
        form.add_field("file", wav_bytes(pcm16), filename="turn.wav", content_type="audio/wav")
        form.add_field("model", self.model)
        form.add_field("response_format", "json")
        if self.language:
            form.add_field("language", self.language)
        if prompt:
            form.add_field("prompt", prompt)
        headers = {"Authorization": f"Bearer {self.api_key}"} if self.api_key else {}
        headers.update(self.node_auth.headers(self.url))
        async with self.session().post(self.url, data=form, headers=headers,
                                      timeout=aiohttp.ClientTimeout(total=60)) as r:
            self.node_auth.check(r.status, self.url)
            if r.status != 200:
                raise RuntimeError(f"STT {r.status}: {(await r.text())[:200]}")
            body = await r.json(content_type=None)
        return (body.get("text") or "").strip()

    async def close(self):
        if self._session:
            await self._session.close()


class LocalSTT:
    """MLX Whisper on one worker thread (MLX binds its stream to a thread)."""

    def __init__(self, model="small", language="en"):
        from concurrent.futures import ThreadPoolExecutor

        self.model = LOCAL_MODELS.get(model, model)
        self.language = language
        self.name = f"mlx-whisper {self.model}"
        self._pool = ThreadPoolExecutor(max_workers=1)

    def _run(self, pcm16, prompt=None):
        import mlx_whisper

        audio = np.frombuffer(pcm16, dtype=np.int16).astype(np.float32) / 32768.0
        result = mlx_whisper.transcribe(audio, path_or_hf_repo=self.model, language=self.language,
                                        condition_on_previous_text=False, initial_prompt=prompt or None)
        return (result.get("text") or "").strip()

    async def warm(self):
        await self.transcribe(np.zeros(RATE // 2, dtype=np.int16).tobytes())

    async def transcribe(self, pcm16: bytes, prompt: str | None = None) -> str:
        return await asyncio.get_running_loop().run_in_executor(self._pool, self._run, pcm16, prompt)

    async def close(self):
        self._pool.shutdown(wait=False)


def _answers(url, timeout=1.0):
    import urllib.request

    for path in ("/health", "/v1/models"):
        try:
            with urllib.request.urlopen(url.rstrip("/") + path, timeout=timeout):
                return True
        except Exception as e:  # an HTTP error still means something listens
            if hasattr(e, "code"):
                return True
    return False


def make_stt(spec, model=None, language="en"):
    """The STT for `spec`; `language`: the language it is pinned to (a Bulgarian call: "bg")."""
    if spec == "none":
        return None
    if spec == "auto":
        url = os.environ.get("VOICE_STT_URL")
        if url:
            return HttpSTT(url, model, language=language)
        if _answers(DEFAULT_SPEECH_URL):
            return HttpSTT(DEFAULT_SPEECH_URL, model, language=language)
        return LocalSTT(model or "small", language=language)
    if spec == "local" or spec.startswith("local:"):
        return LocalSTT(spec.partition(":")[2] or model or "small", language=language)
    if spec == "openai":
        return HttpSTT("https://api.openai.com/v1", model or "gpt-4o-mini-transcribe", language=language)
    if spec.startswith(("http://", "https://")):
        return HttpSTT(spec, model, language=language)
    raise SystemExit(f"--stt: expected a URL, local[:model], openai, auto or none, got {spec!r}")


async def timed(stt, pcm16):
    started = time.time()
    text = await stt.transcribe(pcm16)
    return text, time.time() - started
