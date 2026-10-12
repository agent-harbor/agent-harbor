# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Turns wakeid's raw results (plus an openWakeWord pass) into report-<set>.md.

    python report.py RESULTS_JSON --out report-<set>.md [--lead 0.5] [--no-oww]

See README.md for what the numbers mean.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import statistics
import time
import wave
from collections import defaultdict
from pathlib import Path

import numpy as np

OWW_DIR = Path.home() / ".cache/agent-harbor/voice-poc/wake-and-voice-id/models/openwakeword"
OWW_THRESHOLDS = [0.3, 0.5, 0.7]
LEADS = [0.3, 0.5, 0.8]
ASR_SIM = 0.8


# --------------------------------------------------------------------------- helpers


def pct(a: int, b: int) -> str:
    return f"{a}/{b} ({100 * a / b:.0f}%)" if b else "–"


def mb(n: int) -> str:
    return f"{n / 1e6:.1f} MB"


def table(headers: list[str], rows: list[list]) -> str:
    out = ["| " + " | ".join(headers) + " |", "|" + "|".join("---" for _ in headers) + "|"]
    out += ["| " + " | ".join(str(c) for c in r) + " |" for r in rows]
    return "\n".join(out)


def lev(a: str, b: str) -> int:
    prev = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        cur = [i]
        for j, cb in enumerate(b, 1):
            cur.append(min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (ca != cb)))
        prev = cur
    return prev[-1]


def words(text: str) -> list[str]:
    return re.findall(r"[a-z']+", text.lower())


def asr_name_match(text: str, name: str, sim: float = ASR_SIM) -> tuple[bool, float]:
    """Does the transcript open with the name? Fuzzy (Levenshtein ratio) so
    'Harbour'/'Harber' count, 'Harper' does not."""
    n = "".join(words(name))
    w = words(text)
    k = len(words(name))
    best = 0.0
    # Also allow the name to be split/merged by the recognizer (k-1..k+1 words).
    for kk in {max(1, k - 1), k, k + 1}:
        cand = "".join(w[:kk])
        if cand:
            best = max(best, 1 - lev(cand, n) / max(len(cand), len(n)))
    return best >= sim, best


def seg_for(segments: list[list[float]], t: float) -> int | None:
    """Index of the VAD segment holding time t (the last one starting before t
    + 0.2 s: keyword timestamps can lead the VAD onset slightly)."""
    idx = None
    for i, (a, _b) in enumerate(segments):
        if a <= t + 0.2:
            idx = i
    return idx


def eer(tgt: list[float], imp: list[float]) -> tuple[float, float]:
    if not tgt or not imp:
        return float("nan"), float("nan")
    t = np.sort(np.array(tgt))
    m = np.sort(np.array(imp))
    best = (2.0, 0.0, 0.0)
    for th in np.unique(np.concatenate([t, m])):
        far = np.mean(m >= th)
        frr = np.mean(t < th)
        if abs(far - frr) < best[0]:
            best = (abs(far - frr), (far + frr) / 2, float(th))
    return best[1], best[2]


def thr_at_far(imp: list[float], tgt: list[float], far: float) -> tuple[float, float]:
    """Lowest threshold with FAR <= far, and the FRR it costs."""
    m = np.sort(np.array(imp))
    if len(m) == 0:
        return float("nan"), float("nan")
    # threshold just above the k-th highest impostor score
    k = int(np.floor(far * len(m)))
    th = float(m[len(m) - k - 1]) + 1e-6 if k < len(m) else float(m[0])
    frr = float(np.mean(np.array(tgt) < th)) if tgt else float("nan")
    return th, frr


# --------------------------------------------------------------------------- openWakeWord


def read_wav_i16(path: str) -> np.ndarray:
    with wave.open(path) as w:
        return np.frombuffer(w.readframes(w.getnframes()), np.int16)


def run_oww(files: list[dict]) -> dict | None:
    try:
        from openwakeword.model import Model
    except Exception as e:  # pragma: no cover
        print(f"openWakeWord unavailable: {e}")
        return None
    model_path = OWW_DIR / "hey_jarvis_v0.1.onnx"
    if not model_path.exists():
        from openwakeword import utils

        OWW_DIR.mkdir(parents=True, exist_ok=True)
        utils.download_models(["hey_jarvis"], target_directory=str(OWW_DIR))
    m = Model(
        wakeword_models=[str(model_path)], inference_framework="onnx",
        melspec_model_path=str(OWW_DIR / "melspectrogram.onnx"),
        embedding_model_path=str(OWW_DIR / "embedding_model.onnx"),
    )
    key = list(m.models.keys())[0]
    out = {"model": "openWakeWord hey_jarvis v0.1", "size_bytes": sum(
        os.path.getsize(OWW_DIR / f) for f in ["melspectrogram.onnx", "embedding_model.onnx", "hey_jarvis_v0.1.onnx"]),
        "max": [], "first": [], "ms": []}
    for f in files:
        x = read_wav_i16(f["path"])
        x = np.concatenate([x, np.zeros(16000, np.int16)])
        m.reset()
        t0 = time.perf_counter()
        scores = []
        for i in range(0, len(x) - 1279, 1280):
            scores.append(float(m.predict(x[i : i + 1280])[key]))
        out["ms"].append((time.perf_counter() - t0) * 1e3)
        s = np.array(scores)
        out["max"].append(float(s.max()) if len(s) else 0.0)
        out["first"].append({str(th): (float(np.argmax(s >= th)) * 0.08 if (s >= th).any() else None) for th in OWW_THRESHOLDS})
    return out


# --------------------------------------------------------------------------- wake word


def kws_groups(files: list[dict], name: str) -> dict[str, list[int]]:
    """Trial groups for one wake name, over main-set files only."""
    g = defaultdict(list)
    for i, f in enumerate(files):
        if f.get("role") == "impostor":
            continue
        k, n = f["kind"], (f.get("name") or "")
        if k == "positive" and n == name and f.get("style") == "hey":
            g["hey_prefixed"].append(i)  # "Hey Jarvis, ...": the name is not first
        elif k == "positive" and n == name:
            g["positive"].append(i)
        elif k == "near_miss" and n == name:
            g["near_miss"].append(i)
        elif k == "neutral":
            g["neutral"].append(i)
        elif k == "enroll":
            g["long_speech"].append(i)
        else:
            g["other_name"].append(i)
    return g


GROUP_LABEL = {
    "positive": "positive (name first)",
    "near_miss": "near-miss",
    "neutral": "neutral",
    "other_name": "other name / its near-misses",
    "long_speech": "enrollment passages (~10 s)",
}
NEG_GROUPS = ["near_miss", "neutral", "other_name", "long_speech"]


def accepted(f: dict, hits: list[dict], lead: float | None, asr: bool, name: str, sim: float = ASR_SIM) -> bool:
    """Does any hit survive the rules? lead=None: raw spotter. Otherwise the
    first keyword token must be within `lead` s of its VAD segment's onset,
    and with asr=True the transcript of that segment must open with the name."""
    for h in hits:
        if lead is None:
            return True
        si = seg_for(f["segments"], h["t"])
        if si is None:
            continue
        if h["t"] - f["segments"][si][0] > lead:
            continue
        if asr:
            txt = next((a["text"] for a in f["asr"] if a["seg"] == si), "")
            if not asr_name_match(txt, name, sim)[0]:
                continue
        return True
    return False


def wake_section(d: dict, files: list[dict], lead: float) -> tuple[str, dict]:
    md = []
    summary = {}
    names = sorted({k["name"] for k in d["kws"]})
    for name in names:
        g = kws_groups(files, name)
        if not g["positive"]:
            continue
        md.append(f"\n### Wake name \"{name.capitalize()}\"\n")
        md.append(
            f"Trials (main set): {len(g['positive'])} positives, {len(g['near_miss'])} near-misses, "
            f"{len(g['neutral'])} neutral, {len(g['other_name'])} other-name, {len(g['long_speech'])} long passages. "
            f"\"rule\" = first keyword token within {lead:.1f} s of the speech onset (Silero VAD segment start); "
            f"\"+ASR\" = rule, and whisper tiny.en's transcript of the segment's first {d['asr_window']:.1f} s opens with the name "
            f"(Levenshtein ratio ≥ {ASR_SIM}).\n"
        )
        models = [k for k in d["kws"] if k["name"] == name]
        # Sweep table per model.
        best_rows = []
        for k in models:
            rows = []
            best = None
            for c in k["configs"]:
                pos = sum(accepted(files[i], c["hits"][i], None, False, name) for i in g["positive"])
                pos_r = sum(accepted(files[i], c["hits"][i], lead, False, name) for i in g["positive"])
                neg_idx = g["near_miss"] + g["neutral"] + g["other_name"] + g["long_speech"]
                fa = {grp: sum(accepted(files[i], c["hits"][i], None, False, name) for i in g[grp]) for grp in NEG_GROUPS}
                fa_r = sum(accepted(files[i], c["hits"][i], lead, False, name) for i in neg_idx)
                fa_all = sum(fa.values())
                rows.append([f"{c['score']:.1f}", f"{c['threshold']:.2f}", pct(pos, len(g["positive"])),
                             pct(fa["near_miss"], len(g["near_miss"])), pct(fa["neutral"], len(g["neutral"])),
                             pct(fa["other_name"], len(g["other_name"])), pct(fa["long_speech"], len(g["long_speech"])),
                             pct(pos_r, len(g["positive"])), pct(fa_r, len(neg_idx))])
                key = (pos_r, -fa_r, -fa_all, c["threshold"])
                if best is None or key > best[0]:
                    best = (key, c)
            md.append(f"\n**{k['model']}** ({mb(k['size_bytes'])}; keywords `{k['keywords'].replace(chr(10), ' | ')}`)\n")
            md.append(table(["boost", "threshold", "positives hit", "near-miss FA", "neutral FA", "other-name FA",
                             "long-speech FA", "positives (rule)", "all negatives FA (rule)"], rows))
            best_rows.append((k, best[1]))

        # Chosen configs side by side: raw -> rule -> +ASR, CPU, latency.
        md.append(
            "\n**Best config per model** (most positives kept under the rule, then fewest false accepts, then the highest threshold):\n"
        )
        rows = []
        for k, c in best_rows:
            P = g["positive"]
            N = {grp: g[grp] for grp in ["near_miss", "neutral", "other_name", "long_speech"]}
            allneg = sum(N.values(), [])

            def cnt(idx, lead_, asr_):
                return sum(accepted(files[i], c["hits"][i], lead_, asr_, name) for i in idx)

            lat = [h["det"] - h["t"] for i in P for h in c["hits"][i][:1]]
            rows.append([
                k["model"], f"{c['score']:.1f} / {c['threshold']:.2f}",
                pct(cnt(P, None, False), len(P)), pct(cnt(allneg, None, False), len(allneg)),
                pct(cnt(P, lead, False), len(P)), pct(cnt(N["near_miss"], lead, False), len(N["near_miss"])), pct(cnt(allneg, lead, False), len(allneg)),
                pct(cnt(P, lead, True), len(P)), pct(cnt(N["near_miss"], lead, True), len(N["near_miss"])), pct(cnt(allneg, lead, True), len(allneg)),
                f"{k['seq_ms_per_s']:.1f}", f"{statistics.median(lat):.2f} s" if lat else "–",
            ])
            summary[(name, k["model"])] = (c, rows[-1])
        md.append(table(["model", "boost / thr", "pos raw", "neg FA raw", "pos rule", "near-miss FA rule",
                         "neg FA rule", "pos +ASR", "near-miss FA +ASR", "neg FA +ASR", "ms per s audio (1 thread)", "hit reported after name onset (median)"], rows))

        # Onset-rule sensitivity for the first model's best config.
        k0, c0 = best_rows[0]
        md.append(f"\n**Onset-rule tolerance** ({k0['model']}, boost {c0['score']:.1f}, threshold {c0['threshold']:.2f}):\n")
        rows = []
        for L in LEADS:
            rows.append([f"{L:.1f} s", pct(sum(accepted(files[i], c0["hits"][i], L, False, name) for i in g["positive"]), len(g["positive"])),
                         pct(sum(accepted(files[i], c0["hits"][i], L, False, name) for i in g["near_miss"]), len(g["near_miss"]))])
        md.append(table(["max lead", "positives kept", "near-miss FA"], rows))
        leads = [h["t"] - files[i]["segments"][seg_for(files[i]["segments"], h["t"])][0]
                 for i in g["positive"] for h in c0["hits"][i][:1] if seg_for(files[i]["segments"], h["t"]) is not None]
        mid = [h["t"] - files[i]["segments"][seg_for(files[i]["segments"], h["t"])][0]
               for i in g["near_miss"] for h in c0["hits"][i] if seg_for(files[i]["segments"], h["t"]) is not None]
        if leads:
            md.append(f"\nKeyword start minus speech onset: positives median {statistics.median(leads):.2f} s (max {max(leads):.2f} s)"
                      + (f"; near-miss hits median {statistics.median(mid):.2f} s (min {min(mid):.2f} s)." if mid else "."))

        # How strict the ASR name match should be.
        rows = []
        negs = sum((g[x] for x in NEG_GROUPS), [])
        for sim in [0.5, 0.6, 0.7, 0.8, 0.9]:
            rows.append([f"{sim:.1f}", pct(sum(accepted(files[i], c0["hits"][i], lead, True, name, sim) for i in g["positive"]), len(g["positive"])),
                         pct(sum(accepted(files[i], c0["hits"][i], lead, True, name, sim) for i in g["near_miss"]), len(g["near_miss"])),
                         pct(sum(accepted(files[i], c0["hits"][i], lead, True, name, sim) for i in negs), len(negs))])
        md.append(f"\n**ASR name-match strictness** ({k0['model']}, after the onset rule; Levenshtein ratio of the first transcript word(s) to the name):\n")
        md.append(table(["min similarity", "positives kept", "near-miss FA", "all negatives FA"], rows))

        # Which near-misses fire (raw / after rule / after ASR), first model.
        rows = []
        texts = defaultdict(lambda: [0, 0, 0, 0])
        for grp in ["near_miss", "other_name", "neutral", "long_speech"]:
            for i in g[grp]:
                f = files[i]
                t = texts[(GROUP_LABEL[grp], f["text"])]
                t[0] += 1
                t[1] += accepted(f, c0["hits"][i], None, False, name)
                t[2] += accepted(f, c0["hits"][i], lead, False, name)
                t[3] += accepted(f, c0["hits"][i], lead, True, name)
        for (grp, text), (n, a, b, c) in sorted(texts.items(), key=lambda kv: (-kv[1][1], kv[0])):
            if a:
                rows.append([grp, text, f"{a}/{n}", f"{b}/{n}", f"{c}/{n}"])
        if rows:
            md.append(f"\nFalse accepts by prompt ({k0['model']}):\n")
            md.append(table(["group", "prompt", "raw", "rule", "+ASR"], rows))
        # Positives missed, per speaker.
        per = defaultdict(lambda: [0, 0, 0])
        for i in g["positive"]:
            s = files[i]["speaker"]
            per[s][0] += 1
            per[s][1] += accepted(files[i], c0["hits"][i], lead, False, name)
            per[s][2] += accepted(files[i], c0["hits"][i], lead, True, name)
        md.append(f"\nPositives kept per speaker ({k0['model']}):\n")
        md.append(table(["speaker", "rule", "+ASR"], [[s, pct(v[1], v[0]), pct(v[2], v[0])] for s, v in sorted(per.items())]))
        if g["hey_prefixed"]:
            hp = g["hey_prefixed"]
            md.append(f"\n\"Hey {name.capitalize()}, …\" utterances ({k0['model']}; not counted above): raw {pct(sum(accepted(files[i], c0['hits'][i], None, False, name) for i in hp), len(hp))}, "
                      f"rule {pct(sum(accepted(files[i], c0['hits'][i], lead, False, name) for i in hp), len(hp))}, "
                      f"+ASR {pct(sum(accepted(files[i], c0['hits'][i], lead, True, name) for i in hp), len(hp))}.")
        missed = [f"{files[i]['speaker']}: “{files[i]['text']}” (ASR: “{(files[i]['asr'] or [{'text': ''}])[0]['text']}”)"
                  for i in g["positive"] if not accepted(files[i], c0["hits"][i], lead, True, name)]
        if missed:
            md.append("\nPositives rejected after rule + ASR:\n\n" + "\n".join(f"- {m}" for m in missed[:25]))
    if d.get("asr_seq_ms_per_clip"):
        md.append(f"\nASR confirmation cost ({d['asr_model']}, {mb(d['asr_size_bytes'])}): {d['asr_seq_ms_per_clip']:.0f} ms "
                  f"per {d['asr_window']:.1f} s clip on one thread, run only after a keyword hit.")
    return "\n".join(md), summary


def oww_section(oww: dict, files: list[dict]) -> str:
    md = ["\n### Reference: openWakeWord \"hey jarvis\"\n"]
    md.append("A dedicated, pre-trained wake-phrase model (melspectrogram + shared embedding + 1 small classifier). "
              "It only knows phrases it was trained on; it cannot be pointed at an arbitrary name.\n")
    hey = [i for i, f in enumerate(files) if f.get("role") != "impostor" and f["kind"] == "positive" and f.get("name") == "jarvis" and f.get("style") == "hey"]
    bare = [i for i, f in enumerate(files) if f.get("role") != "impostor" and f["kind"] == "positive" and f.get("name") == "jarvis" and f.get("style") != "hey"]
    neg = [i for i, f in enumerate(files) if f.get("role") != "impostor" and not (f["kind"] == "positive" and f.get("name") == "jarvis")]
    rows = []
    for th in OWW_THRESHOLDS:
        hit = lambda i: oww["max"][i] >= th
        rows.append([f"{th:.1f}", pct(sum(map(hit, hey)), len(hey)), pct(sum(map(hit, bare)), len(bare)), pct(sum(map(hit, neg)), len(neg))])
    md.append(table(["threshold", "\"Hey Jarvis, …\"", "\"Jarvis, …\" (no hey)", "all other utterances FA"], rows))
    audio = sum(files[i]["dur"] + 1.0 for i in range(len(files)) if files[i].get("role") != "impostor")
    ms = sum(oww["ms"][i] for i in range(len(files)) if files[i].get("role") != "impostor")
    md.append(f"\nSize {mb(oww['size_bytes'])} (all three ONNX files); {ms / audio:.1f} ms per second of audio (Python loop, onnxruntime).")
    return "\n".join(md)


# --------------------------------------------------------------------------- speaker verification


def spk_section(d: dict, files: list[dict], target: str | None) -> tuple[str, list]:
    md = []
    speakers = sorted({f["speaker"] for f in files})
    enroll = {s: [i for i, f in enumerate(files) if f["speaker"] == s and f["kind"] == "enroll"] for s in speakers}
    if target:
        targets = [target] if enroll.get(target) else []
    else:
        targets = [s for s in speakers if len(enroll[s]) >= 1]
    if not targets:
        return "\nNo enrollment passages for the target speaker; speaker verification skipped.\n", []
    probes = [i for i, f in enumerate(files) if f["kind"] != "enroll"]
    md.append(
        f"Targets: {', '.join(targets)} (each enrolled from its {len(enroll[targets[0]])} enrollment passages, mean of L2-normalised embeddings). "
        f"Probes: every non-enrollment utterance (~2–4 s, i.e. the utterance a wake hit would hand to stage 2). "
        f"Impostors: all other speakers' probes ({len(speakers) - 1} other speaker(s)). Scores are cosine similarities; "
        "one global threshold for all targets (as a product would ship).\n"
    )
    rows, detail = [], []
    results = []
    for sm in d["spk"]:
        E = np.array(sm["emb"], dtype=np.float32)
        E = E / (np.linalg.norm(E, axis=1, keepdims=True) + 1e-9)
        tgt, imp, tgt_pos, imp_pos = [], [], [], []
        per_target = []
        for t in targets:
            c = E[enroll[t]].mean(axis=0)
            c /= np.linalg.norm(c) + 1e-9
            ts = [float(E[i] @ c) for i in probes if files[i]["speaker"] == t]
            ims = {}
            for i in probes:
                if files[i]["speaker"] != t:
                    ims.setdefault(files[i]["speaker"], []).append(float(E[i] @ c))
            imflat = sum(ims.values(), [])
            tgt += ts
            imp += imflat
            tgt_pos += [float(E[i] @ c) for i in probes if files[i]["speaker"] == t and files[i]["kind"] == "positive"]
            imp_pos += [float(E[i] @ c) for i in probes if files[i]["speaker"] != t and files[i]["kind"] == "positive"]
            hardest = max(ims.items(), key=lambda kv: np.mean(kv[1])) if ims else ("–", [0])
            per_target.append((t, np.mean(ts) if ts else float("nan"), min(ts) if ts else float("nan"),
                               hardest[0], float(np.mean(hardest[1])), max(imflat) if imflat else float("nan"), eer(ts, imflat)[0]))
        e, th = eer(tgt, imp)
        ep, _ = eer(tgt_pos, imp_pos)
        th1, frr1 = thr_at_far(imp, tgt, 0.01)
        rows.append([sm["model"], mb(sm["size_bytes"]), sm["dim"], f"{100 * e:.1f}%", f"{100 * ep:.1f}%", f"{th:.2f}",
                     f"{th1:.2f} / {100 * frr1:.0f}%", f"{np.mean(tgt):.2f}", f"{np.mean(imp):.2f}",
                     f"{sm['seq_ms_per_utt']:.0f} ms", f"{sm['seq_ms_per_s']:.0f}"])
        results.append((sm["model"], e, th, sm["seq_ms_per_utt"], sm["size_bytes"]))
        detail.append((sm["model"], per_target))
    md.append(table(["model", "size", "dim", "EER (all probes)", "EER (wake utterances)", "thr @ EER",
                     "thr @ FAR 1% / FRR", "mean target", "mean impostor", "ms / utterance (1 thread)", "ms per s audio"], rows))
    md.append("\nPer target speaker (target mean / min score; hardest impostor speaker and its mean; max impostor score; per-target EER):\n")
    for model, pt in detail:
        md.append(f"\n<details><summary>{model}</summary>\n")
        md.append(table(["target", "target mean", "target min", "hardest impostor", "its mean", "max impostor", "EER"],
                        [[t, f"{a:.2f}", f"{b:.2f}", h, f"{hm:.2f}", f"{mi:.2f}", f"{100 * ee:.1f}%"] for t, a, b, h, hm, mi, ee in pt]))
        md.append("\n</details>")
    return "\n".join(md), results


# --------------------------------------------------------------------------- main


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("results")
    ap.add_argument("--out", required=True)
    ap.add_argument("--lead", type=float, default=0.5, help="max seconds from speech onset to the keyword (default 0.5)")
    ap.add_argument("--target", default=None, help="target speaker for voice ID (default: 'user' if present, else every speaker in turn)")
    ap.add_argument("--no-oww", action="store_true")
    args = ap.parse_args()

    d = json.load(open(args.results))
    files = d["files"]
    target = args.target or ("user" if any(f["speaker"] == "user" for f in files) else None)
    main_files = [f for f in files if f.get("role") != "impostor"]
    set_name = Path(d["sets"][0]).name

    md = [f"# Wake name and voice ID: `{set_name}`\n"]
    md.append(f"Generated {time.strftime('%Y-%m-%d %H:%M')} from `{args.results}`. "
              f"Sets: {', '.join('`' + s + '`' for s in d['sets'])}. "
              f"{len(main_files)} main-set files, {len({f['speaker'] for f in main_files})} speaker(s), "
              f"{sum(f['dur'] for f in main_files) / 60:.1f} min of audio. CPU times are single-threaded inference on this machine "
              f"({d['jobs']} files in parallel).\n")
    md.append("## Stage 1 + 2a/2b: wake name\n")
    wmd, _ = wake_section(d, files, args.lead)
    md.append(wmd)
    if not args.no_oww:
        oww = run_oww(main_files)
        if oww:
            # Map back onto the full file list for the section's indexing.
            full = {"max": [0.0] * len(files), "ms": [0.0] * len(files), "first": [None] * len(files),
                    "model": oww["model"], "size_bytes": oww["size_bytes"]}
            j = 0
            for i, f in enumerate(files):
                if f.get("role") != "impostor":
                    full["max"][i], full["ms"][i], full["first"][i] = oww["max"][j], oww["ms"][j], oww["first"][j]
                    j += 1
            md.append(oww_section(full, files))
    md.append("\n## Stage 2c: speaker verification\n")
    md.append("The two English VoxCeleb CAM++ exports (`wespeaker_en_voxceleb_CAM++`, `3dspeaker_speech_campplus_sv_en_voxceleb_16k`) "
              "are not in this table: with sherpa-onnx 1.13.2 and 1.13.8 they do not separate even sherpa's own reference speakers "
              "(different speakers score 0.85–0.98), while the zh-cn and zh/en CAM++ exports do; the zh/en \"advanced\" CAM++ stands in for CAM++.\n")
    smd, _ = spk_section(d, files, target)
    md.append(smd)
    Path(args.out).write_text("\n".join(md) + "\n")
    print(f"wrote {args.out}")


if __name__ == "__main__":
    main()
