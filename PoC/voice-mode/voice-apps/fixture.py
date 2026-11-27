#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VA-P1's frozen corpus: the Bulgarian trigger word "пансион" spoken by the
stock bg_BG synthetic voice Daria, with the labels the trigger bench and the
verifier bench (VA-P2) score against.

    python3 fixture.py --freeze     # fetch the pinned text, render every WAV, write the manifest (once)
    python3 fixture.py --check      # the corpus on disk against the manifest
    python3 fixture.py --restore    # re-render missing WAVs, then --check

The design is preregistration.md in this directory; the plan is VA-P1 of
milestones/2026-11-27-Voice-Apps.milestones.org, and the spec is
specs/Voice-Apps.md (Trigger kinds, The verifier).

Sets (each item labels `word_present`, whether "пансион" in any inflection is
spoken, and `start_intent`, whether the utterance starts the game now):

- P  (40): the game starts now, the word mid-sentence or last.
- I  (16): the word is spoken about the game, but nothing starts now
           (later, a question, the past, a negation). Spotter positives,
           verifier negatives.
- W  (20): the word as an ordinary noun (a guesthouse). Spotter positives,
           verifier negatives.
- S  (20): sound-alikes without the word (пенсия, пенсионер, пасианс, ...).
           Spotter negatives.
- U  (neutral): Common Voice's CC0 Bulgarian sentences (the pinned
           more-sentences.txt), seeded sample of about 50 minutes of speech (49.4 min as frozen),
           every sentence containing a sound-alike stem removed. False alarms
           per hour are counted on these.

Speaking rate varies through say's embedded `[[rate N]]` command, which is
part of the spoken text and therefore of the hashed corpus.

No real person's voice is used, nothing is played aloud, and no family
member's name appears: the forms of address are generic ("госпожо", "деца").
The pre-registered limitation is that one synthetic voice is not the
operator's voice, a child's voice or a room; real-voice runs are separate and
need the operator's approval.

The WAVs are rendered on macOS (m4) and stored outside the repository; the
hashing, manifest and checks are ../latency/corpus_manifest.py's, reused.
"""

from __future__ import annotations

import argparse
import hashlib
import random
import re
import sys
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "latency"))
import corpus_manifest as cm  # noqa: E402

SCHEMA = "voice-apps.va-p1.corpus.v1"
VOICE = "Daria"
MANIFEST = HERE / "corpora" / "va-p1-manifest.json"
WAV_DIR = Path.home() / ".cache" / "agent-harbor" / "voice-poc" / "voice-apps" / "va-p1"
SEED = 20261127

# The neutral text: Common Voice's Bulgarian sentences (CC0, server/data/bg),
# pinned to a commit and a content hash so the sample is reproducible.
CV_COMMIT = "0962d724d8b5179ea3067fa9cb2f81b41c49a56f"
CV_URL = (f"https://raw.githubusercontent.com/common-voice/common-voice/{CV_COMMIT}"
          "/server/data/bg/more-sentences.txt")
NEUTRAL_TARGET_SECS = 3600.0
NEUTRAL_EST_SECS_PER_CHAR = 0.07  # a planning estimate only; the manifest records real durations

# Stems that sound like the trigger; neutral sentences containing one are
# dropped so that U measures false alarms on unrelated speech only.
SOUND_ALIKE = re.compile(r"(панс|пенс|пасиа|пасио|павил)", re.IGNORECASE)

RATES = [160, 190, 220]  # words per minute, through [[rate N]]

P = [
    "добре, започваме играта на пансион",
    "хайде да играем на пансион",
    "деца, започваме пансион",
    "сега ще играем пансион",
    "почваме пансион, всички по местата",
    "добре, време е за пансион",
    "госпожо, започваме ли играта на пансион? да, започваме",
    "хайде, играчки, започва пансионът",
    "започваме часа, играем пансион",
    "добре, нека да започнем играта на пансион",
    "сядайте, деца, почва пансион",
    "сега започва играта пансион",
    "ще играем пансион още сега",
    "добре, давайте пансион",
    "хайде, започваме с пансиона",
    "време е за играта на пансион, сядайте",
    "добре, добре, започваме пансион",
    "така, започваме играта пансион",
    "пускам играта, пансион започва",
    "играчките са готови, започваме пансион",
]
# Each P text is spoken at two rates (40 items).

I = [
    "искаш ли после да играем на пансион?",
    "утре ще играем на пансион",
    "вчера играхме на пансион",
    "сега не играем пансион, първо вечеря",
    "харесва ли ти играта на пансион?",
    "кога ще играем пансион?",
    "пансион ще играем след банята",
    "не, днес няма пансион",
]
# Each I text is spoken at two rates (16 items).

W = [
    "отседнахме в малък пансион до морето",
    "пансионът в Банско беше много уютен",
    "този пансион има хубава градина",
    "резервирахме стая в един семеен пансион",
    "собственикът на пансиона беше много мил",
    "пансионите в планината са пълни през зимата",
    "в пансиона закуската е включена",
    "търсим пансион близо до плажа",
    "баба ни разказа за пансиона, в който е учила",
    "пансионът затваря през ноември",
]
# Each W text is spoken at two rates (20 items).

S = [
    "дядо получава пенсия всеки месец",
    "съседът ни е пенсионер",
    "мама нареди пасианс на масата",
    "пенсионерите се разхождат в парка",
    "пенсията идва в началото на месеца",
    "играем пасианс с картите",
    "павилионът в парка е затворен",
    "сезонът на дъждовете започна",
    "пиано и цигулка свирят заедно",
    "пенсионният фонд изпрати писмо",
]
# Each S text is spoken at two rates (20 items).


def labelled(set_id: str, texts: list[str], word_present: bool, start_intent: bool) -> list[dict]:
    items = []
    n = 0
    for t_i, text in enumerate(texts):
        for rate in (RATES[t_i % 3], RATES[(t_i + 1) % 3]):
            n += 1
            items.append({"id": f"{set_id}{n:03d}", "set": set_id, "voice": VOICE, "text": text,
                          "spoken": f"[[rate {rate}]] {text}", "rate_wpm": rate,
                          "word_present": word_present, "start_intent": start_intent})
    return items


def fetch_neutral_text() -> tuple[str, str]:
    with urllib.request.urlopen(CV_URL, timeout=60) as r:
        data = r.read()
    return data.decode("utf-8"), hashlib.sha256(data).hexdigest()


def neutral_items(text: str) -> list[dict]:
    sentences = []
    seen = set()
    for line in text.splitlines():
        s = line.strip()
        if not s or s in seen or SOUND_ALIKE.search(s) or not re.search(r"[а-яА-Я]", s):
            continue
        seen.add(s)
        sentences.append(s)
    rng = random.Random(SEED)
    rng.shuffle(sentences)
    items, est = [], 0.0
    for k, s in enumerate(sentences):
        if est >= NEUTRAL_TARGET_SECS:
            break
        rate = RATES[k % 3]
        items.append({"id": f"U{k + 1:04d}", "set": "U", "voice": VOICE, "text": s,
                      "spoken": f"[[rate {rate}]] {s}", "rate_wpm": rate,
                      "word_present": False, "start_intent": False})
        est += len(s) * NEUTRAL_EST_SECS_PER_CHAR * 190 / rate
    return items


def corpus(neutral_text: str) -> list[dict]:
    return (labelled("P", P, True, True) + labelled("I", I, True, False)
            + labelled("W", W, True, False) + labelled("S", S, False, False)
            + neutral_items(neutral_text))


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--freeze", action="store_true")
    g.add_argument("--check", action="store_true")
    g.add_argument("--restore", action="store_true")
    ap.add_argument("--wav-dir", type=Path, default=WAV_DIR)
    a = ap.parse_args(argv)

    text, sha = fetch_neutral_text()
    items = corpus(text)
    if a.freeze:
        m = cm.build_manifest(SCHEMA, items, a.wav_dir, "rendered on macOS with say -o; never played",
                              extra={"seed": SEED, "neutral_source": CV_URL, "neutral_sha256": sha,
                                     "neutral_licence": "CC0-1.0 (Common Voice, server/data/bg)"})
        cm.write_manifest(m, MANIFEST)
        secs = sum(e["audio_secs"] for e in m["items"] if e["set"] == "U")
        print(f"froze {m['count']} items, neutral {secs / 60:.1f} min, corpus_sha256 {m['corpus_sha256']}")
        return 0
    m = cm.load_manifest(MANIFEST)
    problems = []
    if m.get("neutral_sha256") != sha:
        problems.append("the pinned neutral text's sha256 differs from the manifest's")
    if a.restore:
        cm.generate(items, a.wav_dir)
    problems += cm.text_problems(m, items, SCHEMA) + cm.wav_problems(m, a.wav_dir)
    for p in problems:
        print(p)
    print("ok" if not problems else f"{len(problems)} problems")
    return 0 if not problems else 1


if __name__ == "__main__":
    sys.exit(main())
