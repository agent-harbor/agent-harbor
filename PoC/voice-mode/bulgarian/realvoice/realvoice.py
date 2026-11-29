#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Bulgarian real-voice STT comparison (prereg.json; approved 2026-11-28 by Zahary Karadjov).

The operator read the 30 sentences of sentences.tsv into his usual microphone. This module sends
each take to 12 conditions (4 models x 3 prompts), scores the transcripts and applies the
pre-registered bars against the baseline, today's call setting.

    python3 realvoice.py run --takes DIR --out RAW.json        # the measured run (refuses without prereg)
    python3 realvoice.py export RAW.json --out results/<stem>  # <stem>.json and <stem>.md

Scoring, per take:
- CER over the research normaliser (../scoring.normalize), as the 2026-11-26 Bulgarian test;
- term recall over terms.json: a term is recognised when a run of whole Latin-script transcript
  tokens, with their Bulgarian endings removed (../scoring.stem) and hyphens dropped, joins to the
  term with its spaces and hyphens dropped, case-insensitively. Longer terms are matched first and
  each transcript token counts once, so "Terminal Outcome" does not also count as "Terminal".
  A missed term is classified by the transcript token aligned to its place: `cyrillic`
  (transliterated), `latin` or `missing` (reported only).
- runaway: the normalised transcript is longer than twice the normalised reference.

The takes stay local (never committed); prereg.json records their sha256. Standard library only.
"""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
import random
import subprocess
import sys
import time
import wave
from pathlib import Path

HERE = Path(__file__).resolve().parent
BULGARIAN = HERE.parent
for p in (BULGARIAN, BULGARIAN.parent / "latency"):
    if str(p) not in sys.path:
        sys.path.insert(0, str(p))

import bg_stt  # noqa: E402  (the 2026-11-26 bench's HTTP client: multipart, one retry)
import scoring  # noqa: E402

PREREG = HERE / "prereg.json"
PREREG_REPO_PATH = "PoC/voice-mode/bulgarian/realvoice/prereg.json"
SENTENCES = HERE / "sentences.tsv"
TERMS = HERE / "terms.json"
SCHEMA = "vuc.bg-realvoice.raw.v1"
EXPORT_SCHEMA = "vuc.bg-realvoice.export.v1"
LOCKS = (Path.home() / "vuc-work.noindex" / "gpu1-lock", Path.home() / "vuc-work.noindex" / "gpu2-lock")


# -- inputs ----------------------------------------------------------------------------------------

def sentences(path: Path = SENTENCES) -> list[dict]:
    """The 30 sentences: id, kind ("bg" or "mix"), text."""
    with path.open(encoding="utf-8") as f:
        return list(csv.DictReader(f, delimiter="\t"))


def terms(path: Path = TERMS) -> dict[str, list[tuple[str, bool]]]:
    """Per sentence id, its terms as (term, in the glossary)."""
    return {k: [(t, bool(g)) for t, g in v] for k, v in json.loads(path.read_text(encoding="utf-8"))["terms"].items()}


def glossary_terms(glossary: Path) -> list[str]:
    """specs/Glossary.md's term names in file order: each line that is a bold term (`**Name**`,
    optionally followed by a parenthesis), the parenthesis removed, first occurrence kept."""
    import re
    out: list[str] = []
    for line in glossary.read_text(encoding="utf-8").splitlines():
        m = re.match(r"^\*\*([^*]+)\*\*", line.strip())
        if not m:
            continue
        name = re.sub(r"\s*\([^)]*\)\s*$", "", m.group(1)).strip()
        if name and name not in out:
            out.append(name)
    return out


def glossary_prompt(hint: str, names: list[str], count_tokens, limit: int = 223) -> str:
    """The hint, then as many glossary names (", "-joined, in order) as keep the prompt within
    `limit` Whisper tokens. faster-whisper keeps only a prompt's last 223 tokens, so a longer one
    would lose the hint at its start; whole names are dropped from the end instead."""
    prompt = hint
    for name in names:
        cand = f"{prompt} {name}" if prompt == hint else f"{prompt}, {name}"
        if count_tokens(cand) > limit:
            break
        prompt = cand
    return prompt


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


# -- scoring ---------------------------------------------------------------------------------------

def _compact(token: str) -> str:
    return token.replace("-", "").replace("'", "").replace("’", "")


def _find(toks: list[str], ok: list[bool], used: list[bool], want: str) -> tuple[int, int] | None:
    """The first run of unused, usable tokens whose compact forms join to `want`."""
    for a in range(len(toks)):
        if used[a] or not ok[a]:
            continue
        joined = ""
        for b in range(a, len(toks)):
            if used[b] or not ok[b]:
                break
            joined += _compact(toks[b])
            if joined == want:
                return a, b
            if not want.startswith(joined):
                break
    return None


def term_outcomes(ref: str, hyp: str, sentence_terms: list[tuple[str, bool]]) -> list[dict]:
    """One outcome per term of the sentence: hit, or for a miss what the transcript has at the
    term's place (a word-level alignment of reference and transcript, ../scoring.align):
    `cyrillic` (the aligned token is Cyrillic, i.e. transliterated), `latin` (another Latin
    token) or `missing` (deleted)."""
    rraw, hraw = scoring.raw_tokens(ref), scoring.raw_tokens(hyp)
    rt, ht = [scoring.stem(t) for t in rraw], [scoring.stem(t) for t in hraw]
    h_latin = [bool(scoring.LATIN.search(t)) and not scoring.CYRILLIC.search(t) for t in ht]
    r_latin = [bool(scoring.LATIN.search(t)) and not scoring.CYRILLIC.search(t) for t in rt]
    h_used, r_used = [False] * len(ht), [False] * len(rt)
    al = scoring.align(rraw, hraw)
    out: list[dict | None] = [None] * len(sentence_terms)
    for i in sorted(range(len(sentence_terms)), key=lambda k: -len(sentence_terms[k][0])):
        term, gloss = sentence_terms[i]
        want = _compact(term.lower().replace(" ", ""))
        rpos = _find(rt, r_latin, r_used, want)
        if rpos is None:
            raise ValueError(f"term {term!r} is not in the reference {ref!r}")
        for k in range(rpos[0], rpos[1] + 1):
            r_used[k] = True
        hit = _find(ht, h_latin, h_used, want)
        if hit:
            for k in range(hit[0], hit[1] + 1):
                h_used[k] = True
            kind = "hit"
        else:
            j = al[rpos[0]]
            kind = "missing" if j is None else ("cyrillic" if scoring.CYRILLIC.search(hraw[j]) else "latin")
        out[i] = {"term": term, "glossary": gloss, "outcome": kind}
    return [o for o in out if o is not None]


def score(sentence: dict, sentence_terms: list[tuple[str, bool]], hyp: str) -> dict:
    """One take's figures under one condition."""
    rn, hn = scoring.normalize(sentence["text"]), scoring.normalize(hyp)
    outs = term_outcomes(sentence["text"], hyp, sentence_terms)
    return {"ref_chars": len(rn), "char_edits": scoring.lev(rn, hn),
            "terms": len(outs), "terms_hit": sum(o["outcome"] == "hit" for o in outs),
            "gloss_terms": sum(o["glossary"] for o in outs),
            "gloss_hit": sum(o["glossary"] and o["outcome"] == "hit" for o in outs),
            "other_terms": sum(not o["glossary"] for o in outs),
            "other_hit": sum(not o["glossary"] and o["outcome"] == "hit" for o in outs),
            "terms_cyrillic": sum(o["outcome"] == "cyrillic" for o in outs),
            "runaway": len(hn) > 2 * len(rn), "term_outcomes": outs}


# -- the run ---------------------------------------------------------------------------------------

def conditions(prereg: dict) -> list[dict]:
    """The 12 conditions, each {id, model, url, prompt_kind, prompt}."""
    out = []
    for mk, m in prereg["models"].items():
        for pk, prompt in prereg["prompts"].items():
            out.append({"id": f"{mk}|{pk}", "model_key": mk, "model": m["id"], "url": prereg["servers"][m["server"]],
                        "prompt_kind": pk, "prompt": prompt})
    return out


def plan(prereg: dict, ids: list[str]) -> list[tuple[str, str]]:
    """(take id, condition id) pairs: takes in a seeded order, and for each take the conditions in
    a seeded order, so drift over the run spreads over every condition."""
    rng = random.Random(prereg["seed"])
    takes = list(ids)
    rng.shuffle(takes)
    conds = [c["id"] for c in conditions(prereg)]
    out = []
    for t in takes:
        order = list(conds)
        rng.shuffle(order)
        out += [(t, c) for c in order]
    return out


def to_16k(src: Path, dst: Path) -> None:
    """The take as the conductor sends a turn: 16 kHz mono 16-bit PCM WAV (ffmpeg)."""
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i", str(src),
                    "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le", str(dst)], check=True)


def silence_wav(secs: float = 0.5) -> bytes:
    import io
    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(16000)
        w.writeframes(b"\0\0" * int(16000 * secs))
    return buf.getvalue()


def git(*args: str) -> str:
    return subprocess.run(["git", "-C", str(HERE), *args], check=True, capture_output=True, text=True).stdout.strip()


def prereg_problems(prereg_bytes: bytes) -> list[str]:
    """Why the run may not start: prereg.json must be committed, approved and unchanged since."""
    p = []
    try:
        committed = subprocess.run(["git", "-C", str(HERE), "show", f"HEAD:{PREREG_REPO_PATH}"], check=True,
                                   capture_output=True).stdout
    except subprocess.CalledProcessError:
        return ["prereg.json is not committed"]
    if committed != prereg_bytes:
        p.append("prereg.json differs from its committed version")
    status = json.loads(prereg_bytes).get("status", "")
    if not status.startswith("approved ") or " by " not in status:
        p.append(f"prereg.json is not approved by a named person: {status!r}")
    for f in json.loads(prereg_bytes).get("registered_files", []):
        if subprocess.run(["git", "-C", str(HERE), "diff", "--quiet", "HEAD", "--", f]).returncode:
            p.append(f"{f} has uncommitted changes")
    return p


def lock_problems(locks=LOCKS) -> list[str]:
    """A held gpu lock means a call window may be open: the run stays outside call windows."""
    return [f"{lk} is held ({(lk.parent / (lk.name + '.owner')).read_text().strip() if (lk.parent / (lk.name + '.owner')).exists() else 'owner unknown'})"
            for lk in locks if lk.is_dir()]


def take_problems(prereg: dict, takes: Path) -> list[str]:
    p = []
    for tid, want in prereg["takes_sha256"].items():
        f = takes / f"{tid}.wav"
        got = sha256(f) if f.is_file() else None
        if got != want:
            p.append(f"{f}: sha256 {str(got)[:12]}, registered {want[:12]}")
    return p


def run(takes: Path, out: Path, work: Path) -> int:
    prereg_bytes = PREREG.read_bytes()
    prereg = json.loads(prereg_bytes)
    problems = prereg_problems(prereg_bytes) + take_problems(prereg, takes) + lock_problems()
    for name, url in prereg["servers"].items():
        try:
            listed = bg_stt.models_listed(url)
        except OSError as e:
            problems.append(f"{name} at {url} does not answer: {e}")
            continue
        for m in prereg["models"].values():
            if m["server"] == name and m["id"] not in listed:
                problems.append(f"{name} does not list {m['id']}")
    if problems:
        for x in problems:
            print("refused:", x, file=sys.stderr)
        return 2
    work.mkdir(parents=True, exist_ok=True)
    wavs = {}
    for tid in prereg["takes_sha256"]:
        dst = work / f"{tid}.wav"
        to_16k(takes / f"{tid}.wav", dst)
        wavs[tid] = dst.read_bytes()
    conds = {c["id"]: c for c in conditions(prereg)}
    raw = {"schema": SCHEMA, "prereg_sha256": hashlib.sha256(prereg_bytes).hexdigest(), "prereg_commit": git("rev-parse", "HEAD"),
           "started": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), "warmup": [], "requests": []}
    for c in conds.values():  # one unmeasured request per condition, so no first-load time is measured
        raw["warmup"].append({"condition": c["id"], **bg_stt.request_once_retry(
            c["url"], silence_wav(), {"model": c["model"], "language": prereg["language"]}, c["prompt"])})
    for tid, cid in plan(prereg, list(prereg["takes_sha256"])):
        c = conds[cid]
        r = bg_stt.request_once_retry(c["url"], wavs[tid], {"model": c["model"], "language": prereg["language"]}, c["prompt"])
        raw["requests"].append({"take": tid, "condition": cid, **r})
        print(f"{tid} {cid}: {r.get('secs')} s {r.get('text', '')[:60]!r}", flush=True)
    raw["finished"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    raw["locks_after"] = lock_problems()
    out.write_text(json.dumps(raw, ensure_ascii=False, indent=1), encoding="utf-8")
    print(f"wrote {out}")
    return 0


# -- analysis --------------------------------------------------------------------------------------

def pct(vals: list[float], q: float) -> float | None:
    return scoring.pct(vals, q)


def validity(raw: dict, prereg: dict, prereg_sha: str) -> list[str]:
    p = []
    if raw.get("schema") != SCHEMA:
        p.append(f"raw schema {raw.get('schema')!r}")
    if raw.get("prereg_sha256") != prereg_sha:
        p.append("the run's prereg sha256 is not the pre-registration's")
    want = sorted(plan(prereg, list(prereg["takes_sha256"])))
    got = sorted((r["take"], r["condition"]) for r in raw.get("requests", []))
    if got != want:
        p.append(f"the requests are not the plan's ({len(got)} of {len(want)})")
    errs = [r for r in raw.get("requests", []) if r.get("error")]
    if errs:
        p.append(f"{len(errs)} requests failed")
    if raw.get("locks_after"):
        p.append(f"a gpu lock was held at the end: {raw['locks_after']}")
    return p


def summarize(prereg: dict, raw: dict, draws: int = scoring.DRAWS) -> dict:
    sents = {s["id"]: s for s in sentences()}
    tms = terms()
    by = {}
    for r in raw["requests"]:
        by.setdefault(r["condition"], {})[r["take"]] = r
    out = {}
    for c in conditions(prereg):
        reqs = by.get(c["id"], {})
        sc = {tid: score(sents[tid], tms.get(tid, []), reqs[tid].get("text", "")) for tid in sorted(reqs)}
        bg = [sc[t] for t in sc if sents[t]["kind"] == "bg"]
        mix = [sc[t] for t in sc if sents[t]["kind"] == "mix"]
        secs = [reqs[t]["secs"] for t in reqs if reqs[t].get("secs") is not None]
        out[c["id"]] = {
            "cer_bg": round(scoring.ratio(bg, "char_edits", "ref_chars") or 0.0, 4),
            "cer_mix": round(scoring.ratio(mix, "char_edits", "ref_chars") or 0.0, 4),
            "term_recall": round(scoring.ratio(mix, "terms_hit", "terms") or 0.0, 4),
            "term_recall_ci95": scoring.ci(mix, "terms_hit", "terms", draws),
            "glossary_recall": round(scoring.ratio(mix, "gloss_hit", "gloss_terms") or 0.0, 4),
            "other_recall": round(scoring.ratio(mix, "other_hit", "other_terms") or 0.0, 4),
            "terms": sum(s["terms"] for s in mix), "terms_hit": sum(s["terms_hit"] for s in mix),
            "terms_cyrillic": sum(s["terms_cyrillic"] for s in mix),
            "runaway": sorted(t for t in sc if sc[t]["runaway"]),
            "p50_s": round(pct(secs, 0.5), 4) if secs else None, "p95_s": round(pct(secs, 0.95), 4) if secs else None,
            "per_take": {t: {"text": reqs[t].get("text", ""), "secs": reqs[t].get("secs"),
                             "cer": round(sc[t]["char_edits"] / sc[t]["ref_chars"], 4) if sc[t]["ref_chars"] else None,
                             "terms_hit": sc[t]["terms_hit"], "terms": sc[t]["terms"]} for t in sc},
            "_mix_scores": mix,
        }
    return out


def verdict(prereg: dict, summary: dict, draws: int = scoring.DRAWS) -> dict:
    bars = prereg["bars"]
    base = prereg["baseline"]
    b = summary[base]
    judged = {}
    for cid, s in summary.items():
        if cid == base:
            continue
        diff = round(s["term_recall"] - b["term_recall"], 4)
        dci = scoring.paired_ci(s["_mix_scores"], b["_mix_scores"], "terms_hit", "terms", draws)
        checks = {
            "term_recall_gain": diff >= bars["term_recall_gain_min"] and dci[0] > 0,
            "cer_bg": s["cer_bg"] <= b["cer_bg"] + bars["cer_slack"],
            "cer_mix": s["cer_mix"] <= b["cer_mix"] + bars["cer_slack"],
            "latency": s["p50_s"] is not None and s["p50_s"] <= bars["p50_s_max"] and s["p95_s"] <= bars["p95_s_max"],
            "no_runaway": not s["runaway"],
        }
        judged[cid] = {"term_recall_diff": diff, "term_recall_diff_ci95": dci, "checks": checks, "passes": all(checks.values())}
    passing = [c for c in judged if judged[c]["passes"]]
    passing.sort(key=lambda c: (-summary[c]["term_recall"], summary[c]["cer_mix"], summary[c]["p50_s"]))
    return {"baseline": base, "judged": judged, "winner": passing[0] if passing else None,
            "outcome": f"replace the baseline with {passing[0]}" if passing else "no change: no condition passes every bar"}


def build_export(raw: dict, prereg_bytes: bytes, prereg_commit: str, draws: int = scoring.DRAWS) -> dict:
    prereg = json.loads(prereg_bytes)
    sha = hashlib.sha256(prereg_bytes).hexdigest()
    problems = validity(raw, prereg, sha)
    summary = summarize(prereg, raw, draws)
    v = verdict(prereg, summary, draws)
    if problems:
        v = {**v, "winner": None, "outcome": "invalid"}
    for s in summary.values():
        s.pop("_mix_scores")
    return {"schema": EXPORT_SCHEMA, "prereg": {"path": PREREG_REPO_PATH, "sha256": sha, "commit": prereg_commit},
            "started": raw.get("started"), "finished": raw.get("finished"), "validity": problems,
            "summary": summary, "verdict": v, "raw": raw}


def md_table(header: list[str], rows: list[list[str]]) -> list[str]:
    """A markdown table as prettier writes one: "|" in a cell escaped, every column padded to its
    widest cell, so the repository's formatter and markdown lint leave the page unchanged."""
    cells = [[c.replace("|", "\\|") for c in r] for r in [header, *rows]]
    widths = [max(3, *(len(r[i]) for r in cells)) for i in range(len(header))]
    fmt = lambda r: "| " + " | ".join(c.ljust(w) for c, w in zip(r, widths)) + " |"  # noqa: E731
    return [fmt(cells[0]), "| " + " | ".join("-" * w for w in widths) + " |", *(fmt(r) for r in cells[1:])]


def render_md(doc: dict) -> str:
    v, s = doc["verdict"], doc["summary"]
    lines = ["# Bulgarian real-voice STT comparison: results", "",
             "<!-- cspell:disable -->", "",
             f"Pre-registration `{doc['prereg']['path']}` at `{doc['prereg']['commit'][:11]}` (sha256 "
             f"`{doc['prereg']['sha256'][:16]}`); run {doc['started']} to {doc['finished']}.", "",
             f"**Outcome:** {v['outcome'].replace('|', chr(92) + '|')}.", ""]
    if doc["validity"]:
        lines += ["Validity problems:", ""] + [f"- {p}" for p in doc["validity"]] + [""]
    header = ["condition", "term recall (95 % CI)", "glossary", "other", "in Cyrillic", "CER bg", "CER mix", "p50 s",
              "p95 s", "runaway", "Δ recall vs baseline (95 % CI)", "passes"]
    rows = []
    for cid, x in s.items():
        j = v["judged"].get(cid)
        d = f"{j['term_recall_diff']:+.3f} ({j['term_recall_diff_ci95'][0]:+.3f}, {j['term_recall_diff_ci95'][1]:+.3f})" if j else "baseline"
        ci = x["term_recall_ci95"] or [None, None]
        rows.append([cid, f"{x['term_recall']:.3f} ({ci[0]}, {ci[1]})", f"{x['glossary_recall']:.3f}", f"{x['other_recall']:.3f}",
                     str(x["terms_cyrillic"]), f"{x['cer_bg']:.3f}", f"{x['cer_mix']:.3f}", str(x["p50_s"]), str(x["p95_s"]),
                     str(len(x["runaway"])), d, "yes" if j and j["passes"] else ("—" if not j else "no")])
    lines += md_table(header, rows)
    lines += ["", "Failed bars per condition:", ""]
    for cid, j in v["judged"].items():
        failed = [k for k, ok in j["checks"].items() if not ok]
        lines.append(f"- `{cid}`: {', '.join(failed) if failed else 'none'}")
    lines.append("")
    return "\n".join(lines)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--takes", type=Path, required=True)
    r.add_argument("--out", type=Path, required=True)
    r.add_argument("--work", type=Path, default=None, help="where the 16 kHz copies go (default: <takes>/../takes16)")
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
