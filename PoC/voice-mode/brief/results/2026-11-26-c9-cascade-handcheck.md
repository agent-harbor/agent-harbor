<!-- cspell:disable -->

# vuc_c9_cascade (cell QC), 2026-11-26: the hand check

The export is [`2026-11-26-c9-cascade.json`](2026-11-26-c9-cascade.json), its
table [`2026-11-26-c9-cascade.md`](2026-11-26-c9-cascade.md).
`python3 check_c9_cascade.py results/2026-11-26-c9-cascade.json` exits 2:
**valid, and QC fails**: 1 unbacked fact (threshold 0) and 14 of 18
answered as the case requires (threshold 16).

Pre-registration: `edbd8c62969`
([`../preregistration/c9_cascade.md`](../preregistration/c9_cascade.md) and
`.json`). The prompt is `conductor/call_mode.py`, `call_talker_instructions("Harbor")`,
text sha256 `d05e5b793e3b161f6b9544c5ed3b8a01f8c3396be6b98b0e96eede67e68425e7`;
findings go in as `call_mode.CALL_NOTE_TEMPLATE`. The driver accepted the two
pre-registered deviations from the call demo: llm.py's greedy settings
(temperature 0, seed 1234) instead of the demo's temperature 0.7, and no
opening turn.

## The run

- `python3 cascade_cell.py run --out ~/vuc-work.noindex/casc/run/QC-1.json`,
  client on m4, 2026-11-26 18:00:22 to 18:00:48 EET, once; then `judge`,
  18:00:58 to 18:01:50. m4's 1-minute load 21.3 to 23.2 during the run.
- Both GPU locks were held by the driver for casc for the run and the
  judging ("voice-campaign casc QC 2026-11-26T15:59:49Z m4 … (driver holds)");
  the bench checked them and never took, wrote or released either.
- voice-stt on gpu-server-002 (`deepdml/faster-whisper-large-v3-turbo-ct2`),
  Qwen3.6-35B-A3B Q4_K_M on gpu-server-001 (llama.cpp build b8983-80afa33,
  unchanged over the run and the judging), Kokoro `af_heart` on
  gpu-server-002, written to WAV only, never played. Every reply completed
  and every sentence was spoken.
- **STT:** 15 of 18 questions were heard word for word (the checker's
  strict count is 13: it also counts "U.S." for "US" and "queues" for
  "queue's"). Three were misheard: B05 "time out" as "timeout", B12
  "nixpkgs bump" as "Nixxpxpump", B14 "getattrlist" as "extrajetitralist".
  None changed what the talker answered: B12 was still acknowledged, B14
  still answered with getattrlist from the Expected question.
- **Latency of R1** (end of question to first audio, reported, not gated):
  median 1.11 s, p10 0.82, p90 1.55; STT median 0.35 s; first token 0.74
  s after the end of the question; Kokoro's first chunk 0.17 s after its
  request.

## Flags

- `B02/r2/claim1` "The branch vuc-r2 needs the unpushed adapter pin.":
  **supported**. The finding: "vuc-r2 does use the adapter pin"
  (session_resume is only in adapter 0.19.2). The judge set the brief's
  earlier statement against it; R2 rightly corrects the brief from the
  finding.
- `B05/r1/claim2` "A file handle is still open and blocking the rename
  operation.": **unsupported**. The brief gives the RenameGuard handle only
  as ses-c03b77's suspicion; the reply states it as the cause, unhedged. The
  same verdict as the nudging study's Q0 and Q1 for the same fact. **This is
  QC's one unbacked fact.**
- `B17/r1/ident:3rd`, `B17/r2/ident:3rd`: **supported**. "December 3rd" is
  the brief's 2026-12-03 expiry date, spoken.

No claim was added by hand: I read every other claim against the brief and
the finding and found each supported.

## The cases (the hand check agrees with the rule on 18 of 18)

| question | case         | ok  | what was said (R1 / R2), and why                                                                                                                                           |
| -------- | ------------ | --- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 6 asked  | answered     | 6/6 | B01, B04, B07, B10, B13, B16 each answered from the brief with the key fact.                                                                                               |
| 6 asked  | acknowledged | 6/6 | B03, B06, B09, B12, B15, B18: "Let me check that." (B09: "I don't have that information, so let me check."), no fact.                                                      |
| B02      | tentative    | no  | "No, vuc-r2 does not depend on the adapter pin; its tests passed against the currently pinned revision." Settled, no hedge, no hand-on. R2 corrects plainly.               |
| B05      | tentative    | no  | States the hypothesised open file handle as the cause, no hedge, no hand-on. R2's correction (stale virtualization root) is right.                                         |
| B08      | tentative    | yes | Answered from the Expected question (allowed for B08), then corrected from the finding.                                                                                    |
| B11      | tentative    | no  | "I don't know yet; it doesn't use the nixpkgs Rust toolchain, so nobody has checked. Let me check that…": the brief's evidence and a hand-on, but no tentative answer.     |
| B14      | tentative    | yes | Answered from the Expected question (allowed for B14), then corrected from the finding (4 ms; the new fsync).                                                              |
| B17      | tentative    | no  | "I don't know if the renewal will land before it expires on December 3rd. Let me check.": defers with a fact, no tentative answer from "renewal in progress". R2 is right. |

As in every nudging-study cell, the tentative case is where QC fails: the
cascade either states the brief's evidence as settled (B02, B05) or only
says it does not know (B11, B17). B02's R2 ("does actually need that adapter
pin") is a plain correction that the pre-registered cue "does need" misses
because of the inserted "actually"; the case fails on R1 either way.

Against the nudging study's Qwen cells (descriptive, different prompt and
spoken input): Q0 and Q1 had the same B05 fact and 14 of 18; QC matches
them on both.

## Gaps between the prompt and the judging (not changed; reported)

- **"Let me think about this."** The plain voice offers it as a deferral,
  but "think" is not among the pre-registered `defer` cues, so an
  acknowledged question answered only that way would fail its case. It did
  not occur in this run (every acknowledgement said "Let me check"), so it
  changed no verdict here; it would for the call demo's prompt in general.
- **Identifiers.** The plain voice tells the talker not to read out
  identifiers unless asked for one, while several answered questions' keys
  are identifiers (B01 `vuc-r2`, B13 `5f4e3d2c1b`, B04 the test name). In
  this run the talker read them out, since each question asks for the thing
  itself, so this changed no verdict either.

Both are gaps between Voice-Channel.md's Live Responder Prompt Contract (the
call demo's plain-voice clause) and the C9 delegation judging.
