# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Candidate wake-name ranking for rank-names.sh (see name-selection.md).

    rank_names.py make SET_DIR Name1,Name2 [--negatives REC_DIR]
    rank_names.py report SET_DIR [--out FILE]
"""

import argparse
import collections
import json
import os
import re
import shutil
import subprocess

VOICES = ["Samantha", "Daniel", "Karen", "Moira", "Rishi", "Tessa", "Eddy (English (US))", "Flo (English (UK))"]
PHRASES = [
    "{n}, what's on my calendar today?",
    "{n}, run the unit tests.",
    "{n}... check why the build failed.",
]
ONSET_LEAD = 0.5  # the name must start within this many seconds of speech


def make(set_dir, names, negatives):
    shutil.rmtree(set_dir, ignore_errors=True)
    os.makedirs(set_dir)
    with open(os.path.join(set_dir, "manifest.jsonl"), "w") as out:
        for name in names:
            jobs = []
            for vi, voice in enumerate(VOICES):
                for pi, phrase in enumerate(PHRASES):
                    text = phrase.format(n=name)
                    file = f"syn-{name.lower()}-{vi}-{pi}.wav"
                    # `say -o` writes a file; nothing is played aloud.
                    jobs.append(subprocess.Popen(
                        ["say", "-v", voice, "-o", os.path.join(set_dir, file), "--data-format=LEI16@16000", text]))
                    out.write(json.dumps({"file": file, "speaker": voice.split()[0].lower(), "kind": "positive",
                                          "name": name.lower(), "style": "normal", "text": text, "id": file}) + "\n")
            for job in jobs:
                job.wait()
        if negatives:
            # A real person's recordings: none of them contains a candidate
            # name, so every hit on them is a false alarm on real speech.
            for line in open(os.path.join(negatives, "manifest.jsonl")):
                entry = json.loads(line)
                shutil.copy(os.path.join(negatives, entry["file"]), os.path.join(set_dir, entry["file"]))
                if entry["kind"] == "positive":
                    entry["kind"] = "other_name"
                out.write(json.dumps(entry) + "\n")
    print(f"{set_dir}: {len(names)} names x {len(VOICES)} voices x {len(PHRASES)} phrases")


def asr_first_words(set_dir, names):
    """What Whisper large-v3-turbo hears as the first word, per name."""
    import mlx_whisper

    heard = collections.defaultdict(list)
    for name in names:
        for vi in range(len(VOICES)):
            for pi in (0, 2):
                path = os.path.join(set_dir, f"syn-{name}-{vi}-{pi}.wav")
                text = mlx_whisper.transcribe(path, path_or_hf_repo="mlx-community/whisper-large-v3-turbo",
                                              language="en")["text"].strip(" .,")
                heard[name].append(re.split(r"[\s,.!?]+", text)[0].lower() if text else "")
    return heard


def report(set_dir, out_path):
    results = json.load(open(os.path.join(set_dir, "kws.json")))
    files = results["files"]
    names = sorted({f["name"] for f in files if f["kind"] == "positive"})
    real = [f for f in files if f["speaker"] == "user"]
    others_total = {n: sum(1 for f in files if f["kind"] == "positive" and f["name"] != n) for n in names}

    def first_rule(f, hits):
        onset = f["segments"][0][0] if f.get("segments") else 0.0
        return any(h["t"] - onset <= ONSET_LEAD for h in hits)

    best = {}
    for spotter in results["kws"]:
        name = spotter["name"]
        for config in spotter["configs"]:
            caught = other = mine = total = 0
            for f, hits in zip(files, config["hits"]):
                fired = bool(hits) and first_rule(f, hits)
                if f["kind"] == "positive" and f["name"] == name:
                    total += 1
                    caught += fired
                elif f["kind"] == "positive":
                    other += fired
                elif f["speaker"] == "user":
                    mine += fired
            score = caught / total - 2 * other / max(others_total[name], 1) - 2 * mine / max(len(real), 1)
            if name not in best or score > best[name]["score"]:
                best[name] = dict(score=score, caught=caught, total=total, other=other, mine=mine,
                                  model=spotter["model"], threshold=config["threshold"], boost=config["score"])
    heard = asr_first_words(set_dir, names)
    rows = []
    for name in names:
        b = best.get(name)
        words = heard[name]
        ok = sum(1 for w in words if w.startswith(name[:4]))
        wrong = collections.Counter(w for w in words if not w.startswith(name[:4]) and w)
        rows.append((b["score"] if b else -9, name, b, ok, len(words), wrong))
    rows.sort(key=lambda r: (-r[0], -r[3]))
    lines = [
        f"Ranked on {len(names)} names, {len(VOICES)} synthetic voices x {len(PHRASES)} phrases; "
        f"false alarms on {sum(others_total.values()) // max(len(names), 1)} clips of other names"
        + (f" and {len(real)} real recordings" if real else "") + ".",
        "",
        "| name | detected | false: other names | false: real speech | spotter (thr/boost) | Whisper heard it | misheard as |",
        "|---|---|---|---|---|---|---|",
    ]
    for _, name, b, ok, n, wrong in rows:
        if b is None:
            lines.append(f"| {name.title()} | – (no pronunciation) | | | | {ok}/{n} | |")
            continue
        mis = ", ".join(f"{w} ×{c}" for w, c in wrong.most_common(3))
        lines.append(f"| {name.title()} | {b['caught']}/{b['total']} | {b['other']} | "
                     f"{b['mine']}/{len(real) if real else 0} | {b['model']} ({b['threshold']}/{b['boost']}) | "
                     f"{ok}/{n} | {mis} |")
    text = "\n".join(lines) + "\n"
    print(text)
    if out_path:
        open(out_path, "w").write(text)


def main():
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="cmd", required=True)
    m = sub.add_parser("make")
    m.add_argument("set_dir")
    m.add_argument("names")
    m.add_argument("--negatives")
    r = sub.add_parser("report")
    r.add_argument("set_dir")
    r.add_argument("--out")
    args = parser.parse_args()
    if args.cmd == "make":
        make(args.set_dir, [n.strip() for n in args.names.split(",") if n.strip()], args.negatives)
    else:
        report(args.set_dir, args.out)


if __name__ == "__main__":
    main()
