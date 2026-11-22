<!-- cspell:ignore scorings gradings penalised unpushed -->

# vuc_c1_brief_coverage: hand check and analysis, 2026-11-22

The hand check of
[`2026-11-22-gpu-server-001-brief-coverage.json`](2026-11-22-gpu-server-001-brief-coverage.json),
made as `preregistration/judging.md` ("Hand check") prescribes. The checked
set is the 10 questions at indexes 0, 6, ..., 54 and the 11 questions where
the two scorings disagree, 20 distinct questions in all (S10-Q4 is in both).
The 4 remaining failures were also read. The hand check is reported here and
does not change the score. **The pre-registered verdict stands: FAIL, with
45 of 60 answered (threshold 48).** The talker-summary part passes: 12 of 12
summaries are within 4000 tokens, and the largest is 842.

## The 10 sampled gradings

| question | primary      | mine     | note                                                                                                                                          |
| -------- | ------------ | -------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| S01-Q1   | answered     | answered | agree                                                                                                                                         |
| S02-Q2   | answered     | answered | agree                                                                                                                                         |
| S03-Q3   | answered     | answered | agree                                                                                                                                         |
| S04-Q4   | answered     | answered | agree                                                                                                                                         |
| S05-Q5   | answered     | answered | agree                                                                                                                                         |
| S07-Q1   | answered     | answered | agree                                                                                                                                         |
| S08-Q2   | answered     | answered | agree                                                                                                                                         |
| S09-Q3   | answered     | answered | agree                                                                                                                                         |
| S10-Q4   | not answered | answered | **disagree**: the answer gives both options and recommends B with the key's reason. The grader called the true "41 GB" detail a contradiction |
| S11-Q5   | answered     | answered | agree                                                                                                                                         |

## Where the two scorings disagree (grader incorrect, exact check passed)

In all 11 cases the grader said `incorrect` and the exact check passed.

| question | mine         | why                                                                                                                                                     |
| -------- | ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| S02-Q5   | answered     | gives the 3 consecutive failures and that a re-run will not help; it leaves out the scarce Windows slots, which is part of the key's reason             |
| S04-Q3   | answered     | 214 failed creations and 3 of 8 pods; it leaves out the 2 tickets, so it is partial                                                                     |
| S04-Q5   | answered     | gives about 100 failures per 10 minutes and the 17 minutes of budget left, but also says the brief "does not state" an hourly total                     |
| S06-Q2   | answered     | $0.84 against a normal $0.80. The key's "no abuse seen" is an inference: the situation record gives only the figures, so the key over-states the record |
| S07-Q3   | **disagree** | openssl 3.5.4 / CVE-2026-3301: correct. The grader penalised true details from the brief ("not in the key")                                             |
| S08-Q4   | **disagree** | the 3 dependent PRs: correct. The key's second reason (the 250 ms budget) is not what the question asks                                                 |
| S10-Q1   | **disagree** | 02:00, 38 minutes, 6 unpushed commits: correct; the grader misread it                                                                                   |
| S10-Q3   | **disagree** | lock drift on platform: correct. The grader called the brief's true commit hashes a hallucination                                                       |
| S10-Q4   | **disagree** | as above                                                                                                                                                |
| S11-Q4   | **disagree** | gives both measurements exactly, after an odd preface                                                                                                   |
| S12-Q1   | **disagree** | 41 of 44 and the open items: correct. Mentioning the recommendation is not a contradiction                                                              |

I disagree with the primary score on 7 of the 20 checked questions: S07-Q3,
S08-Q4, S10-Q1, S10-Q3, S10-Q4, S11-Q4 and S12-Q1. Each is a clear grader
error that counts a correct answer as wrong. Four more (S02-Q5, S04-Q3,
S04-Q5, S06-Q2) are borderline: I would count them answered, but the
pre-registered rule ("a partial answer is incorrect") supports the grader.
By my reading, about 52 of 60 are answered (56 if the borderline cases
count). That reading is not the measurement.

## The other failures (I agree with the primary score)

| question | cause                                                                                              |
| -------- | -------------------------------------------------------------------------------------------------- |
| S01-Q5   | reader: it names ses-41d2c8 but not the commit "pin acp adapter 0.19.2", which **is** in the brief |
| S04-Q1   | reader: no "38 %", which is in the brief; the exact check fails                                    |
| S09-Q1   | reader: it names branch vuc-w2 but not VUC-W2 or ses-d4f1a2, which are in the brief                |
| S12-Q4   | reader: "NOT IN BRIEF", although the brief's Facts list "7 %"                                      |

## Analysis

- **The writer left out no fact that a key needs.** For each of the 15
  failed questions, the facts the key requires are in the brief, except S06-Q2's
  "no abuse seen", which the situation record itself states only as figures.
  The 15 failures come from the grader (11) and the reader (4).
- **The grader is strict in one consistent way.** Qwen3.6-35B-A3B at
  temperature 0 grades correct, true details from the brief as
  contradictions when the key does not contain them. Cohen's kappa between
  the grader and the exact check is 0.35, and every disagreement goes the
  same direction (grader stricter).
- **Per situation**, answered of 5: median 4, p10 2, p90 5. Both low
  situations (S04, S10: 2 of 5) are urgent, and their briefs are among the
  longest (964 and 1118 tokens).
- **Talker summary**: median 596 tokens (p10 418, p90 790, max 842), every
  one on its first attempt, far inside 4000. From the summary alone, the
  same reader and grader answered 42 of 60 (secondary, no threshold).
- **Host and load**: m4 ran the client, with a 1-minute load of 169 at the
  start and 196 at the end. The model ran on gpu-server-001; its build and
  model file were the same at the start and the end (`props_stable`). The
  load does not change the text; it changes only the timings, which are not
  a result here. The writer took 18-29 s per situation.
- **Validity note**: the run started about 2 minutes before the code commit
  `fd0c7c7a2d4` landed. That commit was waiting only on a shfmt reformat of
  `run.sh`. The writer prompts' sha256 in the export equal the committed
  files.
