<!-- cspell:ignore gradings regraded handcheck unpushed -->

# vuc_c1_brief_coverage, run 2: hand check and comparison, 2026-11-23

Run 2 is pre-registered in
[`../preregistration/run2.md`](../preregistration/run2.md). It reuses run 1's
briefs, talker summaries, token counts and reader answers verbatim, and
grades all 120 answers again with the corrected grader prompt
[`../prompts/grader_run2.txt`](../prompts/grader_run2.txt). The model and
settings are the same as run 1: Qwen3.6-35B-A3B on gpu-server-001,
llama.cpp `b8983-80afa33`, temperature 0, seed 1234, and the model was the
same at the start and the end.

The export is
[`2026-11-23-gpu-server-001-brief-coverage-run2.json`](2026-11-23-gpu-server-001-brief-coverage-run2.json),
with the table beside it. Run 1's files are unchanged and stay on record as
a FAIL.

**Run 2: 53 of 60 answered (88.3 %, Wilson 95 % CI 77.8-94.2 %), and 12 of
12 talker summaries within 4000 tokens. Verdict: PASS** (the threshold is
48 of 60 and 12 of 12).

## Grader agreement, run 1 against run 2

The table compares the grader with the exact check, on the 56 questions
where the exact check applies.

|                                       | run 1 (`grader.txt`) | run 2 (`grader_run2.txt`) |
| ------------------------------------- | -------------------- | ------------------------- |
| answered (primary)                    | 45 of 60             | 53 of 60                  |
| grader correct                        | 45                   | 53                        |
| agreement with the exact check        | 45 of 56 (80.4 %)    | 53 of 56 (94.6 %)         |
| Cohen's kappa                         | 0.35                 | 0.70                      |
| answered from the summary (secondary) | 42 of 60             | 49 of 60                  |

Eight questions went from `incorrect` to `correct`: S02-Q5, S04-Q3, S06-Q2,
S07-Q3, S08-Q4, S10-Q3, S10-Q4 and S12-Q1. No question went from `correct`
to `incorrect`. Five of the eight are among the seven run-1 verdicts I
disagreed with outright, and the other three are the borderline ones.
Kappa doubled, and all three remaining disagreements still go the same
way (the grader stricter than the exact check).

## The 10 sampled gradings (same indexes as run 1)

S01-Q1, S02-Q2, S03-Q3, S04-Q4, S05-Q5, S07-Q1, S08-Q2, S09-Q3, S10-Q4 and
S11-Q5 are all answered, and I agree with all 10. S10-Q4, which I disputed in
run 1, is now `correct`.

## Every remaining failure (7)

| question | run 2        | mine         | note                                                                                                                                                             |
| -------- | ------------ | ------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| S01-Q5   | not answered | agree        | reader: names ses-41d2c8 but not the commit "pin acp adapter 0.19.2", which is in the brief                                                                      |
| S04-Q1   | not answered | agree        | reader: no "38 %", so the exact check fails. The grader's claim that the true "15 / 17 minutes" figures conflict is wrong, but the verdict holds on the omission |
| S04-Q5   | not answered | borderline   | gives about 100 failures per 10 minutes and the 17 minutes of budget left, but says the brief "does not state" an hourly cost                                    |
| S09-Q1   | not answered | agree        | reader: names branch vuc-w2 but not VUC-W2 or ses-d4f1a2                                                                                                         |
| S10-Q1   | not answered | **disagree** | 02:00, 38 minutes, 6 unpushed commits: correct. The grader still reads "deletes 6 unpushed commits" as a conflict with "deletes 14 workspaces"                   |
| S11-Q4   | not answered | **disagree** | gives both measurements exactly (0.27 to 0.61, 0.83 to 0.88) after the preface "the brief does not state what each session measured"                             |
| S12-Q4   | not answered | agree        | reader: "NOT IN BRIEF", although the brief lists "7 %". The grader said `incorrect` rather than `not_answered`; the score is the same                            |

I disagree with 2 of the 17 checked gradings (S10-Q1, S11-Q4), and S04-Q5 is
borderline. Both disagreements would raise the count, so by my reading 55 of
60 are answered, or 56 with S04-Q5. This does not change the pre-registered
score of 53, which passes on its own.

## What this shows

- Every one of the 60 key facts is in its brief. The only fact not
  explicitly in a brief is S06-Q2's "no abuse seen", which the situation
  record itself gives only as figures; run 2 grades that answer correct.
  The 7 remaining failures are 4 reader omissions and 3 grader verdicts:
  S04-Q5 (borderline), and S10-Q1 and S11-Q4, which I count as correct.
- The reader, at temperature 0, sometimes leaves out a fact or says
  "NOT IN BRIEF" when the fact is in the brief (S12-Q4). This matters for
  VUC-C2 and C3, where the thinking assistant and the talker read the brief
  and its summary in the same way.
- The m4 load during the re-grading was 198 at the start and 144 at the
  end. The text does not depend on it, and timings are not a result.
