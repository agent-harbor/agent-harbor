# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The graph arm's loop (integ_decode.integrated_generate_with_buffer with
GraphDecoder) against the model's own remote loop
(utils.TTSStreamingGenerator.generate_with_buffer at MODEL_REVISION), on
the CPU: the same conditions, the same random seed, the same yields.

What is real and what stands in, and why:
- The remote loop, its generator class, TTSSamplingParams, gen_logits and
  the repetition-penalty processor are the model's own code at the pinned
  revision (utils.py imported as is; the two definitions from
  modeling_minicpmo.py taken from its source by ast, because importing that
  module needs the whole MiniCPM-o stack), sha256-checked against
  prereg.json. Found through VUC_MINICPM_REMOTE_CODE or the spike's copy
  (~/vuc-work.noindex/spike/remote-code); the tests skip without it.
- The TTS model is a stand-in: a 2-layer HF LlamaModel (the class the real
  TTS backbone is) with random weights, a weight-normed head and code
  embedding of the real model's shapes but small, in float64. The real
  weights are 0.3 GB and need the GPU; the loop's logic does not depend on
  them, and float64 keeps the StaticCache's masked attention from rounding
  differently from the DynamicCache's, so token equality is a valid
  expectation here (on the GPU in bf16 it is not: the spike).
- GraphDecoder runs with compile=False: the same step function, eagerly.
  torch.compile and CUDA graphs are what the study measures on the GPU.
Equality holds because the graph arm samples with torch.multinomial's own
algorithm (argmax of probs / Exp(1) noise from the default generator), so
the same seed gives the same draws.
"""

from __future__ import annotations

import ast
import hashlib
import importlib.util
import json
import os
import sys
import types
from pathlib import Path

import pytest

torch = pytest.importorskip("torch")
transformers = pytest.importorskip("transformers")

import integ_decode as idc

HERE = Path(__file__).resolve().parent
PREREG = json.loads((HERE.parent / "prereg.json").read_text())
REMOTE = Path(os.environ.get("VUC_MINICPM_REMOTE_CODE", Path.home() / "vuc-work.noindex/spike/remote-code"))


def _sha(p: Path) -> str:
    return hashlib.sha256(p.read_bytes()).hexdigest()


@pytest.fixture(scope="module")
def remote():
    utils_py, modeling_py = REMOTE / "utils.py", REMOTE / "modeling_minicpmo.py"
    if not (utils_py.is_file() and modeling_py.is_file()):
        pytest.skip(f"the model's remote code is not at {REMOTE}")
    assert _sha(utils_py) == PREREG["model"]["utils_sha256"]
    assert _sha(modeling_py) == PREREG["model"]["modeling_minicpmo_sha256"]
    spec = importlib.util.spec_from_file_location("minicpmo_remote_utils", utils_py)
    utils = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(utils)
    tree = ast.parse(modeling_py.read_text())
    keep = [n for n in tree.body if isinstance(n, (ast.ClassDef, ast.FunctionDef))
            and n.name in ("CustomRepetitionPenaltyLogitsProcessorRepeat", "gen_logits")]
    assert len(keep) == 2
    from transformers.generation.logits_process import (
        TopKLogitsWarper,
        TopPLogitsWarper,
    )

    ns = {"torch": torch, "F": torch.nn.functional, "TopKLogitsWarper": TopKLogitsWarper,
          "TopPLogitsWarper": TopPLogitsWarper}
    exec(compile(ast.Module(body=keep, type_ignores=[]), str(modeling_py), "exec"), ns)  # noqa: S102
    modeling = types.SimpleNamespace(**{k: ns[k] for k in ("CustomRepetitionPenaltyLogitsProcessorRepeat",
                                                            "gen_logits")})
    return utils, modeling


V, HIDDEN = 48, 32


class TinyTTS(torch.nn.Module):
    """The attributes of modeling_minicpmo.MiniCPMTTS that the generator and
    the decoder read, around a tiny LlamaModel (see the module docstring)."""

    def __init__(self, seed: int = 7):
        super().__init__()
        from torch.nn.utils.parametrizations import weight_norm
        from transformers import LlamaConfig, LlamaModel

        g = torch.manual_seed(seed)
        cfg = LlamaConfig(hidden_size=HIDDEN, intermediate_size=64, num_hidden_layers=2, num_attention_heads=4,
                          num_key_value_heads=4, max_position_embeddings=4096, vocab_size=8)
        cfg._attn_implementation = "eager"
        self.model = LlamaModel(cfg)
        self.emb_code = torch.nn.ModuleList([torch.nn.Embedding(V, HIDDEN)])
        self.head_code = torch.nn.ModuleList([weight_norm(torch.nn.Linear(HIDDEN, V, bias=False))])
        self.emb_text = torch.nn.Embedding(10, HIDDEN)
        with torch.no_grad():
            self.head_code[0].parametrizations.weight.original1.mul_(4.0)
        del g
        self.config = types.SimpleNamespace(num_audio_tokens=V, text_eos_token_id=1)
        self.audio_bos_token_id = 2
        self.num_vq, self.num_audio_tokens, self.recomputed_chunks = 1, V, 0
        self.attention_type, self.chunk_window_size, self.token_window_size = "full_attention", 2, 300
        self.double().eval()

    @property
    def device(self):
        return next(self.parameters()).device


def make_gen(utils, modeling, tts):
    params = utils.TTSSamplingParams()
    warpers, processors = modeling.gen_logits(num_code=V, repetition_penalty=params.repetition_penalty,
                                              top_p=params.top_p, top_k=params.top_k)
    return utils.TTSStreamingGenerator(model=tts, temperature=params.temperature,
                                       eos_token=torch.tensor([V - 1], dtype=torch.long), chunk_size=1,
                                       logits_processors=processors, logits_warpers=warpers)


def conditions(seed: int, lengths: list[int]):
    g = torch.Generator().manual_seed(seed)
    out = [(torch.randn((1, n, HIDDEN), generator=g, dtype=torch.float64), False) for n in lengths]
    out[-1] = (out[-1][0], True)
    return out


def run_reply(gen, conds, impl, seed: int):
    """Every chunk of one reply through `impl` (a generate_with_buffer), the
    yields as (token list, flag)."""
    torch.manual_seed(seed)
    yields = []
    with torch.inference_mode():
        for cond, fin in conds:
            for batch, flag in impl(gen, cond, text_finished=fin):
                yields.append((batch.view(-1).tolist(), bool(flag)))
    return yields


def state(gen):
    return {"tokens": torch.cat(gen.all_generated_tokens, dim=1).view(-1).tolist() if gen.all_generated_tokens
            else [], "text_start_pos": gen.text_start_pos, "idx": gen.idx, "buffer": len(gen._token_buffer),
            "chunk_info": [(c["condition_len"], c["audio_token_count"]) for c in gen._chunk_info],
            "total": gen._total_seq_len}


@pytest.mark.parametrize("seed,lengths", [(1, [5, 11, 11, 4]), (2, [9]), (3, [11, 11, 11, 11, 11, 2]),
                                          (4, [0, 3])])
def test_graph_loop_equals_remote_loop(remote, testlog, seed, lengths):
    utils, modeling = remote
    tts = TinyTTS()
    conds = conditions(seed, lengths)
    ref_gen = make_gen(utils, modeling, tts)
    ref = run_reply(ref_gen, conds, utils.TTSStreamingGenerator.generate_with_buffer, seed)
    dec = idc.GraphDecoder(tts, modeling, utils, max_cache_len=1024, compile=False)
    gen = make_gen(utils, modeling, tts)
    got = run_reply(gen, conds, lambda g, c, **k: idc.integrated_generate_with_buffer(g, c, decoder=dec, **k), seed)
    testlog("seed", seed, "yields", len(ref), "tokens", len(state(ref_gen)["tokens"]), "stats", dec.stats)
    assert len(state(ref_gen)["tokens"]) >= 5, "the stand-in model should speak a few tokens"
    assert got == ref
    assert state(gen) == state(ref_gen)
    assert dec.stats["graph_steps"] > 0 and dec.stats["overflows"] == 0


def test_overflow_continues_on_the_eager_path(remote, testlog):
    """A StaticCache too small for the reply: the rest of the reply runs on
    a DynamicCache holding the KV written so far, and still equals the
    remote loop."""
    utils, modeling = remote
    tts = TinyTTS()
    conds = conditions(5, [8, 11, 11, 11])
    ref_gen = make_gen(utils, modeling, tts)
    ref = run_reply(ref_gen, conds, utils.TTSStreamingGenerator.generate_with_buffer, 5)
    total = state(ref_gen)["total"]
    dec = idc.GraphDecoder(tts, modeling, utils, max_cache_len=total // 2, compile=False)
    gen = make_gen(utils, modeling, tts)
    got = run_reply(gen, conds, lambda g, c, **k: idc.integrated_generate_with_buffer(g, c, decoder=dec, **k), 5)
    testlog("positions", total, "capacity", total // 2, "stats", dec.stats)
    assert dec.stats["overflows"] == 1 and dec.stats["eager_steps"] > 0
    assert got == ref and state(gen) == state(ref_gen)


def test_negative_control_other_seed_differs(remote):
    """The equality above is not vacuous: another seed gives other tokens."""
    utils, modeling = remote
    tts = TinyTTS()
    conds = conditions(1, [5, 11, 11, 4])
    a = run_reply(make_gen(utils, modeling, tts), conds, utils.TTSStreamingGenerator.generate_with_buffer, 1)
    dec = idc.GraphDecoder(tts, modeling, utils, max_cache_len=1024, compile=False)
    b = run_reply(make_gen(utils, modeling, tts), conds,
                  lambda g, c, **k: idc.integrated_generate_with_buffer(g, c, decoder=dec, **k), 99)
    assert a != b


def test_rep_penalty_fixed_equals_remote_processor(remote):
    _utils, modeling = remote
    rep = modeling.CustomRepetitionPenaltyLogitsProcessorRepeat(1.05, V, 16)
    g = torch.Generator().manual_seed(1234)
    for n in range(1, 41):
        tokens = torch.randint(0, 12, (n,), generator=g).tolist()
        scores = torch.randn((1, V), generator=g) * 5
        want = rep(torch.tensor([tokens]), scores.clone())
        got = idc.rep_penalty_fixed(1.05, torch.tensor([idc.ring(tokens, 16, V)]), scores.clone())
        assert torch.equal(want, got), n


def test_settings_mismatch_refuses(remote):
    """A generator built with other sampling settings than the compiled
    graph's is refused, not decoded with the wrong ones."""
    utils, modeling = remote
    tts = TinyTTS()
    dec = idc.GraphDecoder(tts, modeling, utils, max_cache_len=64, compile=False)
    gen = make_gen(utils, modeling, tts)
    gen.temperature = torch.tensor([0.5])
    with pytest.raises(RuntimeError, match="sampling settings"), torch.inference_mode():
        list(idc.integrated_generate_with_buffer(gen, conditions(1, [4])[0][0], text_finished=True, decoder=dec))
    assert dec.stats["settings_mismatch"] == 1


def test_barge_in_hook_runs_before_every_step(remote):
    """The talker's forward pre-hook (its barge-in check) is called before
    every forward, prefill and graph step alike, and can stop the reply."""
    utils, modeling = remote
    tts = TinyTTS()
    calls = []

    class Cancelled(Exception):
        pass

    def check(_m, _a):
        calls.append(1)
        if len(calls) > 3:
            raise Cancelled

    tts.model.register_forward_pre_hook(check)
    dec = idc.GraphDecoder(tts, modeling, utils, max_cache_len=256, compile=False)
    gen = make_gen(utils, modeling, tts)
    torch.manual_seed(1)
    with pytest.raises(Cancelled), torch.inference_mode():
        for cond, fin in conditions(1, [5, 11]):
            list(idc.integrated_generate_with_buffer(gen, cond, text_finished=fin, decoder=dec))
    assert len(calls) == 4


def test_generator_interleaving_refused(remote):
    utils, modeling = remote
    tts = TinyTTS()
    dec = idc.GraphDecoder(tts, modeling, utils, max_cache_len=256, compile=False)
    a, b = make_gen(utils, modeling, tts), make_gen(utils, modeling, tts)
    c = conditions(1, [5, 5])
    with torch.inference_mode():
        list(idc.integrated_generate_with_buffer(a, c[0][0], decoder=dec))
        list(idc.integrated_generate_with_buffer(b, c[0][0], decoder=dec))
        with pytest.raises(RuntimeError, match="one at a time"):
            list(idc.integrated_generate_with_buffer(a, c[1][0], text_finished=True, decoder=dec))


# ---- install: the dispatcher, the arm switch and the records ----------------------

class FakeTalker:
    """minicpm.MiniCpmTalker's surface that install() uses (model.tts with
    its one barge-in pre-hook, generate, warmup, settings, profile), around
    TinyTTS and the remote generator class. Its generate() drives the
    remote class's generate_with_buffer by attribute, as streaming_generate
    does, so the dispatcher install() puts there is what runs. A stand-in
    for the 20 GB model: install's logic is what is under test."""

    def __init__(self, utils, modeling):
        self.utils, self.modeling = utils, modeling
        self.model = types.SimpleNamespace(tts=TinyTTS())
        self.model.tts.model.register_forward_pre_hook(lambda _m, _a: None)
        self.profile = None
        self.calls = 0

    def generate(self, cancelled, text_decoding="sample", first_delta_missing=None):
        self.calls += 1
        gen = make_gen(self.utils, self.modeling, self.model.tts)
        with torch.inference_mode():
            for cond, fin in conditions(self.calls, [5, 7]):
                for batch, _flag in gen.generate_with_buffer(cond, text_finished=fin):
                    yield "audio", batch.view(-1).tolist()
        yield "text", f"reply {self.calls}"

    def warmup(self):
        for _ in self.generate(lambda: False):
            pass

    def settings(self):
        return {"tts_chunk": 1}


@pytest.fixture
def fake_remote(remote, monkeypatch):
    """The remote modules where install() looks for them: the model's class
    module (modeling) and its sibling `.utils`."""
    utils, modeling = remote
    pkg_mod = types.ModuleType("vuc_fake_remote.modeling_minicpmo")
    pkg_mod.gen_logits = modeling.gen_logits
    pkg_mod.CustomRepetitionPenaltyLogitsProcessorRepeat = modeling.CustomRepetitionPenaltyLogitsProcessorRepeat
    monkeypatch.setitem(sys.modules, "vuc_fake_remote", types.ModuleType("vuc_fake_remote"))
    monkeypatch.setitem(sys.modules, "vuc_fake_remote.modeling_minicpmo", pkg_mod)
    monkeypatch.setitem(sys.modules, "vuc_fake_remote.utils", utils)
    orig = utils.TTSStreamingGenerator.generate_with_buffer
    yield utils, modeling
    utils.TTSStreamingGenerator.generate_with_buffer = orig


def make_fake_talker(utils, modeling):
    t = FakeTalker(utils, modeling)
    model_cls = type("MiniCPMO", (), {"__module__": "vuc_fake_remote.modeling_minicpmo"})
    m = model_cls()
    m.tts = t.model.tts
    t.model = m
    return t


def test_install_routes_each_reply_to_its_arm(fake_remote, tmp_path, testlog):
    utils, modeling = fake_remote
    talker = make_fake_talker(utils, modeling)
    rec = idc.Recorder(tmp_path / "events.jsonl")
    study = idc.install(talker, work=tmp_path, compile=False, recorder=rec, selfcheck=False)
    (tmp_path / "arm").write_text("eager")
    list(talker.generate(lambda: False, text_decoding="greedy"))
    (tmp_path / "arm").write_text("graph")
    list(talker.generate(lambda: False, first_delta_missing=lambda: 0.0))
    events = [json.loads(x) for x in (tmp_path / "events.jsonl").read_text().splitlines()]
    testlog(json.dumps(events, indent=1, default=str))
    replies = [e for e in events if e["event"] == "reply"]
    assert [(e["phase"], e["arm"]) for e in replies] == [("install", "graph"), ("serve", "eager"), ("serve", "graph")]
    assert replies[1]["generators"] == 0 and replies[1]["graph_steps"] == 0 and "error" not in replies[1]
    assert replies[2]["generators"] == 1 and replies[2]["graph_steps"] > 0
    assert replies[2]["text"] == "reply 3"
    inst = next(e for e in events if e["event"] == "install")
    assert inst["max_cache_len"] == idc.DEFAULT_MAX_CACHE_LEN and inst["compiled"] is False
    assert study.phase == "serve"


def test_install_eager_arm_is_the_remote_loop(fake_remote, tmp_path):
    """The eager arm calls the remote's own generate_with_buffer: the same
    tokens as with no study installed; the graph arm (same seed) too, here,
    in float64."""
    utils, modeling = fake_remote
    plain = make_fake_talker(utils, modeling)
    torch.manual_seed(3)
    want = list(plain.generate(lambda: False))
    talker = make_fake_talker(utils, modeling)
    idc.install(talker, work=tmp_path, compile=False, warmup=False, selfcheck=False)
    for arm in ("eager", "graph"):
        (tmp_path / "arm").write_text(arm)
        talker.calls = 0
        torch.manual_seed(3)
        assert list(talker.generate(lambda: False)) == want, arm


def test_install_refuses_an_unknown_arm(fake_remote, tmp_path):
    utils, modeling = fake_remote
    talker = make_fake_talker(utils, modeling)
    idc.install(talker, work=tmp_path, compile=False, warmup=False, selfcheck=False)
    (tmp_path / "arm").write_text("both")
    with pytest.raises(RuntimeError, match="not one of"):
        list(talker.generate(lambda: False))


def test_install_needs_the_barge_in_hook(fake_remote, tmp_path):
    utils, modeling = fake_remote
    talker = make_fake_talker(utils, modeling)
    talker.model.tts.model._forward_pre_hooks.clear()
    with pytest.raises(RuntimeError, match="pre-hooks"):
        idc.install(talker, work=tmp_path, compile=False, warmup=False, selfcheck=False)


# ---- the graph self-check -------------------------------------------------------

def test_selfcheck_verdict_needs_graph_steps():
    """The negative control: launches counted but no graph step is a failure."""
    assert not idc.selfcheck_verdict(0, 93)["ok"]
    assert not idc.selfcheck_verdict(93, 0)["ok"]
    assert not idc.selfcheck_verdict(93, 46)["ok"]
    assert idc.selfcheck_verdict(93, 93)["ok"]


def test_install_selfcheck_reads_the_reply_counters(fake_remote, tmp_path):
    """The self-check's graph steps are the self-check reply's own, as its
    record has them. The first GPU attempt (2026-11-27 14:18Z) read the
    decoder after the reply wrapper had zeroed it: 0 steps against 93
    launches, and install raised although the graph ran. The launch count
    stands in for torch.profiler's (no CUDA graph on the CPU)."""
    utils, modeling = fake_remote
    talker = make_fake_talker(utils, modeling)
    rec = idc.Recorder(tmp_path / "events.jsonl")
    study = idc.install(talker, work=tmp_path, compile=False, recorder=rec,
                        count_launches=lambda run: (run(), 10_000)[1])
    check = study.install_record["selfcheck"]
    events = [json.loads(x) for x in (tmp_path / "events.jsonl").read_text().splitlines()]
    replies = [e for e in events if e["event"] == "reply"]
    assert check["ok"], check
    assert check["graph_steps"] == replies[-1]["graph_steps"] > 0


def test_install_raises_when_no_graph_replays(fake_remote, tmp_path):
    utils, modeling = fake_remote
    talker = make_fake_talker(utils, modeling)
    with pytest.raises(RuntimeError, match="self-check failed"):
        idc.install(talker, work=tmp_path, compile=False, count_launches=lambda run: (run(), 0)[1])
