#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The gpu-server-002 talker's CPU-weight A/B: does `--cpu-shares 8192` let
MiniCPM-o speak faster than real time while CI loads the host?

    python3 talker_cpushares_ab.py --export results/2026-11-26-gpu2-talker-cpushares-ab
    python3 check_talker_ab_results.py results/2026-11-26-gpu2-talker-cpushares-ab.json

    # the re-run with the first-delta fix (talker_first_delta_ab_prereg.json)
    python3 talker_cpushares_ab.py --prereg PoC/voice-mode/latency/talker_first_delta_ab_prereg.json \
        --export results/<date>-gpu2-talker-first-delta-ab --prereg-commit <sha>

The plan is ~/.local/state/voice-mgr/vuc-minicpm-speed-2026-11-26.md
("Measurement plan", runs A and B); everything the run may vary is
pre-registered in talker_cpushares_ab_prereg.json, which this script reads
and copies into its export:

- arm A is Docker's default weight (--cpu-shares 1024, cgroup v2 cpu.weight
  100, the same as each CI runner service), arm B is --cpu-shares 8192 (the
  weight voice-stt and voice-tts run with);
- the arms alternate in blocks of 5 replies, A B A B A B A B, so that both
  see the same CI load; between blocks the only change is
  `docker update --cpu-shares <N> voice-talker`, which applies to the
  running container's cgroup with no restart
  (https://docs.docker.com/reference/cli/docker/container/update/);
- every block opens its own connection, sets first_audio.py's instructions,
  asks an unmeasured warm-up and then five of first_audio.py's prompts as
  text user items, with the talker's default (sampled) decoding;
- per reply: the real-time factor and first audio from the talker's own log
  line, the client's stall count, and the TALKER_PROFILE stage split; per
  block: gpu-server-002's load1 every 5 s and the deltas of the talker
  scope's cpu.pressure totals and cpu.stat usage_usec
  (https://docs.kernel.org/accounting/psi.html,
  https://docs.kernel.org/admin-guide/cgroup-v2.html#cpu-interface-files).

Everything on gpu-server-002 is read-only except the --cpu-shares change,
and the script leaves it at 8192 when it ends, also on an error. It never
takes, writes or releases ~/vuc-work.noindex/gpu2-lock: the driver holds it,
and the script only checks that before every block.

The re-run (talker_first_delta_ab_prereg.json, selected with --prereg)
repeats the same blocks against the talker with the first-delta fix
(talker/README.md, "The first delta after the trim"), checks before every
block that GET /health reports the registered first-delta minimum, reports
each reply's first-delta audio, and adds the registered high-load block:
after block 8 it reads gpu-server-002's load1 every `poll_s` seconds until
it reaches `load1_min` or `wait_max_s` has passed, then runs one more
block of arm B either way, recording which. That block is judged
separately, by the same bar; the main verdict is still B's 20 replies in
blocks 1-8. The bench creates no load of its own.

Nothing is played aloud and no microphone is opened; reply audio is counted,
not stored.

The analysis (log parsing, statistics, the verdict, the markdown) is
standard library only, so check_talker_ab_results.py can recompute the
export with it; only the run itself needs `websockets`.
"""

from __future__ import annotations

import argparse
import ast
import asyncio
import base64
import hashlib
import json
import math
import random
import re
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "keys"))
from inference_node_key import auth_headers  # noqa: E402

PREREG = HERE / "talker_cpushares_ab_prereg.json"
PREREG_REL = "PoC/voice-mode/latency/talker_cpushares_ab_prereg.json"
PREREG_FIRST_DELTA = HERE / "talker_first_delta_ab_prereg.json"
PREREG_FIRST_DELTA_REL = "PoC/voice-mode/latency/talker_first_delta_ab_prereg.json"
# The pre-registrations this script runs, by their repo-relative path (what an export records).
PREREG_FILES = {PREREG_REL: PREREG, PREREG_FIRST_DELTA_REL: PREREG_FIRST_DELTA}
FIRST_AUDIO = HERE / "first_audio.py"
LOCK = Path.home() / "vuc-work.noindex" / "gpu2-lock"
LOCK_OWNER = Path.home() / "vuc-work.noindex" / "gpu2-lock.owner"
SCHEMA = "voice-poc.latency.talker-cpushares-ab.v1"
SR = 24000
STALL_SLACK = 0.02  # first_audio.py's: a delta later than this past the playout is a stall
ALLOWED_SHARES = (1024, 8192)
FINAL_SHARES = 8192
GENERATED_END = "<!-- end of the generated part: check_talker_ab_results.py compares everything above -->"


# --------------------------------------------------------------------------
# the registered inputs
# --------------------------------------------------------------------------


def load_prereg(path: Path = PREREG) -> tuple[dict, str]:
    """The pre-registration and the sha256 of its bytes."""
    data = path.read_bytes()
    return json.loads(data), hashlib.sha256(data).hexdigest()


def fixture_prompts(path: Path = FIRST_AUDIO) -> tuple[list[str], str]:
    """first_audio.py's PROMPTS and INSTRUCTIONS, read from its source with
    ast (first_audio imports numpy and soundfile, which this script does not
    need)."""
    tree = ast.parse(path.read_text())
    found = {}
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            if node.targets[0].id in ("PROMPTS", "INSTRUCTIONS"):
                found[node.targets[0].id] = ast.literal_eval(node.value)
    if "PROMPTS" not in found or "INSTRUCTIONS" not in found:
        raise ValueError(f"{path}: PROMPTS or INSTRUCTIONS not found")
    return list(found["PROMPTS"]), found["INSTRUCTIONS"]


def prereg_rel(doc: dict) -> str:
    """The repo-relative path of the pre-registration an export ran under
    (the first A/B's exports predate the field)."""
    return doc.get("prereg_path", PREREG_REL)


def high_load_plan(prereg: dict) -> dict | None:
    """The registered high-load block, as plan_blocks() gives a block, or None."""
    hl = prereg.get("high_load")
    if not hl:
        return None
    return {"block": hl["block"], "arm": hl["arm"], "cpu_shares": prereg["arms"][hl["arm"]]["cpu_shares"],
            "prompt_indices": list(hl["prompt_indices"])}


def plan_blocks(prereg: dict) -> list[dict]:
    """The registered blocks: [{"block": 1, "arm": "A", "cpu_shares": 1024, "prompt_indices": [...]}, ...]."""
    order = prereg["order"]
    if len(order["blocks"]) != len(order["prompt_indices"]):
        raise ValueError("prereg: blocks and prompt_indices differ in length")
    out = []
    for i, (arm, idx) in enumerate(zip(order["blocks"], order["prompt_indices"], strict=True), 1):
        if len(idx) != order["replies_per_block"]:
            raise ValueError(f"prereg: block {i} has {len(idx)} prompts, not {order['replies_per_block']}")
        out.append({"block": i, "arm": arm, "cpu_shares": prereg["arms"][arm]["cpu_shares"],
                    "prompt_indices": list(idx)})
    return out


# --------------------------------------------------------------------------
# the talker's log
# --------------------------------------------------------------------------

# server.py's reply line: log.info("response %s %s: first text %s, first audio %s, done %.2fs, audio %.2fs, ...")
RESPONSE_RE = re.compile(
    r"^(?P<ts>\d{4}-\d\d-\d\d \d\d:\d\d:\d\d,\d{3}) talker INFO response (?P<rid>\S+) (?P<status>\w+): "
    r"first text (?P<first_text>[\d.]+s|-), first audio (?P<first_audio>[\d.]+s|-), "
    r"done (?P<done>[\d.]+)s, audio (?P<audio>[\d.]+)s, rss \d+ MB :: ")
# minicpm.py's _Profile.report: "profile: llm 0.89s/2, tts 2.05s/92, token2wav 2.44s/8" and "profile, first chunk: ..."
PROFILE_RE = re.compile(r"^(?P<ts>\S+ \S+) talker\.minicpm INFO profile(?P<first>, first chunk)?: (?P<body>.*)$")
STAGE_RE = re.compile(r"^(?P<stage>\w+) (?P<secs>[\d.]+)s/(?P<n>\d+)$")


def is_evidence_line(line: str) -> bool:
    """The log lines the export keeps: reply lines and profile lines."""
    return bool(RESPONSE_RE.match(line) or PROFILE_RE.match(line))


def _stages(body: str) -> dict:
    out = {}
    for part in body.split(", "):
        m = STAGE_RE.match(part.strip())
        if not m:
            raise ValueError(f"unparsed profile stage {part!r}")
        out[m["stage"]] = {"secs": float(m["secs"]), "n": int(m["n"])}
    return out


def parse_talker_log(lines: list[str]) -> dict:
    """{response id: {"status", "first_audio", "done", "audio", "profile", "profile_first"}}.
    A reply's profile lines are the ones logged after the previous reply
    line and before its own (minicpm.generate reports them in its finally,
    before server.py logs the reply)."""
    out: dict[str, dict] = {}
    profile, first = None, None
    for line in lines:
        m = PROFILE_RE.match(line)
        if m:
            if m["first"]:
                first = _stages(m["body"])
            else:
                profile = _stages(m["body"])
            continue
        m = RESPONSE_RE.match(line)
        if not m:
            continue
        fa = None if m["first_audio"] == "-" else float(m["first_audio"][:-1])
        out[m["rid"]] = {"status": m["status"], "first_audio": fa, "done": float(m["done"]),
                         "audio": float(m["audio"]), "profile": profile, "profile_first": first, "ts": m["ts"]}
        profile, first = None, None
    return out


def rtf_of(audio: float, first_audio: float | None, done: float) -> float | None:
    """The registered real-time factor: audio seconds per wall second from the
    first audio to the end of the reply; None when that span is not positive."""
    if first_audio is None or done - first_audio <= 0:
        return None
    return audio / (done - first_audio)


def client_stalls(chunks: list[list[float]]) -> tuple[int, float]:
    """first_audio.py's stall count over [arrival s, audio s] chunks."""
    stalls, stall_s, play_end = 0, 0.0, None
    for t, secs in chunks:
        if play_end is not None and t > play_end + STALL_SLACK:
            stalls += 1
            stall_s += t - play_end
        play_end = max(play_end if play_end is not None else t, t) + secs
    return stalls, round(stall_s, 4)


# --------------------------------------------------------------------------
# statistics
# --------------------------------------------------------------------------


def quantile(values: list[float], p: float) -> float | None:
    """Hyndman-Fan type 7 (numpy's default linear) quantile."""
    s = sorted(values)
    if not s:
        return None
    h = (len(s) - 1) * p
    lo = math.floor(h)
    if lo + 1 >= len(s):
        return s[lo]
    return s[lo] + (h - lo) * (s[lo + 1] - s[lo])


def describe(values: list[float]) -> dict | None:
    v = [x for x in values if isinstance(x, (int, float))]
    if not v:
        return None
    return {"n": len(v), "median": round(quantile(v, 0.5), 4), "p10": round(quantile(v, 0.1), 4),
            "p90": round(quantile(v, 0.9), 4), "min": round(min(v), 4), "max": round(max(v), 4)}


def bootstrap_diff(a: list[float], b: list[float], p: float, resamples: int, seed: int) -> dict:
    """quantile_p(B) - quantile_p(A) and its 95 % percentile bootstrap CI:
    each resample draws len(A) from A, then len(B) from B, with replacement."""
    rng = random.Random(seed)
    diffs = []
    for _ in range(resamples):
        ra = [rng.choice(a) for _ in a]
        rb = [rng.choice(b) for _ in b]
        diffs.append(quantile(rb, p) - quantile(ra, p))
    return {"diff": round(quantile(b, p) - quantile(a, p), 4), "ci95": [round(quantile(diffs, 0.025), 4),
                                                                        round(quantile(diffs, 0.975), 4)]}


# --------------------------------------------------------------------------
# the analysis of an export
# --------------------------------------------------------------------------


def reply_rows(doc: dict, blocks: list[dict] | None = None) -> list[dict]:
    """One row per measured reply of `blocks` (default: the registered
    blocks, without the high-load one), recomputed from the raw log lines
    and the client's chunk arrivals."""
    log = parse_talker_log(doc["log_lines"])
    rows = []
    for blk in doc["blocks"] if blocks is None else blocks:
        for r in blk["replies"]:
            entry = log.get(r["rid"])
            stalls, stall_s = client_stalls(r["chunks"])
            audio_client = sum(s for _, s in r["chunks"])
            first_delta = r["chunks"][0][0] if r["chunks"] else None
            span = (r["done_client"] - first_delta) if first_delta is not None else None
            row = {"block": blk["block"], "arm": blk["arm"], "prompt_index": r["prompt_index"], "rid": r["rid"],
                   "client_status": r["status"], "stalls": stalls, "stall_s": stall_s,
                   "first_delta": first_delta, "audio_client": round(audio_client, 4),
                   "first_delta_audio": r["chunks"][0][1] if r["chunks"] else None,
                   "rtf_client": round(audio_client / span, 4) if span and span > 0 else None,
                   "logged": entry is not None}
            if entry:
                rtf = rtf_of(entry["audio"], entry["first_audio"], entry["done"])
                row.update(status=entry["status"], first_audio=entry["first_audio"], done=entry["done"],
                           audio=entry["audio"], rtf=round(rtf, 4) if rtf is not None else None,
                           profile=entry["profile"], profile_first=entry["profile_first"])
            rows.append(row)
    return rows


def _load_values(blocks: list[dict]) -> list[float]:
    return [s[1] for blk in blocks for s in blk["load_samples"]]


def block_rows(doc: dict) -> list[dict]:
    out = []
    for blk in doc["blocks"]:
        a, b = blk["cgroup_start"], blk["cgroup_end"]
        usage = b["usage_usec"] - a["usage_usec"]
        some = b["psi_some_total"] - a["psi_some_total"]
        full = b["psi_full_total"] - a["psi_full_total"]
        out.append({"block": blk["block"], "arm": blk["arm"], "cpu_shares": blk["shares_inspected"],
                    "cpu_weight": blk["cpu_weight"], "wall_s": round(b["now"] - a["now"], 3),
                    "load1": describe([s[1] for s in blk["load_samples"]]),
                    "usage_s": round(usage / 1e6, 3), "psi_some_s": round(some / 1e6, 3),
                    "psi_full_s": round(full / 1e6, 3),
                    "some_per_usage": round(some / usage, 4) if usage > 0 else None})
    return out


def _stage_total(rows: list[dict], key: str, stage: str) -> dict | None:
    return describe([r[key][stage]["secs"] for r in rows if r.get(key) and stage in r[key]])


def summarize(doc: dict, prereg: dict) -> dict:
    rows = reply_rows(doc)
    brows = block_rows(doc)
    arms = {}
    for arm in prereg["arms"]:
        rs = [r for r in rows if r["arm"] == arm]
        bs = [b for b in doc["blocks"] if b["arm"] == arm]
        br = [b for b in brows if b["arm"] == arm]
        rtfs = [r["rtf"] for r in rs if r.get("rtf") is not None]
        usage = sum(b["usage_s"] for b in br)
        some = sum(b["psi_some_s"] for b in br)
        arms[arm] = {
            "replies": len(rs), "completed": sum(1 for r in rs if r.get("status") == "completed"),
            "logged": sum(1 for r in rs if r["logged"]), "rtf_undefined": sum(1 for r in rs if r.get("rtf") is None),
            "rtf": describe(rtfs), "rtf_client": describe([r["rtf_client"] for r in rs]),
            "first_audio": describe([r.get("first_audio") for r in rs]),
            "first_delta": describe([r["first_delta"] for r in rs]),
            "audio": describe([r.get("audio") for r in rs]),
            "stalls": sum(r["stalls"] for r in rs), "stall_s": round(sum(r["stall_s"] for r in rs), 4),
            "stages": {s: _stage_total(rs, "profile", s) for s in ("llm", "tts", "token2wav")},
            "stages_first_chunk": {s: _stage_total(rs, "profile_first", s) for s in ("llm", "tts", "token2wav")},
            "tts_ms_per_token": describe([1000 * r["profile"]["tts"]["secs"] / r["profile"]["tts"]["n"]
                                          for r in rs if r.get("profile") and r["profile"].get("tts", {}).get("n")]),
            "load1": describe(_load_values(bs)),
            "usage_s": round(usage, 3), "psi_some_s": round(some, 3),
            "psi_full_s": round(sum(b["psi_full_s"] for b in br), 3),
            "some_per_usage": round(some / usage, 4) if usage > 0 else None,
        }
    a = [r["rtf"] for r in rows if r["arm"] == "A" and r.get("rtf") is not None]
    b = [r["rtf"] for r in rows if r["arm"] == "B" and r.get("rtf") is not None]
    cmp = prereg["comparison"]
    comparison = None
    if a and b:
        pairs = []
        for k in range(0, len(doc["blocks"]) - 1, 2):
            ba, bb = doc["blocks"][k], doc["blocks"][k + 1]
            ra = [r["rtf"] for r in rows if r["block"] == ba["block"] and r.get("rtf") is not None]
            rb = [r["rtf"] for r in rows if r["block"] == bb["block"] and r.get("rtf") is not None]
            if ra and rb:
                pairs.append(round(sum(rb) / len(rb) - sum(ra) / len(ra), 4))
        comparison = {"median": bootstrap_diff(a, b, 0.5, cmp["resamples"], cmp["seed"]),
                      "p10": bootstrap_diff(a, b, 0.1, cmp["resamples"], cmp["seed"]),
                      "block_pair_mean_diffs": pairs}
    out = {"arms": arms, "blocks": brows, "comparison": comparison,
           "load1_all": describe(_load_values(doc["blocks"]))}
    if prereg["metrics"].get("first_delta_audio"):
        for arm in arms:
            arms[arm]["first_delta_audio"] = describe([r["first_delta_audio"] for r in rows if r["arm"] == arm])
    if high_load_plan(prereg):
        out["high_load"] = summarize_high_load(doc)
    return out


def high_load_rows(doc: dict) -> list[dict]:
    hl = doc.get("high_load") or {}
    return reply_rows(doc, [hl["block"]]) if hl.get("block") else []


def summarize_high_load(doc: dict) -> dict:
    """The high-load block: whether load1 reached the registered level
    before it, how long the wait was, and the block's replies."""
    hl = doc.get("high_load") or {}
    wait = hl.get("wait") or {}
    rows = high_load_rows(doc)
    blk = hl.get("block")
    return {"reached": bool(wait.get("reached")), "waited_s": wait.get("waited_s"),
            "load1_wait": describe([x[1] for x in wait.get("samples") or []]),
            "replies": len(rows), "completed": sum(1 for r in rows if r.get("status") == "completed"),
            "logged": sum(1 for r in rows if r["logged"]), "rtf_undefined": sum(1 for r in rows if r.get("rtf") is None),
            "rtf": describe([r["rtf"] for r in rows if r.get("rtf") is not None]),
            "rtf_client": describe([r["rtf_client"] for r in rows]),
            "first_audio": describe([r.get("first_audio") for r in rows]),
            "first_delta": describe([r["first_delta"] for r in rows]),
            "first_delta_audio": describe([r["first_delta_audio"] for r in rows]),
            "stalls": sum(r["stalls"] for r in rows), "stall_s": round(sum(r["stall_s"] for r in rows), 4),
            "load1": describe([s[1] for s in blk["load_samples"]]) if blk else None}


def verdict(summary: dict, prereg: dict) -> dict:
    """The pass bar, by its registered words, on arm B."""
    bar = prereg["pass_bar"]
    b = summary["arms"]["B"]
    n = prereg["order"]["replies_per_arm"]
    reasons = []
    if b["replies"] != n or b["completed"] != n:
        reasons.append(f"B completed {b['completed']} of {b['replies']} replies (registered {n})")
    if b["rtf_undefined"]:
        reasons.append(f"B has {b['rtf_undefined']} replies without a real-time factor")
    p10 = b["rtf"]["p10"] if b["rtf"] else None
    if p10 is None or p10 < bar["rtf_p10_min"]:
        reasons.append(f"B p10 rtf {p10} < {bar['rtf_p10_min']}")
    if b["stalls"] > bar["stalls_max"]:
        reasons.append(f"B has {b['stalls']} stalls (max {bar['stalls_max']})")
    d = prereg["follow_up_d"]["rtf_p10_below"]
    out = {"pass": not reasons, "reasons": reasons, "b_rtf_p10": p10, "d_indicated": p10 is None or p10 < d}
    plan = high_load_plan(prereg)
    if plan:
        h = summary["high_load"]
        n = len(plan["prompt_indices"])
        hr = []
        if h["replies"] != n or h["completed"] != n:
            hr.append(f"the high-load block completed {h['completed']} of {h['replies']} replies (registered {n})")
        if h["rtf_undefined"]:
            hr.append(f"the high-load block has {h['rtf_undefined']} replies without a real-time factor")
        hp10 = h["rtf"]["p10"] if h["rtf"] else None
        if hp10 is None or hp10 < bar["rtf_p10_min"]:
            hr.append(f"high-load p10 rtf {hp10} < {bar['rtf_p10_min']}")
        if h["stalls"] > bar["stalls_max"]:
            hr.append(f"the high-load block has {h['stalls']} stalls (max {bar['stalls_max']})")
        out["high_load"] = {"pass": not hr, "reasons": hr, "rtf_p10": hp10, "reached": h["reached"]}
    return out


def validity(doc: dict, prereg: dict) -> list[str]:
    """The registered validity conditions, from what the export recorded."""
    problems = []
    planned = plan_blocks(prereg)
    if len(doc["blocks"]) != len(planned):
        problems.append(f"{len(doc['blocks'])} blocks, registered {len(planned)}")
    ids = {doc["container_start"]["id"]}
    pairs = list(zip(doc["blocks"], planned, strict=False))
    hplan = high_load_plan(prereg)
    if hplan:
        hl = doc.get("high_load") or {}
        if not hl.get("block"):
            problems.append("no high-load block")
        else:
            pairs.append((hl["block"], hplan))
            wait = hl.get("wait") or {}
            samples = wait.get("samples") or []
            reg = prereg["high_load"]
            if not samples:
                problems.append("high-load block: no load1 samples from the wait")
            elif wait.get("reached"):
                if samples[-1][1] < reg["load1_min"]:
                    problems.append(f"high-load block: reached, but the last load1 is {samples[-1][1]}")
            elif (wait.get("waited_s") or 0) < reg["wait_max_s"]:
                problems.append(f"high-load block: started after {wait.get('waited_s')} s without reaching "
                                f"load1 {reg['load1_min']}, registered wait {reg['wait_max_s']} s")
            elif any(x[1] >= reg["load1_min"] for x in samples):
                problems.append("high-load block: the wait saw the registered load1 but did not start")
    want = prereg["talker"].get("health_settings") or {}
    for blk, plan in pairs:
        tag = f"block {blk['block']}"
        settings = blk["health_before"].get("settings") or {}
        for k, v in want.items():
            if settings.get(k) != v:
                problems.append(f"{tag}: health settings {k} {settings.get(k)!r}, registered {v!r}")
        if blk["arm"] != plan["arm"] or blk["block"] != plan["block"]:
            problems.append(f"{tag}: arm {blk['arm']}, registered {plan['arm']}")
        if blk["shares_inspected"] != plan["cpu_shares"]:
            problems.append(f"{tag}: inspected cpu-shares {blk['shares_inspected']}, registered {plan['cpu_shares']}")
        if [r["prompt_index"] for r in blk["replies"]] != plan["prompt_indices"]:
            problems.append(f"{tag}: prompts {[r['prompt_index'] for r in blk['replies']]}, "
                            f"registered {plan['prompt_indices']}")
        if not blk["lock_held_by_driver"]:
            problems.append(f"{tag}: the driver did not hold the gpu2 lock")
        if blk["health_before"].get("clients") != 0:
            problems.append(f"{tag}: health clients {blk['health_before'].get('clients')} before the block")
        if blk["health_before"].get("sources") != prereg["talker"]["sources"]:
            problems.append(f"{tag}: talker sources {blk['health_before'].get('sources')}")
        if blk["clients_max"] > 1:
            problems.append(f"{tag}: {blk['clients_max']} clients during the block")
        ids.add(blk["cgroup_start"]["id"])
        ids.add(blk["cgroup_end"]["id"])
        if blk["cgroup_start"]["started"] != doc["container_start"]["started"]:
            problems.append(f"{tag}: the container restarted")
    ids.add(doc["final"]["id"])
    if len(ids) != 1:
        problems.append(f"the container changed during the run: {sorted(ids)}")
    if doc["final"]["shares"] != FINAL_SHARES:
        problems.append(f"final cpu-shares {doc['final']['shares']}, must be {FINAL_SHARES}")
    return problems


# --------------------------------------------------------------------------
# the markdown
# --------------------------------------------------------------------------


def _f(v, nd=2) -> str:
    return "-" if v is None else f"{v:.{nd}f}"


def _d(d: dict | None, nd=2) -> str:
    if not d:
        return "-"
    return f"{_f(d['median'], nd)} (p10 {_f(d['p10'], nd)}, p90 {_f(d['p90'], nd)})"


def render_md(doc: dict) -> str:
    s, v, pre = doc["summary"], doc["verdict"], doc["prereg"]
    A, B = s["arms"]["A"], s["arms"]["B"]
    cmp = s["comparison"] or {}
    lines = [
        "# " + pre.get("title", "gpu-server-002 talker: --cpu-shares 1024 (A) against 8192 (B), under CI load"),
        "",
        f"- **Verdict: {'PASS' if v['pass'] else 'FAIL'}** against the pre-registered bar: "
        f"{pre['pass_bar']['text']}.",
    ]
    lines += [f"  - {r}" for r in v["reasons"]]
    if "high_load" in v:
        hv, hs = v["high_load"], s["high_load"]
        lines.append(f"- **High-load block: {'PASS' if hv['pass'] else 'FAIL'}** by the same bar, judged "
                     f"separately; load1 {'reached' if hs['reached'] else 'did not reach'} "
                     f"{pre['high_load']['load1_min']} before it (waited {_f(hs['waited_s'], 0)} s).")
        lines += [f"  - {r}" for r in hv["reasons"]]
    lines += [
        f"- D (the chunk schedule) indicated: {'yes' if v['d_indicated'] else 'no'} "
        f"(B's p10 rtf {_f(v['b_rtf_p10'])}, the registered trigger is below "
        f"{pre['follow_up_d']['rtf_p10_below']}); reported, not built.",
        f"- Valid: {'yes' if not doc['validity'] else 'no'}"
        + ("" if not doc["validity"] else ": " + "; ".join(doc["validity"])),
        f"- Pre-registration: `{prereg_rel(doc)}`, commit {doc['prereg_commit']}, sha256 {doc['prereg_sha256'][:12]}.",
        f"- Run: {doc['started']} to {doc['ended']}, client {doc['client_host']}, talker "
        f"{pre['talker']['host']} (sources {', '.join(f'{k} {h}' for k, h in pre['talker']['sources'].items())}, "
        f"TALKER_PROFILE=1), container {doc['container_start']['id'][:12]} started "
        f"{doc['container_start']['started']}.",
        f"- gpu-server-002 load1 over the run: {_d(s['load1_all'], 1)}, "
        f"{s['load1_all']['n'] if s['load1_all'] else 0} samples every 5 s.",
        f"- Final `--cpu-shares`: {doc['final']['shares']} (cpu.weight {doc['final']['weight']}).",
        "",
        "## The arms",
        "",
        "| | A (1024) | B (8192) |",
        "| --- | --- | --- |",
        f"| replies completed | {A['completed']} of {A['replies']} | {B['completed']} of {B['replies']} |",
        f"| rtf median (p10, p90) | {_d(A['rtf'])} | {_d(B['rtf'])} |",
        f"| rtf min | {_f(A['rtf'] and A['rtf']['min'])} | {_f(B['rtf'] and B['rtf']['min'])} |",
        f"| client rtf median (p10, p90) | {_d(A['rtf_client'])} | {_d(B['rtf_client'])} |",
        f"| first audio, talker log, s | {_d(A['first_audio'])} | {_d(B['first_audio'])} |",
        f"| first audio delta, client, s | {_d(A['first_delta'])} | {_d(B['first_delta'])} |",
        f"| reply audio, s | {_d(A['audio'])} | {_d(B['audio'])} |",
    ]
    if "first_delta_audio" in A:
        lines.append(f"| first delta audio, s | {_d(A['first_delta_audio'])} | {_d(B['first_delta_audio'])} |")
    lines += [
        f"| stalls (s) | {A['stalls']} ({_f(A['stall_s'])}) | {B['stalls']} ({_f(B['stall_s'])}) |",
        f"| load1 during the arm's blocks | {_d(A['load1'], 1)} | {_d(B['load1'], 1)} |",
        f"| talker CPU, s | {_f(A['usage_s'], 1)} | {_f(B['usage_s'], 1)} |",
        f"| cpu.pressure some, s | {_f(A['psi_some_s'], 1)} | {_f(B['psi_some_s'], 1)} |",
        f"| cpu.pressure full, s | {_f(A['psi_full_s'], 1)} | {_f(B['psi_full_s'], 1)} |",
        f"| some / CPU used | {_f(A['some_per_usage'])} | {_f(B['some_per_usage'])} |",
        "",
        "## A against B (B - A, 95 % bootstrap CI)",
        "",
    ]
    if cmp:
        lines += [
            f"- median rtf: {_f(cmp['median']['diff'])} [{_f(cmp['median']['ci95'][0])}, "
            f"{_f(cmp['median']['ci95'][1])}]",
            f"- p10 rtf: {_f(cmp['p10']['diff'])} [{_f(cmp['p10']['ci95'][0])}, {_f(cmp['p10']['ci95'][1])}]",
            f"- block-pair differences of mean rtf: {', '.join(_f(x) for x in cmp['block_pair_mean_diffs'])}",
        ]
    else:
        lines.append("- not computed: an arm has no real-time factor")
    lines += [
        "",
        "## Stage split (TALKER_PROFILE=1, seconds per reply, CUDA-synchronized)",
        "",
        "| stage | A whole reply | B whole reply | A to first chunk | B to first chunk |",
        "| --- | --- | --- | --- | --- |",
    ]
    for st in ("llm", "tts", "token2wav"):
        lines.append(f"| {st} | {_d(A['stages'][st])} | {_d(B['stages'][st])} | "
                     f"{_d(A['stages_first_chunk'][st], 3)} | {_d(B['stages_first_chunk'][st], 3)} |")
    lines += [
        f"| tts ms per audio token | {_d(A['tts_ms_per_token'], 1)} | {_d(B['tts_ms_per_token'], 1)} | | |",
        "",
        "## Blocks",
        "",
        "| block | arm | cpu.weight | wall s | load1 median (min-max) | CPU s | some s | full s | some/CPU |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for b in s["blocks"]:
        ld = b["load1"]
        lines.append(f"| {b['block']} | {b['arm']} | {b['cpu_weight']} | {_f(b['wall_s'], 1)} | "
                     f"{_f(ld and ld['median'], 1)} ({_f(ld and ld['min'], 1)}-{_f(ld and ld['max'], 1)}) | "
                     f"{_f(b['usage_s'], 1)} | {_f(b['psi_some_s'], 1)} | {_f(b['psi_full_s'], 1)} | "
                     f"{_f(b['some_per_usage'])} |")
    lines += [
        "",
        "## Replies",
        "",
        "| block | arm | prompt | first audio s | done s | audio s | rtf | client rtf | stalls |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for r in reply_rows(doc) + (high_load_rows(doc) if "high_load" in s else []):
        lines.append(f"| {r['block']} | {r['arm']} | {r['prompt_index']} | {_f(r.get('first_audio'))} | "
                     f"{_f(r.get('done'))} | {_f(r.get('audio'))} | {_f(r.get('rtf'))} | {_f(r['rtf_client'])} | "
                     f"{r['stalls']} |")
    if "high_load" in s:
        h = s["high_load"]
        lines += [
            "",
            "## The high-load block",
            "",
            f"- Registered: {pre['high_load']['text']}",
            f"- load1 while waiting: {_d(h['load1_wait'], 1)}; reached {pre['high_load']['load1_min']}: "
            f"{'yes' if h['reached'] else 'no'}; waited {_f(h['waited_s'], 0)} s.",
            f"- load1 during the block: {_d(h['load1'], 1)}.",
            f"- replies completed {h['completed']} of {h['replies']}; rtf {_d(h['rtf'])}; client rtf "
            f"{_d(h['rtf_client'])}; first audio {_d(h['first_audio'])} s; first delta audio "
            f"{_d(h['first_delta_audio'])} s; stalls {h['stalls']} ({_f(h['stall_s'])} s).",
        ]
    lines += ["", GENERATED_END, ""]
    return "\n".join(lines)


# --------------------------------------------------------------------------
# gpu-server-002 (read-only, except the registered --cpu-shares change)
# --------------------------------------------------------------------------

PROBE = r"""set -e
set -- $(docker inspect -f '{{.Id}} {{.HostConfig.CpuShares}} {{.State.StartedAt}}' voice-talker)
d=/sys/fs/cgroup/system.slice/docker-$1.scope
echo "id $1"; echo "shares $2"; echo "started $3"
echo "weight $(cat $d/cpu.weight)"
sed 's/^/psi /' $d/cpu.pressure
grep '^usage_usec ' $d/cpu.stat
echo "load $(cat /proc/loadavg)"
echo "now $(date +%s.%N)"
"""


def parse_probe(out: str) -> dict:
    r: dict = {}
    for line in out.splitlines():
        k, _, rest = line.partition(" ")
        if k == "id":
            r["id"] = rest.strip()
        elif k == "shares":
            r["shares"] = int(rest)
        elif k == "started":
            r["started"] = rest.strip()
        elif k == "weight":
            r["weight"] = int(rest)
        elif k == "psi":
            kind, *fields = rest.split()
            r[f"psi_{kind}_total"] = int(dict(f.split("=") for f in fields)["total"])
        elif k == "usage_usec":
            r["usage_usec"] = int(rest)
        elif k == "load":
            r["load"] = [float(x) for x in rest.split()[:3]]
        elif k == "now":
            r["now"] = float(rest)
    need = {"id", "shares", "started", "weight", "psi_some_total", "psi_full_total", "usage_usec", "load", "now"}
    if need - r.keys():
        raise ValueError(f"probe output lacks {sorted(need - r.keys())}: {out[:300]!r}")
    return r


def ssh(host: str, cmd: str, timeout: float = 30) -> str:
    r = subprocess.run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", host, cmd],
                       capture_output=True, text=True, timeout=timeout)
    if r.returncode != 0:
        raise RuntimeError(f"ssh {host} failed ({r.returncode}): {r.stderr.strip()[:300]}")
    return r.stdout


def probe(host: str) -> dict:
    return parse_probe(ssh(host, PROBE))


def set_shares(host: str, n: int) -> dict:
    """The one registered change: docker update --cpu-shares N (no restart). Returns the probe after it."""
    if n not in ALLOWED_SHARES:
        raise ValueError(f"cpu-shares {n} is not registered")
    ssh(host, f"docker update --cpu-shares {int(n)} voice-talker")
    p = probe(host)
    if p["shares"] != n:
        raise RuntimeError(f"cpu-shares is {p['shares']} after setting {n}")
    return p


def lock_held_by_driver() -> tuple[bool, str]:
    try:
        owner = LOCK_OWNER.read_text().strip().splitlines()[0]
    except (OSError, IndexError):
        owner = ""
    return LOCK.is_dir() and owner.startswith("voice-campaign") and "driver holds" in owner, owner


def health(url: str) -> dict:
    # The inference node's key, when this host has one (IN-AREQ9; keys/inference_node_key.py).
    with urllib.request.urlopen(urllib.request.Request(url, headers=auth_headers(url)), timeout=10) as r:
        return json.loads(r.read())


# --------------------------------------------------------------------------
# the run
# --------------------------------------------------------------------------


async def one_reply(ws, events: asyncio.Queue, prompt: str) -> dict:
    """Ask `prompt` as a text user item and read the reply until response.done
    (first_audio.one_reply's protocol; the audio is counted, not kept)."""
    await ws.send(json.dumps({"type": "conversation.item.create", "item": {
        "type": "message", "role": "user", "content": [{"type": "input_text", "text": prompt}]}}))
    t0 = time.monotonic()
    await ws.send(json.dumps({"type": "response.create"}))
    r = {"prompt": prompt, "chunks": [], "text": "", "status": None, "rid": None}
    while True:
        ev = await asyncio.wait_for(events.get(), 180)
        t = ev["_t"] - t0
        if ev["type"] == "response.created":
            r["rid"] = ev["response"]["id"]
        elif ev["type"] == "response.audio_transcript.delta":
            r["text"] += ev["delta"]
        elif ev["type"] == "response.audio.delta":
            n = len(base64.b64decode(ev["delta"])) // 2
            r["chunks"].append([round(t, 4), round(n / SR, 5)])
        elif ev["type"] == "response.done":
            r["done_client"] = round(t, 4)
            r["status"] = ev["response"]["status"]
            r["rid"] = ev["response"]["id"]
            break
        elif ev["type"] == "error":
            r.setdefault("errors", []).append(ev["error"])
    return r


async def sample_load(host: str, out: list) -> None:
    """gpu-server-002's load average every 5 s, until cancelled (kills only its own ssh)."""
    proc = await asyncio.create_subprocess_exec(
        "ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", host,
        'while :; do echo "$(date +%s.%N) $(cut -d" " -f1-3 /proc/loadavg)"; sleep 5; done',
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL)
    try:
        while True:
            line = await proc.stdout.readline()
            if not line:
                return
            f = line.decode().split()
            if len(f) == 4:
                out.append([float(f[0]), float(f[1]), float(f[2]), float(f[3])])
    finally:
        if proc.returncode is None:
            proc.terminate()
            await proc.wait()


async def run_block(args, plan: dict, prompts: list[str], instructions: str, warmup: str) -> dict:
    import websockets  # noqa: PLC0415  (only the run needs it)

    held, owner = lock_held_by_driver()
    if not held:
        raise SystemExit(f"stopping before block {plan['block']}: the driver does not hold the gpu2 lock ({owner!r})")
    p = set_shares(args.host, plan["cpu_shares"])
    h = health(args.health)
    blk = {"block": plan["block"], "arm": plan["arm"], "lock_held_by_driver": held, "lock_owner": owner,
           "health_before": h, "shares_inspected": p["shares"], "cpu_weight": p["weight"], "replies": []}
    if h.get("clients") != 0:
        raise SystemExit(f"stopping before block {plan['block']}: talker health {h}")
    clients_max = 0
    samples: list = []
    sampler = asyncio.create_task(sample_load(args.host, samples))
    await asyncio.sleep(0.5)
    blk["cgroup_start"] = probe(args.host)
    # The inference node's key on the upgrade, when this host has one (IN-AREQ9; keys/inference_node_key.py).
    async with websockets.connect(args.talker, max_size=32 * 1024 * 1024, open_timeout=30,
                                  additional_headers=auth_headers(args.talker)) as ws:
        events: asyncio.Queue = asyncio.Queue()

        async def read():
            nonlocal clients_max
            async for raw in ws:
                ev = json.loads(raw)
                ev["_t"] = time.monotonic()
                n = ev.get("clients") if ev["type"] == "x.talker.clients" else (ev.get("session") or {}).get(
                    "x_clients")
                if isinstance(n, int):
                    clients_max = max(clients_max, n)
                await events.put(ev)

        reader = asyncio.create_task(read())
        await ws.send(json.dumps({"type": "session.update", "session": {
            "instructions": instructions, "turn_detection": None, "modalities": ["audio", "text"]}}))
        blk["warmup"] = await one_reply(ws, events, warmup)
        blk["warmup"].pop("chunks")
        for idx in plan["prompt_indices"]:
            r = await one_reply(ws, events, prompts[idx])
            r["prompt_index"] = idx
            blk["replies"].append(r)
            print(f"  block {plan['block']} {plan['arm']} [{idx}] {r['status']} audio "
                  f"{sum(s for _, s in r['chunks']):.2f}s done {r.get('done_client')}s :: {r['text'][:50]!r}",
                  flush=True)
        reader.cancel()
    blk["cgroup_end"] = probe(args.host)
    sampler.cancel()
    try:
        await sampler
    except asyncio.CancelledError:
        pass
    blk["load_samples"] = samples
    blk["clients_max"] = clients_max
    return blk


def load1(host: str) -> float:
    """gpu-server-002's 1-minute load average (read-only)."""
    return float(ssh(host, "cut -d' ' -f1 /proc/loadavg").split()[0])


async def wait_for_load(host: str, reg: dict) -> dict:
    """The registered wait before the high-load block: load1 every `poll_s`
    seconds until it reaches `load1_min` or `wait_max_s` has passed."""
    t0 = time.time()
    samples, reached = [], False
    while True:
        value = load1(host)
        samples.append([round(time.time(), 3), value])
        print(f"  high-load wait: load1 {value} after {time.time() - t0:.0f} s", flush=True)
        if value >= reg["load1_min"]:
            reached = True
            break
        if time.time() - t0 >= reg["wait_max_s"]:
            break
        await asyncio.sleep(reg["poll_s"])
    return {"started": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(t0)), "samples": samples,
            "reached": reached, "waited_s": round(time.time() - t0, 1)}


async def run(args) -> dict:
    prereg, sha = load_prereg(PREREG_FILES[args.prereg])
    prompts, instructions = fixture_prompts()
    plan = plan_blocks(prereg)
    start = probe(args.host)
    doc = {"schema": SCHEMA, "prereg": prereg, "prereg_sha256": sha, "prereg_commit": args.prereg_commit,
           "prereg_path": args.prereg,
           "client_host": args.client_host, "started": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
           "container_start": start, "blocks": []}
    try:
        for p in plan:
            doc["blocks"].append(await run_block(args, p, prompts, instructions, prereg["prompts"]["warmup"]))
        hplan = high_load_plan(prereg)
        if hplan:
            doc["high_load"] = {"wait": await wait_for_load(args.host, prereg["high_load"])}
            doc["high_load"]["block"] = await run_block(args, hplan, prompts, instructions,
                                                        prereg["prompts"]["warmup"])
    finally:
        doc["final"] = set_shares(args.host, FINAL_SHARES)
        doc["ended"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
        print(f"final cpu-shares {doc['final']['shares']} (weight {doc['final']['weight']})", flush=True)
    raw = ssh(args.host, f"docker logs --since {int(start['now']) - 5} voice-talker 2>&1", timeout=60)
    doc["log_lines"] = [ln for ln in raw.splitlines() if is_evidence_line(ln)]
    return doc


def finish(doc: dict) -> dict:
    """Add the recomputable parts: the summary, the verdict and validity."""
    prereg = doc["prereg"]
    doc["summary"] = summarize(doc, prereg)
    doc["verdict"] = verdict(doc["summary"], prereg)
    doc["validity"] = validity(doc, prereg)
    return doc


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--export", type=Path, required=True, help="results/<stem>: writes <stem>.json and <stem>.md")
    ap.add_argument("--prereg-commit", required=True, help="the commit that registered the prereg")
    ap.add_argument("--prereg", default=PREREG_REL, choices=sorted(PREREG_FILES),
                    help="the pre-registration to run (repo-relative path; default the first A/B's)")
    ap.add_argument("--talker", default="ws://gpu-server-002.home.arpa:8770/v1/realtime")
    ap.add_argument("--health", default="http://gpu-server-002.home.arpa:8770/health")
    ap.add_argument("--host", default="gpu-server-002")
    ap.add_argument("--client-host", default="m4")
    args = ap.parse_args(argv)
    doc = finish(asyncio.run(run(args)))
    args.export.parent.mkdir(parents=True, exist_ok=True)
    args.export.with_suffix(".json").write_text(json.dumps(doc, indent=1) + "\n")
    args.export.with_suffix(".md").write_text(render_md(doc))
    print(json.dumps({"verdict": doc["verdict"], "validity": doc["validity"]}, indent=1))
    return 0 if not doc["validity"] else 1


if __name__ == "__main__":
    sys.exit(main())
