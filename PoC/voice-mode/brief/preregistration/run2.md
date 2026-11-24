<!-- cspell:ignore regrade regrades regraded gradings scorings handcheck -->

# vuc_c1_brief_coverage, run 2: pre-registration

Registered 2026-11-23, before run 2. Approved by name 2026-11-22/23 by Zahary
Karadjov, relayed by the coordinator: "A second pre-registered run with the
corrected grader prompt (true extra details are not contradictions): the same
12 situations, questions, keys and threshold. Run 1 stays on record as a
FAIL."

## Why

In run 1 (`../results/2026-11-22-gpu-server-001-brief-coverage.json`,
verdict FAIL, 45 of 60), the grader marked correct answers `incorrect`
because they quoted true details from the brief that the key does not
mention (`../results/2026-11-22-gpu-server-001-brief-coverage-handcheck.md`).

## What changes: only the grader prompt

Run 2 grades with [`../prompts/grader_run2.txt`](../prompts/grader_run2.txt)
in place of [`../prompts/grader.txt`](../prompts/grader.txt). The new prompt
says that the key lists the facts an answer must contain, not everything
that is true. An extra detail drawn from the brief is not a contradiction.
Only a statement that conflicts with the key (a different number, a
different identifier, the opposite claim) fails an answer. The definitions
of `correct`, `incorrect` (it keeps "a partial answer is incorrect") and
`not_answered` are otherwise unchanged.

## What stays the same

Everything else in [`judging.md`](judging.md) and [`situations.json`](situations.json)
stays the same:

- the 12 situations, the 60 questions, their keys and `must_contain`;
- the threshold: at least 48 of 60 answered and 12 of 12 talker summaries
  at most 4000 tokens;
- the scoring rule (grader `correct` and an exact check that passes or does
  not apply), the normalisation, the Wilson interval, the cluster bootstrap,
  the agreement and kappa, the quantiles;
- the reader prompt and the writer prompts;
- the model and settings: `local-default` on gpu-server-001
  (Qwen3.6-35B-A3B Q4_K_M, llama.cpp `b8983-80afa33`), temperature 0,
  top_p 1, seed 1234, thinking off, grader `max_tokens` 200, and one retry
  of an unparsable grader reply, then `incorrect`.

## Briefs and answers are reused, not regenerated

Run 2 does not run the writer or the reader again. It takes every brief,
talker summary, token count and reader answer (primary and secondary)
verbatim from run 1's export, whose sha256 is
`7c24240a6efd0c74baf48fef62147aa5057d86d99b29adfd0045cc5ba35541d8`. It
re-runs only the grader, on all 120 answers (60 from the brief, 60 from the
summary), and recomputes the exact checks and the scores. This isolates the
change the operator approved, the grader. llama.cpp at temperature 0 is
not bit-reproducible under concurrent load, so regenerating would change the
briefs and the answers as well, and would mix a writer or reader change
into the comparison. The summaries' token counts are run 1's, unchanged:
the token half of the threshold is therefore the same 12 of 12.

## Run 1 stays as recorded

Run 1's export, table and hand check are not modified. `../check_coverage.py`
still checks run 1's export with run 1's grader prompt, and that check still
gives FAIL. For run 2's export (`"run": 2`), the checker additionally
verifies:

- this file's sha256 and the run-2 grader prompt's sha256 are the ones the
  run recorded;
- the run-1 export it reused has the sha256 above;
- every brief, summary, token count and answer equals run 1's.

## Output and hand check

- `../results/2026-11-23-gpu-server-001-brief-coverage-run2.json` and
  `.md`: the run-2 export and table.
- `../results/2026-11-23-gpu-server-001-brief-coverage-run2-handcheck.md`:
  the same 10 sampled gradings as run 1 (indexes 0, 6, ..., 54), every
  question that run 2 still scores as not answered, and every disagreement
  between the two scorings. It also compares the grader's agreement with the
  exact check (Cohen's kappa) in run 1 and run 2. The hand check is reported
  and does not change the score.
- One pass, no re-run to pick a result. A run that fails for an
  infrastructure reason is repeated in full, and the failure is reported.
