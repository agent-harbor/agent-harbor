# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""In-process local STT and TTS plugins for LiveKit Agents, running on Apple Silicon via MLX.

- ``WhisperSTT``: mlx-whisper (Whisper on the Metal GPU). Non-streaming; AgentSession wraps it
  with the Silero VAD (``stt.StreamAdapter``), so each VAD-delimited utterance is transcribed
  once, right after the VAD reports end of speech.
- ``KokoroTTS``: Kokoro-82M through mlx-audio. Non-streaming; AgentSession wraps it with a
  sentence tokenizer (``tts.StreamAdapter``), so synthesis starts as soon as the LLM has
  produced the first full sentence.

Each model lives on its own dedicated thread (MLX streams are per thread), so a barge-in
transcription never queues behind the synthesis of the previous reply.
"""

from __future__ import annotations

import asyncio
import concurrent.futures
import functools
import logging
import os
import re
import time
import uuid

import numpy as np
from livekit import rtc
from livekit.agents import (
    DEFAULT_API_CONNECT_OPTIONS,
    APIConnectOptions,
    stt,
    tokenize,
    tts,
    utils,
)
from livekit.agents.tokenize import token_stream
from livekit.agents.tokenize.blingfire import _split_sentences
from livekit.agents.types import NOT_GIVEN, NotGivenOr

logger = logging.getLogger("local-speech")

_STT_THREAD = concurrent.futures.ThreadPoolExecutor(max_workers=1, thread_name_prefix="stt")
_TTS_THREAD = concurrent.futures.ThreadPoolExecutor(max_workers=1, thread_name_prefix="tts")

DEFAULT_STT_MODEL = os.environ.get("STT_MODEL", "mlx-community/whisper-small.en-mlx")
DEFAULT_TTS_MODEL = os.environ.get("TTS_MODEL", "mlx-community/Kokoro-82M-bf16")
DEFAULT_TTS_VOICE = os.environ.get("TTS_VOICE", "af_heart")


def _timed(fn, *args):
    t0 = time.perf_counter()
    return fn(*args), time.perf_counter() - t0


# --------------------------------------------------------------------------------------------
# STT


class WhisperSTT(stt.STT):
    def __init__(self, *, model: str = DEFAULT_STT_MODEL, language: str = "en") -> None:
        super().__init__(
            capabilities=stt.STTCapabilities(streaming=False, interim_results=False)
        )
        self._repo = model
        self._language = language

    @property
    def model(self) -> str:
        return self._repo

    @property
    def provider(self) -> str:
        return "mlx-whisper"

    def _transcribe(self, pcm: np.ndarray) -> str:
        import mlx_whisper

        result = mlx_whisper.transcribe(
            pcm,
            path_or_hf_repo=self._repo,
            language=self._language,
            temperature=0.0,
            condition_on_previous_text=False,
            verbose=None,
        )
        return str(result.get("text", "")).strip()

    def warm_up(self) -> None:
        """Load weights and compile kernels (blocking)."""
        _STT_THREAD.submit(self._transcribe, np.zeros(16000, dtype=np.float32)).result()

    def _ping(self) -> None:
        import mlx.core as mx
        from mlx_whisper.audio import N_SAMPLES, log_mel_spectrogram
        from mlx_whisper.transcribe import ModelHolder

        model = ModelHolder.get_model(self._repo, mx.float16)
        mel = log_mel_spectrogram(np.zeros(N_SAMPLES, dtype=np.float32), model.dims.n_mels)
        mx.eval(model.encoder(mel[None].astype(mx.float16)))

    async def _recognize_impl(
        self,
        buffer: utils.AudioBuffer,
        *,
        language: NotGivenOr[str] = NOT_GIVEN,
        conn_options: APIConnectOptions,
    ) -> stt.SpeechEvent:
        frame = rtc.combine_audio_frames(buffer)
        pcm = np.frombuffer(frame.data, dtype=np.int16)
        if frame.num_channels > 1:
            pcm = pcm.reshape(-1, frame.num_channels).mean(axis=1)
        pcm = pcm.astype(np.float32) / 32768.0
        if frame.sample_rate != 16000:
            n = int(len(pcm) * 16000 / frame.sample_rate)
            pcm = np.interp(
                np.linspace(0, len(pcm), n, endpoint=False), np.arange(len(pcm)), pcm
            ).astype(np.float32)

        t0 = time.perf_counter()
        text, busy = await asyncio.get_running_loop().run_in_executor(
            _STT_THREAD, _timed, self._transcribe, pcm
        )
        logger.debug(
            "whisper: %.0f ms (%.0f ms compute) for %.2f s audio: %r",
            (time.perf_counter() - t0) * 1000,
            busy * 1000,
            len(pcm) / 16000,
            text,
        )
        return stt.SpeechEvent(
            type=stt.SpeechEventType.FINAL_TRANSCRIPT,
            request_id=uuid.uuid4().hex,
            alternatives=[stt.SpeechData(language=self._language, text=text)],
        )


# --------------------------------------------------------------------------------------------
# TTS

SAMPLE_RATE = 24000


class KokoroTTS(tts.TTS):
    def __init__(
        self,
        *,
        model: str = DEFAULT_TTS_MODEL,
        voice: str = DEFAULT_TTS_VOICE,
        speed: float = float(os.environ.get("TTS_SPEED", "1.0")),
    ) -> None:
        super().__init__(
            capabilities=tts.TTSCapabilities(streaming=False),
            sample_rate=SAMPLE_RATE,
            num_channels=1,
        )
        self._repo = model
        self._voice = voice
        self._speed = speed
        self._model = None

    @property
    def model(self) -> str:
        return self._repo

    @property
    def provider(self) -> str:
        return "mlx-audio"

    def _load(self):
        if self._model is None:
            from mlx_audio.tts.utils import load_model

            self._model = load_model(self._repo)
        return self._model

    def _segments(self, text: str):
        model = self._load()
        for res in model.generate(
            text=text,
            voice=self._voice,
            speed=self._speed,
            lang_code=self._voice[0],
            split_pattern=r"(?<=[.!?])\s+|\n+",
        ):
            yield np.asarray(res.audio, dtype=np.float32).reshape(-1)

    def _ping(self) -> None:
        for _ in self._segments("Hm."):
            pass

    def warm_up(self) -> None:
        """Load weights, the G2P pipeline (spaCy) and the voice (blocking)."""
        _TTS_THREAD.submit(lambda: list(self._segments("Hello there."))).result()

    def synthesize(
        self, text: str, *, conn_options: APIConnectOptions = DEFAULT_API_CONNECT_OPTIONS
    ) -> tts.ChunkedStream:
        return _KokoroStream(tts=self, input_text=text, conn_options=conn_options)


class _KokoroStream(tts.ChunkedStream):
    def __init__(self, *, tts: KokoroTTS, input_text: str, conn_options: APIConnectOptions):
        super().__init__(tts=tts, input_text=input_text, conn_options=conn_options)
        self._kokoro = tts

    async def _run(self, output_emitter: tts.AudioEmitter) -> None:
        output_emitter.initialize(
            request_id=uuid.uuid4().hex,
            sample_rate=SAMPLE_RATE,
            num_channels=1,
            mime_type="audio/pcm",
        )
        text = self.input_text.strip()
        if not text:
            output_emitter.flush()
            return

        loop = asyncio.get_running_loop()
        queue: asyncio.Queue[np.ndarray | Exception | None] = asyncio.Queue()
        cancelled = False

        def produce() -> None:
            try:
                for chunk in self._kokoro._segments(text):
                    if cancelled:
                        return
                    loop.call_soon_threadsafe(queue.put_nowait, chunk)
            except Exception as e:  # handed to the consumer
                loop.call_soon_threadsafe(queue.put_nowait, e)
            finally:
                loop.call_soon_threadsafe(queue.put_nowait, None)

        t0 = time.perf_counter()
        fut = loop.run_in_executor(_TTS_THREAD, produce)
        first = True
        try:
            while (item := await queue.get()) is not None:
                if first:
                    first = False
                    logger.debug(
                        "kokoro: first audio after %.0f ms for %r",
                        (time.perf_counter() - t0) * 1000,
                        text,
                    )
                if isinstance(item, Exception):
                    raise item
                pcm = (np.clip(item, -1.0, 1.0) * 32767.0).astype(np.int16)
                output_emitter.push(pcm.tobytes())
            output_emitter.flush()
        finally:
            cancelled = True
            if not fut.done():
                # let the current sentence finish in the background; do not block cancellation
                fut.add_done_callback(lambda _: None)


# --------------------------------------------------------------------------------------------
# Clause tokenizer

_CLAUSE_BREAK = re.compile(r"[,;:](?=\s)|\s[\u2014\u2013-](?=\s)")


def _split_clauses(
    text: str, *, min_sentence_len: int, min_clause_len: int
) -> list[tuple[str, int, int]]:
    """Sentences, with long ones further cut after a comma, semicolon, colon or dash.

    The brain streams in bursts and its sentences can be long; cutting at a clause boundary
    lets synthesis start on "Sunlight contains all colors," instead of waiting for the full
    stop. Pieces shorter than ``min_clause_len`` stay attached to their neighbours.
    """
    out: list[tuple[str, int, int]] = []
    for _, start, end in _split_sentences(text, min_sentence_len):
        cut_from = start
        for m in _CLAUSE_BREAK.finditer(text, start, end):
            cut = m.end() if text[m.start()] in ",;:" else m.start()
            head, rest = text[cut_from:cut].strip(), text[cut:end].strip()
            if len(head) >= min_clause_len and len(rest) >= min_clause_len // 2:
                out.append((head, cut_from, cut))
                cut_from = cut
        if piece := text[cut_from:end].strip():
            out.append((piece, cut_from, end))
    return out


class ClauseTokenizer(tokenize.SentenceTokenizer):
    def __init__(self, *, min_sentence_len: int = 8, min_clause_len: int = 16) -> None:
        self._fn = functools.partial(
            _split_clauses, min_sentence_len=min_sentence_len, min_clause_len=min_clause_len
        )
        self._min_sentence_len = min_sentence_len

    def tokenize(self, text: str, *, language: str | None = None) -> list[str]:
        return [t[0] for t in self._fn(text)]

    def stream(self, *, language: str | None = None) -> tokenize.SentenceStream:
        return token_stream.BufferedSentenceStream(
            tokenizer=self._fn, min_token_len=self._min_sentence_len, min_ctx_len=10
        )


# --------------------------------------------------------------------------------------------
# GPU warm pings


class GpuWarmer:
    """Keeps the Apple GPU out of its idle state around a user turn.

    After a few seconds without work the first MLX inference is 2-10x slower (measured: Whisper
    small.en 0.5-3 s instead of 0.23 s). A throw-away encoder pass every 1.5 s while the user
    is talking, and a throw-away synthesis once their transcript is ready, keep both models
    near their warm latency.
    """

    def __init__(self, stt: WhisperSTT, kokoro: KokoroTTS, interval: float = 1.5) -> None:
        self._stt, self._kokoro, self._interval = stt, kokoro, interval
        self._busy: dict[str, concurrent.futures.Future] = {}
        self._task: asyncio.Task | None = None

    def _submit(self, name: str, pool: concurrent.futures.Executor, fn) -> None:
        f = self._busy.get(name)
        if f is None or f.done():  # never queue pings behind each other
            self._busy[name] = pool.submit(fn)

    def user_started_speaking(self) -> None:
        if self._task is None or self._task.done():
            self._task = asyncio.create_task(self._while_speaking())

    def user_stopped_speaking(self) -> None:
        if self._task is not None:
            self._task.cancel()

    def transcript_ready(self) -> None:
        # STT is done; the brain needs >= 0.3 s for its first token, enough for a TTS ping
        self._submit("tts", _TTS_THREAD, self._kokoro._ping)

    async def _while_speaking(self) -> None:
        while True:
            self._submit("stt", _STT_THREAD, self._stt._ping)
            await asyncio.sleep(self._interval)
