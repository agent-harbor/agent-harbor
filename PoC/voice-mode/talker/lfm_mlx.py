# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""LFM2.5-Audio-1.5B on MLX (mlx-audio) as a talker backend.

The conversation lives in one persistent LFM KV/conv cache: every item
(system prompt, user audio, inserted text, the model's own replies) is
prefilled into it once, so a reply only pays for the new input. A reply is
LFM's interleaved generation (6 text tokens, then 12 audio frames of 80 ms,
...), decoded to 24 kHz PCM in small chunks as frames arrive.

All MLX work happens on the caller's thread; server.py runs it on one
dedicated worker thread.
"""

from __future__ import annotations

import logging
import time
from typing import Callable, Iterator

import mlx.core as mx
import numpy as np
from scipy.signal import resample_poly

from mlx_audio.sts.models.lfm_audio import LFM2AudioModel, LFM2AudioProcessor
from mlx_audio.sts.models.lfm_audio.model import (
    AUDIO_EOS_TOKEN,
    IM_END_TOKEN,
    TEXT_END_TOKEN,
)

log = logging.getLogger("talker.lfm")

DEFAULT_MODEL = "mlx-community/LFM2.5-Audio-1.5B-8bit"
# LFM2.5-Audio's chat recipe needs this exact sentence in the system prompt
# to answer with interleaved text + audio; the persona follows it.
INTERLEAVED_PREFIX = "Respond with interleaved text and audio."
# LFM2.5-Audio (1.5B) forgets system-prompt rules after a turn or two; a
# short hint after every user audio turn keeps "let me check" working
# (measured: without it, it explains how to check CI instead).
DEFAULT_TURN_HINT = (
    "(Instruction: greetings and chit-chat: answer briefly yourself. Requests to check, run, fix "
    "or look at code, CI, builds or files: reply only 'Sure, let me check.')"
)
FRAME_SAMPLES = 1920  # one 12.5 Hz audio frame at 24 kHz
SAMPLE_RATE = 24000


class LfmTalker:
    name = "lfm2.5-audio-mlx"

    def __init__(
        self,
        model_id: str = DEFAULT_MODEL,
        audio_temperature: float = 1.0,
        audio_top_k: int = 4,
        text_temperature: float | None = None,
        decode_every: int = 3,
        decode_context: int = 16,
        max_new_tokens: int = 1024,
        wired_limit_mb: int = 3072,
        turn_hint: str | None = None,
    ):
        t0 = time.monotonic()
        # Keep the weights resident: on a Mac under memory pressure, unwired
        # Metal buffers get compressed/swapped and every step pays for it.
        if wired_limit_mb:
            mx.set_wired_limit(wired_limit_mb * 1024 * 1024)
        self.model = LFM2AudioModel.from_pretrained(model_id)
        self.processor = LFM2AudioProcessor.from_pretrained(model_id)
        self.tok = self.processor.tokenizer
        _ = self.processor.detokenizer  # load now, not on the first reply
        self.audio_temperature = audio_temperature
        self.audio_top_k = audio_top_k
        self.text_temperature = text_temperature
        self.decode_every = decode_every
        self.decode_context = decode_context
        self.max_new_tokens = max_new_tokens
        self.turn_hint = DEFAULT_TURN_HINT if turn_hint is None else turn_hint
        self.n_text = self.model.config.interleaved_n_text
        self.n_audio = self.model.config.interleaved_n_audio
        self.cache = None
        self.last_hidden = None
        self.tokens_in_cache = 0
        log.info("loaded %s in %.1fs", model_id, time.monotonic() - t0)
        self.warmup()

    # ---- conversation state -------------------------------------------------

    def reset(self, instructions: str) -> int:
        """Start a fresh conversation with this system prompt; returns its token count."""
        self.cache = self.model.make_cache()
        self.last_hidden = None
        self.tokens_in_cache = 0
        prompt = INTERLEAVED_PREFIX
        if instructions.strip():
            prompt += " " + instructions.strip()
        bos = self.tok.bos_token_id if self.tok.bos_token_id is not None else 1
        self._prefill_emb(self.model._embed_text(mx.array([[bos]])))
        self._prefill_text(f"<|im_start|>system\n{prompt}<|im_end|>\n", special=True)
        return self.tokens_in_cache

    # Incremental prefill: LFM's audio encoder (FastConformer) is not
    # streamable. Its mel features are normalized per utterance (mean/std per
    # mel bin over the whole clip), its self-attention is bidirectional over
    # the whole clip (att_context_size [-1, -1]) and its depthwise convolutions
    # are not causal, so the embedding of the first second changes once later
    # audio arrives. Encoding pieces separately would feed the LM embeddings
    # it was not trained on. The only thing that could go early is the
    # "<|im_start|>user\n" header (4 tokens, a few ms), and undoing it after an
    # input_audio_buffer.clear would need a deep copy of the LFM conv/KV caches
    # or a full replay, so nothing is prefilled before the commit.
    stream_chunk = 0  # never feed before the commit

    def begin_user_audio(self) -> None:
        pass

    def feed_user_audio(self, pcm: np.ndarray, last: bool) -> list[tuple[float, float]]:
        """`pcm`: the turn's 24 kHz float32 audio so far; only `last` does work."""
        if not last:
            return []
        t0 = time.monotonic()
        self._prefill_text("<|im_start|>user\n", special=True)
        # Resample here: mlx-audio's own 24->16 kHz path takes 2-11 s after
        # the process sat idle on a memory-starved Mac; resample_poly is ~1 ms.
        pcm16k = resample_poly(pcm, 2, 3).astype(np.float32)
        features = self.processor.preprocess_audio(mx.array(pcm16k), 16000)
        emb, _ = self.model._encode_audio(features[None])
        self._prefill_emb(emb)
        if self.turn_hint:
            self._prefill_text("\n" + self.turn_hint, special=True)
        self._prefill_text("<|im_end|>\n", special=True)
        return [(time.monotonic() - t0, len(pcm) / SAMPLE_RATE)]

    def add_user_audio(self, pcm: np.ndarray) -> list[tuple[float, float]]:
        """A user turn made of 24 kHz float32 audio."""
        self.begin_user_audio()
        return self.feed_user_audio(pcm, last=True)

    def add_text(self, role: str, text: str) -> int:
        """An inserted text turn (role user/system/assistant); returns its token count."""
        n0 = self.tokens_in_cache
        self._prefill_text(f"<|im_start|>{role}\n{text}<|im_end|>\n", special=True)
        return self.tokens_in_cache - n0

    def save_state(self):
        return (self.cache, self.last_hidden, self.tokens_in_cache)

    def load_state(self, state) -> None:
        self.cache, self.last_hidden, self.tokens_in_cache = state

    def snapshot(self):
        return None  # nothing of a user audio turn is in the cache before its commit

    def restore(self, snap) -> bool:
        return True

    # ---- generation ---------------------------------------------------------

    def generate(self, cancelled: Callable[[], bool]) -> Iterator[tuple[str, object]]:
        """One assistant reply: yields ("text", str) and ("audio", float32 ndarray).

        Stops early when `cancelled()` turns true; the part generated so far
        stays in the conversation, closed as a normal assistant turn.
        """
        model = self.model
        self._prefill_text("<|im_start|>assistant\n", special=True)
        cache = self.cache
        last_hidden = self.last_hidden
        text_ids: list[int] = []
        text_sent = ""
        frames: list[mx.array] = []
        emitted = 0  # samples emitted so far
        decoded_frames = 0  # frames covered by the last decode
        modality_left = self.n_text
        text_done = False
        mode = "text"
        try:
            for _ in range(self.max_new_tokens):
                if cancelled():
                    break
                modality_left -= 1
                if mode == "text":
                    logits = model.lfm.embed_tokens.as_linear(last_hidden)[:, -1, :]
                    token = model._sample_text_token(logits, self.text_temperature, None)
                    tid = token.item()
                    if tid == IM_END_TOKEN:
                        break
                    if tid == TEXT_END_TOKEN:
                        text_done = True
                    else:
                        text_ids.append(tid)
                        full = self.tok.decode(text_ids, skip_special_tokens=True)
                        if not full.endswith("�") and len(full) > len(text_sent):
                            yield "text", full[len(text_sent):]
                            text_sent = full
                    if modality_left <= 0 or text_done:
                        modality_left = self.n_audio
                        mode = "audio"
                    last_hidden = model.lfm(
                        inputs=None, cache=cache, input_embeddings=model._embed_text(token[:, None])
                    )
                else:
                    frame, _ = model._sample_audio_frame(
                        last_hidden,
                        audio_cache=None,
                        temperature=self.audio_temperature,
                        top_k=self.audio_top_k,
                    )
                    if modality_left <= 0 and not text_done:
                        modality_left = self.n_text
                        mode = "text"
                    eos = frame[0, 0].item() == AUDIO_EOS_TOKEN
                    if eos:
                        frame = mx.full(frame.shape, AUDIO_EOS_TOKEN, dtype=frame.dtype)
                        mode = "text"
                    else:
                        frames.append(frame[0])
                    last_hidden = model.lfm(
                        inputs=None, cache=cache, input_embeddings=model._embed_audio_out(frame)[:, None, :]
                    )
                    if len(frames) - decoded_frames >= self.decode_every:
                        pcm, emitted = self._decode(frames, emitted, final=False)
                        decoded_frames = len(frames)
                        if pcm.size:
                            yield "audio", pcm
            if not cancelled() and frames:
                pcm, emitted = self._decode(frames, emitted, final=True)
                if pcm.size:
                    yield "audio", pcm
        finally:
            self.last_hidden = last_hidden
            # Close the turn (also after a cancel or an early generator close).
            self._prefill_text("<|im_end|>\n", special=True)

    def _decode(self, frames: list[mx.array], emitted: int, final: bool) -> tuple[np.ndarray, int]:
        """Decode the newest frames with some left context (the detokenizer is
        causal with a short sliding window); hold back the iSTFT overlap tail
        until the next frames arrive."""
        n = len(frames)
        start = max(0, n - self.decode_context - self.decode_every)
        codes = mx.stack(frames[start:n], axis=1)[None]  # (1, 8, T)
        wav = self.processor.decode_audio(codes)[0]
        mx.eval(wav)
        wav = np.array(wav, dtype=np.float32)
        base = start * FRAME_SAMPLES
        end = base + wav.shape[0] if final else n * FRAME_SAMPLES - FRAME_SAMPLES
        lo = emitted - base
        hi = end - base
        if hi <= lo:
            return np.zeros(0, np.float32), emitted
        return wav[lo:hi], end

    # ---- internals ----------------------------------------------------------

    def _prefill_text(self, text: str, special: bool = False) -> None:
        ids = self.tok.encode(text, add_special_tokens=False)
        self._prefill_emb(self.model._embed_text(mx.array(ids)[None]))

    def _prefill_emb(self, emb: mx.array) -> None:
        if self.cache is None:
            self.cache = self.model.make_cache()
        h = self.model.lfm(inputs=None, cache=self.cache, input_embeddings=emb)
        self.last_hidden = h[:, -1:, :]
        mx.eval(self.last_hidden)
        self.tokens_in_cache += emb.shape[1]

    def keep_warm(self) -> None:
        """Touch every weight (encoder, LFM, audio head, detokenizer) on a
        scratch cache, leaving the conversation alone. On a Mac short of
        memory an idle model's pages get compressed or swapped and the next
        turn pays seconds to fault them back in; server.py calls this while
        idle."""
        m = self.model
        feat = self.processor.preprocess_audio(mx.zeros(8000), 16000)
        emb, _ = m._encode_audio(feat[None])
        h = m.lfm(inputs=None, cache=m.make_cache(), input_embeddings=emb)
        frame, _ = m._sample_audio_frame(h[:, -1:, :], audio_cache=None, temperature=None, top_k=None)
        logits = m.lfm.embed_tokens.as_linear(h[:, -1:, :])
        wav = self.processor.decode_audio(mx.stack([frame[0]] * 3, axis=1)[None])
        mx.eval(logits, wav)

    def warmup(self) -> None:
        t0 = time.monotonic()
        self.reset("Say OK.")
        self.add_text("user", "Say OK.")
        n = 0
        for kind, _ in self.generate(lambda: False):
            n += 1
            if n > 30:
                break
        self.cache = None
        log.info("warm-up %.1fs", time.monotonic() - t0)
