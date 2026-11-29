# Bulgarian real-voice STT comparison

<!-- cspell:ignore realvoice briefterms BuzzASR prereg -->

Which Bulgarian STT setting recognises the operator's own mixed Bulgarian-and-English speech
best? The 2026-11-26 Bulgarian test (`../results/2026-11-26-bulgarian.md`) used synthesized voices
only. In call-demo's window 4b the operator found Bulgarian recognition poorer, so this study uses
his voice: 30 sentences he read into his usual microphone.

- **The design and the bars:** `prereg.json`, approved 2026-11-28 by Zahary Karadjov.
- **The sentences:** `sentences.tsv` (6 Bulgarian-only, 24 mixed with glossary terms). Their terms
  are in `terms.json`.
- **The takes:** these stay local and are never committed (the operator's decision). `prereg.json`
  records their sha256.

```sh
python3 realvoice.py run --takes ~/vuc-work.noindex/bg-realvoice/takes --out RAW.json
python3 realvoice.py export RAW.json --out results/2026-11-28-bg-realvoice
python3 check_realvoice_results.py results/2026-11-28-bg-realvoice.json --takes ~/vuc-work.noindex/bg-realvoice/takes
```

`run` refuses an uncommitted or unapproved pre-registration, a take whose hash differs, a held gpu
lock (a call window), or a server that doesn't list its models. Tests:
`python -m pytest -c tests/pytest.ini tests` (standard library and pytest).

## The follow-up: the brief's own terms

`briefterms.py` compares the glossary prompt with prompts built from a call brief's own terms, on
the same takes. The design and bars are in `prereg-brief-terms.json`, approved 2026-11-28 by Zahary
Karadjov; the result is in `results/2026-11-28-bg-briefterms.md`.

```sh
python3 briefterms.py run --takes ~/vuc-work.noindex/bg-realvoice/takes --out RAW.json
python3 briefterms.py export RAW.json --out results/2026-11-28-bg-briefterms
python3 check_briefterms_results.py results/2026-11-28-bg-briefterms.json --takes ~/vuc-work.noindex/bg-realvoice/takes
```

## What was adopted

Both were adopted for Bulgarian calls, with voice-stt and its model unchanged:

- **The glossary prompt** (`prereg.json`, `prompts.glossary`): adopted 2026-11-28 by Zahary Karadjov.
  The conductor's `talker_prompts_bg.BG_STT_GLOSSARY` carries it.
- **BG, the brief's terms with the glossary filling the rest** (`briefterms.filled_prompt`): adopted
  2026-11-28 by Zahary Karadjov. The prompt is the hint, the terms the brief writer supplies for the
  call, then glossary names up to 223 Whisper tokens. A brief with no terms keeps the glossary
  prompt.
