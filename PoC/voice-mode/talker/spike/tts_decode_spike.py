#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The MiniCPM-o speech-decoder (TTS) serving spike: how fast the TTS decode
step runs eager (variant 0), under torch.compile "default" (1), and with a
StaticCache and torch.compile "reduce-overhead", i.e. CUDA graphs (2). The
variants, the prompts, the metrics and the pass bar are pre-registered in
prereg.json; spike_analysis.py scores a run and check_spike_results.py
checks the export.

Runs inside the talker's image on gpu-server-002 GPU 0, with the talker
stopped (the driver stops it and holds the gpu2 lock; this script takes no
lock), the Hugging Face cache mounted at /hf and this directory at
/spike/code:

    docker run --rm --name vuc-spike --device nvidia.com/gpu=0 \\
      -v $HOME/voice-poc/hf:/hf -v $HOME/vuc-spike:/spike \\
      -e SPIKE_HOST=gpu-server-002 -e SPIKE_OWNER="$(id -u):$(id -g)" \\
      --entrypoint python voice-talker:latest \\
      /spike/code/tts_decode_spike.py all --work /spike/work

`all` runs each stage of prereg.json "runs.order" as its own process, one
after the other, and merges their records into <work>/spike-raw.json:
- `capture`: loads the model the way the talker does (minicpm.MiniCpmTalker,
  its warm-up included), runs first_audio.py's conversation (the "Hello!"
  warm-up, then the 20 prompts) with greedy text, and records every
  condition the remote code hands TTSStreamingGenerator.generate_with_buffer
  (the projected LLM hidden states plus text embeddings of each 10-token text
  chunk), and the speech tokens that loop chooses itself with its
  torch.multinomial draw replaced by the arg-max (the greedy reference).
  The conditions go to <work>/conditions.pt.
- `v0`, `v1_cold`, `v2_cold`, `v1_warm`, `v2_warm`: each loads the model the
  same way, replays the 20 replies' conditions through its variant's TTS
  decoder (one untimed warm-up replay of prompt 0 first: the compile time;
  then the 20 timed replays; then one profiled replay of prompt 0), and
  records the step times, the tokens, gpu-server-002's load1, the peak GPU
  memory and the kernel launches. The *_cold runs start from an empty
  inductor/triton cache (<work>/compile-cache, deleted by `all`), the
  *_warm ones reuse what the cold ones wrote.

What the replay reproduces, read from the remote code at the pinned revision
(utils.py TTSStreamingGenerator.generate_with_buffer, for the TTS config's
attention_type "full_attention" and num_vq 1; modeling_minicpmo.py
streaming_generate builds the generator with TTSSamplingParams' defaults
through gen_logits): per text chunk, the condition plus the text-EOS
embedding (last chunk) plus the audio-BOS embedding is prefilled at
positions text_start_pos.., then one token per step is fed back through
emb_code[0] at the next position until the audio EOS (num_audio_tokens - 1)
or 500 forwards; each choice is head_code[0] (weight-normed) on the last
hidden state, / temperature, the repetition penalty over the last 16
generated tokens of the reply, top-p, top-k, softmax, and (here) the
arg-max. The KV cache lives for one reply. Variant 0 runs those operations
eagerly in the same order as the remote loop; its tokens must equal the
capture's (prereg.json "validity").

Nothing is played and no audio is written: token2wav runs inside the
capture's generate() (the talker's own path) and its waveforms are dropped.
Nothing here is integrated into minicpm.py (a later, separately approved
step). The talker's forward pre-hook on the TTS backbone (its barge-in
check) is removed in the variant runs, the same way in all three, so that
torch.compile does not trace it.
"""

# cspell:ignore loadavg inductor cudagraph cudagraphs multinomial parametrize

from __future__ import annotations

import argparse
import gc
import hashlib
import importlib
import inspect
import json
import os
import shutil
import subprocess
import sys
import time
import traceback
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import spike_analysis as sa  # noqa: E402

# generate_with_buffer's max_new_token default: forwards per text chunk.
MAX_NEW_TOKEN = 500
# Variant 2's StaticCache length: the TTS config's max_position_embeddings
# (a reply's TTS positions never exceed it in the remote code either, since
# its RoPE table is that long); about 0.25 GB of bf16 KV for 20 layers.
STATIC_CACHE_LEN = 4096
# Decode steps of prompt 0's first chunk under torch.profiler.
PROFILE_STEPS = 16
# CPU-side calls that launch GPU work (the profiler's cuda_runtime/driver events).
LAUNCH_CALLS = ("cudaLaunchKernel", "cudaLaunchKernelExC", "cuLaunchKernel", "cuLaunchKernelEx", "cudaGraphLaunch")
VARIANT_OF = {"v0": "0", "v1_cold": "1", "v1_warm": "1", "v2_cold": "2", "v2_warm": "2"}


def file_sha256(path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def load1() -> float | None:
    """The host's 1-minute load (a container reads the host's /proc/loadavg)."""
    try:
        with open("/proc/loadavg") as f:
            return float(f.read().split()[0])
    except (OSError, ValueError, IndexError):
        return None


def talker_dir() -> Path:
    """Where minicpm.py (the talker's loading code) is: beside this
    directory in a checkout, or /app in the talker's image."""
    for cand in (HERE.parent, Path("/app")):
        if (cand / "minicpm.py").is_file():
            return cand
    raise RuntimeError("cannot find minicpm.py beside the spike directory or in /app")


# ---- everything below needs torch and the talker's image -------------------

def _torch():
    import torch  # noqa: PLC0415  (not needed by `all`, which only spawns)

    return torch


def load_talker():
    """The model exactly as the talker loads it (minicpm.MiniCpmTalker: bf16,
    sdpa, init_tts, the token2wav prompt cache, its warm-up reply), plus the
    remote modules and what was loaded."""
    torch = _torch()
    import transformers  # noqa: PLC0415

    tdir = talker_dir()
    sys.path.insert(0, str(tdir))
    import minicpm  # noqa: PLC0415

    talker = minicpm.MiniCpmTalker()
    model = talker.model
    modeling = sys.modules[type(model).__module__]
    utils = importlib.import_module(type(model).__module__.rsplit(".", 1)[0] + ".utils")
    tts = model.tts
    if tts.num_vq != 1 or tts.attention_type != "full_attention":
        raise RuntimeError(f"TTS num_vq {tts.num_vq}, attention {tts.attention_type}: not what the replay reproduces")
    info = {
        "minicpm_py": str(tdir / "minicpm.py"), "minicpm_py_sha256": file_sha256(tdir / "minicpm.py"),
        "modeling_sha256": file_sha256(inspect.getsourcefile(modeling)),
        "utils_sha256": file_sha256(inspect.getsourcefile(utils)),
        "torch": torch.__version__, "transformers": transformers.__version__,
        "cuda": torch.version.cuda, "gpu": torch.cuda.get_device_name(0),
        "tts_attn_implementation": tts.model.config._attn_implementation,
        "tts_dtype": str(next(tts.parameters()).dtype), "talker_settings": talker.settings(),
    }
    return talker, modeling, utils, info


def capture(work: Path, prereg: dict, prereg_sha: str) -> dict:
    """Stage `capture` (see the module docstring)."""
    torch = _torch()
    talker, _modeling, utils, info = load_talker()
    conv = prereg["conversation"]
    state = {"active": False, "draws": 0}
    recs: list[dict] = []
    orig_multinomial = torch.multinomial
    orig_gwb = utils.TTSStreamingGenerator.generate_with_buffer

    def greedy_multinomial(probs, num_samples, *a, **k):
        # Only the TTS loop's draw (while one of its steps runs) becomes the
        # arg-max; any other caller keeps the real sampler.
        if not state["active"]:
            return orig_multinomial(probs, num_samples, *a, **k)
        state["draws"] += 1
        return probs.argmax(dim=-1, keepdim=True)

    def recording_gwb(self, condition, text_finished=False, max_new_token=500):
        if max_new_token != MAX_NEW_TOKEN:
            raise RuntimeError(f"generate_with_buffer called with max_new_token={max_new_token}")
        rec = getattr(self, "_spike_rec", None)
        if rec is None:
            rec = self._spike_rec = {"gen": self, "conditions": []}
            recs.append(rec)
        rec["conditions"].append((condition.detach().to("cpu").clone(), bool(text_finished)))
        g = orig_gwb(self, condition, text_finished=text_finished, max_new_token=max_new_token)
        while True:
            state["active"] = True
            try:
                v = next(g)
            except StopIteration:
                return
            finally:
                state["active"] = False
            yield v

    torch.multinomial = greedy_multinomial
    utils.TTSStreamingGenerator.generate_with_buffer = recording_gwb
    replies = []
    try:
        talker.reset(conv["instructions"])
        for index, prompt in [(-1, conv["warm_up"])] + list(enumerate(conv["prompts"])):
            talker.add_text("user", prompt)
            n0 = len(recs)
            t0 = time.monotonic()
            text = ""
            for kind, value in talker.generate(lambda: False, text_decoding="greedy"):
                if kind == "text":
                    text += value
            wall = time.monotonic() - t0
            new = recs[n0:]
            if len(new) != 1:
                raise RuntimeError(f"reply {index}: {len(new)} TTS generators, expected 1")
            gen = new[0].pop("gen")
            tokens = torch.cat(gen.all_generated_tokens, dim=1).view(-1).tolist() if gen.all_generated_tokens else []
            replies.append({"index": index, "prompt": prompt, "text": text, "tokens": tokens,
                            "conditions": new[0]["conditions"], "reply_wall_s": round(wall, 4)})
            print(f"capture [{index:02d}] {len(tokens)} tokens, {len(new[0]['conditions'])} chunks, "
                  f"{wall:.2f}s :: {text[:60]!r}", flush=True)
    finally:
        torch.multinomial = orig_multinomial
        utils.TTSStreamingGenerator.generate_with_buffer = orig_gwb
    timed = [r for r in replies if r["index"] >= 0]
    path = work / "conditions.pt"
    # The conditions were cloned inside generate()'s inference mode; a clone
    # out here is an ordinary tensor, which torch.save and torch.load
    # (weights_only) handle like any other.
    torch.save({"prereg_sha256": prereg_sha, "prompts": conv["prompts"],
                "replies": [{"index": r["index"], "prompt": r["prompt"],
                             "conditions": [(c.clone(), f) for c, f in r["conditions"]]} for r in timed]},
               path)

    def meta(r):
        return {k: r[k] for k in ("index", "prompt", "text", "tokens", "reply_wall_s")} | {
            "chunks": len(r["conditions"]), "condition_lengths": [int(c.shape[1]) for c, _ in r["conditions"]]}

    return {"stage": "capture", **info, "prompts": conv["prompts"], "conditions_sha256": file_sha256(path),
            "greedy_draws": state["draws"], "warm_up": meta(replies[0]), "replies": [meta(r) for r in timed]}


def rep_penalty_fixed(penalty: float, hist, scores):
    """CustomRepetitionPenaltyLogitsProcessorRepeat (modeling_minicpmo.py) on
    a fixed-size history: `hist` [1, past_window] holds the last generated
    tokens in ring order, with scores.size(1) (one past the last code) in
    the slots not filled yet. The counts, and so every operation after
    them, are the remote processor's: it counts the last past_window tokens
    of torch.cat(all generated tokens) with one_hot(., num_codes).sum(1)."""
    torch = _torch()
    import torch.nn.functional as F  # noqa: PLC0415, N812

    v = scores.size(1)
    freq = F.one_hot(hist, v + 1).sum(1)[:, :v]
    alpha = torch.pow(penalty, freq)
    scores = scores.contiguous()
    inp = scores.multiply(alpha)
    oth = scores.divide(alpha)
    return torch.where(scores < 0, inp, oth)


def ring(tokens: list[int], window: int, empty: int) -> list[int]:
    """The last `window` tokens in ring order (token i in slot i % window)."""
    h = [empty] * window
    for i in range(max(0, len(tokens) - window), len(tokens)):
        h[i % window] = tokens[i]
    return h


class Common:
    """What every variant shares, built the way streaming_generate builds it."""

    capacity: int | None = None

    def __init__(self, model, modeling, utils):
        torch = _torch()
        tts = model.tts
        self.tts, self.dev = tts, tts.device
        params = utils.TTSSamplingParams()
        warpers, processors = modeling.gen_logits(num_code=tts.config.num_audio_tokens,
                                                  repetition_penalty=params.repetition_penalty,
                                                  top_p=params.top_p, top_k=params.top_k)
        eos = torch.tensor([tts.config.num_audio_tokens - 1], dtype=torch.long, device=self.dev)
        gen = utils.TTSStreamingGenerator(model=tts, temperature=params.temperature, eos_token=eos, chunk_size=1,
                                          logits_processors=processors, logits_warpers=warpers)
        self.processors, self.warpers = processors, warpers
        reps = [p for p in processors if type(p).__name__ == "CustomRepetitionPenaltyLogitsProcessorRepeat"]
        if len(processors) != 1 or len(reps) != 1:
            raise RuntimeError(f"expected one repetition-penalty processor, got {processors}")
        self.rep = reps[0]
        self.temperature, self.eos, self.eos_id = gen.temperature, gen.eos_token, int(eos.item())
        self.audio_bos_embeds, self.text_eos_embed = gen.audio_bos_embeds.detach(), gen.text_eos_embed.detach()
        self.emb_code0, self.head0 = tts.emb_code[0], tts.head_code[0]
        self.num_code = tts.config.num_audio_tokens

    def choose_eager(self, hidden, ids):
        """generate_with_buffer's token choice, greedy: the head under
        parametrize.cached(), the last position, / temperature, the
        processors and warpers on the reply's tokens so far (`ids`, [1, T],
        None before the reply's first token), softmax, arg-max; and its
        .eq(eos).any() sync."""
        import torch.nn.functional as F  # noqa: PLC0415, N812
        import torch.nn.utils.parametrize as P  # noqa: PLC0415, N812

        with P.cached():
            x = self.head0(hidden)
        logits = x[:, -1].float()
        logits = logits / self.temperature
        if ids is not None:
            for p in self.processors:
                logits = p(ids, logits)
            for w in self.warpers:
                logits = w(ids, logits)
        nxt = F.softmax(logits, dim=-1).argmax(dim=-1, keepdim=True)
        return nxt, bool(nxt.eq(self.eos).any())


class EagerReplayer(Common):
    """Variants 0 and 1: the remote loop's operations, with `forward` the TTS
    LlamaModel itself (0) or torch.compile of it (1). Tokens are [1, 1]
    device tensors, concatenated for the processors at every step as the
    remote loop does."""

    def __init__(self, model, modeling, utils, forward):
        super().__init__(model, modeling, utils)
        self.forward = forward
        self.cache = None

    def begin(self):
        self.cache = None

    def _ids(self, tokens):
        return _torch().cat(tokens, dim=1) if tokens else None

    def prefill(self, cond, start, tokens):
        torch = _torch()
        n = cond.shape[1]
        pos = torch.arange(start, start + n, dtype=torch.long, device=self.dev).unsqueeze(0)
        out = self.forward(position_ids=pos, past_key_values=self.cache, inputs_embeds=cond, use_cache=True)
        self.cache = out.past_key_values
        return self.choose_eager(out.last_hidden_state, self._ids(tokens))

    def decode(self, last, pos, tokens):
        torch = _torch()
        emb = self.emb_code0(last)
        pos_ids = torch.tensor([pos], dtype=torch.long, device=self.dev).unsqueeze(0)
        out = self.forward(position_ids=pos_ids, past_key_values=self.cache, inputs_embeds=emb, use_cache=True)
        self.cache = out.past_key_values
        return self.choose_eager(out.last_hidden_state, self._ids(tokens))

    def ints(self, tokens):
        return _torch().cat(tokens, dim=1).view(-1).tolist() if tokens else []


class GraphReplayer(Common):
    """Variant 2: a StaticCache, an eager prefill into it, and the whole
    decode step under torch.compile(mode="reduce-overhead"). The step reads
    and advances four static device buffers (the input token, its position,
    the 16-token history ring and its count), so a decode step is one graph
    replay plus the one .item() that tells the host the token. Tokens are
    host ints. After each eager prefill the buffers are rewritten from the
    host's token list (the graph also advanced them on the EOS step, whose
    token the remote loop never keeps)."""

    def __init__(self, model, modeling, utils):
        super().__init__(model, modeling, utils)
        torch = _torch()
        import torch.nn.functional as F  # noqa: PLC0415, N812
        import torch.nn.utils.parametrize as P  # noqa: PLC0415, N812
        from transformers.cache_utils import StaticCache  # noqa: PLC0415

        backbone = self.tts.model
        dtype = next(backbone.parameters()).dtype
        self.capacity = STATIC_CACHE_LEN
        self.cache = StaticCache(config=backbone.config, max_batch_size=1, max_cache_len=STATIC_CACHE_LEN,
                                 device=self.dev, dtype=dtype)
        with P.cached():
            weight = self.head0.weight.detach().clone()
        self.window = int(self.rep.past_window)
        self.tok = torch.zeros((1, 1), dtype=torch.long, device=self.dev)
        self.pos = torch.zeros((1,), dtype=torch.long, device=self.dev)
        self.hist = torch.full((1, self.window), self.num_code, dtype=torch.long, device=self.dev)
        self.cnt = torch.zeros((1,), dtype=torch.long, device=self.dev)
        for t in (weight, self.tok, self.pos, self.hist, self.cnt):
            torch._dynamo.mark_static_address(t)
        cache, emb, temperature, warpers = self.cache, self.emb_code0, self.temperature, self.warpers
        penalty, window = float(self.rep.penalty), self.window

        def step(tok, pos, hist, cnt):
            h = backbone(position_ids=pos.view(1, 1), cache_position=pos, past_key_values=cache,
                         inputs_embeds=emb(tok), use_cache=True).last_hidden_state
            logits = F.linear(h, weight)[:, -1].float() / temperature
            logits = rep_penalty_fixed(penalty, hist, logits)
            for w in warpers:
                logits = w(hist, logits)
            nxt = F.softmax(logits, dim=-1).argmax(dim=-1, keepdim=True)
            tok.copy_(nxt)
            pos.add_(1)
            hist.index_copy_(1, cnt % window, nxt)
            cnt.add_(1)
            return nxt

        self.step = torch.compile(step, mode="reduce-overhead", dynamic=False)
        self._stale = True

    def begin(self):
        self.cache.reset()
        self._stale = True

    def prefill(self, cond, start, tokens):
        torch = _torch()
        n = cond.shape[1]
        cp = torch.arange(start, start + n, dtype=torch.long, device=self.dev)
        out = self.tts.model(position_ids=cp.unsqueeze(0), cache_position=cp, past_key_values=self.cache,
                             inputs_embeds=cond, use_cache=True)
        ids = torch.tensor([tokens], dtype=torch.long, device=self.dev) if tokens else None
        nxt, eos = self.choose_eager(out.last_hidden_state, ids)
        self._stale = True
        return int(nxt.item()), eos

    def decode(self, last, pos, tokens):
        torch = _torch()
        if self._stale:
            self.tok.fill_(last)
            self.pos.fill_(pos)
            self.hist.copy_(torch.tensor([ring(tokens, self.window, self.num_code)], dtype=torch.long,
                                         device=self.dev))
            self.cnt.fill_(len(tokens))
            self._stale = False
        torch.compiler.cudagraph_mark_step_begin()
        val = int(self.step(self.tok, self.pos, self.hist, self.cnt).item())
        return val, val == self.eos_id

    def ints(self, tokens):
        return list(tokens)


def rep_selfcheck(rp: Common, cases: int = 40) -> dict:
    """rep_penalty_fixed against the remote processor on random logits and
    token histories of 1..cases tokens (drawn from a few codes so that
    repeats occur): every result must be torch.equal."""
    torch = _torch()
    g = torch.Generator(device="cpu").manual_seed(1234)
    bad = []
    for n in range(1, cases + 1):
        tokens = torch.randint(0, 40, (n,), generator=g).tolist()
        scores = (torch.randn((1, rp.num_code), generator=g) * 5).to(rp.dev)
        want = rp.rep(torch.tensor([tokens], device=rp.dev), scores.clone())
        hist = torch.tensor([ring(tokens, int(rp.rep.past_window), rp.num_code)], device=rp.dev)
        got = rep_penalty_fixed(float(rp.rep.penalty), hist, scores.clone())
        if not torch.equal(want, got):
            bad.append(n)
    return {"rep_penalty_equal": not bad, "cases": cases, "unequal_lengths": bad}


def count_events(prof, steps: int) -> dict:
    """GPU kernels and CPU launch calls in a profile of `steps` decode steps."""
    from torch.autograd import DeviceType  # noqa: PLC0415

    kernels = memcpy = memset = 0
    calls: dict[str, int] = {}
    for e in prof.events():
        if e.device_type == DeviceType.CUDA:
            if e.name.startswith("Memcpy"):
                memcpy += 1
            elif e.name.startswith("Memset"):
                memset += 1
            else:
                kernels += 1
        elif e.name in LAUNCH_CALLS or e.name in ("cudaMemcpyAsync", "cudaStreamSynchronize"):
            calls[e.name] = calls.get(e.name, 0) + 1
    return {"decode_steps": steps, "cuda_kernels": kernels, "memcpy": memcpy, "memset": memset,
            "launch_calls": sum(n for k, n in calls.items() if k in LAUNCH_CALLS),
            "graph_launches": calls.get("cudaGraphLaunch", 0), "calls": calls}


def replay(rp, conds, profile_steps: int = 0) -> dict:
    """One reply's TTS decode from its recorded conditions (the remote loop's
    structure; see the module docstring), each step timed between two
    torch.cuda.synchronize calls. With `profile_steps`, up to that many
    decode steps of the first chunk run under torch.profiler instead."""
    torch = _torch()
    rp.begin()
    tokens: list = []
    prefill_ms, decode_ms = [], []
    start, overflow, profile = 0, False, None
    prof, prof_n = None, 0

    def stop_profile():
        nonlocal prof, profile
        torch.cuda.synchronize()
        prof.__exit__(None, None, None)
        try:
            profile = count_events(prof, prof_n)
        except Exception as e:  # noqa: BLE001 - a profiler failure must not lose the run
            profile = {"decode_steps": prof_n, "error": f"{type(e).__name__}: {e}"}
        prof = None

    for chunk_idx, (cond, finished) in enumerate(conds):
        torch.cuda.synchronize()
        t0 = time.perf_counter()
        c = torch.cat([cond, rp.text_eos_embed], dim=1) if finished else cond
        c = torch.cat([c, rp.audio_bos_embeds], dim=1)
        n = c.shape[1]
        if rp.capacity is not None and start + n > rp.capacity:
            overflow = True
            break
        nxt, eos = rp.prefill(c, start, tokens)
        torch.cuda.synchronize()
        prefill_ms.append(round((time.perf_counter() - t0) * 1000, 4))
        n_new, t = 0, 0
        while not eos:
            tokens.append(nxt)
            n_new += 1
            t += 1
            if t >= MAX_NEW_TOKEN:
                break
            pos = start + n + t - 1
            if rp.capacity is not None and pos >= rp.capacity:
                overflow = True
                break
            if profile_steps and chunk_idx == 0 and prof is None and profile is None:
                prof = torch.profiler.profile(activities=[torch.profiler.ProfilerActivity.CPU,
                                                          torch.profiler.ProfilerActivity.CUDA])
                prof.__enter__()
            torch.cuda.synchronize()
            t0 = time.perf_counter()
            nxt, eos = rp.decode(nxt, pos, tokens)
            torch.cuda.synchronize()
            decode_ms.append(round((time.perf_counter() - t0) * 1000, 4))
            if prof is not None:
                prof_n += 1
                if prof_n >= profile_steps:
                    stop_profile()
        if prof is not None:
            stop_profile()
        start += n + n_new
        if overflow:
            break
    return {"tokens": rp.ints(tokens), "prefill_ms": prefill_ms, "decode_ms": decode_ms, "overflow": overflow,
            "chunks": len(conds), "profile": profile}


def dynamo_counters() -> dict:
    try:
        from torch._dynamo.utils import counters  # noqa: PLC0415

        return {k: {str(kk)[:160]: vv for kk, vv in v.items()} for k, v in counters.items() if v}
    except Exception as e:  # noqa: BLE001
        return {"error": str(e)}


def run_variant(stage: str, work: Path, prereg: dict, prereg_sha: str) -> dict:
    """Stage v0 / v1_* / v2_* (see the module docstring)."""
    torch = _torch()
    variant = VARIANT_OF[stage]
    talker, modeling, utils, info = load_talker()
    model = talker.model
    hooks = model.tts.model._forward_pre_hooks
    if len(hooks) != 1:
        raise RuntimeError(f"the TTS backbone has {len(hooks)} forward pre-hooks; minicpm.py registers one")
    hooks.clear()
    path = work / "conditions.pt"
    data = torch.load(path, map_location="cpu")
    if data.get("prereg_sha256") != prereg_sha or data.get("prompts") != prereg["conversation"]["prompts"]:
        raise RuntimeError("conditions.pt was captured for another pre-registration")
    replies = sorted(data["replies"], key=lambda r: r["index"])
    conds = [[(c.to(model.tts.device), f) for c, f in r["conditions"]] for r in replies]
    with torch.no_grad():
        if variant == "0":
            rp = EagerReplayer(model, modeling, utils, model.tts.model)
        elif variant == "1":
            rp = EagerReplayer(model, modeling, utils, torch.compile(model.tts.model, mode="default", dynamic=True))
        else:
            rp = GraphReplayer(model, modeling, utils)
        selfcheck = rep_selfcheck(rp)
        torch.cuda.synchronize()
        gc.collect()
        torch.cuda.empty_cache()
        torch.cuda.reset_peak_memory_stats()
        baseline = {"allocated": torch.cuda.memory_allocated(), "reserved": torch.cuda.memory_reserved()}
        t0 = time.monotonic()
        warm = replay(rp, conds[0])
        torch.cuda.synchronize()
        warmup = {"wall_s": round(time.monotonic() - t0, 3), "tokens": warm["tokens"]}
        print(f"{stage}: warm-up replay {warmup['wall_s']:.1f}s", flush=True)
        out = []
        for r, c in zip(replies, conds):
            before = load1()
            x = replay(rp, c)
            after = load1()
            x.pop("profile")
            out.append({"index": r["index"], "prompt": r["prompt"], **x, "load1_before": before, "load1_after": after})
            steps = x["prefill_ms"] + x["decode_ms"]
            print(f"{stage} [{r['index']:02d}] {len(x['tokens'])} tokens, median "
                  f"{sorted(steps)[len(steps) // 2] if steps else float('nan'):.2f} ms/step, load1 {before}",
                  flush=True)
        torch.cuda.synchronize()
        memory = {"peak_allocated": torch.cuda.max_memory_allocated(),
                  "peak_reserved": torch.cuda.max_memory_reserved(), "baseline_allocated": baseline["allocated"],
                  "baseline_reserved": baseline["reserved"], "free_total": list(torch.cuda.mem_get_info())}
        profiled = replay(rp, conds[0], profile_steps=PROFILE_STEPS)
    return {"stage": stage, "variant": variant, **info, "prompts": data["prompts"],
            "conditions_sha256": file_sha256(path), "selfcheck": selfcheck, "warmup": warmup, "replies": out,
            "memory": memory, "profile": profiled["profile"], "profile_tokens_equal": profiled["tokens"] ==
            out[0]["tokens"], "dynamo_counters": dynamo_counters(),
            "compile_cache": {k: os.environ.get(k) for k in ("TORCHINDUCTOR_CACHE_DIR", "TRITON_CACHE_DIR")}}


def run_stage(stage: str, work: Path) -> int:
    """One stage in this process; writes <work>/<stage>.json either way."""
    prereg, prereg_sha = sa.load_prereg()
    t0 = time.strftime("%Y-%m-%dT%H:%M:%S%z")
    try:
        rec = capture(work, prereg, prereg_sha) if stage == "capture" else run_variant(stage, work, prereg, prereg_sha)
        rc = 0
    except Exception as e:  # noqa: BLE001 - recorded, and the stage exits non-zero
        traceback.print_exc()
        rec, rc = {"stage": stage, "error": f"{type(e).__name__}: {e}"}, 1
    rec.update(started=t0, finished=time.strftime("%Y-%m-%dT%H:%M:%S%z"))
    (work / f"{stage}.json").write_text(json.dumps(rec, indent=1, default=str) + "\n")
    return rc


def give_back(work: Path, owner: str | None) -> None:
    """chown -R <work> to `owner` ("uid:gid"): the container runs as root,
    like the talker (whose remote-code module cache under /hf it shares), so
    what it writes would otherwise stay root's on the host."""
    if not owner:
        return
    uid, gid = (int(x) for x in owner.split(":"))
    for p in [work, *work.rglob("*")]:
        try:
            os.chown(p, uid, gid, follow_symlinks=False)
        except OSError as e:
            print(f"cannot chown {p}: {e}", file=sys.stderr)


def run_all(work: Path) -> int:
    """Every stage of prereg.json "runs.order", each its own process, then
    <work>/spike-raw.json. Deletes <work>/compile-cache first (this spike's
    own inductor/triton cache) so that the *_cold runs are cold."""
    prereg, prereg_sha = sa.load_prereg()
    order = prereg["runs"]["order"]
    if tuple(order) != sa.STAGES:
        raise SystemExit(f"prereg.json runs.order {order} is not {sa.STAGES}")
    work.mkdir(parents=True, exist_ok=True)
    cache = work / "compile-cache"
    shutil.rmtree(cache, ignore_errors=True)
    env = dict(os.environ, TORCHINDUCTOR_CACHE_DIR=str(cache / "inductor"), TRITON_CACHE_DIR=str(cache / "triton"),
               PYTHONUNBUFFERED="1")
    started = time.strftime("%Y-%m-%dT%H:%M:%S%z")
    runs, rcs = {}, {}
    for stage in order:
        (work / f"{stage}.json").unlink(missing_ok=True)
        with open(work / f"{stage}.log", "w") as log:
            rcs[stage] = subprocess.run([sys.executable, str(Path(__file__).resolve()), "stage", stage, "--work",
                                         str(work)], env=env, stdout=log, stderr=subprocess.STDOUT).returncode
        try:
            runs[stage] = json.loads((work / f"{stage}.json").read_text())
        except (OSError, ValueError) as e:
            runs[stage] = {"stage": stage, "error": f"no record (exit {rcs[stage]}): {e}"}
        print(f"{stage}: exit {rcs[stage]}{' ' + runs[stage]['error'] if runs[stage].get('error') else ''}",
              flush=True)
        if stage == "capture" and rcs[stage]:
            break
    raw = {"schema": sa.RAW_SCHEMA, "prereg_sha256": prereg_sha, "host": os.environ.get("SPIKE_HOST"),
           "started": started, "finished": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "exit_codes": rcs, "runs": runs}
    (work / "spike-raw.json").write_text(json.dumps(raw, indent=1, default=str) + "\n")
    give_back(work, os.environ.get("SPIKE_OWNER"))
    return 0 if all(rc == 0 for rc in rcs.values()) and len(rcs) == len(order) else 1


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    a = sub.add_parser("all", help="every stage, then <work>/spike-raw.json")
    a.add_argument("--work", type=Path, required=True)
    s = sub.add_parser("stage", help="one stage in this process")
    s.add_argument("stage", choices=sa.STAGES)
    s.add_argument("--work", type=Path, required=True)
    args = ap.parse_args(argv)
    if args.cmd == "all":
        return run_all(args.work)
    return run_stage(args.stage, args.work)


if __name__ == "__main__":
    sys.exit(main())
