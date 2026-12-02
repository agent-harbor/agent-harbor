<!-- cspell:disable -->

<!-- cspell:disable -->

# r9mc filing report (metacraft-specs → metacraft-pm)

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Preflight (Stage A)

- **Owner and tracker.** All cited documents (`infrastructure/back-office/{integration,privacy,reliability}.md`) are in `metacraft-specs`, now renamed `metacraft-pm`, as in `precedent/filing-report-metacraft.md`. The tracker is `metacraft-pm/issues/`, in the tracker's own Markdown record shape. `gh repo view` reports PRIVATE and ADMIN. The mainline is `latest`, landed by direct fast-forward push. The clone has no managed hooks. Private specs were filed only here.
- **Clone.** `work/mpm`, `--filter=blob:none`, 2077 commits, not shallow. The bundle commit was `3c17cb2` and `latest` was `7a6884f` at the start. The diff over the cited sections was empty: the six intervening commits touched other rows of integration.md, the register and privacy.md's erasure-completion step.
- **Duplicate search.** I searched the 434 open records with grep over 24 terms (checkpoint, signature, freshness, dispatch journal, recovery envelope, partner_erasures, record_keys, vault restore, restore drill, erasure journal, replay, search projection, bo_search, promotion, standby, acknowledged, assignStaffRole, disableStaffUser, offboard, pending_cycle, producer epoch, outbox, BOA-M3, fan-out/upstream). I also searched the deletion ledger (`git log --diff-filter=D --name-only -- issues/`, 112 records) by name. F3 is a duplicate. Related records, which are not duplicates, are cited in the new records. Plans were read in `infrastructure/back-office-database.milestones.org` (BOD) and in metacraft-web `dev` `specs/Public/BackOffice-Production.milestones.org` (BOA), read-only via `gh api`.

## Counts

|                         |                                                                                                                                                                           |
| ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Checked                 | 10 (two independent checkers in their own clones, `work/c1` and `work/c2`; c1 also checked the two narrowed residual claims G4 and G7, which it had not seen as findings) |
| Held as written         | 0                                                                                                                                                                         |
| Held in part            | 3 (F3, F4, F7)                                                                                                                                                            |
| Rejected                | 7 (F1, F2, F5, F6, F8, F9, F10), all `already specified: reviewer miss`                                                                                                   |
| Duplicates              | 1 (F3), with evidence appended to the open record                                                                                                                         |
| Filed as provisional    | 0                                                                                                                                                                         |
| Filed and moved to open | 2 (F4 narrowed as G4, F7 narrowed as G7), each demonstrated by search or comparison before its first commit                                                               |
| Specs changed           | 2 commits (privacy.md, handoff-manifest.md)                                                                                                                               |
| Plans filed             | 0 new milestone items. The two open records are the gap records                                                                                                           |
| Waiting in the ledger   | 0                                                                                                                                                                         |

Precision (held ÷ checked) is 0/10 = **0.00**. Counting held in part, it is 3/10 = **0.30**. No finding held at its stated severity: F3 went from HIGH to low, and F4 and F7 from HIGH to medium.

## Per finding (rank order)

1. **F1 (CRITICAL), rejected: reviewer miss.** The cited "Not built" list is in integration.md § _What a checkpoint must prove, and what a live producer does not_, not §1.6. The section holds readiness on it ("The commercial-processing readiness profile ... is held not ready until they are"). BOD-M15b _Commercial freshness, what is still open_ and BOA-M4 plan the work. _Where each check runs_ gives the reason: "PostgreSQL ships no signature verification, and the database holds no key". The compromised-Core trigger is an accepted D23 risk, with BOA-M4b's independent verifier as the control.
2. **F2 (CRITICAL), rejected: reviewer miss.** reliability.md already specifies journal-before-send, the envelope written before each irreversible action, rehydration as `unknown`, the crash-point matrix (including "After provider acceptance") and the per-payer dispatch block ("Where the graph cannot be rebuilt, the commitment is recorded and the capability stays blocked"). BOD-M15b and BOA-M8 plan the build.
3. **F3 (HIGH), holds in part, low. Duplicate** of `issues/2026-11-13-back-office-a-restored-vault-reports-an-erased-destination-live.md` (open). This is the third time a review has found it. Payout fails closed and `compliance-vault-deployed` is absent. Evidence appended in `b4cd952`.
4. **F4 (HIGH), holds in part, medium. Filed open** as G4. Replay after a restore that falls between the journal append (step 4) and the fan-out acknowledgement (step 8) never re-dispatches the upstream deletion. The journal entry has no targets. Both replay passages are local-only. The built `replay_journal_entry` moves the request past `upstream_pending`. No milestone builds `upstream_erasure_actions`. Dropped from the claim: re-verifying the search and object stores (a database restore does not roll them back) and detecting an upstream service's own restore (that service's obligation).
5. **F5 (HIGH), rejected: reviewer miss.** _What the producer owes_, item 2 ("must not be a PostgreSQL sequence or `bigserial`"), rules out the trigger. Unrecoverable gaps resume by epoch transition. The shared IDL and both-CI vectors are a stated freeze gate. BOA-M3 plans the producer.
6. **F6 (HIGH), rejected: reviewer miss.** reliability.md § _Two standbys_ gives the eligibility rule ("Which standby to promote is proven, not named ... fails closed") and requires fencing. Zero-loss is already in the Target column. It covers the self-hosted profile only, not the launch target. BOD-M15 plans the proof. The register row is in metacraft-back-office-database.md.
7. **F7 (HIGH), holds in part, medium. Filed open** as G7. No BOD or BOA milestone, and no readiness requirement, provisions or gates the separate search instance with no backup configuration, although BOA-M10 builds global search over `bo_search`. The handoff manifest's `REQ-SEARCH-D22` said "operationally evidenced", but the harness evidences only the fence. Dropped from the claim: deployment assertions, which privacy.md already specifies as the _search-projection isolation test_.
8. **F8 (HIGH), rejected: reviewer miss.** Offboarding is defined as a composite of three steps (integration.md, Command Layer, `disableStaffUser`). BOD-M13 has the deliverable and the outstanding task. BOA-M1 plans execution-time IdP membership checks and a pending state until every store applies the removal.
9. **F9 (MEDIUM), rejected: reviewer miss.** The owner decision is tracked (BOD-M12b, Outstanding Tasks, "Name the operator rotation for the vault's separate restore drill"). `readiness-requirements.txt` requires that the drill "has been run by its operator rotation", pinned to schema, build and config.
10. **F10 (MEDIUM), rejected: reviewer miss.** The grace value is marked provisional, and no test may rely on it. BOA-M3 plans the sandbox suite. `pending_cycle` escalates to `drift`, and the classification is "Evidence, read by no resolver". The residual duplication is under Proposed amendments.

## Commits (metacraft-pm `latest`, pushed; `git ls-remote` = `c18f1e9`)

| Commit    | What                                                                                                                                                    |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `72b69c4` | G4 record, open: `issues/2026-11-30-back-office-erasure-replay-after-a-restore-never-re-dispatches-the-upstream-deletion.md`                            |
| `a98f91b` | G7 record, open: `issues/2026-11-30-back-office-the-separate-search-projection-instance-belongs-to-no-milestone-and-the-manifest-calls-it-evidenced.md` |
| `b4cd952` | F3: dated evidence appended to `issues/2026-11-13-back-office-a-restored-vault-reports-an-erased-destination-live.md`                                   |
| `21a8e1a` | Spec: privacy.md § The Erasure Journal, gate 3 points to The Readiness Protocol                                                                         |
| `22b9932` | Spec: handoff-manifest.md `REQ-SEARCH-D22` status is "operationally evidenced (fence); instance specified"                                              |
| `c18f1e9` | G7 record: dated update narrowing the manifest half                                                                                                     |

I rebased twice over upstream commits that touched other files (`e6bf534`, then `d12fb7c` and `109f6a8`), with no conflicts. The gates `typos`, `markdownlint-cli2` (0 errors over 556 files), `just check-editing-residue` and `just check-empty-sections` passed on every changed file, run under `nix develop`. I did not run `just check-links` or the full `just check`. No `--no-verify`, no trailers.

**pending push to reprobuild agents:** none. This batch commits only to `metacraft-pm` `latest`, so the fleet-wide hold on reprobuild `agents` did not apply.

## Spec changes (Stage E) and their gap records

- **`21a8e1a` (G4, duplication).** Replay was stated twice. Gate 3 of the journal section left out what only Readiness step 10 says: it recreates the erasure request and names the shred handles. Gate 3 now keeps its rule and points to the protocol. **Gap record:** none needed for this edit. The code already matches the remaining text, because `bo_privacy.replay_journal_entry` (`db/schema.sql` line 10831) implements step 10. The open design gap (fan-out replay) is G4's record, `72b69c4`.
- **`22b9932` (G7, the manifest overclaim).** "Operationally evidenced" is this manifest's term for harness evidence. The other four rows cite `audit-chain.sh`, `hold-erasure-fence.sh`, `dispatch-race.sh` and `evidence-race.sh`. `search-fence.sh` evidences the fence only. **Gap record:** G7's record, `a98f91b`, for provisioning and gating the instance.
- **No failing tests.** G4: `upstream_erasure_actions` does not exist in `db/schema.sql`, so there is no behaviour to pin. The record carries the test plan. G7: the fix is a plan entry and a document correction, and the instance needs deployment infrastructure.

## Proposed amendments (not made: not confident, or the finding is not open)

1. **privacy.md, G4 design.** Either the journal entry, or a companion object in the same bucket family, names the request's required upstream targets. Replay recreates the missing `upstream_erasure_actions` rows and re-dispatches them idempotently, and a recreated request stays `upstream_pending` until each is acknowledged. This touches `bo_privacy.journal_entry_fields`, which refuses unknown fields (compare the open record `...privacys-erasure-journal-entry-schema-lists-fields-the-journal-refuses.md`). The owner should decide it.
2. **schema.md, `pending_cycle` row (F10 residual, a duplication confirmed by comparison).** The state table says "None; expires by itself". integration.md says a `pending_cycle` past `item_period_end` plus the grace "escalates to `drift`", and `db/schema.sql` enforces `escalates_after` (`ck_cae_pending_expiry`). Suggested fix: the cell says it escalates to `drift` after the grace, the rule stays owned by integration.md §3.7, and schema.md points there.
3. **integration.md, checkpoint apply rule (F1 residual).** "The consumer applies one only if ..." names sequence, skew and expiry but not "its signature verifies under a key admitted for the epoch". The requirement is implied only by "A checkpoint is an authenticated message".
4. **Status text in the back-office specs.** This repeats z4mc6 amendment 3. integration.md has "**Built** ... **Not built**: ...", privacy.md has "does not yet compare" and "is not decided", and the register has "not yet proven — BOD-M15". Each has an owning milestone item or issue. This text drew 7 of these 10 findings.

## What only a live run or an operator decision can settle

- **G4 (owner):** the shape of the fan-out record that survives a restore, and its milestone (BOA-M11 is the natural home).
- **G7 (owner):** which milestone provisions the search instance (BOD-M0b or BOA-M17), and whether the isolation test gates `personal-data` or BOA-M10.
- **F3 (owner):** the choice between the two candidate fixes in the existing record. It is listed in BOD-M12b with "owner: none".
- **Manager:** whether the status-text cleanup (amendment 4) is done once across the cluster, since this cluster's reviews keep refiling it.

## Notes

- No online reviews, no `ah ask`. Network use: clones and fetches of metacraft-pm, and read-only `gh api` reads of metacraft-web `dev`.
- The tracker holds 38 files mentioning "provisional". This batch added no unconfirmed record.
- Each checker had five findings in one context because of the cap of two. Checker c1 was resumed with two new narrowed claims (G4, G7). It had not seen F4 or F7 and was given no reasoning (see friction notes).
