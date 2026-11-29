#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The TTS decode integration study's analysis: from the runner's raw record
(integ_runner.py) to the export's summary, verdict and validity, and the
markdown; the memory decomposition of the spike's rerun; the peak
attribution of the memory stage. Standard library only (with
../../latency/talker_cpushares_ab.py's log parsing and statistics, which
are too), so check_integ_results.py recomputes everything with it.

    python3 integ_analysis.py export RAW.json --prereg-commit SHA --out results/<date>-tts-decode-integ
    python3 integ_analysis.py spike-memory ../spike/results/2026-11-27-tts-decode-spike-rerun.json
"""

# cspell:ignore prereg cudagraph jsonl minicpm

from __future__ import annotations

import argparse
import hashlib
import json
import random
import sys
import unicodedata
from pathlib import Path

HERE = Path(__file__).resolve().parent
LATENCY = HERE.parents[1] / "latency"
if str(LATENCY) not in sys.path:
    sys.path.insert(0, str(LATENCY))

import talker_cpushares_ab as ab

sys.path.insert(0, str(HERE))
from integ_decode import MEMORY_SCHEMA, attribute_peak  # noqa: F401  (no torch at import)

PREREG = HERE / "prereg.json"
PREREG_REL = "PoC/voice-mode/talker/integ/prereg.json"
RAW_SCHEMA = "vuc-integ-tts-decode-raw/1"
SCHEMA = "vuc-integ-tts-decode/1"
ARMS = ("eager", "graph")
GENERATED_END = "<!-- end of the generated part: check_integ_results.py compares everything above -->"


def load_prereg(path: Path = PREREG) -> tuple[dict, str]:
    raw = path.read_bytes()
    return json.loads(raw), hashlib.sha256(raw).hexdigest()


# --------------------------------------------------------------------------
# CER
# --------------------------------------------------------------------------


def normalize(s: str) -> str:
    """The CER normaliser (prereg.json "perceptual"): NFKC, lower case,
    every character that is not a letter or digit becomes a space, runs of
    spaces collapse. The same for the reference and the transcript."""
    s = unicodedata.normalize("NFKC", s).lower()
    s = "".join(c if c.isalnum() else " " for c in s)
    return " ".join(s.split())


def lev(a: str, b: str) -> int:
    """Levenshtein distance over characters."""
    d = list(range(len(b) + 1))
    for i in range(1, len(a) + 1):
        prev, d[0] = d[0], i
        for j in range(1, len(b) + 1):
            cur = min(d[j] + 1, d[j - 1] + 1, prev + (a[i - 1] != b[j - 1]))
            prev, d[j] = d[j], cur
    return d[len(b)]


def cer_of(ref: str, hyp: str) -> dict:
    r, h = normalize(ref), normalize(hyp)
    edits = lev(r, h)
    return {"ref_chars": len(r), "edits": edits, "cer": round(edits / len(r), 4) if r else None}


def corpus_cer(rows: list[dict]) -> float | None:
    chars = sum(r["ref_chars"] for r in rows)
    return round(sum(r["edits"] for r in rows) / chars, 4) if chars else None


def paired_prompt_cer_diff(rows: list[dict], resamples: int, seed: int) -> dict | None:
    """graph - eager corpus CER, and a 95 % percentile bootstrap CI that
    resamples prompts (each prompt's replies in both arms move together)."""
    prompts = sorted({r["prompt_index"] for r in rows})
    by = {(p, a): [r for r in rows if r["prompt_index"] == p and r["arm"] == a] for p in prompts for a in ARMS}
    if not prompts or any(not by[(p, a)] for p in prompts for a in ARMS):
        return None

    def diff(ps):
        g = corpus_cer([r for p in ps for r in by[(p, "graph")]])
        e = corpus_cer([r for p in ps for r in by[(p, "eager")]])
        return None if g is None or e is None else g - e

    rng = random.Random(seed)
    draws = []
    for _ in range(resamples):
        d = diff([rng.choice(prompts) for _ in prompts])
        if d is not None:
            draws.append(d)
    return {"diff": round(diff(prompts), 4), "ci95": [round(ab.quantile(draws, 0.025), 4),
                                                       round(ab.quantile(draws, 0.975), 4)]}


# --------------------------------------------------------------------------
# the spike's memory, decomposed (README.md, "Where variant 2's memory went")
# --------------------------------------------------------------------------


def tts_cache_bytes(layers: int, kv_heads: int, head_dim: int, positions: int, dtype_bytes: int = 2) -> int:
    """A StaticCache's K and V for every layer, batch 1."""
    return 2 * layers * kv_heads * head_dim * positions * dtype_bytes


def spike_memory_decomposition(spike: dict, cfg: dict) -> dict:
    """Variant 2's extra peak memory over variant 0 in the spike's export,
    split into its parts from the runs' own counters. `cfg`: the TTS config
    (layers, kv_heads, head_dim, num_audio_tokens) and the cache length.

    - cache: the StaticCache's KV, computed from the config;
    - head: the materialized weight-normed head (num_audio_tokens x hidden, bf16);
    - buffers: the rest of the allocated difference at the baseline (the
      replayer's four 1-element buffers, each one 512-byte allocator block);
    - fragmentation: the growth of (reserved - allocated) at the baseline,
      i.e. after empty_cache and before any compile or graph: free blocks
      that empty_cache could not return because a live block shares their
      segment;
    - replay: the change of the peak over the baseline during the replays
      (compile workspace, the graph pool, the eager activations), v2 minus v0.
    The parts sum to the spike's extra_peak_bytes when the reserved
    difference is the larger one, as in both of its runs."""
    m0, m2 = spike["runs"]["v0"]["memory"], spike["runs"]["v2_warm"]["memory"]
    alloc_base = m2["baseline_allocated"] - m0["baseline_allocated"]
    cache = tts_cache_bytes(cfg["layers"], cfg["kv_heads"], cfg["head_dim"], cfg["positions"])
    head = cfg["num_audio_tokens"] * cfg["hidden"] * 2
    gap0 = m0["baseline_reserved"] - m0["baseline_allocated"]
    gap2 = m2["baseline_reserved"] - m2["baseline_allocated"]
    replay0 = m0["peak_reserved"] - m0["baseline_reserved"]
    replay2 = m2["peak_reserved"] - m2["baseline_reserved"]
    parts = {"cache": cache, "head": head, "buffers": alloc_base - cache - head, "fragmentation": gap2 - gap0,
             "replay": replay2 - replay0}
    extra_reserved = m2["peak_reserved"] - m0["peak_reserved"]
    extra_allocated = m2["peak_allocated"] - m0["peak_allocated"]
    return {"parts": parts, "sum": sum(parts.values()), "extra_peak_reserved": extra_reserved,
            "extra_peak_allocated": extra_allocated, "extra_peak_bytes": max(extra_reserved, extra_allocated),
            "baseline_gap": {"v0": gap0, "v2": gap2}, "replay_growth": {"v0": replay0, "v2": replay2},
            "allocated_at_baseline": alloc_base}


# --------------------------------------------------------------------------
# the run's rows
# --------------------------------------------------------------------------


def plan_blocks(prereg: dict) -> list[dict]:
    order = prereg["run"]["blocks"]
    idx = prereg["run"]["prompt_indices"]
    return [{"block": i + 1, "arm": arm, "prompt_indices": list(idx)} for i, arm in enumerate(order)]


def serve_replies(raw: dict) -> list[dict]:
    """The study's own reply records from the serving process, in order."""
    return [e for e in raw["events"] if e.get("event") == "reply" and e.get("phase") == "serve"]


def client_replies(raw: dict) -> list[tuple[str, dict]]:
    """Every reply the client asked for, in order: (kind, reply)."""
    out = []
    for blk in raw["blocks"]:
        out.append(("warmup", blk["warmup"]))
        out += [("measured", r) for r in blk["replies"]]
    for c in raw.get("context_checks", []):
        out.append(("context", c["reply"]))
    return out


def reply_rows(raw: dict) -> list[dict]:
    """One row per measured reply: the client's timing and audio, the
    talker log's figures, the study's record for it and its CER."""
    log = ab.parse_talker_log(raw["log_lines"])
    recs = serve_replies(raw)
    seq = client_replies(raw)
    rec_of = {id(r): recs[i] if i < len(recs) else None for i, (_, r) in enumerate(seq)}
    stt = (raw.get("stt") or {}).get("results", {})
    rows = []
    for blk in raw["blocks"]:
        for r in blk["replies"]:
            entry = log.get(r["rid"])
            stalls, stall_s = ab.client_stalls(r["chunks"])
            audio_client = sum(s for _, s in r["chunks"])
            first_delta = r["chunks"][0][0] if r["chunks"] else None
            span = (r["done_client"] - first_delta) if first_delta is not None else None
            rec = rec_of.get(id(r))
            t = stt.get(r.get("wav"))
            row = {"block": blk["block"], "arm": blk["arm"], "prompt_index": r["prompt_index"], "rid": r["rid"],
                   "client_status": r["status"], "text": r["text"], "stalls": stalls, "stall_s": stall_s,
                   "first_delta": first_delta, "audio_client": round(audio_client, 4),
                   "rtf_client": round(audio_client / span, 4) if span and span > 0 else None,
                   "logged": entry is not None, "record": rec, "wav": r.get("wav"),
                   "transcript": t.get("text") if t else None, "stt_error": t.get("error") if t else "missing"}
            if entry:
                rtf = ab.rtf_of(entry["audio"], entry["first_audio"], entry["done"])
                row.update(status=entry["status"], first_audio=entry["first_audio"], done=entry["done"],
                           audio=entry["audio"], rtf=round(rtf, 4) if rtf is not None else None,
                           profile=entry["profile"])
            if t and not t.get("error"):
                row.update(cer_of(r["text"], t["text"]))
            rows.append(row)
    return rows


def _tts_ms(rows: list[dict]) -> dict | None:
    return ab.describe([1000 * r["profile"]["tts"]["secs"] / r["profile"]["tts"]["n"] for r in rows
                        if r.get("profile") and r["profile"].get("tts", {}).get("n")])


def summarize(raw: dict, prereg: dict) -> dict:
    rows = reply_rows(raw)
    garbled = prereg["perceptual"]["garbled_cer_min"]
    arms = {}
    for arm in ARMS:
        rs = [r for r in rows if r["arm"] == arm]
        bs = [b for b in raw["blocks"] if b["arm"] == arm]
        scored = [r for r in rs if r.get("cer") is not None]
        recs = [r["record"] for r in rs if r["record"]]
        arms[arm] = {
            "replies": len(rs), "completed": sum(1 for r in rs if r.get("status") == "completed"),
            "rtf": ab.describe([r.get("rtf") for r in rs]),
            "rtf_undefined": sum(1 for r in rs if r.get("rtf") is None),
            "rtf_client": ab.describe([r["rtf_client"] for r in rs]),
            "first_audio": ab.describe([r.get("first_audio") for r in rs]),
            "first_delta": ab.describe([r["first_delta"] for r in rs]),
            "audio": ab.describe([r.get("audio") for r in rs]),
            "stalls": sum(r["stalls"] for r in rs), "stall_s": round(sum(r["stall_s"] for r in rs), 4),
            "tts_ms_per_token": _tts_ms(rs),
            "load1": ab.describe([s[1] for b in bs for s in b["load_samples"]]),
            "scored": len(scored), "cer": corpus_cer(scored), "reply_cer": ab.describe([r["cer"] for r in scored]),
            "garbled": sum(1 for r in scored if r["cer"] > garbled),
            "graph_steps": sum(x.get("graph_steps", 0) for x in recs),
            "eager_steps": sum(x.get("eager_steps", 0) for x in recs),
            "overflows": sum(x.get("overflows", 0) for x in recs),
            "peak_allocated": ab.describe([(x.get("memory_end") or {}).get("peak_allocated") for x in recs]),
        }
    cmp = prereg["comparison"]
    e = [r["rtf"] for r in rows if r["arm"] == "eager" and r.get("rtf") is not None]
    g = [r["rtf"] for r in rows if r["arm"] == "graph" and r.get("rtf") is not None]
    comparison = {"rtf_median": ab.bootstrap_diff(e, g, 0.5, cmp["resamples"], cmp["seed"]) if e and g else None,
                  "rtf_p10": ab.bootstrap_diff(e, g, 0.1, cmp["resamples"], cmp["seed"]) if e and g else None,
                  "cer": paired_prompt_cer_diff([r for r in rows if r.get("cer") is not None], cmp["resamples"],
                                                cmp["seed"])}
    texts = {}
    for r in rows:
        texts.setdefault(r["prompt_index"], {}).setdefault(r["arm"], set()).add(r["text"])
    same_text = sum(1 for p, d in texts.items() if len(d.get("eager", set()) | d.get("graph", set())) == 1)
    install = raw.get("install") or {}
    delta = install.get("memory_delta") or {}
    memory = {"install_delta": delta, "extra_bytes": max(delta.values()) if delta else None,
              "max_cache_len": install.get("max_cache_len"), "selfcheck": install.get("selfcheck"),
              "context": context_summary(raw)}
    return {"arms": arms, "comparison": comparison, "memory": memory,
            "prompts_with_one_text": same_text, "prompts": len(texts),
            "load1_all": ab.describe([s[1] for b in raw["blocks"] for s in b["load_samples"]])}


def context_summary(raw: dict) -> dict:
    out: dict = {}
    for c in raw.get("context_checks", []):
        stages = {t.get("stage") for t in c["reply"].get("timings", [])}
        oom = bool(stages & {"oom_recovery", "gpu_state_released"})
        d = out.setdefault(str(c["tokens"]), {"runs": 0, "answered": 0, "oom": 0, "kv_tokens": []})
        d["runs"] += 1
        d["answered"] += int(c["reply"].get("status") == "completed" and bool(c["reply"].get("chunks")) and not oom)
        d["oom"] += int(oom)
        kv = [t.get("tokens") for t in c["reply"].get("timings", []) if t.get("stage") == "context_prefill"]
        d["kv_tokens"] += [k for k in kv if k is not None]
    return out


# --------------------------------------------------------------------------
# the verdict
# --------------------------------------------------------------------------


def verdict(summary: dict, prereg: dict) -> dict:
    """Every automated bar of prereg.json "bars", by its registered words.
    The gates decide the verdict; the A/B bar (the CPU-weight A/B's own
    pass bar, on the graph arm) is judged and reported beside it. The
    listening check is the operator's (listening.py) and stays pending
    here."""
    b = prereg["bars"]
    e, g = summary["arms"]["eager"], summary["arms"]["graph"]
    n = len(prereg["run"]["prompt_indices"]) * prereg["run"]["blocks"].count("graph")
    crit = []

    def add(group, name, value, limit, holds):
        crit.append({"group": group, "gate": group != "ab_bar", "criterion": name, "value": value, "limit": limit,
                     "holds": bool(holds)})

    d = None if g["cer"] is None or e["cer"] is None else round(g["cer"] - e["cer"], 4)
    add("perceptual", "cer_graph_minus_eager", d, b["cer_margin_max"], d is not None and d <= b["cer_margin_max"])
    add("perceptual", "garbled_graph_minus_eager", g["garbled"] - e["garbled"], b["garbled_extra_max"],
        g["garbled"] - e["garbled"] <= b["garbled_extra_max"])
    x = summary["memory"]["extra_bytes"]
    add("memory", "install_extra_bytes", x, b["memory_extra_bytes_max"],
        x is not None and x <= b["memory_extra_bytes_max"])
    ctx = summary["memory"]["context"].get(str(b["context_tokens"]), {"runs": 0, "answered": 0})
    add("memory", f"context_{b['context_tokens']}_answered", f"{ctx['answered']} of {ctx['runs']}", b["context_runs"],
        ctx["runs"] == b["context_runs"] and ctx["answered"] == b["context_runs"])
    add("speed", "graph_completed", f"{g['completed']} of {g['replies']}", n, g["completed"] == g["replies"] == n)
    me, mg = (e["rtf"] or {}).get("median"), (g["rtf"] or {}).get("median")
    add("speed", "rtf_median_graph_minus_eager", None if me is None or mg is None else round(mg - me, 4), 0.0,
        me is not None and mg is not None and mg >= me)
    pe, pg = (e["rtf"] or {}).get("p10"), (g["rtf"] or {}).get("p10")
    add("speed", "rtf_p10_graph_minus_eager", None if pe is None or pg is None else round(pg - pe, 4), 0.0,
        pe is not None and pg is not None and pg >= pe)
    add("speed", "stalls_graph_minus_eager", g["stalls"] - e["stalls"], 0, g["stalls"] <= e["stalls"])
    fe, fg = (e["first_audio"] or {}).get("median"), (g["first_audio"] or {}).get("median")
    fd = None if fe is None or fg is None else round(fg - fe, 4)
    add("speed", "first_audio_median_graph_minus_eager", fd, b["first_audio_regression_max_s"],
        fd is not None and fd <= b["first_audio_regression_max_s"])
    add("ab_bar", "graph_rtf_p10", pg, b["rtf_p10_min"], pg is not None and pg >= b["rtf_p10_min"])
    add("ab_bar", "graph_stalls", g["stalls"], b["stalls_max"], g["stalls"] <= b["stalls_max"])
    load = (g["load1"] or {}).get("median")
    loaded = load is not None and load >= b["load1_median_min"]
    ok = all(c["holds"] for c in crit if c["gate"])
    word = ("pass" if loaded else "pass_load_not_reached") if ok else "fail"
    return {"verdict": word, "criteria": crit, "ab_bar_holds": all(c["holds"] for c in crit if not c["gate"]),
            "graph_load1_median": load, "loaded": loaded,
            "listening": "pending: the operator's blind listening check (listening.py)"}


# --------------------------------------------------------------------------
# validity
# --------------------------------------------------------------------------


def short(sources: dict) -> dict:
    return {k: v[:12] for k, v in sources.items()}


def validity(raw: dict, prereg: dict) -> list[str]:
    """The registered validity conditions (prereg.json "validity"), from
    what the raw record holds."""
    p = []
    reg = prereg["image"]
    pre = raw.get("prerun") or {}
    if pre.get("exit_code") != 0 or not (pre.get("result") or {}).get("ok"):
        p.append(f"the pre-run check did not pass: {(pre.get('result') or {}).get('problems') or pre.get('error')}")
    if ((pre.get("result") or {}).get("observed") or {}).get("prereg_sha256") != raw.get("prereg_sha256"):
        p.append("the image's prereg.json is not the registered one")
    start = next((e for e in raw["events"] if e.get("event") == "start"), None)
    want = {**reg["talker_sources"], "integ_decode.py": reg["study_sources"]["integ_decode.py"]}
    if not start:
        p.append("no start record from the serving process")
    elif start.get("sources") != want:
        p.append(f"the serving process ran other sources: {short(start.get('sources') or {})}")
    install = raw.get("install") or {}
    if not install:
        p.append("no install record")
    else:
        if install.get("max_cache_len") != prereg["decode"]["max_cache_len"]:
            p.append(f"max_cache_len {install.get('max_cache_len')}, registered {prereg['decode']['max_cache_len']}")
        if not install.get("compiled"):
            p.append("the graph decoder was not compiled")
        sc = install.get("selfcheck") or {}
        if not sc.get("ok") or (sc.get("graph_launches_per_step") or 0) < 1:
            p.append(f"the graph self-check did not replay CUDA graphs: {sc}")
    planned = plan_blocks(prereg)
    if [(b["block"], b["arm"]) for b in raw["blocks"]] != [(b["block"], b["arm"]) for b in planned]:
        p.append(f"blocks {[(b['block'], b['arm']) for b in raw['blocks']]}, registered "
                 f"{[(b['block'], b['arm']) for b in planned]}")
    health_sources = short(reg["talker_sources"])
    ids = set()
    for blk, plan in zip(raw["blocks"], planned, strict=False):
        tag = f"block {blk['block']}"
        if [r["prompt_index"] for r in blk["replies"]] != plan["prompt_indices"]:
            p.append(f"{tag}: prompts {[r['prompt_index'] for r in blk['replies']]}")
        if not blk.get("lock_held_by_driver"):
            p.append(f"{tag}: the driver did not hold the gpu2 lock")
        if blk["health_before"].get("clients") != 0:
            p.append(f"{tag}: health clients {blk['health_before'].get('clients')} before the block")
        if blk["health_before"].get("sources") != health_sources:
            p.append(f"{tag}: health sources {blk['health_before'].get('sources')}")
        if blk.get("clients_max", 0) > 1:
            p.append(f"{tag}: {blk['clients_max']} clients during the block")
        if blk.get("arm_file") != blk["arm"]:
            p.append(f"{tag}: the arm file read back {blk.get('arm_file')!r}")
        ids |= {blk["cgroup_start"]["id"], blk["cgroup_end"]["id"]}
    if len(ids) > 1:
        p.append(f"the container changed during the run: {sorted(i[:12] for i in ids)}")
    recs = serve_replies(raw)
    seq = client_replies(raw)
    if len(recs) != len(seq):
        p.append(f"{len(recs)} study records for {len(seq)} client replies")
    arm_of = []
    for blk in raw["blocks"]:
        arm_of += [blk["arm"]] * (1 + len(blk["replies"]))
    arm_of += [prereg["bars"]["context_arm"]] * len(raw.get("context_checks", []))
    for i, ((kind, r), rec) in enumerate(zip(seq, recs, strict=False)):
        tag = f"reply {i + 1} ({kind})"
        if rec.get("arm") != arm_of[i]:
            p.append(f"{tag}: ran arm {rec.get('arm')}, its block's is {arm_of[i]}")
        if rec.get("text") != r.get("text"):
            p.append(f"{tag}: the study's record says {rec.get('text')!r}, the client heard {r.get('text')!r}")
        if rec.get("error"):
            p.append(f"{tag}: {rec['error']}")
        if rec.get("arm") == "graph" and rec.get("status") == "completed" and not rec.get("graph_steps"):
            p.append(f"{tag}: a graph-arm reply with no graph step")
        if rec.get("arm") == "eager" and rec.get("generators"):
            p.append(f"{tag}: an eager-arm reply used the graph decoder")
    rows = reply_rows(raw)
    for r in rows:
        if not r["logged"]:
            p.append(f"reply {r['rid']} is not in the talker log")
        if r["stt_error"]:
            p.append(f"reply {r['rid']} has no transcript ({r['stt_error']})")
    stt = raw.get("stt") or {}
    if stt.get("model") != prereg["perceptual"]["stt_model"] or stt.get("language") != prereg["perceptual"][
            "stt_language"]:
        p.append(f"STT ran {stt.get('model')} / {stt.get('language')}, registered "
                 f"{prereg['perceptual']['stt_model']} / {prereg['perceptual']['stt_language']}")
    return p


# --------------------------------------------------------------------------
# the export and its markdown
# --------------------------------------------------------------------------


def export(raw: dict, prereg_commit: str) -> dict:
    prereg = raw["prereg"]
    doc = {"schema": SCHEMA, "raw_schema": raw.get("schema"), "prereg_commit": prereg_commit, **raw}
    doc["summary"] = summarize(raw, prereg)
    doc["verdict"] = verdict(doc["summary"], prereg)
    doc["validity"] = validity(raw, prereg)
    if doc["validity"]:
        doc["verdict"]["verdict"] = "invalid"
    return doc


def _f(v, nd=2) -> str:
    return "-" if v is None else (f"{v:.{nd}f}" if isinstance(v, float) else str(v))


def _d(d: dict | None, nd=2) -> str:
    if not d:
        return "-"
    return f"{_f(d['median'], nd)} (p10 {_f(d['p10'], nd)}, p90 {_f(d['p90'], nd)})"


def render_md(doc: dict) -> str:
    s, v = doc["summary"], doc["verdict"]
    E, G = s["arms"]["eager"], s["arms"]["graph"]
    mem = s["memory"]
    lines = ["# MiniCPM-o TTS decode integration study: results", "",
             "<!-- cspell:ignore prereg cudagraph minicpm -->", "",
             f"Pre-registration: `{PREREG_REL}` at commit `{doc['prereg_commit']}` (sha256 "
             f"`{doc['prereg_sha256'][:16]}`). Run {doc['started']} to {doc['ended']}, client {doc['client_host']}, "
             f"talker host {doc['prereg']['host']}.", "",
             f"Verdict: **{v['verdict']}** (automated bars; the listening check: {v['listening']}).", ""]
    if doc["validity"]:
        lines += ["Validity problems:", ""] + [f"- {x}" for x in doc["validity"]] + [""]
    lines += ["| group | criterion | value | limit | holds |", "| --- | --- | --- | --- | --- |"]
    for c in v["criteria"]:
        lines.append(f"| {c['group']}{'' if c['gate'] else ' (reported)'} | {c['criterion']} | {_f(c['value'], 4)} | "
                     f"{_f(c['limit'], 4)} | {'yes' if c['holds'] else 'no'} |")
    lines += ["", f"The CPU-weight A/B's bar on the graph arm (p10 rtf and stalls): "
              f"{'holds' if v['ab_bar_holds'] else 'does not hold'}."]
    lines += ["", f"Graph arm load1 median {_f(v['graph_load1_median'], 1)} (registered at least "
              f"{doc['prereg']['bars']['load1_median_min']} for a loaded pass).", "",
              "## The arms", "", "| | eager (the talker's loop) | graph (variant 2) |", "| --- | --- | --- |"]
    for label, key, nd in (("rtf median (p10, p90)", "rtf", 2), ("client rtf", "rtf_client", 2),
                           ("first audio, talker log, s", "first_audio", 2), ("first delta, client, s", "first_delta", 2),
                           ("reply audio, s", "audio", 2), ("tts ms per audio token", "tts_ms_per_token", 1),
                           ("reply CER", "reply_cer", 3), ("load1", "load1", 1)):
        lines.append(f"| {label} | {_d(E[key], nd)} | {_d(G[key], nd)} |")
    for label, key in (("replies completed", "completed"), ("stalls", "stalls"), ("corpus CER", "cer"),
                       ("garbled replies", "garbled"), ("graph steps", "graph_steps"), ("eager steps", "eager_steps"),
                       ("overflows", "overflows")):
        lines.append(f"| {label} | {_f(E[key], 4)} | {_f(G[key], 4)} |")
    cmp = s["comparison"]
    lines += ["", "## Graph against eager (graph - eager, 95 % bootstrap CI)", ""]
    for label, key in (("median rtf", "rtf_median"), ("p10 rtf", "rtf_p10"), ("corpus CER (prompts resampled)", "cer")):
        c = cmp.get(key)
        lines.append(f"- {label}: " + (f"{_f(c['diff'], 4)} [{_f(c['ci95'][0], 4)}, {_f(c['ci95'][1], 4)}]"
                                       if c else "not computed"))
    lines += [f"- prompts whose replies had one text in both arms: {s['prompts_with_one_text']} of {s['prompts']}",
              "", "## Memory", "",
              f"- install, after empty_cache before and after: allocated "
              f"{_f((mem['install_delta'] or {}).get('allocated'))} bytes, reserved "
              f"{_f((mem['install_delta'] or {}).get('reserved'))} bytes; max_cache_len {mem['max_cache_len']}",
              f"- graph self-check: {mem['selfcheck']}"]
    for tokens, c in sorted(mem["context"].items(), key=lambda kv: int(kv[0])):
        lines.append(f"- context {tokens} tokens: {c['answered']} of {c['runs']} answered, {c['oom']} out of memory, "
                     f"KV tokens {c['kv_tokens']}")
    ms = doc.get("memory_stage")
    if ms:
        fw, sw = ms.get("first_warmup") or {}, ms.get("second_warmup") or {}
        att = fw.get("attribution") or {}
        lines += ["", "### The memory stage (reported, not judged)", "",
                  f"- warm-up peak allocated: first {_f(fw.get('peak_allocated'))}, second {_f(sw.get('peak_allocated'))} "
                  f"bytes (cuDNN benchmark: {ms.get('cudnn_benchmark')})",
                  f"- the first warm-up's peak, {_f(att.get('peak_over_start'))} bytes over its start; largest blocks live "
                  f"at it: " + "; ".join(f"{b['size']} at {', '.join(b['frames'][:2])}"
                                         for b in att.get("largest_live_at_peak", [])[:3])]
        for k in ("after_warmups", "spike_order", "study_order", "final"):
            m = ms.get(k) or {}
            lines.append(f"- {k}: allocated {_f(m.get('allocated'))}, reserved {_f(m.get('reserved'))}, "
                         f"segments {_f(m.get('segments'))}")
    lines += ["", "## Replies", "", "| block | arm | prompt | first audio s | rtf | stalls | CER | text |",
              "| --- | --- | --- | --- | --- | --- | --- | --- |"]
    for r in reply_rows(doc):
        lines.append(f"| {r['block']} | {r['arm']} | {r['prompt_index']} | {_f(r.get('first_audio'))} | "
                     f"{_f(r.get('rtf'))} | {r['stalls']} | {_f(r.get('cer'), 3)} | {r['text'][:40]} |")
    lines += ["", GENERATED_END, ""]
    return "\n".join(lines)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    e = sub.add_parser("export")
    e.add_argument("raw", type=Path)
    e.add_argument("--prereg-commit", required=True)
    e.add_argument("--out", type=Path, required=True, help="results/<stem>: writes <stem>.json and <stem>.md")
    m = sub.add_parser("spike-memory")
    m.add_argument("spike_export", type=Path)
    args = ap.parse_args(argv)
    if args.cmd == "export":
        doc = export(json.loads(args.raw.read_text()), args.prereg_commit)
        args.out.with_suffix(".json").write_text(json.dumps(doc, indent=1) + "\n")
        args.out.with_suffix(".md").write_text(render_md(doc))
        print(f"{doc['verdict']['verdict']}: {args.out}.json")
        return 0
    prereg, _ = load_prereg()
    out = spike_memory_decomposition(json.loads(args.spike_export.read_text()), prereg["memory"]["tts_config"])
    print(json.dumps(out, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
