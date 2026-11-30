<!-- cspell:disable -->

# Gap audit 8 (r10ct, r10rb, r10rbq)

Sources: confirm-report-r10ct.md (experiment dir). confirm-report-r10rb.md and r10rbq.md were absent there, so
~/spec-review-run-r10/reports/r10rb.md and r10rbq.md were read. Read-only; nothing else touched.

| Report | Finding                                     | Spec file                                                                                   | Commit   | Gap record                                                                                                                                            | Verdict | Test note                                                                                 |
| ------ | ------------------------------------------- | ------------------------------------------------------------------------------------------- | -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- | ------- | ----------------------------------------------------------------------------------------- |
| r10ct  | #9                                          | codetracer-pm MCR-OS-Simulation-Regimes.md s1A.4                                            | 7126ac97 | none needed: code already matches (recorder agents a3a863e9 routeReplayMode); missing arms planned as XMR-CM2 in MCR-Cross-Mode-Replay.milestones.org | OK      | no test: document edit; existing test_replay_mode_dispatch_xmr_cm1.nim covers it          |
| r10rb  | f2                                          | runquota Linux classification list + protocol capReached definition (exact file not stated) | d2965793 | none needed: code matches (runquota agents f31d608 memoryCapVerdict)                                                                                  | OK      | none needed: tested at t_memory_cap_linux.nim:409                                         |
| r10rb  | f5                                          | cloud-image-tm, KG-11 (exact file not stated)                                               | 9bbae6a5 | milestones/ReproOS-Cloud-Images.milestones.org M1 + M2 tasks, commit b8adf766                                                                         | WEAK    | no test: security weakness, reproos is public (exploit); plan items state the test        |
| r10rb  | f6                                          | cloud-image-tm, KG-10 owner line (exact file not stated)                                    | 58a518e1 | existing plan item: M1 deliverable 5 (d921de9c)                                                                                                       | OK      | pending test named: test_cloud_metadata_with_an_invalid_identity_signature_enrolls_no_key |
| r10rbq | F4 sub-claim                                | RunQuota-Protocol-And-Client-Libraries.md "Nested bridges"                                  | 95e18373 | none needed: code matches (runquota agents 70ffa4f parentHolds)                                                                                       | OK      | no test: document edit                                                                    |
| r10rbq | F8 (found while checking; not a finding id) | Test-Designs/RunQuota-Basic-Acquire.md "Failure Semantics"                                  | f1a9d999 | none needed: code matches (runquota_cli_support.nim acquire, OS-4)                                                                                    | OK      | no test: document edit                                                                    |

## Non-OK rows

- r10rb f5, 9bbae6a5, WEAK. Report line: "KG-11 states that the identity check runs every boot and gates nothing".
  This records a current weakness in the spec, not only the ideal design. The gap is planned in b8adf766, so the
  plan side is fine; the question is whether KG-11 wording should be ideal-only. Owning repo: reprobuild-pm (spec,
  private); implementation in reproos (public). The test note is a reason, but it defers the test to the plan items.
- No MISSING rows. Nothing was guessed; exact spec file names marked "not stated".

## Counts (held / held in part / rejected)

- r10ct: 5 / 3 / 2 (held = #1,#2,#6,#8,#10, all duplicates; part = #4,#7,#9; rejected = #3,#5)
- r10rb: 1 / 4 / 5 (held f8; part f1,f4,f5,f7; rejected f2,f3,f6,f9,f10)
- r10rbq: 6 / 2 / 2 (held F1,F2,F3,F4,F7,F8; part F5,F10; rejected F6,F9)

Other commits (issue records or milestones, not spec commits, so not rows): r10rb a759cbea 07a8b4ff 5f7fcac4
e30b614c b8adf766; r10rbq 7c4baf8f b0488f7a 3dfa68bd.
