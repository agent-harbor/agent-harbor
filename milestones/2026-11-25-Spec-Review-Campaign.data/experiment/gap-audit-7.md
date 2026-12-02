<!-- cspell:disable -->

# Gap audit 7: confirm reports r9ct, r9ct4, r9mdg, r9rbq, r9mc, r9rb

Source: milestones/2026-11-25-Spec-Review-Campaign.data/experiment/confirm-report-<slug>.md in agent-harbor-wt-spec-review. Read-only audit. Only commits the reports label as spec changes are rows. Issue-record commits are not spec commits.

## Spec commits

| report | finding | spec file                                                         | commit   | gap record                                                                                                                                                                                                                | verdict | test note                                                                                              |
| ------ | ------- | ----------------------------------------------------------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- | ------------------------------------------------------------------------------------------------------ |
| r9ct   | F4      | codetracer-pm spec/.../Seek-Based-CTFS-Reader.md                  | 80bc6de4 | Code already matches (codetracer db-backend reads values.dat). Remaining doc work (chunk size 1024) is in the existing issue 2026-11-29-the-seek-based-reader-design-restates-the-record-layouts-...md, addendum 93ab2577 | OK      | `no test`: each fix is a document edit                                                                 |
| r9ct   | F6      | codetracer-pm MCR-Linux-Instruction0.md                           | 16fd3466 | None needed: code matches on codetracer-native-recorder agents (66eb59c8a, 5b06d52a5, 67ca248be), with gates test_scan_unproven_syscalls_decided_linux and test_li0_5_declared_data_in_gaps_linux. Not yet on dev         | OK      | names tests (gates exist)                                                                              |
| r9ct   | F8      | codetracer-pm MCR-Replay-Result-Feeding.md                        | 2c00ccf8 | Existing plan milestones/MCR-Cross-Mode-Replay.milestones.org XMR-CM2 and XMR-CM4 (planned)                                                                                                                               | OK      | `no test`: contradiction between specs, document edit                                                  |
| r9mc   | G4 (F4) | metacraft-pm privacy.md, Erasure Journal gate 3                   | 21a8e1a  | None needed: bo_privacy.replay_journal_entry (db/schema.sql line 10831) already implements step 10. Open design gap is the G4 record 72b69c4                                                                              | OK      | `no test`: upstream_erasure_actions does not exist, nothing to pin. Record carries a test plan         |
| r9mc   | G7 (F7) | metacraft-pm handoff-manifest.md REQ-SEARCH-D22                   | 22b9932  | G7 record issues/2026-11-30-back-office-the-separate-search-projection-instance-...md (a98f91b, open)                                                                                                                     | OK      | `no test`: fix is a plan entry and a document correction; the instance needs deployment infrastructure |
| r9rb   | F01     | reprobuild-pm ReproOS-Cloud-Image-Threat-Model.md section 3 row 4 | a8f8da16 | "None needed" (text now matches code). The underlying gap is only KG-10 inside the spec                                                                                                                                   | WEAK    | `no test`: document edit                                                                               |

r9ct4, r9mdg and r9rbq made no spec commits (r9ct4: "Specs changed 0"; r9mdg: "no spec edits"; r9rbq: "Specs changed: none"), so they have no rows.

## Non-OK rows

- r9rb a8f8da16, WEAK.
  - Quoted report lines:
    - "None needed. The text now matches the code ... The authentication work is KG-10, 'Owner: M1 (adapter). Not yet a listed M1 task'."
    - Proposal 3: "milestones/ReproOS-Cloud-Images.milestones.org M1 has no task for verifying signed instance-identity material ... A milestone item would be the plan for F01's underlying gap."
  - The obligation to change the code (authenticate instance metadata) lives only inline in the spec (KG-10), not in an issue record or milestone item.
  - Owning repository: reprobuild-pm (the milestone file). The code is in reproos (tools/reproos-cloud-metadata.py).

No MISSING rows.

## Verdict counts per report

| report | checked | held              | held in part                | rejected                              | reviewer miss                   | spec lags code                                          |
| ------ | ------- | ----------------- | --------------------------- | ------------------------------------- | ------------------------------- | ------------------------------------------------------- |
| r9ct   | 10      | 3 (F1, F3, F7)    | 6 (F2, F4, F5, F8, F9, F10) | 0 whole findings                      | 0                               | 1 (F6)                                                  |
| r9ct4  | 9       | 0                 | 3 (#2, #3, #7)              | 6 (#1 does not hold, 5 reviewer miss) | 5 (#4, #5, #6, #8, #9)          | 0                                                       |
| r9mdg  | 10      | 2 (1, 8)          | 7 (2, 3, 5, 6, 7, 9, 10)    | 1 (4)                                 | 0                               | 0                                                       |
| r9rbq  | 10      | 0                 | 9                           | 1 (F9)                                | 0                               | 0                                                       |
| r9mc   | 10      | 0                 | 3 (F3, F4, F7)              | 7                                     | 7 (F1, F2, F5, F6, F8, F9, F10) | 0                                                       |
| r9rb   | 10      | 3 (F03, F06, F07) | 3 (F01, F04, F09)           | 4                                     | 4 (F02, F05, F08, F10)          | 0 (F04 KG-11 bullet lags code, but F04 is held in part) |

Totals: "already specified: reviewer miss" 16. "already specified: spec lags code" 1 (r9ct F6).

r9ct has no rejected finding. Its F6 is "already specified" and is counted separately from held and held in part.

## Notes

- Not stated: no report gives a commit sha for the "Moved to open" records of r9mdg F5 other than d12fb7c. r9rb F06 is 5d5cfdd5 and r9mc G4 is 72b69c4.
- Not stated: whether r9ct F3's strict expected-failure test exists. The report says "no test", with the reason that it needs a cpuid_fault host.
- r9ct4 states `no test: needs Windows stage0 record/replay, not on this host`.
