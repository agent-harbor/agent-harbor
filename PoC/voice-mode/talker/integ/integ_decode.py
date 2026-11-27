#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The MiniCPM-o TTS decode integration study: the talker with the spike's
variant 2 (a StaticCache and the whole decode step under CUDA graphs) as
its speech-token decoder, against the talker's own eager loop, in one
server process. prereg.json fixes everything the study measures; this
module is what the study image (Dockerfile here) runs on gpu-server-002
GPU 0, with the talker stopped. It is not integrated into ../minicpm.py:
that is a separate approval after the study.

    serve  --work /integ/work -- <server.py arguments>
        server.py (the image's /app/server.py, unchanged) with this module
        installed into its MiniCPM-o backend: after the backend's own load
        and warm-up, on the model thread, `install` builds the graph
        decoder, compiles and records it with one warm-up reply, checks
        that CUDA graphs replay, and records the GPU memory before and
        after (prereg.json "memory"). Every reply then runs the arm named in
        <work>/arm ("eager" or "graph"), read once at the reply's start, and
        appends one record to <work>/integ-events.jsonl.
    smoke  --work /integ/work
        the talker's load, then install with its graph warm-up and
        self-check only, and exit (0 if the self-check passed): a couple of
        minutes on the GPU before the full run (README.md, "Running it").
    memory --work /integ/work
        the memory attribution stage (a process of its own, before
        `serve`): records the CUDA caching allocator's history over the
        talker's load and warm-up, the spike's allocation order and this
        study's, the install and a short scripted conversation, and writes
        <work>/memory-attribution.json (where each peak comes from).

The graph arm reproduces the remote code's loop
(utils.TTSStreamingGenerator.generate_with_buffer at MODEL_REVISION, for the
TTS config's attention_type "full_attention" and num_vq 1, which install
checks) step for step: per text chunk the condition (+ text EOS on the last
chunk) + audio BOS is prefilled eagerly into the StaticCache at the remote's
positions, its token chosen exactly as the remote does (the weight-normed
head, / temperature, the repetition penalty and top-p/top-k on the reply's
tokens, softmax, torch.multinomial); then each decode step is one CUDA
graph replay of: code embedding, the TTS LlamaModel at the next position,
the head, / temperature, the repetition penalty on a 16-token ring (equal
to the remote processor; the spike's self-check and tests/), top-p, top-k,
softmax and the arg-max of probs / q, where q is an Exp(1) draw made just
before the replay, eagerly, from the default CUDA generator. That is
torch.multinomial's own algorithm for one sample (aten Distributions.cpp:
"s = argmax( p / q ) where q ~ Exp(1)", the same empty_like(probs)
.exponential_ draw), so the graph arm samples from the same distribution
with the same random stream as the eager arm; only the kernels' rounding
differs. The token buffer, the yields and the generator's state follow the
remote loop line by line (integrated_generate_with_buffer).

Two departures, both bounded and recorded per reply:
- the StaticCache holds `max_cache_len` positions (prereg.json; 1024, about
  35 s of speech per reply). A reply that would pass it continues on the
  remote's eager path, with its KV copied into a DynamicCache
  (`overflows` in the reply's record);
- the talker's barge-in check, a forward pre-hook on the TTS backbone, is
  called by hand before every graph replay (a hook is not traced into a
  graph); the eager prefill calls the backbone normally, hooks included.

Memory (README.md, "Where variant 2's memory went"): the StaticCache is
allocated after torch.cuda.empty_cache, so its 40 per-layer tensors take
fresh allocator segments instead of splitting, and pinning, the large
blocks the talker's warm-up left cached. That pinning was most of the
spike's +0.85 GB.

Nothing is played and no audio is written here; the client saves the
replies it receives (integ_runner.py).
"""

# cspell:ignore cudagraph cudagraphs inductor multinomial parametrize logits jsonl prereg minicpm

from __future__ import annotations

import argparse
import contextlib
import gc
import hashlib
import importlib
import json
import os
import sys
import threading
import time
from collections.abc import Callable
from pathlib import Path

HERE = Path(__file__).resolve().parent
ARMS = ("eager", "graph")
DEFAULT_MAX_CACHE_LEN = 1024
# generate_with_buffer's max_new_token default (forwards per text chunk).
MAX_NEW_TOKEN = 500
EVENTS = "integ-events.jsonl"
MEMORY_SCHEMA = "vuc-integ-memory-attribution/1"
ARM_FILE = "arm"
# CPU-side calls that launch GPU work, as the spike counted them.
LAUNCH_CALLS = ("cudaLaunchKernel", "cudaLaunchKernelExC", "cuLaunchKernel", "cuLaunchKernelEx", "cudaGraphLaunch")


def file_sha256(path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def ring(tokens: list[int], window: int, empty: int) -> list[int]:
    """The last `window` tokens in ring order (token i in slot i % window),
    `empty` in the slots not filled yet (the spike's ring)."""
    h = [empty] * window
    for i in range(max(0, len(tokens) - window), len(tokens)):
        h[i % window] = tokens[i]
    return h


class ArmControl:
    """The arm of the next reply: the content of <work>/arm, "eager" or
    "graph", read once at each reply's start. `forced` overrides the file
    (install's own warm-up replies run the graph arm). A missing or unknown
    value raises: a reply must never run an arm nobody chose."""

    def __init__(self, path: Path):
        self.path = Path(path)
        self.forced: str | None = None

    def read(self) -> str:
        if self.forced is not None:
            return self.forced
        try:
            value = self.path.read_text().strip()
        except OSError as e:
            raise RuntimeError(f"cannot read the arm file {self.path}: {e}") from e
        if value not in ARMS:
            raise RuntimeError(f"the arm file {self.path} says {value!r}, not one of {ARMS}")
        return value


class Recorder:
    """Appends one JSON object per line to <work>/integ-events.jsonl
    (flushed at once, so a crash keeps every earlier record). The container
    runs as root, like the talker; INTEG_OWNER ("uid:gid") gives the file
    to the host user who reads it."""

    def __init__(self, path: Path, owner: str | None = None):
        self.path = Path(path)
        self.owner = owner
        self.lock = threading.Lock()
        self.seq = 0

    def write(self, rec: dict) -> dict:
        with self.lock:
            self.seq += 1
            rec = {"seq": self.seq, "at": round(time.time(), 3), **rec}
            new = not self.path.exists()
            with open(self.path, "a") as f:
                f.write(json.dumps(rec, default=str) + "\n")
            if new and self.owner:
                uid, gid = (int(x) for x in self.owner.split(":"))
                try:
                    os.chown(self.path, uid, gid)
                except OSError:
                    pass
            return rec


# ---- the memory stage's peak attribution (no torch) ------------------------



def _frames(entry: dict, n: int = 6) -> list[str]:
    out = []
    for f in entry.get("frames") or []:
        name = str(f.get("filename", "?")).rsplit("/", 1)[-1]
        out.append(f"{name}:{f.get('line', '?')} {f.get('name', '?')}")
        if len(out) >= n:
            break
    return out


def attribute_peak(trace: list[dict], allocated_now: int, top: int = 5) -> dict:
    """The peak of allocated memory over a CUDA caching-allocator trace
    (torch.cuda.memory._snapshot()["device_traces"][0]: "alloc" adds a
    block's size, "free_completed" takes it away) and the largest blocks
    live at that moment that the trace saw allocated, with their Python
    frames. The trace may have dropped its oldest events (a ring of
    max_entries), so absolute values are anchored at the end:
    `allocated_now` is torch.cuda.memory_allocated() when the snapshot was
    taken. https://pytorch.org/docs/stable/torch_cuda_memory.html"""
    deltas = []
    for e in trace:
        a = e.get("action")
        if a == "alloc":
            deltas.append(int(e["size"]))
        elif a == "free_completed":
            deltas.append(-int(e["size"]))
        else:
            deltas.append(0)
    total = sum(deltas)
    level = allocated_now - total  # allocated just before the first retained event
    start = level
    peak, peak_at = level, -1
    for i, d in enumerate(deltas):
        level += d
        if level > peak:
            peak, peak_at = level, i
    live: dict = {}
    for i, e in enumerate(trace[:peak_at + 1]):
        if e.get("action") == "alloc":
            live[e.get("addr")] = e
        elif e.get("action") == "free_completed":
            live.pop(e.get("addr"), None)
    biggest = sorted(live.values(), key=lambda e: -int(e["size"]))[:top]
    return {"events": len(trace), "allocated_at_trace_start": start, "peak_allocated": peak, "peak_index": peak_at,
            "peak_over_start": peak - start, "allocated_at_end": allocated_now,
            "largest_live_at_peak": [{"size": int(e["size"]), "frames": _frames(e)} for e in biggest]}


# ---- everything below needs torch -----------------------------------------

def _torch():
    import torch

    return torch


def rep_penalty_fixed(penalty: float, hist, scores):
    """CustomRepetitionPenaltyLogitsProcessorRepeat (modeling_minicpmo.py) on
    a fixed-size history (the spike's function): `hist` [1, past_window]
    holds the reply's last tokens in ring order, scores.size(1) (one past
    the last code) in the slots not filled yet. The counts, and so every
    operation after them, equal the remote processor's, which counts the
    last past_window tokens with one_hot(., num_codes).sum(1)."""
    torch = _torch()
    import torch.nn.functional as F

    v = scores.size(1)
    freq = F.one_hot(hist, v + 1).sum(1)[:, :v]
    alpha = torch.pow(penalty, freq)
    scores = scores.contiguous()
    inp = scores.multiply(alpha)
    oth = scores.divide(alpha)
    return torch.where(scores < 0, inp, oth)


def mem_point(label: str) -> dict:
    """The allocator's counters after a full collection and empty_cache
    (https://pytorch.org/docs/stable/notes/cuda.html#memory-management):
    what the process holds, without what it merely cached."""
    torch = _torch()
    gc.collect()
    torch.cuda.synchronize()
    torch.cuda.empty_cache()
    stats = torch.cuda.memory_stats()
    free, total = torch.cuda.mem_get_info()
    return {"label": label, "allocated": torch.cuda.memory_allocated(), "reserved": torch.cuda.memory_reserved(),
            "peak_allocated": torch.cuda.max_memory_allocated(), "peak_reserved": torch.cuda.max_memory_reserved(),
            "segments": stats.get("segment.all.current"), "inactive_split_bytes":
            stats.get("inactive_split_bytes.all.current"), "free": free, "total": total}


class SamplingSettings:
    """What the graph is compiled for: the TTSSamplingParams defaults that
    streaming_generate passes through gen_logits (the talker passes no
    tts_sampling_params), read from the remote modules themselves.
    `matches(gen)` is checked on every reply's generator."""

    def __init__(self, modeling, utils, num_code: int, device):
        torch = _torch()
        params = utils.TTSSamplingParams()
        warpers, processors = modeling.gen_logits(num_code=num_code, repetition_penalty=params.repetition_penalty,
                                                  top_p=params.top_p, top_k=params.top_k)
        reps = [p for p in processors if type(p).__name__ == "CustomRepetitionPenaltyLogitsProcessorRepeat"]
        if len(processors) != 1 or len(reps) != 1:
            raise RuntimeError(f"expected exactly one repetition-penalty processor, got {processors}")
        self.warpers = warpers
        self.penalty = float(reps[0].penalty)
        self.window = int(reps[0].past_window)
        self.temperature = torch.tensor([params.temperature], dtype=torch.float, device=device)
        self.signature = self._signature(params.temperature, processors, warpers)

    @staticmethod
    def _signature(temperature, processors, warpers) -> tuple:
        def desc(x):
            keep = ("penalty", "past_window", "max_input_ids", "top_p", "top_k", "min_tokens_to_keep", "filter_value")
            return (type(x).__name__, tuple((k, getattr(x, k)) for k in keep if hasattr(x, k)))

        return (round(float(temperature), 6), tuple(desc(p) for p in processors), tuple(desc(w) for w in warpers))

    def matches(self, gen) -> bool:
        return self._signature(float(gen.temperature.item()), gen.logits_processors, gen.logits_warpers) == \
            self.signature


class GraphDecoder:
    """Variant 2 for the talker's TTS: one StaticCache of `max_cache_len`
    positions, an eager prefill into it, and the decode step under
    torch.compile(mode="reduce-overhead") (CUDA graphs). With
    `compile=False` the very same step function runs eagerly (the CPU
    tests). One reply at a time: `begin` resets the cache for a new
    generator. Counters (`stats`) are per reply."""

    def __init__(self, tts, modeling, utils, max_cache_len: int = DEFAULT_MAX_CACHE_LEN, compile: bool = True):
        torch = _torch()
        import torch.nn.functional as F
        import torch.nn.utils.parametrize as P
        from transformers.cache_utils import StaticCache

        if tts.num_vq != 1 or tts.attention_type != "full_attention":
            raise RuntimeError(f"TTS num_vq {tts.num_vq}, attention {tts.attention_type}: not what this reproduces")
        self.tts, self.dev = tts, tts.device
        self.backbone = tts.model
        self.num_code = int(tts.config.num_audio_tokens)
        self.eos_id = self.num_code - 1
        self.settings = SamplingSettings(modeling, utils, self.num_code, self.dev)
        self.capacity = int(max_cache_len)
        dtype = next(self.backbone.parameters()).dtype
        if self.dev.type == "cuda":
            # Fresh segments for the cache (module docstring, "Memory").
            gc.collect()
            torch.cuda.empty_cache()
        self.cache = StaticCache(config=self.backbone.config, max_batch_size=1, max_cache_len=self.capacity,
                                 device=self.dev, dtype=dtype)
        with P.cached():
            # The weight-normed head, materialized once (the remote computes
            # the same tensor under P.cached() at every step).
            self.weight = tts.head_code[0].weight.detach().clone()
        self.emb = tts.emb_code[0]
        w = self.settings.window
        self.tok = torch.zeros((1, 1), dtype=torch.long, device=self.dev)
        self.pos = torch.zeros((1,), dtype=torch.long, device=self.dev)   # RoPE position (the remote's pos_ids)
        self.kvi = torch.zeros((1,), dtype=torch.long, device=self.dev)   # the StaticCache slot written
        self.hist = torch.full((1, w), self.num_code, dtype=torch.long, device=self.dev)
        self.cnt = torch.zeros((1,), dtype=torch.long, device=self.dev)
        self.noise = torch.ones((1, self.num_code), dtype=torch.float, device=self.dev)
        for t in (self.weight, self.tok, self.pos, self.kvi, self.hist, self.cnt, self.noise):
            torch._dynamo.mark_static_address(t)
        backbone, cache, emb, weight = self.backbone, self.cache, self.emb, self.weight
        temperature, warpers, penalty = self.settings.temperature, self.settings.warpers, self.settings.penalty

        def step(tok, pos, kvi, hist, cnt, noise):
            # backbone.forward, not backbone(...): the talker's pre-hook is
            # called by hand before the replay (decode), not traced.
            h = backbone.forward(position_ids=pos.view(1, 1), cache_position=kvi, past_key_values=cache,
                                 inputs_embeds=emb(tok), use_cache=True).last_hidden_state
            logits = F.linear(h, weight)[:, -1].float() / temperature
            logits = rep_penalty_fixed(penalty, hist, logits)
            for wp in warpers:
                logits = wp(hist, logits)
            probs = F.softmax(logits, dim=-1)
            nxt = (probs / noise).argmax(dim=-1, keepdim=True)  # torch.multinomial(probs, 1)'s algorithm
            tok.copy_(nxt)
            pos.add_(1)
            kvi.add_(1)
            hist.index_copy_(1, cnt % w, nxt)
            cnt.add_(1)
            return nxt

        self.compiled = bool(compile)
        if compile:
            import torch._inductor.config as inductor_config

            # The noise is drawn eagerly; nothing random is left in the graph.
            inductor_config.fallback_random = True
            self.step = torch.compile(step, mode="reduce-overhead", dynamic=False)
        else:
            self.step = step
        self.owner = None
        self.dynamic = None      # the DynamicCache after an overflow
        self.kv_len = 0
        self.host_tokens: list[int] = []
        self._stale = True
        self.stats = self._zero_stats()

    @staticmethod
    def _zero_stats() -> dict:
        return {"generators": 0, "prefills": 0, "graph_steps": 0, "eager_steps": 0, "overflows": 0,
                "settings_mismatch": 0}

    def reset_stats(self) -> dict:
        out, self.stats = self.stats, self._zero_stats()
        return out

    # -- one reply ----------------------------------------------------------

    def begin(self, owner) -> None:
        self.cache.reset()
        self.owner = owner
        self.dynamic = None
        self.kv_len = 0
        self.host_tokens = []
        self._stale = True
        self.stats["generators"] += 1

    def _run_hooks(self) -> None:
        for hook in list(self.backbone._forward_pre_hooks.values()):
            hook(self.backbone, ())

    def choose(self, gen, hidden, tokens: list):
        """The remote loop's token choice: the head on the last position,
        / temperature, the processors and warpers on the reply's tokens so
        far (none before its first), softmax, torch.multinomial."""
        torch = _torch()
        import torch.nn.functional as F

        logits = F.linear(hidden, self.weight)[:, -1].float()
        logits = logits / self.settings.temperature
        if tokens:
            ids = torch.cat(tokens, dim=1)
            for p in gen.logits_processors:
                logits = p(ids, logits)
            for wp in gen.logits_warpers:
                logits = wp(ids, logits)
        scores = F.softmax(logits, dim=-1)
        nxt = torch.multinomial(scores, num_samples=1).view(-1, 1)[:, 0:1]
        return nxt, int(nxt.item())

    def _overflow(self) -> None:
        """Continue this reply on the eager path: the KV written so far,
        copied into a DynamicCache."""
        from transformers.cache_utils import DynamicCache

        n = self.kv_len
        legacy = tuple((k[:, :, :n].clone(), v[:, :, :n].clone())
                       for k, v in zip(self.cache.key_cache, self.cache.value_cache))
        self.dynamic = DynamicCache.from_legacy_cache(legacy)
        self.stats["overflows"] += 1

    def prefill(self, gen, cond, start: int, tokens: list):
        """t == 0 of a text chunk: `cond` at positions start.., eagerly."""
        torch = _torch()
        n = cond.shape[1]
        if self.dynamic is None and self.kv_len + n > self.capacity:
            self._overflow()
        pos = torch.arange(start, start + n, dtype=torch.long, device=self.dev).unsqueeze(0)
        if self.dynamic is None:
            cp = torch.arange(self.kv_len, self.kv_len + n, dtype=torch.long, device=self.dev)
            out = self.backbone(position_ids=pos, cache_position=cp, past_key_values=self.cache, inputs_embeds=cond,
                                use_cache=True)
        else:
            out = self.backbone(position_ids=pos, past_key_values=self.dynamic, inputs_embeds=cond, use_cache=True)
        self.kv_len += n
        self.stats["prefills"] += 1
        self._stale = True
        return self.choose(gen, out.last_hidden_state, tokens)

    def decode(self, gen, pos: int, tokens: list):
        """t >= 1: feed the reply's last token at position `pos`."""
        torch = _torch()
        if self.dynamic is None and self.kv_len >= self.capacity:
            self._overflow()
        if self.dynamic is not None:
            emb = self.emb(tokens[-1])
            pos_ids = torch.tensor([[pos]], dtype=torch.long, device=self.dev)
            out = self.backbone(position_ids=pos_ids, past_key_values=self.dynamic, inputs_embeds=emb, use_cache=True)
            self.kv_len += 1
            self.stats["eager_steps"] += 1
            return self.choose(gen, out.last_hidden_state, tokens)
        if self._stale:
            self.tok.fill_(self.host_tokens[-1])
            self.pos.fill_(pos)
            self.kvi.fill_(self.kv_len)
            self.hist.copy_(torch.tensor([ring(self.host_tokens, self.settings.window, self.num_code)],
                                         dtype=torch.long, device=self.dev))
            self.cnt.fill_(len(self.host_tokens))
            self._stale = False
        self._run_hooks()
        self.noise.exponential_(1)
        if self.compiled:
            torch.compiler.cudagraph_mark_step_begin()
        nxt = self.step(self.tok, self.pos, self.kvi, self.hist, self.cnt, self.noise)
        tok = nxt.clone()  # the graph's output buffer is rewritten by the next replay
        val = int(tok.item())
        self.kv_len += 1
        self.stats["graph_steps"] += 1
        return tok, val

    def note_token(self, val: int) -> None:
        self.host_tokens.append(val)


def integrated_generate_with_buffer(self, condition, text_finished: bool = False, max_new_token: int = 500, *,
                                    decoder: GraphDecoder):
    """utils.TTSStreamingGenerator.generate_with_buffer (MODEL_REVISION) for
    attention_type "full_attention" and num_vq 1, with each forward and token
    choice done by `decoder`. Every other line follows the remote loop: the
    same state on `self`, the same buffer and the same yields. Called as a
    method (self = the reply's generator)."""
    torch = _torch()
    self.idx += 1
    self.device = self.tts.device
    if self.idx == 0:
        decoder.begin(self)
        if not decoder.settings.matches(self):
            decoder.stats["settings_mismatch"] += 1
            raise RuntimeError("this reply's TTS sampling settings are not the ones the graph was compiled for")
    elif decoder.owner is not self:
        raise RuntimeError("a TTS generator resumed after another one began: the graph decoder serves one at a time")

    if text_finished:
        condition = torch.cat([condition, self.text_eos_embed], dim=1)
    condition = torch.cat([condition, self.audio_bos_embeds], dim=1).to(self.device)
    self.all_conditions.append(condition)
    current_chunk_info = {"condition_len": condition.shape[1], "audio_token_count": 0,
                          "condition": condition.clone(), "audio_tokens": []}
    current_condition = condition
    condition_length = current_condition.shape[1]
    prefill_len = condition_length
    finished = False  # the remote keeps a [1] bool tensor; a host bool is the same test without the sync
    chunk_generated_tokens = []

    with torch.inference_mode(False), torch.no_grad():
        for t in range(max_new_token):
            if t == 0:
                next_id, val = decoder.prefill(self, current_condition, self.text_start_pos, self.all_generated_tokens)
            else:
                next_id, val = decoder.decode(self, self.text_start_pos + prefill_len + t - 1,
                                              self.all_generated_tokens)
            self.past_key_values = decoder.cache if decoder.dynamic is None else decoder.dynamic

            if val == decoder.eos_id:
                finished = True
            else:
                next_tok = next_id
                self.all_generated_tokens.append(next_tok)
                decoder.note_token(val)
                chunk_generated_tokens.append(next_tok)
                current_chunk_info["audio_tokens"].append(next_tok.clone())
                current_chunk_info["audio_token_count"] += 1
                self._token_buffer.append(next_tok)

            if len(self._token_buffer) == 0:
                if text_finished:
                    yield torch.empty(1, 0, dtype=torch.long, device=self.device), True
                    break
                else:
                    break
            else:
                if len(self._token_buffer) >= self.chunk_size:
                    batch = torch.cat(self._token_buffer[: self.chunk_size], dim=1)
                    yield batch, False
                    self._token_buffer = self._token_buffer[self.chunk_size:]
                else:
                    if finished:
                        if text_finished:
                            batch = torch.cat(self._token_buffer, dim=1)
                            yield batch, True
                            self._token_buffer = []
                            break
                        else:
                            break
                    else:
                        continue

    self._chunk_info.append(current_chunk_info)
    self._total_seq_len += condition.shape[1] + len(chunk_generated_tokens)
    self.text_start_pos += condition.shape[1] + len(chunk_generated_tokens)


class Study:
    """The installed study: the arm switch, the dispatcher on the remote
    generator class and the per-reply records."""

    def __init__(self, talker, utils, decoder: GraphDecoder, arms: ArmControl, recorder: Recorder | None):
        self.talker, self.utils, self.decoder, self.arms, self.recorder = talker, utils, decoder, arms, recorder
        self.current = "eager"
        self.replies = 0
        self.phase = "install"  # the replies install runs itself; "serve" afterwards
        # The decoder counters of the last finished reply. The reply wrapper
        # takes (and zeroes) the decoder's counters when a reply ends, so this
        # is where anything after the reply reads them (graph_selfcheck).
        self.last_reply_stats: dict | None = None


def install(talker, *, work: Path | None = None, max_cache_len: int = DEFAULT_MAX_CACHE_LEN, compile: bool = True,
            arms: ArmControl | None = None, recorder: Recorder | None = None, warmup: bool = True,
            selfcheck: bool = True, count_launches: Callable[[Callable[[], None]], int] | None = None) -> Study:
    """Install the study into a loaded minicpm.MiniCpmTalker (on the model
    thread, after its own warm-up). Records the memory before and after,
    and with `warmup` runs the talker's own warm-up reply in the graph arm
    (compile, graph recording) and, with `selfcheck`, a second one under
    torch.profiler, which must replay at least one CUDA graph per decode
    step (prereg.json "validity"); otherwise it raises. `count_launches`
    replaces the profiler's count (the CPU tests, which have no CUDA graph)."""
    torch = _torch()
    model = talker.model
    modeling = sys.modules[type(model).__module__]
    utils = importlib.import_module(type(model).__module__.rsplit(".", 1)[0] + ".utils")
    hooks = model.tts.model._forward_pre_hooks
    if len(hooks) != 1:
        raise RuntimeError(f"the TTS backbone has {len(hooks)} forward pre-hooks; minicpm.py registers one")
    cuda = model.tts.device.type == "cuda"
    before = mem_point("before_install") if cuda else None
    if cuda:
        torch.cuda.reset_peak_memory_stats()
    t0 = time.monotonic()
    decoder = GraphDecoder(model.tts, modeling, utils, max_cache_len=max_cache_len, compile=compile)
    arms = arms or ArmControl(Path(work or ".") / ARM_FILE)
    study = Study(talker, utils, decoder, arms, recorder)

    cls = utils.TTSStreamingGenerator
    eager_impl = cls.generate_with_buffer  # the remote's, wrapped by TALKER_PROFILE's profiler when it is on

    def graph_impl(self, condition, text_finished=False, max_new_token=500):
        return integrated_generate_with_buffer(self, condition, text_finished, max_new_token, decoder=decoder)

    graph_wrapped = graph_impl
    profile = getattr(talker, "profile", None)
    if profile is not None:
        # The same TALKER_PROFILE accounting ("tts") around the graph arm.
        cls.generate_with_buffer = graph_impl
        profile._wrap_gen(cls, "generate_with_buffer", "tts")
        graph_wrapped = cls.generate_with_buffer

    def dispatch(self, *a, **k):
        arm = getattr(self, "_integ_arm", None)
        if arm is None:
            arm = self._integ_arm = study.current
        return (graph_wrapped if arm == "graph" else eager_impl)(self, *a, **k)

    cls.generate_with_buffer = dispatch
    orig_generate = talker.generate

    def generate(cancelled: Callable[[], bool], *a, **k):
        arm = arms.read()
        study.current = arm
        study.replies += 1
        decoder.reset_stats()
        if cuda:
            torch.cuda.reset_peak_memory_stats()
        start = {"allocated": torch.cuda.memory_allocated(), "reserved": torch.cuda.memory_reserved()} if cuda else {}
        t1, text, status = time.monotonic(), "", "completed"
        try:
            for kind, value in orig_generate(cancelled, *a, **k):
                if kind == "text":
                    text += value
                yield kind, value
        except BaseException as e:
            status = type(e).__name__
            raise
        finally:
            st = decoder.reset_stats()
            study.last_reply_stats = dict(st)
            rec = {"event": "reply", "phase": study.phase, "reply": study.replies, "arm": arm, "status": status,
                   "text": text,
                   "secs": round(time.monotonic() - t1, 4), **st, "memory_start": start}
            if cuda:
                rec["memory_end"] = {"allocated": torch.cuda.memory_allocated(),
                                     "reserved": torch.cuda.memory_reserved(),
                                     "peak_allocated": torch.cuda.max_memory_allocated(),
                                     "peak_reserved": torch.cuda.max_memory_reserved()}
            if arm == "eager" and st["generators"]:
                rec["error"] = "the eager arm ran the graph decoder"
            if recorder:
                recorder.write(rec)

    talker.generate = generate
    check = {}
    if warmup:
        arms.forced = "graph"
        try:
            t2 = time.monotonic()
            talker.warmup()
            check["first_warmup_s"] = round(time.monotonic() - t2, 3)
            if selfcheck:
                check.update(graph_selfcheck(talker, study, count_launches))
        finally:
            arms.forced = None
    install_peak = {"peak_allocated": torch.cuda.max_memory_allocated(),
                    "peak_reserved": torch.cuda.max_memory_reserved()} if cuda else {}
    after = mem_point("after_install") if cuda else None
    rec = {"event": "install", "max_cache_len": decoder.capacity, "compiled": decoder.compiled,
           "install_s": round(time.monotonic() - t0, 3), "memory_before": before, "memory_after": after,
           "install_peak": install_peak, "selfcheck": check, "dynamo_counters": dynamo_counters(),
           "talker_settings": talker.settings() if hasattr(talker, "settings") else None}
    if before and after:
        rec["memory_delta"] = {"allocated": after["allocated"] - before["allocated"],
                               "reserved": after["reserved"] - before["reserved"]}
    if recorder:
        recorder.write(rec)
    if selfcheck and warmup and not check.get("ok"):
        raise RuntimeError(f"the graph self-check failed: {check}")
    study.install_record = rec
    study.phase = "serve"
    return study


def selfcheck_verdict(graph_steps: int, graph_launches: int) -> dict:
    """The self-check's rule (prereg.json "validity"): the reply ran graph
    decode steps, and at least one cudaGraphLaunch per step."""
    per_step = graph_launches / graph_steps if graph_steps else 0.0
    return {"graph_steps": graph_steps, "graph_launches": graph_launches,
            "graph_launches_per_step": round(per_step, 3), "ok": graph_steps > 0 and per_step >= 1.0}


def profiled_graph_launches(run: Callable[[], None]) -> int:
    """cudaGraphLaunch calls (CPU-side events) while `run` runs under torch.profiler."""
    torch = _torch()
    from torch.autograd import DeviceType

    with torch.profiler.profile(activities=[torch.profiler.ProfilerActivity.CPU,
                                            torch.profiler.ProfilerActivity.CUDA]) as prof:
        run()
    return sum(1 for e in prof.events() if e.device_type != DeviceType.CUDA and e.name == "cudaGraphLaunch")


def graph_selfcheck(talker, study: Study, count_launches: Callable[[Callable[[], None]], int] | None = None) -> dict:
    """The talker's warm-up reply once more, in the graph arm, with its CUDA
    graph launches counted (torch.profiler by default): selfcheck_verdict.

    The graph steps come from the reply's own counters
    (study.last_reply_stats), not from the decoder after the reply. The
    reply wrapper zeroes the decoder's counters when the reply ends, and
    the first GPU attempt (2026-11-27 14:18Z) read them there, after the
    zeroing: 0 steps against 93 launches, while that reply's record said
    93 graph steps."""
    study.last_reply_stats = None
    launches = (count_launches or profiled_graph_launches)(talker.warmup)
    steps = (study.last_reply_stats or {}).get("graph_steps", 0)
    return selfcheck_verdict(steps, launches)


def dynamo_counters() -> dict:
    try:
        from torch._dynamo.utils import counters

        return {k: {str(kk)[:160]: vv for kk, vv in v.items()} for k, v in counters.items() if v}
    except Exception as e:  # noqa: BLE001 - diagnostics only
        return {"error": str(e)}


def give_back(work: Path, owner: str | None) -> None:
    """chown -R <work> to `owner` ("uid:gid"): the container runs as root,
    like the talker, so what it writes (the compile cache too) would stay
    root's on the host (the spike's give_back)."""
    if not owner:
        return
    uid, gid = (int(x) for x in owner.split(":"))
    for p in [work, *work.rglob("*")]:
        with contextlib.suppress(OSError):
            os.chown(p, uid, gid, follow_symlinks=False)


def talker_sources(app: Path) -> dict:
    """sha256 of the talker sources the image carries, and of this module."""
    out = {name: file_sha256(app / name) for name in ("minicpm.py", "server.py", "onset.py")
           if (app / name).is_file()}
    out["integ_decode.py"] = file_sha256(Path(__file__).resolve())
    return out


def app_dir() -> Path:
    """Where the talker's sources are: /app in the image, ../ in a checkout."""
    for cand in (Path("/app"), HERE.parent):
        if (cand / "server.py").is_file() and (cand / "minicpm.py").is_file():
            return cand
    raise RuntimeError("cannot find the talker's server.py and minicpm.py in /app or ..")


def compile_cache_env(work: Path) -> None:
    """This study's own inductor/triton cache under <work> (set before torch
    is imported, as the spike did)."""
    os.environ.setdefault("TORCHINDUCTOR_CACHE_DIR", str(work / "compile-cache" / "inductor"))
    os.environ.setdefault("TRITON_CACHE_DIR", str(work / "compile-cache" / "triton"))


def serve(work: Path, server_args: list[str], max_cache_len: int) -> int:
    """server.py's main() with `install` run inside its load_backend, on its
    model thread, right after the MiniCPM-o backend has loaded."""
    work.mkdir(parents=True, exist_ok=True)
    compile_cache_env(work)
    app = app_dir()
    sys.path.insert(0, str(app))
    recorder = Recorder(work / EVENTS, os.environ.get("INTEG_OWNER"))
    import server

    orig_load = server.load_backend

    def load_backend(args):
        backend = orig_load(args)
        if args.backend != "minicpm":
            raise SystemExit("the study needs --backend minicpm")
        recorder.write({"event": "start", "sources": talker_sources(app), "argv": server_args,
                        "pid": os.getpid(), "env": {k: os.environ.get(k) for k in (
                            "TALKER_PROFILE", "TALKER_NICE", "TORCHINDUCTOR_CACHE_DIR", "TRITON_CACHE_DIR")}})
        install(backend, work=work, max_cache_len=max_cache_len, recorder=recorder)
        return backend

    server.load_backend = load_backend
    sys.argv = ["server.py", *server_args]
    server.main()
    return 0


# ---- the smoke check -----------------------------------------------------------

def smoke(work: Path, max_cache_len: int) -> int:
    """Stage `smoke`: the talker loads as the server loads it (its own
    warm-up included), then install with its graph warm-up and self-check,
    on the GPU, and nothing else. It prints the install record's summary
    and exits 0 if the self-check passed, 1 otherwise. A couple of minutes,
    to verify the decoder on the GPU before the full run's downtime. Records
    go to <work>/smoke-events.jsonl (the serving process's file is not
    touched)."""
    work.mkdir(parents=True, exist_ok=True)
    compile_cache_env(work)
    app = app_dir()
    sys.path.insert(0, str(app))
    import minicpm

    path = work / "smoke-events.jsonl"
    path.unlink(missing_ok=True)
    recorder = Recorder(path, os.environ.get("INTEG_OWNER"))
    recorder.write({"event": "start", "stage": "smoke", "sources": talker_sources(app)})
    talker = minicpm.MiniCpmTalker()
    rc = 0
    try:
        study = install(talker, work=work, max_cache_len=max_cache_len, arms=ArmControl(work / "arm-smoke"),
                        recorder=recorder)
        rec = study.install_record
    except RuntimeError as e:
        print(f"smoke: FAILED: {e}", flush=True)
        rc = 1
        rec = None
    if rec is not None:
        print("smoke: " + json.dumps({"selfcheck": rec["selfcheck"], "memory_delta": rec.get("memory_delta"),
                                      "install_s": rec["install_s"], "max_cache_len": rec["max_cache_len"]}),
              flush=True)
        print("smoke: OK", flush=True)
    give_back(work, os.environ.get("INTEG_OWNER"))
    return rc


# ---- the memory attribution stage -----------------------------------------

def memory_stage(work: Path, max_cache_len: int, spike_cache_len: int = 4096,
                 history_entries: int = 50_000) -> int:
    """Stage `memory` (module docstring), in a process of its own:
    1. the talker loads as in the server, with its warm-up held back;
    2. its warm-up reply, with the peak counters reset and the allocator's
       history recorded (python stacks, the last `history_entries` events):
       the peak and the largest blocks live at it (attribute_peak). The
       first reply runs cuDNN's benchmark search
       (minicpm.py sets torch.backends.cudnn.benchmark), whose workspace
       trials take what memory is free;
    3. the same warm-up again (cuDNN's choices cached): its peak;
    4. the spike's StaticCache allocation order (4096 positions allocated
       while the warm-up's blocks are cached, empty_cache afterwards) and
       this study's (empty_cache first), each measured and freed;
    5. install (its graph warm-up and self-check), then the registered
       attribution conversation once per arm, every reply recorded.
    Writes <work>/memory-attribution.json and memory-stage-events.jsonl."""
    work.mkdir(parents=True, exist_ok=True)
    compile_cache_env(work)
    torch = _torch()
    app = app_dir()
    sys.path.insert(0, str(app))
    import minicpm

    out: dict = {"schema": MEMORY_SCHEMA, "sources": talker_sources(app), "max_cache_len": max_cache_len,
                 "spike_cache_len": spike_cache_len, "history_entries": history_entries,
                 "cudnn_benchmark": None}
    warmup = minicpm.MiniCpmTalker.warmup
    minicpm.MiniCpmTalker.warmup = lambda self: None
    try:
        talker = minicpm.MiniCpmTalker()
    finally:
        minicpm.MiniCpmTalker.warmup = warmup
    out["cudnn_benchmark"] = bool(torch.backends.cudnn.benchmark)
    out["after_load"] = mem_point("after_load")

    torch.cuda.reset_peak_memory_stats()
    torch.cuda.memory._record_memory_history(max_entries=history_entries, stacks="python")
    talker.warmup()
    torch.cuda.synchronize()
    first_peak = torch.cuda.max_memory_allocated()
    allocated_now = torch.cuda.memory_allocated()
    snap = torch.cuda.memory._snapshot()
    torch.cuda.memory._record_memory_history(enabled=None)
    trace = (snap.get("device_traces") or [[]])[0]
    out["first_warmup"] = {"peak_allocated": first_peak, "peak_reserved": torch.cuda.max_memory_reserved(),
                           "attribution": attribute_peak(trace, allocated_now)}
    del snap, trace
    gc.collect()
    torch.cuda.reset_peak_memory_stats()
    talker.warmup()
    torch.cuda.synchronize()
    out["second_warmup"] = {"peak_allocated": torch.cuda.max_memory_allocated(),
                            "peak_reserved": torch.cuda.max_memory_reserved()}
    out["after_warmups"] = mem_point("after_warmups")

    from transformers.cache_utils import StaticCache

    model = talker.model
    dtype = next(model.tts.model.parameters()).dtype
    # A warm-up without a release afterwards leaves its blocks cached, as the
    # spike's replayer found them.
    talker.reset("Answer in one short sentence.")
    talker.add_text("user", "Say hello.")
    for _ in talker.generate(lambda: False):
        pass
    talker.release()
    cache = StaticCache(config=model.tts.model.config, max_batch_size=1, max_cache_len=spike_cache_len,
                        device=model.tts.device, dtype=dtype)
    out["spike_order"] = mem_point("spike_order")
    del cache
    out["spike_order_freed"] = mem_point("spike_order_freed")
    cache = StaticCache(config=model.tts.model.config, max_batch_size=1, max_cache_len=spike_cache_len,
                        device=model.tts.device, dtype=dtype)
    out["study_order"] = mem_point("study_order")
    del cache
    out["study_order_freed"] = mem_point("study_order_freed")

    arms = ArmControl(work / "arm-memory-stage")
    rec_path = work / "memory-stage-events.jsonl"
    rec_path.unlink(missing_ok=True)
    recorder = Recorder(rec_path, os.environ.get("INTEG_OWNER"))
    install(talker, work=work, max_cache_len=max_cache_len, arms=arms, recorder=recorder)
    prereg = json.loads((HERE / "prereg.json").read_text())
    conv = prereg["memory"]["attribution_conversation"]
    for arm in ARMS:
        arms.forced = arm
        talker.reset(conv["instructions"])
        for prompt in conv["prompts"]:
            talker.add_text("user", prompt)
            for _ in talker.generate(lambda: False, text_decoding="greedy"):
                pass
        talker.release()
    arms.forced = None
    out["final"] = mem_point("final")
    path = work / "memory-attribution.json"
    path.write_text(json.dumps(out, indent=1, default=str) + "\n")
    give_back(work, os.environ.get("INTEG_OWNER"))
    print(f"memory: wrote {path}", flush=True)
    return 0


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("serve", help="server.py with the study installed")
    s.add_argument("--work", type=Path, required=True)
    s.add_argument("--max-cache-len", type=int, default=DEFAULT_MAX_CACHE_LEN)
    s.add_argument("server_args", nargs=argparse.REMAINDER, help="-- then server.py's own arguments")
    k = sub.add_parser("smoke", help="install and its graph self-check only, then exit")
    k.add_argument("--work", type=Path, required=True)
    k.add_argument("--max-cache-len", type=int, default=DEFAULT_MAX_CACHE_LEN)
    m = sub.add_parser("memory", help="the memory attribution stage")
    m.add_argument("--work", type=Path, required=True)
    m.add_argument("--max-cache-len", type=int, default=DEFAULT_MAX_CACHE_LEN)
    args = ap.parse_args(argv)
    if args.cmd == "serve":
        rest = args.server_args[1:] if args.server_args[:1] == ["--"] else args.server_args
        return serve(args.work, rest, args.max_cache_len)
    if args.cmd == "smoke":
        return smoke(args.work, args.max_cache_len)
    return memory_stage(args.work, args.max_cache_len)


if __name__ == "__main__":
    sys.exit(main())
