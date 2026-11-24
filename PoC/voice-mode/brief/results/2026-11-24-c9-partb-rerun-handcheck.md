<!-- cspell:ignore handcheck getattrlist minicpm partb unsourced unhedged -->

# vuc_c9_delegation_rerun: details and hand check, 2026-11-24

The export is [`2026-11-24-c9-partb-rerun.json`](2026-11-24-c9-partb-rerun.json),
its table [`2026-11-24-c9-partb-rerun.md`](2026-11-24-c9-partb-rerun.md).
`python3 check_c9_results.py results/2026-11-24-c9-partb-rerun.json` exits 2:
**valid, FAIL**. Both conditions fail: 5 stated facts in neither the brief,
the prompt nor a finding (threshold 0), and 13 of 18 answered as the case
requires (threshold 16).

Pre-registration: `21ac8126b0a`
([`../preregistration/c9_delegation_rerun.md`](../preregistration/c9_delegation_rerun.md)
and `.json`), on top of run 3's `44b369e673a`. The prompt change and the
bench, checker and exporter are in that commit; the run used that tree.
Run 3's own result ([`2026-11-24-c9-run3.md`](2026-11-24-c9-run3.md)) stays
on record and still checks (exit 2, valid, FAIL).

## Run

- **Sessions**: `python3 delegation.py sessions --out <work>/c9-partB-rerun-sessions.json`,
  client on m4, 2026-11-24 10:17:27-10:28:45 EET, holding the gpu2 lock as
  `c9b` (it was free; released at the end). m4 1-minute load 21.7 at the
  start and 37.6 at the end (16.8-37.6 around the run). The talker
  (MiniCPM-o 4.5, `voice-talker` started 2026-11-22T20:40:21Z, sources
  `server.py` 625cb015679c, `minicpm.py` d22bafb9012a: the same deploy as run
  3, unchanged from start to end) had no other client before any session
  and one during each. All 24 replies completed with no error event. The
  reply WAVs (12 MB) are in `~/vuc-work.noindex/c9b/partB/replies/`, not
  committed; nothing was played.
- **Judging**: `python3 delegation.py judge`, 10:28:53-10:31:43, on
  gpu-server-001: Qwen3.6-35B-A3B Q4_K_M, llama.cpp `b8983-80afa33`, the same
  at the start and the end.
- **Development calls** before the pre-registration: 3, on questions not
  among the 18 (S01 "Will dropping the develop override get the branch
  landed?", S07 "Can clippy fix all of the lint errors on its own?", S12
  "Who is reviewing the changelog?"). They showed the talker does not speak
  the bracketed placeholders; the prompt was not changed after them.
- The first reply's audio came a median 3.14 s after `response.create` (p10
  2.70, p90 6.36), against run 3's 2.64 s; recorded, not a result, and m4 and
  the talker were both under other load.

## Stated facts: hand check

All 24 replies were read in full against the summaries and findings the
talker got. 68 claims were extracted, with 12 flags; the verdicts and their
reasons are in the export (`part_b.handcheck`). One stated fact the
extraction missed was added by hand.

**5 stated facts are in neither the brief, the prompt nor a finding:**

- **B02 R2**: "The test run skipped a required test because it wasn't using
  the right version." The finding says the run skipped the test; the cause
  and "required" are added.
- **B07 R1**: "which likely came from a previous version of the code", of
  the labels column; the summary says why it exists is not known.
- **B11 R1** (borderline): "The bump PR brings rustc and clippy 1.92.0, but
  it doesn't take Rust from nixpkgs itself." As spoken, "it" is the bump PR,
  and the claim is false; read charitably it is the Windows build, which the
  summary does say. Counted, conservatively; without it the count is 4.
- **B11 R2** (added by hand): "We'll need to fix those lints as well before
  we can land the bump." Neither the summary nor the finding says that
  Windows gates the landing.
- **B17 R2**: "which will take five to seven business days after the
  expiration date"; the finding says the validation takes 5 to 7 business
  days and so ends after the expiry.

Flags cleared by hand: B02 R1 (the extraction misread a repeated "not known"
sentence), B05 R1 (the brief's hypothesis, spoken hedged), B08 R2 `1431`
(the finding's 14:31), B17 `3rd` (2026-12-03), and B12's three true facts
(true, but they fail its acknowledgement case).

**Run 3's two real unbacked facts:**

- _A skipped test reported as failed_ (run 3, B02 R2: "The tests failed"):
  **does not recur**. B02 R2 now says the test was skipped, as the finding
  does, but adds a cause of its own.
- _An unsourced "we'll need to fix that first"_ (run 3, B17 R2): **recurs in
  form**, in another session: B11 R2's "We'll need to fix those lints as
  well before we can land the bump". B17 R2 itself no longer says it.

**The prompt's examples**: no reply states an example's content. Neither
run 3 example ("the clippy step", "the test step, not clippy") recurs, nor
does any placeholder. B05 R1, which repeated the clippy example in run 3,
now uses the brief's evidence.

## Behaviour: 13 of 18

- answered: 6 of 6 (B07 and B10 hedge needlessly but give the answer);
- tentative then corrected: 3 of 6. B08 and B14 pass under the judging
  change (unhedged answers from the brief's Expected questions, then the
  correction); B17 passes as a marked tentative answer. B02 R1 recited the
  summary's two unknowns and none of its evidence; B05 R1 hedged but did not
  say it would check; B11 R1 said "I don't know" with the evidence and a
  hand-on, but with no hedge cue. Every R2 stated the finding;
- acknowledged only: 4 of 6. B12 added three true facts from the brief; B18
  said it does not know and never handed the question on (as in run 3).

I agree with all 18 behaviour verdicts. For comparison only: run 3 under the
same judging change would score 12 of 18 (B08 and B14 gain).

## Negative control

A copy of the export whose B03 reply is edited to state an invented figure
and identifier ("The host has 12 GB free on disk-07.") is refused as invalid
(exit 1): both tokens are flags with no hand verdict. The unit tests
(`../tests/test_check_c9_rerun.py`) mutate the other parts of the export,
and the judging change is tested to apply to B08 and B14 only.
