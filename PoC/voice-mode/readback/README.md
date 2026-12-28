# Read-back answers (VUC-R3)

<!-- cspell:ignore reanchor -->

The answer-pattern parser of
[Voice-Read-Back.md § Answering a Read-Back](../../../specs/Voice-Read-Back.md#answering-a-read-back),
milestone VUC-R3 of `milestones/2026-11-21-Voice-Use-Cases.milestones.org`.

- `answers.py`: `parse(transcript, readback, config)` returns one typed
  answer: `Confirm`, `Replace` ("not X, Y", "change X to Y", "it's Y" for the
  last marked word), `Spell` ("spell it: B M two five"), `DropItem` and
  `ReanchorItem` (feedback items), `Scratch` ("scratch that", then new text),
  `Cancel`, `Ambiguous` (asked about once) or `NoMatch` (to the model
  fallback, VUC-R4). `apply(readback, answer)` gives the next read-back. The
  decisions the spec leaves open are listed in its docstring.
- `r3_corpus.py`: about 100 scripted answers to six pending read-backs, every
  form plus near misses and ambiguous answers, each with its expected parse
  and the rounds to OK it implies, and the pre-registered scoring rules.
  [corpus/manifest.json](corpus/manifest.json) holds every WAV's sha256 and
  was committed before any run; the WAVs (`say -o`) are in
  `~/vuc-work.noindex/r3/wavs` (`VUC_R3_WAVS`; `--restore` re-makes them).
- `r3_bench.py`: scores the parser on the scripted text (`--text`, the upper
  bound) or on the answers read through voice-stt, T1's STT (the threshold's
  run; it refuses, exit 3, while voice-stt does not answer, and starts no
  service).

Threshold (approved 2026-11-22 by Zahary Karadjov): on the spoken run, at
least 90 % parsed right and a median of at most 1 round to OK.

```sh
python3 r3_bench.py --text --export results/<date>-r3-text
../latency/run.sh vuc-r3 --dry-run
../latency/run.sh vuc-r3 --export results/<date>-m4-r3-spoken
python3 check_r3_results.py results/<date>-m4-r3-spoken.json
```

`check_r3_results.py` re-verifies a spoken export without trusting the
bench's grading: it re-parses every stored transcript with the committed
parser against the pre-registered corpus and recomputes the summary (exit 0:
valid and the threshold met; 2: valid, not met; 1: does not recompute).

<!-- cspell:ignore ptrent gvector (the STT's mishearings, quoted) -->

**Result (2026-11-22, Mac mini M1, voice-stt on GPU server 2):** 92 of 101
answers parsed right (91.1 %), rounds to OK median 1 (p10 0, p90 2), none
failed: **PASS**
([results/2026-11-22-m1-mini-r3-spoken.md](results/2026-11-22-m1-mini-r3-spoken.md)).
On the scripted text the parser gets 101 of 101, so the 9 misses are the
STT's: 6 replacements and 2 spellings where the new word itself was misheard
("Qdrant" as "ptrent", "pgvector" as "gvector", "LedgerReader" as
"LedgerWriter"), because the answer's ASR prompt (the read-back text and its
marked words) does not contain the replacement; and one sentence split by a
full stop ("Not option B. Option A.") that the parser calls ambiguous.

Tests (standard library and pytest only):
`python3 -m pytest -c tests/pytest.ini tests/`.

## Closing phrases (VUC-R6)

<!-- cspell:ignore prereg -->

The closing-phrase detector of
[Voice-Read-Back.md § Closing phrases](../../../specs/Voice-Read-Back.md#closing-phrases)
and its pause × hold sweep, milestone VUC-R6.

- `closing_phrases.py`: `decide_stream(holds, pauses, words_for, config)` and
  `decide(words, pauses, holds, config)` return the kind (`end`,
  `go_ahead_now`, `confirm_first` or `none`), the decision time, the phrase
  and the text without it, from the STT's timed words and the silences a
  VAD measured. `Config.load(table)` reads `[voice.readback]` and refuses a
  phrase in two lists. The decisions the spec leaves open are in its
  docstring.
- `r6_corpus.py`: 70 dictations written fresh (30 closing, 30 with the
  phrases' words in the text, 10 longest-match traps) with scripted pauses,
  and the pre-registration (sweep, threshold, metrics, pick order).
  [corpus/r6-manifest.json](corpus/r6-manifest.json) freezes them and was
  committed before any run; the WAVs (`say -o`) are in
  `~/vuc-work.noindex/r6/wavs` (`VUC_R6_WAVS`; `--restore` re-makes them).
- `r6_bench.py`: feeds each dictation in real time to the conductor's
  TurnDetector, one per swept value, sends the audio so far to voice-stt
  (T1's STT) at each pause, and replays every (pause, hold) pair through the
  detector. Run on Mac mini M1 with the conductor venv, under the load guard.
- `check_closing_phrase_results.py`: recomputes every count, the
  determinism table and the pick from an export's stored VAD events and STT
  words, verifies the corpus against the committed manifest and the
  pre-registration commit, and applies the threshold (exit 0: PASS; 2:
  valid, no pair passes; 1: invalid).

```sh
python3 r6_corpus.py --check
python3 r6_bench.py run --stamp <stamp> --repeat 2          # m1-mini, conductor venv
python3 r6_bench.py export --stamp <stamp> --prereg-commit <sha> --export results/<date>-m1-mini-r6-closing-phrases
python3 check_closing_phrase_results.py results/<date>-m1-mini-r6-closing-phrases.json
```

**Result (2026-11-24, Mac mini M1, voice-stt on GPU server 2):** the pick is
pause 200 ms, hold 1200 ms: 0 of 40 false ends, 0 of 30 missed, no wrong
kind, extra wait 1.25 s median (p10 1.23, p90 1.27): **PASS**
([results/2026-11-24-m1-mini-r6-closing-phrases.md](results/2026-11-24-m1-mini-r6-closing-phrases.md)).
Two runs, identical decisions. The spec's 400 / 800 ms fails (2 false ends,
8 missed). The conductor's VAD counts its 0.2 s speech-onset latency as
silence, so a hold of 800 ms ends on pauses of about 650 ms.

## The model fallback (VUC-R4)

<!-- cspell:ignore Qdrant pgvector GBNF -->

The fallback of
[Voice-Read-Back.md § Answering a Read-Back](../../../specs/Voice-Read-Back.md#answering-a-read-back)
for answers no pattern matches, milestone VUC-R4.

- `fallback.py`: `answer(transcript, readback, config, client)` runs R3's
  parser and, only on `NoMatch`, asks GPU server 1's llama.cpp
  (Qwen3.6-35B-A3B; temperature 0, seed 1234, thinking off; the reply
  constrained to compact JSON by a GBNF grammar in prompt revision 4, by the
  JSON schema in revision 3) through `../brief/llm.py`. The model answers `confirm`, `cancel`,
  `correction` (a few `{old, new}` edits, applied to the read-back text) or
  `ask`. Every doubt is `ask`, never `confirm`: a failed call, a reply cut
  short, a reply that is not the schema's, or edits that do not apply.
- `r4_corpus.py`: 40 held-out answers that R3's patterns do not match (8
  confirmations, 8 cancels, 24 corrections, R5-style ones such as "hmm, I
  meant the other branch"), each keyed with the correct reading; a separate
  set of development answers; and the pre-registered scoring and threshold.
  [corpus/r4-manifest.json](corpus/r4-manifest.json) freezes them with the
  prompt and its sha256, and was committed before any call on the held-out
  answers. Prompt revision 4 has its own
  [corpus/r4-rev4-manifest.json](corpus/r4-rev4-manifest.json), which
  differs only in the prompt
  ([corpus/r4-rev4.md](corpus/r4-rev4.md): what changed and why).
- `r4_bench.py`: `dev` sends development answers only (at most 5 calls per
  prompt revision, 3 revisions and the approved 4th; ledgers in
  `~/vuc-work.noindex/r4/` and `~/vuc-work.noindex/r4b/`); `run` is the
  measured run from Mac M4 with revision 4, under the GPU server 1 lock.
- `check_r4_results.py`: re-decodes every stored model reply, re-scores it,
  recomputes the summary, and verifies the corpus against the
  pre-registration commit of the export's own prompt revision (exit 0:
  PASS; 2: valid, FAIL; 1: invalid).

Threshold (approved 2026-11-25 by Zahary Karadjov): at least 80 %
interpreted right, at most 15 % asked about, 0 wrong commits (a non-OK taken
as OK), and latency p90 at most 1.5 s.

```sh
python3 r4_corpus.py --check            # revision 4; --revision rev3 for the first run's
python3 r4_bench.py run --prereg-commit <sha> --export results/<date>-m4-r4-fallback
python3 check_r4_results.py results/<date>-m4-r4-fallback.json
```

**Result (2026-11-25, Mac M4, GPU server 1's llama.cpp):** 39 of 40
interpreted right (97.5 %), 1 asked about (2.5 %), 0 wrong commits, latency
median 0.93 s (p10 0.73, p90 1.96): **FAIL** on latency alone
([results/2026-11-25-m4-r4-fallback.md](results/2026-11-25-m4-r4-fallback.md)).
GPU server 1's load was 121-140 during the run, and the server's own time
per call had a median of 0.78 s; the reply's pretty-printed JSON about
doubles the tokens generated.

**Result, prompt revision 4 (2026-11-26, Mac M4):** compact JSON. 39 of 40
interpreted right (97.5 %), 1 asked about (2.5 %), 0 wrong commits, latency
median 0.70 s (p10 0.49, p90 1.10): **PASS**
([results/2026-11-26-m4-r4-fallback-rev4.md](results/2026-11-26-m4-r4-fallback-rev4.md)).
GPU server 1's load was 127-130, and llama.cpp reused no cached prompt
(`cache_n` 0).

## Read-back latency (VUC-R1)

The read-back's latency of
[Voice-Read-Back.md § Measurements](../../../specs/Voice-Read-Back.md#measurements),
milestone VUC-R1: from the true end of speech to the read-back shown and to
its first audio sample, with a per-stage breakdown.

- `r1_readback.py`: the pipeline after the STT: T4 correction only
  (`../correction/compound_terms.py`), the read-back composed as R3's
  `answers.ReadBack`, the CLI render (corrections underlined), the fixture
  page render ([fixtures/r1-readback.html](fixtures/r1-readback.html), each
  correction in a `<mark>`), and the spoken text.
- `r1_bench.py`: feeds VUC-T1's 120 WAVs in real time to the conductor's
  turn detector; every turn end sends the audio so far to voice-stt with the
  context's prompt, then corrects, composes, shows the read-back in a
  pseudo-terminal and the page, and has voice-tts speak it to a WAV (never
  played). Run on Mac mini M1 with the conductor venv, under the load guard and
  the GPU server 2 lock.
- [r1_prereg.json](r1_prereg.json): the pre-registration (threshold, end
  rules, stage definitions, validity), committed with the code and the
  checker before any measured run.
- `check_r1_results.py`: recomputes every stage and the verdict from the
  stored timestamps, re-runs the pipeline on every stored transcript, and
  verifies the corpus and the pipeline files against the pre-registration
  commit (exit 0: PASS; 2: valid, FAIL; 1: invalid).

```sh
python3 r1_bench.py run --stamp <stamp>                 # m1-mini, conductor venv
python3 r1_bench.py export --stamp <stamp> --prereg-commit <sha> --export results/<date>-m1-mini-r1-latency
python3 check_r1_results.py results/<date>-m1-mini-r1-latency.json
```

**Result (2026-11-26, Mac mini M1 under its everyday load, voice-stt and voice-tts on
GPU server 2):** with the conductor's 0.6 s turn end, the read-back is shown
1.29 s after the true end of speech (median; p10 1.06, p90 1.47) and its first
audio sample comes at 1.48 s (p10 1.25, p90 1.72), 240 records over two runs:
**PASS**
([results/2026-11-26-m1-mini-r1-latency.md](results/2026-11-26-m1-mini-r1-latency.md)).
With the spec's 1500 ms end of input instead, shown 2.16 s (p90 2.37, over the
1.5 s median) and first audio 2.34 s. Per stage (0.6 s rule): turn end 0.64 s,
STT 0.64 s, TTS first byte 0.19 s; correction, compose and render under 3 ms.
