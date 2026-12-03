<!-- cspell:disable -->

# Report: spec-review batch x3ap17 (agent-harbor\_\_platform)

Session confirm-x3ap17@spec-review, 2026-11-29.

## Counts

| Measure                              | Count                                                                |
| ------------------------------------ | -------------------------------------------------------------------- |
| Findings checked                     | 10 (all of `file_first`)                                             |
| Held                                 | 1 (F07)                                                              |
| Held in part                         | 2 (F02, F06)                                                         |
| Rejected: does not hold              | 4 (F03, F05, F08, F10)                                               |
| Rejected: already fixed or specified | 3 (F01, F04, F09), all fixed in code since the dated document        |
| Duplicates                           | 0                                                                    |
| Filed as provisional                 | 0 (both trackers were at the bound of 10 before the batch)           |
| Filed `open` (moved to open)         | 3 (F02 measured by a run; F06, F07 settled by a document comparison) |
| Specs changed                        | 2 commits (F06: Schedule B; F07: Tenant-Data-Moves.md)               |
| Plans filed                          | 0 (gap of each spec commit below)                                    |
| Waiting in the ledger                | 0 (`ledger-waiting.json` is `[]`)                                    |

Precision: held, in full or in part, divided by checked = 3/10 = **0.3**.

## Preflight

- Trackers follow the precedent (`filing-report-ah-platform.md`, batch ahp-b4):
  - agent-harbor docs go to `agent-harbor/agent-harbor` `issues/` (org records, `ah lint`), branch `agents`;
  - platform docs go to `agent-harbor/platform` `issues/` (Markdown table records), branch `agents`;
  - `agent-harbor-pm` (`latest`) was searched as well, as its deviation register asks.
- Visibility (`gh repo view`): agent-harbor and platform are INTERNAL, agent-harbor-pm is PRIVATE. None is public, and no private spec was quoted outside its own repository.
- Clones are under `work/`. All have full history (`is-shallow` false), and the agent-harbor clone is blobless and sparse.
- Bound: agent-harbor already had 11 provisional records and platform had 10 at the heads read. So only demonstrated findings could be filed.
- Duplicate search found nothing. It covered `grep` over live `issues/` in all three trackers and `git log -i -S` over `issues/` history (`archive-search-ah.txt`). The new platform commits that landed during the batch (billing records) were checked too, and none duplicates F06.

## Records and spec changes (all pushed; tips: platform `agents` 48c7ebd, agent-harbor `agents` 6360a0ca5b)

| Finding              | Record                                                                                                                                                          | Commits                                                    |
| -------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------- |
| F02 (design, medium) | agent-harbor `issues/2026-11-29-follow-cloud-task-runs-the-cloud-agents-wrapper-of-whatever-tree-it-is-started-in.org`, `open`                                  | filed 6a1f24b910; no spec change                           |
| F06 (stale, medium)  | platform `issues/2026-11-29-schedule-b-computes-the-executor-commission-base-per-second-while-schedule-a-bills-whole-minutes.md`, `open (Schedule B amended …)` | filed 10973f2; spec c2eb0e3; gap dea5240; hash fix 48c7ebd |
| F07 (gap, medium)    | agent-harbor `issues/2026-11-29-a-tenant-move-can-delete-source-data-written-after-its-export.org`, `open (spec amended …, Proposed)`                           | filed 5e9f023276; spec dfb3bd39fc; gap 6360a0ca5b          |

How each was demonstrated:

- **F02.** Run with the installed `ah 0.6.17-dev`, from a directory below a planted `scripts/cloud-agents/cli-wrapper.ts`, with a logging `npx` stand-in first on `PATH` (the host has no Node.js). `ah agent follow-cloud-task probe-session` called `npx tsx <planted>/cli-wrapper.ts status cursor-cloud probe-session`. Control: from a directory with no `scripts/cloud-agents` above it, the command printed "Could not find workspace root" and never ran `npx`. Three of the checker's corrections were applied:
  - the finder's `ah task cloud submit` is not wired at HEAD;
  - the command runs with the invoking user's own permissions;
  - severity is medium.
- **F06.** A `grep` over the documents. Schedule B §3 reads "published_per_second_rate × seconds_metered_in_period". Schedule A reads "billed in whole minutes", and Platform-Commercial.md reads "per-minute everywhere". Schedule B's own rule is that "the published price is taken from the version of Schedule A". The history shows how it happened: e1dc563 (2026-07-03) moved Schedule A and Platform-Commercial to per-minute and left Schedule B as it was.
- **F07.** A `grep` over the spec. Step 2 exports a live recording up to `acknowledged_seq` and marks it `live-at-source`. That marker is never read again. The only condition on `--delete-source` is "only a verified move offers it", and the spec has no recheck of the source.

Gate: `repro check --mode pre-push` printed "not a workspace … pre-push gate is a no-op" in both clones, so **nothing ran**. No hook was installed. All commits are docs-only, and `--no-verify` was not used. `ah lint` passed on both org records.

### Gap record of each spec commit

- **c2eb0e3** (platform `contracts/11-Schedule-B-Commission-Schedule.md` §3). The commission base of `exec-*` SKUs is now `published_per_minute_rate × billable_minutes_in_period`, counted as Schedule A § Billing Mechanics defines them. It points at Schedule A rather than restating the unit. The gap is already planned:
  - no code computes a commission;
  - the minute-grain executor billing the base reads is the unchecked "BLOCKER (managed executors are NOT billable until this lands)" item of the managed-executor milestone in `specs/Platform-Commercial.milestones.org`. That item also covers the `per_second_rate_micros` column.
  - The record section "2026-11-29: specification amended, remaining gap" says so.
- **dfb3bd39fc** (agent-harbor `specs/Tenant-Data-Moves.md`):
  - Protocol step 7 deletes item by item, rechecking each item against the manifest in the deleting transaction (generation, hash, exported `acknowledged_seq`). Changed items are kept and reported, and `live-at-source` sessions are never deleted.
  - Test 4 gains those cases.
  - The status note marks the new rule **Proposed**, because the operator approved the draft before it.
  - Gap: no code to change. The spec is entirely unimplemented, and no milestone plans the implementation (FSA12 delivered only the draft). The record's section "2026-11-29: specification amended, remaining gap" says so.

No spec text was marked Approved, and none mentions the review or its history.

## Rejected, with reasons

- **F01** (AgentHarborFS review-0, caller identity): already fixed in code. The file is a historical code review. At HEAD, `AgentHarborFsVolume.swift` `resolveAuditTokenIdentity()` reads the per-call `FSAuditToken` (pid, pidversion, euid, egid), and its cache is keyed by `(pid, pidVersion)`. One code-level question is left: the fallback to `getpid()/getuid()` when the `FSAuditToken` class cannot be resolved. This document does not carry it.
- **F03** (voice conductor, tenant isolation): does not hold. `PoC/voice-mode/README.md` says "None of this ships", and the design is single-user and single-machine, so there are no tenants.
- **F04** (M9 report, trust authentication): already fixed in code.
  - The report itself flags both paths as CRITICAL #1 and #8.
  - At HEAD, `nix/nixos-modules/ah-postgresql.nix` has no trust rule: it uses peer authentication per role plus `scram-sha-256`, and PgBouncer uses `auth_type = hba`.
- **F05** (platform `docs/Database-Migrations.md`, legacy recreation): does not hold. It is a recorded owner decision: "Pre-release billing databases hold no data anyone needs, which is the owner's decision behind recreating rather than converging in place." (`crates/ah-billing/src/db.rs`; the parent `docs/Database-Migrations.md` agrees).
- **F08** (voice prompt injection): does not hold. The cited files are prototype and bench pre-registrations, and the talker has no tools. `specs/Voice-Channel.md` requires confirmation turns for destructive actions and a read-back of decisions.
- **F09** (M9 report, plaintext backups): already fixed in code.
  - The module now encrypts the backup repository and archived WAL (aes-256-cbc by default, and the passphrase file is asserted).
  - The one consumer, `ah-fleet-hub.nix`, disables encryption by the operator's decision of 2026-11-26, relying on volume encryption.
- **F10** (privacy-preserving inference, executor plaintext): does not hold.
  - The spec requires that "The two attest to each other before any session data crosses".
  - `AgentHarborOS.milestones.org` M0 places the session executor inside the enclave.

## Proposed amendments and corrections (not applied)

- **F02, agent-harbor `specs/CLI/server.md` § "ah agent follow-cloud-task".** Add: "The adapter code the command runs comes from the `ah` installation (fixed at build time or relative to the canonical executable) or from an explicitly configured path. It is never selected from the current directory or its ancestors." Not applied because where the installed adapter lives is a design choice for the owner. Also, root `IMPLEMENTATION_SUMMARY.md` is stale: it describes `ah task cloud` subcommands that are not wired at HEAD.
- **F06 residue.** `platform/specs/Platform-Partner-Program.todo.md` still states per-second billing in four places:
  - the price-book draft table;
  - "Per-second billing from second 1";
  - the §7.2 metered commission rule;
  - the `commission_base_usd` form column.
    `Platform-Partner-Program.handoff.md` names `per_second_rate_micros`. These are listed under Related in the record, for their owner.
- **F09 residue.** `ah-postgresql.nix` silently accepts `encryption.enable = true` with `cipherType = "none"`, and does not check that the passphrase file is nonempty. This is below the bar.
- **F10 residue.** Tie P1/P2 explicitly to the attested TEE executor class. M8's `:depends_on` lacks M4.
- **F04 residue.** The M9 report's Socket Permissions line "✅ SECURE" contradicts its own `trust` rule. It is a dated report.

## What only a live run or an operator decision can settle

- The owner's review of c2eb0e3 and dfb3bd39fc. An agent cannot approve them, so both records stay open until the owner accepts or reverts.
- F02's fix (where the installed adapter comes from), and whether `follow-cloud-task` ships in release builds at all.
- F01's residual: whether `NSClassFromString("FSAuditToken")` resolves on the supported macOS versions. Only a run on macOS can settle it.
- Whether the unconfirmed bound should be freed by a confirmation pass before the next batch (both trackers are at 10 or more).

## Files

- `checks.json` (10 verdicts with the checkers' answers), `checks-raw-chk1.json`, `checks-raw-chk2.json`.
- `ledger.md`, `ledger-waiting.json` (`[]`), `archive-search-ah.txt`.
- `friction-notes-x3ap17.md` (8 entries). One of them records that checker 2 ran `rm` in a combined command on its own scratch file.
- The checker worktrees were removed, and the clones stay in `work/`.

STAGE F DONE
