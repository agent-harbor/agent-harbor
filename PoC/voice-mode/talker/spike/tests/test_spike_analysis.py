# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""spike_analysis.py: the TTS decode spike's figures and its pre-registered
verdict, on synthetic raw records (synthetic.py says why they are synthetic).

A record that meets the bar passes; each negative control moves one figure
just past its limit, or breaks one validity condition, and must turn the
verdict to "fail" or "invalid". prereg.json is also checked against the
conversation it claims to copy (latency/first_audio.py), read with `ast` so
that the bench's imports are not needed.
"""

import ast
from pathlib import Path

import pytest
import spike_analysis as sa
import synthetic as syn
import tts_decode_spike as spike

FIRST_AUDIO = Path(__file__).resolve().parents[3] / "latency" / "first_audio.py"


def first_audio_constants() -> dict:
    tree = ast.parse(FIRST_AUDIO.read_text())
    out = {}
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            if node.targets[0].id in ("PROMPTS", "INSTRUCTIONS"):
                out[node.targets[0].id] = ast.literal_eval(node.value)
    return out


def test_prereg_copies_first_audio_conversation(testlog):
    c = first_audio_constants()
    conv = syn.PREREG["conversation"]
    testlog("first_audio prompts", len(c["PROMPTS"]))
    assert conv["prompts"] == [c["PROMPTS"][i % len(c["PROMPTS"])] for i in range(20)]
    assert conv["instructions"] == c["INSTRUCTIONS"]
    assert conv["warm_up"] == "Hello!"


def test_prereg_bar_is_the_approved_one(testlog):
    bar = syn.PREREG["bar"]
    testlog(bar)
    assert bar == {"variant": "2", "median_step_ms_max": 3.0, "p90_step_ms_max": 5.0, "p90_load1_min": 30,
                   "greedy_equal_prompts_min": 20, "extra_peak_bytes_max": 500_000_000, "warm_compile_s_max": 120.0}
    assert syn.PREREG["fallback"] == {"variant": "1", "median_step_ms_max": 6.0}
    assert tuple(syn.PREREG["runs"]["order"]) == sa.STAGES
    assert set(spike.VARIANT_OF) == set(sa.VARIANT_STAGES)


def test_quantiles_are_nearest_rank(testlog):
    s = sa.stats(list(range(1, 11)))
    testlog(s)
    assert (s["median"], s["p10"], s["p90"], s["n"]) == (5.5, 2, 9, 10)
    assert sa.stats([]) is None
    with pytest.raises(ValueError):
        sa.quantile([], 0.5)


def test_ring_keeps_the_last_window_in_slot_order(testlog):
    assert spike.ring([5, 6], 4, 99) == [5, 6, 99, 99]
    r = spike.ring(list(range(10)), 4, 99)
    testlog(r)
    assert r == [8, 9, 6, 7] and sorted(r) == [6, 7, 8, 9]


def test_good_record_passes(testlog):
    v = syn.judge(syn.good_raw())
    testlog(v)
    assert v["verdict"] == "pass", v
    assert v["load_reached"] and v["p90_judged_on"] == "loaded replies"
    assert v["criteria"]["greedy_equal_prompts"]["value"] == 20
    assert v["fallback"]["reached"]


def _set_steps(stage, ms, only=None, prefill=None):
    def fn(runs):
        for r in runs[stage]["replies"]:
            if only is None or r["index"] in only:
                r["decode_ms"] = [ms] * len(r["decode_ms"])
                if prefill is not None:
                    r["prefill_ms"] = [prefill] * len(r["prefill_ms"])
    return fn


def _tail(stage, ms, share):
    """Replace the last `share` of every reply's decode steps with `ms`."""
    def fn(runs):
        for r in runs[stage]["replies"]:
            n = len(r["decode_ms"])
            k = int(n * share)
            r["decode_ms"] = r["decode_ms"][: n - k] + [ms] * k
    return fn


def _set(stage, path, value):
    def fn(runs):
        d = runs[stage]
        for k in path[:-1]:
            d = d[k]
        d[path[-1]] = value
    return fn


def _tokens(stage, index, tokens):
    def fn(runs):
        runs[stage]["replies"][index]["tokens"] = tokens
    return fn


FAILS = {
    "median just over 3 ms": _set_steps("v2_warm", 3.01, prefill=3.01),
    "p90 over 5 ms at load": _tail("v2_warm", 5.5, 0.2),
    "one prompt's tokens differ": _tokens("v2_warm", 7, syn.tokens_for(7)[:-1] + [6560]),
    "0.6 GB more peak reserved": _set("v2_warm", ("memory", "peak_reserved"), 21 * syn.GB + syn.GB // 2 + 600_000_000),
    "0.6 GB more peak allocated": _set("v2_warm", ("memory", "peak_allocated"), 21 * syn.GB + 600_000_000),
    "a 130 s warm compile": _set("v2_warm", ("warmup", "wall_s"), 130.0),
    "no warm compile time": _set("v2_warm", ("warmup",), {}),
}


@pytest.mark.parametrize("name", sorted(FAILS))
def test_each_criterion_fails_just_past_its_limit(name, testlog):
    v = syn.judge(syn.mutated(FAILS[name]))
    testlog(name, {k: c for k, c in v["criteria"].items() if not c["ok"]})
    assert v["verdict"] == "fail", v
    assert v["validity_problems"] == []


def test_limits_are_inclusive(testlog):
    raw = syn.mutated(_set_steps("v2_warm", 3.0, prefill=3.0))
    raw["runs"]["v2_warm"]["warmup"]["wall_s"] = 120.0
    raw["runs"]["v2_warm"]["memory"]["peak_reserved"] = 21 * syn.GB + syn.GB // 2 + 500_000_000
    v = syn.judge(raw)
    testlog(v["criteria"])
    assert v["verdict"] == "pass", v


INVALID = {
    "variant 0 differs from the remote loop": _tokens("v0", 3, [1, 2, 3]),
    "no CUDA graph replays in variant 2": _set("v2_warm", ("profile", "graph_launches"), 0),
    "the repetition-penalty self-check failed": _set("v2_warm", ("selfcheck", "rep_penalty_equal"), False),
    "another conditions file": _set("v1_warm", ("conditions_sha256",), "d" * 64),
    "other prompts": _set("v2_warm", ("prompts",), list(reversed(syn.PROMPTS))),
    "another model source": _set("v0", ("modeling_sha256",), "0" * 64),
    "another minicpm.py": _set("v2_cold", ("minicpm_py_sha256",), "0" * 64),
    "a failed run": _set("v1_cold", ("error",), "RuntimeError: boom"),
    "a missing run": lambda runs: runs.pop("v2_cold"),
    "a missing reply": lambda runs: runs["v2_warm"]["replies"].pop(),
    "a reply with no tokens": _tokens("v1_warm", 0, []),
}


@pytest.mark.parametrize("name", sorted(INVALID))
def test_each_validity_condition_makes_it_invalid(name, testlog):
    v = syn.judge(syn.mutated(INVALID[name]))
    testlog(name, v["validity_problems"])
    assert v["verdict"] == "invalid", v
    assert v["validity_problems"]


def test_load_never_reached(testlog):
    def low_load(runs):
        for r in runs["v2_warm"]["replies"]:
            r["load1_before"] = r["load1_after"] = 29.9
    v = syn.judge(syn.mutated(low_load))
    testlog(v)
    assert v["verdict"] == "pass_load_not_reached"
    assert v["p90_judged_on"] == "all replies" and not v["load_reached"]


def test_a_replay_is_loaded_only_when_both_samples_are(testlog):
    assert sa.is_loaded({"load1_before": 30, "load1_after": 31}, 30)
    assert not sa.is_loaded({"load1_before": 31, "load1_after": 29}, 30)
    assert not sa.is_loaded({"load1_before": None, "load1_after": 40}, 30)


def test_p90_is_judged_on_loaded_replies_only(testlog):
    # The unloaded half of variant 2's replies is slow; the loaded half is
    # fast: the p90 criterion holds, the median (all replies) still does.
    def fn(runs):
        for r in runs["v2_warm"]["replies"]:
            if r["index"] >= 14:
                r["load1_before"] = r["load1_after"] = 10.0
                r["decode_ms"] = [9.0] * len(r["decode_ms"])
    raw = syn.mutated(fn)
    v = syn.judge(raw)
    s = sa.summarize(raw["runs"], syn.PREREG)["variants"]["v2_warm"]
    testlog(s["steps"], s["loaded_steps"])
    assert s["steps"]["p90"] == 9.0 and s["loaded_steps"]["p90"] == 2.0
    assert v["criteria"]["p90_step_ms"]["ok"] and v["criteria"]["median_step_ms"]["ok"]


def test_fallback_is_reported_on_a_fail(testlog):
    raw = syn.mutated(_set_steps("v2_warm", 4.0, prefill=4.0))
    v = syn.judge(raw)
    assert v["verdict"] == "fail" and v["fallback"] == {"variant": "1", "median_step_ms": 5.0, "limit": 6.0,
                                                        "reached": True}
    raw = syn.mutated(lambda runs: (_set_steps("v2_warm", 4.0, prefill=4.0)(runs),
                                    _set_steps("v1_warm", 6.5, prefill=6.5)(runs)))
    v = syn.judge(raw)
    testlog(v["fallback"])
    assert v["fallback"]["reached"] is False and v["fallback"]["median_step_ms"] == 6.5


def test_cold_runs_are_reported_not_judged(testlog):
    # A slow cold compile and slow cold steps do not move the verdict: the
    # bar is judged on the warm runs (prereg.json runs.measured).
    raw = syn.mutated(_set_steps("v2_cold", 50.0, prefill=50.0))
    raw["runs"]["v2_cold"]["warmup"]["wall_s"] = 900.0
    v = syn.judge(raw)
    s = sa.summarize(raw["runs"], syn.PREREG)
    testlog(s["variants"]["v2_cold"]["steps"])
    assert v["verdict"] == "pass" and s["variants"]["v2_cold"]["compile_s"] == 900.0


def test_per_step_launch_figures(testlog):
    s = sa.summarize(syn.good_raw()["runs"], syn.PREREG)["variants"]
    testlog(s["v0"]["launch_calls_per_step"], s["v2_warm"]["launch_calls_per_step"])
    assert s["v0"]["kernels_per_step"] == 300 and s["v0"]["launch_calls_per_step"] == 300
    assert s["v2_warm"]["graph_launches_per_step"] == 1 and s["v2_warm"]["launch_calls_per_step"] == 1
    assert s["v0"]["tts_ms_per_token"] == pytest.approx(
        sum(sum(sa.replay_steps(r)) for r in syn.good_raw()["runs"]["v0"]["replies"])
        / sum(len(r["tokens"]) for r in syn.good_raw()["runs"]["v0"]["replies"]), abs=1e-4)


def test_markdown_states_the_verdict_and_every_run(testlog):
    raw = syn.good_raw()
    doc = sa.build_export(raw, syn.PREREG, syn.PREREG_SHA, "abc123")
    md = sa.markdown(doc)
    testlog(md)
    assert "Verdict: pass\n" in md
    for stage in sa.VARIANT_STAGES:
        assert f"| {stage} |" in md
