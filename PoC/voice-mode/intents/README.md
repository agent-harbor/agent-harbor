# Dictation intents (VUC-I1, VUC-I2)

Intent parsing and `TaskDraft` structuring of
[Voice-Dictation-Intents.md](../../../specs/Voice-Dictation-Intents.md)
(§ Intents, § Intent Parsing, § Structuring, § Measurements), milestones
VUC-I1 and VUC-I2 of `milestones/2026-11-21-Voice-Use-Cases.milestones.org`.

- `intents.py`: `classify(text, surface, workspace, client)` parses a voice
  memo, a channel voice message or an always-on wake into one of feedback,
  task, project draft, spec draft or question, with one call to
  gpu-server-001's llama.cpp (Qwen3.6-35B-A3B, temperature 0, seed 1234,
  through `../brief/llm.py`). `commit_plan` says what an OK would commit; a
  project or spec draft is never approved. The decisions the spec leaves open
  are in its docstring.
- `structuring.py`: `structure(text, kind, context, client)` turns a project,
  spec or long dictation into a `TaskDraft` (requirements, constraints,
  repository, branch, agents, models, risk notes). No `local-manager`
  dialogue backend exists as runnable code, so this is the structuring prompt
  on the same gpu-server-001 model. It also holds the pre-registered scoring
  (`score_draft`, `invented_values`).
- `i1_corpus.py`, `i2_corpus.py`: the fixtures and their keys, separate
  development items, and the pre-registered rules.
  [corpus/i1-manifest.json](corpus/i1-manifest.json) (with each `say -o`
  WAV's sha256; the WAVs are in `~/vuc-work.noindex/i1i2/wavs`,
  `VUC_I1_WAVS`) and [corpus/i2-manifest.json](corpus/i2-manifest.json) were
  each committed before any measured call.
- `i1_bench.py`, `i2_bench.py`: the measurements. I1 classifies the scripted
  text, then the same utterances read by voice-stt (T1's STT, workspace
  identifiers as the prompt). I2 structures the 20 dictations and times each
  call.
- `check_i1_results.py`, `check_i2_results.py`: re-grade an export from the
  model's stored replies with the committed code, check it against its
  pre-registration commit and recompute its summary (exit 0: valid and the
  threshold met; 2: valid, not met; 1: does not recompute).
- `common.py`: provenance, load probes, an LLM client that keeps
  llama.cpp's timings, and a standard-library voice-stt client.

Thresholds (approved 2026-11-25 by Zahary Karadjov):

- I1: at least 90 % intent accuracy and no project or spec draft approved by
  the parse alone, on each of the two runs.
- I2: at least 85 % of the key fields right, no invented field value, and a
  structuring latency p90 of at most 10 s.

```sh
python3 i1_bench.py text --out W/text.json
python3 i1_bench.py stt --out W/stt.json
python3 i1_bench.py spoken --stt W/stt.json --out W/spoken.json
python3 i1_bench.py export --text W/text.json --spoken W/spoken.json --stt W/stt.json --export results/<date>-m4-i1
python3 check_i1_results.py results/<date>-m4-i1.json
python3 i2_bench.py --export results/<date>-m4-i2
python3 check_i2_results.py results/<date>-m4-i2.json
```

Measured runs hold `~/vuc-work.noindex/gpu1-lock` while they call
gpu-server-001, and `gpu2-lock` while they call voice-stt.

Tests (standard library and pytest only):
`python3 -m pytest -c tests/pytest.ini tests/`.
