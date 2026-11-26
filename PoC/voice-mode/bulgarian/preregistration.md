# Bulgarian voice test: pre-registration

<!-- cspell:disable -->

Status: pre-registered on branch `vuc-bg` before any measured call. The
commit that adds this file is the pre-registration commit; every export
records its SHA, and `check_bulgarian_results.py` refuses an export whose
pre-registered files changed after it.

Governing text:

- the research `~/.local/state/voice-mgr/vuc-bulgarian-2026-11-26.md`, § 5
  (prompts) and § 6 (the fixture, the metrics, the TTS check);
- the operator's decision of 2026-11-26 (Zahary Karadjov),
  `~/.local/state/voice-mgr/vuc-first-wave-answers-2026-11-25-addendum.md`,
  § "Bulgarian and gpu-server-001": run the fixture test with local TTS;
  Piper bg_BG-dimitar, BgTTS-38M and MMS-TTS for comparison, each with its
  licence; Daria fixtures, never played; no cloud TTS.

**No pass/fail threshold was set.** The figures, with 95 % intervals, and
the best condition go back to the operator, who decides whether Bulgarian
is good enough for a cascade (Whisper → Qwen → a local TTS).

## Fixture (`fixture.py`, `corpora/bg-fixture-manifest.json`)

- **B-mono**: 30 Bulgarian sentences about workspace work, with no Latin
  letter and no digit.
- **B-mix**: 40 Bulgarian sentences with 1-3 English code identifiers each
  (49 identifiers in all), drawn from VUC-T1's call briefs. **15** of them
  carry a Bulgarian ending on an English word, written after a hyphen
  (`MAX_REPLAY_BATCH-а`, `merge-ни`); in 8 of the 15 the ending is on an
  identifier.
- **E-ctl**: 10 English sentences, each the English of one B-mix sentence
  of its group.
- **Secondary, not part of the 80**: E-ctl-Samantha, the same 10 English
  texts spoken by the stock en_US voice Samantha, because Daria reads
  English with Bulgarian letter rules and E-ctl alone would measure her
  accent, not the language gap.
- Ten groups, one per VUC-T1 call brief (`vuc_t1_corpus.CALL_BRIEFS`,
  imported): each has 3 B-mono, 4 B-mix and 1 E-ctl sentence.
- Each item has its reference (`ref`), the text `say` speaks (`spoken`),
  its identifiers in canonical Latin form, and its inflected English words.
- Spoken forms follow VUC-T1: an identifier is said as a person reads it
  (`max replay batch`, `voice panel dot spec dot ts`), in Latin script.
- **Audio**: `say -v Daria -o <id>.aiff <spoken>`, then
  `afconvert -f WAVE -d LEI16@16000 -c 1` (16 kHz mono PCM16). Daria is the
  stock bg_BG voice: synthetic, no real person's voice. Never played. Two
  renders are byte-identical on macOS 26.5.1 (25F80); the manifest records
  every WAV's sha256 and the macOS build.
- **Known limitation**: Daria reads Latin identifiers with Bulgarian letter
  rules, so the B-mix audio is a synthetic Bulgarian accent on English
  words, not a developer's real pronunciation.

## STT (`bg_stt.py`)

gpu-server-002's voice-stt (speaches, `:8771`), as a client only.

- **Conditions** (12): model {turbo =
  `deepdml/faster-whisper-large-v3-turbo-ct2`, large-v3 =
  `Systran/faster-whisper-large-v3`} × language {`bg`, auto-detect} ×
  prompt {none; `ids`: the group's VUC-T1 call-brief prompt, built the way
  the conductor builds it (`vuc_t1_corpus.material_prompt`); `ids+bg`: that
  prompt, then ". " and the hint `Говорим на български, а имената от кода
пишем на латиница.`}. The hint goes last because faster-whisper keeps the
  last 223 prompt tokens.
- **Run**: every one of the 90 WAVs (80 + 10 secondary) under every
  condition, once (1,080 requests), sequential, in one shuffle seeded 20261126. `response_format=verbose_json`, so auto-detect runs record the
  detected language. A failed request is retried once after 2 s; a second
  failure is recorded and scored as an empty transcript.
- **Lock**: the measured run needs the gpu2 lock
  (`~/vuc-work.noindex/gpu2-lock`, owner `bg`); the bench refuses without it
  and never takes it. Development calls (a few requests) need no lock and
  are never exported.
- **Loads**: m4's and gpu-server-002's load at the start, every 120
  requests and at the end; m4's 1-minute load with every request. Latency
  (p50, p95 of request wall time) is informational: no latency question
  was asked.

## Metrics (`scoring.py`)

- **Normaliser** (research § 6): lower-case; ё → е, ѝ → и; every character
  that is not a letter or a digit becomes a space; spaces collapse.
- **CER** (headline): character Levenshtein over the normalised strings /
  the normalised reference's length. **WER**: word Levenshtein over the
  normalised words. Both pooled over a set (sum of edits / sum of lengths).
- **Identifier recall** (B-mix): a reference identifier is a hit when a
  transcript token equals its canonical Latin form, case-insensitively,
  either as it is or after its edge punctuation and a Bulgarian ending are
  removed: a Cyrillic ending, hyphenated or attached to a Latin stem
  (`MAX_REPLAY_BATCH-а`, `agentsа`), or one of the fixture's endings written
  in Latin after a hyphen (`-a`, `-ta`, `-at`, `-ni`, …; a development call
  returned `VoiceToker-a`).
- **Identifiers in Cyrillic** (B-mix): the share of reference identifiers
  that are not hits and whose aligned transcript token (word-level
  Levenshtein alignment over edge-stripped tokens) holds a Cyrillic letter.
  The other misses are counted as `latin` (misspelled in Latin) or
  `missing` (deleted).
- **Inflected-stem recall** (secondary): an inflected English word counts
  when a transcript token starts with its Latin stem.
- **English-control WER**: WER on E-ctl (and, secondary, E-ctl-Samantha).
- **Language flips** (auto-detect only): Bulgarian items not detected as
  `bg`; English items not detected as `en`.
- **Intervals**: 95 % percentile bootstrap over utterances, 10,000 draws,
  seed 20261126 (`stt_prompt_bench.bootstrap_ci`). Paired differences
  resample the same utterances for both conditions.
- **Sets** reported per condition: B-mono, B-mix, the 70 Bulgarian pooled,
  E-ctl, E-ctl-Samantha.
- **Comparisons** (a − b, paired, on CER over the 70 and recall over
  B-mix): every condition against the best; and each factor with the other
  two fixed: large-v3 − turbo, auto − bg, ids − none, ids+bg − none,
  ids+bg − ids.
- **Best condition**: the lowest pooled CER over the 70 Bulgarian sentences;
  a tie goes to the higher B-mix identifier recall, then to the earlier
  condition in `bg_stt.CONDITIONS` (turbo first).

## TTS (`tts.py`, `requirements-tts.txt`)

Local only, on m4's CPU; no GPU, no lock. One venv,
`~/vuc-work.noindex/bg/venv` (Python 3.13; the pins are
`requirements-tts.txt`). Every model is fetched by repository revision and
its weights checked against the published sha256.

| Candidate                    | Source (revision)                                                                                                                                                        | Licence                                                                                     | Role                             |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------- | -------------------------------- |
| Piper `bg_BG-dimitar` medium | `rhasspy/piper-voices` @ `5ec43b18`; onnx sha256 `2305bc55…`                                                                                                             | voice: CC0 dataset, repo MIT; engine piper-tts 1.8.0 GPL-3.0-or-later (+ espeak-ng GPL-3.0) | candidate                        |
| BgTTS-38M-V2                 | `didodo11/BgTTS-38M-V2` @ `37027a82`; checkpoint sha256 `b072815b…`; codec `Aratako/MioCodec-25Hz-24kHz` @ `3a737f0d`; miocodec @ `f41765d4`; WavLM base+ via torchaudio | Apache-2.0 (self-reported, community); codec MIT                                            | candidate                        |
| MMS-TTS `bul`                | `facebook/mms-tts-bul` @ `dfe9ccab`; safetensors sha256 `02073675…`                                                                                                      | CC-BY-NC-4.0                                                                                | comparison only (non-commercial) |
| Daria (macOS `say`)          | macOS 26.5.1 (25F80)                                                                                                                                                     | macOS system voice                                                                          | baseline, not a candidate        |

- **Texts**: the 30 B-mono sentences (as written) and the 40 B-mix sentences
  twice: as written (`ref`, primary: what an LLM would hand a TTS) and in
  Daria's spoken form (`spoken`, secondary). 110 syntheses per voice. No
  preprocessing is added, so MMS-TTS (Cyrillic-only vocabulary) silently
  drops Latin text: that is measured, not worked around.
- **Settings**: 4 CPU threads (torch, onnxruntime). MMS-TTS and BgTTS seed
  torch with 20261126 + the synthesis index; Piper samples inside its ONNX
  graph and cannot be seeded. BgTTS: temperature 0.3, top-k 250, top-p
  0.95, repetition penalty 1.1, at most 512 tokens (its card's
  recommendation); its checkpoint is loaded with `weights_only=True`. Its
  voice is cloned from Daria saying `Добър ден. Това е кратък пример на моя
глас за настройка на модела.` (outside the fixture), so no real person's
  voice is used.
- **RTF**: the synthesis call's wall time / the output audio's duration,
  after one unrecorded warm-up; median with p10 and p90, with m4's load
  (m4 runs other work, which inflates RTF).
- **Round trip** (needs the gpu2 lock, with the STT runs): every
  synthesized WAV, converted to 16 kHz with the fixture's `afconvert`
  arguments, through the best STT condition with its group's prompt; CER
  per set, identifier recall and identifiers in Cyrillic on B-mix, for
  each form. A synthesis with no audio scores as an empty transcript.
- **Stress check** (`stress.py`, `stress/stress-pairs.json`): 10 stress
  minimal pairs, each reading in a carrier sentence that needs it, without
  stress marks. Each voice synthesizes the 20 sentences; the clips get
  opaque codes in a seeded order (`stress/rating-sheet.md`), with a
  separate key (`stress/key.json`). The rating is the operator's (a native
  speaker, off the agent hosts); no agent rates or plays a clip. The pairs
  were proposed by an agent, so the rater may strike a pair.
- **Not done**: a UTMOS-style MOS proxy (research § 6, item 3, secondary
  and of unknown validity for Bulgarian) is not part of this run.

## Export and checker

`export.py` writes `results/<date>-bulgarian.{json,md}` with the raw
records and the derived figures. `check_bulgarian_results.py` checks the
corpus hash, the pre-registration commit, the completeness of every run
(the 1,080 STT requests with their pre-registered prompts; 110 syntheses
per voice with their seeds; every WAV once through the best condition) and
recomputes every figure. Exit 0 valid, 1 invalid. Its tests
(`tests/test_checker.py`) include negative controls: each mutated export
must fail.
