# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The operator's blind listening session (preregistration.md § Listening): the
clip selection, the blind sheet and its key, reading his filled sheet back, and
the copy to the listening device. Nothing here plays audio: the clips are
files, and only the operator plays them, in a session he runs.

The selection, the same 12 texts for every candidate:
- 2 each from `everyday`, `question`, `emotion` and `stress`, drawn with
  SEED (random.Random(SEED).sample over the set's ids in corpus order, in
  that set order);
- 4 from `mixed`: the 2 with the most glossary terms (terms.json's
  glossary flag; ties to the sentence with more terms, then the earlier id),
  then 2 drawn with the same generator from the other 22.

The clips: every (candidate, text) pair, shuffled with a fresh
random.Random(SEED), named c01 ... cNN (84 with seven candidates, 72 with six).
The key (listening-key.json) maps each code to its candidate and text and is
written outside the listening folder; he opens it only after rating.

The sheet follows the 2026-11-26 stress sheet (../bulgarian/stress/rating-sheet.md)
for the stress clips: the word and its two stressed readings, A and B, and
which one he heard (A/B/?); the key turns that into right / wrong / can't tell.
Emotion clips show the intended feeling and ask whether he heard it
(yes/partly/no). Every clip gets a naturalness MOS (1-5). At the end he names
the two voices he would use for Bulgarian calls, by a clip code each.

omni-bg's 20 stress-marked clips go on a separate, optional page (o01 ... o20,
in an order drawn with SEED), not part of the 84 and not in any ranking.

Standard library only.
"""

from __future__ import annotations

import csv
import hashlib
import io
import json
import random
import shlex
import shutil
from pathlib import Path

import corpus

SEED = 20261130
PER_SET = {"everyday": 2, "question": 2, "emotion": 2, "stress": 2}
MIXED_TOP, MIXED_DRAWN = 2, 2
SHEET_MD, SHEET_CSV, KEY = "rating-sheet.md", "rating-sheet.csv", "listening-key.json"
OPTIONAL_DIR, OPTIONAL_MD = "optional", "optional-stress-marked.md"
LISTEN_DIR = "~/Documents/bg-tts-bakeoff-2026-12"  # on the desk device (preregistration.md § Listening)
CSV_FIELDS = ("clip", "mos", "stress_heard", "feeling_heard", "notes")


def sha256_of(p: Path) -> str:
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()


def selected_texts(seed: int = SEED) -> list[dict]:
    """The 12 pre-registered texts, in the order they were chosen."""
    ts = corpus.texts()
    rng = random.Random(seed)
    out = []
    for s, n in PER_SET.items():
        ids = [t["id"] for t in ts if t["set"] == s]
        out += [t for i in rng.sample(ids, n) for t in ts if t["id"] == i]
    mixed = [t for t in ts if t["set"] == "mixed"]
    order = sorted(mixed, key=lambda t: (-sum(1 for _, g in t["terms"] if g), -len(t["terms"]), t["id"]))
    top = order[:MIXED_TOP]
    rest = [t["id"] for t in mixed if t not in top]
    out += top + [t for i in rng.sample(rest, MIXED_DRAWN) for t in mixed if t["id"] == i]
    return out


def _stress_pair(sk: dict) -> tuple[str, str]:
    """The pair's two readings (A = reading 0, B = reading 1), stress-marked."""
    rs = [r for r in corpus.stress_readings() if r["pair"] == sk["pair"]]
    return rs[0]["stress"], rs[1]["stress"]


def build_sheet(wavs: dict[str, dict[str, Path | None]], out_dir: Path, key_path: Path,
                marked: dict[str, Path | None] | None = None, seed: int = SEED) -> dict:
    """Copy the blind clips into out_dir and write the sheet (markdown and CSV) and the key.

    `wavs`: candidate -> text id -> its WAV (None when the synthesis gave no audio).
    `marked`: omni-bg's stress-marked WAVs by id, for the optional page."""
    texts = selected_texts(seed)
    pairs = [(c, t) for c in sorted(wavs) for t in texts]
    random.Random(seed).shuffle(pairs)
    out_dir.mkdir(parents=True, exist_ok=True)
    width = max(2, len(str(len(pairs))))
    key = {"schema": "vuc.bg-tts-bakeoff.listening-key.v1", "seed": seed, "texts": [t["id"] for t in texts],
           "clips": {}, "optional": {}}
    md = ["<!-- cspell:disable -->", "", "# Bulgarian TTS bake-off: listening sheet", "",
          "Rate each clip once you have heard it. The clips are in a random order and their voices are",
          "hidden; the key is in a separate file, to open only after rating.", "",
          "- **MOS**: how natural the voice sounds, 1 (bad) to 5 (excellent).",
          "- **Stress** (stress clips only): which reading of the word you heard, **A**, **B** or **?** "
          "(can't tell). Write *strike* in Notes if the two readings are not a real minimal pair.",
          "- **Feeling** (emotion clips only): did you hear the intended feeling: yes, partly or no.", "",
          "Fill either this table or rating-sheet.csv (same columns).", "",
          "| Clip | Text | Stress: A / B | Feeling meant | MOS (1-5) | Stress heard (A/B/?) | Feeling heard | Notes |",
          "| --- | --- | --- | --- | --- | --- | --- | --- |"]
    rows = []
    for n, (cand, t) in enumerate(pairs, 1):
        code = f"c{n:0{width}d}"
        src = wavs[cand][t["id"]]  # every run has every text; a missing one is a bug, not "no audio"
        entry = {"candidate": cand, "id": t["id"], "set": t["set"], "file": None, "sha256": None}
        if t.get("stress_key"):
            entry["stress_key"] = {"pair": t["stress_key"]["pair"], "reading": t["stress_key"]["reading"]}
        if src:
            dst = out_dir / f"{code}.wav"
            shutil.copyfile(src, dst)
            entry.update(file=dst.name, sha256=sha256_of(dst))
        key["clips"][code] = entry
        ab = " / ".join(_stress_pair(t["stress_key"])) if t.get("stress_key") else ""
        text = t["text"] + ("" if src else " (no audio was produced for this clip: leave MOS empty)")
        md.append(f"| {code} | {text} | {ab} | {t.get('feeling', '')} |  |  |  |  |")
        rows.append({"clip": code, "mos": "", "stress_heard": "" if t.get("stress_key") else "n/a",
                     "feeling_heard": "" if t["set"] == "emotion" else "n/a", "notes": ""})
    md += ["", f"{len(pairs)} clips: {len(texts)} texts × {len(wavs)} voices.", "",
           "## Your two voices for Bulgarian calls", "",
           "Give one clip code for each voice you would use (two different voices):", "",
           "- Voice 1 (clip code): ", "- Voice 2 (clip code): ", ""]
    rows += [{"clip": "pick1", "mos": "", "stress_heard": "", "feeling_heard": "", "notes": "clip code"},
             {"clip": "pick2", "mos": "", "stress_heard": "", "feeling_heard": "", "notes": "clip code"}]
    (out_dir / SHEET_MD).write_text("\n".join(md), encoding="utf-8")
    buf = io.StringIO()
    w = csv.DictWriter(buf, fieldnames=CSV_FIELDS, lineterminator="\n")
    w.writeheader()
    w.writerows(rows)
    (out_dir / SHEET_CSV).write_text(buf.getvalue(), encoding="utf-8")
    if marked:
        _optional_page(marked, out_dir / OPTIONAL_DIR, key, seed)
    key_path.parent.mkdir(parents=True, exist_ok=True)
    key_path.write_text(json.dumps(key, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    return key


def _optional_page(marked: dict[str, Path | None], out: Path, key: dict, seed: int) -> None:
    """omni-bg given the key's stress marks: a separate, optional page, not rated in the 84."""
    out.mkdir(parents=True, exist_ok=True)
    sec = corpus.secondary_texts()
    random.Random(seed).shuffle(sec)
    md = ["<!-- cspell:disable -->", "", "# Optional: one voice given stress marks", "",
          "Optional. One voice read these sentences with the stress marked in the text. Mark which",
          "reading you heard (A/B/?) if you want to; it is reported apart.", "",
          "| Clip | Text | Stress: A / B | Stress heard (A/B/?) | Notes |", "| --- | --- | --- | --- | --- |"]
    for n, t in enumerate(sec, 1):
        code = f"o{n:02d}"
        src = marked.get(t["id"])
        e = {"candidate": "omni-bg", "id": t["id"], "set": corpus.SECONDARY_SET, "file": None, "sha256": None,
             "stress_key": {"pair": t["stress_key"]["pair"], "reading": t["stress_key"]["reading"]}}
        if src:
            shutil.copyfile(src, out / f"{code}.wav")
            e.update(file=f"{OPTIONAL_DIR}/{code}.wav", sha256=sha256_of(out / f"{code}.wav"))
        key["optional"][code] = e
        md.append(f"| {code} | {t['ref']} | {' / '.join(_stress_pair(t['stress_key']))} |  |  |")
    (out / OPTIONAL_MD).write_text("\n".join(md) + "\n", encoding="utf-8")


# -- his filled sheet ---------------------------------------------------------------------------

def _clean(v: str | None) -> str:
    return (v or "").strip()


def _row(clip: str, mos: str, stress: str, feeling: str, notes: str, out: dict, problems: list) -> None:
    if clip in ("pick1", "pick2"):
        if _clean(notes) and _clean(notes) != "clip code":
            out["picks"].append(_clean(notes))
        return
    r = {"notes": _clean(notes)}
    m = _clean(mos)
    if m:
        try:
            r["mos"] = int(m)
            if not 1 <= r["mos"] <= 5:
                raise ValueError
        except ValueError:
            problems.append(f"{clip}: MOS {m!r} is not 1-5")
            r.pop("mos", None)
    s = _clean(stress).upper()
    if s and s != "N/A":
        if s not in ("A", "B", "?"):
            problems.append(f"{clip}: stress {s!r} is not A, B or ?")
        else:
            r["stress"] = s
    f = _clean(feeling).lower()
    if f and f != "n/a":
        if f not in ("yes", "partly", "no"):
            problems.append(f"{clip}: feeling {f!r} is not yes, partly or no")
        else:
            r["feeling"] = f
    out["clips"][clip] = r


def parse_ratings(path: Path) -> tuple[dict, list[str]]:
    """His filled sheet (rating-sheet.csv, or the markdown table and its two picks) as
    {"clips": {code: {mos, stress, feeling, notes}}, "picks": [code, code]}, plus problems."""
    out: dict = {"clips": {}, "picks": []}
    problems: list[str] = []
    text = Path(path).read_text(encoding="utf-8")
    if Path(path).suffix == ".csv":
        for row in csv.DictReader(io.StringIO(text)):
            _row(_clean(row.get("clip")), row.get("mos"), row.get("stress_heard"), row.get("feeling_heard"),
                 row.get("notes"), out, problems)
    else:
        for line in text.splitlines():
            cells = [c.strip() for c in line.strip().strip("|").split("|")]
            if len(cells) == 8 and cells[0][:1] == "c" and cells[0][1:].isdigit():
                _row(cells[0], cells[4], cells[5], cells[6], cells[7], out, problems)
            elif line.strip().startswith("- Voice ") and ":" in line:
                code = line.split(":", 1)[1].strip()
                if code:
                    out["picks"].append(code)
    if len(out["picks"]) > 2:
        problems.append(f"{len(out['picks'])} picks; the sheet asks for two")
    return out, problems


# -- the copy to the listening device -----------------------------------------------------------

def remote_path(path: str) -> str:
    """A remote path for a shell command: a leading ~/ stays unquoted so the remote shell expands it."""
    if path.startswith("~/"):
        return "~/" + shlex.quote(path[2:])
    return shlex.quote(path)


def plan_upload(files: list[tuple[Path, str]], host: str, base: str) -> dict:
    """The commands that copy files (local path, path under base) to host:base and check them there.

    The check is `shasum -a 256` (the desk device is a Mac) in base, compared
    with the local sha256 of each file."""
    dirs = sorted({str(Path(rel).parent) for _, rel in files} - {"."})
    mk = ["ssh", host, "mkdir -p " + " ".join([remote_path(base)] + [remote_path(f"{base}/{d}") for d in dirs])]
    scps = []
    by_dir: dict[str, list[Path]] = {}
    for local, rel in files:
        by_dir.setdefault(str(Path(rel).parent), []).append(local)
    for d, locs in sorted(by_dir.items()):
        target = base if d == "." else f"{base}/{d}"
        scps.append(["scp", "-p", "-q", *map(str, locs), f"{host}:{target}/"])
    check = ["ssh", host, "cd " + remote_path(base) + " && shasum -a 256 " + " ".join(shlex.quote(r) for _, r in files)]
    return {"mkdir": mk, "copy": scps, "check": check}


def parse_shasum(out: str) -> dict[str, str]:
    """`shasum -a 256` output: {path: sha256}."""
    got = {}
    for line in out.splitlines():
        parts = line.strip().split(None, 1)
        if len(parts) == 2:
            got[parts[1].lstrip("*")] = parts[0]
    return got


def upload(files: list[tuple[Path, str]], host: str, base: str, stage: str, runner) -> dict:
    """Copy and verify; `runner(argv)` returns an object with returncode and stdout (subprocess.run in use).
    Nothing is played on the device; only scp and shasum run there."""
    want = {rel: sha256_of(p) for p, rel in files}
    plan = plan_upload(files, host, base)
    for cmd in [plan["mkdir"], *plan["copy"]]:
        r = runner(cmd)
        if r.returncode != 0:
            return {"stage": stage, "files": want, "verified": False, "error": f"{cmd[0]} exited {r.returncode}"}
    r = runner(plan["check"])
    got = parse_shasum(r.stdout if r.returncode == 0 else "")
    bad = sorted(rel for rel in want if got.get(rel) != want[rel])
    return {"stage": stage, "dest": base, "files": want, "verified": not bad and r.returncode == 0,
            "mismatched": bad}
