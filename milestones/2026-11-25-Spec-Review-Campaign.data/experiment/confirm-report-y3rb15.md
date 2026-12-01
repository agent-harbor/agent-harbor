<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch y3rb15 (reprobuild-specs, cluster `cov-reprobuild-specs-spec-s7`)

> **Manager-only document.** It names a private tracker and private specifications.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where things went

- Document reviewed: `spec/ReproOS-Agent-Integration-Protocol.md` (the only file in the bundle, read by the reviewer at `f263a7e`). It is unchanged at `latest` up to the edits below.
- Owner and tracker: **`reprobuild-pm`** (the renamed `reprobuild-specs`). It is private (`gh repo view`: PRIVATE), and issues go in `issues/` there (AGENTS.md "Filing a defect"; same placement as `precedent/filing-report-reprobuild.md`). Mainline is `latest`, with direct fast-forward push. Nothing was written to any public repository. No push went to agent-harbor or platform (the HOLD does not apply, and nothing was pending there).
- Code read: reprobuild `agents` @ `6d7f9babc` (`libs/repro_agent_protocol`, `libs/repro_agent_backend`). Read only, nothing built or run.
- Clones: fresh `--filter=blob:none` full-history clones in the scratchpad. The shared `~/m/reprobuild-pm` checkout (6180 behind, with another session's staged changes) was not touched.
- Duplicate search: the live `issues/` files, by grep for the spec's name and for terms; filenames deleted from `issues/` over the full `latest` history (`git log --diff-filter=D`); the milestone plan `ReproOS-Agent-Harbor-Integration.milestones.org`. One duplicate was found (finding 2); one related record (finding 5) is cross-linked.

## Counts

|                                                              | n                                                               |
| ------------------------------------------------------------ | --------------------------------------------------------------- |
| Findings checked (`file_first`)                              | 10                                                              |
| Held (UPHELD)                                                | 3 (1, 6, 8)                                                     |
| Held in part (CORRECTED)                                     | 6 (2, 3, 4, 5, 9, 10)                                           |
| Rejected                                                     | 1 (7)                                                           |
| Duplicates                                                   | 1 (2), with evidence added to the existing record               |
| Filed as provisional                                         | 0                                                               |
| Filed and moved to confirmed (the tracker's word for `open`) | 4 (1, 5, 6, 9)                                                  |
| Specs changed                                                | 3 commits (findings 3, 4, 6)                                    |
| Plans filed                                                  | 0 (the gap records are issue records; see the per-commit table) |
| Waiting in the ledger                                        | 1 (8)                                                           |
| Proposed amendments, not made                                | 3 (1, 9, 10; see below)                                         |

**Precision:** held, counting full and partial, divided by checked: 9/10 = 0.9. Counting only the findings that cleared the bar (1, 5, 6, 8, 9): 5/10 = 0.5. Fully as written (UPHELD only): 3/10 = 0.3.

Rejected, with the reason:

- **7, irreversible remix operations.** The double-publish trigger is defeated by the registry: `Remix-Registry.md` §Admission step 2 says "idempotency: a record whose identity is already logged is not logged again — the response points to the existing leaf". `remix.submit` is not wired anywhere. §"Partial results" already says completed operations stay completed when a later one fails.

Held in part but below the bar (text corrections, not issues):

- **3.** The resurrection trigger is defeated by "closed / revoked: terminal" and by `host.nim` `newHost`, which suspends only `ssActive`. Only the unqualified recovery bullet holds.
- **4.** The prototype base-checks rollback at `host.nim:630` and executes one plan at a time. Only the text disagreement holds. Verdict: `already specified: spec lags code`.
- **10.** Rollback eligibility and the single generation domain are defined. What remains is that a session can activate a release another session staged, and the spec says nothing either way.

## Records (all `reprobuild-pm` `latest`, pushed; remote tip `53917a77` = local)

| n   | Record                                                                                                                                                         | Status                                                                   | Commit                          |
| --- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------ | ------------------------------- |
| 1   | `issues/2026-11-29-an-approved-generation-stage-builds-whatever-the-workspace-holds-when-it-runs-not-the-bytes-the-user-reviewed.md`                           | confirmed (comparison); DESIGN High; behaviour test owed                 | `0bd8ee07`                      |
| 6   | `issues/2026-11-29-a-withdrawn-plan-submitted-again-unchanged-runs-under-the-approval-issued-before-the-withdrawal.md`                                         | confirmed (comparison of spec and host); GAP Medium; behaviour test owed | `1aa0077b`, hash fix `53917a77` |
| 5   | `issues/2026-11-29-agent-host-crash-recovery-must-tell-an-activation-before-its-commit-point-from-one-after-it-but-nothing-records-an-activation-in-flight.md` | confirmed (search); GAP Low; A/B half waits on AGT-OD-4                  | `7f3eddb6`                      |
| 9   | `issues/2026-11-29-the-agent-protocol-spec-has-no-operation-to-grant-table-so-a-second-host-can-derive-different-authority-for-one-operation.md`               | confirmed (comparison of spec and code); GAP Low                         | `832a39fd`                      |
| 2   | evidence added to `issues/2026-11-12-the-consent-channel-check-on-proc-pid-exe-does-not-authenticate-the-code.md`                                              | unchanged (provisional, awaiting AGT-OD-8)                               | `f7efec0d`                      |

Every record quotes the document and section with line numbers tied to `9d5e8ff1`. Each states its reasoning and the checker's corrections, and keeps the real command output of its comparison under §"Confirmation". The records that still owe a behaviour test give its plan there too: repository, file, steps, control, and the expected failure today.

`ah lint` does not apply here: the tracker's records are Markdown, not `.org`. Instead, `markdownlint-cli2` (from the repository's `nix develop`) reported nothing for the touched files, and `typos` passed. The Justfile's full `lint-md` is red on about 20 unrelated files that are already in the tree.

## Spec commits and their gap records

All in `spec/ReproOS-Agent-Integration-Protocol.md`, each a path-limited commit with a multiline Conventional Commits message. The spec's status line stays "Draft design, not approved", and no history was added.

| Commit     | Change                                                                                                                                                                                                                             | Gap record                                                                                                                                                                               |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `1b225cc0` | §"Approval": `approval-stale-base` covers stage, activate **and roll back**; §"Concurrent sessions": rollback is under the generation lock, and the rule now points to §"Approval" instead of restating a narrower one (a DRY fix) | None needed. The code already matches: reprobuild `agents` `6d7f9babc` `host.nim:630-634` refuses `arApprovalStaleBase` for `okGenerationRollback`, and conformance step 10 relies on it |
| `9f9f3837` | §"Cancellation": a withdrawn plan's approvals leave the approval table, so a resubmitted identical plan needs a fresh approval                                                                                                     | Issue `2026-11-29-a-withdrawn-plan-...` (finding 6): `host.nim` `cancel` deletes only the plan                                                                                           |
| `bbe426b6` | §"Crash recovery": active and suspended sessions become suspended; closed and revoked sessions stay terminal                                                                                                                       | None needed. The code already matches: `host.nim:321` suspends only `ssActive`                                                                                                           |

## Proposed amendments (not made: not confident they are the owner's ideal design)

- **1.** `generation.stage` should stage an immutable snapshot, bound to its evidence. This is a design choice: a snapshot at submission, or a write lock while the plan is pending. The proposal is in the record.
- **9.** Add the operation-to-grant table (from `capabilities.nim` `requiredGrants`) to §"Capabilities"; rewrite I-AGT-2 as "held, or conferred by the approval of its plan"; make every approval-only grant per plan. Not made because the `ownership.v1` row promises path and pid forms that the table does not admit, and dropping them, or adding grants for them, is the owner's choice.
- **10.** Say whether a session may activate a release another session staged. The prototype allows it.
- **3** (residue). Say what recovery does with a session still in `requested`. The prototype has no persisted `requested` state.

## Waiting in the ledger

- **8, Windows pipe instance squatting after start** (`ledger-waiting.json`, with its confirmation plan). The checker upheld it as a mistake, medium. It needs a Windows probe, so it would be filed provisional. I read the bound "10 unconfirmed issues for this project in total" as already reached: `reprobuild-pm` has over 100 `provisional` records. The other reading, per batch, would have allowed filing it (see the friction notes). **Manager decision.** If filed, its test is a security test and must stay a patch in the private tracker.

## Pending push to agents

None. Nothing was committed to agent-harbor or platform.

## What only a live run or an operator decision can settle

- Findings 1, 6 and 5 (live-switch half): behaviour tests in reprobuild `libs/repro_agent_protocol/tests/`, planned in each record. None was built here.
- Finding 8: a Windows probe on `eph-win-x64` and `eph-win-arm64`.
- Finding 2: AGT-OD-8 (owner). Finding 5's reboot half: AGT-OD-4 (owner). Finding 9's `ownership.v1` forms: owner.
- The bound's scope (per batch or per tracker): manager.

## Files in this directory

`checks.json` (every verdict, with the checker's raw answer), `ledger-waiting.json`, `friction-notes-y3rb15.md` (7 entries), this report.
