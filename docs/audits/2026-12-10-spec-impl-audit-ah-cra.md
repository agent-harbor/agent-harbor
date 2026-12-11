# Spec-vs-implementation audit: specs/Code-Review-Agents (2026-12-10)

<!-- cspell:ignore CONTRA -->

Area `ah-cra`, session `audit-ah-cra`, managed by the audit manager.
Read-only code reading at `origin/agents` 0abed1535 → 70a2eb2ca (cited lines re-checked at the
filing tip; see each issue's `:observed_in:`). No builds or test runs. Cross-area de-dup through
the audit manager's ledger (area `ah-cra`).

## Layout facts every later auditor needs

- 20 of the 22 files in `specs/Code-Review-Agents/` are git symlinks (mode 120000) into
  `ah-lib/review-agents/`; only `Reviewer-Coordination.md` and `Review-Plans.md` are regular files.
  So spec and shipped prompt cannot drift; the defects are in the machinery around them.
- `composeReviewerPrompt` (`ah-lib/loops/review-prompts.ts`) appends the whole role file
  (front matter, Rationale, `## Configuration` TOML) to the harness; only `${output_file}` is substituted.
- `ah review` implementation: `crates/ah-cli/src/review/*.rs` (clap, invocation, merge, conflict)
  and the ah-lib loop `ah-lib/loops/review-fan-out.ts`, `review-gates.ts`, `review-isolation.ts`,
  `review-prompts.ts`. Reviewer registry duplicated in Rust (`invocation.rs`) and TS (`REVIEWER_PROMPTS`).

## Sections audited (6/6)

| Section | Specs                                                                                                     | OK  | DIFFERS | MISSING                | UNSPEC | CONTRA |
| ------- | --------------------------------------------------------------------------------------------------------- | --- | ------- | ---------------------- | ------ | ------ |
| s1      | Code-Review-Agents-Overview, Shared-Review-Harness                                                        | 23  | 7       | 3                      | 0      | 2      |
| s2      | Reviewer-Coordination (status Planned)                                                                    | 5   | 1       | 22 (planned, recorded) | 2      | 6      |
| s3      | Review-Plans (status Planned, RVB-AREQ16 proposed)                                                        | 9   | 1       | 13 (planned)           | 4      | 3      |
| s4      | Security, Security-{Auth,Access-Control,Execution-Boundaries,Injection,Secrets,Lifecycle}                 | 22  | 6       | 2                      | 3      | 7      |
| s5      | Accessibility, Architecture-Layering, Compatibility-Policy, Concurrency, Corner-Cases, Dependency-Hygiene | 6   | 8       | 7                      | 2      | 4      |
| s6      | Duplication-DRY, Goal-Adherence, Idioms-Conventions, Performance, Test-Integrity                          | 9   | 8       | 6                      | 3      | 3      |

Row counts are requirement rows per auditor before cross-section de-duplication.

## Issues filed (23, after merging 30 section drafts)

Each file carries spec and code `path:line@70a2eb2ca`, a reproduction or test idea, and a severity.

Totals: DIFFERS 9, MISSING 2, CONTRADICTS 12, UNSPECIFIED 0 filed (UNSPECIFIED items are listed below as notes).

| Issue                                                                                                                                                                                                                                                                                                                                          | Severity | Class               | Section     |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------- | ------------------- | ----------- |
| [`the-goal-adherence-reviewer-is-never-given-the-milestone-goals-its-prompt-says-it-receives`](../../issues/2026-12-10-the-goal-adherence-reviewer-is-never-given-the-milestone-goals-its-prompt-says-it-receives.org)                                                                                                                         | high     | MISSING             | s6          |
| [`a-reviewer-classified-warn-or-non-blocking-fails-the-review-run-on-any-blocking-issue-it-writes`](../../issues/2026-12-10-a-reviewer-classified-warn-or-non-blocking-fails-the-review-run-on-any-blocking-issue-it-writes.org)                                                                                                               | medium   | DIFFERS             | s1/s5/s6    |
| [`reviewer-prompt-placeholders-reach-the-reviewer-unrendered-and-the-code-review-config-sections-are-read-by-nothing`](../../issues/2026-12-10-reviewer-prompt-placeholders-reach-the-reviewer-unrendered-and-the-code-review-config-sections-are-read-by-nothing.org)                                                                         | medium   | MISSING             | s4/s5/s6    |
| [`review-on-pass-lands-and-pushes-a-multi-reviewer-merge-that-no-check-has-run-on`](../../issues/2026-12-10-review-on-pass-lands-and-pushes-a-multi-reviewer-merge-that-no-check-has-run-on.org)                                                                                                                                               | medium   | DIFFERS             | s1          |
| [`the-review-overview-documents-repository-specific-reviewers-and-ah-review-launch-that-do-not-exist`](../../issues/2026-12-10-the-review-overview-documents-repository-specific-reviewers-and-ah-review-launch-that-do-not-exist.org)                                                                                                         | medium   | CONTRADICTS/MISSING | s1          |
| [`the-security-reviewer-prompt-says-any-clear-vulnerability-fails-the-review-though-a-fixed-one-must-pass`](../../issues/2026-12-10-the-security-reviewer-prompt-says-any-clear-vulnerability-fails-the-review-though-a-fixed-one-must-pass.org)                                                                                               | medium   | CONTRADICTS         | s4          |
| [`the-security-verification-gate-is-a-keyword-match-that-accepts-no-automated-test-and-rejects-a-poc`](../../issues/2026-12-10-the-security-verification-gate-is-a-keyword-match-that-accepts-no-automated-test-and-rejects-a-poc.org)                                                                                                         | medium   | DIFFERS             | s4          |
| [`two-documents-describe-the-focused-security-reviewers-coverage-differently-from-their-prompts`](../../issues/2026-12-10-two-documents-describe-the-focused-security-reviewers-coverage-differently-from-their-prompts.org)                                                                                                                   | medium   | CONTRADICTS         | s4          |
| [`the-default-compatibility-reviewer-tells-every-project-it-is-unshipped-and-to-delete-its-legacy-code`](../../issues/2026-12-10-the-default-compatibility-reviewer-tells-every-project-it-is-unshipped-and-to-delete-its-legacy-code.org)                                                                                                     | medium   | CONTRADICTS         | s5          |
| [`reviewer-coordination-promises-every-reviewer-its-own-cow-workspace-but-ah-review-defaults-to-a-shared-in-place-checkout`](../../issues/2026-12-10-reviewer-coordination-promises-every-reviewer-its-own-cow-workspace-but-ah-review-defaults-to-a-shared-in-place-checkout.org)                                                             | medium   | CONTRADICTS         | s2          |
| [`coordination-measurement-still-requires-paired-same-subject-comparisons-that-rotation-cannot-produce`](../../issues/2026-12-10-coordination-measurement-still-requires-paired-same-subject-comparisons-that-rotation-cannot-produce.org)                                                                                                     | medium   | CONTRADICTS         | s2          |
| [`review-plans-cannot-express-todays-in-place-review-and-refuse-the-shared-checkout-mode-the-cli-and-long-horizon-specs-keep`](../../issues/2026-12-10-review-plans-cannot-express-todays-in-place-review-and-refuse-the-shared-checkout-mode-the-cli-and-long-horizon-specs-keep.org)                                                         | medium   | CONTRADICTS         | s3          |
| [`review-plans-say-ah-review-flags-resolve-through-the-configuration-chain-but-they-have-no-keys-and-their-clap-defaults-would-override-every-plan-entry`](../../issues/2026-12-10-review-plans-say-ah-review-flags-resolve-through-the-configuration-chain-but-they-have-no-keys-and-their-clap-defaults-would-override-every-plan-entry.org) | medium   | DIFFERS             | s3          |
| [`ah-reviews-default-reviewer-set-is-not-all-non-conditional-reviewers`](../../issues/2026-12-10-ah-reviews-default-reviewer-set-is-not-all-non-conditional-reviewers.org)                                                                                                                                                                     | low      | DIFFERS             | s1/s4/s5/s6 |
| [`long-horizon-code-review-config-names-reviewers-that-ah-review-does-not-know`](../../issues/2026-12-10-long-horizon-code-review-config-names-reviewers-that-ah-review-does-not-know.org)                                                                                                                                                     | low      | CONTRADICTS         | s4/s6       |
| [`the-security-reviewers-example-report-shows-a-fix-verification-the-security-gate-rejects`](../../issues/2026-12-10-the-security-reviewers-example-report-shows-a-fix-verification-the-security-gate-rejects.org)                                                                                                                             | low      | CONTRADICTS         | s4          |
| [`built-in-review-prompt-text-tells-security-reviewers-in-any-repository-to-cite-a-just-command`](../../issues/2026-12-10-built-in-review-prompt-text-tells-security-reviewers-in-any-repository-to-cite-a-just-command.org)                                                                                                                   | low      | DIFFERS             | s4          |
| [`the-default-dependency-hygiene-reviewer-is-told-to-use-a-search_web-tool-that-ah-review-does-not-provide`](../../issues/2026-12-10-the-default-dependency-hygiene-reviewer-is-told-to-use-a-search_web-tool-that-ah-review-does-not-provide.org)                                                                                             | low      | DIFFERS             | s5          |
| [`loop-driver-poc-describes-every-ah-lib-reviewer-to-its-coordinator-as-three-dashes`](../../issues/2026-12-10-loop-driver-poc-describes-every-ah-lib-reviewer-to-its-coordinator-as-three-dashes.org)                                                                                                                                         | low      | DIFFERS             | s5          |
| [`the-review-harness-tells-reviewers-to-push-submodule-commits-while-the-invocation-forbids-pushing`](../../issues/2026-12-10-the-review-harness-tells-reviewers-to-push-submodule-commits-while-the-invocation-forbids-pushing.org)                                                                                                           | low      | CONTRADICTS         | s1          |
| [`the-smart-conflict-resolver-sees-only-each-reviewers-summary-not-its-report`](../../issues/2026-12-10-the-smart-conflict-resolver-sees-only-each-reviewers-summary-not-its-report.org)                                                                                                                                                       | low      | DIFFERS             | s1          |
| [`review-plans-add-a-cel-when-condition-beside-review-agents-trigger-and-do-not-say-what-trigger-blocking-or-prompt-file-mean-in-a-plan`](../../issues/2026-12-10-review-plans-add-a-cel-when-condition-beside-review-agents-trigger-and-do-not-say-what-trigger-blocking-or-prompt-file-mean-in-a-plan.org)                                   | low      | CONTRADICTS         | s3          |
| [`review-bench-finding-records-carry-a-stage-name-but-review-plans-score-findings-by-executed-stage-position-including-repeat-iterations`](../../issues/2026-12-10-review-bench-finding-records-carry-a-stage-name-but-review-plans-score-findings-by-executed-stage-position-including-repeat-iterations.org)                                 | low      | CONTRADICTS         | s3          |

## Already recorded (not filed again)

- Reviewer-Coordination machinery (`--coordination`, `ah review bench`, `ah agent review claim…`,
  `review.claimed/confirmed`, Concurrent-Reviewers fragment, hidden model, bias metrics): spec status
  Planned; `specs/Adversarial-Review-Measurement.md` header; `specs/Review-Bench/Current-State.md` ("Concurrent reviewers do not know about each other").
- Review-Plans stages/CEL/`--plan`/`resolvePlan`/plan digest: spec status Planned.
- `[[review_agents]]` fields (model/blocking/prompt_file/trigger) not honoured by `ah review`:
  `specs/Review-Bench/Current-State.md`, `specs/Code-Review-Agents/Review-Plans.md` § today.
- Reviewer warnings not surfaced in the run report:
  `issues/2026-10-12-a-passing-reviewer-can-leave-execution-warnings-and-unapplied-fixes-without-an-actionable-run-report.org`.
- `ah review --working-copy` default documented three ways: `issues/2026-09-26-review-working-copy-default-documented-three-ways.org` (distinct from the in-place/CoW issue below).

## Noted, not filed (wording, cosmetic, or low impact)

- Goal-Adherence-Reviewer.md:52-54 paste artefact (`52:`, `53:` prefixes) reaches reviewers.
- Unbalanced/nested code fences in most reviewer files turn `## Configuration` into code; duplicate list numbering; Dependency-Hygiene duplicated bullets.
- Duplication front matter `blocking: warn` vs its config `blocking = false`.
- Overview § Design Principles names only security and test integrity as blocking (Goal Adherence also "Yes").
- Overview "Usage" carries a changelog paragraph about the removed `--parallel`; `last_updated` stale.
- Overview says the harness sets perf-vs-maintainability rules; the rule lives in Performance-Reviewer only.
- "direct foreground agent launchers" (Overview § Usage): reviewers are daemon SDK sessions.
- Test-Integrity allowed exceptions omit clock/random mocks that AI-Development-Guide permits.
- Architecture reviewer's fixes (`git mv`, crate splits) vs harness "local and focused" fixes.
- Harness "Potential Issue" vs security prompt "Needs Investigation".
- Example verifications in Accessibility/Corner-Cases are not automated (gate only covers security).
- UNSPECIFIED: `_`→`-` reviewer-name normalisation; explicit `--reviewers` run alphabetically, not in typed order;
  base+specialist prompt composition for focused security reviewers; Rust/TS reviewer tables with no parity test;
  `--reviewers security-suite` alias; claim-expiry/span-cap config keys unnamed (RC); hidden-model supervisor identity (RC);
  Review-Plans inter-stage merge branch/base/policies; repo-scope plans shadowing user plans; plans vs `ah implement --review-jobs`; per-reviewer model.
- Public docs: `apps/docs.agent-harbor.com/.../delegated-tasking/page.mdx` claims dependency-hygiene checks licenses;
  `.../long-horizon-tasks/page.mdx` documents an unread `[code_review]` table (covered by the placeholder issue).

## Could not check

- Runtime prompt bytes (`--dry-run --print-prompts`) and end-to-end exit codes: nothing was run.
- Whether any layer records files a session _read_ (Reviewer-Coordination claim push and pre-filter rely on it).
- Config loader handling of an unknown `[code_review.*]` table (ignore/warn/reject).
- Whether Claude reviewers keep WebSearch under network deny; whether the milestone-execution review round honours "Warn".
- `crates/ah-prompt-assembly` reviewer-role text; reachability of retired Rust review machinery.
- `git log -S` across the `issues/` archive hit the host's hang guard; the archive was searched by deleted-file names and `git grep` instead.
