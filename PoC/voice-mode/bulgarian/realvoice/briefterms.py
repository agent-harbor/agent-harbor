#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Bulgarian STT prompt built from the call brief's own terms (prereg-brief-terms.json;
approved 2026-11-28 by Zahary Karadjov).

The operator's same 30 takes, today's model (large-v3, `bg`), five conditions:

- G: the adopted glossary prompt (the baseline, the same for every take);
- B on / B off: the hint, then the take's simulated brief's 12 terms;
- BG on / BG off: the hint, the brief's 12 terms, then glossary names filling 223 Whisper tokens.

Each take's brief is simulated by a seeded rule (briefs()): "on" holds the sentence's own terms
plus random glossary distractors up to 12, "off" holds 12 random glossary names none of which is
the sentence's. The exact prompts are computed before the run (prompts(), with Whisper's tokenizer
counting the fill) and registered in the pre-registration.

    python3 briefterms.py run --takes DIR --out RAW.json
    python3 briefterms.py export RAW.json --out results/<stem>

Scoring is realvoice.score's. Standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import random
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import realvoice as rv  # noqa: E402  (also puts ../ and ../../latency on sys.path)
import bg_stt  # noqa: E402
import scoring  # noqa: E402

PREREG = HERE / "prereg-brief-terms.json"
PREREG_REPO_PATH = "PoC/voice-mode/bulgarian/realvoice/prereg-brief-terms.json"
SCHEMA = "vuc.bg-briefterms.raw.v1"
EXPORT_SCHEMA = "vuc.bg-briefterms.export.v1"
CONDITIONS = ("G", "B-on", "B-off", "BG-on", "BG-off")
BRIEF_SIZE = 12


def _key(term: str) -> str:
    return term.lower().replace(" ", "").replace("-", "")


def briefs(names: list[str], ids: list[str], seed: int, size: int = BRIEF_SIZE) -> dict:
    """Per take, {"on": [...], "off": [...]}: the simulated brief's terms (module docstring).
    The draw for each take uses its own Random(f"{seed}:{take}"), so a take's brief does not
    depend on the others."""
    tms = rv.terms()
    out = {}
    for tid in ids:
        own = []
        for t, _ in tms.get(tid, []):
            if _key(t) not in {_key(x) for x in own}:
                own.append(t)
        pool = [n for n in names if _key(n) not in {_key(x) for x in own}]
        rng = random.Random(f"{seed}:{tid}")
        on = own + rng.sample(pool, size - len(own))
        rng.shuffle(on)
        off = rng.sample(pool, size)
        out[tid] = {"on": on, "off": off}
    return out


def brief_prompt(hint: str, brief: list[str]) -> str:
    return f"{hint} {', '.join(brief)}"


def filled_prompt(hint: str, brief: list[str], names: list[str], count_tokens, limit: int = 223) -> str:
    """The brief prompt, then glossary names not already in the brief, as many as stay within
    `limit` tokens (whole names, in glossary order)."""
    prompt = brief_prompt(hint, brief)
    have = {_key(b) for b in brief}
    for n in names:
        if _key(n) in have:
            continue
        cand = f"{prompt}, {n}"
        if count_tokens(cand) > limit:
            break
        prompt = cand
    return prompt


def plan(prereg: dict) -> list[tuple[str, str]]:
    rng = random.Random(prereg["seed"])
    takes = list(prereg["takes_sha256"])
    rng.shuffle(takes)
    out = []
    for t in takes:
        order = list(CONDITIONS)
        rng.shuffle(order)
        out += [(t, c) for c in order]
    return out


def prompt_for(prereg: dict, take: str, cond: str) -> str:
    return prereg["glossary_prompt"] if cond == "G" else prereg["prompts"][take][cond]


def prereg_problems(prereg_bytes: bytes) -> list[str]:
    p = []
    try:
        committed = subprocess.run(["git", "-C", str(HERE), "show", f"HEAD:{PREREG_REPO_PATH}"], check=True,
                                   capture_output=True).stdout
    except subprocess.CalledProcessError:
        return ["prereg-brief-terms.json is not committed"]
    if committed != prereg_bytes:
        p.append("prereg-brief-terms.json differs from its committed version")
    pre = json.loads(prereg_bytes)
    status = pre.get("status", "")
    if not status.startswith("approved ") or " by " not in status:
        p.append(f"not approved by a named person: {status!r}")
    for f in pre.get("registered_files", []):
        if subprocess.run(["git", "-C", str(HERE), "diff", "--quiet", "HEAD", "--", f]).returncode:
            p.append(f"{f} has uncommitted changes")
    return p


def run(takes: Path, out: Path, work: Path) -> int:
    prereg_bytes = PREREG.read_bytes()
    prereg = json.loads(prereg_bytes)
    problems = prereg_problems(prereg_bytes) + rv.take_problems(prereg, takes) + rv.lock_problems()
    try:
        if prereg["model"] not in bg_stt.models_listed(prereg["server"]):
            problems.append(f"voice-stt does not list {prereg['model']}")
    except OSError as e:
        problems.append(f"voice-stt does not answer: {e}")
    if problems:
        for x in problems:
            print("refused:", x, file=sys.stderr)
        return 2
    work.mkdir(parents=True, exist_ok=True)
    wavs = {}
    for tid in prereg["takes_sha256"]:
        dst = work / f"{tid}.wav"
        rv.to_16k(takes / f"{tid}.wav", dst)
        wavs[tid] = dst.read_bytes()
    cond = {"model": prereg["model"], "language": prereg["language"]}
    raw = {"schema": SCHEMA, "prereg_sha256": hashlib.sha256(prereg_bytes).hexdigest(),
           "prereg_commit": rv.git("rev-parse", "HEAD"), "started": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
           "warmup": bg_stt.request_once_retry(prereg["server"], rv.silence_wav(), cond, prereg["glossary_prompt"]),
           "requests": []}
    for tid, c in plan(prereg):
        r = bg_stt.request_once_retry(prereg["server"], wavs[tid], cond, prompt_for(prereg, tid, c))
        raw["requests"].append({"take": tid, "condition": c, **r})
        print(f"{tid} {c}: {r.get('secs')} s {r.get('text', '')[:60]!r}", flush=True)
    raw["finished"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    raw["locks_after"] = rv.lock_problems()
    out.write_text(json.dumps(raw, ensure_ascii=False, indent=1), encoding="utf-8")
    print(f"wrote {out}")
    return 0


def validity(raw: dict, prereg: dict, prereg_sha: str) -> list[str]:
    p = []
    if raw.get("schema") != SCHEMA:
        p.append(f"raw schema {raw.get('schema')!r}")
    if raw.get("prereg_sha256") != prereg_sha:
        p.append("the run's prereg sha256 is not the pre-registration's")
    if sorted((r["take"], r["condition"]) for r in raw.get("requests", [])) != sorted(plan(prereg)):
        p.append("the requests are not the plan's")
    if any(r.get("error") for r in raw.get("requests", [])):
        p.append("some requests failed")
    if raw.get("locks_after"):
        p.append(f"a gpu lock was held at the end: {raw['locks_after']}")
    return p


def summarize(raw: dict, draws: int = scoring.DRAWS) -> dict:
    sents = {s["id"]: s for s in rv.sentences()}
    tms = rv.terms()
    by: dict = {}
    for r in raw["requests"]:
        by.setdefault(r["condition"], {})[r["take"]] = r
    out = {}
    for c in CONDITIONS:
        reqs = by.get(c, {})
        sc = {t: rv.score(sents[t], tms.get(t, []), reqs[t].get("text", "")) for t in sorted(reqs)}
        bg = [sc[t] for t in sc if sents[t]["kind"] == "bg"]
        mix = [sc[t] for t in sc if sents[t]["kind"] == "mix"]
        secs = [reqs[t]["secs"] for t in reqs if reqs[t].get("secs") is not None]
        out[c] = {"cer_bg": round(scoring.ratio(bg, "char_edits", "ref_chars") or 0.0, 4),
                  "cer_mix": round(scoring.ratio(mix, "char_edits", "ref_chars") or 0.0, 4),
                  "term_recall": round(scoring.ratio(mix, "terms_hit", "terms") or 0.0, 4),
                  "term_recall_ci95": scoring.ci(mix, "terms_hit", "terms", draws),
                  "glossary_recall": round(scoring.ratio(mix, "gloss_hit", "gloss_terms") or 0.0, 4),
                  "other_recall": round(scoring.ratio(mix, "other_hit", "other_terms") or 0.0, 4),
                  "terms_cyrillic": sum(s["terms_cyrillic"] for s in mix),
                  "runaway": sorted(t for t in sc if sc[t]["runaway"]),
                  "p50_s": round(scoring.pct(secs, 0.5), 4) if secs else None,
                  "p95_s": round(scoring.pct(secs, 0.95), 4) if secs else None,
                  "per_take": {t: {"text": reqs[t].get("text", ""), "secs": reqs[t].get("secs"),
                                   "terms_hit": sc[t]["terms_hit"], "terms": sc[t]["terms"]} for t in sc},
                  "_mix": mix}
    return out


def verdict(prereg: dict, s: dict, draws: int = scoring.DRAWS) -> dict:
    bars, g = prereg["bars"], s["G"]
    judged = {}
    for x in ("B", "BG"):
        on, off = s[f"{x}-on"], s[f"{x}-off"]
        dci = scoring.paired_ci(on["_mix"], g["_mix"], "terms_hit", "terms", draws)
        don = round(on["term_recall"] - g["term_recall"], 4)
        doff = round(off["term_recall"] - g["term_recall"], 4)
        checks = {
            "on_brief_gain": don >= bars["on_gain_min"] and dci[0] > 0,
            "off_brief_loss": doff >= -bars["off_loss_max"],
            "cer": all(v[k] <= g[k] + bars["cer_slack"] for v in (on, off) for k in ("cer_bg", "cer_mix")),
            "latency": all(v["p50_s"] is not None and v["p50_s"] <= bars["p50_s_max"] and v["p95_s"] <= bars["p95_s_max"]
                           for v in (on, off)),
            "no_runaway": not on["runaway"] and not off["runaway"],
        }
        judged[x] = {"on_diff": don, "on_diff_ci95": dci, "off_diff": doff, "checks": checks, "passes": all(checks.values())}
    passing = sorted((x for x in judged if judged[x]["passes"]),
                     key=lambda x: (-s[f"{x}-on"]["term_recall"], -s[f"{x}-off"]["term_recall"]))
    return {"baseline": "G", "judged": judged, "winner": passing[0] if passing else None,
            "outcome": f"replace the glossary prompt with {passing[0]}" if passing
            else "no change: the glossary prompt stays"}


def build_export(raw: dict, prereg_bytes: bytes, commit: str, draws: int = scoring.DRAWS) -> dict:
    prereg = json.loads(prereg_bytes)
    sha = hashlib.sha256(prereg_bytes).hexdigest()
    problems = validity(raw, prereg, sha)
    s = summarize(raw, draws)
    v = verdict(prereg, s, draws)
    if problems:
        v = {**v, "winner": None, "outcome": "invalid"}
    for x in s.values():
        x.pop("_mix")
    return {"schema": EXPORT_SCHEMA, "prereg": {"path": PREREG_REPO_PATH, "sha256": sha, "commit": commit},
            "started": raw.get("started"), "finished": raw.get("finished"), "validity": problems,
            "summary": s, "verdict": v, "raw": raw}


def render_md(doc: dict) -> str:
    v, s = doc["verdict"], doc["summary"]
    lines = ["# Bulgarian STT prompt from the brief's own terms: results", "", "<!-- cspell:disable -->", "",
             f"Pre-registration `{doc['prereg']['path']}` at `{doc['prereg']['commit'][:11]}` (sha256 "
             f"`{doc['prereg']['sha256'][:16]}`); run {doc['started']} to {doc['finished']}.", "",
             f"**Outcome:** {v['outcome']}.", ""]
    if doc["validity"]:
        lines += ["Validity problems:", ""] + [f"- {p}" for p in doc["validity"]] + [""]
    header = ["condition", "term recall (95 % CI)", "glossary", "other", "in Cyrillic", "CER bg", "CER mix", "p50 s", "p95 s",
              "runaway"]
    rows = []
    for c, x in s.items():
        ci = x["term_recall_ci95"] or [None, None]
        rows.append([c, f"{x['term_recall']:.3f} ({ci[0]}, {ci[1]})", f"{x['glossary_recall']:.3f}", f"{x['other_recall']:.3f}",
                     str(x["terms_cyrillic"]), f"{x['cer_bg']:.3f}", f"{x['cer_mix']:.3f}", str(x["p50_s"]), str(x["p95_s"]),
                     str(len(x["runaway"]))])
    lines += rv.md_table(header, rows) + [""]
    jrows = []
    for x, j in v["judged"].items():
        failed = [k for k, ok in j["checks"].items() if not ok]
        jrows.append([x, f"{j['on_diff']:+.3f} ({j['on_diff_ci95'][0]:+.3f}, {j['on_diff_ci95'][1]:+.3f})",
                      f"{j['off_diff']:+.3f}", "yes" if j["passes"] else "no", ", ".join(failed) or "none"])
    lines += rv.md_table(["prompt", "on-brief Δ recall vs G (95 % CI)", "off-brief Δ recall vs G", "passes", "failed bars"],
                         jrows) + [""]
    return "\n".join(lines)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--takes", type=Path, required=True)
    r.add_argument("--out", type=Path, required=True)
    r.add_argument("--work", type=Path, default=None)
    e = sub.add_parser("export")
    e.add_argument("raw", type=Path)
    e.add_argument("--out", type=Path, required=True)
    a = ap.parse_args(argv)
    if a.cmd == "run":
        return run(a.takes, a.out, a.work or a.takes.parent / "takes16")
    raw = json.loads(a.raw.read_text(encoding="utf-8"))
    commit = raw["prereg_commit"]
    prereg_bytes = subprocess.run(["git", "-C", str(HERE), "show", f"{commit}:{PREREG_REPO_PATH}"], check=True,
                                  capture_output=True).stdout
    doc = build_export(raw, prereg_bytes, commit)
    a.out.parent.mkdir(parents=True, exist_ok=True)
    a.out.with_suffix(".json").write_text(json.dumps(doc, ensure_ascii=False, indent=1), encoding="utf-8")
    a.out.with_suffix(".md").write_text(render_md(doc), encoding="utf-8")
    print(f"{doc['verdict']['outcome']}: {a.out.with_suffix('.json')}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
