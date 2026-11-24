<!-- cspell:ignore scorings openbmb minicpm gradings -->

# vuc_c1_brief_coverage: pre-registration

Milestone VUC-C1 of `milestones/2026-11-21-Voice-Use-Cases.milestones.org`
(call brief template and writer), spec `specs/Voice-Channel.md`, "The Prepared
Call" and "The call brief". Registered 2026-11-22, before any run. This file,
[`situations.json`](situations.json) and the two judging prompts
([`../prompts/reader.txt`](../prompts/reader.txt),
[`../prompts/grader.txt`](../prompts/grader.txt)) are committed before the
code that runs them and before any result.

## Threshold (approved 2026-11-22 by Zahary Karadjov)

At least 80 % of the 60 questions are answerable from the brief alone, and the
talker summary is within 4000 tokens in 12 of 12 situations.

In counts: **at least 48 of 60 questions answered**, and **12 of 12 talker
summaries at most 4000 tokens**. Both must hold for a pass.

## What is measured

- **12 scripted situations** (`situations.json`): a failed landing (S01), a red
  CI gate (S02), a spec question (S03), an urgent production outage (S04), a
  decision between two designs (S05), an urgent leaked secret (S06), a
  dependency bump that breaks the build (S07), a performance regression (S08),
  a ready review with a naming decision (S09), an urgent irreversible cleanup
  (S10), a conflict between two agents' branches (S11) and a release go/no-go
  (S12). Three are urgent calls (S04 `production_impact`, S06
  `security_or_secret`, S10 `irreversible_soon`), nine are call requests.
- **5 scripted questions per situation**, 60 in all, each with a **key**: the
  facts that make it answered, and `must_contain`, the identifiers and figures
  an answer must contain (below). Every key's facts are in its situation's
  `input`, so every question is answerable in principle.

## Who sees what

1. **The writer** (`../writer.py`) sees only a situation's `id`, `kind`,
   `urgency_reason` and `input`. It never sees the questions, the keys or
   `must_contain` (enforced in code and by a unit test). It writes the brief
   (template sections: Situation; Why now, for urgent calls only; Questions,
   each with options and a recommendation; Facts; Not known) and the talker
   summary.
2. **The reader** sees only the brief Markdown, through
   [`../prompts/reader.txt`](../prompts/reader.txt), and one question at a
   time (a fresh conversation per question). It answers, or replies
   `NOT IN BRIEF`.
3. **The grader** sees the question, the key and the reader's answer, through
   [`../prompts/grader.txt`](../prompts/grader.txt), and returns `correct`,
   `incorrect` or `not_answered` with a one-sentence reason.

## Model and settings (fixed)

The writer, the reader and the grader use the same model, the LLM access the
PoC already uses for its live responder preset `gpu-server-001`
(`../brain/responder.py`, `PRESETS`): llama.cpp's OpenAI-compatible server at
`http://gpu-server-001.home.arpa:8080/v1/chat/completions`, model alias
`local-default`, which on 2026-11-22 serves
`/var/lib/llm-models/qwen3.6-35b-a3b-q4_k_m.gguf` (Qwen3.6-35B-A3B, Q4_K_M),
llama.cpp build `b8983-80afa33`. No API key; no Keychain; not `ah ask`.

Every request: `temperature` 0, `top_p` 1, `seed` 1234, thinking off
(`chat_template_kwargs.enable_thinking=false`, as the preset sends), not
streamed. `max_tokens`: reader 300, grader 200. The run records the model
path and build from `GET /props` at its start and end; if they differ from
the above or from each other, the run is reported as not comparable.

The grader's reply must parse as the JSON object the prompt asks for (the
first `{...}` in the reply). An unparsable reply is retried once with the same
request; if it still does not parse, the verdict is `incorrect` and the
question is flagged `grader_unparsed`.

## Scoring (the primary metric)

Two scorings per question:

- **Model grader**: the grader's verdict; `correct` passes.
- **Exact check**: every group in `must_contain` must be matched by the
  answer; a group is a list of alternatives, any one of which matches. An
  empty `must_contain` (4 questions: S06-Q4, S07-Q5, S08-Q5 and S11-Q2, whose
  answers have no identifier or figure) means the exact check is not
  applicable. Matching is on normalised text:
  1. Unicode NFKC, lower case; the dashes U+2010-U+2015 and U+2212 become `-`;
  2. a comma, a no-break space (U+00A0) or a narrow no-break space (U+202F)
     between a digit and three digits is removed (`1,284` becomes `1284`);
  3. every character other than `a-z` and `0-9` becomes a space, and runs of
     spaces collapse to one;
  4. a needle matches when `" " + needle + " "` occurs in `" " + answer + " "`
     (whole words: `3` does not match `38`).

**A question is answered when the model grader says `correct` and the exact
check passes (or is not applicable).** The share answered is
answered / 60.

Reported alongside (not part of the threshold): the grader-only share, the
exact-only share, and the **agreement** between the two scorings on the
questions where the exact check applies: the share of questions where
"grader correct" and "exact check passes" agree, and Cohen's kappa.

**95 % confidence interval** of the share answered: the Wilson score interval
for n = 60. Because questions cluster in situations, a cluster bootstrap
over the 12 situations (10 000 resamples of 12 situations with replacement,
Python `random.Random(0)`, percentile 2.5-97.5) is reported as a sensitivity
figure. The verdict uses the point count (48 of 60), not an interval.

## Tokens

Counted with the talker's own tokenizer: MiniCPM-o 4.5's, from
`openbmb/MiniCPM-o-4_5` at revision `d59117d19ddb8a28a62f1b5f4e3b34ac48d510a4`
(the revision `../talker/minicpm.py` pins), files `tokenizer.json` (sha256
`6d55eb34389b8c87403763cc1d80447d91c85c7cd39cd5e3c0dc2d49edad989d`) and
`tokenizer_config.json` only (no model weights), loaded with Hugging Face
`tokenizers` 0.22.1, `encode(text, add_special_tokens=False)`.

- **Talker summary tokens** (the threshold's figure): the conversation item
  exactly as the talker prefills a system item
  (`../talker/minicpm.py`, `add_text`): `"(System note: " + summary + ")"`.
  The chat-template wrapper around a user turn (a constant handful of tokens)
  is not counted.
- **Brief tokens** (reported, no threshold): the brief Markdown.

The 4000-token figure is the prototypes' context limit for MiniCPM-o 4.5 on a
24 GB GPU (`../latency/README.md`, "Context limit", VMP-M6a).

Medians are given with p10 and p90 (nearest-rank on the 12 situations).

## Secondary, exploratory (no threshold)

The same reader and grader are run on the talker summary instead of the
brief, for the same 60 questions. This informs VUC-C3 (what the talker can
answer alone) and is not part of the C1 verdict.

## Hand check

After the run the person running the track reads at least 10 gradings: the
questions at indexes 0, 6, 12, ..., 54 of the 60 in order (S01-Q1, S02-Q2,
S03-Q3, ...), plus every question where the two scorings disagree. For each
they record their own verdict and list the ones where they disagree with the
primary score. The hand check is reported; it does not change the score.

## Freezing

- No situation, question, key, `must_contain` entry or judging prompt changes
  after this file is committed.
- The writer's code and prompts are frozen in the commit before the run.
  The run is one pass over the 12 situations; there is no re-run to pick a
  better result. A run that fails for an infrastructure reason (the endpoint
  down, a timeout) is repeated in full and the failure reported.
- The export is checked by `../check_coverage.py`, which recomputes every
  exact check, the counts, the interval and the verdict from the export and
  this directory, and refuses an export whose pre-registration hashes differ
  from these files.
