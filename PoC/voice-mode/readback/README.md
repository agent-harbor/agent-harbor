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

**Result (2026-11-22, m1-mini, voice-stt on gpu-server-002):** 92 of 101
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
