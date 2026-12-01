#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""C5's training clips: Piper bg_BG-dimitar only (../c5-training.md § Training data).

    gen_clips.py --voice bg_BG-dimitar-medium.onnx --out DIR [--positives 5000] [--negatives 3000]

Writes 16 kHz mono PCM16 WAVs to DIR/positive/ and DIR/negative/, and
DIR/clips.json listing each clip's text and synthesis settings. Every clip
ends at its key word: openWakeWord scores a 1.28 s window that ends at the
word, so a positive is the trigger at the end of a short phrase, and a
negative is a near-miss word in the same place.

The texts are written here and share no sentence with the VA-P1 corpus. No
word of the corpus's S set, and no word with the stem "пенси", "пасианс" or
"павилион", is a negative (checked at start-up against the manifest), so the
S set stays a test the model was never tuned on. Nothing is played.

Piper's Python API (piper-tts, https://github.com/OHF-Voice/piper1-gpl):
PiperVoice.load() and synthesize() with a SynthesisConfig.
"""

from __future__ import annotations

import argparse
import json
import random
import re
import sys
import wave
from pathlib import Path

import numpy as np
from scipy.signal import resample_poly

SEED = 20261130
SR = 16000
STEM = "панси"
FORBIDDEN_STEMS = ("пенси", "пасианс", "павилион")
MANIFEST = Path(__file__).resolve().parent.parent / "corpora" / "va-p1-manifest.json"

TRIGGERS = ["пансион", "пансиона", "пансионът", "пансиони"]
NEAR_MISSES = ["панорама", "панделка", "пенсне", "мисия", "позиция", "сезони", "бензин", "Сион",
               "пасаж", "панел", "пансе", "фасон", "сезон", "басейн", "павета", "балкон",
               "пасиви", "пантофи", "версия", "мнение", "станция", "пасион", "панама", "кантон"]
CARRIERS = ["", "хайде", "сега", "добре", "е", "кажи", "ето го", "пак", "това е",
            "чакай", "моля те", "още веднъж", "искам", "нека", "мисля за", "къде е",
            "в", "за", "от", "до", "при", "на"]


def corpus_words() -> set[str]:
    """Every word of the corpus's S set, lower-cased, for the leakage check."""
    m = json.loads(MANIFEST.read_text())
    words: set[str] = set()
    for e in m["items"]:
        if e["set"] == "S":
            words |= set(re.findall(r"\w+", e.get("text", "").lower()))
    return words


def leakage_problems(near_misses: list[str]) -> list[str]:
    s_words = corpus_words()
    out = []
    for w in near_misses:
        lw = w.lower()
        if lw in s_words:
            out.append(f"{w!r} is a word of the corpus's S set")
        if STEM in lw or any(st in lw for st in FORBIDDEN_STEMS):
            out.append(f"{w!r} has a stem the recipe excludes")
    return out


def phrases(words: list[str], n: int, rng: random.Random) -> list[str]:
    return [(rng.choice(CARRIERS) + " " + rng.choice(words)).strip() for _ in range(n)]


def write_wav(path: Path, samples: np.ndarray) -> None:
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(SR)
        w.writeframes((np.clip(samples, -1, 1) * 32767).astype(np.int16).tobytes())


def synth(voice, cfg_cls, text: str, rng: random.Random) -> tuple[np.ndarray, dict]:
    cfg = {"length_scale": round(rng.uniform(0.75, 1.3), 3),
           "noise_scale": round(rng.uniform(0.4, 0.9), 3),
           "noise_w_scale": round(rng.uniform(0.5, 1.0), 3)}
    chunks = list(voice.synthesize(text, syn_config=cfg_cls(**cfg)))
    audio = np.concatenate([c.audio_float_array for c in chunks])
    rate = chunks[0].sample_rate
    if rate != SR:
        g = np.gcd(rate, SR)
        audio = resample_poly(audio, SR // g, rate // g)
    return audio.astype(np.float32), cfg


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--voice", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--positives", type=int, default=5000)
    ap.add_argument("--negatives", type=int, default=3000)
    a = ap.parse_args(argv)

    problems = leakage_problems(NEAR_MISSES)
    if "dimitar" not in a.voice.name:
        problems.append(f"{a.voice.name} is not the bg_BG-dimitar voice the recipe names")
    if problems:
        print("\n".join(problems))
        return 1

    from piper import PiperVoice, SynthesisConfig
    voice = PiperVoice.load(str(a.voice))
    rng = random.Random(SEED)
    index = []
    for kind, words, n in (("positive", TRIGGERS, a.positives), ("negative", NEAR_MISSES, a.negatives)):
        d = a.out / kind
        d.mkdir(parents=True, exist_ok=True)
        for i, text in enumerate(phrases(words, n, rng)):
            audio, cfg = synth(voice, SynthesisConfig, text, rng)
            name = f"{kind[:3]}-{i:05d}.wav"
            write_wav(d / name, audio)
            index.append({"file": f"{kind}/{name}", "text": text, **cfg})
            if i % 500 == 0:
                print(f"{kind} {i}/{n}", flush=True)
    (a.out / "clips.json").write_text(json.dumps({"seed": SEED, "voice": a.voice.name,
                                                   "clips": index}, ensure_ascii=False, indent=0))
    print(f"wrote {len(index)} clips to {a.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
