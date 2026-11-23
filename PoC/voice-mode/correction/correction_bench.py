#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-T2 to VUC-T5: each correction strategy alone against VUC-T1's baseline
(milestones/2026-11-21-Voice-Use-Cases.milestones.org; Voice-Transcription.md
§ Stage 2 and § Measurements). Everything here follows preregistration.md.

    python3 correction_bench.py t2 --export results/<date>-m4-t2
    python3 correction_bench.py t2 --add-latency-run results/<date>-m4-t2.json
    python3 correction_bench.py t5 --export results/<date>-m4-t5

Input: VUC-T1's committed export (T1_EXPORT, its sha256 pre-registered),
the round-1 transcripts of the `own` (primary) and `none` (secondary)
conditions, and each context group's material from the T1 manifest. No
audio, no STT call. T5 calls gpu-server-001's llama.cpp server
(contextual_pass.py); T2-T4 run locally.

Scoring is T1's, imported (stt_prompt_bench.score, summarize, bootstrap_ci,
wilcoxon_p; vuc_t1_bench.pct). The false-correction judgment and the verdict
are this module's, as pre-registered. `--add-latency-run` times a T2-T4
strategy again (at a lower load) and appends the run; the lower-load run is
the decisive one.

check_correction_results.py recomputes every figure of an export.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib
import json
import os
import statistics
import sys
import time
from collections import Counter
from pathlib import Path

HERE = Path(__file__).resolve().parent
LATENCY = HERE.parent / "latency"
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(LATENCY))

import common  # noqa: E402,F401  (sets up the conductor path)
import guard  # noqa: E402
import stt_prompt_bench as proto  # noqa: E402
import vuc_t1_bench as t1  # noqa: E402

SCHEMA = "voice-poc.correction.v1"
T1_EXPORT = LATENCY / "results" / "2026-11-22-m1-mini-vuc-t1.json"
T1_SHA256 = "2c04dbaa45dbf4723609dfe459d8a280bbf9f3d8c89234ae4c1a505aed75b082"  # pre-registered
T1_MANIFEST = LATENCY / "corpora" / "vuc-t1-manifest.json"
PREREG = HERE / "preregistration.md"
CONDITIONS = ("own", "none")  # primary first
CONTEXTS = ("call-brief", "review-page", "dictation")
STRATEGIES = {"t2": "vocabulary_matching", "t3": "context_aware", "t4": "compound_terms", "t5": "contextual_pass"}
MILESTONES = {"t2": "VUC-T2", "t3": "VUC-T3", "t4": "VUC-T4", "t5": "VUC-T5"}
# The approved thresholds (2026-11-22, Zahary Karadjov).
THRESHOLDS = {
    "t2": {"delta_recall_min": 0.05, "false_correction_rate_max": 0.02, "p90_ms_max": 100, "additions_max": None},
    "t3": {"delta_recall_min": 0.05, "false_correction_rate_max": 0.02, "p90_ms_max": 100, "additions_max": None},
    "t4": {"delta_recall_min": 0.05, "false_correction_rate_max": 0.02, "p90_ms_max": 100, "additions_max": None},
    "t5": {"delta_recall_min": 0.05, "false_correction_rate_max": 0.02, "p90_ms_max": 800, "additions_max": 0},
}
TIMED_PASSES = 5
LLM_HOST = "gpu-server-001.home.arpa"  # T5's endpoint host (../brief/llm.py DEFAULT_BASE)
EPS = 1e-9


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def strategy_module(name: str):
    return importlib.import_module(STRATEGIES[name])


# --------------------------------------------------------------------------
# input
# --------------------------------------------------------------------------


def load_t1(path: Path = T1_EXPORT) -> dict:
    """T1's export, refused unless it is the pre-registered file."""
    digest = sha256(path)
    if digest != T1_SHA256:
        raise SystemExit(f"{path}: sha256 {digest}, pre-registered {T1_SHA256}: not running")
    return json.loads(path.read_text())


def materials(manifest_path: Path = T1_MANIFEST) -> dict:
    """{context: [material lines per group]} from the T1 manifest."""
    m = json.loads(manifest_path.read_text())
    return {c: [g["material"] for g in m["contexts"][c]] for c in CONTEXTS}


def inputs(t1_export: dict) -> list[dict]:
    """The utterances to correct, primary condition first, corpus order: what
    a strategy may see (transcript, context, group) and, kept apart for
    scoring only, the reference."""
    out = []
    for cond in CONDITIONS:
        for r in t1_export["records"]:
            if r["condition"] == cond:
                out.append({"id": r["id"], "context": r["context"], "group": r["group"], "condition": cond,
                            "transcript": r["transcript"], "ref": r["ref"]})
    return out


# --------------------------------------------------------------------------
# judging and scoring (T1's functions)
# --------------------------------------------------------------------------


def matched(ref_tokens: list[str], hyp_tokens: list[str]) -> int:
    return sum((Counter(ref_tokens) & Counter(hyp_tokens)).values())


def judge(ref: str, transcript: str, correction: dict) -> str:
    """The pre-registered judgment of one correction applied alone:
    'unscored' (no change in T1's exact tokens), 'false' (fewer reference
    matches, or a larger edit distance), 'helpful' (a smaller edit distance)
    or 'neutral'."""
    before = proto.tokens_exact(transcript)
    after = proto.tokens_exact(common.apply_one(transcript, correction["original_span"], correction["corrected_text"]))
    if proto.tokens_exact(correction["original_text"]) == proto.tokens_exact(correction["corrected_text"]):
        return "unscored"
    r = proto.tokens_exact(ref)
    e0, e1 = proto.edits(r, before), proto.edits(r, after)
    if matched(r, after) < matched(r, before) or e1 > e0:
        return "false"
    if e1 < e0:
        return "helpful"
    return "neutral"


def score_record(rec: dict, ref: str) -> None:
    rec["score_baseline"] = proto.score(ref, rec["transcript"])
    rec["score_corrected"] = proto.score(ref, rec["corrected"])
    rec["judgments"] = [judge(ref, rec["transcript"], c) for c in rec["corrections"]]


def recall_delta(base: list[dict], corr: list[dict], draws: int | None) -> dict:
    """Δ identifier recall (pooled hits over pooled identifiers) with its 95 %
    paired bootstrap interval and the exact Wilcoxon on per-utterance hits."""
    n = len(base)

    def rec(scores, idx):
        ids = sum(scores[i]["ids"] for i in idx)
        return sum(scores[i]["ids_hit"] for i in idx) / ids if ids else 0.0

    def stat(idx):
        return rec(corr, idx) - rec(base, idx)

    diffs = [corr[i]["ids_hit"] - base[i]["ids_hit"] for i in range(n)]
    every = range(n)
    return {"baseline": round(rec(base, every), 4), "corrected": round(rec(corr, every), 4),
            "delta": round(stat(every), 4), "ci95": proto.bootstrap_ci(n, stat, draws),
            "identifiers": sum(s["ids"] for s in base), "gained": sum(1 for d in diffs if d > 0),
            "lost": sum(1 for d in diffs if d < 0), "wilcoxon_p": round(proto.wilcoxon_p(diffs), 6)}


def block_summary(recs: list[dict], draws: int | None) -> dict:
    """One condition × (one context or pooled): WER both ways via T1's
    summarize, Δ recall, and the correction counts and false-correction rate."""
    base = [r["score_baseline"] for r in recs]
    corr = [r["score_corrected"] for r in recs]
    pseudo = ([{"id": r["id"], "condition": "baseline", "score": r["score_baseline"]} for r in recs]
              + [{"id": r["id"], "condition": "corrected", "score": r["score_corrected"]} for r in recs])
    s = proto.summarize(pseudo, [{"id": r["id"]} for r in recs], ("baseline", "corrected"), draws)
    judg = Counter(j for r in recs for j in r["judgments"])
    scored = judg["false"] + judg["helpful"] + judg["neutral"]
    words = sum(x["ref_exact"] for x in base)
    paired = s["paired"]["corrected-baseline exact"]
    return {
        "utterances": len(recs),
        "wer_exact": {"baseline": s["conditions"]["baseline"]["wer_exact"],
                      "baseline_ci95": s["conditions"]["baseline"]["wer_exact_ci95"],
                      "corrected": s["conditions"]["corrected"]["wer_exact"],
                      "corrected_ci95": s["conditions"]["corrected"]["wer_exact_ci95"],
                      "delta": paired["wer_difference"], "delta_ci95": paired["ci95"],
                      "better": paired["better"], "worse": paired["worse"], "same": paired["same"],
                      "wilcoxon_p": paired["wilcoxon_p"]},
        "identifier_recall": recall_delta(base, corr, draws),
        "corrections": sum(len(r["corrections"]) for r in recs),
        "scored": scored, "helpful": judg["helpful"], "neutral": judg["neutral"], "false": judg["false"],
        "unscored": judg["unscored"],
        "false_correction_rate": round(judg["false"] / scored, 4) if scored else 0.0,
        "false_per_100_words": round(100 * judg["false"] / words, 4) if words else 0.0,
        "reference_words": words,
    }


def summarize(records: list[dict], draws: int | None = None) -> dict:
    out = {}
    for cond in CONDITIONS:
        rs = [r for r in records if r["condition"] == cond]
        out[cond] = {"pooled": block_summary(rs, draws),
                     "contexts": {c: block_summary([r for r in rs if r["context"] == c], draws) for c in CONTEXTS}}
    return out


# --------------------------------------------------------------------------
# latency
# --------------------------------------------------------------------------


def quantiles(vals: list[float]) -> dict:
    v = sorted(vals)
    return {"n": len(v), "p10": round(t1.pct(v, 0.1), 3), "p50": round(t1.pct(v, 0.5), 3),
            "p90": round(t1.pct(v, 0.9), 3), "max": round(v[-1], 3)}


def latency_stats(run: dict) -> dict:
    """p10/p50/p90 in ms over the utterances' figures: for T2-T4 the median of
    each utterance's timed passes (wall and thread CPU), for T5 its one call."""
    wall = [statistics.median(u["wall_ms"]) for u in run["utterances"]]
    out = {"wall_ms": quantiles(wall)}
    if all(u.get("cpu_ms") for u in run["utterances"]):
        out["cpu_ms"] = quantiles([statistics.median(u["cpu_ms"]) for u in run["utterances"]])
    loads = [run["load_before"]["loadavg"][0], run["load_after"]["loadavg"][0]]
    out["load1_mean"] = round(sum(loads) / 2, 2)
    out["ncpu"] = run["load_before"].get("ncpu")
    return out


def time_strategy(name: str, items: list[dict], mats: dict, passes: int = TIMED_PASSES) -> dict:
    """One latency run of a local strategy (T2-T4) over the primary
    transcripts: the dictionary build per group, a warm-up pass, then
    `passes` timed passes; each utterance's wall and thread-CPU times."""
    mod = strategy_module(name)
    ws = common.workspace_terms()
    before = guard.host_load()
    build_ms, correctors = {}, {}
    for ctx in CONTEXTS:
        for g, material in enumerate(mats[ctx]):
            t0 = time.perf_counter()
            correctors[(ctx, g)] = mod.corrector(material, ws)
            build_ms[f"{ctx}/{g}"] = round((time.perf_counter() - t0) * 1000, 3)
    own = [i for i in items if i["condition"] == "own"]
    for i in own:  # warm-up
        correctors[(i["context"], i["group"])].correct(i["transcript"])
    per = {i["id"]: {"id": i["id"], "wall_ms": [], "cpu_ms": []} for i in own}
    for _ in range(passes):
        for i in own:
            k = correctors[(i["context"], i["group"])]
            c0, w0 = time.thread_time(), time.perf_counter()
            k.correct(i["transcript"])
            w1, c1 = time.perf_counter(), time.thread_time()
            per[i["id"]]["wall_ms"].append(round((w1 - w0) * 1000, 4))
            per[i["id"]]["cpu_ms"].append(round((c1 - c0) * 1000, 4))
    after = guard.host_load()
    return {"started": before["at"], "load_before": before, "load_after": after, "passes": passes,
            "dictionary_build_ms": build_ms, "utterances": list(per.values())}


def decisive_run(runs: list[dict]) -> int:
    """The index of the lower-load run (mean of the 1-minute load before and after)."""
    return min(range(len(runs)), key=lambda k: (latency_stats(runs[k])["load1_mean"], k))


# --------------------------------------------------------------------------
# verdict
# --------------------------------------------------------------------------


def verdict(name: str, summary: dict, runs: list[dict], additions_total: int | None) -> dict:
    thr = THRESHOLDS[name]
    p = summary["own"]["pooled"]
    d_rec = p["identifier_recall"]["delta"]
    fcr = p["false_correction_rate"]
    k = decisive_run(runs)
    st = latency_stats(runs[k])
    p90 = st["wall_ms"]["p90"]
    if p90 <= thr["p90_ms_max"] + EPS:
        lat = "pass"
    elif (name != "t5" and st.get("ncpu") and st["load1_mean"] > st["ncpu"]
          and st.get("cpu_ms", {}).get("p90", float("inf")) <= thr["p90_ms_max"] + EPS):
        lat = "not decided"
    else:
        lat = "fail"
    checks = {"delta_recall": d_rec >= thr["delta_recall_min"] - EPS,
              "false_correction_rate": fcr <= thr["false_correction_rate_max"] + EPS}
    if thr["additions_max"] is not None:
        checks["additions"] = additions_total is not None and additions_total <= thr["additions_max"]
    if not all(checks.values()) or lat == "fail":
        overall = "DROP"
    elif lat == "not decided":
        overall = "NOT DECIDED"
    else:
        overall = "KEEP"
    return {"delta_recall": d_rec, "false_correction_rate": fcr, "decisive_run": k, "p90_ms": p90,
            "cpu_p90_ms": st.get("cpu_ms", {}).get("p90"), "load1_mean": st["load1_mean"], "latency": lat,
            "additions": additions_total, "checks": checks, "verdict": overall}


# --------------------------------------------------------------------------
# the run
# --------------------------------------------------------------------------


def correct_all(name: str, items: list[dict], mats: dict, client=None,
                server_load=guard.server_load) -> tuple[list[dict], dict | None]:
    """Run the strategy over every input; the records (with T5's raw replies)
    and, for T5, its latency run (the primary calls' wall times, with m4's
    and gpu-server-001's load before and after; `server_load` is the probe)."""
    mod = strategy_module(name)
    ws = common.workspace_terms()
    correctors: dict = {}
    records = []
    t5_run = None
    if name == "t5":
        t5_run = {"started": time.time(), "load_before": guard.host_load(),
                  "server_before": server_load(LLM_HOST), "passes": 1, "utterances": []}
    for n, it in enumerate(items):
        key = (it["context"], it["group"])
        if key not in correctors:
            material = mats[it["context"]][it["group"]]
            correctors[key] = mod.corrector(material, ws, client) if name == "t5" else mod.corrector(material, ws)
        k = correctors[key]
        res = k.correct(it["transcript"])
        rec = {"id": it["id"], "context": it["context"], "group": it["group"], "condition": it["condition"],
               "transcript": it["transcript"], "corrected": res.corrected,
               "corrections": [c.as_dict() for c in res.corrections]}
        if name == "t5":
            last = k.last
            parsed = last["parsed"]
            rec["t5"] = {"reply": last["reply"], "error": parsed.error, "usage": last["usage"],
                         "finish_reason": last["finish_reason"], "call_ms": round(last["secs"] * 1000, 2),
                         "total_ms": round(last["secs_total"] * 1000, 2), "invalid": parsed.invalid,
                         "additions": mod.additions(res), "unrecorded_changes": mod.unrecorded_changes(res),
                         "word_growth": mod.word_growth(res)}
            if it["condition"] == "own":
                t5_run["utterances"].append({"id": it["id"], "wall_ms": [rec["t5"]["total_ms"]]})
            if (n + 1) % 20 == 0:
                print(f"t5: {n + 1}/{len(items)}", flush=True)
        score_record(rec, it["ref"])
        records.append(rec)
    if t5_run is not None:
        t5_run["load_after"] = guard.host_load()
        t5_run["server_after"] = server_load(LLM_HOST)
    return records, t5_run


def additions_total(records: list[dict]) -> int | None:
    if not records or "t5" not in records[0]:
        return None
    return sum(len(r["t5"]["additions"]) for r in records)


def build_export(name: str, records: list[dict], runs: list[dict], meta: dict, draws: int | None = None) -> dict:
    summary = summarize(records, draws)
    return {"schema": SCHEMA, "strategy": name, "milestone": MILESTONES[name],
            "description": strategy_module(name).STRATEGY, "meta": meta, "thresholds": THRESHOLDS[name],
            "preregistration_sha256": sha256(PREREG),
            "t1_export": {"path": str(T1_EXPORT.relative_to(HERE.parent)), "sha256": T1_SHA256},
            "workspace_vocabulary_sha256": sha256(common.WORKSPACE_VOCAB),
            "conditions": list(CONDITIONS), "records": records, "summary": summary,
            "latency_runs": runs, "latency": [latency_stats(r) for r in runs],
            "verdict": verdict(name, summary, runs, additions_total(records))}


def fmt_ci(ci) -> str:
    return f"{ci[0]:+.3f} to {ci[1]:+.3f}"


def markdown(export: dict, stem: str) -> str:
    name, v, s = export["strategy"], export["verdict"], export["summary"]
    thr = export["thresholds"]
    lines = ["<!-- cspell:disable -->", "", f"# {export['milestone']}: {export['description']} ({stem})", "",
             "Each strategy alone against VUC-T1's transcripts (preregistration.md); scoring is T1's. "
             f"Host {export['meta'].get('host')}; check: check_correction_results.py.", "",
             "## Verdict", "",
             f"Primary condition (own prompt), pooled over {s['own']['pooled']['utterances']} utterances: "
             f"Δ identifier recall {v['delta_recall']:+.3f} (needs ≥ +{thr['delta_recall_min']}), "
             f"false-correction rate {v['false_correction_rate']:.3f} (needs ≤ {thr['false_correction_rate_max']}), "
             f"p90 added latency {v['p90_ms']:.1f} ms (needs ≤ {thr['p90_ms_max']} ms; run {v['decisive_run'] + 1}, "
             f"m4 load {v['load1_mean']}): latency {v['latency']}"
             + (f", additions {v['additions']} (needs 0)" if thr["additions_max"] is not None else "")
             + f": **{v['verdict']}**.", ""]
    for cond in CONDITIONS:
        label = "primary: own prompt" if cond == "own" else "secondary: no prompt (not decisive)"
        lines += [f"## Scores, {label}", "",
                  "| block | exact WER baseline → corrected | Δ exact WER (95 % CI) | recall baseline → corrected | "
                  "Δ recall (95 % CI) | corrections (scored) | helpful / neutral / false | false-correction rate | "
                  "false per 100 words |", "|-|-|-|-|-|-|-|-|-|"]
        blocks = [("pooled", s[cond]["pooled"])] + list(s[cond]["contexts"].items())
        for b, x in blocks:
            w, r = x["wer_exact"], x["identifier_recall"]
            lines.append(f"| {cond}/{b} | {w['baseline']:.3f} → {w['corrected']:.3f} | {w['delta']:+.3f} "
                         f"({fmt_ci(w['delta_ci95'])}) | {r['baseline']:.3f} → {r['corrected']:.3f} | "
                         f"{r['delta']:+.3f} ({fmt_ci(r['ci95'])}) | {x['corrections']} ({x['scored']}) | "
                         f"{x['helpful']} / {x['neutral']} / {x['false']} | {x['false_correction_rate']:.3f} | "
                         f"{x['false_per_100_words']:.2f} |")
        lines.append("")
    lines += ["## Latency (added per utterance, m4)", "",
              "| run | m4 load before → after (16 CPUs) | wall p10 / p50 / p90 ms | CPU p10 / p50 / p90 ms |",
              "|-|-|-|-|"]
    for k, (run, st) in enumerate(zip(export["latency_runs"], export["latency"])):
        cpu = st.get("cpu_ms")
        lines.append(f"| {k + 1} | {run['load_before']['loadavg'][0]:.2f} → {run['load_after']['loadavg'][0]:.2f} | "
                     f"{st['wall_ms']['p10']:.3f} / {st['wall_ms']['p50']:.3f} / {st['wall_ms']['p90']:.3f} | "
                     + (f"{cpu['p10']:.3f} / {cpu['p50']:.3f} / {cpu['p90']:.3f} |" if cpu else "n/a |"))
    lines += ["", "m4's load inflates these figures. "
              + ("The model call runs on gpu-server-001; its load is in the export."
                 if name == "t5" else "The decisive run is the lower-load one; CPU time is the thread's own."), ""]
    if name == "t5":
        t5 = [r["t5"] for r in export["records"]]
        lines += ["## The contextual pass's own checks", "",
                  f"Additions (both conditions, 240 replies): {sum(len(x['additions']) for x in t5)}; "
                  f"replies with an error: {sum(1 for x in t5 if x['error'])}; invalid corrections: "
                  f"{sum(len(x['invalid']) for x in t5)}; unrecorded token changes: "
                  f"{sum(x['unrecorded_changes'] for x in t5)}; word-growth corrections: "
                  f"{sum(len(x['word_growth']) for x in t5)}.", ""]
        adds = [(r["condition"], r["id"], r["t5"]["additions"]) for r in export["records"] if r["t5"]["additions"]]
        if adds:
            lines += ["| condition / id | added tokens |", "|-|-|"]
            lines += [f"| {c}/{i} | {', '.join(a)} |" for c, i, a in adds]
            lines.append("")
    lines += ["## Corrections (primary condition)", "", "| id | original → corrected | source | judgment |", "|-|-|-|-|"]
    for r in export["records"]:
        if r["condition"] != "own":
            continue
        for c, j in zip(r["corrections"], r["judgments"]):
            o = c["original_text"].replace("|", "\\|")
            n = c["corrected_text"].replace("|", "\\|")
            lines.append(f"| {r['id']} | `{o}` → `{n}` | {c['source']} | {j} |")
    return "\n".join(lines) + "\n"


def write_export(export: dict, stem: Path) -> None:
    stem.parent.mkdir(parents=True, exist_ok=True)
    Path(f"{stem}.json").write_text(json.dumps(export, indent=1, ensure_ascii=False) + "\n")
    Path(f"{stem}.md").write_text(markdown(export, stem.name))


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("strategy", choices=sorted(STRATEGIES))
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--export", metavar="STEM", help="run and write STEM.json and STEM.md")
    g.add_argument("--add-latency-run", metavar="JSON", help="time a T2-T4 export's strategy again and append the run")
    args = ap.parse_args(argv)
    mats = materials()
    items = inputs(load_t1())
    if args.add_latency_run:
        if args.strategy == "t5":
            ap.error("T5's latency is its model calls; it has no separate latency run")
        path = Path(args.add_latency_run)
        export = json.loads(path.read_text())
        if export.get("strategy") != args.strategy:
            ap.error(f"{path} is a {export.get('strategy')} export")
        run = time_strategy(args.strategy, items, mats)
        runs = export["latency_runs"] + [run]
        export = build_export(args.strategy, export["records"], runs, export["meta"])
        write_export(export, path.with_suffix(""))
        st = export["latency"][-1]
        print(f"{args.strategy}: run {len(runs)} at load {st['load1_mean']}: wall p90 {st['wall_ms']['p90']} ms, "
              f"CPU p90 {st['cpu_ms']['p90']} ms; verdict {export['verdict']['verdict']}")
        return 0
    started = time.time()
    records, t5_run = correct_all(args.strategy, items, mats)
    runs = [t5_run] if t5_run else [time_strategy(args.strategy, items, mats)]
    meta = {"host": os.uname().nodename, "started": round(started, 3), "finished": round(time.time(), 3),
            "argv": sys.argv[1:] if argv is None else list(argv)}
    if args.strategy == "t5":
        import llm
        meta["llm"] = {"base": llm.DEFAULT_BASE, "model": llm.MODEL, "settings": llm.FIXED,
                       "props": llm.Client().props()}
    export = build_export(args.strategy, records, runs, meta)
    write_export(export, Path(args.export))
    v = export["verdict"]
    print(f"{args.strategy}: Δ recall {v['delta_recall']:+.3f}, false-correction rate {v['false_correction_rate']:.3f}, "
          f"p90 {v['p90_ms']} ms (load {v['load1_mean']}, latency {v['latency']}): {v['verdict']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
