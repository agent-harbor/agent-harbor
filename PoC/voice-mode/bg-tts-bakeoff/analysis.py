# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The bake-off's figures, computed from the raw records alone (preregistration.md
§ Objective measures, § Selection). bench.py export writes what derive() returns;
check_bakeoff_results.py calls derive() again on the export's raw records and
refuses any difference.

Per candidate:
- round trip: per text, CER and WER over the 2026-11-26 normaliser
  (../bulgarian/scoring.normalize, lev); pooled per set, over the non-stress
  texts (corpus.NON_STRESS) and over all 100; on `mixed`, term recall and terms
  returned in Cyrillic (../bulgarian/realvoice/realvoice.term_outcomes). A
  text with no audio, or whose synthesis or STT failed twice, scores as an
  empty transcript. omni-bg's stress-marked texts are scored against the
  plain sentence and reported apart, never pooled.
- speed: time to first audio and real-time factor (synthesis wall time /
  audio seconds) over the 100 texts: median, p10, p90 (../bulgarian/scoring.pct).
- intervals: 95 % percentile bootstrap over texts (../latency/stt_prompt_bench.bootstrap_ci
  through scoring.ci / paired_ci), DRAWS draws, SEED; the paired differences
  against bgtts resample the same texts for both.
- loads and GPU memory: as recorded at the start, every 25 syntheses and the end.

Selection (a recommendation): eligible when the pooled CER over the non-stress
texts (corpus.NON_STRESS) is at most bgtts's + 0.02 and the median real-time factor is
under 1; eligible candidates ranked by the operator's mean MOS, a tie going
to the lower CER; once over all candidates and once over those the product
could ship. Until the ratings are in, the MOS slots are empty and the
rankings say so.

Standard library only.
"""

from __future__ import annotations

import statistics
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
VOICE = HERE.parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
for _p in (VOICE / "bulgarian" / "realvoice", VOICE / "bulgarian", VOICE / "latency"):
    if str(_p) not in sys.path:
        sys.path.append(str(_p))  # after this directory: ../latency has a bench.py of its own

import corpus  # noqa: E402
import realvoice  # noqa: E402
import scoring  # noqa: E402
import stt_prompt_bench as proto  # noqa: E402

SEED = 20261130
DRAWS = 10000
BASELINE = "bgtts"
CER_SLACK = 0.02
RTF_MAX = 1.0
DRAMA_MONO_CER_MAX = 0.5
PRODUCT = ("zonos", "supertonic", "piper")  # the candidates the product could ship (§ Selection 3)
SCHEMA_RAW = "vuc.bg-tts-bakeoff.raw.v1"
SCHEMA_RT = "vuc.bg-tts-bakeoff.roundtrip.v1"
SCHEMA_EXPORT = "vuc.bg-tts-bakeoff.export.v1"


# -- per text -----------------------------------------------------------------------------------

def transcript_of(item: dict, rt: dict | None) -> str:
    """What the round trip heard for one synthesis: empty for no audio or a failed request."""
    if not item.get("wav") or rt is None or rt.get("error"):
        return ""
    return rt.get("text") or ""


def score_text(job: dict, hyp: str) -> dict:
    """CER/WER counts for one text, and term outcomes for a mixed one."""
    ref = job.get("ref") or job["text"]  # a stress-marked text is scored against its plain sentence
    rn, hn = scoring.normalize(ref), scoring.normalize(hyp)
    out = {"id": job["id"], "set": job["set"], "ref_chars": len(rn), "char_edits": scoring.lev(rn, hn),
           "ref_words": len(rn.split()), "word_edits": scoring.lev(rn.split(), hn.split())}
    if job["set"] == "mixed":
        outs = realvoice.term_outcomes(ref, hyp, [(t, bool(g)) for t, g in job["terms"]])
        out.update(terms=len(outs), terms_hit=sum(o["outcome"] == "hit" for o in outs),
                   terms_cyrillic=sum(o["outcome"] == "cyrillic" for o in outs), term_outcomes=outs)
    return out


def _r(x, n=4):
    return None if x is None else round(x, n)


def pooled(scores: list[dict], num: str, den: str, draws: int) -> dict:
    """A pooled ratio with its 95 % bootstrap interval over texts."""
    v = scoring.ratio(scores, num, den)
    return {"value": _r(v), "ci95": scoring.ci(scores, num, den, draws, SEED) if v is not None else None}


def dist(vals: list[float], draws: int) -> dict:
    """Median, p10 and p90, and a bootstrap interval of the median."""
    if not vals:
        return {"median": None, "p10": None, "p90": None, "median_ci95": None, "n": 0}
    ci = proto.bootstrap_ci(len(vals), lambda idx: statistics.median(vals[i] for i in idx), draws, SEED)
    return {"median": _r(statistics.median(vals)), "p10": scoring.pct(vals, 0.1), "p90": scoring.pct(vals, 0.9),
            "median_ci95": ci, "n": len(vals)}


# -- per candidate ------------------------------------------------------------------------------

def candidate_scores(raw: dict, rt: dict | None) -> tuple[list[dict], list[dict]]:
    """(primary scores in corpus order, secondary scores) for one candidate's run and round trip."""
    by_rt = {q["id"]: q for q in (rt or {}).get("requests", [])}
    jobs = {j["id"]: j for j in corpus.jobs(raw["candidate"])}
    prim, sec = [], []
    for it in raw["items"]:
        s = score_text(jobs[it["id"]], transcript_of(it, by_rt.get(it["id"])))
        (sec if it["set"] == corpus.SECONDARY_SET else prim).append(s)
    return prim, sec


def speed(raw: dict, draws: int) -> dict:
    items = [i for i in raw["items"] if i["set"] != corpus.SECONDARY_SET]
    ttfa = [i["first_audio_s"] for i in items if i.get("audio_s")]
    rtf = [i["rtf"] for i in items if i.get("rtf") is not None]
    streamed = sorted({bool(i.get("streamed")) for i in items if i.get("audio_s")})
    return {"time_to_first_audio_s": dist(ttfa, draws), "rtf": dist(rtf, draws),
            "streamed": streamed[0] if len(streamed) == 1 else ("mixed" if streamed else None),
            "no_audio": sum(1 for i in items if not i.get("audio_s")),
            "failed": sum(1 for i in items if i.get("error"))}


def peak_gpu(raw: dict) -> dict | None:
    """Per GPU used, the largest memory.used (MiB) of the nvidia-smi samples."""
    gpus = raw.get("gpus")
    if not gpus:
        return None
    peak: dict = {}
    for s in raw.get("samples", []):
        for g in (s.get("gpu") or {}).get("gpus", []):
            if str(g["index"]) in [str(x) for x in gpus]:
                peak[str(g["index"])] = max(peak.get(str(g["index"]), 0), g["memory_used_mib"])
    return peak or None


def summarize_candidate(raw: dict, rt: dict | None, draws: int) -> tuple[dict, list[dict]]:
    prim, sec = candidate_scores(raw, rt)
    sets = {}
    for s in corpus.SETS:
        sc = [x for x in prim if x["set"] == s]
        sets[s] = {"texts": len(sc), "cer": pooled(sc, "char_edits", "ref_chars", draws),
                   "wer": pooled(sc, "word_edits", "ref_words", draws)}
        if s == "mixed":
            sets[s]["term_recall"] = pooled(sc, "terms_hit", "terms", draws)
            sets[s]["terms"] = sum(x["terms"] for x in sc)
            sets[s]["terms_cyrillic"] = sum(x["terms_cyrillic"] for x in sc)
    ns = [x for x in prim if x["set"] in corpus.NON_STRESS]
    out = {"sets": sets,
           "all": {"texts": len(prim), "cer": pooled(prim, "char_edits", "ref_chars", draws),
                   "wer": pooled(prim, "word_edits", "ref_words", draws)},
           "non_stress": {"texts": len(ns), "cer": pooled(ns, "char_edits", "ref_chars", draws)},
           "speed": speed(raw, draws), "peak_gpu_memory_mib": peak_gpu(raw), "gpus": raw.get("gpus"),
           "samples": raw.get("samples", []),
           "per_text": [{"id": x["id"], "set": x["set"], "cer": _r(x["char_edits"] / x["ref_chars"]) if x["ref_chars"]
                         else None} for x in prim]}
    if sec:
        out["stress_marked"] = {"texts": len(sec), "cer": pooled(sec, "char_edits", "ref_chars", draws),
                                "wer": pooled(sec, "word_edits", "ref_words", draws),
                                "note": "omni-bg given the key's stress marks; reported apart, never pooled"}
    return out, prim


def paired_vs_baseline(prim: dict[str, list[dict]], draws: int) -> dict:
    """Each candidate minus bgtts: CER over the non-stress texts, term recall over `mixed`,
    resampling the same texts for both."""
    base = prim.get(BASELINE)
    if base is None:
        return {}
    out = {}
    for c, sc in prim.items():
        if c == BASELINE:
            continue
        if [x["id"] for x in sc] != [x["id"] for x in base]:
            raise ValueError(f"{c}: its texts are not bgtts's, so they cannot be paired")
        a = [x for x in sc if x["set"] in corpus.NON_STRESS]
        b = [x for x in base if x["set"] in corpus.NON_STRESS]
        am = [x for x in sc if x["set"] == "mixed"]
        bm = [x for x in base if x["set"] == "mixed"]
        out[c] = {"cer_non_stress_diff": _r(scoring.ratio(a, "char_edits", "ref_chars")
                                            - scoring.ratio(b, "char_edits", "ref_chars")),
                  "cer_non_stress_diff_ci95": scoring.paired_ci(a, b, "char_edits", "ref_chars", draws, SEED),
                  "term_recall_diff": _r(scoring.ratio(am, "terms_hit", "terms")
                                         - scoring.ratio(bm, "terms_hit", "terms")),
                  "term_recall_diff_ci95": scoring.paired_ci(am, bm, "terms_hit", "terms", draws, SEED)}
    return out


# -- listening ----------------------------------------------------------------------------------

def listening_summary(ratings: dict | None, key: dict | None) -> dict:
    """Per candidate from the operator's filled sheet: mean MOS, stress right / wrong / can't tell,
    feeling heard yes / partly / no, and how often a clip of it was among his two picks."""
    if not ratings or not key:
        return {}
    struck = {key["clips"][c]["stress_key"]["pair"] for c, r in ratings["clips"].items()
              if c in key["clips"] and "strike" in (r.get("notes") or "").lower() and key["clips"][c].get("stress_key")}
    out: dict = {}
    for code, k in key["clips"].items():
        o = out.setdefault(k["candidate"], {"mos": [], "stress": {"right": 0, "wrong": 0, "cant_tell": 0},
                                            "feeling": {"yes": 0, "partly": 0, "no": 0}, "picks": 0})
        r = ratings["clips"].get(code) or {}
        if r.get("mos") is not None:
            o["mos"].append(r["mos"])
        if k.get("stress_key") and k["stress_key"]["pair"] not in struck and r.get("stress"):
            heard = r["stress"].upper()
            o["stress"]["cant_tell" if heard == "?" else "right" if heard == "AB"[k["stress_key"]["reading"]]
                        else "wrong"] += 1
        if k["set"] == "emotion" and r.get("feeling") in ("yes", "partly", "no"):
            o["feeling"][r["feeling"]] += 1
    for p in ratings.get("picks", []):
        if p in key["clips"]:
            out[key["clips"][p]["candidate"]]["picks"] += 1
    for o in out.values():
        o["mos_n"] = len(o["mos"])
        o["mos_mean"] = _r(statistics.fmean(o["mos"])) if o["mos"] else None
        del o["mos"]
    return {"per_candidate": out, "struck_pairs": sorted(struck), "picks": ratings.get("picks", [])}


# -- selection ----------------------------------------------------------------------------------

def selection(summary: dict, licences: dict, listening: dict) -> dict:
    base = summary.get(BASELINE)
    mos = {c: (listening.get("per_candidate", {}).get(c) or {}).get("mos_mean") for c in summary}
    elig = {}
    for c, s in summary.items():
        cer, rtf = s["non_stress"]["cer"]["value"], s["speed"]["rtf"]["median"]
        if base is None:
            elig[c] = {"eligible": None, "why": "bgtts was not run, so the CER bar has no reference"}
            continue
        ok_cer = cer is not None and cer <= base["non_stress"]["cer"]["value"] + CER_SLACK + 1e-12
        ok_rtf = rtf is not None and rtf < RTF_MAX
        elig[c] = {"eligible": ok_cer and ok_rtf, "cer_non_stress": cer, "rtf_median": rtf,
                   "cer_bar": _r(base["non_stress"]["cer"]["value"] + CER_SLACK), "cer_ok": ok_cer, "rtf_ok": ok_rtf}

    def rank(pool):
        cands = [c for c in pool if elig.get(c, {}).get("eligible")]
        if any(mos[c] is None for c in cands):
            return {"order": None, "pending": "the MOS slots are empty until the operator's ratings are added",
                    "eligible": cands, "mos": {c: None for c in cands}}
        order = sorted(cands, key=lambda c: (-mos[c], summary[c]["non_stress"]["cer"]["value"]))
        return {"order": order, "eligible": cands, "mos": {c: mos[c] for c in cands}}

    return {"eligibility": elig, "ranking_all": rank(list(summary)),
            "ranking_product": rank([c for c in summary if c in PRODUCT]),
            "licence_groups": {c: licences.get(c) for c in summary},
            "rule": "eligible: pooled CER over the non-stress texts <= bgtts's + 0.02 and median RTF < 1; "
                    "ranked by mean MOS, a tie to the lower CER; a recommendation, not a decision"}


# -- the whole export ---------------------------------------------------------------------------

def derive(raws: list[dict], rts: list[dict], pins: dict, ratings: dict | None = None, key: dict | None = None,
           draws: int = DRAWS) -> dict:
    """Every figure of the export, from the raw records (and the ratings, once they exist)."""
    rt_by = {r["candidate"]: r for r in rts}
    summary, prim = {}, {}
    for raw in sorted(raws, key=lambda r: r["candidate"]):
        c = raw["candidate"]
        summary[c], prim[c] = summarize_candidate(raw, rt_by.get(c), draws)
        p = pins["candidates"][c]
        summary[c]["model"] = {"label": p["label"], "repo": p["repo"], "revision": p["revision"], "card": p["card"],
                               "licence": p["licence"], "product_use": p["product_use"],
                               "server": p["server"].get("pin") or p["server"].get("commit")}
    if "drama" in summary:
        mono = summary["drama"]["sets"]["mono"]["cer"]["value"]
        summary["drama"]["speaks_bulgarian"] = None if mono is None else mono <= DRAMA_MONO_CER_MAX
        summary["drama"]["quantization"] = "int4 (fishaudio/drama-3-int4), not the original weights"
    listening = listening_summary(ratings, key)
    for c, o in listening.get("per_candidate", {}).items():
        if c in summary:
            summary[c]["listening"] = o
    licences = {c: pins["candidates"][c]["licence_group"] for c in summary}
    return {"summary": summary, "paired_vs_bgtts": paired_vs_baseline(prim, draws),
            "listening": listening, "selection": selection(summary, licences, listening),
            "draws": draws, "seed": SEED}


def _f(x, n=3):
    return "—" if x is None else f"{x:.{n}f}"


def _ci(c):
    return "" if not c else f" ({c[0]:.3f}–{c[1]:.3f})"


def render_md(doc: dict) -> str:
    """The human-readable results page."""
    d = doc["derived"]
    lines = ["# Bulgarian TTS bake-off: results", "", "<!-- cspell:disable -->", "",
             f"Pre-registration `{doc['prereg']['path']}` at `{doc['prereg']['commit'][:12]}`; pins.json sha256 "
             f"`{doc['pins_sha256'][:16]}`. No pass/fail threshold: the operator chooses. Intervals are 95 % "
             f"bootstrap over texts ({d['draws']} draws, seed {d['seed']}).", ""]
    hdr = ["candidate", "CER all", "CER non-stress", "WER all", "term recall (mixed)", "terms in Cyrillic",
           "TTFA median s (p10–p90)", "streamed", "RTF median (p10–p90)", "peak GPU MiB", "licence"]
    rows = []
    for c, s in d["summary"].items():
        sp = s["speed"]
        t, r = sp["time_to_first_audio_s"], sp["rtf"]
        mx = s["sets"]["mixed"]
        rows.append([c, _f(s["all"]["cer"]["value"]) + _ci(s["all"]["cer"]["ci95"]),
                     _f(s["non_stress"]["cer"]["value"]) + _ci(s["non_stress"]["cer"]["ci95"]),
                     _f(s["all"]["wer"]["value"]) + _ci(s["all"]["wer"]["ci95"]),
                     _f(mx["term_recall"]["value"]) + _ci(mx["term_recall"]["ci95"]), str(mx["terms_cyrillic"]),
                     f"{_f(t['median'])} ({_f(t['p10'])}–{_f(t['p90'])})",
                     "yes" if sp["streamed"] is True else "not streaming" if sp["streamed"] is False else str(sp["streamed"]),
                     f"{_f(r['median'])} ({_f(r['p10'])}–{_f(r['p90'])})",
                     ", ".join(f"GPU {k}: {v}" for k, v in (s["peak_gpu_memory_mib"] or {}).items()) or "CPU",
                     s["model"]["product_use"]])
    lines += realvoice.md_table(hdr, rows) + [""]
    lines += ["## CER per set", ""]
    rows = [[c] + [_f(s["sets"][k]["cer"]["value"]) + _ci(s["sets"][k]["cer"]["ci95"]) for k in corpus.SETS]
            for c, s in d["summary"].items()]
    lines += realvoice.md_table(["candidate", *corpus.SETS], rows) + [""]
    if "omni-bg" in d["summary"] and "stress_marked" in d["summary"]["omni-bg"]:
        sm = d["summary"]["omni-bg"]["stress_marked"]
        lines += [f"omni-bg with the key's stress marks (secondary, never pooled): CER {_f(sm['cer']['value'])}"
                  f"{_ci(sm['cer']['ci95'])} over {sm['texts']} texts.", ""]
    if "drama" in d["summary"]:
        sb = d["summary"]["drama"].get("speaks_bulgarian")
        lines += [f"drama (int4 quantization): mono CER {_f(d['summary']['drama']['sets']['mono']['cer']['value'])}; "
                  + ("reported as not speaking Bulgarian (mono CER above 0.5)." if sb is False else
                     "within the 0.5 mono CER rule." if sb else "no mono figure."), ""]
    if d["paired_vs_bgtts"]:
        lines += ["## Paired differences against bgtts", ""]
        rows = [[c, _f(p["cer_non_stress_diff"]) + _ci(p["cer_non_stress_diff_ci95"]),
                 _f(p["term_recall_diff"]) + _ci(p["term_recall_diff_ci95"])] for c, p in d["paired_vs_bgtts"].items()]
        lines += realvoice.md_table(["candidate", "Δ CER non-stress", "Δ term recall"], rows) + [""]
    sel = d["selection"]
    lines += ["## Selection (a recommendation, not a decision)", "", sel["rule"] + ".", ""]
    rows = [[c, str(e.get("eligible")), _f(e.get("cer_non_stress")), _f(e.get("rtf_median")),
             str((d["summary"][c].get("listening") or {}).get("mos_mean") or "—"), sel["licence_groups"][c] or "—"]
            for c, e in sel["eligibility"].items()]
    lines += realvoice.md_table(["candidate", "eligible", "CER non-stress", "RTF median", "mean MOS", "licence group"],
                                rows) + [""]
    for name in ("ranking_all", "ranking_product"):
        rk = sel[name]
        lines.append(f"- {name.replace('_', ' ')}: " + (" > ".join(rk["order"]) if rk["order"] is not None
                                                       else f"pending ({rk['pending']}); eligible: "
                                                       f"{', '.join(rk['eligible']) or 'none'}"))
    lines += ["", "omni-bg, higgs and bgtts stay demo or research choices; drama is licence-restricted.", ""]
    if doc.get("uploads"):
        lines += ["## Copies to the listening device", ""]
        for u in doc["uploads"]:
            lines.append(f"- {u['stage']}: {len(u['files'])} files, verified {u['verified']}")
        lines.append("")
    return "\n".join(lines)
