<!-- cspell:disable -->

<!-- cspell:disable -->

# Report r9rb: reprobuild-specs (= reprobuild-pm), five clusters

> Manager-only. It names private paths in reprobuild-pm.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where things went

- Every cited document is in **reprobuild-pm** (private, admin push, the old `reprobuild-specs`). Its tracker is its own `issues/` (Markdown header-table format, as in `precedent/filing-report-reprobuild.md`). Mainline `latest`, direct fast-forward push, no hooks in the clone, no `--no-verify`. The clone uses `--filter=blob:none` (`is-shallow-repository` = false). Bundle commit `35b557d7` is an ancestor of `latest`. Since then only `spec/ReproOS-Add-On-Mode.md` has changed (3 commits, in §11.1 and the fingerprint).
- Product repositories were only read (all public): reproos `agents` `531916a`, reprobuild `agents` `2a738cf43`, runquota `27c21e6`, nim-shm-queue `4ef19fe`, nim-shm-lease `c0ba8f7`. Nothing was written to a public repository.
- **Bound.** reprobuild-pm already holds 212 records with Status `provisional`, 61 of them not awaiting a decision. The bound of 10 was exceeded before the batch began. As in r6rb5, a finding demonstrated by a comparison is filed `confirmed` (this tracker's word for `open`). A finding that would be provisional goes to `ledger-waiting.json`.

## Pending push to reprobuild agents

None. The fleet-wide hold (00:11–00:56 m4 time) did not affect this batch: nothing was committed for any reprobuild branch.

## Counts

|                                                                    | n                                                                                                                                                                                                                                 |
| ------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Checked (two independent checkers, own worktrees, 5 findings each) | 10                                                                                                                                                                                                                                |
| Held                                                               | 3: F03, F06, F07                                                                                                                                                                                                                  |
| Held in part                                                       | 3: F01 (contradiction only, below the bar), F04 (stale premise corrected), F09 (the "claims to establish the tier" part does not hold)                                                                                            |
| Rejected                                                           | 4, all `already specified: reviewer miss`: F02 (OD-12), F05 (G19), F08 (Shm-Queue §1a), F10 (Structures, three places). None `does not hold` outright; none `spec lags code` (F04's KG-11 bullet lags code, but F04 held in part) |
| Duplicates of existing records                                     | 4: F07 and F09 (dated evidence added), F02 and F08 (reviewer misses, nothing new, records not touched)                                                                                                                            |
| Filed as provisional                                               | 0 (bound)                                                                                                                                                                                                                         |
| Moved to open (`confirmed`)                                        | 1: F06, demonstrated by a comparison before filing                                                                                                                                                                                |
| Specs changed                                                      | 1 commit (F01)                                                                                                                                                                                                                    |
| Plans filed                                                        | 0 milestone files. The F06 record is the plan for its gap                                                                                                                                                                         |
| Waiting in the ledger                                              | 2: F03, F04 (`ledger-waiting.json`, full draft records)                                                                                                                                                                           |
| **Precision**                                                      | held / checked = 3/10 = **0.30**. (Held + held in part) / checked = 6/10 = 0.60. New and above the bar: 3/10 (F03, F04, F06)                                                                                                      |

## Per finding (verdicts, quotes and raw checker answers in `checks.json`)

| F                                                                     | Review   | Verdict                                                                                                                                                                                                                                                                                                                                                                    | Outcome                                      | Commit     |
| --------------------------------------------------------------------- | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------- | ---------- |
| F01 Cloud image: first-boot responder chooses the admin key           | CRITICAL | holds in part. §3 row 4 "cannot enroll a key" contradicts §5 A2 ("It **can** pick the identity and keys at the _first_ enrollment") and KG-10. The attack itself is already stated (A2, "inherent") and recorded (KG-10, owner M1). Low, below the bar                                                                                                                     | spec corrected directly, not filed           | `a8f8da16` |
| F02 Remix: multi-store atomic commit undefined                        | CRITICAL | already specified: reviewer miss. OD-12 lists the same points and is Undecided, and M6 waits on it. Duplicate of `2026-11-29-remix-activation-relies-on-a-reproos-store-substrate-…`                                                                                                                                                                                       | not filed                                    | —          |
| F03 Add-on: an emptied validator dir is restored from the old archive | CRITICAL | holds (DESIGN, Medium). §11.1: an unidentified directory "is restored again if empty"; the archive survives retire; only the doppelganger window guards it                                                                                                                                                                                                                 | held (bound)                                 | —          |
| F04 Cloud image: an enrolled snapshot transfers admin access          | CRITICAL | holds in part (DIVERGENCE, Medium). The converter does not refuse enrolled disks. `sshd.service` `Requires=` only `reproos-first-boot-enroll`, which its condition skips, so the clone serves the old host keys and authorized keys. Not as claimed: the identity check is not skipped. Since reproos `c97fc16` it runs every boot and fails, but nothing gates sshd on it | held (bound); KG-11 amendment proposed       | —          |
| F05 Remix registrar decodes hostile input in the Interior             | CRITICAL | already specified: reviewer miss. T3 says it is Residual; G19 has the same design and test; TM-6 refuses Edge exposure                                                                                                                                                                                                                                                     | not filed                                    | —          |
| F06 Add-on: a signed profile writes a root cron job                   | CRITICAL | holds (CONTRADICTION, Medium)                                                                                                                                                                                                                                                                                                                                              | **filed confirmed**, awaiting owner decision | `5d5cfdd5` |
| F07 Named locks outside the publication contract                      | HIGH     | holds (GAP, Medium). Duplicate (fourth re-finding)                                                                                                                                                                                                                                                                                                                         | dated entry added                            | `a574fa7e` |
| F08 Ring wedge on reserve-without-publish                             | HIGH     | already specified: reviewer miss (as in y4rb9 #3). Duplicate of the 2026-11-16 record                                                                                                                                                                                                                                                                                      | not filed                                    | —          |
| F09 Public tier relies on pusher labels                               | HIGH     | holds in part (DESIGN, Medium). Duplicate (fourth re-finding); code line unchanged at `:74514`                                                                                                                                                                                                                                                                             | dated entry added                            | `a574fa7e` |
| F10 Release CAS outside the epoch fence                               | HIGH     | already specified: reviewer miss (as in y4rb9 #8); the scenario's race is re-validated in `arbiter.nim`                                                                                                                                                                                                                                                                    | not filed                                    | —          |

## Records (reprobuild-pm `latest`; remote tip `a8f8da16`, checked with `git ls-remote`)

| Commit     | Path                                                                                                                                                                                                             | Status                                                     |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------- |
| `5d5cfdd5` | `issues/2026-11-30-signed-canonical-text-can-widen-the-managed-etc-prefixes-to-etc-cron-d-so-an-agent-tick-changes-a-root-command-outside-any-waived-unit.md`                                                    | confirmed, awaiting owner decision (CONTRADICTION, Medium) |
| `a574fa7e` | dated entries in `issues/2026-11-12-workspace-lock-names-two-different-artifacts-and-named-locks-are-invisible-to-hooks-ci-and.md` and `issues/2026-11-16-the-server-side-private-ref-check-is-self-attested.md` | unchanged                                                  |
| `a8f8da16` | `spec/ReproOS-Cloud-Image-Threat-Model.md` §3 row 4                                                                                                                                                              | spec change                                                |

## Stage D

F06 → `confirmed`. A script over the spec and reprobuild `agents` exits 1. Its five checks: the §9.1 widening sentence, the §9.1 "root command … only in a unit … waived" sentence, no `/etc/cron.d` in §4.4, no cron in `managedPrefixError`, and the widening refusal applied only `if compiled:`. The script and its output are in the record's Confirmation. It passes under any of the three answers listed in the record.

F01's contradiction was demonstrated by `git grep -n -e "but cannot enroll a key" -e "can\*\* pick the identity and keys" a574fa7e -- spec/ReproOS-Cloud-Image-Threat-Model.md`, which printed lines 104 and 180 before the fix.

F03 and F04 need running software (a conversion VM, a booted snapshot). Their confirmation plans are in `ledger-waiting.json`.

## Stage E: spec commits and their gap records

| Commit                                                         | Change                                                                                                                                                 | Gap record                                                                                                                                                                                                                                            |
| -------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `a8f8da16` `spec/ReproOS-Cloud-Image-Threat-Model.md` §3 row 4 | "cannot enroll a key" → withheld or garbled metadata "cannot make the instance boot unkeyed", and the key-choice case points to A2 and KG-10 (asset 3) | None needed. The text now matches the code (reproos `531916a` `tools/reproos-cloud-metadata.py`, unauthenticated `collect_*`, as KG-10 says). The authentication work is KG-10, "Owner: M1 (adapter). Not yet a listed M1 task". See proposal 3 below |

There was no spec edit for F06: which statement governs is the owner's decision. DRY check for F06: the widening rule is stated once in the spec (§9.1) and mirrored in the code's docstring, so there is no duplication to fold. Its "root command" sentence restates decision 39's premise, which the 2026-11-15 amendment narrowed. Whichever answer is chosen, the fix should state the rule once in §9.1 and have §13 decision 39 point to it.

There was no failing test for F06. `no test: security weakness in public reprobuild; the guide keeps such a test out of a public repository` (friction note). The attack-shaped VM test is planned in the record.

F01 needs no test because the fix is a document edit.

## Proposed amendments (not made)

1. **F04, KG-11 first bullet.** It should say that `reproos-cloud-enrollment` runs every boot (reproos `c97fc16`) and fails on a changed instance, and that sshd does not depend on it. I did not make it: the model is reconciled against `reproos@d294d58` (§1.3), and its line citations would need re-reconciling. That is a threat-model revision, not a one-line edit.
2. **F04, §14 F4.** Add "and the source instance's authorized key is refused on the clone" to the falsifier. This belongs with the F04 record once it is filed.
3. **KG-10 planning.** `milestones/ReproOS-Cloud-Images.milestones.org` M1 has no task for verifying signed instance-identity material (EC2 identity document, Azure attested data, GCE identity token). KG-10 says so itself. A milestone item would be the plan for F01's underlying gap. Designing it is the owner's call.

## Only a live run or an operator decision can settle

- F06: the owner's answer (signer is root, operator-only widening, or a refused-directory list). After that, the attack-shaped VM test.
- F03: the conversion VM test (an intact old archive after post-restore signing, past the doppelganger window).
- F04: a booted enrolled snapshot under a new instance ID (sshd active? key A accepted?).
- F07, F09: the owner decisions already listed in those records. Four reviews have now re-found each one.

## Process notes

- Two checkers: c1 used 44 tool calls and about 137k tokens; c2 used 23 tool calls and about 90k tokens. Each got five claims in one prompt.
- Four of ten findings re-found records or verdicts from earlier batches (y4rb9, r4rb5, r6rb1, r3rb). Friction notes: `friction-notes-r9rb.md` (6 entries).
- Lint: `markdownlint-cli2` and `lychee` are not installed, so no lint ran. Relative links were checked by hand.

## Cleanup

Checker worktrees and clones remain under the session scratchpad (`/tmp/claude-1004/-home-zahary-spec-review-filing-r9rb/8c39ecde-c90c-4158-870b-23effae3c573/scratchpad/`); nothing in them is unpushed. Written in this directory: `checks.json`, `ledger.md`, `ledger-waiting.json`, `friction-notes-r9rb.md`, `report.md`.
