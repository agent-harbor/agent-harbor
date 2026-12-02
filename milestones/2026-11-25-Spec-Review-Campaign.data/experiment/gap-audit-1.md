<!-- cspell:disable -->

# Gap-record audit of spec commits (spec-review campaign, confirm reports)

Audited: 31 confirm-report-\*.md. 19 reports changed specs (31 spec commits); 12 changed none
(ah-b1, ah-b3, ahp-b3, ct-b2, io-b1, nmx-b1, rb-b1, rb-b3, rb-b8, rbc-b1, rbq-b1, rbx-b1).
The hostfiles checks.json files carry record commits only, no spec commits, so they added no rows.
Gap-record commits are as the reports state them; nothing was verified against git.

Result: 29 OK, 2 WEAK, 0 MISSING.

## WEAK rows first (a fleet session should add the record)

### 1. rbx-b5, finding 3, commit cdf5c5a5, spec/ReproOS-Config-Architecture §6.2 item 3 (repo: reprobuild-pm, private, branch latest, issues/)

- Spec now says disko is realised by `repro disk apply` once at install time, and `repro infra apply` never partitions or formats.
- Named record: `issues/2026-11-29-the-installer-prd-promises-a-filesystem-change-by-re-applying-system-nim-and-no-specified-operation-can-make-it.md`
  (commit 9661f855; spec and record changed together in cdf5c5a5), status "confirmed, owner question".
- Why WEAK: the record covers the PRD's principle 5 promise. The report does not say whether code already matches the new §6.2 text. It does not say a gap was filed for the spec change.
- Quote: `| 3 | ... | 9661f855; spec + record cdf5c5a5 | confirmed, owner question |` and "Gap records filed | 1 issue (finding 8's implementation gap). No milestones plan".
- Needed: state in the record, or in a milestone item, either "code already conforms" or the obligation to change `repro infra apply` or `repro disk apply`. Not stated in the report.

### 2. mdg-b2, finding F09, commit c9fb7a5, policies/ci-workflow-standards.md "Full Log Preservation" (spec repo: metacraft-dev-guidelines; the gap is in consumer repos, tracker metacraft-pm issues/)

- Spec now requires `shell: bash` (pipefail) for any step that pipes into `tee`.
- Report says "Records then closed (spec fixed, no gap left) | 3 (F01, F07, F09)" (record closed in 4eca4d7).
- Why WEAK: the same report shows a non-conforming consumer. Quote: "unprotected test steps only in `nim-stackable-hooks` `stable` (`74ee521`); its mainline `dev` (`d715806`) already sets `shell: bash`". Its open question reads "Whether `nim-stackable-hooks` `stable` is due a promotion from `dev`." Also "workflows on branches other than the default were not searched". No gap record or milestone item covers this.
- Needed: owner repo is `metacraft-labs/nim-stackable-hooks` (stable needs the `dev` promotion), plus a note in metacraft-pm issues/ that the non-default-branch search is incomplete.

## Full table (one row per spec commit)

| Report | Finding       | Spec file                                                                     | Spec commit | Gap record or evidence                                                                                                                                     | Verdict      |
| ------ | ------------- | ----------------------------------------------------------------------------- | ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------ |
| ah-b2  | #2 Glossary   | agent-harbor specs/Glossary.md                                                | a64344747   | Report: "the code already agreed" (no-gap); record 4f2e8b139 deleted in the same commit                                                                    | OK           |
| ah-b2  | #9 Google 401 | agent-harbor specs/Remote-LLM-Proxy-Google-Logins.md, ...Account-Selection.md | 00dd98f8e   | issues/2026-11-29-a-google-login-401-...-never-retry-it.org (fd62feafa), restated as divergence in 79a928ab0                                               | OK           |
| ah-b4  | F01           | agent-harbor specs/Scheduled-Tasks.md                                         | 77ac19dc9   | "F01's code already conforms (`Runner::dispatch_claimed_run`), so there was no gap to plan"                                                                | OK           |
| ahp-b1 | ADM-5         | platform Enterprise-Admin-Console runbook A5                                  | f2665ad     | milestone plan: test added to EAC-1 (5e62359)                                                                                                              | OK           |
| ahp-b1 | BIL-4         | Platform-Commercial.md section 6                                              | af7a21e     | milestone plan: commercial plan deliverable (71f0537)                                                                                                      | OK           |
| ahp-b1 | BIL-1         | Platform-Commercial.md section 6                                              | 3b43901     | new provisional gap record (9c1fe4b)                                                                                                                       | OK           |
| ahp-b2 | #9            | platform Marketing/Product-One-Pagers.md, .Closed.md, Website-IA.md           | 224da9c     | "Gap filed: none. Nothing is built or published from these pages"                                                                                          | OK           |
| ahp-b4 | F01           | platform Review-Methodology.md, Platform-Architecture-Map.md                  | a57c071     | record issues/2026-11-29-the-seam-bundle-is-built-only-from-reported-externals-....md; "gap recorded 686fcf0"                                              | OK           |
| ahp-b4 | F03           | platform Platform-Architecture-Map.md section 5                               | 68efb7c     | "gap recorded 686fcf0"; "Remaining gap: none in code"                                                                                                      | OK           |
| mdg-b1 | F2            | metacraft-dev-guidelines policies/branching-policy.md                         | cff5b37     | dated entry appended to metacraft-pm issues/2026-10-01-merge-only-promotions-lack-a-final-branch-synchronization-path.md (6108989)                         | OK           |
| ct-b1  | S1            | codetracer-pm Seek-Based-CTFS-Reader.md 5.6.2-5.6.3                           | f943fed8    | milestone: CTFS-Keyed-Families CKF-6a gains FollowFileSource::is_finalized (d99a52f1)                                                                      | OK           |
| ct-b1  | S2            | same, 5.6.2, 5.6.3, 5.6.6                                                     | 09befce6    | "CKF-6a already plans the S2 implementation (FollowFileSource rescan and attach)"                                                                          | OK           |
| mc-b1  | F0            | metacraft shared-database spec, new 7.4                                       | f80a608     | "F0 needs no implementation work: schema.sql already enforces it"                                                                                          | OK           |
| mdg-b2 | F01           | metacraft-dev-guidelines cross-repo-builds.md 3                               | 6fe47b9     | milestone: CI-Test-Coverage.milestones.org (named in the counts table)                                                                                     | OK           |
| mdg-b2 | F07           | ci-shared-dev-env.md 1                                                        | 3f9b8db     | "The implementation was already right, so only the policy was wrong"                                                                                       | OK           |
| mdg-b2 | F09           | ci-workflow-standards.md                                                      | c9fb7a5     | "no gap left", yet a non-conforming repo is named                                                                                                          | WEAK (above) |
| mc-b2  | api4          | metacraft-api-gateway.md                                                      | d9d131c     | record ...refusal-for-an-organisation-the-principal-is-not-a-member-of.md (88dbd6e), "implementation remains"; test planned in API-M4r                     | OK           |
| mc-b2  | pp5           | partner-program-resellers.md                                                  | bdde35c     | record ...reseller-dunning-is-worded-reseller-wide... (3c072b8), "billing and BOA-M14b remain"                                                             | OK           |
| rb-b2  | F4            | reprobuild-pm spec/CLI/watch.md, why.md, README.md                            | 6b09ff91    | rewritten record ...repro-watch-takes-its-watched-set-from-cache-evidence-that-measure-none-turns-off.md, provisional code half                            | OK           |
| rb-b2  | F7            | spec/store/copy.md                                                            | 0fde66bc    | existing record 2026-11-12-repro-store-copy-misses-references-embedded-in-binaries-... (evidence 9247137a)                                                 | OK           |
| rb-b4  | 4             | spec/Home-Profile-Resource-Lifecycle.md                                       | 294c2d1d    | "No gap issue or plan was filed, because the code already does what the corrected text says"                                                               | OK           |
| rb-b5  | P5            | spec/Project-Composition-And-Edge-References.md                               | ee045158    | P5 record ...build-reference-to-a-project-outside-uses..., gap section 24cd512a                                                                            | OK           |
| nsg-b1 | F9            | spec/RunQuota-Shared-Memory-Structures.md                                     | b30b9d81    | F9 record ...sm-4-promises-a-bounded-wait-... (403dc918, b0458ed0)                                                                                         | OK           |
| rb-b6  | #7            | store write protocol spec                                                     | 67dfea61    | "no issue filed"; code is on agents only, promotion to dev routine                                                                                         | OK           |
| rb-b6  | #8            | workspace-lock gate test design                                               | 1960e70a    | gap issue d151e664 (mainline-sync... workspace-lock-dependencies)                                                                                          | OK           |
| rb-b6  | #2            | dotfiles-replacement test design                                              | af7e8b63    | record 95bef998, open via 3244c87a (implemented gate has the same gap)                                                                                     | OK           |
| rb-b7  | ws4           | spec/CLI/sync.md                                                              | a5e7ebfe    | gap issue ...mainline-sync-ignores-a-failed-abort-... (a0402d3c)                                                                                           | OK           |
| rbx-b5 | 3             | Config-Architecture 6.2 item 3                                                | cdf5c5a5    | see above                                                                                                                                                  | WEAK         |
| rbx-b5 | 8             | disko spec, new 5.4                                                           | ba24dbfd    | issues/2026-11-29-the-installed-initramfs-is-the-live-medium-s-not-one-built-from-...md                                                                    | OK           |
| ros-b1 | F6            | spec/ReproOS-Installer-PRD.md 7.2, 7.3                                        | 83545b24    | record ...installer-wipes-the-disk-named-by-a-kernel-device-name... re-pointed (5d6290e3)                                                                  | OK           |
| rbx-b2 | S4+P1         | spec/Elevation-And-Privileged-Operations.md, Windows-System-Resources.md      | e2cdd346    | issues/2026-11-29-infra-apply-runs-every-action-edge-before-the-live-state-resources-it-depends-on.md (f00fc860, 6e281a9d): "The gap ... is the R1 record" | OK           |

"Not stated" applies to the code-conformance question in row cdf5c5a5 only.

Notes for the owner of the process: several OK rows rest on a report's own statement ("code already conforms")
that was not re-verified. Reports usually give a reason or a code symbol.
