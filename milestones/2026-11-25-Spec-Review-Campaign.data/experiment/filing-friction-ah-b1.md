<!-- cspell:disable -->

## 2026-11-28 "At most two sub-agents" versus "never other findings" for ten findings

- Where: campaign task, Stage B; guides/check.md; Provisional-Issues.md § "Keep filing behind confirmation"
- What happened: The task caps checkers at two sub-agents but also says each checker is given only its finding's text, never other findings. Ten findings and two long-lived checkers cannot satisfy both: a reused checker carries the earlier findings in its context.
- Expected: The cap stated as concurrency ("at most two checkers running at once, one fresh checker per finding") or as a total.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I read it as concurrency: one fresh sub-agent per finding, two at a time, each in one of two dedicated worktrees.

## 2026-11-28 The unconfirmed-issue bound does not say whether existing provisional records count

- Where: campaign task, Stage C ("no more than 10 unconfirmed issues for this project in total"); Provisional-Issues.md § "Bound the backlog"
- What happened: agent-harbor `issues/` already holds 4 `provisional` records filed by other sessions. The guide says "a limit on the provisional issues a project has waiting for a test", which counts them; the task wording "in total" agrees but neither says so in terms.
- Expected: An explicit statement that the bound counts every provisional record in the tracker, whoever filed it, and whether `provisional (awaiting decision)` records count against it or against the tighter question bound.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: I counted the existing 4, leaving room for 6 new provisional records.

## 2026-11-28 `ah lint` rejects the `provisional` status the guides require

- Where: Stage C ("run `ah lint` on `.org` records"); ah 0.6.17-dev; ah-lib/specs/Issue-Files.md § "Planned Changes" > "☐ The `provisional` state"
- What happened: Every new record fails `ah lint` with "Invalid :status: 'provisional'; the closed vocabulary is filed, open, in_progress". The four provisional records already in agent-harbor `issues/` fail the same way. With the status substituted to `open` in a scratch copy, all six records lint clean.
- Expected: The linter's vocabulary (`ISSUE_STATUS_VALUES` in crates/ah-cli/src/lint/rules.rs) admits `provisional` before campaigns are told to file provisional records and lint them, or the task says which lint error is expected.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: Filed anyway, as the existing provisional records were; the lint result is in the report. The planned change is already recorded in Issue-Files.md.

## 2026-11-28 `repro check` cannot run in a standalone clone made for filing

- Where: Stage C ("product repositories: the `agents` branch, `repro check` as the pre-push gate"); precedent/filing-report-ah-platform.md
- What happened: In a fresh `--filter=blob:none` clone outside the workspace, `repro check --mode pre-push` exits 2: "push target is not the manifest-agreed remote", and repro.nim cannot compile because the sibling checkout `reprobuild-llm-agent-packages` is missing. The clone has no hook installed, so nothing was bypassed; the push of docs-only `issues/` commits was a plain fast-forward, as in the precedent.
- Expected: The task says whether filing clones must sit inside a repro workspace (and how to make one cheaply), or that docs-only `issues/` pushes from a standalone clone are exempt.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: The report states the gate did not run and why.

## 2026-11-28 Design-level findings have no cheap comparison to move them to `open`

- Where: Stage D; Provisional-Issues.md § "Findings with no behaviour behind them"
- What happened: All ten findings of this batch were CRITICAL security/design claims. None is a cross-reference, registry, or constant mismatch that a search settles. Five held findings need an attack-shaped test against running software (out of scope on this host); one (login mail) is a semantic contradiction between two documents that no program can detect, filed `provisional (awaiting decision)`. Stage D moved nothing to `open`, so Stage E had nothing to edit.
- Expected: The batch selection (or the task) anticipates that a rank-ordered top 10 of a security review will be almost all design findings, and says whether stage E may act on reader-upheld design findings (it currently may not).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: The proposed spec amendments are in the report for the operator.

## 2026-11-28 Checker sub-agents reported "waiting on its own background work"

- Where: Stage B, checker sub-agents (general-purpose) for findings 5 and 6
- What happened: Two checkers returned their JSON and were reported as still having background work running (a `git grep` over a blob:none clone fetching blobs on demand, which is slow). They finished on their own later. My own `git grep` over `crates/ah-rest-server/tests` in the same kind of clone also outran 120 s and had to be stopped.
- Expected: The checker prompt warns that a blob:none clone fetches every blob a tree-wide `git grep` touches, and suggests path-limited reads with `git show`.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: Later checker briefs said "Do not leave background processes running".
