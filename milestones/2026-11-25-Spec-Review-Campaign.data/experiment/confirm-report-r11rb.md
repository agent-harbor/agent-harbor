<!-- cspell:disable -->

<!-- cspell:disable -->

# Batch r11rb report (reprobuild-specs, cluster cov-reprobuild-specs-spec-s1)

> Manager-only. It names private paths in `reprobuild-pm`.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where the records go

- `reprobuild-specs` is `reprobuild-pm`, renamed on 2026-10-02 (`~/m/repos/reprobuild-pm.toml`, `previously`). It is private, its mainline is `latest`, it takes a direct push, and the account has ADMIN. This follows `precedent/filing-report-reprobuild.md`.
- The fresh clone (`--filter=blob:none`) has 11 365 commits and is not shallow.
- The cluster was read at `fe9a1e70`. The checks ran at `latest` `0df0081c`. Only `RunQuota-Memory-Caps.md` and `ReproOS-Cloud-Image-Threat-Model.md` changed between the two commits.
- The product code was checked at reproos `agents` `531916a`.
- `candidates.json` has 9 `file_first` findings and 0 deferred.

## Counts

|                            |                                             |
| -------------------------- | ------------------------------------------- |
| Checked                    | 9                                           |
| Held                       | 1 (F9)                                      |
| Held in part               | 1 (F8)                                      |
| Rejected                   | 7 (F1–F7)                                   |
| Duplicates                 | 1 (F9)                                      |
| Filed as provisional       | 0                                           |
| Moved to open/confirmed    | 0                                           |
| Specs changed              | 2 commits, 1 document                       |
| Plans filed                | 0                                           |
| Waiting in the ledger      | 0                                           |
| Precision (held ÷ checked) | 1/9 = 0.11; 2/9 = 0.22 counting the partial |

Even F9, the one finding that holds, was already recorded by an earlier batch (r6rb5) of the same cluster. No new defect came out of this batch.

## Verdicts (details in `checks.json`)

- **F1 memory caps exceed the budget: does not hold.** RunQuota-Memory-Caps.md § The cap says "**The cap is independent of admission.**" The cap is a per-task regression guard, set by operator decisions Q1 and Q3. Nothing promises that the caps sum to at most B.
- **F2 metadata chooses the first identity: does not hold, already planned.** KG-10 names it, and its owner is M1 deliverable 5 in `ReproOS-Cloud-Images.milestones.org`. That deliverable also decides that providers which sign nothing are an accepted residual.
- **F3 virtio-blk same-slot clone: does not hold, recorded operator decision.** The Anywhere milestones record operator answer Q4 (2026-11-19) and checkpoint 5's "Accepted gap". The quote the finding attributes to the spec is in the milestones, not the spec.
- **F4 snapshot duplicates identity: does not hold, already planned.** The M1 item "Fail closed on an instance-identity mismatch" and the M2 item "Refuse an enrolled source disk" are planned, with tests. The finding's mechanism ("both units skipped") is wrong, but T-01 said the same thing. That is spec lagging code, and it is fixed below.
- **F5 `gc --prune=now` bypass: does not hold, already specified (reviewer miss).** SPI-AREQ-2 refetches through the pool, the §4.1 detector repairs, and §3.1 tells an operator who runs gc directly to run Reprobuild maintenance afterwards.
- **F6 per-user daemons on multi-user hosts: does not hold, already specified (reviewer miss).** The operator decided this on 2026-11-05, and the spec says such a host "has no single authority over its budget".
- **F7 Nix modules activate configurations the daemon rejects: already fixed and specified (reviewer miss).** The spec states the per-dimension rule. The fix is runquota `3ae4906e`, and the record was deleted as fixed in `e1b10db0`. The reviewer read the spec's "_Amended 2026-11-30_" history note as the current design.
- **F8 metadata size limit contradicts itself: holds in part, already specified (spec lags code).**
  - The contradiction is real: §4.3 says 1 MiB, while T-03 and KG-7 say "no size limit".
  - The missing protection is not: `http()` reads `MAX_DOCUMENT_BYTES + 1` (since reproos `c97fc16`), every collector goes through `http()`, and test case 7 passes (the checker ran it).
- **F9 ROAM-AREQ6 credit contract: holds, duplicate.** The existing record is `issues/2026-11-29-roam-areq6-lets-attested-agentharboros-work-mint-subscription-credits-but-no-planned-change-acceptance-test-or-milestone-defines-it.md` (status `confirmed`). Its evidence was added in `43a5f29c`.

Both checkers ran independently. Each had its own clone and only the finding text.

## Commits (reprobuild-pm `latest`, pushed by fast-forward; tip `43a5f29c`; no hooks ran and nothing was bypassed)

| Commit     | What                                                                                                                              | Gap record                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| ---------- | --------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `83f8e02e` | `spec/ReproOS-Cloud-Image-Threat-Model.md`: T-03 states the 1 MiB body bound, and the KG-7 "no size bound" bullet is removed (F8) | None needed: the code already matches (reproos `agents` `531916a`, `reproos-cloud-metadata.py:73,382-384`; `tests/test_cloud_metadata.py` case 7 asserts `oversized-document`). No test: the change is a document edit, and the behaviour is already tested.                                                                                                                                                                                               |
| `403c26fe` | Same document: T-01 now agrees with KG-11. The identity pin runs on every boot, and its failure gates nothing else (F4)           | None needed for the T-01 text: the code matches (`stage-de-rootfs.sh:2216-2236`, no `ConditionPathExists` on `reproos-cloud-enrollment.service`; `normalize()` raises `instance-identity-changed` before any key is written). The remaining gap (sshd not gated) is already planned in `milestones/ReproOS-Cloud-Images.milestones.org` M1 "Fail closed on an instance-identity mismatch" and M2 "Refuse an enrolled source disk". No test: document edit. |
| `43a5f29c` | Evidence added to the existing ROAM-AREQ6 record (F9 duplicate)                                                                   | That record is itself the plan for the gap.                                                                                                                                                                                                                                                                                                                                                                                                                |

The threat model's status remains "Draft design" and was not changed.

## Proposed amendments (not made)

1. `spec/RunQuota-Host-Configuration.md` § Writing it: remove the "_Amended 2026-11-30 ...:_ the modules skipped both comparisons ..." history. It caused F7, and Spec-Driven-Development rule 2 forbids history in a spec. I left it alone because F7 is not a confirmed finding.
2. `spec/ReproOS-Cloud-Image-Threat-Model.md`: line references are pinned to several reproos commits (`d294d58`, `c93f91b`, `531916a`), and the header still says it "describes `reproos@d294d58`". F8 came out of exactly that drift. The owner should decide whether to re-pin the whole document to one commit.
3. `spec/ReproOS-Anywhere-Preflight.md`: the virtio-blk "Accepted gap" (Q4) is recorded only in the milestones. A one-line residual in the spec would stop the next review from filing F3 again. This is a judgement call, and the guide prefers short specs, so I did not make it.

## What only a live run or the operator can settle

- **F2:** whether Hetzner, DigitalOcean, OCI and Azure filter L2 and link-local spoofing (threat model A3, "not established here"; falsifier F3).
- **F1, F3, F6:** each rejection rests on a recorded operator decision. Only the operator could reopen any of them.
- **The ten-issue bound:** about 210 records in `reprobuild-pm/issues/` are already provisional, so the bound was already exceeded. How the bound is counted is the manager's decision (see the friction notes).

## Cleanup

The working clones are under `~/spec-review-filing/r11rb/work/` (`pm`, `c1/pm`, `c2/pm`, `reproos`, plus any clones the checkers made). Nothing is left unpushed. They can be deleted when the manager is done.
