# Spec-vs-implementation audit: ah-rb (`specs/Review-Bench/*.md`), 2026-12-10

<!-- cspell:ignore agentharboros fixs Jiang keepworkspaces Zhuge -->

Session `audit-ah-rb` (on the audit host, under the audit manager). It continues the retired
`audit-ah-rb`, which left no work. Audited at
`origin/agents` = `3ea0520f05330c74cc36ccda864aff357c76988d` (cited `@3ea0520f05`). Re-checked
at the same tip before committing: no new commits.

Method: code and spec reading, `rg` over the tip's tree, and path-scoped `git log`. Nothing was
built or run. Two sub-agents (max effort) each audited one half. I re-read every finding
against the source before filing it. Each finding was de-duplicated against `issues/`, the
spec's own open items and the audit manager's claim ledger.

Also in scope: the index `specs/Adversarial-Review-Measurement.md` and the terminal page
`specs/CLI/review-bench.md`, plus the existing specs and code that the Review-Bench pages describe
as current (`ah review`, the `ah implement` review loop, the review harness,
Credentials-Management, ArenaMode, Sensitive-Store-Key-Custody). `specs/Code-Review-Agents/Review-Plans.md`
and `Reviewer-Coordination.md` (RVB-AREQ11–13, 16) belong to the ah-cra area. They were read only
for cross-checks.

Classifications: IMPLEMENTED, DIFFERS, MISSING, UNSPECIFIED, CONTRADICTS.

## Totals

All 15 Review-Bench pages, the index and the CLI page were audited.

**The whole of review-bench is ☐ Planned.** The index says "No milestones file exists, on
purpose", and none of the following exists in `crates/` or `ah-lib/`:

- `ah review bench`;
- `--contestants`, `--plan`, `--coordination`;
- `[review.bench]`, `[review] supervisor`;
- finding and decision records, snapshots, the score contract, the boards.

These are MISSING-planned and were not filed. What was audited is:

1. every claim the pages make about today's code and specs (Current-State.md above all);
2. the pages' consistency with each other, with Decisions 1–13, and with the specs they rely on.

Counts:

- Checked claims: about 70. IMPLEMENTED 21 (existing-behaviour claims that hold), DIFFERS 8,
  MISSING (unmarked) 2, CONTRADICTS 14, UNSPECIFIED 11 (ledger only).
- Duplicates of other areas' issues: 2. Low items kept in the ledger only: 11.
- **24 provisional issues filed.** No security findings.

## Sections

| Page                                      | Status | impl / differs / missing / unspec / contradicts                                | Issues filed                                               |
| ----------------------------------------- | ------ | ------------------------------------------------------------------------------ | ---------------------------------------------------------- |
| Adversarial-Review-Measurement.md (index) | done   | numbering, terms, links OK / 0 / 10 components planned / 0 / 1                 | non-negotiable labels                                      |
| Current-State.md                          | done   | 13 / 6 / 0 / 2 / 1                                                             | 6                                                          |
| Contestants.md                            | done   | 0 / 0 / planned / 2 / 0                                                        | none (see ledger-only)                                     |
| Data-Sources.md                           | done   | 0 / 2 / planned / 0 / 1                                                        | 2 (+ the in-place matches claim, in the concurrency issue) |
| Adjudication.md                           | done   | 0 / 1 / 1 / 0 / 3                                                              | 5                                                          |
| Supervisor-Checks.md                      | done   | 0 / 0 / planned / 2 / 3                                                        | 3 (shared)                                                 |
| Scoring.md                                | done   | λ default and thresholds consistent / 0 / 1 / 3 / 1                            | 3 (shared)                                                 |
| Match-Ratings.md                          | done   | 0 / 0 / planned / 0 / 2                                                        | 2 (shared)                                                 |
| Results-Store.md                          | done   | 0 / 0 / 1 / 0 / 1                                                              | 2 (shared)                                                 |
| Score-Contract.md                         | done   | keying vocabulary exists in Account-Limits spec and code / 0 / planned / 1 / 3 | 3 (shared)                                                 |
| Leaderboards.md                           | done   | 0 / 1 / planned / 0 / 2                                                        | 3                                                          |
| Methodology-Write-Up.md                   | done   | 0 / 0 / planned / 0 / 1                                                        | 1 (shared)                                                 |
| Security-and-Privacy.md                   | done   | 0 / 0 / planned / 1 / 0                                                        | none                                                       |
| Rejected-For-Now.md                       | done   | consistent with every page                                                     | none                                                       |
| Literature.md                             | done   | 23 references and manifest consistent / 0 / 0 / 0 / 1                          | 1                                                          |
| Requirements.md                           | done   | AREQ numbering unique; Observed clauses checked / 0 / 0 / 1 / 3                | 3 (shared)                                                 |
| CLI/review-bench.md                       | done   | commands and keys match the domain pages / 0 / planned / 0 / 2                 | 2 (+1 dup)                                                 |

## Findings filed

| Class              | Spec                                                                                  | Code / other spec                                                                            | Issue                                                                                                                                                                                       |
| ------------------ | ------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| DIFFERS            | Current-State.md:33-38 (every run ends in a coordinator merge)                        | ah-lib/loops/review-fan-out.ts:981, :1183-1223 (`runDirect`)                                 | `issues/2026-12-10-review-bench-current-state-says-every-ah-review-run-ends-in-a-coordinator-merge-but-the-default-in-place-run-merges-nothing.org`                                         |
| DIFFERS            | Adjudication.md:46-56, Current-State.md:62-65 (Step-4 supervisor decides what merges) | ah-lib/loops/milestone-execution.ts:140-146, :641-666, :740-757                              | `issues/2026-12-10-review-bench-makes-the-step-4-supervisor-the-judge-of-what-merges-but-ah-implement-merges-every-reviewer-fix-before-the-supervisor-runs.org`                             |
| CONTRADICTS        | Current-State.md:82-87, Leaderboards.md:66-68 (AgentHarborOS attestation exists)      | Sensitive-Store-Key-Custody.md:5-6 (☐ Proposed)                                              | `issues/2026-12-10-review-bench-current-state-presents-the-agentharboros-attested-vm-and-its-measurement-log-as-in-use-though-their-spec-is-proposed-and-nothing-is-built.org`              |
| DIFFERS            | Current-State.md:30-32 (gate matches a commit per fix)                                | ah-lib/loops/review-gates.ts:517-565; review-fan-out.ts:1045                                 | `issues/2026-12-10-review-bench-says-the-review-schema-gate-matches-a-commit-to-each-claimed-fix-but-it-needs-one-commit-in-all-and-checks-nothing-in-place.org`                            |
| DIFFERS            | Current-State.md:50-51, Data-Sources.md:29-31                                         | ah-lib/loops/review-isolation.ts:202-218; invocation.rs:589-593                              | `issues/2026-12-10-review-bench-says-in-place-review-is-sequential-and-isolated-review-is-capped-by-jobs-but-in-place-jobs-runs-concurrently-and-isolated-defaults-to-the-launcher-cap.org` |
| DIFFERS            | Data-Sources.md:76-82 (`keepWorkspaces` keeps branches until checks run)              | review-fan-out.ts:378-422; cleanup.rs:466-507                                                | `issues/2026-12-10-review-bench-keeps-reviewer-branches-for-later-checks-through-keepworkspaces-which-cannot-keep-them-until-checks-run-and-cleanup-orphans-deletes-them.org`               |
| DIFFERS (stale)    | Current-State.md:7-9, :16-20; Contestants.md:49-51 (`select_assignments`)             | invocation.rs:343-350, :485-500 (since de2aff8122)                                           | `issues/2026-12-10-review-bench-current-state-says-review-slots-get-accounts-from-select-assignments-but-since-2026-11-26-they-get-hints-only-under-balanced-with-two-accounts.org`         |
| CONTRADICTS        | CLI/review-bench.md:20-24, :90-94 (keys from any scope)                               | Configuration.md:596-604, :883-894 (CKS-AREQ2/3)                                             | `issues/2026-12-10-review-bench-config-keys-declare-no-scope-so-a-reviewed-repository-could-define-the-named-plan-or-turn-on-supervisor-sessions-and-check-runs.org`                        |
| CONTRADICTS        | CLI/review-bench.md:75-78 (exit 1 = refused)                                          | CLI/review.md:363-368, :658-660 (exit 1 = review failed)                                     | `issues/2026-12-10-review-bench-gives-a-refused-contestant-or-plan-exit-code-1-which-ah-review-changes-already-uses-for-a-failed-review.org`                                                |
| MISSING (unmarked) | Adjudication.md:15-21, :34; Supervisor-Checks.md:40-44 (`test_ref`, re-run)           | Shared-Review-Harness.md:18-36, :75-99; review-gates.ts:47-52                                | `issues/2026-12-10-review-bench-re-runs-each-findings-demonstrating-test-but-the-review-harness-records-no-test-and-blocking-issues-have-no-commit.org`                                     |
| CONTRADICTS        | Adjudication.md:63-65 (judge = hidden-coordination supervisor)                        | Supervisor-Checks.md:28-33; Reviewer-Coordination.md:133-152                                 | `issues/2026-12-10-review-bench-blinds-the-supervisor-to-contestants-but-makes-it-the-hidden-coordination-supervisor-that-reads-their-labelled-session-streams-and-steers-them.org`         |
| CONTRADICTS        | Match-Ratings.md:113-115                                                              | Supervisor-Checks.md:40-41; Security-and-Privacy.md:10-12; Data-Sources.md:72-74             | `issues/2026-12-10-review-bench-shows-the-supervisor-each-fixs-mechanical-re-run-result-while-grading-but-the-re-run-happens-only-after-the-supervisor-decides.org`                         |
| CONTRADICTS        | Requirements.md:78-83 (AREQ3 Observed)                                                | Score-Contract.md:151-152, :190-194; Data-Sources.md:76-77                                   | `issues/2026-12-10-review-bench-requires-every-snapshot-to-carry-supervisor-check-rates-but-publishes-unchecked-record-mode-snapshots-at-confidence-ok.org`                                 |
| CONTRADICTS        | Credentials-Management.md:4782-4789, :2765-2766                                       | Score-Contract.md:52-60, :212-218; Decision 5                                                | `issues/2026-12-10-credentials-management-expects-review-bench-to-forecast-review-demand-per-canonical-model-id-but-the-score-contract-publishes-no-forecast-and-no-model-id.org`           |
| CONTRADICTS        | Leaderboards.md:70-71                                                                 | Leaderboards.md:62-64, :87-97; Security-and-Privacy.md:24-25                                 | `issues/2026-12-10-review-bench-global-board-contributions-carry-only-what-the-score-contract-carries-yet-must-carry-task-hashes-check-counts-comparisons-and-plan-digests.org`             |
| DIFFERS            | Leaderboards.md:13-16; Current-State.md:78-80; Match-Ratings.md:81-83                 | arena-leaderboard.md:24-26; rest-client client.ts:6442-6449; ArenaMode.md:76, :146-153       | `issues/2026-12-10-review-bench-puts-its-boards-on-the-leaderboard-arena-mode-already-serves-but-no-arena-route-is-served-and-its-rating-scale-differs.org`                                 |
| CONTRADICTS        | Adversarial-Review-Measurement.md:207-216                                             | Requirements.md:208-210; Reviewer-Coordination.md:23, :49-50; Review-Plans.md:27-29          | `issues/2026-12-10-review-bench-index-says-the-planning-agent-applied-most-non-negotiable-labels-but-the-requirement-cards-say-the-operator-stated-them.org`                                |
| CONTRADICTS        | Requirements.md:51-57 (four counts)                                                   | Adjudication.md:129-132 (`pending`); Results-Store.md:19; Score-Contract.md:67-73            | `issues/2026-12-10-review-bench-says-four-finding-counts-sum-to-every-reviews-findings-but-adjudication-adds-a-fifth-pending-state-that-lasts-up-to-14-days.org`                            |
| CONTRADICTS        | Methodology-Write-Up.md:46-49                                                         | Scoring.md:112-114, :130-131; CLI/review-bench.md:50                                         | `issues/2026-12-10-review-bench-makes-any-lambda-change-a-new-methodology-version-but-lets-score-lambda-publish-set-lambda-per-snapshot.org`                                                |
| CONTRADICTS        | Adjudication.md:106-109                                                               | Adjudication.md:73-74, :80-82                                                                | `issues/2026-12-10-review-bench-lets-the-supervisor-accept-a-warning-but-has-no-accepted-reason-for-one-and-defines-valid-as-included-in-the-merge.org`                                     |
| MISSING (unmarked) | Scoring.md:116-125                                                                    | Results-Store.md:14-24                                                                       | `issues/2026-12-10-review-bench-says-the-results-store-records-the-per-finding-costs-that-inform-lambda-but-the-store-has-no-place-for-them.org`                                            |
| CONTRADICTS        | Literature.md:24-28                                                                   | Supervisor-Checks.md:103-108, :119-121                                                       | `issues/2026-12-10-review-bench-literature-says-randomizing-the-supervisor-averages-its-family-bias-out-of-every-contestant-but-supervisor-checks-says-it-may-need-correcting.org`          |
| CONTRADICTS        | Supervisor-Checks.md:103-105                                                          | Score-Contract.md:190-194                                                                    | `issues/2026-12-10-review-bench-degrades-only-the-contestants-related-to-a-biased-supervisor-in-one-page-and-every-entry-it-decided-in-the-contract.org`                                    |
| DIFFERS            | Data-Sources.md:25-28; Scoring.md:170-172                                             | Results-Store.md:16; no authoring-model lookup in `crates/ah-cli/src/review`, `ah-lib/loops` | `issues/2026-12-10-review-bench-says-every-production-review-has-a-known-authoring-model-but-nothing-links-a-review-subject-to-its-authoring-session.org`                                   |

## Duplicates (not filed)

- CLI/review-bench.md:23-24 / Review-Plans.md:107-114: `--plan` refuses an in-place multi-entry
  stage, which removes today's documented `--working-copy in-place --jobs N` mode. Already filed by
  ah-cra as `issues/2026-12-10-review-plans-cannot-express-todays-in-place-review-and-refuse-the-shared-checkout-mode-the-cli-and-long-horizon-specs-keep.org`.
- Reviewer-Coordination.md AREQ12/13 measurement needs paired same-subject runs, which Decision 13
  and rotation cannot produce. Already filed by ah-cra as
  `issues/2026-12-10-coordination-measurement-still-requires-paired-same-subject-comparisons-that-rotation-cannot-produce.org`.
  The same applies to Review-Plans.md:29 (AREQ16, "The benchmark can run and score any such
  description").
- Sequential review stops at the first reviewer with any `blocking_issues`, so later slots are
  `cancelled`. This biases match recall. It is covered by ah-cra's
  `issues/2026-12-10-a-reviewer-classified-warn-or-non-blocking-fails-the-review-run-on-any-blocking-issue-it-writes.org`
  and noted in the concurrency issue above.

## Ledger only (low, or UNSPECIFIED)

- UNSPECIFIED: everything per reviewer is keyed by role name, and the launch envelope serves one
  agent. Examples:
  - `BTreeSet` dedup in invocation.rs:54-70;
  - `launchSlot: plan.reviewer` in review-fan-out.ts:686;
  - child rows `{run_id}.{reviewer}` in `run_sessions.rs:179-181`;
  - branch, report and prompt names in review-fan-out.ts:1047-1086;
  - `launcher_flags` from the one `--agent` in dispatch.rs:231-240.

  Current-State.md:16-20 ("the lower layer already accepts more") understates the RVB-AREQ1 work.
  `--reviewers idioms,idioms` yields one reviewer. Prompts embed the reviewer's report path, which
  bears on AREQ1's "byte-identical recorded prompt digests".

- Low: the contestant syntax `<agent>:<model>[@<effort>]` (Contestants.md:19) reuses separators that
  already mean other things:
  - `--agent TYPE[@VERSION]` (CLI/task.md:405; `ah-core/src/agent_selection.rs:136-162`);
  - account labels `<agent>:<name>` (CLI/review.md:103-106).

  The forms do not collide literally (`@` follows the model), but parsers and readers may confuse
  them. Not filed.

- Low: Current-State.md:64-65 says "No validity verdict on an individual finding is recorded
  anywhere". But `ah spec refine` records accept/reject/defer with a rationale per finding
  (crates/ah-cli/src/spec.rs:4756-4815), which is a precedent Adjudication could reuse.
- Low: Current-State.md:58-59 lists two durable artifacts for `issue.confirmed`. The spec and the
  code also accept a milestones `:executive_summary:` (Agent-Notification-Channel.md:871-875;
  crates/ah-cli/src/agent/issue.rs:124-133).
- Low: CLI/review-bench.md is not listed in specs/CLI/README.md, although other ☐ pages are, and
  CLI/review.md never links to it.
- Low: Contestants.md:74-78 says adding `bench` to the guard's subcommand list is the only change.
  But `review_is_a_workflow.rs` rule 3 (:120-157, :758-798) also restricts what code under `review/`
  may spawn, so a `bench check` that runs project tests must go through `ah` or live elsewhere.
- Low/MISSING-unmarked: Contestants.md:21-24 assumes launchers report the effort they used. The
  launch report says nothing when no effort is configured
  (`ah-agents/src/agent_config/session_settings.rs:1323-1335`).
- Low: "supervisor" means the notification recipient in Current-State.md:57 (the envelope field)
  and the adjudicating Manager session elsewhere. The planned `--shared-context-fork`
  (CLI/review.md:203-211) forks every reviewer from one session, which conflicts with per-slot
  models.
- Low: the research note says "every ranked model faces the same tasks"
  (docs/research/Evals/LLM-As-A-Judge.md:382-383). Leaderboards.md:115 says they are not.
- Low: Literature.md works-cited lists Zhuge 2024, Ye 2024, Jiang 2025 and Dubois 2024, which no
  spec cites. The "per data source" breakdown (Leaderboards.md:48) is left over, since only
  `production` exists.
- Low: the comparison order effect is a mean grade on −3..+3 in Supervisor-Checks.md:115-118 and
  Match-Ratings.md:109-110, but "a score above 1/2" in Score-Contract.md:144-145.
- Low: the header of Requirements.md:5-7 dates the goals 2026-10-23, but the 2026-10-25 decisions
  rewrote AREQ1, 3 and 6 and added AREQ20.
- UNSPECIFIED:
  - the erratic, withholding and `record-missing` floors have no values or keys, and neither do the
    default window, the bootstrap replicates, the 30-gold-label threshold, the 20% contributor cap
    or the global opt-in;
  - nothing triggers AREQ19's scheduled `score --publish` / `publish-board`;
  - mixed rotated and operator-chosen reviews have one `assignment` per entry (Scoring.md:148-151);
  - a model-version split cannot be represented in the contract;
  - AREQ15's contributor count and largest share have no contract fields;
  - whether failed reviews count in `|T_c|`;
  - Security-and-Privacy.md:10-12 names no sandbox for running an untrusted repository's tests;
  - "a later commit fixes it as a regression" (Supervisor-Checks.md:128-129) needs the attribution
    that Rejected-For-Now.md:103-116 rejects.

## Checked and consistent

- `ah review` takes one `--agent` / `--model`; `ReviewRunPlan.agent`; `ReviewerLaunch.agent` and
  `launchSlot`.
- `review.ts` routes to `review-fan-out.ts`, with exactly four policy hooks.
- `review_is_a_workflow.rs` pins {Changes, Codebase, Cleanup, CleanupOrphans, Merge, Milestone}.
- The report fields `fixes_applied` / `blocking_issues` / `warnings`.
- The coordinator branch `ah-review/<run-id>`; the merge is not a hook.
- `[[review_agents]]` is documented and parsed into `ReviewAgent`, and only its `extensions` are
  consumed.
- `issue.confirmed` is delivered to the supervisor.
- Arena has no review category.
- The `Auto` scoring function has no "worth" input.
- All ~330 markdown links and anchors in the pages resolve.
- AREQ1–20 each appear exactly once.
- Every CLI command, flag and config key named on the domain pages is on CLI/review-bench.md.
- The contract's keying vocabulary exists in Account-Limits-Dashboard.md and in code:
  - `rolling_5h` and `weekly` (crates/ah-account-limits/src/model.rs:102-104);
  - the `""` scope and `used_percent` (ah-local-db migration 20261021000100).
- Numbers agree across pages: λ default 2, the 14-day pending timeout, the insufficient
  thresholds, 95% intervals.
- Decisions 1–5, 8–10, 12 and Rejected-For-Now have no leftovers in the scope pages.

## Not checked

- The `platform` submodule (gitlink 863cec96bb, objects absent), so whether the platform serves
  `GET /api/v1/leaderboard/:category` is unknown.
- The fleet's external launcher ("already runs agents through `ah`").
- Runtime behaviour. Nothing was built or run, per light mode. Each issue carries a reproduction
  to run.
- Whether `AgentChoiceRequest.settings` can carry effort per slot, and how `ah session children`
  recurses into reviewer rows.
- Claims needing whole-history search (for example Decision 7's "1,562-line spec").
- arXiv metadata of the Literature references (no network).
