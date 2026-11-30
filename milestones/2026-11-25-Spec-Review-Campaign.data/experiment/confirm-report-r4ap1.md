<!-- cspell:disable -->

# Report, batch r4ap1 (agent-harbor/platform), 2026-11-29

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

Nothing was pushed: operator decision of 2026-11-29 (no pushes to `agents` of agent-harbor or platform until the consolidated landing reports its SHA). Every commit below is local, in `~/spec-review-filing/r4ap1/work/ah` and `~/spec-review-filing/r4ap1/work/platform`, on top of the review snapshots (agent-harbor `8b3c12e154` = `origin/agents`; platform `48c7ebd` = `origin/agents`, both re-fetched before committing and unchanged).

## unpushed: agents branch

agent-harbor (`agents`, base `8b3c12e1541e74d4b64ab79102e66bfca95b4567`), in order:

| Commit      | What                                                                                                                                                                              |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `5912521ce` | spec: `specs/Tenant-Data-Moves.md` Protocol step 7, test 4, status note (F03)                                                                                                     |
| `10343e6d0` | record F03 `issues/2026-11-29-a-tenant-moves-finish-delete-source-trusts-an-earlier-verification-and-never-rechecks-the-target.org` (open)                                        |
| `2a6658390` | record F01 `issues/2026-11-29-the-repository-fetcher-identifies-a-remote-by-a-form-that-drops-the-port-and-path-case-so-distinct-repositories-share-one-mirror.org` (provisional) |
| `3170c71f2` | F10 evidence appended to `issues/2026-11-29-the-sessions-sidebar-keeps-showing-sessions-after-a-403-or-step-up-refusal-and-its-401-rule-disagrees-with-the-sign-in-gate.org`      |

platform (`agents`, base `48c7ebdb573d59ef9fd8c551b5cfb873ef3f1c61`), in order:

| Commit    | What                                                                                                                                                                                              |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `2551eb0` | spec: `contracts/17-Schedule-H-Sectoral-Carve-outs.md` § 7 cure completes § 3 (F09)                                                                                                               |
| `88aae34` | spec: `contracts/06-BAA.md` § 3.3 cites PA § 13.1, not a non-existent DPA § 13.1 (side finding of F06)                                                                                            |
| `a418add` | record F02 `issues/2026-11-29-the-90-day-customer-transition-window-outlives-the-source-license-the-snda-destruction-deadline-and-the-dpa.md` (open, awaiting decision)                           |
| `1f4ce71` | record F06 `issues/2026-11-29-the-partner-agreements-default-of-training-on-anonymized-customer-content-is-outside-the-dpas-sole-processing-purpose.md` (open, awaiting decision)                 |
| `d47a954` | record F08 `issues/2026-11-29-schedule-l-anonymization-removes-only-personal-identifiers-so-the-opt-out-and-cross-partner-isolation-cannot-be-enforced.md` (provisional, awaiting decision)       |
| `f39cbe2` | record F09 `issues/2026-11-29-schedule-h-lets-undeclared-sensitive-data-keep-flowing-for-fifteen-business-days-after-schelling-point-discovers-it.md` (open, awaiting decision; § 7 part amended) |

No hook ran: neither fresh clone has hooks installed (`.git/hooks` holds samples only), and `repro check` was not run (no push). Checks run by hand: `ah lint` on the `.org` records (F03 record and the F10 addendum pass; F01 fails only on `:status: provisional`, a known defect, see friction notes); prettier 3.8.3 and markdownlint-cli2 0.21.0 with agent-harbor's configs on the four platform records and both specs (0 errors). cspell was not run. No `--no-verify`, no trailers.

## Counts

| Measure                          | Count | Which                                                                        |
| -------------------------------- | ----- | ---------------------------------------------------------------------------- |
| Checked                          | 10    | F01–F10 (`file_first`), two independent checkers in separate worktrees       |
| Held                             | 2     | F01, F02                                                                     |
| Held in part                     | 8     | F03, F04, F05, F06, F07, F08, F09, F10                                       |
| Rejected (does not hold)         | 0     |                                                                              |
| Held in part but below the bar   | 3     | F04, F05, F07 (not filed; proposed amendments below)                         |
| Duplicates                       | 1     | F10 (evidence added to the existing record, `3170c71f2`)                     |
| Filed                            | 6     | F01, F02, F03, F06, F08, F09                                                 |
| Left provisional                 | 2     | F01 (needs a fetcher run), F08 (no program can check it; awaiting decision)  |
| Open, shown by comparison/search | 4     | F02, F03, F06, F09 (filed `open` directly: the comparison ran before filing) |
| Specs changed                    | 3     | `5912521ce`, `2551eb0`, `88aae34`                                            |
| Plans filed                      | 0     |                                                                              |
| Waiting in the ledger            | 0     | `ledger-waiting.json` is `[]` (6 filed, under the bound of 10)               |

Precision: held / checked = 2/10 = 0.20 strictly; 10/10 held at least in part; 6/10 cleared the bar as new issues, 7/10 counting the duplicate. Checker severities were lower than the finder's in every case (finder: 9 CRITICAL, 1 HIGH; checkers: 6 medium, 4 low), because every claim concerns unimplemented or draft text, and most overstated the trigger.

Details of each verdict, with quotes, are in `checks.json`.

### Why the three held-in-part findings were not filed

- **F04** (Partner Agreement Article 8 vs Schedule C local modifications): the documents agree that declined changes are still assigned and may be carried locally (PA § 2.5(d), Schedule C § 4, the A3 FAQ); the reviewer's adapter trigger is in PA § 2.4's freely permitted category and never reaches outcome 2.5(d). Residue is a drafting correction.
- **F05** (Process-Memory-Bounds aggregate memory): § "The memory guard" already says "It does not bound the sum of several guarded processes; four processes at their caps can still fill a host ... a host-wide budget would be a design of its own." What remains is that PMB-AREQ2's wording and `[status:implemented]` overclaim. PMB-AREQ2 is an authoritative requirement, so the fix is the developer's (below).
- **F07** (Session-Routing move): the daemon is the only recorder and holds the route; the upload reuses AD-AREQ2's resumable delivery; the move is an explicit user command to a hub in the user's catalog; the old hub's retention is specified. Residue is small (below).

## Gap record of each spec commit

- `5912521ce` (Tenant-Data-Moves step 7, test 4): the F03 record `10343e6d0`, § "2026-11-29: specification amended, remaining gap". Nothing is implemented (Implementation Status "Import, resume and verification ☐"; `git grep -n -i -E 'delete-source|tenant_move' -- crates` finds nothing), and no milestone plans the implementation (FSA12 delivered only the spec). Operator question below.
- `2551eb0` (Schedule H § 7): the F09 record `f39cbe2`, § "2026-11-29: specification amended, remaining gap". No code implements Schedule H (`git grep -n -i -E 'cure.or.pause|sectoral|schedule_h' -- crates src api` exits 1).
- `88aae34` (BAA § 3.3 citation): none needed; a citation correction, no code reads it. Named in the F06 record's Related.

Duplication (DRY) checked for each confirmed finding: F09 was one (§ 7 restated part of § 3); fixed by pointing § 7 at § 3. F02, F06, F08 have restatements noted in their records (G11's deletion clock; the opt-out deadline written as "one full billing cycle" and "within thirty (30) days"), left for the owner because they follow the pending decisions. F01's rule is restated in RSF § "Terms" from Public-Telemetry-Badges §1 item 3; noted in its record, not edited (F01 is provisional).

## Proposed amendments (not made)

- **F05, for the developer** (`specs/Process-Memory-Bounds.md`): PMB-AREQ2 "No wrapper or daemon takes a host down" with `[status:implemented]` promises more than § "The memory guard" delivers. Either narrow it to "a runaway in one wrapper or the daemon costs that process, not the host", or keep it and mark it partial until a host-wide budget exists.
- **F07** (`specs/Session-Routing.md` § "Showing and moving a route"): state when the session's local route switches to the new hub, where events recorded during the upload go, and that the "moved" notice to the old hub is owed and retried like a registration (AD-AREQ2).
- **F04** (`contracts/03-Partner-Agreement.md` Article 8, Schedule M-1): say whether a change declined under outcome 2.5(d) must still be delivered as a D7 contribution under § 8.2; whether an extension outside the AH source tree is a Modification under § 1.9; and what happens to § 8.2 when Schelling Point does not countersign an M-1 addendum (M-1 § 5) for pre-existing IP a Modification needs.
- **F01**: separate the fetcher's mirror identity from the badge canonicalization (keep a non-default port and the path's case unless aliased), and reduce RSF § "Terms" to a reference to the canonicalization rule. Needs the owner: the Terms amendment was approved 2026-11-26.
- **F02, F06, F08, F09 part 1**: the options are in each record's "Decision needed".

## What only a live run or an operator decision can settle

- Live run: F01, the two-port, two-repository fetcher test in its Confirmation section (the canonicalization itself was run with a substitute rustc 1.95.0: four distinct URLs → one identity).
- Operator decisions: F02 (what the 90-day transition window authorizes), F06 (role and purpose of training on customer content), F08 (what Schedule L promises for non-personal and already-derived content), F09 part 1 (whether discovery stops the flow at once); review of the three spec commits; F05's areq wording; F10's existing "Decision needed" (now also covers the warm followers).
- Whether an unplanned spec (Tenant-Data-Moves) needs a milestones file for its implementation gap.
- Whether the bound of 10 counts the trackers' existing provisional backlog (agent-harbor had 11, platform 10 at start; I applied it per batch).
- Which tracker owns agent-harbor specs: `agent-harbor/issues/` (precedent, used) or `agent-harbor-pm` (its register calls the in-repo directory an unsettled deviation). Both were searched.
- Pushing the ten commits above after the consolidated landing (the manager's).

## Other

- Duplicate search: every version of every file that ever existed under `issues/` in agent-harbor (`agents`, 2902 paths), agent-harbor-pm (`latest`, 278) and platform (`agents`, 86), after bulk-fetching the history blobs into the blob-less clones (`work/scan.py`). Related, not duplicate: the F03 record cross-references `2026-11-29-a-tenant-move-can-delete-source-data-written-after-its-export.org` (source side; F03 is the target side).
- The 62 `deferred` findings were not touched.
- Checker worktrees were removed; the clones under `work/` are kept for the manager's push. `work/checkA/answers.json` and `work/checkB/answers.json` hold the raw checker answers.
- Friction notes: `friction-notes-r4ap1.md` (8 entries).
