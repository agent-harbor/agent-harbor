#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Build the Bulgarian export (results/<date>-bulgarian.{json,md}) from the
raw runs: the STT run, each TTS candidate's synthesis run, the round-trip
run and the fetch record (preregistration.md § Export).

    python3 export.py --stt-run S.json --tts-run T.json ... --roundtrip-run R.json \
        --fetch F.json --out results/2026-11-27-bulgarian

The export carries the raw records (every transcript, every synthesis time)
and the figures derived from them (`derived`); check_bulgarian_results.py
recomputes `derived` from the raw records with this module's own functions
and compares. No pass/fail threshold was set: the figures and the best
condition go back to the operator.

Standard library only.
"""

from __future__ import annotations

import argparse
import json
import statistics
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import bg_stt as bench  # noqa: E402
import fixture  # noqa: E402
import scoring  # noqa: E402
import tts  # noqa: E402

SCHEMA = "voice-poc.bulgarian.results.v1"
SETS = {"mono": ("mono",), "mix": ("mix",), "bg": ("mono", "mix"), "en": ("en",),
        fixture.SECONDARY_SET: (fixture.SECONDARY_SET,)}
BEST_RULE = ("the lowest pooled CER over the 70 Bulgarian sentences (B-mono + B-mix); a tie goes to the higher "
             "B-mix identifier recall, then to the earlier condition in bench.CONDITIONS (turbo first)")
# The pre-registered paired comparisons: (label, a, b), a − b, for every
# combination of the two other factors.
FACTORS = {"model": ("large-v3", "turbo"), "language": ("auto", "bg"),
           "prompt ids": ("ids", "none"), "prompt ids+bg": ("ids+bg", "none"), "hint": ("ids+bg", "ids")}


def items_by_id() -> dict:
    return {it["id"]: it for it in fixture.items()}


def stt_scores(stt_run: dict) -> dict:
    """{condition: {id: score}} from the run's fixture requests (an error scores as an empty transcript)."""
    by = items_by_id()
    out: dict = {c: {} for c in bench.CONDITIONS}
    for r in stt_run["requests"]:
        if r.get("kind") != "fixture":
            continue
        if r["id"] in out[r["condition"]]:
            raise ValueError(f"{r['id']} under {r['condition']} was sent twice")
        out[r["condition"]][r["id"]] = scoring.score(by[r["id"]], r.get("text") or "")
    return out


def set_scores(per_id: dict, kinds: tuple) -> list[dict]:
    return [per_id[it["id"]] for it in fixture.items() if it["set"] in kinds and it["id"] in per_id]


def best_condition(scores: dict) -> dict:
    """The pre-registered best condition (BEST_RULE)."""
    ranked = []
    for k, c in enumerate(bench.CONDITIONS):
        bg = set_scores(scores[c], SETS["bg"])
        mix = set_scores(scores[c], SETS["mix"])
        ranked.append((scoring.ratio(bg, "char_edits", "ref_chars"), -(scoring.ratio(mix, "ids_hit", "ids") or 0), k, c))
    cer, neg_recall, _, c = min(ranked)
    return {"condition": c, "cer_bg": round(cer, 4), "identifier_recall_mix": round(-neg_recall, 4), "rule": BEST_RULE}


def condition_figures(scores: dict, stt_run: dict, draws: int) -> dict:
    out = {}
    reqs: dict = {}
    for r in stt_run["requests"]:
        if r.get("kind") == "fixture":
            reqs.setdefault(r["condition"], []).append(r)
    by = items_by_id()
    for c in bench.CONDITIONS:
        rs = reqs.get(c, [])
        secs = [r["secs"] for r in rs if r.get("secs") is not None]
        fig = {name: scoring.summarize(set_scores(scores[c], kinds), draws) for name, kinds in SETS.items()}
        fig["latency_secs"] = {"p50": scoring.pct(secs, 0.5), "p95": scoring.pct(secs, 0.95), "n": len(secs)}
        fig["errors"] = sum(1 for r in rs if r.get("error"))
        langs: dict = {}
        for r in rs:
            s = by[r["id"]]["set"]
            key = "bg" if s in ("mono", "mix") else "en"
            langs.setdefault(key, {}).setdefault(str(r.get("language")), 0)
            langs[key][str(r.get("language"))] += 1
        fig["detected_language"] = langs
        if bench.parse(c)["language"] is None:
            n_bg = sum(langs.get("bg", {}).values())
            n_en = sum(langs.get("en", {}).values())
            fig["language_flips"] = {
                "bg_not_bg": sum(v for k, v in langs.get("bg", {}).items() if k != "bg"), "bg_n": n_bg,
                "en_not_en": sum(v for k, v in langs.get("en", {}).items() if k != "en"), "en_n": n_en}
        out[c] = fig
    return out


def paired(scores: dict, best: str, draws: int) -> dict:
    """Each condition against the best (CER on the 70 Bulgarian, recall on B-mix), and the factor contrasts."""
    def diff(a: str, b: str) -> dict:
        abg, bbg = set_scores(scores[a], SETS["bg"]), set_scores(scores[b], SETS["bg"])
        amx, bmx = set_scores(scores[a], SETS["mix"]), set_scores(scores[b], SETS["mix"])
        return {"cer_bg": round(scoring.ratio(abg, "char_edits", "ref_chars") - scoring.ratio(bbg, "char_edits", "ref_chars"), 4),
                "cer_bg_ci95": scoring.paired_ci(abg, bbg, "char_edits", "ref_chars", draws),
                "identifier_recall_mix": round((scoring.ratio(amx, "ids_hit", "ids") or 0) - (scoring.ratio(bmx, "ids_hit", "ids") or 0), 4),
                "identifier_recall_mix_ci95": scoring.paired_ci(amx, bmx, "ids_hit", "ids", draws)}

    out = {"vs_best": {c: diff(c, best) for c in bench.CONDITIONS if c != best}, "factors": {}}
    for label, (a, b) in FACTORS.items():
        for c in bench.CONDITIONS:
            parts = c.split("|")
            pos = 0 if label == "model" else 1 if label == "language" else 2
            if parts[pos] != b:
                continue
            other = "|".join(parts[:pos] + [a] + parts[pos + 1:])
            out["factors"][f"{label}: {other} − {c}"] = diff(other, c)
    return out


def tts_figures(tts_runs: list[dict], fetch_rec: dict, rt_run: dict | None, draws: int) -> dict:
    by = items_by_id()
    rt: dict = {}
    if rt_run:
        for r in rt_run["requests"]:
            k = (r["candidate"], r["id"], r["form"])
            if k in rt:
                raise ValueError(f"round trip {k} sent twice")
            rt[k] = r
    out = {}
    for run in tts_runs:
        name = run["candidate"]
        rtfs = [j["rtf"] for j in run["items"] if j.get("rtf") is not None]
        fig = {"label": tts.CANDIDATES.get(name, {}).get("label", "Daria (macOS say), baseline"),
               "syntheses": len(run["items"]), "empty_audio": sum(1 for j in run["items"] if not j.get("wav")),
               "rtf": {"p10": scoring.pct(rtfs, 0.1), "p50": scoring.pct(rtfs, 0.5), "p90": scoring.pct(rtfs, 0.9),
                       "n": len(rtfs)},
               "m4_load1": {"before": run["load_before"]["loadavg"][0], "after": run["load_after"]["loadavg"][0],
                            "median_during": statistics.median(j["m4_load1"] for j in run["items"])},
               "threads": run["threads"]}
        if name in tts.CANDIDATES:
            c = tts.CANDIDATES[name]
            f = fetch_rec.get(name, {})
            files = f.get("files", []) + [x for e in f.get("extra", []) for x in e.get("files", [])]
            fig.update(source=json.loads(json.dumps({"repo": c["repo"], "revision": c["revision"], "extra": c.get("extra", [])})),
                       licence=c["licence"], commercial=c["commercial"], download_bytes=sum(x["bytes"] for x in files))
        if rt_run:
            groups = {"mono ref": ("mono", "ref"), "mix ref": ("mix", "ref"), "mix spoken": ("mix", "spoken")}
            rtf = {}
            for g, (kind, form) in groups.items():
                sc = []
                for j in run["items"]:
                    if j["form"] != form or by[j["id"]]["set"] != kind:
                        continue
                    r = rt.get((name, j["id"], form))
                    sc.append(scoring.score(by[j["id"]], (r or {}).get("text") or ""))
                rtf[g] = scoring.summarize(sc, draws)
            fig["round_trip"] = rtf
        out[name] = fig
    return out


def derive(raw: dict, draws: int = scoring.DRAWS) -> dict:
    scores = stt_scores(raw["stt_run"])
    best = best_condition(scores)
    return {"conditions": condition_figures(scores, raw["stt_run"], draws), "best_condition": best,
            "paired": paired(scores, best["condition"], draws),
            "tts": tts_figures(raw["tts_runs"], raw["fetch"], raw.get("roundtrip_run"), draws)}


def build_export(stt_run: dict, tts_runs: list[dict], rt_run: dict | None, fetch_rec: dict,
                 draws: int = scoring.DRAWS) -> dict:
    manifest = fixture.cm.load_manifest(fixture.MANIFEST)
    raw = {"stt_run": stt_run, "tts_runs": tts_runs, "roundtrip_run": rt_run, "fetch": fetch_rec}
    return {"schema": SCHEMA, "prereg_commit": stt_run.get("prereg_commit"), "manifest_sha256": manifest["corpus_sha256"],
            "macos": manifest["macos"], "draws": draws, "seed": scoring.SEED, "conditions": list(bench.CONDITIONS),
            "raw": raw, "derived": derive(raw, draws)}


def cell(s: str) -> str:
    """A table cell's text, with the condition separator `|` escaped (GFM tables)."""
    return s.replace("|", "\\|")


def fmt_ci(v, c) -> str:
    return "–" if v is None else f"{v:.3f} ({c[0]:.3f}–{c[1]:.3f})" if c else f"{v:.3f}"


def markdown(export: dict, stem: str) -> str:
    d = export["derived"]
    best = d["best_condition"]
    lines = ["<!-- cspell:disable -->", "", f"# Bulgarian voice test ({stem})", "",
             f"Pre-registration commit `{export['prereg_commit']}`; corpus sha256 `{export['manifest_sha256']}`; "
             f"macOS {export['macos']}. 95 % percentile bootstrap intervals over utterances ({export['draws']} draws). "
             "No pass/fail threshold was set.", "",
             f"**Best condition:** `{best['condition']}`: CER {best['cer_bg']:.3f} on the 70 Bulgarian sentences, "
             f"identifier recall {best['identifier_recall_mix']:.3f} on B-mix. Rule: {best['rule']}.", "",
             "## STT conditions", "",
             "| condition | CER B-mono | CER B-mix | WER B-mono | WER B-mix | id recall | ids in Cyrillic | E-ctl WER (Daria) "
             "| E-ctl WER (Samantha) | p50 / p95 s | errors |",
             "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |"]
    for c, f in d["conditions"].items():
        m, x, e, s = f["mono"], f["mix"], f["en"], f[fixture.SECONDARY_SET]
        lines.append(f"| `{cell(c)}` | {fmt_ci(m.get('cer'), m.get('cer_ci95'))} | {fmt_ci(x.get('cer'), x.get('cer_ci95'))} | "
                     f"{fmt_ci(m.get('wer'), m.get('wer_ci95'))} | {fmt_ci(x.get('wer'), x.get('wer_ci95'))} | "
                     f"{fmt_ci(x.get('identifier_recall'), x.get('identifier_recall_ci95'))} | "
                     f"{fmt_ci(x.get('identifier_cyrillic_share'), x.get('identifier_cyrillic_share_ci95'))} | "
                     f"{fmt_ci(e.get('wer'), e.get('wer_ci95'))} | {fmt_ci(s.get('wer'), s.get('wer_ci95'))} | "
                     f"{f['latency_secs']['p50']} / {f['latency_secs']['p95']} | {f['errors']} |")
    lines += ["", "Auto-detect language flips (Bulgarian items not detected as `bg`; English items not `en`):", ""]
    for c, f in d["conditions"].items():
        if "language_flips" in f:
            lf = f["language_flips"]
            lines.append(f"- `{c}`: {lf['bg_not_bg']} of {lf['bg_n']} Bulgarian; {lf['en_not_en']} of {lf['en_n']} English")
    lines += ["", "## Factor contrasts (a − b, paired)", "", "| contrast | Δ CER (70 bg) | Δ id recall (B-mix) |",
              "| --- | --- | --- |"]
    for k, v in d["paired"]["factors"].items():
        lines.append(f"| {cell(k)} | {fmt_ci(v['cer_bg'], v['cer_bg_ci95'])} | "
                     f"{fmt_ci(v['identifier_recall_mix'], v['identifier_recall_mix_ci95'])} |")
    lines += ["", "## TTS on m4's CPU", "",
              "| voice | licence | commercial | download | RTF p10 / p50 / p90 | m4 load (median) | round-trip CER B-mono "
              "| CER B-mix (written) | id recall (written) | id recall (spoken form) |",
              "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |"]
    for name, f in d["tts"].items():
        rt = f.get("round_trip", {})
        mo, mr, ms = rt.get("mono ref", {}), rt.get("mix ref", {}), rt.get("mix spoken", {})
        lic = "; ".join(f"{k}: {v}" for k, v in f.get("licence", {}).items()) or "macOS system voice"
        size = f"{f['download_bytes'] / 2**20:.0f} MiB" if "download_bytes" in f else "–"
        lines.append(f"| {f['label']} | {lic} | {f.get('commercial', '–')} | {size} | "
                     f"{f['rtf']['p10']} / {f['rtf']['p50']} / {f['rtf']['p90']} | {f['m4_load1']['median_during']} | "
                     f"{fmt_ci(mo.get('cer'), mo.get('cer_ci95'))} | {fmt_ci(mr.get('cer'), mr.get('cer_ci95'))} | "
                     f"{fmt_ci(mr.get('identifier_recall'), mr.get('identifier_recall_ci95'))} | "
                     f"{fmt_ci(ms.get('identifier_recall'), ms.get('identifier_recall_ci95'))} |")
    lines.append("")
    return "\n".join(lines)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--stt-run", required=True)
    ap.add_argument("--tts-run", action="append", required=True)
    ap.add_argument("--roundtrip-run")
    ap.add_argument("--fetch", required=True)
    ap.add_argument("--out", required=True, help="results/<date>-bulgarian (no extension)")
    a = ap.parse_args(argv)
    load = lambda p: json.loads(Path(p).read_text())  # noqa: E731
    export = build_export(load(a.stt_run), [load(p) for p in a.tts_run],
                          load(a.roundtrip_run) if a.roundtrip_run else None, load(a.fetch))
    stem = Path(a.out)
    # Compact: the raw records make an indented export exceed the repo's 1 MB file limit.
    stem.with_suffix(".json").write_text(json.dumps(export, ensure_ascii=False, separators=(",", ":")) + "\n")
    stem.with_suffix(".md").write_text(markdown(export, stem.name))
    print(f"wrote {stem}.json and {stem}.md")
    return 0


if __name__ == "__main__":
    sys.exit(main())
