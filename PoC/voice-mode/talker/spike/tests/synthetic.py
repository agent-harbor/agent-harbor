# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Synthetic raw records of the TTS decode spike, in the shape
tts_decode_spike.py writes them (capture(), run_variant(), run_all()).

Why synthetic: a real record needs the 22 GB model on gpu-server-002's GPU 0
with the talker stopped, and its step times, loads and memory are whatever
that host gives; the scoring must be tested on figures a test chooses (just
under and just over each limit). Only the fields spike_analysis reads are
filled in; their names come from the script, so a renamed field breaks
these tests rather than silently scoring nothing.
"""

from __future__ import annotations

import copy

import spike_analysis as sa

PREREG, PREREG_SHA = sa.load_prereg()
PROMPTS = PREREG["conversation"]["prompts"]
COND_SHA = "c" * 64
GB = 1_000_000_000


def tokens_for(i: int) -> list[int]:
    """A distinct, deterministic token sequence per prompt (60-79 tokens)."""
    return [(i * 37 + k * 11) % 6561 for k in range(60 + i)]


def reply(i: int, step_ms: float, load: float, tokens: list[int] | None = None, prefill_ms: float | None = None):
    toks = tokens if tokens is not None else tokens_for(i)
    # One prefill per 3 chunks; one decode step per token after the first
    # of each chunk, plus each chunk's EOS step: the script's shape.
    return {"index": i, "prompt": PROMPTS[i], "tokens": toks, "prefill_ms": [prefill_ms or step_ms * 2] * 3,
            "decode_ms": [step_ms] * len(toks), "overflow": False, "chunks": 3, "load1_before": load,
            "load1_after": load}


def variant_run(stage: str, step_ms: float, load: float = 35.0, peak: int = 21 * GB, compile_s: float = 30.0,
                graph_launches: int = 0) -> dict:
    sources = {k: PREREG["model"][pk] for k, pk in sa.SOURCE_HASHES}
    return {"stage": stage, "variant": stage[1], **sources, "prompts": list(PROMPTS), "conditions_sha256": COND_SHA,
            "selfcheck": {"rep_penalty_equal": True, "cases": 40, "unequal_lengths": []},
            "warmup": {"wall_s": compile_s, "tokens": tokens_for(0)},
            "replies": [reply(i, step_ms, load) for i in range(len(PROMPTS))],
            "memory": {"peak_allocated": peak, "peak_reserved": peak + GB // 2},
            "profile": {"decode_steps": 16, "cuda_kernels": 16 * 300, "launch_calls": 16 * (1 if graph_launches else 300),
                        "graph_launches": graph_launches}}


def capture_run() -> dict:
    return {"stage": "capture", "prompts": list(PROMPTS), "conditions_sha256": COND_SHA,
            "replies": [{"index": i, "prompt": PROMPTS[i], "tokens": tokens_for(i)} for i in range(len(PROMPTS))]}


def good_raw() -> dict:
    """A raw record that passes the bar: variant 2 at 2 ms per step under
    load1 35, equal tokens, 0.3 GB more, a 60 s warm compile."""
    runs = {
        "capture": capture_run(),
        "v0": variant_run("v0", 10.0, peak=21 * GB),
        "v1_cold": variant_run("v1_cold", 5.0, compile_s=400.0),
        "v2_cold": variant_run("v2_cold", 2.0, compile_s=500.0, graph_launches=16),
        "v1_warm": variant_run("v1_warm", 5.0, compile_s=90.0),
        "v2_warm": variant_run("v2_warm", 2.0, peak=21 * GB + 300_000_000, compile_s=60.0, graph_launches=16),
    }
    return {"schema": sa.RAW_SCHEMA, "prereg_sha256": PREREG_SHA, "host": "gpu-server-002",
            "started": "2026-11-27T10:00:00+0000", "finished": "2026-11-27T11:00:00+0000", "runs": runs}


def judge(raw: dict) -> dict:
    runs = raw["runs"]
    return sa.verdict(runs, PREREG, sa.summarize(runs, PREREG))


def mutated(fn) -> dict:
    raw = copy.deepcopy(good_raw())
    fn(raw["runs"])
    return raw
