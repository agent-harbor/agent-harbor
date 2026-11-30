<!-- cspell:disable -->

# Friction notes, rb-b3 (reprobuild-specs)

## 2026-11-28 The tracker's lifecycle calls the demonstrated state `confirmed`, the task and the guide call it `open`

- Where: task stage D ("move the record to `open`"); `guides/Provisional-Issues.md` § "The lifecycle"; `reprobuild-pm/Provisional-Issue-Lifecycle.md` §2.
- What happened: reprobuild-pm's own lifecycle has `provisional` → `confirmed` → `in-progress`; `open` there is the status of an issue measured at filing. The guide says a project's own guide wins.
- Expected: the task to name the state by the tracker's own spelling, or to say "the demonstrated state".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: used `confirmed` in records (the tracker's word), and count it as "moved to open" in the report.

## 2026-11-28 "No more than 10 unconfirmed issues for this project in total" cannot be read literally

- Where: task stage C bound; `guides/Provisional-Issues.md` § "Keep filing behind confirmation".
- What happened: `reprobuild-pm/issues/` already holds about 173 records whose Status is `provisional` (from earlier reviews), so the literal bound is exceeded before the batch starts and nothing could be filed.
- Expected: the bound to say whether it counts the tracker's whole backlog or only this campaign's records.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: read it as this campaign's unconfirmed records for the project (at most 10, the size of `file_first`). Operator to decide whether the tracker's existing backlog should have stopped the batch.

## 2026-11-28 The record format and spec guides the task names live at other paths

- Where: task stage E ("`ah-lib/guides/Spec-Driven-Development.md` and the repository's `specs/Spec-Writing.md`", "`specs/Milestones-Files.md`").
- What happened: reprobuild-pm keeps specs under `spec/` and has no `Spec-Writing.md` or `Milestones-Files.md`; both are in agent-harbor (`specs/Spec-Writing.md`, `ah-lib/specs/Milestones-Files.md`). The tracker's records are Markdown with a header table, not `.org`, so `ah lint` (for `.org` records) does not apply.
- Expected: the task to say "the repository's spec-writing guide, if any" and to name the record format per tracker.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: followed the tracker's Markdown shape (`Provisional-Issue-Lifecycle.md` §3) and the agent-harbor guides.

## 2026-11-28 `git log --diff-filter=D` over a blob-less clone is slow with rename detection on

- Where: `guides/Recording-Issues.md` § "Searching the archive", first ledger command.
- What happened: with `--filter=blob:none`, `git log --diff-filter=D --name-only -- issues/` fetches blobs lazily for rename detection and took over two minutes on this tracker (1053 open records, ~1900 deleted paths). `--no-renames` returns in seconds.
- Expected: the guide to suggest `--no-renames` for a partial clone (the cost is that a file deleted in the commit that renamed it shows under its old name, which the guide already warns about).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none needed beyond the guide line.

## 2026-11-28 Stage D's "a comparison demonstrates it" and the tracker's lifecycle disagree on what confirms a contradiction

- Where: task stage D; `reprobuild-pm/Provisional-Issue-Lifecycle.md` §2.1 (table "What counts as an adversarial test") and step 4.
- What happened: the tracker confirms "two specs disagree and nothing is implemented yet" with a committed gate under `tools/`, and "the spec and the code disagree" with a behaviour test held to whichever statement governs, which first needs a recorded decision. The task says a comparison over the documents, run and quoted in the record, moves it to open. The hybrid record (implemented code, open owner decision) and the Package-Model record (partly implemented) fall between the two.
- Expected: one rule. Either a quoted run of a comparison counts as the confirmation of a text contradiction, or the comparison must be committed as a gate.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: followed the task. Both records say `confirmed — by a comparison over the documents`, embed the comparison script and its output, and say that the behaviour test is still owed (and, for hybrid, still waits on the owner decision). Operator to decide whether that should be committed as a gate.

## 2026-11-28 A two-checker cap means five claims per checker

- Where: task stage B ("at most two sub-agents"); `guides/check.md` ("It is a check of one claim … about thirty tool calls").
- What happened: ten findings and two checkers, so each checker took five claims (one per cluster), at 35 and 57 tool calls. That is within thirty per claim, but the claims of one checker are no longer independent of each other: what it read for one claim informs the next.
- Expected: the guide to say whether batching claims in one checker is acceptable, or the cap to be per claim in flight.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: grouped by cluster, so each checker's claims share documents rather than reasoning.

## 2026-11-28 `markdownlint-cli2 <files>` lints the whole repository in reprobuild-pm

- Where: `reprobuild-pm` `just lint-md` / `.markdownlint-cli2` configuration.
- What happened: passing file arguments still linted 1684 files (the config's `globs` are added to the arguments), with 54 errors in records other sessions filed. Checking a new record means filtering the output by file name.
- Expected: a recipe that lints the changed files only, or a clean baseline.
- Category: tool-defect
- Project-agnostic? no
- Follow-up: filtered; none of the 54 errors is in a file this batch touched.

## 2026-11-28 A blob-less checkout cannot answer "who calls this?" with `git grep`

- Where: `guides/check.md` step 2 ("code that handles the case"); checker A's search for callers of `evaluateValidates`.
- What happened: the checker's `git grep` in a `--filter=blob:none` clone printed nothing, not even the defining file, and it reported the search as inconclusive. A sparse checkout of `*.nim` settled it in seconds.
- Expected: the checker brief to say: in a partial clone, search a checked-out tree (sparse checkout), not `git grep` over a revision.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none beyond the guide line.
