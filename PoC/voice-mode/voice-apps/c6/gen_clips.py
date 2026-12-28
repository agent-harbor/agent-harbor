#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""C6's clips from several Piper voices (../p1b-preregistration.md).

    gen_clips.py --role gate       --voices DIR --out OUT --prereg-commit SHA
    gen_clips.py --role training   --voices DIR --out OUT --prereg-commit SHA --gate OUT/gate.json
    gen_clips.py --role validation --voices DIR --out OUT --prereg-commit SHA --gate OUT/gate.json

DIR holds voices.json's files (fetch.py verify passes on it). Each role
writes OUT/<role>/ (refused if it exists): 16 kHz mono PCM16 WAVs under
<voice>-s<speaker>/<kind>/, and OUT/<role>/clips.json with every clip's text,
synthesis settings, duration and, for validation, the word's start and end.

- gate: 40 clips per speaker of a trigger alone, for gate.py.
- training: per training speaker kept by the gate, 1,000 positives (a
  carrier of 0.5-3 s, measured by rendering it alone, then the trigger last),
  600 near-miss clips and 300 continuations.
- validation: per validation speaker kept by the gate, 100 sentences with the
  trigger inside and 100 with a near-miss word inside, each rendered as two
  pieces (up to the word, then the rest), trimmed of edge silence and joined
  by 50-150 ms of silence, so the word's end is exact. The word's start is
  where the carrier rendered alone ends.

Espeak voices are given espeak-ng's Bulgarian phonemes (config.espeak_voice
= "bg"); the letters voice gets the Bulgarian text. A clip needing a symbol
the voice's map lacks is dropped and counted, never mapped (Piper would skip
the symbol silently). Settings per clip: length_scale 0.75-1.3, noise_scale
0.4-0.9, noise_w 0.5-1.0, from a generator seeded with 20261224 and the
voice, speaker and role. Nothing is played.

It refuses to start unless p1b-preregistration.md and voices.json are
unchanged since the pre-registration commit, the voice files match
voices.json, and texts.overlap_problems() finds nothing.

Piper's API (piper-tts 1.9.2): PiperVoice.load, phonemize,
config.phoneme_id_map, synthesize with SynthesisConfig(speaker_id=...).
"""

from __future__ import annotations

import argparse
import json
import random
import sys
import wave
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))
import fetch  # noqa: E402
import texts as tx  # noqa: E402

SEED = 20261224
SR = 16000
EDGE = 0.01          # |sample| below this at an edge is silence (-40 dBFS)
CARRIER_S = (0.5, 3.0)
COUNTS = {"gate": {"word": 40},
          "training": {"positive": 1000, "near_miss": 600, "continuation": 300},
          "validation": {"positive": 100, "near_miss": 100}}
P1B_FILES = ("PoC/voice-mode/voice-apps/p1b-preregistration.md", "PoC/voice-mode/voice-apps/c6/voices.json",
             "PoC/voice-mode/voice-apps/c6/texts.py")
MAX_TRIES = 20


def speakers(spec: dict, role: str, gate: dict | None) -> list[tuple[dict, int]]:
    """(voice, speaker id) for a role; gate keeps only the speakers it passed."""
    want = ("training", "validation") if role == "gate" else (role,)
    out = []
    for v in spec["voices"]:
        if v["role"] not in want:
            continue
        for s in v["speakers"]:
            if gate is None or gate["kept"].get(f"{v['key']}-s{s}"):
                out.append((v, s))
    return out


def missing_symbols(voice, text: str) -> list[str]:
    m = voice.config.phoneme_id_map
    return sorted({p for sent in voice.phonemize(text) for p in sent if p not in m})


def trim(x: np.ndarray) -> np.ndarray:
    idx = np.flatnonzero(np.abs(x) >= EDGE)
    return x[idx[0]:idx[-1] + 1] if len(idx) else x[:0]


def settings(rng: random.Random) -> dict:
    return {"length_scale": round(rng.uniform(0.75, 1.3), 3), "noise_scale": round(rng.uniform(0.4, 0.9), 3),
            "noise_w_scale": round(rng.uniform(0.5, 1.0), 3)}


def render(voice, cfg_cls, text: str, cfg: dict, speaker: int) -> np.ndarray:
    from scipy.signal import resample_poly
    syn = cfg_cls(speaker_id=speaker if voice.config.num_speakers > 1 else None, **cfg)
    chunks = list(voice.synthesize(text, syn_config=syn))
    audio = np.concatenate([c.audio_float_array for c in chunks])
    rate = chunks[0].sample_rate
    if rate != SR:
        g = np.gcd(rate, SR)
        audio = resample_poly(audio, SR // g, rate // g)
    return audio.astype(np.float32)


def write_wav(path: Path, samples: np.ndarray) -> None:
    with wave.open(str(path), "xb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(SR)
        w.writeframes((np.clip(samples, -1, 1) * 32767).astype(np.int16).tobytes())


PIPER_VERSION = "1.9.2"


def piper_module():
    """piper-tts at the version voices.json pins; refused otherwise."""
    from importlib.metadata import version
    if version("piper-tts") != PIPER_VERSION:
        raise SystemExit(f"piper-tts {version('piper-tts')} is not the pinned {PIPER_VERSION}")
    import piper_tts
    return piper_tts


def load_voice(v: dict, voices_dir: Path):
    PiperVoice = piper_module().PiperVoice
    voice = PiperVoice.load(str(voices_dir / f"{v['key']}.onnx"), config_path=str(voices_dir / f"{v['key']}.onnx.json"))
    if v["input"] == "espeak-bg":
        voice.config.espeak_voice = "bg"
    return voice


def texts_for(role: str, kind: str, rng: random.Random):
    if role == "gate":
        return rng.choice(tx.TRIGGERS), None
    if role == "training":
        if kind == "positive":
            c = tx.carrier(rng)
            return f"{c} {rng.choice(tx.TRIGGERS)}", c
        if kind == "near_miss":
            return tx.near_miss(rng, tx.NEAR_MISSES), None
        return tx.continuation(rng), None
    head_words = tx.TRIGGERS if kind == "positive" else tx.NEAR_MISSES
    c = tx.carrier(rng)
    return (f"{c} {rng.choice(head_words)}", rng.choice(tx.TAILS)), c


def clip(voice, cfg_cls, role, kind, rng, speaker):
    """One clip: (samples, record) or (None, reason) when it is dropped."""
    for _ in range(MAX_TRIES):
        text, carrier = texts_for(role, kind, rng)
        full = " ".join(text) if isinstance(text, tuple) else text
        miss = missing_symbols(voice, full)
        if miss:
            return None, {"text": full, "dropped": "missing symbols", "symbols": miss}
        cfg = settings(rng)
        rec = {"text": full, **cfg}
        if carrier is not None:
            c_secs = len(trim(render(voice, cfg_cls, carrier, cfg, speaker))) / SR
            if role == "training" and not CARRIER_S[0] <= c_secs <= CARRIER_S[1]:
                continue
            rec["carrier_secs"] = round(c_secs, 3)
        if role == "validation":
            head = trim(render(voice, cfg_cls, text[0], cfg, speaker))
            tail = trim(render(voice, cfg_cls, text[1], cfg, speaker))
            gap = np.zeros(int(rng.uniform(0.05, 0.15) * SR), dtype=np.float32)
            audio = np.concatenate([head, gap, tail])
            rec.update(word_start=rec["carrier_secs"], word_end=round(len(head) / SR, 3), head=text[0], tail=text[1])
        else:
            audio = render(voice, cfg_cls, full, cfg, speaker)
        rec["secs"] = round(len(audio) / SR, 3)
        return audio, rec
    return None, {"dropped": f"no carrier within {CARRIER_S} s in {MAX_TRIES} tries"}


def preflight(a, spec: dict) -> list[str]:
    import p1_bench as b
    problems = fetch.problems_in(spec, a.voices)
    if b.git("merge-base", "--is-ancestor", a.prereg_commit, "HEAD").returncode != 0:
        problems.append(f"{a.prereg_commit} is not an ancestor of HEAD")
    top = b.git("rev-parse", "--show-toplevel").stdout.strip()
    changed = b.git("-C", top, "diff", "--name-only", a.prereg_commit, "HEAD", "--", *P1B_FILES).stdout.split()
    problems += [f"{f} changed since the pre-registration" for f in changed]
    if b.git("-C", top, "status", "--porcelain", "--", *P1B_FILES).stdout.strip():
        problems.append("pre-registered files have uncommitted changes")
    corpus, s_words = tx.corpus_texts()
    rng = random.Random(SEED)
    sample = ([tx.positive(rng) for _ in range(5000)] + [tx.near_miss(rng, tx.NEAR_MISSES) for _ in range(3000)] +
              [tx.continuation(rng) for _ in range(2000)] + [" ".join(tx.validation(rng)) for _ in range(2000)])
    problems += tx.overlap_problems(sample, corpus, tx.c5_texts(), s_words, tx.NEAR_MISSES)
    if a.role != "gate" and a.gate is None:
        problems.append("--gate is required after the gate")
    return problems


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--role", choices=sorted(COUNTS), required=True)
    ap.add_argument("--voices", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--prereg-commit", required=True)
    ap.add_argument("--gate", type=Path)
    a = ap.parse_args(argv)
    spec = json.loads(fetch.VOICES.read_text())
    problems = preflight(a, spec)
    if problems:
        print("\n".join(problems[:50]))
        return 1
    gate = json.loads(a.gate.read_text()) if a.gate else None
    SynthesisConfig = piper_module().SynthesisConfig
    root = a.out / a.role
    root.mkdir(parents=True, exist_ok=False)
    index, dropped = [], {}
    for v, s in speakers(spec, a.role, gate):
        voice = load_voice(v, a.voices)
        name = f"{v['key']}-s{s}"
        for kind, n in COUNTS[a.role].items():
            d = root / name / kind
            d.mkdir(parents=True)
            rng = random.Random(f"{SEED}-{a.role}-{name}-{kind}")
            for i in range(n):
                audio, rec = clip(voice, SynthesisConfig, a.role, kind, rng, s)
                if audio is None:
                    dropped.setdefault(name, []).append({"kind": kind, **rec})
                    continue
                f = d / f"{kind[:3]}-{i:05d}.wav"
                write_wav(f, audio)
                index.append({"file": str(f.relative_to(root)), "speaker": name, "kind": kind, **rec})
            print(f"{name} {kind}: {sum(1 for r in index if r['speaker'] == name and r['kind'] == kind)} of {n}",
                  flush=True)
    (root / "clips.json").write_text(json.dumps({"schema": "voice-apps.va-p1b.clips.v1", "role": a.role, "seed": SEED,
                                                 "prereg_commit": a.prereg_commit, "piper_tts": PIPER_VERSION,
                                                 "clips": index,
                                                 "dropped": dropped}, ensure_ascii=False, indent=0))
    print(f"wrote {len(index)} clips; dropped {sum(len(x) for x in dropped.values())}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
