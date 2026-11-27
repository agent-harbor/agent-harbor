#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Scoring for the MiniCPM-o speech-decoder (TTS) serving spike
(tts_decode_spike.py; the bar is pre-registered in prereg.json).

    python3 spike_analysis.py export <work>/spike-raw.json --prereg-commit <sha> \\
        --out results/<date>-tts-decode-spike.json

`export` reads the raw record the GPU run wrote (one entry per run: the
capture, v0, v1_cold, v2_cold, v1_warm, v2_warm), adds the summary and the
verdict computed here, and writes the export and its markdown beside it.
check_spike_results.py recomputes both from the raw runs with these same
functions, so an export whose figures were edited fails the check.

The figures, as prereg.json's "metrics" defines them:
- step times: every timed TTS forward step and its token choice, pooled
  over the 20 timed replays of a run (the eager t == 0 prefill steps
  included); median, p10 and p90 (nearest rank, first_audio.py's _stats);
- load: a replay is "loaded" when gpu-server-002's load1 was >= the bar's
  p90_load1_min both before and after it; the p90 criterion is judged on the
  loaded replays' steps, or on all of them (verdict pass_load_not_reached)
  when none was loaded;
- greedy equality: a prompt counts when the variant's whole token sequence
  equals variant 0's;
- extra peak memory: the larger of the reserved and the allocated peak
  differences between variant 2's measured run and variant 0's;
- compile time: the wall time of the measured run's untimed warm-up replay.

Standard library only (it runs on m4 and in the tests, without torch).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import statistics
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
PREREG = HERE / "prereg.json"
PREREG_REPO_PATH = "PoC/voice-mode/talker/spike/prereg.json"

RAW_SCHEMA = "vuc-spike-tts-decode-raw/1"
SCHEMA = "vuc-spike-tts-decode/1"
STAGES = ("capture", "v0", "v1_cold", "v2_cold", "v1_warm", "v2_warm")
VARIANT_STAGES = STAGES[1:]
VERDICTS = ("pass", "pass_load_not_reached", "fail", "invalid")
# (key in a run record, key in prereg.json "model"): the source files every
# variant run must have loaded.
SOURCE_HASHES = (("modeling_sha256", "modeling_minicpmo_sha256"), ("utils_sha256", "utils_sha256"),
                 ("minicpm_py_sha256", "minicpm_py_sha256"))


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def load_prereg(path: Path = PREREG) -> tuple[dict, str]:
    """prereg.json and the sha256 of its bytes."""
    data = path.read_bytes()
    return json.loads(data), sha256_bytes(data)


def quantile(values: list[float], q: float) -> float:
    """The nearest-rank value at index round(q * (n - 1)) of the sorted
    values (first_audio.py's p90, generalised)."""
    s = sorted(values)
    if not s:
        raise ValueError("quantile of no values")
    return s[min(len(s) - 1, int(round(q * (len(s) - 1))))]


def stats(values: list[float]) -> dict | None:
    """Median, p10, p90, min, max, mean and count, rounded to 4 decimals; None for no values."""
    vals = [float(v) for v in values if isinstance(v, (int, float))]
    if not vals:
        return None
    return {"n": len(vals), "median": round(statistics.median(vals), 4), "p10": round(quantile(vals, 0.1), 4),
            "p90": round(quantile(vals, 0.9), 4), "min": round(min(vals), 4), "max": round(max(vals), 4),
            "mean": round(statistics.fmean(vals), 4)}


def replay_steps(reply: dict) -> list[float]:
    """Every timed step of one replay: its prefill and its decode steps."""
    return list(reply.get("prefill_ms") or []) + list(reply.get("decode_ms") or [])


def is_loaded(reply: dict, load_min: float) -> bool:
    """Both load1 samples of a replay at or above `load_min`."""
    before, after = reply.get("load1_before"), reply.get("load1_after")
    return isinstance(before, (int, float)) and isinstance(after, (int, float)) and min(before, after) >= load_min


def variant_summary(run: dict, load_min: float) -> dict:
    """The figures of one variant run (prereg.json "metrics")."""
    replies = run.get("replies") or []
    steps = [ms for r in replies for ms in replay_steps(r)]
    decode = [ms for r in replies for ms in (r.get("decode_ms") or [])]
    prefill = [ms for r in replies for ms in (r.get("prefill_ms") or [])]
    loaded = [r for r in replies if is_loaded(r, load_min)]
    tokens = sum(len(r.get("tokens") or []) for r in replies)
    loads = [v for r in replies for v in (r.get("load1_before"), r.get("load1_after")) if isinstance(v, (int, float))]
    prof = run.get("profile") or {}
    n_prof = prof.get("decode_steps") or 0

    def per_step(key):
        v = prof.get(key)
        return round(v / n_prof, 2) if isinstance(v, (int, float)) and n_prof else None

    mem = run.get("memory") or {}
    return {
        "replies": len(replies),
        "steps": stats(steps),
        "decode_steps": stats(decode),
        "prefill_steps": stats(prefill),
        "loaded_replies": len(loaded),
        "loaded_steps": stats([ms for r in loaded for ms in replay_steps(r)]),
        "tokens": tokens,
        "tts_ms_per_token": round(sum(steps) / tokens, 4) if tokens else None,
        "load1": stats(loads),
        "overflows": sum(1 for r in replies if r.get("overflow")),
        "kernels_per_step": per_step("cuda_kernels"),
        "launch_calls_per_step": per_step("launch_calls"),
        "graph_launches_per_step": per_step("graph_launches"),
        "profiled_steps": n_prof,
        "peak_allocated": mem.get("peak_allocated"),
        "peak_reserved": mem.get("peak_reserved"),
        "compile_s": (run.get("warmup") or {}).get("wall_s"),
    }


def tokens_by_prompt(run: dict) -> list:
    return [r.get("tokens") for r in sorted(run.get("replies") or [], key=lambda r: r.get("index", -1))]


def equal_count(a: dict, b: dict) -> int:
    """Prompts whose whole token sequence is the same in runs a and b."""
    ta, tb = tokens_by_prompt(a), tokens_by_prompt(b)
    if len(ta) != len(tb):
        return 0
    return sum(1 for x, y in zip(ta, tb) if x is not None and x == y)


def summarize(runs: dict, prereg: dict) -> dict:
    load_min = prereg["bar"]["p90_load1_min"]
    variants = {s: variant_summary(runs[s], load_min) for s in VARIANT_STAGES if s in runs}
    measured = prereg["runs"]["measured"]
    v0 = runs.get(measured["0"]) or {}
    equal = {k: equal_count(runs.get(st) or {}, v0) for k, st in measured.items() if k != "0"}
    s0, s2 = variants.get(measured["0"]) or {}, variants.get(measured["2"]) or {}
    extra = None
    if all(isinstance(s.get(k), int) for s in (s0, s2) for k in ("peak_allocated", "peak_reserved")):
        extra = max(s2["peak_reserved"] - s0["peak_reserved"], s2["peak_allocated"] - s0["peak_allocated"])
    return {"variants": variants, "measured": dict(measured), "equal_to_eager": equal,
            "v0_equal_to_capture": equal_count(v0, runs.get("capture") or {}), "extra_peak_bytes": extra}


def validity_problems(runs: dict, prereg: dict, summary: dict) -> list[str]:
    """Each prereg.json "validity" condition that does not hold, plus a
    missing run or prompt mismatch (any of them makes the verdict invalid)."""
    problems = []
    for s in STAGES:
        if s not in runs:
            problems.append(f"run {s} is missing")
    prompts = prereg["conversation"]["prompts"]
    shas = set()
    for s, run in runs.items():
        if run.get("error"):
            problems.append(f"run {s} failed: {run['error']}")
        if run.get("prompts") != prompts:
            problems.append(f"run {s} did not use the pre-registered prompts")
        shas.add(run.get("conditions_sha256"))
        replies = run.get("replies") or []
        if sorted(r.get("index") for r in replies) != list(range(len(prompts))):
            problems.append(f"run {s} has {len(replies)} replies, not one per prompt")
        for r in replies:
            if r.get("prompt") != (prompts[r["index"]] if isinstance(r.get("index"), int)
                                   and 0 <= r["index"] < len(prompts) else None):
                problems.append(f"run {s} reply {r.get('index')} is not its pre-registered prompt")
            if not r.get("tokens"):
                problems.append(f"run {s} reply {r.get('index')} produced no speech tokens")
        if s != "capture":
            if not (run.get("selfcheck") or {}).get("rep_penalty_equal"):
                problems.append(f"run {s}: the fixed-buffer repetition penalty self-check did not pass")
            for k, pk in SOURCE_HASHES:
                want = prereg["model"][pk]
                if run.get(k) != want:
                    problems.append(f"run {s}: {k} {str(run.get(k))[:12]} is not the pre-registered {want[:12]}")
    if len(shas) != 1 or None in shas:
        problems.append("the runs did not all replay one conditions file")
    n = len(prompts)
    if summary["v0_equal_to_capture"] != n:
        problems.append(f"variant 0 equals the remote loop's tokens on {summary['v0_equal_to_capture']} of {n} "
                        "prompts: the eager replay is not the remote code's")
    v2 = summary["variants"].get(prereg["runs"]["measured"]["2"]) or {}
    g = v2.get("graph_launches_per_step")
    if not (isinstance(g, (int, float)) and g >= 1):
        problems.append(f"variant 2 replayed {g} CUDA graphs per profiled decode step (needs >= 1)")
    return problems


def verdict(runs: dict, prereg: dict, summary: dict) -> dict:
    """The pre-registered verdict (prereg.json "verdicts") with each criterion's value, limit and outcome."""
    bar, fb = prereg["bar"], prereg["fallback"]
    measured = prereg["runs"]["measured"]
    v2 = summary["variants"].get(measured[bar["variant"]]) or {}
    v1 = summary["variants"].get(measured[fb["variant"]]) or {}
    steps2 = v2.get("steps") or {}
    load_reached = bool(v2.get("loaded_replies"))
    p90_pool = (v2.get("loaded_steps") if load_reached else steps2) or {}
    n = len(prereg["conversation"]["prompts"])

    def crit(value, limit, ok):
        return {"value": value, "limit": limit, "ok": bool(ok)}

    def le(value, limit):
        return crit(value, limit, isinstance(value, (int, float)) and value <= limit)

    criteria = {
        "median_step_ms": le(steps2.get("median"), bar["median_step_ms_max"]),
        "p90_step_ms": le(p90_pool.get("p90"), bar["p90_step_ms_max"]),
        "greedy_equal_prompts": crit(summary["equal_to_eager"].get(bar["variant"]), bar["greedy_equal_prompts_min"],
                                     (summary["equal_to_eager"].get(bar["variant"]) or 0)
                                     >= bar["greedy_equal_prompts_min"]),
        "extra_peak_bytes": le(summary["extra_peak_bytes"], bar["extra_peak_bytes_max"]),
        "warm_compile_s": le(v2.get("compile_s"), bar["warm_compile_s_max"]),
    }
    problems = validity_problems(runs, prereg, summary)
    if n < bar["greedy_equal_prompts_min"]:
        problems.append(f"{n} prompts cannot reach the bar's {bar['greedy_equal_prompts_min']}")
    if problems:
        v = "invalid"
    elif not all(c["ok"] for c in criteria.values()):
        v = "fail"
    else:
        v = "pass" if load_reached else "pass_load_not_reached"
    m1 = (v1.get("steps") or {}).get("median")
    fallback = {"variant": fb["variant"], "median_step_ms": m1, "limit": fb["median_step_ms_max"],
                "reached": isinstance(m1, (int, float)) and m1 <= fb["median_step_ms_max"]}
    return {"verdict": v, "criteria": criteria, "load_reached": load_reached,
            "p90_judged_on": "loaded replies" if load_reached else "all replies", "validity_problems": problems,
            "fallback": fallback}


def build_export(raw: dict, prereg: dict, prereg_sha: str, prereg_commit: str) -> dict:
    runs = raw.get("runs") or {}
    summary = summarize(runs, prereg)
    return {"schema": SCHEMA, "raw_schema": raw.get("schema"),
            "prereg": {"path": PREREG_REPO_PATH, "sha256": prereg_sha, "commit": prereg_commit,
                       "raw_prereg_sha256": raw.get("prereg_sha256")},
            "bar": prereg["bar"], "fallback": prereg["fallback"], "host": raw.get("host"),
            "started": raw.get("started"), "finished": raw.get("finished"), "runs": runs,
            "summary": summary, "verdict": verdict(runs, prereg, summary)}


def _ms(v):
    return f"{v:.2f}" if isinstance(v, (int, float)) else "n/a"


def _gb(v):
    return f"{v / 1e9:.2f}" if isinstance(v, (int, float)) else "n/a"


def markdown(doc: dict) -> str:
    """The results page: the verdict, the criteria, and a row per run."""
    v = doc["verdict"]
    s = doc["summary"]
    lines = [
        "# MiniCPM-o speech-decoder (TTS) serving spike: results",
        "",
        "<!-- cspell:ignore minicpm prereg cudagraph -->",
        "",
        f"Pre-registration: `{doc['prereg']['path']}` at commit `{doc['prereg']['commit']}` "
        f"(sha256 `{doc['prereg']['sha256'][:16]}`). Host: {doc.get('host')}; started {doc.get('started')}, "
        f"finished {doc.get('finished')}.",
        "",
        f"Verdict: {v['verdict']}",
        "",
        f"The p90 is judged on {v['p90_judged_on']}"
        + ("" if v["load_reached"] else "; no replay of variant 2 ran at load1 >= 30") + ".",
        "",
        "| criterion | value | limit | holds |",
        "| --- | --- | --- | --- |",
    ]
    for name, c in v["criteria"].items():
        lines.append(f"| {name} | {c['value']} | {c['limit']} | {'yes' if c['ok'] else 'no'} |")
    fb = v["fallback"]
    lines += ["", f"Fallback: variant {fb['variant']} median {_ms(fb['median_step_ms'])} ms per step "
              f"(limit {fb['limit']}): {'reached' if fb['reached'] else 'not reached'}.", ""]
    if v["validity_problems"]:
        lines += ["Validity problems:", ""] + [f"- {p}" for p in v["validity_problems"]] + [""]
    lines += [
        "| run | median ms | p10 | p90 | decode median | prefill median | ms/token | tokens | loaded replies | "
        "load1 median | kernels/step | launches/step | graphs/step | peak alloc GB | peak reserved GB | warm-up s |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for stage, x in s["variants"].items():
        st, de, pr, ld = (x.get(k) or {} for k in ("steps", "decode_steps", "prefill_steps", "load1"))
        lines.append(
            f"| {stage} | {_ms(st.get('median'))} | {_ms(st.get('p10'))} | {_ms(st.get('p90'))} | "
            f"{_ms(de.get('median'))} | {_ms(pr.get('median'))} | {_ms(x.get('tts_ms_per_token'))} | {x['tokens']} | "
            f"{x['loaded_replies']} | {_ms(ld.get('median'))} | {x.get('kernels_per_step')} | "
            f"{x.get('launch_calls_per_step')} | {x.get('graph_launches_per_step')} | {_gb(x.get('peak_allocated'))} | "
            f"{_gb(x.get('peak_reserved'))} | {_ms(x.get('compile_s'))} |")
    lines += ["", f"Greedy tokens equal to variant 0: {s['equal_to_eager']}; variant 0 equal to the remote loop: "
              f"{s['v0_equal_to_capture']}. Extra peak memory of variant 2: {_gb(s['extra_peak_bytes'])} GB.", ""]
    return "\n".join(lines)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    ex = sub.add_parser("export", help="raw record -> export JSON + markdown")
    ex.add_argument("raw", type=Path)
    ex.add_argument("--prereg-commit", required=True)
    ex.add_argument("--out", type=Path, required=True)
    args = ap.parse_args(argv)
    prereg, sha = load_prereg()
    raw = json.loads(args.raw.read_text())
    if raw.get("prereg_sha256") != sha:
        print(f"the raw record was made with prereg sha256 {raw.get('prereg_sha256')}, not this prereg.json's {sha}",
              file=sys.stderr)
        return 1
    doc = build_export(raw, prereg, sha, args.prereg_commit)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(doc, indent=1) + "\n")
    args.out.with_suffix(".md").write_text(markdown(doc))
    print(json.dumps({"verdict": doc["verdict"]["verdict"], "criteria": doc["verdict"]["criteria"],
                      "fallback": doc["verdict"]["fallback"]}, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
