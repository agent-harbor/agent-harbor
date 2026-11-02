# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""MiniCPM-o 4.5 (Qwen3-8B thinker + CosyVoice2-style streaming speech) as a
talker backend, on CUDA through its own Hugging Face remote code.

Uses the model's half-duplex streaming API: `streaming_prefill` appends each
item to one persistent KV cache (the session), `streaming_generate` yields
(1 s waveform chunk, text spoken in it) pairs. Breaking out of the generator
is a valid barge-in: the next user prefill closes the cut-off turn with
`<|tts_eos|><|im_end|>` itself.
"""

from __future__ import annotations

import logging
import os
import time
import uuid
from typing import Callable, Iterator

import numpy as np
import torch
from scipy.signal import resample_poly

log = logging.getLogger("talker.minicpm")

class _Cancelled(Exception):
    """Raised from a forward pre-hook to abort generation mid-chunk."""


VOICE_PREFIX = "Clone the voice in the provided audio prompt."
STYLE = "Please chat with the user in a highly human-like and oral style. "


class MiniCpmTalker:
    name = "minicpm-o-4.5"

    def __init__(self, model_id: str = "openbmb/MiniCPM-o-4_5", voice_ref: str | None = None,
                 max_new_tokens: int = 384):
        import librosa
        from huggingface_hub import snapshot_download
        from transformers import AutoModel

        # The host's CPUs are often busy (CI, nix builds); a few threads avoid
        # oversubscription in the CPU-side feature extraction.
        torch.set_num_threads(int(os.environ.get("TALKER_TORCH_THREADS", "4")))
        # The token2wav flow/vocoder run in fp32: TF32 matmuls/convs on Ampere.
        torch.backends.cuda.matmul.allow_tf32 = True
        torch.backends.cudnn.allow_tf32 = True
        torch.backends.cudnn.benchmark = True
        t0 = time.monotonic()
        path = model_id if os.path.isdir(model_id) else snapshot_download(model_id, allow_patterns=None)
        model = AutoModel.from_pretrained(
            path,
            trust_remote_code=True,
            attn_implementation="sdpa",
            torch_dtype=torch.bfloat16,
            init_vision=False,
            init_audio=True,
            init_tts=True,
        )
        model.eval().cuda()
        # Token2wav (flow matching + HiFT vocoder) settings: fp16 and fewer
        # flow steps trade a little audio quality for decoding speed. fp16 breaks
        # MiniCPM's own prompt-cache setup (Float vs Half in flow.setup_cache).
        model.init_tts(enable_float16=os.environ.get("TALKER_TTS_FP16", "0") == "1",
                       n_timesteps=int(os.environ.get("TALKER_FLOW_STEPS", "5")))
        self.model = model
        # Barge-in: the generator only yields once per second of audio, so a
        # cancel is checked before every LLM and TTS forward step instead.
        self._cancelled: Callable[[], bool] = lambda: False

        def check(_module, _args):
            if self._cancelled():
                raise _Cancelled()

        model.llm.register_forward_pre_hook(check)
        # streaming_prefill only keeps the KV cache, but the LLM computes
        # logits for every position: 2.6 GB of them for a 4k-token system
        # prompt, enough to run the shared 24 GB card out of memory. Prefill
        # keeps the last position's only.
        self._prefilling = False
        llm_forward = model.llm.forward

        def forward(*a, **k):
            if self._prefilling:
                k.setdefault("logits_to_keep", 1)
            return llm_forward(*a, **k)

        model.llm.forward = forward
        model.tts.model.register_forward_pre_hook(check)
        self.profile = _Profile(model) if os.environ.get("TALKER_PROFILE") == "1" else None
        self.max_new_tokens = max_new_tokens
        voice_ref = voice_ref or os.path.join(path, "assets", "HT_ref_audio.wav")
        self.ref_audio, _ = librosa.load(voice_ref, sr=16000, mono=True)
        model.reset_session(reset_token2wav_cache=True)
        model.init_token2wav_cache(prompt_speech_16k=self.ref_audio)
        self.session_id = None
        self.user_turn_open = False
        self._audio_pos = 0  # 16 kHz samples of the current user audio turn already prefilled
        log.info("loaded %s in %.1fs, VRAM %.1f GB", model_id, time.monotonic() - t0,
                 torch.cuda.memory_allocated() / 1e9)
        self.warmup()

    # ---- conversation state -------------------------------------------------

    def _prefill(self, msg: dict, is_last_chunk: bool) -> None:
        self._prefilling = True
        try:
            with torch.inference_mode():
                self.model.streaming_prefill(session_id=self.session_id, msgs=[msg], omni_mode=False,
                                             is_last_chunk=is_last_chunk)
        finally:
            self._prefilling = False

    def _tokens(self) -> int:
        return int(self.model._get_kv_cache_length() or 0)

    def reset(self, instructions: str) -> int:
        """Start a conversation with this system prompt; returns its token count."""
        self.model.reset_session(reset_token2wav_cache=False)
        self.session_id = uuid.uuid4().hex
        sys_msg = {"role": "system", "content": [VOICE_PREFIX, self.ref_audio, STYLE + instructions.strip()]}
        self._prefill(sys_msg, is_last_chunk=True)
        self.user_turn_open = False
        self._audio_pos = 0
        return self._tokens()

    # A user audio turn is prefilled in 1 s chunks (16 kHz) through
    # streaming_prefill, the last one with is_last_chunk=True. The calls only
    # depend on the chunks and their order (the mel processor, the Whisper
    # encoder's KV cache and the LLM's KV cache are all advanced per call), so
    # prefilling the complete chunks while the user is still talking and the
    # tail at commit makes exactly the same calls as doing them back to back.
    stream_chunk = 24000  # 1 s at 24 kHz: server.py feeds again once this much more audio arrived
    _CHUNK = 16000
    # resample_poly(2, 3) output near the end of a growing signal changes as
    # more input arrives (the FIR filter sees zero padding). Only chunks that
    # end this many 16 kHz samples before the end are final.
    _MARGIN = 160

    def begin_user_audio(self) -> None:
        """A new user audio turn starts (nothing is prefilled yet)."""
        self._audio_pos = 0

    def feed_user_audio(self, pcm: np.ndarray, last: bool) -> list[tuple[float, float]]:
        """`pcm`: the turn's 24 kHz float32 audio so far. Prefills every chunk
        not prefilled yet that is complete (all of them, the final one with
        is_last_chunk=True, when `last`). Returns (secs, audio secs) per chunk."""
        audio = resample_poly(pcm, 2, 3).astype(np.float32)
        chunk = self._CHUNK
        if last:
            n = max(1, (len(audio) + chunk - 1) // chunk)
        else:
            n = max(0, (len(audio) - self._MARGIN) // chunk)
        first = self._audio_pos // chunk
        times = []
        for i in range(first, n):
            t0 = time.monotonic()
            part = audio[i * chunk:(i + 1) * chunk]
            is_last = last and i == n - 1
            covered = len(part) / 16000
            if is_last and len(part) < chunk:
                part = np.concatenate([part, np.zeros(chunk - len(part), np.float32)])
            self._prefill({"role": "user", "content": [part]}, is_last_chunk=is_last)
            times.append((time.monotonic() - t0, covered))
        self._audio_pos = max(self._audio_pos, n * chunk)
        if times:
            self.user_turn_open = True
        return times

    def add_user_audio(self, pcm: np.ndarray) -> list[tuple[float, float]]:
        """A whole user turn of 24 kHz float32 audio (commit mode, replay)."""
        self.begin_user_audio()
        times = self.feed_user_audio(pcm, last=True)
        log.info("audio prefill: %d chunks, %s", len(times), " ".join(f"{t:.2f}" for t, _ in times))
        return times

    def add_text(self, role: str, text: str) -> int:
        """Inserted text joins the (current or a new) user turn; MiniCPM's
        streaming API has no mid-conversation system turn, so a system note
        is marked as such inside the user turn. Returns its token count."""
        if role == "assistant":
            text = f"(You said earlier: {text})"
        elif role == "system":
            text = f"(System note: {text})"
        if self.user_turn_open:
            text = "\n" + text
        n0 = self._tokens()
        self._prefill({"role": "user", "content": [text]}, is_last_chunk=True)
        self.user_turn_open = True
        return self._tokens() - n0

    # Everything streaming_prefill/streaming_generate keep between calls.
    _STATE = ("llm_past_key_values", "audio_past_key_values", "tts_last_turn_tokens", "llm_generated",
              "llm_generate_completed", "new_user_msg", "session_id", "streaming_text_preserve",
              "streaming_position_offset", "_next_round_id", "_pending_round_id", "_omni_chunk_history",
              "_round_history", "audio_chunk_idx")

    def save_state(self):
        """Park this conversation (another connection takes the model)."""
        m = self.model
        # The streaming mel processor keeps a sample buffer and frame counters
        # across calls: it belongs to the conversation, too.
        mel = m.processor.get_streaming_snapshot() if getattr(m, "processor", None) is not None else None
        return ({k: getattr(m, k, None) for k in self._STATE}, self.session_id, self.user_turn_open,
                self._audio_pos, mel)

    def load_state(self, state) -> None:
        attrs, self.session_id, self.user_turn_open, self._audio_pos, mel = state
        for k, v in attrs.items():
            setattr(self.model, k, v)
        if mel:
            self.model.processor.restore_streaming_snapshot(mel)

    def snapshot(self):
        """A rollback point inside the current conversation (before a user
        audio turn's first chunk). The model's own speculative snapshot
        records the LLM KV length and clones the small state (Whisper KV
        cache, mel processor buffer, flags)."""
        return (self.model.save_speculative_snapshot(), list(self.model._omni_chunk_history),
                self.user_turn_open, self._audio_pos)

    def restore(self, snap) -> bool:
        """Undo everything prefilled since `snapshot()`; False if that is not
        possible (the text sliding window dropped rounds in between)."""
        spec, history, user_turn_open, audio_pos = snap
        now = self.model._omni_chunk_history
        if len(now) < len(history) or any(a is not b for a, b in zip(history, now)):
            return False  # the sliding window dropped rounds: truncating the KV cache would be wrong
        if not self.model.restore_speculative_snapshot(spec):
            return False
        self.user_turn_open, self._audio_pos = user_turn_open, audio_pos
        return self._tokens() == spec.llm_cache_length

    def free_memory(self) -> None:
        """After dropping parked conversations (out of GPU memory)."""
        import gc

        gc.collect()
        torch.cuda.empty_cache()

    # ---- generation ---------------------------------------------------------

    def generate(self, cancelled: Callable[[], bool]) -> Iterator[tuple[str, object]]:
        self.user_turn_open = False
        self._cancelled = cancelled
        if self.profile:
            self.profile.reset()
        it = self.model.streaming_generate(
            session_id=self.session_id,
            generate_audio=True,
            use_tts_template=True,
            enable_thinking=False,
            do_sample=True,
            max_new_tokens=self.max_new_tokens,
            length_penalty=1.1,
        )
        try:
            with torch.inference_mode():
                for wav, text in it:
                    if cancelled():
                        break
                    if text:
                        yield "text", text
                    if wav is not None:
                        a = wav.reshape(-1).float().cpu().numpy() if torch.is_tensor(wav) else np.asarray(wav).reshape(-1)
                        if a.size:
                            yield "audio", a.astype(np.float32)
        except _Cancelled:
            pass
        finally:
            self._cancelled = lambda: False
            it.close()
            if self.profile:
                self.profile.report()

    def warmup(self) -> None:
        t0 = time.monotonic()
        self.reset("Answer in one short sentence.")
        self.add_text("user", "Say hello.")
        for _ in self.generate(lambda: False):
            pass
        log.info("warm-up %.1fs", time.monotonic() - t0)


class _Profile:
    """TALKER_PROFILE=1: where a reply's time goes (CUDA-synchronized)."""

    def __init__(self, model):
        import importlib

        self.t: dict[str, float] = {}
        self.n: dict[str, int] = {}
        utils = importlib.import_module(type(model).__module__.rsplit(".", 1)[0] + ".utils")
        self._wrap(utils.ChunkPrefillChunkGenerate, "chunk_generate", "llm")
        self._wrap_gen(utils.TTSStreamingGenerator, "generate_with_buffer", "tts")
        tok = model.tts.audio_tokenizer
        self._wrap(type(tok), "stream", "token2wav")

    def _wrap(self, cls, name, label):
        orig = getattr(cls, name)
        prof = self

        def wrapped(*a, **k):
            t0 = time.monotonic()
            try:
                return orig(*a, **k)
            finally:
                torch.cuda.synchronize()
                prof.add(label, time.monotonic() - t0)

        setattr(cls, name, wrapped)

    def _wrap_gen(self, cls, name, label):
        orig = getattr(cls, name)
        prof = self

        def wrapped(*a, **k):
            g = orig(*a, **k)
            while True:
                t0 = time.monotonic()
                try:
                    v = next(g)
                except StopIteration:
                    prof.add(label, time.monotonic() - t0)
                    return
                torch.cuda.synchronize()
                prof.add(label, time.monotonic() - t0)
                yield v

        setattr(cls, name, wrapped)

    def add(self, label, dt):
        self.t[label] = self.t.get(label, 0.0) + dt
        self.n[label] = self.n.get(label, 0) + 1

    def reset(self):
        self.t.clear()
        self.n.clear()

    def report(self):
        log.info("profile: %s", ", ".join(f"{k} {v:.2f}s/{self.n[k]}" for k, v in self.t.items()))
