#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P6's synthetic household: a dry-run fixture for the speaker gate.

    python3 p6_fixture.py script --out render.sh     # the `say -o` script, run on a macOS host
    python3 p6_fixture.py derive --wav-dir D          # the derived voices, then manifest.jsonl in D

It exercises p6_gate.py end to end before any household recording exists. It
is **not** the test set: the gate's thresholds are pre-registered for the
household's own enrollment and say-it takes, recorded on the endpoint phones
(VA-P6 in milestones/2026-11-27-Voice-Apps.milestones.org), and nothing
measured here is evidence about real voices.

Speakers (every one synthetic; nothing is played, no real person's voice):

- members, who enroll: Daria (bg_BG), Milena (ru_RU) and Lesya (uk_UA) read
  the Bulgarian text; `daria_hi` is Daria's own takes resampled 1.2× faster
  (pitch and formants up by a fifth), a crude stand-in for a child whose
  voice resembles a parent's, which is the margin rule's hard case;
- visitors, who never enroll: Zosia (pl_PL), Zuzana (cs_CZ), Lana (hr_HR) and
  Laura (sk_SK) read a Latin transliteration; Grandpa (en_US) the same.

Each member records three enrollment passages (about 10 s each, as Voice
Activation's enrollment), five say-it takes (the calibration takes, MN-Q6)
and the test phrases; each visitor records the test phrases only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import shlex
import sys
import wave
from pathlib import Path

try:
    import numpy as np      # derive only; `script` runs on a host with a bare python3
except ImportError:
    np = None

SR = 16000
MEMBERS = {"daria": "Daria", "milena": "Milena", "lesya": "Lesya"}
VISITORS = {"zosia": "Zosia", "zuzana": "Zuzana", "lana": "Lana", "laura": "Laura",
            "grandpa": "Grandpa (English (US))"}
DERIVED = {"daria_hi": ("daria", 1.2)}       # speaker: (source speaker, resampling factor)
CYRILLIC_READERS = {"daria", "milena", "lesya"}

ENROLL = [
    "Днес времето е хубаво и след обяд ще излезем на разходка в парка до реката, "
    "където децата обичат да хранят патиците и да тичат по тревата.",
    "В неделя сутрин приготвяме палачинки, слагаме масата на балкона и слушаме "
    "радио, докато навън минават колите и съседите поливат цветята си.",
    "Книгата, която четем вечер, разказва за малко мече, което се загубило в гората "
    "и намерило пътя към дома с помощта на една мъдра стара сова.",
]
SAY_IT = ["Започваме играта на пансион."] * 5
TEST = [
    "Хайде, започваме играта.", "Почваме пансион, всички на килимчето.", "Време е за пансион.",
    "Пусни музиката, моля.", "Стоп, спри за малко.", "Колко е часът сега?",
    "Искам да чуя приказка.", "Да играем на училище.", "Кажи ми гатанка.",
    "Продължаваме оттам, докъдето стигнахме.", "Нека да броим до десет.", "Още една игра, моля.",
    "Сядайте, започваме урока.", "Тихо, всички слушат.", "Кой е наред сега?",
    "Добре, край на играта.", "Направи го по-силно.", "Запиши, че днес бяхме много добри.",
    "Какво ще правим утре?", "Лека нощ, до утре.",
]

_TRANSLIT = dict(zip("абвгдежзийклмнопрстуфхцчшщъьюя",
                     ["a", "b", "v", "g", "d", "e", "zh", "z", "i", "y", "k", "l", "m", "n", "o", "p", "r",
                      "s", "t", "u", "f", "h", "ts", "ch", "sh", "sht", "a", "y", "yu", "ya"]))


def translit(text: str) -> str:
    """The streamlined Bulgarian romanisation, close enough for a foreign voice to read."""
    out = []
    for ch in text:
        low = ch.lower()
        rep = _TRANSLIT.get(low, ch)
        out.append(rep.capitalize() if ch != low and rep else rep)
    return "".join(out)


def takes() -> list[dict]:
    """Every (speaker, kind, n, text) the voices of `say` render."""
    rows = []
    for spk in MEMBERS:
        rows += [{"speaker": spk, "role": "member", "kind": "enroll", "n": i, "text": t} for i, t in enumerate(ENROLL)]
        rows += [{"speaker": spk, "role": "member", "kind": "calib", "n": i, "text": t} for i, t in enumerate(SAY_IT)]
        rows += [{"speaker": spk, "role": "member", "kind": "test", "n": i, "text": t} for i, t in enumerate(TEST)]
    for spk in VISITORS:
        rows += [{"speaker": spk, "role": "visitor", "kind": "test", "n": i, "text": t} for i, t in enumerate(TEST)]
    for r in rows:
        r["file"] = f"{r['speaker']}/{r['kind']}-{r['n']:02d}.wav"
    return rows


def cmd_script(a) -> int:
    """A shell script of `say -o` calls; the text lives in the file, never in an ssh command line."""
    voices = {**MEMBERS, **VISITORS}
    lines = ["#!/bin/sh", "# VA-P6 synthetic household: rendered to files, never played.", "set -e",
             'cd "$1"']
    for spk in voices:
        lines.append(f"mkdir -p {spk}")
    # Speaking rate varies by take through say's embedded [[rate N]], as VA-P1's corpus did.
    for k, r in enumerate(takes()):
        text = r["text"] if r["speaker"] in CYRILLIC_READERS else translit(r["text"])
        rate = (170, 185, 200)[k % 3]
        lines.append(f"say -v {shlex.quote(voices[r['speaker']])} --file-format=WAVE --data-format=LEI16@{SR} "
                     f"-o {shlex.quote(r['file'])} {shlex.quote(f'[[rate {rate}]]' + text)}")
    a.out.write_text("\n".join(lines) + "\n")
    print(f"wrote {a.out}: {len(takes())} takes")
    return 0


def read_wav(path: Path) -> "np.ndarray":
    with wave.open(str(path)) as w:
        if w.getframerate() != SR or w.getnchannels() != 1 or w.getsampwidth() != 2:
            raise ValueError(f"{path}: expected 16 kHz mono 16-bit")
        return np.frombuffer(w.readframes(w.getnframes()), dtype="<i2").astype(np.float32) / 32768


def write_wav(path: Path, x: "np.ndarray") -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(SR)
        w.writeframes((np.clip(x, -1, 1) * 32767).astype("<i2").tobytes())


def resample(x: "np.ndarray", factor: float) -> "np.ndarray":
    """Play `x` `factor` times faster at the same rate: pitch, formants and tempo all scale by it."""
    n = int(len(x) / factor)
    return np.interp(np.arange(n) * factor, np.arange(len(x)), x).astype(np.float32)


def cmd_derive(a) -> int:
    rows = takes()
    for spk, (src, factor) in DERIVED.items():
        for r in [r for r in rows if r["speaker"] == src]:
            d = {**r, "speaker": spk, "file": r["file"].replace(f"{src}/", f"{spk}/", 1),
                 "derived_from": r["file"], "resample": factor}
            write_wav(a.wav_dir / d["file"], resample(read_wav(a.wav_dir / r["file"]), factor))
            rows.append(d)
    missing = [r["file"] for r in rows if not (a.wav_dir / r["file"]).exists()]
    if missing:
        print(f"{len(missing)} takes missing, e.g. {missing[:3]}")
        return 1
    with (a.wav_dir / "manifest.jsonl").open("w") as f:
        for r in rows:
            r["sha256"] = hashlib.sha256((a.wav_dir / r["file"]).read_bytes()).hexdigest()
            f.write(json.dumps(r, ensure_ascii=False) + "\n")
    print(f"wrote {a.wav_dir / 'manifest.jsonl'}: {len(rows)} takes")
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("script").add_argument("--out", type=Path, required=True)
    sub.add_parser("derive").add_argument("--wav-dir", type=Path, required=True)
    a = ap.parse_args(argv)
    return cmd_script(a) if a.cmd == "script" else cmd_derive(a)


if __name__ == "__main__":
    sys.exit(main())
