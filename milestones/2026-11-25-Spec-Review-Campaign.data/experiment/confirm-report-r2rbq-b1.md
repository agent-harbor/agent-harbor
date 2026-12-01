<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report, batch r2rbq-b1 (reprobuild-specs + runquota), 2026-11-29

> Manager-only. It names private paths. Do not paste it into a public tracker.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec edit) · STAGE F DONE

## Where the records go

- Every `file_first` document is either a `reprobuild-pm/spec/RunQuota-*.md` file (private) or a runquota doc (`docs/database.md`, `libs/runquota_ipc/README.md`; runquota is **public**, default branch `stable`, mainline `dev`, agents on `agents`).
- `reprobuild-pm/AGENTS.md` ("Our own software, including every repository in the table above, goes in `issues/` here") plus its README deviation register (`runquota/issues/` is "Legacy — file new issues here, not there") put every record in **`reprobuild-pm/issues/`** (private, `latest`, direct push, I have ADMIN). This matches `precedent/filing-report-reprobuild.md`. Nothing was written to runquota.
- Record format and vocabulary are the tracker's own (`Provisional-Issue-Lifecycle.md`): Markdown, header table, `provisional` then **`confirmed`** (not `open`).
- Clones: fresh `--filter=blob:none` of both repos (full history). Checked at reprobuild-pm `latest` `4e685514` and runquota `dev` `3fc2f258` / `agents` `93476ef`.

## Counts

|                                |                                                                                                                   |
| ------------------------------ | ----------------------------------------------------------------------------------------------------------------- |
| Checked                        | 10 (all of `file_first`; one fresh checker per finding, at most two at a time, each pair in its own working copy) |
| Held                           | 4 (P1, P2, O4, P5)                                                                                                |
| Held in part                   | 6 (O1, O2, O3, P3, P4, O5)                                                                                        |
| Rejected                       | 0                                                                                                                 |
| Duplicates                     | 8 (O1, O2, O3, P1, P2, P3, P4, P5): evidence added to the existing records                                        |
| Filed as provisional           | 0 (the bound was already exceeded, see below)                                                                     |
| Filed and moved to `confirmed` | 1 (O5)                                                                                                            |
| Specs changed                  | 0                                                                                                                 |
| Plans filed                    | 0                                                                                                                 |
| Waiting in the ledger          | 1 (O4, `ledger-waiting.json`)                                                                                     |
| Precision                      | 10/10 = 1.0 counting held in part; 4/10 = 0.4 for held as written                                                 |

All ten checkers lowered the severity from HIGH to Medium.

**Bound.** Before this batch started, `reprobuild-pm/issues/` already held 26 provisional records whose Area or Observed-in names RunQuota. The bound is 10, so O4, the one new finding that needs running software, waits in the ledger. O5 was demonstrated by a comparison and a run, so it was filed `confirmed` and is not an unconfirmed issue.

## Per finding

| Id  | Finding (review: HIGH)                                                   | Verdict                                                                                                                                                | Outcome                                                                                       |
| --- | ------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------- |
| O1  | Partly captured or interrupted run becomes a complete sizing input       | holds in part: the crash/restart half. The spec reports the complete/0-drop rows as the unbuilt half of OS-2, not as its own rule                      | duplicate of `2026-11-29-a-run-has-no-durable-end-of-run-seal-...`                            |
| P1  | Restart and retirement discard reservations for surviving work           | holds                                                                                                                                                  | duplicate of `2026-11-12-restarting-the-daemon-under-live-builds-...` (path 3)                |
| O2  | Retention turns a complete run into a fragment                           | holds in part: only the run at the retention boundary; a dangling `after` id falls back silently                                                       | duplicate of `2026-11-29-retention-prunes-single-executions-...`                              |
| P2  | Launch-registration gap permits premature release                        | holds                                                                                                                                                  | duplicate of `2026-11-29-a-supervisor-that-dies-between-spawning-...`                         |
| O3  | "Drop a nonblocking observation" is not a valid framing contract         | holds in part: partial-frame handling is unspecified. Not "invalid": a bounded client buffer satisfies it, and today's client blocks rather than drops | duplicate of `2026-11-29-an-observation-send-must-not-block-...`                              |
| P3  | Watched identity does not establish process-tree termination             | holds in part: the descendant case after the supervisor is lost. The forwarder/namespace case was already recorded                                     | duplicate of `2026-11-29-a-supervisor-lost-lease-is-released-when-its-root-process-exits-...` |
| O4  | Lost prerequisite metadata poisons later batches, including other users' | holds. Code: the owner is marked recorded once queued, not once committed, so a failed batch is never retried                                          | **new**, ledger (bound)                                                                       |
| P4  | Granted sub-leases lose their backing reservation                        | holds in part: a deliberate, documented choice, reached only when sub-lease holders outlive the reported child                                         | duplicate of `2026-11-29-granted-sub-leases-keep-running-...`                                 |
| O5  | Merge is not an immutable-row union, because rows change in place        | holds in part: `host_profiles.valid_to` and `hosts.last_boot_id`. Rejected part: "run finalization" (runs are written once)                            | **new**, filed `confirmed`                                                                    |
| P5  | Superseding a resize releases CPU an in-flight answer authorizes         | holds                                                                                                                                                  | duplicate of `2026-11-29-a-resize-target-narrowed-...`                                        |

Full quotes, defeaters and reasons are in `checks.json`.

## Commits (reprobuild-pm `latest`, pushed by fast-forward, tip `1091f4fb` = `git ls-remote`)

- `b19c2b54` adds `issues/2026-11-29-a-host-profile-closed-in-place-makes-the-observation-store-merge-depend-on-order-and-can-drop-the-current-profile.md` (CONTRADICTION, Medium, `confirmed`).
  - Evidence: a `git grep` over spec and code.
  - A run: `python3 -I o5_merge_order.py schema.nim` takes the `hosts`/`host_profiles` DDL and the `host_profiles_current` index verbatim from runquota `dev` `schema.nim`, applies `ensureHostProfile`'s closing `update`, and runs `merge.nim`'s insert-or-ignore in both orders. The output: `A then B: [('P1', None)]` versus `B then A: [('P1', 500), ('P2', None)]`, exit 1.
  - The Nim merge itself was not built.
- `1091f4fb` adds one dated Evidence entry to each of the eight duplicate records. A concurrent session had appended to the 2026-11-12 restart record (`57a83cd7`); the rebase was clean and the two entries agree.
- Gates: no hooks are installed in a plain clone. `typos` and `markdownlint-cli2` (from `nix shell nixpkgs#...`, not the dev shell's pins) were run on the nine touched files: 0 errors. No `--no-verify`, no trailers.

## Stage E: spec changes and gap records

No spec was edited. **Proposed amendment** (O5, owner `spec/RunQuota-Observation-Store.md`), not made because one half needs a design choice:

1. §"Merge And The Company-Wide Knowledge Base": `host_profiles.valid_to` merges by a lattice: closed over NULL, and the earlier of two closed values. This gives the union with one open profile per host.
2. `hosts.last_boot_id` is either not merged (it describes the machine running the store) or merges by a stated total order. **Owner's choice.**
3. OS-3 and the Merge section's "every row is an immutable fact" name the mutable columns and point to those rules, so the rule is stated once.

Gap record: the O5 issue (§"Expected" proposes this; §"Confirmation" names the regression test beside runquota `tests/unit/t_observation_store_merge.nim`). The M16 record in `milestones/RunQuota-Observation-Store.milestones.org` says "`insert or ignore` is itself order-independent". That premise is wrong for these tables. I left it as is: milestone records are history, and the issue cites it.

## What only a live run or an operator can settle

- **O4:** whether a failed batch really strands an owner for the daemon's life, and whether a dropped `runs` row poisons other sessions' batches. This needs a fault-injected runquota integration test (plan in `ledger-waiting.json`). It is also the operator's call whether to file it over the bound.
- **O5:** whether the real `merge.nim` (quarantine, foreign keys) rejects the executions that name the dropped P2 or writes them dangling. Also the `last_boot_id` merge rule (owner decision).
- **The eight duplicates:** all remain `provisional` with the round-1 confirmation plans. Each needs a runquota test, and P1 still needs the owner decision its record already asks for.
- **Campaign:** this round-2 review read `f263a7e8`, after the round-1 records were filed and before any of their fixes. 8 of its top 10 findings are therefore re-finds. Consider holding back round-2 clusters until their round-1 records move.

## Files

`checks.json` (10 verdicts), `ledger-waiting.json` (O4), `friction-notes-r2rbq-b1.md` (7 notes). The scratch clones under the session scratchpad (`work/pm`, `work/rq`) and the demo script (`demo/`) remain; the checkers' copies were removed.
