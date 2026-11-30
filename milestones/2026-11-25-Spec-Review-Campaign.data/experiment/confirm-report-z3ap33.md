<!-- cspell:disable -->

# Report: spec-review batch z3ap33 (agent-harbor\_\_platform)

Session confirm-z3ap33@spec-review, 2026-11-29. Cluster `cov-agent-harbor-ah-lib-workflows-part-2`. Every cited document is in agent-harbor `ah-lib/workflows/`.

## Counts

| Measure                                     | Count                                                                              |
| ------------------------------------------- | ---------------------------------------------------------------------------------- |
| Findings checked                            | 10 (all of `file_first`; `deferred` was empty)                                     |
| Held                                        | 1 (F10)                                                                            |
| Held in part                                | 2 (F03, F08)                                                                       |
| Rejected: does not hold                     | 2 (F02, F09)                                                                       |
| Rejected: already specified, reviewer miss  | 5 (F01, F04, F05, F06, F07)                                                        |
| Rejected: already specified, spec lags code | 0                                                                                  |
| Duplicates                                  | 0                                                                                  |
| Filed as provisional                        | 0 (the bound was already full: 11 `provisional` records in agent-harbor `issues/`) |
| Filed `open` (moved to open)                | 3 (F08 and F10 measured by a probe run; F03 settled by a grep comparison)          |
| Specs changed                               | 0                                                                                  |
| Plans filed                                 | 0                                                                                  |
| Waiting in the ledger                       | 0 (`ledger-waiting.json` is `[]`)                                                  |

Precision: held / checked = 1/10 = **0.1**. Counting the two held in part: 3/10 = **0.3**.

## Preflight

- Owner and tracker: agent-harbor `issues/` (org records, `ah lint`), branch `agents`. This follows `precedent/filing-report-ah-platform.md` and the sibling batches (ah-b4, x3ap17, r3ap-b23). I also searched `agent-harbor-pm` (`latest` `2121109`).
- Visibility (`gh repo view`): agent-harbor is INTERNAL (viewer ADMIN), agent-harbor-pm is PRIVATE. No record quotes a private document.
- Clones: under `work/`, blobless with full history (`is-shallow-repository` false). agent-harbor `agents` was at `8b3c12e154` when read. The cited `ah-lib/workflows` files are unchanged since the review snapshot `f75b7d7ab6`.
- Duplicate search found nothing:
  - `grep` over live `issues/` in both repositories;
  - every version of every file ever under `issues/`: 2902 blobs on agent-harbor `agents` and all of agent-harbor-pm `latest`, dumped with `git cat-file --batch` (the pickaxe stalled; friction note 2);
  - 23 terms, listed in each record.
- Plans: no milestone plans the `--run-tests` run, approval invalidation, or the `N`-mode rule (grep of `milestones/`).

## Checks

Two checkers each worked in their own clone (`chk1/`, `chk2/`). Each saw only the finding text and the repositories, never the answers. Raw answers are in `checks-raw-chk1.json` and `checks-raw-chk2.json`; verdicts and reasons are in `checks.json`.

- **F01, conflicting milestone-closure protocols (HIGH): already specified, reviewer miss.** `specs/CLI/review.md` § "ah review milestone" defines it as the same check-then-close as `ah milestone complete`, plus writing `:review:`. The code agrees: `review/milestone.rs` calls `milestone::complete_milestone`. The finder's line numbers are bundle offsets (friction note 1).
- **F02, authored programs have no security boundary (HIGH): does not hold.**
  - The SDK token is per-task, limited to an endpoint allowlist, and expires after 24h (`Credentials-Integration-Audit.md` §2.3, `Hosted-Tenant-Isolation.md`).
  - The threat model accepts the token in an agent's environment as residual risk (T4b-4, T5).
  - The program gets nothing that the Manager who writes it lacks.
- **F03, iteration mode N (HIGH): held in part,** as a low-severity contradiction. The finder said early-clean behaviour is undefined. It is defined: principle 6 says stop, and that contradicts "exactly N" and Phase E.
- **F04, reviewer write boundary (HIGH): already specified, reviewer miss.** Reviewers fixing code is the design ("Fix, Don't Just Complain", `Code-Review-Agents-Overview.md`). Each fix has provenance in `fixes_applied`, reviewer branches are merged explicitly, and gates check them.
- **F05, concurrency of shared milestone files (HIGH): already specified, reviewer miss.** `Long-Horizon-Task-Execution.md` runs one in-place reviewer at a time, or isolated reviewers from one snapshot whose branches are merged, with failed merges reported to the supervisor.
- **F06, refinement reviewers lack an output contract (MEDIUM): already specified, reviewer miss.** The domain files are `{{DOMAIN_FRAMING}}` fragments of `external-design-review.md`, whose contract requires severity, location, problem, failure scenario and fix for each finding.
- **F07, convergence gate (MEDIUM): already specified, reviewer miss.** `specs/Spec-Writing.md` § "Convergence gate (normative)" and § "The round record (normative)" cover every case the finder listed. `convergence.rs` implements a three-valued verdict.
- **F08, verification status survives changes (MEDIUM): held in part.**
  - Holds: no recorded status is tied to a commit, and the gate trusts the recorded status.
  - Holds: `--run-tests` is a stub, though both CLI specs document it as running the tests.
  - Dropped: test-name uniqueness and renames are specified, and the `skipped` status is not needed.
- **F09, apply-step traceability (MEDIUM): does not hold.** Resolution is judged by fresh re-reviews, contradiction accounting before and after each apply, consolidation passes, and the convergence gate. A reconciliation table would be a design preference.
- **F10, approval not bound to content (MEDIUM): holds,** as a medium gap.

## Records (agent-harbor `issues/`, committed locally on `agents`, NOT pushed)

| Finding | Record                                                                                                                                   | Status                     | Commit      |
| ------- | ---------------------------------------------------------------------------------------------------------------------------------------- | -------------------------- | ----------- |
| F08     | `issues/2026-11-29-milestone-complete-run-tests-runs-no-test-so-closure-trusts-whatever-verification-status-the-file-records.org`        | `open`                     | `968467188` |
| F10     | `issues/2026-11-29-a-spec-change-approval-outlives-later-commits-that-change-the-spec-it-approved.org`                                   | `open`                     | `19c101d68` |
| F03     | `issues/2026-11-29-plan-iterations-n-promises-exactly-n-review-and-fix-rounds-while-the-outer-agent-stops-at-the-first-clean-review.org` | `open (awaiting decision)` | `bf346be4e` |

How each was demonstrated (commands and output are in each record's `* Evidence`; the probe scripts are embedded in the records):

- **F08.** The installed `ah 0.6.17-dev` ran `ah milestone complete M1 … --run-tests` on a lint-clean scratch plan. Its only criterion is a test that always fails, recorded `status: passed`. Output: `(--run-tests) referenced tests would run here before closing.`, then `All gates passed. Milestone M1 status set to completed.`, exit 0.
- **F10.** The probe commits a spec, records an approved `Spec Changes` entry naming that commit, then commits a change that reverses the spec. `ah milestone complete` passes gate 4 and closes, exit 0.
- **F03.** `grep -n` over `outer-agent.md` and `specs/Iterative-Planning.md` shows "exactly N" at lines 20, 71 and 84, the stop rule at line 103, and "the N-th fix" at line 218.

`ah lint` passed on all three records (exit 0). No commit carries a trailer. Each commit is path-limited, with a multi-line Conventional Commits message.

## pending push to agents

agent-harbor, branch `agents`, local clone `~/spec-review-filing/z3ap33/work/ah`. Base `8b3c12e154`; `origin/agents` has since gained 5 commits, none touching `issues/` or the cited files:

- `968467188` docs(issues): milestone complete --run-tests runs no test
- `19c101d68` docs(issues): a spec-change approval outlives later spec commits
- `bf346be4e` docs(issues): plan --iterations N is exact in the spec and stops early in the prompt

These commits are docs-only (`issues/*.org`). No pre-push gate has run, because nothing was pushed. Before pushing:

1. Rebase onto `origin/agents`.
2. Re-run the duplicate search over `issues/`.
3. Push through `repro check`. In a plain clone, sibling batches found it a no-op; if so, say so.

## Stage E: spec changes and gap records

No spec was changed. Every surviving finding needs an owner decision, or the spec already describes the right behaviour:

- **F08.** The CLI specs already describe the intended behaviour (`--run-tests` runs the tests before closing). The code diverges. The gap record is the issue itself (`968467188`). Binding a status to the commit it was measured at would be a design change. Proposed amendment, owner's call: add a `commit` field to Verification entries in `Milestones-Files.md`, or have the gate re-run the tests at closing.
- **F10.** Proposed amendment, not made because it changes the approval mechanism the operator owns:
  - `Milestones-Files.md` § "`*** Spec Changes`": "A commit that changes an approved entry's spec after the approval returns the entry to `approval: pending`."
  - A third `--diff-base` rule: every commit in `<REV>..HEAD` touching an entry's spec is listed in its `commits`.
  - A matching line in `implementation.md`.

  Gap record: `19c101d68`.

- **F03.** The record is `awaiting decision`: is N exact or a maximum? Duplication was checked: the rule appears in four places (the `Iterative-Planning.md` flag table, the `Iterative-Planning.md` list, the `outer-agent.md` Inputs line, and the `plan.rs` doc comment). Once the owner decides, keep it in `Iterative-Planning.md` and have the prompt and the doc comment point there. Gap record: `bf346be4e`.

## Proposed corrections below the bar (not filed, not edited)

- `ah-lib/workflows/milestone-execution/manager-heartbeat.md` § "Decide" says "Closure is `ah milestone complete` and only `ah milestone complete`". The loops close through `ah review milestone` (`ah-lib/loops/milestone-execution.ts` header: "all four loop modes now close through ONE command"). Proposed wording: "Closure is the boundary gate (`ah review milestone`, which runs `ah milestone complete`'s check-then-close)". This is stale wording, the residue of F01.

## What only a live run or an operator decision can settle

- **F03:** is `--iterations N` an exact count or a maximum? (operator)
- **F10:** which binding to use, a reset-to-pending rule or a content hash, and whether editorial touch-ups are exempt. (operator)
- **F08:** whether to implement `--run-tests` or remove it, and whether statuses carry a commit. (operator)
- **Landing:** the three commits wait for the HOLD to lift.

## Files in this directory

`checks.json`, `checks-raw-chk1.json`, `checks-raw-chk2.json`, `ledger-waiting.json` (`[]`), `friction-notes-z3ap33.md` (4 notes), `briefs/` (the checker prompts), `work/` (clones; `work/ah` holds the unpushed commits), `chk1/`, `chk2/` (checker clones).

STAGE A DONE · STAGE B DONE · STAGE C DONE (local commits; push held) · STAGE D DONE · STAGE E DONE (no spec change) · STAGE F DONE
