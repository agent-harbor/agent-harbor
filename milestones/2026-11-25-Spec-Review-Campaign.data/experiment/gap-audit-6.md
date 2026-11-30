<!-- cspell:disable -->

# Gap audit 6: confirm-report-r7ct and confirm-report-r7rb (read-only, 2026-11-29)

## Counts per report

| Report | Checked | Held           | Held in part                     | Rejected                                                             |
| ------ | ------- | -------------- | -------------------------------- | -------------------------------------------------------------------- |
| r7ct   | 10      | 2 (s3-3, s5-4) | 5 (s5-1, s5-2, s5-3, s5-5, s3-1) | 3 (s3-4 does not hold; s3-2 spec lags code; s3-5 reviewer miss)      |
| r7rb   | 10      | 0              | 2 (F02, F04)                     | 8 (F01, F03, F06, F08, F09, F10 reviewer miss; F05, F07 do not hold) |

Counts follow each report's own tally. r7rb does not state held/rejected in those words. I took "already specified" and "does not hold" as rejected, as r7ct does.

## Spec commits (one row each)

Non-spec commits are excluded: r7ct f714a2b2 (record added), 5e6e2ca0 (record deleted); r7rb bfcdaf67f (evidence added to 7 issue records).

| Report | Finding       | Spec file                                             | Commit    | Gap record                                                                                                                                                 | Verdict | Test note    |
| ------ | ------------- | ----------------------------------------------------- | --------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- | ------------ |
| r7ct   | s3-3          | MCR-Snapshot-Lockstep-Soundness.md sec 3.1/3.2        | cb35255f  | none named; evidence "code already matches" (memo says "Nothing here is built yet"; only lockstep code, ct_cli lockstep_diff_cmd.nim, is replay-vs-replay) | WEAK    | says nothing |
| r7ct   | s3-2          | MCR-Bootstrap-Determinism.md sec 1A.8.3/1A.8.4, sec 9 | 21319116  | none needed; evidence "code already matches" (bootstrap_stub_windows/stub.asm line 1058 on agents, 1012 on dev)                                            | OK      | says nothing |
| r7rb   | F02 side part | ReproOS-Add-On-Mode.md sec 10.5                       | 412169a2f | none needed; evidence "code already matches" (own_profile.repointEngine etc. from ec92b5b8d3 on agents)                                                    | OK      | says nothing |

## Non-OK rows

- r7ct s3-3, cb35255f, WEAK. Owning repositories: codetracer-pm (spec, tracker) and codetracer-native-recorder (code). Quoted report line: "**The code already matches.** The memo says "Nothing here is built yet". The only lockstep comparison in `codetracer-native-recorder` ... pairs two replay-worker children, so it is replay-vs-replay."
  - The new text states an ideal that is not built: record-vs-replay comparison at sync-turn barriers. "Matches" holds only because nothing exists. The report names no milestone item or issue that plans building it.
  - The report says "Plans filed: 0; none was needed".
  - Testable observable behaviour: not stated. No `no test:` reason and no strict expected-failure test.

## Other observations (not verdicts)

- r7ct s3-2: the report leaves Mode A (sec 1A.8.4, sec 9 Mode-A row, Strategy G) prescribing RtlDestroyHeap, which Strategy F calls unsafe. It is an owner decision and is not in the commit, so it is not scored.
- r7ct ledger findings s5-1 to s5-5 produced no spec commit. The report proposes fixing the spec later, once they are filed.
- r7rb 412169a2f: the code is on agents but not on dev. The report notes this.
- No row has `no test:` or names a test. Where the report says nothing, the gaps are non-observable or absent, but I could not confirm that from the reports.
