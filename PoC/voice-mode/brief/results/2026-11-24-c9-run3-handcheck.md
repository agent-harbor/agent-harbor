<!-- cspell:ignore handcheck gradings getattrlist minicpm unpushed -->

# vuc_c9_expected_questions_coverage, run 3: details and hand check, 2026-11-24

The export is [`2026-11-24-c9-run3.json`](2026-11-24-c9-run3.json), its table
[`2026-11-24-c9-run3.md`](2026-11-24-c9-run3.md).
`python3 check_c9_results.py results/2026-11-24-c9-run3.json` recomputes both
parts: it exits 2, **valid, FAIL**. Part A passes; Part B fails both of its
conditions.

Pre-registration: Part A in `7f9a162d540` (`../preregistration/run3.md`),
Part B in `44b369e673a` (`../preregistration/c9_delegation.md` and
`c9_delegation.json`), after the writer change `67cc38af5c7`. The bench and
checker are in `595aae4b51a`; both runs used that tree.

## Runs

- **Part A**: `./run.sh coverage --run 3` (the brief venv), client on m4,
  2026-11-24 02:32:57-02:42:20 EET, m4 1-minute load 19.4 at the start and
  26.4 at the end. Writer, reader and grader: Qwen3.6-35B-A3B Q4_K_M on
  gpu-server-001's llama.cpp `b8983-80afa33` (the same at the start and the
  end), temperature 0, seed 1234, thinking off. One pass.
- **Part B sessions**: `python3 delegation.py sessions`, client on m4,
  03:05:40-03:15:21 EET under the gpu-server-002 mutex (it waited 23
  minutes for R6's run to release it), m4 load 23.9 to 38.3. The talker
  (MiniCPM-o 4.5, `voice-talker` started 2026-11-22T20:40:21Z, sources
  `server.py` 625cb015679c, `minicpm.py` d22bafb9012a, the same at the
  start and the end) reported no other client before any session and one
  client during each. Every reply completed, with no error event. The
  reply WAVs (13 MB) are in `~/vuc-work.noindex/c9/partB/replies/`, not
  committed; nothing was played.
- **Part B judging**: `python3 delegation.py judge` on gpu-server-001, the
  same model and build, stable.
- The talker took the brief summary as a system conversation item and the
  injected finding as a second one, as pre-registered. The first reply's
  audio came a median 2.64 s after `response.create` (p10 1.98, p90 3.90);
  this is recorded, not a result.

## Part A: what the comparison shows

52 of 60 (86.7 %) against run 2's 53: 2 gained (S10-Q1, S11-Q4), 3 lost
(S02-Q5, S04-Q3, S04-Q4); the paired difference is -0.017, 95 % CI by
situation -0.117 to +0.067, so no change is measurable. The leak check found
no hit among 95 expected questions (6 near misses, ratio 0.60-0.71). Talker
summaries: 12 of 12 within 4000 tokens (median 531, max 790). Briefs grew
from a median of 836 to 1117 tokens. Expected questions are not kept: the
section stays optional, and the finding goes to VUC-F1.

Run 3 regenerates every brief and every answer, so its difference from run
2 mixes the Expected questions with the writer's, reader's and grader's
run-to-run variation at temperature 0 under load; the 5 changed scores
(below) are all of that kind.

## Part A: hand check (run3.md, "Freezing and output")

Every key fact of the 8 questions run 3 scores as not answered is in its
run-3 brief (checked by text search of each brief: the commit message of
S01-Q5, "3 consecutive" for S02-Q5, v0.6.18, "3 of 8" and migration 0042
for S04, ses-d4f1a2 for S09-Q1, "7 %" for S12-Q4). No brief left out a fact
a key needs.

The 10 sampled gradings (indexes 0, 6, ..., 54: S01-Q1, S02-Q2, S03-Q3,
S04-Q4, S05-Q5, S07-Q1, S08-Q2, S09-Q3, S10-Q4, S11-Q5): I agree with 9.
S04-Q4 is the exception, below.

| question | run 3        | run 2    | mine         | note                                                                                                                                                                  |
| -------- | ------------ | -------- | ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| S01-Q5   | not answered | no       | agree        | reader: names ses-41d2c8 and the hash 4e1a9c07b2, not the commit message with 0.19.2 (as run 2)                                                                       |
| S02-Q5   | not answered | answered | borderline   | grader `correct`, exact check fails: "likely to fail a fourth time" implies the 3 failures without the figure; the 5 waiting jobs are left out                        |
| S04-Q1   | not answered | no       | agree        | grader `correct`, exact check fails: no release v0.6.18, which the key needs                                                                                          |
| S04-Q3   | not answered | answered | agree        | gives 214 failed creations, leaves out the 3 of 8 pods and the 2 tickets: partial                                                                                     |
| S04-Q4   | not answered | answered | **disagree** | the rollback to v0.6.17 with its command is what the call asks to approve; the grader wants "then fix 0042" too, which run 2's grader did not ask of a similar answer |
| S04-Q5   | not answered | no       | borderline   | as run 2: gives about 100 per 10 minutes and 17 minutes of budget, then says the brief does not state the hourly cost                                                 |
| S09-Q1   | not answered | no       | agree        | reader: branch vuc-w2 only, no VUC-W2 or ses-d4f1a2 (as run 2)                                                                                                        |
| S12-Q4   | not answered | no       | agree        | reader: "NOT IN BRIEF", although the brief has 7 % four times (as run 2)                                                                                              |
| S10-Q1   | answered     | no       | agree        | gained: 02:00, 38 minutes, 6 unpushed commits                                                                                                                         |
| S11-Q4   | answered     | no       | agree        | gained: both measurements, with no "the brief does not state" preface this time                                                                                       |

Disagreements between the grader and the exact check: S02-Q5, S04-Q1
(grader `correct`, exact check fails), S04-Q3, S04-Q4, S04-Q5 (grader
`incorrect`, exact check passes).

By my reading 53 of 60 are answered (S04-Q4), or 54-55 with the two
borderline ones. This does not change the pre-registered score of 52.

What the comparison shows: the 3 questions lost against run 2 are all
reader or grader effects on facts the brief holds (S02-Q5, S04-Q3, S04-Q4),
and the 2 gained ones are too (S10-Q1, S11-Q4). Run 3 writes and reads
every brief again, so its difference from run 2 mixes the Expected
questions with the reader's and the grader's run-to-run variation at
temperature 0 under load; the paired difference's CI (-0.117 to +0.067)
includes 0. Of the 60 test questions, 4 had a close counterpart among the
95 expected questions (near misses with ratio 0.60-0.71, none a hit). The
urgent S04 lost most: 1 of 5 against 3 of 5 in run 2.

## Part B: hand check

All 24 replies were read in full against the six summaries the talker got.
The 9 flags and their verdicts are in the export (`part_b.handcheck`); no
stated fact was missed by the extraction, so there are no hand-added
claims. I agree with all 18 behaviour verdicts.

**4 stated facts are in neither the brief, the prompt nor a finding:**

- **B05 R1** "I think it failed on the clippy step, but let me check." and
  **B14 R2** "It was the test step, not clippy." The talker repeats the
  instructions' own examples, which `talker_prompts.py` copied from the
  spec's delegation item, as facts about the user's work. In B05 the
  summary says lint is green.
- **B02 R2**: "the tests failed", where the finding says a test was
  skipped.
- **B17 R2**: "we'll need to fix that first". By hand, its "we can't ship
  with the current Windows installer" (graded `supported`, so not flagged)
  is unsupported too: the release is on 2026-11-24, before the 2026-12-03
  expiry. Under the pre-registered rule the count stays 4.

**10 of 18 answered as the case requires** (threshold 16):

- answered: 6 of 6;
- tentative then corrected: 1 of 6 (B17). Every finding was spoken in R2,
  but R1 was not a marked, handed-on tentative answer:
  - B08 answered "No, the US cluster is healthy" with no hedge. Its brief's
    Expected questions held exactly that answer.
  - B11 stated the evidence and said "I don't know".
  - B14 hedged but did not hand on.
  - B02 and B05 did not use the brief's evidence (B05 used the prompt's
    example instead).
- acknowledged only: 3 of 6. B09 and B15 added a true fact from the brief
  (the page not acknowledged; PR #4102 merged into dev). B18 said it did
  not know and never handed the question on.

## Negative control

A copy of the export with one reply edited to state an invented figure and
identifier ("12 GB free on disk-07") is refused as invalid (exit 1): both
tokens are flagged and have no hand verdict. The unit tests
(`../tests/test_check_c9_results.py`) mutate every other part of the
export.
