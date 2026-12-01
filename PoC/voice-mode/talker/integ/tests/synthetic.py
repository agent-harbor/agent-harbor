# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A synthetic raw record of the study (what integ_runner.py run + stt
write), valid by every registered condition, for the analysis and checker
tests. It is a fixture, not a mock: it has the exact shape of a real run's
record (every field the analysis reads), with chosen numbers, so each test
can mutate one field and see the verdict or the validity change. No real
run exists yet (phase 1)."""

from __future__ import annotations

import copy
import hashlib

import integ_analysis as ia

PREREG, PREREG_SHA = ia.load_prereg()


def _log_line(rid: str, first_audio: float, done: float, audio: float) -> str:
    return (f"2026-11-28 10:00:00,000 talker INFO response {rid} completed: first text 0.30s, first audio "
            f"{first_audio:.2f}s, done {done:.2f}s, audio {audio:.2f}s, rss 12219 MB :: 'x'")


def _profile_line(tts_s: float, n: int) -> str:
    return f"2026-11-28 10:00:00,000 talker.minicpm INFO profile: llm 0.20s/2, tts {tts_s:.2f}s/{n}, token2wav 0.40s/4"


def raw(*, eager_rtf: float = 2.0, graph_rtf: float = 3.0, graph_hyp_suffix: str = "") -> dict:
    """Eight blocks per the plan, ten replies each; every reply 2.0 s of
    audio in four 0.5 s deltas, without a stall; the transcript equals the
    text (CER 0) unless `graph_hyp_suffix` adds to the graph arm's."""
    prereg = copy.deepcopy(PREREG)
    sources = ia.short(prereg["image"]["talker_sources"])
    events = [{"seq": 1, "event": "start", "sources": {**prereg["image"]["talker_sources"],
                                                       "integ_decode.py": prereg["image"]["study_sources"][
                                                           "integ_decode.py"]}},
              {"event": "reply", "phase": "install", "arm": "graph", "text": "Hello.", "status": "completed",
               "generators": 1, "graph_steps": 30},
              {"event": "install", "max_cache_len": prereg["decode"]["max_cache_len"], "compiled": True,
               "memory_delta": {"allocated": 74_000_000, "reserved": 110_000_000},
               "selfcheck": {"graph_steps": 30, "graph_launches": 30, "graph_launches_per_step": 1.0, "ok": True}}]
    log, blocks, stt, n = [], [], {}, 0
    cid = "c" * 64
    probe = {"id": cid, "shares": 8192, "started": "2026-11-28T09:50:00Z", "weight": 532, "psi_some_total": 0,
             "psi_full_total": 0, "usage_usec": 0, "load": [40.0, 40.0, 40.0], "now": 1.0}

    def reply_event(arm, text):
        return {"event": "reply", "phase": "serve", "arm": arm, "text": text, "status": "completed",
                "generators": 1 if arm == "graph" else 0, "graph_steps": 40 if arm == "graph" else 0,
                "eager_steps": 0, "overflows": 0, "memory_end": {"peak_allocated": 22_500_000_000}}

    for plan in ia.plan_blocks(prereg):
        arm = plan["arm"]
        rtf = graph_rtf if arm == "graph" else eager_rtf
        events.append(reply_event(arm, "Hi there!"))
        blk = {"block": plan["block"], "arm": arm, "arm_file": arm, "lock_held_by_driver": True,
               "lock_owner": "voice-campaign driver holds", "health_before": {"clients": 0, "sources": sources},
               "clients_max": 1, "cgroup_start": dict(probe), "cgroup_end": dict(probe),
               "load_samples": [[0.0, 40.0, 40.0, 40.0], [5.0, 42.0, 40.0, 40.0]],
               "warmup": {"prompt": "Hello!", "text": "Hi there!", "status": "completed", "rid": f"w{plan['block']}"},
               "replies": []}
        for idx in plan["prompt_indices"]:
            n += 1
            rid = f"resp_{n:03d}"
            text = f"Reply number {idx} says something."
            first, audio = 0.5, 2.0
            done = first + audio / rtf
            log += [_profile_line(0.004 * 50 if arm == "graph" else 0.012 * 50, 50), _log_line(rid, first, done, audio)]
            wav = f"b{plan['block']}-{arm}-p{idx}.wav"
            span = done - first
            chunks = [[round(first + k * span / 4, 4), 0.5] for k in range(4)]
            blk["replies"].append({"prompt": prereg["run"]["prompts"][idx], "prompt_index": idx, "rid": rid,
                                   "status": "completed", "text": text, "chunks": chunks,
                                   "done_client": round(done + 0.01, 4), "timings": [], "wav": wav,
                                   "wav_sha256": hashlib.sha256(wav.encode()).hexdigest()})
            events.append(reply_event(arm, text))
            stt[wav] = {"text": text + (graph_hyp_suffix if arm == "graph" else ""), "secs": 0.3, "attempts": 1}
        blocks.append(blk)
    contexts = []
    for tokens in prereg["run"]["context_tokens"]:
        for rep in range(1, prereg["bars"]["context_runs"] + 1):
            text = f"Your screen shows {tokens} tokens."
            contexts.append({"tokens": tokens, "rep": rep, "arm_file": "graph", "health_before": {"clients": 0},
                             "clients_max": 1, "health_after": {"clients": 0},
                             "reply": {"status": "completed", "text": text, "chunks": [[1.0, 0.5]],
                                       "timings": [{"stage": "context_prefill", "tokens": tokens + 824}]}})
            events.append(reply_event("graph", text))
    for i, e in enumerate(events):
        e["seq"] = i + 1
    return {"schema": ia.RAW_SCHEMA, "prereg": prereg, "prereg_sha256": PREREG_SHA, "prereg_commit": "0" * 40,
            "client_host": "m4", "started": "2026-11-28T10:00:00Z", "ended": "2026-11-28T10:20:00Z",
            "prerun": {"exit_code": 0, "result": {"ok": True, "problems": [], "observed": {"prereg_sha256": PREREG_SHA}}},
            "container_start": dict(probe), "container_end": dict(probe), "health_start": {"clients": 0},
            "install": events[2], "blocks": blocks, "context_checks": contexts, "events": events, "log_lines": log,
            "stt": {"url": prereg["perceptual"]["stt_url"], "model": prereg["perceptual"]["stt_model"],
                    "language": prereg["perceptual"]["stt_language"], "results": stt}}
