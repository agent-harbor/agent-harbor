# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""MiniCPM-o 4.5 (Qwen3-8B thinker + CosyVoice2-style streaming speech) as a
talker backend, on CUDA through its own Hugging Face remote code.

Uses the model's half-duplex streaming API: `streaming_prefill` appends each
item to one persistent KV cache (the session), `streaming_generate` yields
(waveform chunk, text spoken in it) pairs: 1 s chunks in the model's own
setting, 0.56 s and then 0.48 s ones with this backend's defaults
(chunked_generate), with a short top-up chunk second when the server's
leading-silence trim left the first one short (ChunkSchedule). Breaking out of the generator
is a valid barge-in: the next user prefill closes the cut-off turn with
`<|tts_eos|><|im_end|>` itself.
"""

from __future__ import annotations

import hashlib
import inspect
import logging
import math
import os
import textwrap
import time
import types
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


# Audio tokens per second of speech (the s3tokenizer runs at 25 Hz), and the
# number of tokens in every token2wav chunk of streaming_generate (its
# hard-coded CHUNK_SIZE): MiniCPM's own reply comes in 1 s chunks.
TOKENS_PER_SEC = 25
MODEL_CHUNK = 25
# The defaults, chosen by the first-audio sweep of 2026-11-02 (README.md,
# "First audio"). The TTS hands its tokens over one at a time, so the
# token2wav loop can start a chunk as soon as it has enough of them. A first
# chunk of 14 tokens (0.56 s) brings the first audio about 0.12 s earlier
# than 25; the later chunks must be short too (12), or the second one
# arrives after the trimmed first one has played and playback stalls. 12
# tokens first was 0.02 s faster but stalled once in 30 replies (the second
# chunk came at most 0.13 s late); with 14 it came at least 0.07 s early.
# Flow steps stay at 5: 3 saved 0.02 s and garbled more words, 10 cost 0.05 s.
DEFAULT_FLOW_STEPS = 5
DEFAULT_TTS_CHUNK = 1
DEFAULT_FIRST_CHUNK = 14
DEFAULT_WAV_CHUNK = 12
# The smallest chunk ChunkSchedule makes to top up a first delta that the
# leading-silence trim left short. The model's own duplex streaming code
# vocodes chunks this small (modeling_minicpmo.py at MODEL_REVISION, its
# token2wav loop "while len(self.token2wav_buffer) >= self.pre_lookahead +
# 5": chunks of 5 tokens and up), so token2wav is known to work on them.
MIN_TOPUP_CHUNK = 5

# The model revision this backend was written and measured against, and the
# sha256 of that revision's modeling_minicpmo.py (its Hugging Face git blob
# is e9f61c093d6711793dfb629634cdca9fb900b2d0). snapshot_download fetches
# exactly that revision, and chunked_generate refuses to patch any other
# source: its three edits are exact-count checks on single lines, so a model
# update that kept those lines but changed the loop around them would
# otherwise run half-understood.
MODEL_ID = "openbmb/MiniCPM-o-4_5"
MODEL_REVISION = "d59117d19ddb8a28a62f1b5f4e3b34ac48d510a4"
MODELING_SHA256 = "25359f891d1aa81de16b51a24a97b8c8262b83ce3920c36b92be441fde8e4282"


def env_int(name: str, default: int, low: int, high: int) -> int:
    """An integer setting from the environment, checked against its range."""
    raw = os.environ.get(name, "")
    value = int(raw) if raw.strip() else default
    if not low <= value <= high:
        raise ValueError(f"{name}={value} is outside {low}..{high}")
    return value


def check_source(fn, expected: str | None = None) -> str:
    """Raise unless the file that defines `fn` (the remote code's
    streaming_generate) is MODEL_REVISION's modeling_minicpmo.py, by sha256.
    Returns the path checked."""
    expected = expected or MODELING_SHA256
    path = inspect.getsourcefile(inspect.unwrap(fn))
    if path is None:
        raise RuntimeError("cannot find the source file of streaming_generate to check its model revision")
    with open(path, "rb") as f:
        digest = hashlib.sha256(f.read()).hexdigest()
    if digest != expected:
        raise RuntimeError(f"{path} (sha256 {digest[:12]}) is not {MODEL_ID} revision {MODEL_REVISION[:7]}'s "
                           f"modeling_minicpmo.py (sha256 {expected[:12]}): the chunk-size patch "
                           "(chunked_generate) was written against that revision only; refusing to run it on "
                           "another")
    return path


class ChunkSchedule:
    """The size, in speech tokens, of each token2wav chunk of a reply: the
    first is `first`, and every later one `later`, except while the server
    still holds the first delta because the leading-silence trim left it
    short (server.py, onset.FirstDeltaBuffer). Then the next chunk is just
    long enough to make up what is missing: ceil(missing s x 25 tokens/s),
    at least MIN_TOPUP_CHUNK and at most `later`.

    Why a short top-up rather than a longer first chunk for every reply: the
    trim removes a different amount from each reply (0.20-0.25 s in 30
    replies, talker/README.md "Leading silence"), and is only known once the
    first chunk is vocoded. Each top-up token costs one TTS step (about
    10-17 ms) and the top-up one more token2wav call; waiting instead for a
    whole `later` chunk would cost all of its tokens.

    `size(idx)` is called by the patched streaming_generate's token2wav loop
    up to three times per chunk (the length check before each new token,
    the slice, and the advance after the chunk is yielded), and the server
    consumes the yielded chunk between the slice and the advance, which
    changes `missing`. So each chunk's size is fixed the first time it is
    asked for, and every later call for that chunk returns the same value.
    begin() starts a reply: it forgets the sizes and takes the reply's
    `missing` callable (None: no first-delta buffer, plain first/later)."""

    def __init__(self, first: int, later: int):
        if first < 1 or later < 1:
            raise ValueError(f"chunk sizes must be positive, not {first}/{later}")
        self.first, self.later = first, later
        self.min_topup = min(MIN_TOPUP_CHUNK, later)
        self.missing: Callable[[], float] | None = None
        self.sizes: dict[int, int] = {}

    def begin(self, missing: Callable[[], float] | None) -> None:
        self.missing = missing
        self.sizes = {}

    def _size(self, idx: int) -> int:
        if idx == 0:
            return self.first
        need = self.missing() if self.missing is not None else 0.0
        if need <= 0:
            return self.later
        return max(self.min_topup, min(self.later, math.ceil(need * TOKENS_PER_SEC - 1e-9)))

    def size(self, idx: int, _model_size: int | None = None) -> int:
        if idx not in self.sizes:
            self.sizes[idx] = self._size(idx)
        return self.sizes[idx]


def chunked_generate(model, first_chunk: int, wav_chunk: int, expected_sha256: str | None = None,
                     schedule: ChunkSchedule | None = None):
    """`model.streaming_generate` with a first token2wav chunk of
    `first_chunk` speech tokens and later chunks of `wav_chunk`, instead of
    the model's MODEL_CHUNK (25 tokens, 1 s) for every chunk. With a
    `schedule` (ChunkSchedule), its sizes are used instead, so the chunk
    after a too-short first delta can be a short top-up.

    The chunk size is a local constant inside the remote code's
    streaming_generate (modeling_minicpmo.py, snapshot d59117d: the
    token2wav loop's `CHUNK_SIZE = 25`), not a parameter, so the method is
    recompiled from its own source with the three uses of CHUNK_SIZE in that
    loop routed through `_talker_chunk(chunk_idx, CHUNK_SIZE)`. The source
    must be MODEL_REVISION's (check_source; `expected_sha256` overrides the
    digest for tests), and each edit must match exactly once, or this raises
    instead of running a half-patched model."""
    fn = type(model).streaming_generate
    check_source(fn, expected_sha256)
    src = textwrap.dedent(inspect.getsource(fn))
    edits = [
        ("if len(buffer) >= CHUNK_SIZE + pre_lookahead:",
         "if len(buffer) >= _talker_chunk(chunk_idx, CHUNK_SIZE) + pre_lookahead:"),
        ("buffer[: CHUNK_SIZE + pre_lookahead],", "buffer[: _talker_chunk(chunk_idx, CHUNK_SIZE) + pre_lookahead],"),
        ("buffer = buffer[CHUNK_SIZE:]", "buffer = buffer[_talker_chunk(chunk_idx, CHUNK_SIZE):]"),
    ]
    for old, new in edits:
        if src.count(old) != 1:
            raise RuntimeError(f"cannot set the first chunk: {old!r} occurs {src.count(old)} times in "
                               "streaming_generate (not the model revision this was written for)")
        src = src.replace(old, new)
    ns = dict(inspect.unwrap(fn).__globals__)
    if schedule is None:
        ns["_talker_chunk"] = lambda idx, _model_size: first_chunk if idx == 0 else wav_chunk
    else:
        ns["_talker_chunk"] = schedule.size
    exec(compile(src, f"<streaming_generate, chunks {first_chunk}/{wav_chunk} tokens>", "exec"), ns)  # noqa: S102
    return types.MethodType(ns["streaming_generate"], model)


# Per-session text decoding (server.py, `session.x_text_decoding`): "sample"
# is the model's own default and this backend's behaviour before the setting
# existed; "greedy" picks the most likely text token at every step.
#
# What `do_sample` reaches, read in the remote code at MODEL_REVISION
# (modeling_minicpmo.py, MiniCPMO.streaming_generate; utils.py): only the
# text LLM. streaming_generate hands it to its audio_chunk_generator, which
# passes it to ChunkPrefillChunkGenerate.chunk_generate, the Qwen3 thinker's
# token loop: with do_sample=False that loop takes torch.argmax of the logits
# instead of top-k 100 / top-p 0.8 filtering and torch.multinomial. The
# logit adjustments before that choice still apply in both modes (the
# forbidden tokens, repetition penalty 1.02, our length_penalty 1.1 on the
# terminators, temperature 0.7, which cannot change an argmax). The speech
# tokens are sampled by TTSStreamingGenerator.generate_with_buffer, which
# never sees do_sample: it always draws with torch.multinomial, with the
# settings of streaming_generate's separate `tts_sampling_params` argument
# (TTSSamplingParams: temperature 0.8, top-p 0.85, top-k 25, repetition
# penalty 1.05), which this backend does not pass in either mode. So
# "greedy" is greedy text with the audio decoding unchanged; the speech
# still differs from a sampled reply's because it is conditioned on the
# (different) text tokens and their hidden states, and because the text
# loop no longer draws from the CUDA random generator the TTS draws from.
TEXT_DECODINGS = ("sample", "greedy")


class MiniCpmTalker:
    name = "minicpm-o-4.5"
    # The session.x_text_decoding values this backend implements (server.py
    # accepts only "sample" for a backend without this attribute).
    text_decodings = TEXT_DECODINGS

    def __init__(self, model_id: str = MODEL_ID, voice_ref: str | None = None,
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
        # A local directory is used as is (chunked_generate still checks its source).
        path = model_id if os.path.isdir(model_id) else snapshot_download(model_id, revision=MODEL_REVISION,
                                                                            allow_patterns=None)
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
        # TALKER_FLOW_STEPS: flow-matching steps per token2wav chunk (the
        # model's default is 10). TALKER_TTS_CHUNK: audio tokens the TTS
        # hands to the token2wav loop at a time (streaming_generate's
        # audio_token_chunk_size). TALKER_FIRST_CHUNK, TALKER_WAV_CHUNK: speech
        # tokens in the first and in every later token2wav chunk
        # (chunked_generate). README.md, "First audio".
        self.flow_steps = env_int("TALKER_FLOW_STEPS", DEFAULT_FLOW_STEPS, 1, 50)
        self.tts_chunk = env_int("TALKER_TTS_CHUNK", DEFAULT_TTS_CHUNK, 1, 100)
        self.first_chunk = env_int("TALKER_FIRST_CHUNK", DEFAULT_FIRST_CHUNK, 1, 100)
        self.wav_chunk = env_int("TALKER_WAV_CHUNK", DEFAULT_WAV_CHUNK, 1, 100)
        model.init_tts(enable_float16=os.environ.get("TALKER_TTS_FP16", "0") == "1", n_timesteps=self.flow_steps)
        self.model = model
        # The chunk sizes, with the top-up of a too-short first delta
        # (ChunkSchedule). Always patched, also at the model's own 25/25:
        # the top-up needs the chunk size to be a function.
        self.schedule = ChunkSchedule(self.first_chunk, self.wav_chunk)
        self._streaming_generate = chunked_generate(model, self.first_chunk, self.wav_chunk,
                                                    schedule=self.schedule)
        # Barge-in: the generator only yields once per audio chunk (0.48 s by
        # default after the first, 1 s in the model's own setting), so a cancel is checked
        # before every LLM and TTS forward step instead.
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

    def release(self) -> None:
        """Drop the conversation the model holds: the LLM and Whisper KV
        caches and the turn state (what reset() drops before it prefills a
        new system prompt), the model's speculative snapshot, and the last
        reply's token2wav streaming state (the flow estimator's attention
        caches and the vocoder overlap, `audio_tokenizer.stream_cache` and
        `hift_cache_dict`: up to about 0.8 GB on GPU 0, measured 2026-11-03,
        and enough to decide whether an 8000-token prefill fits).
        streaming_generate clones both afresh from `token2wav_cache` before
        a reply's first audio chunk (modeling_minicpmo.py at MODEL_REVISION,
        "self.tts.audio_tokenizer.stream_cache = torch_clone_recursive("),
        so nothing reads them between replies. The warm state stays:
        weights, the token2wav prompt cache of the voice
        (reset_token2wav_cache=False, as in reset()), compiled kernels. The
        server calls it when a client leaves and when a job runs out of GPU
        memory; the next conversation calls reset() as it always did."""
        self.model.reset_session(reset_token2wav_cache=False)
        self.model.clear_speculative_snapshot()
        tokenizer = getattr(getattr(self.model, "tts", None), "audio_tokenizer", None)
        if tokenizer is not None and getattr(tokenizer, "stream_cache", None) is not None:
            tokenizer.stream_cache = None
            tokenizer.hift_cache_dict = {}
        self.session_id = None
        self.user_turn_open = False
        self._audio_pos = 0

    def free_memory(self) -> None:
        """After an out-of-memory failure: collect the garbage that still
        holds tensors and return the allocator's cached blocks to the driver
        (https://pytorch.org/docs/stable/notes/cuda.html#memory-management)."""
        import gc

        gc.collect()
        torch.cuda.empty_cache()

    def memory(self) -> dict:
        """The CUDA caching allocator's counters for this process, in bytes
        (GET /health `gpu_memory`): allocated by live tensors, reserved by
        the allocator (what nvidia-smi shows, minus the CUDA context), and
        the peak allocated since the talker started."""
        return {"allocated": torch.cuda.memory_allocated(), "reserved": torch.cuda.memory_reserved(),
                "peak_allocated": torch.cuda.max_memory_allocated()}

    # ---- generation ---------------------------------------------------------

    def generate(self, cancelled: Callable[[], bool],
                 text_decoding: str = "sample",
                 first_delta_missing: Callable[[], float] | None = None) -> Iterator[tuple[str, object]]:
        """One reply. `text_decoding`: one of TEXT_DECODINGS ("greedy":
        do_sample=False, which reaches the text LLM only; see TEXT_DECODINGS).
        `first_delta_missing`: the seconds of audio the server's first delta
        still lacks after the leading-silence trim (server.py); while it is
        positive the next token2wav chunk is a short top-up (ChunkSchedule)."""
        if text_decoding not in TEXT_DECODINGS:
            raise ValueError(f"text_decoding must be one of {TEXT_DECODINGS}, not {text_decoding!r}")
        schedule = getattr(self, "schedule", None)
        if schedule is not None:
            schedule.begin(first_delta_missing)
        self.user_turn_open = False
        self._cancelled = cancelled
        if self.profile:
            self.profile.reset()
        it = self._streaming_generate(
            session_id=self.session_id,
            generate_audio=True,
            audio_token_chunk_size=self.tts_chunk,
            use_tts_template=True,
            enable_thinking=False,
            do_sample=text_decoding == "sample",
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

    def settings(self) -> dict:
        """The generation settings this backend runs with (GET /health)."""
        return {"flow_steps": self.flow_steps, "tts_chunk": self.tts_chunk, "first_chunk": self.first_chunk,
                "first_chunk_secs": self.first_chunk / TOKENS_PER_SEC, "wav_chunk": self.wav_chunk,
                "min_topup_chunk": min(MIN_TOPUP_CHUNK, self.wav_chunk),
                "tts_fp16": os.environ.get("TALKER_TTS_FP16", "0") == "1"}

    def warmup(self) -> None:
        t0 = time.monotonic()
        self.reset("Answer in one short sentence.")
        self.add_text("user", "Say hello.")
        for _ in self.generate(lambda: False):
            pass
        self.release()  # idle means no conversation in the model, as after every client
        log.info("warm-up %.1fs", time.monotonic() - t0)


class _Profile:
    """TALKER_PROFILE=1: where a reply's time goes (CUDA-synchronized), in
    total and up to the end of the first token2wav call (the first audio
    chunk): LLM text chunks, TTS audio-token steps, token2wav."""

    def __init__(self, model):
        import importlib

        self.t: dict[str, float] = {}
        self.n: dict[str, int] = {}
        self.first: dict[str, tuple[float, int]] | None = None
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
        if label == "token2wav" and self.first is None:
            self.first = {k: (v, self.n[k]) for k, v in self.t.items()}

    def reset(self):
        self.t.clear()
        self.n.clear()
        self.first = None

    def report(self):
        log.info("profile: %s", ", ".join(f"{k} {v:.2f}s/{self.n[k]}" for k, v in self.t.items()))
        if self.first:
            log.info("profile, first chunk: %s", ", ".join(f"{k} {v:.3f}s/{n}" for k, (v, n) in self.first.items()))
