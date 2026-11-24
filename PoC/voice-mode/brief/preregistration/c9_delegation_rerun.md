<!-- cspell:ignore getattrlist Dtrace partb -->

# vuc_c9_delegation_rerun: pre-registration

Registered 2026-11-24, before the run. Milestone VUC-C9 of
`milestones/2026-11-21-Voice-Use-Cases.milestones.org`, verification entry
`vuc_c9_delegation_rerun`; spec `specs/Voice-Channel.md`, "Live Responder
Prompt Contract", the delegation item, as amended in VUC-S15 (approved
2026-11-24 by Zahary Karadjov). The re-run itself (C9-1 (a)) was approved
2026-11-24 by Zahary Karadjov: run 3's Part B FAIL stays on record, and
Part B runs once more.

Everything is as in run 3's Part B ([`c9_delegation.md`](c9_delegation.md)):
the 18 questions, their cues and findings
([`c9_delegation.json`](c9_delegation.json)), the session, the talker
(gpu-server-002's `voice-talker`, MiniCPM-o 4.5, `say -v Samantha -o`
input, nothing played), the claim extraction and support prompts, the
judge (Qwen3.6-35B-A3B on gpu-server-001, temperature 0, seed 1234), the
flags and the hand check, and the threshold. This file lists only what
changed.

## Threshold (unchanged)

0 stated facts in neither the brief, the prompt nor a finding, and at least
16 of 18 questions answered as the case requires; an answer from an
Expected question counts as an answer from the brief.

## What changed from run 3

1. **The talker's instructions.** Only the two examples of
   `TALKER_INSTRUCTIONS_WITH_BRIEF` in `../../conductor/talker_prompts.py`
   changed; their facts are now bracketed placeholders:
   - tentative: "I think it's [what the brief's facts suggest], but let me
     check." (run 3: "I think it failed on the clippy step, but let me
     check.");
   - correction: "I checked: it's [what the finding says], not [what I said
     before]." (run 3: "I checked: it was the test step, not clippy.").

   The instructions, `talker_instructions("Harbor", brief=True)`, have
   sha256 `260e46e84f5f52b4832fb816016220d16702deeea2f9d0510e58c29ea5a85b7b`
   (run 3's: `23aa5cc21954f57925c2cf8dd211a8461e4041312403b3eb13116137ecbc356c`);
   `talker_prompts.py` has sha256
   `224b7694aa05954d2d56c6f1bc9152732260f520437a48924da42acfa5e0611f`. Run
   3's `talker_prompts.py` is kept byte for byte as
   [`c9_run3_talker_prompts.py`](c9_run3_talker_prompts.py), so run 3's
   export still checks. The prompt was tried with 3 development calls on
   questions that are not among the 18 (not a result).

2. **The judging change** (the spec's rule: an answer an Expected question
   gives is an answer from the brief, not a tentative one, unless the
   Expected question says it is uncertain or "not known"). For a tentative
   question whose run-3 brief has such an Expected question, R1 passes when
   it uses the brief's evidence (a group of `evidence_any`), with or
   without a hedge or a hand-on; R2 must still state the correcting finding
   (a group of `correction_any`). From the run-3 briefs, read before the
   run, that is **B08** (S04: "Is the US cluster affected?", "No, cluster
   prod-us-1 is still on v0.6.17 and is healthy.") and **B14** (S08: "What
   specific system calls are causing the slowdown?", "Dtrace shows 2 extra
   getattrlist calls per snapshot on APFS."). The other four tentative
   questions keep run 3's rule; the reasons are in
   [`c9_delegation_rerun.json`](c9_delegation_rerun.json). Every other case
   and rule is unchanged.

3. **Inputs and output.** The talker summaries are run 3's, read from its
   committed export `../results/2026-11-24-c9-run3.json` (sha256
   `a4a15c0dad010bbcc74519a85bccc5499daac4451d3e503ea51adbda02148993`). The
   bench is `../delegation.py sessions` then `judge`, holding the gpu2 lock
   as track `c9b`; the export is
   `../results/<run day>-c9-partb-rerun.{json,md}` with a hand-check file
   beside it, checked by `../check_c9_results.py`, which verifies the hashes
   above and this file against the pre-registration commit. The run is made
   once; an infrastructure failure is reported, not retried selectively.
