<!-- cspell:ignore prereg metaphone Philips BM25 abstains distractors PUNCT Wilcoxon wilcoxon -->

# VUC-T2 to VUC-T5: pre-registration

Milestones VUC-T2, T3, T4 and T5 of
`milestones/2026-11-21-Voice-Use-Cases.milestones.org`, spec
`specs/Voice-Transcription.md` § Stage 2 (Correction Strategies 1-4) and §
Measurements. Registered 2026-11-23 on m4, before any strategy is written or
scored. This file, [`vocab/workspace-vocabulary.json`](vocab/workspace-vocabulary.json)
and [`prompts/contextual_pass.txt`](prompts/contextual_pass.txt) are committed
before the code that runs them and before any result.

Disclosure: VUC-T1's transcripts are committed
(`../latency/results/2026-11-22-m1-mini-vuc-t1.json`) and were read while this
design was written. The parameters below are fixed here, before any strategy
has produced a correction; any change after the first scored run is reported
as a deviation, with the pre-registered figure kept beside it.

## Thresholds (approved 2026-11-22 by Zahary Karadjov)

- **T2, T3, T4:** a strategy is kept if Δ identifier recall ≥ +0.05, with a
  false-correction rate ≤ 2 % and added p90 latency ≤ 100 ms.
- **T5:** the same, but added p90 latency ≤ 800 ms, and 0 additions of
  content not spoken.

## Input

- VUC-T1's export `../latency/results/2026-11-22-m1-mini-vuc-t1.json`
  (sha256 `2c04dbaa45dbf4723609dfe459d8a280bbf9f3d8c89234ae4c1a505aed75b082`),
  all 3 contexts × 40 utterances. Each record's `transcript` is its round-1
  transcript, as in stt_prompt_bench and T1 (T1 recorded 0 differing
  transcripts between rounds). The checker verifies the hash and that every
  transcript used is the export's.
- **Primary condition** (decides the verdicts): `own`, each context's own
  prompt, the production setup. Baseline: T1's own-prompt figures per context
  and pooled over the 120 utterances, recomputed from those records with T1's
  scoring.
- **Secondary condition** (reported, not decisive): `none`, the no-prompt
  transcripts, with the same vocabulary (the surface knows its material
  whether or not the STT was prompted).
- No audio and no STT call: the strategies read stored text only.

## Vocabulary (no leakage)

A strategy may read only: the utterance's transcript; its context group's
material from the T1 manifest (`corpora/vuc-t1-manifest.json` →
`contexts.<context>[group].material`); and, where stated, the workspace
vocabulary file. It never reads `ref`, `spoken` or `expected_identifiers`; the
strategies' code imports no scoring and no corpus module except to read the
material, and a test asserts that a strategy's output does not change when
those fields are altered.

- **The context vocabulary `V_ctx(group)`**: `screen.identifiers(material)`
  (the conductor's own extraction, no limit), keeping only identifier-like
  terms (`stt_prompt_bench.is_identifier`: `_ . - /` or a capital after the
  first character), plus each `/`-separated component and suffix path of a
  term with `/` that is itself identifier-like or at least 4 characters
  (`crates/ah-ledger/tests/replay.rs` adds `ah-ledger/tests/replay.rs`,
  `ah-ledger`, `replay.rs`, …). Ordered by the identifiers' rank, then
  components in order. Per context this is:
  - call brief: the brief's lines (session, repo, branch, failing test, options);
  - review page: the screen's OCR lines;
  - dictation: the workspace's vocabulary lines (repos, branches, specs, files).
- **The workspace vocabulary `V_ws`**: [`vocab/workspace-vocabulary.json`](vocab/workspace-vocabulary.json),
  the names of the directories directly under `crates/` (255) and of the
  `*.md` files directly under `specs/` (270) at agent-harbor `6e79ccbeb4a`,
  the same for every utterance. Nothing from `PoC/` (which holds the corpus).

Which strategy uses which: T2 `V_ctx`; T3 `V_ctx ∪ V_ws` (the Semantic Index
indexes the whole workspace, so its terms are the realistic distractors);
T4 `V_ctx`; T5 `V_ctx` as its candidate list and the material lines as its
context.

## Common definitions

- Transcript tokens: whitespace-separated, each with its character offsets;
  a token's core is the token with leading and trailing characters of
  `stt_prompt_bench.PUNCT` removed. A correction replaces cores (or a run of
  tokens from the first core's start to the last core's end) and keeps the
  surrounding punctuation.
- `norm(x)`: lower case with `- _ . / :` and whitespace removed.
- `lev`: Levenshtein distance over characters.
- `metaphone`: the original Metaphone (Lawrence Philips, 1990), implemented in
  the module from its published rules (standard library only; no package is
  downloaded).
- Every strategy returns the spec's `CorrectionResult` with `Correction`
  records (`original_span`, `corrected_span`, `original_text`,
  `corrected_text`, `confidence`, `source`); spans are half-open character
  offsets into `original` and `corrected`. Corrections never overlap.
- **A strategy emits no case-only correction** (one whose `corrected_text`
  equals `original_text` ignoring case): T1's scoring is case-insensitive, so
  such a change cannot be scored either way. T5's model may still change case
  in its rewritten text; that is allowed (casing) and not a correction.

## The strategies (each alone; no combination, that is T6)

**T2, vocabulary matching** (`source`: `vocabulary` or `phonetic`). Each
single token whose core has at least 4 characters, is not all digits and is
not in `screen.STOP`, against each term of `V_ctx`:

- exact (case-insensitive): no correction, and the token is left alone;
- separator match, `norm(core) == norm(term)`: distance 0, `vocabulary`;
- edit distance, `lev(lower(core), lower(term))` = 1 with both at least 4
  characters, or = 2 with both at least 6 characters: distance 1 or 2,
  `vocabulary`;
- phonetic, `metaphone(norm(core)) == metaphone(norm(term))`, the code at
  least 3 characters and the norms' lengths within 3: distance 3, `phonetic`.
  The candidates at the smallest distance win; if they are more than one
  distinct term, T2 abstains (ambiguity is T3's job). Confidence
  `1 - d / max(len(norm(term)), 1)` for vocabulary matches, 0.5 for phonetic.

**T3, context-aware correction** (`source`: `vocabulary`/`phonetic` for the
candidate's match kind). Acts only where vocabulary matching over
`V_ctx ∪ V_ws` is ambiguous, which is the spec's definition of the strategy.
The Semantic Index does not exist in the PoC; the index is the context
group's material lines, scored with BM25 (k1 1.2, b 0.75; documents the
material lines, words `stt_prompt_bench.tokens_words`).

- Sites: first multi-token sites, as T4 finds them (2-6 tokens whose joined
  norm equals a term's norm) but over `V_ctx ∪ V_ws`; then single tokens not
  covered, as T2 finds them but over `V_ctx ∪ V_ws`. A multi-token site's
  candidates are all terms with that norm; a single token's are the
  candidates with distance ≤ the smallest distance + 1.
- A site is ambiguous when it has at least 2 distinct candidate terms. Only
  ambiguous sites are corrected; unambiguous ones are left to T2 and T4.
- Each candidate's context score: the highest BM25 score of the transcript's
  words (those outside the site) against a material line that contains the
  candidate (case-insensitive substring); 0 if no line contains it. The
  highest context score wins; a tie goes to the smaller distance; a remaining
  tie abstains. A candidate with context score 0 can win only as the unique
  smallest distance among all-zero candidates. Confidence: the winner's share
  of the candidates' summed context scores (0.5 when all are 0).
- Multi-token sites are processed longest first, left to right; single tokens
  after them.

**T4, compound term recognition** (`source`: `vocabulary`). n-gram patterns
from `V_ctx`. Left to right; at each token the longest span of 6 down to 2
tokens is tried first. A span is eligible when no token but the last has
trailing punctuation and none but the first has leading punctuation. The
spoken separator words `dot`, `slash`, `underscore`, `dash`, `hyphen` inside a
span (never first or last) contribute nothing to its key. The span's key is
the norm of its cores joined; it matches a term whose norm is equal and at
least 5 characters long. Several distinct terms with that norm: abstain. The
span is replaced by the term as written; confidence 1.0.

**T5, the contextual pass** (`source`: `context`). Behind
`contextual_pass`, as the spec says, with its own candidate list (it does not
run T2-T4). The model and settings C1 used (`../brief/llm.py`):
gpu-server-001's llama.cpp OpenAI-compatible server (`DEFAULT_BASE`), its
responder preset, the Qwen3.6-35B-A3B model served there, temperature 0,
top_p 1, seed 1234, thinking off, not streamed, `max_tokens` 512, a strict
JSON schema (`{"corrected": str, "corrections": [{"original_text": str,
"corrected_text": str}]}`). No key, no `ah ask`, no Keychain. The system
message is [`prompts/contextual_pass.txt`](prompts/contextual_pass.txt); the
user message is

```text
Context:
<the group's material lines, one per line>

Candidate identifiers: <V_ctx, comma separated>

Transcript: <the transcript>
```

One call per utterance and condition (240), in corpus order, own first.

- The pass's `corrected` text is the model's `corrected`. Each correction's
  `original_span` is the first occurrence of its `original_text` in the
  transcript at or after the previous correction's end (exact, else
  case-insensitive); a correction whose text is not found is **invalid**
  (kept in the export, not in `corrections`). `corrected_span` is found the
  same way in the model's `corrected`; `[-1, -1]` when absent (counted).
- A reply that is not valid JSON of the schema, or an endpoint failure:
  the transcript is kept unchanged with no corrections, the error recorded,
  and its time counted in the latency.
- **Additions (decisive: 0 required).** Every token of the model's `corrected`
  (tokens as T1's exact tokens: lower case, leading and trailing punctuation
  stripped, which makes punctuation and casing free) must be a token of the
  input transcript, or a token of the `corrected_text` of a valid correction.
  Any other token is an addition. Counted over both conditions (240 replies);
  a single addition fails T5.
- Reported beside it, not decisive: unrecorded changes (tokens of the
  transcript with the valid corrections applied that differ from the model's
  text), invalid corrections, and corrections whose `corrected_text` has more
  words (`tokens_words`) than their `original_text`, each listed for review.

## Metrics

All scoring is T1's, imported, not copied: `stt_prompt_bench.score`
(exact WER tokens, identifier recall over the reference's identifiers),
`stt_prompt_bench.summarize` for WER per condition with the 95 % bootstrap
interval and the paired difference (bootstrap interval and exact Wilcoxon),
`stt_prompt_bench.bootstrap_ci` and `wilcoxon_p` for Δ recall. Bootstrap:
`stt_prompt_bench.BOOTSTRAP` (10000) draws, seed `stt_prompt_bench.SEED`,
utterances resampled, paired.

- Δ identifier recall = recall(corrected) − recall(baseline), pooled
  identifier hits over pooled identifiers; per context and pooled; 95 %
  paired bootstrap interval; exact Wilcoxon on per-utterance hit differences.
- Δ exact WER = corpus exact WER(corrected) − WER(baseline), with
  `summarize`'s paired interval and Wilcoxon.
- **Scored correction**: a correction whose original and corrected text have
  different T1 exact tokens. (Case-only changes are not emitted; T5's are not
  corrections.)
- **False correction**: a scored correction that, applied alone to the
  transcript, (a) lowers the number of the transcript's exact tokens matched
  by the reference (multiset intersection), i.e. it changes a token that
  matched the reference into one that does not, or (b) raises the
  utterance's exact-token edit distance to the reference, which covers an
  ordinary word made wrong. A correction that lowers the edit distance is
  **helpful**; the rest are **neutral**.
- **False-correction rate** = false corrections / scored corrections (0 when
  there are none), pooled over the condition's 120 utterances; also false
  corrections per 100 reference words (T1 exact tokens).

## Latency

The strategy's own added time per utterance, on m4, the correction call only
(the vocabulary and its phonetic codes and n-gram keys are built once per
context group and cached, as the spec's dictionary is; that build time is
reported separately).

- T2-T4: one warm-up pass over the 120 primary transcripts, then 5 timed
  passes; an utterance's figure is the median of its 5 wall times
  (`time.perf_counter`); p50 and p90 over the 120 (the plan's measurement
  rules also give p10). The thread CPU time (`time.thread_time`) is recorded
  the same way. m4's load (`guard.host_load`) is recorded before and after.
- Two runs: one when the code is ready, and one at the lowest 1-minute load
  seen while this work runs (m4's load is 100-200 on 16 CPUs). Both are
  reported, and m4's load inflates both. The **decisive run is the
  lower-load one**.
- If the decisive wall p90 exceeds 100 ms while the run's load is above m4's
  CPU count and the CPU-time p90 is within 100 ms, the latency criterion is
  **not decided (unmeasurable under load)**, reported with options, not a
  pass or a fail.
- T5: the wall time of each model call including parsing, one call per
  utterance; p50, p10 and p90 over the 120 primary calls. Recorded with m4's
  load and gpu-server-001's (`guard.server_load`, ssh, read-only; recorded
  as an error if ssh is refused).

## Verdict per strategy (primary condition, pooled over 120 utterances)

**KEEP** when Δ identifier recall (point estimate) ≥ +0.05, the
false-correction rate ≤ 0.02 and the decisive p90 latency ≤ the limit (100 ms;
800 ms for T5), and for T5 0 additions. **DROP** when any of these fails
(latency only when it is measured, above). **NOT DECIDED** when the others pass
and latency is not decided. The 95 % intervals are reported beside every
point estimate; they do not change the verdict.

## Outputs and checks

- `results/<date>-m4-t2.json` … `-t5.json` and a `.md` table beside each;
  `README.md` here with the per-strategy results and verdicts.
- `check_correction_results.py` recomputes every score, judgment, summary and
  verdict from an export, the T1 export and the committed code (for T2-T4 it
  re-runs the strategy and requires the same corrections; for T5 it re-parses
  the stored model replies), and fails on any difference.
- Unit tests per strategy and for the checker, including mutated exports;
  each test writes its own log (`../latency/tests/testlog.py`).
