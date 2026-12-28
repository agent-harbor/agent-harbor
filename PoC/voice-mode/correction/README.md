# Domain correction strategies (VUC-T2 to VUC-T5)

<!-- cspell:ignore prereg metaphone BM25 Wilcoxon kokoro fastapi arpa reproexec -->

This directory holds the four correction strategies of
[Voice-Transcription.md § Stage 2](../../../specs/Voice-Transcription.md#stage-2-domain-error-correction).
They are milestones VUC-T2 to VUC-T5 of
`milestones/2026-11-21-Voice-Use-Cases.milestones.org`, and each strategy is
measured alone against VUC-T1's stored transcripts. The design was fixed in
[preregistration.md](preregistration.md) before any strategy was scored
(commit `67fc895e38e`).

- `common.py`: the spec's `Correction` and `CorrectionResult` records (with
  `corrected_span`), plus tokens, `norm`, Levenshtein, the original Metaphone
  and the vocabularies.
- `vocabulary_matching.py` (T2, strategy 1): matches single tokens against the
  context vocabulary: exact, separator-only, Levenshtein ≤ 2 and Metaphone. It
  abstains when the best match is tied.
- `context_aware.py` (T3, strategy 2): acts only on sites where vocabulary
  matching over the context and workspace vocabularies is ambiguous, and
  decides them with BM25 over the context's material lines. The PoC has no
  Semantic Index, so the material stands in for it.
- `compound_terms.py` (T4, strategy 3): joins spoken multi-word runs into
  vocabulary terms ("max replay batch" → `MAX_REPLAY_BATCH`, "CLI slash
  exec.md" → `CLI/exec.md`).
- `contextual_pass.py` (T5, strategy 4): C1's model on GPU server 1
  (llama.cpp, temperature 0, seed 1234, thinking off, strict JSON schema). The
  prompt is [prompts/contextual_pass.txt](prompts/contextual_pass.txt). This
  module also holds the pre-registered additions check.
- `correction_bench.py`: runs a strategy, scores it with T1's own functions
  and computes the false-correction judgment, the latency and the verdict.
- `check_correction_results.py`: recomputes every figure of an export. For
  T2-T4 it re-runs the committed strategy; for T5 it re-parses the stored
  model replies. Exit codes: 0 KEEP, 2 DROP, 3 NOT DECIDED, 1 invalid.

The vocabulary is the context group's material from the T1 manifest (the
call's brief, the screen's OCR lines, the dictation's workspace vocabulary).
T3 also reads [vocab/workspace-vocabulary.json](vocab/workspace-vocabulary.json),
the names of the crates and specs. No strategy reads a reference or the
expected identifiers, and a test checks this.

## Results (2026-11-23, Mac M4)

The primary condition is the own-prompt transcripts, pooled over 120
utterances. The baseline is T1's: exact WER 0.333, identifier recall 0.426.
Δ is corrected minus baseline. The intervals are 95 % paired bootstraps.

| strategy               | Δ recall (95 % CI)        | Δ exact WER (95 % CI)     | false-correction rate | p50 / p90 added ms (Mac M4 load) | verdict                              |
| ---------------------- | ------------------------- | ------------------------- | --------------------- | -------------------------------- | ------------------------------------ |
| T2 vocabulary matching | +0.049 (+0.018 to +0.084) | −0.012 (−0.021 to −0.005) | 0 of 11               | 0.037 / 0.084 (load 92)          | **DROP** (recall 0.001 short)        |
| T3 context-aware       | +0.000                    | +0.000                    | 0 of 0                | 0.52 / 1.79 (load 99)            | **DROP**                             |
| T4 compound terms      | +0.346 (+0.263 to +0.429) | −0.198 (−0.251 to −0.147) | 0 of 56               | 0.052 / 0.077 (load 87)          | **KEEP**                             |
| T5 contextual pass     | +0.469 (+0.380 to +0.557) | −0.241 (−0.296 to −0.190) | 5 of 90 = 0.056       | 940 / 1343 (load 97)             | **DROP** (FCR, latency, 7 additions) |

Results:
[results/2026-11-23-m4-t2.md](results/2026-11-23-m4-t2.md),
[results/2026-11-23-m4-t3.md](results/2026-11-23-m4-t3.md),
[results/2026-11-23-m4-t4.md](results/2026-11-23-m4-t4.md),
[results/2026-11-23-m4-t5.md](results/2026-11-23-m4-t5.md). Each file gives
per-context figures, the secondary no-prompt condition and every correction
with its judgment.

**Latency.** Mac M4 had 16 CPUs and a load of 70-120 throughout, with no quieter window in the 20 minutes watched. The lowest 1-minute load seen was 70.9. Mac M4's load inflates every figure below, and the T2-T4 numbers are still far under 100 ms. T2 and T4 add under 0.1 ms per utterance and T3 under 2 ms, so the load does not change any of their verdicts.

| strategy | run | Mac M4 load (mean of before/after) | wall p10 / p50 / p90 ms     | CPU p90 ms | decisive |
| -------- | --- | ---------------------------------- | --------------------------- | ---------- | -------- |
| T2       | 1   | 92.74                              | 0.018 / 0.038 / 0.092       | 0.089      |          |
| T2       | 2   | 91.66                              | 0.018 / 0.037 / 0.084       | 0.084      | yes      |
| T3       | 1   | 104.87                             | 0.255 / 0.535 / 1.727       | 1.713      |          |
| T3       | 2   | 99.39                              | 0.259 / 0.518 / 1.792       | 1.752      | yes      |
| T4       | 1   | 86.62                              | 0.024 / 0.052 / 0.077       | 0.077      | yes      |
| T4       | 2   | 118.5                              | 0.025 / 0.053 / 0.08        | 0.081      |          |
| T5       | 1   | 97.28                              | 626.657 / 940.07 / 1343.354 | n/a        | yes      |

**T2.** 11 corrections: 8 helpful, 3 neutral, none false. It gained 8 of 162
identifiers. A ninth would have passed the threshold (+0.05 needs 8.1). Most
of T1's misses are split identifiers, which a single-token matcher cannot
reach by design: those are strategy 3's. In the secondary condition it gains
+0.093.

**T3.** Only 3 sites in the primary condition were ambiguous (`capped_item`
or `CappedItem`, `call_id` or `CallId`, `ah_rest_client` or
`ah-rest-client`), and 4 in the secondary. All of them tied, because both
variants sit on the same material line, or because the deciding words were
the site's own words, which the pre-registered query excludes. So T3 made no
correction. Measured alone, the strategy can only add what disambiguation
adds, and on this corpus that is nothing.

**T4.** 56 corrections, all helpful. The caveat is that each context's
material was written with the utterances' identifiers in it. T4 measures
recognition when the term is in the vocabulary, not vocabulary coverage.

**T5.** It has the largest gain, but it fails three of its criteria:

- 5 false corrections, where the model added context the user did not say:
  `Voice-Read-Back.md` → `specs/Voice-Read-Back.md`, `kokoro-fastapi` →
  `kokoro-fastapi-gpu`, `onPartialTranscript` →
  `session.onPartialTranscript`.
- 7 additions over 240 replies, for example `runs-on` and `register`.
- p90 latency of 1.34 s against the 800 ms limit (GPU server 1 load 65-97;
  Mac M4 does not affect a network call much).

The decisive additions check cannot see content that is added inside a
correction. `macbook 2012` → `macbook-2012.home.arpa` and `reproexec` →
`reprobuild-pm` pass it, because a correction's own tokens are allowed. The
word-growth list (50 entries) flags these, but it also flags every separator
join, so it does not measure additions.

**Interrupted runs.** The first T4 run and the first T5 run were stopped by
a SIGINT from the agent's shell before they wrote anything. The T5 run had
finished its 240 model calls; the T4 run had not reached its export. No
result from either run was seen. Both were run again unchanged, and the
committed exports are from those second runs. There is no other deviation
from the pre-registration.

## Re-verify

```sh
for s in t2 t3 t4 t5; do python3 check_correction_results.py results/2026-11-23-m4-$s.json; done
python3 -m pytest -c tests/pytest.ini tests/   # standard library and pytest only
```

Re-run a strategy (T5 calls GPU server 1):

```sh
python3 correction_bench.py t4 --export results/<date>-m4-t4
python3 correction_bench.py t4 --add-latency-run results/<date>-m4-t4.json
```
