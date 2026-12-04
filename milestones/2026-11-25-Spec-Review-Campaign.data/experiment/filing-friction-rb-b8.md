<!-- cspell:disable -->

# Friction notes, batch rb-b8 (reprobuild-specs)

## 2026-11-29 candidates.json carries no finding text

- Where: `candidates.json`, every entry of `file_first` (and `deferred`).
- What happened: `fields` is `{}` for all ten findings; only `heading`, `n`, `docs`, `title` are present. The task says each finding has Problem/Trigger/Fix there. I cut each finding's own section (`### n. ...` up to the next `###`) out of `answers/<cluster>.md` and stripped the rank and severity prefix, so each checker got its one finding's Problem/Scenario/Fix and nothing else of the answer.
- Expected: `fields` populated by the batch generator, so the filer never has to open the answers.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: fix the extractor that builds `candidates.json` (the answers use `**Problem.**` / `**Scenario.**` / `**Fix.**` paragraphs; it probably looks for other labels).

## 2026-11-29 "No more than 10 unconfirmed issues for this project in total" cannot hold as written

- Where: task rule C; `guides/Provisional-Issues.md` § "Keep filing behind confirmation".
- What happened: `reprobuild-pm/issues/` already holds well over 10 provisional records (a status-row count at `e3ce64f7` gives 190 records whose Status row starts `provisional`, from earlier reviews and other batches of this campaign). Read literally, the bound is already exceeded and nothing may be filed. `candidates.json` has `cap: 10`, equal to the size of `file_first`.
- Expected: the bound says whether it counts the tracker's whole provisional backlog, the campaign's, or the batch's.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I applied it per batch (at most 10 new unconfirmed records from rb-b8) and say so in the report. The manager should decide whether the tracker-wide backlog should have stopped filing.

## 2026-11-29 "At most two sub-agents" against "each checker given only the finding's text, never other findings"

- Where: task step B; `guides/check.md` ("one claim").
- What happened: two checkers for ten findings means each would see five findings, which the same step forbids. I read "two" as a concurrency cap and started a fresh checker per finding, at most two running at a time.
- Expected: the prompt says which: two concurrent, or two in total.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: state it as "at most two at a time, one per finding".

## 2026-11-29 The tracker's lifecycle spells the demonstrated state `confirmed`, not `open`, and its records are Markdown, not `.org`

- Where: task steps C/D ("move the record to `open`", "run `ah lint` on `.org` records"); `guides/Issue-Files.md`; `reprobuild-pm/Provisional-Issue-Lifecycle.md` §2.
- What happened: `reprobuild-pm` keeps Markdown records with a header table and the statuses `provisional` → `confirmed` → `in-progress`. `Provisional-Issues.md` § "Trackers and filing guides with their own shape" says the project's guide wins, so I used its shape and spelling. `ah lint` does not apply (no `.org` records).
- Expected: the batch prompt names the tracker's own spelling, or says "open (or the tracker's equivalent)".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none needed beyond the prompt wording; precedent `filing-report-reprobuild.md` already used the Markdown shape.

## 2026-11-29 The project name `reprobuild-specs` names a renamed repository

- Where: `candidates.json` `project`; bundle provenance `repository: ~/m/dev/reprobuild-specs`.
- What happened: the repository is `metacraft-labs/reprobuild-pm` (renamed 2026-10-02; precedent report). The path `~/m/dev/` does not exist on this host; the pool clone and `~/m/reprobuild-pm` do. Commit `c40c09c3` is in `reprobuild-pm` history.
- Expected: the bundle header names the repository by its current name and remote URL, not a host path.
- Category: environment
- Project-agnostic? no
- Follow-up: have the bundle generator record the remote URL.

## 2026-11-29 A checker's quote from code was not in the code

- Where: check of finding F3 (`guides/check.md` step 1 asks for quotes word for word, but only of the cited passages).
- What happened: the checker's `implemented` field quoted `tests/test_shm_lease_reclaim.nim` as saying "Two live clients, one slot: the state M5's per-slot serialisation exists to forbid." `git grep` at nim-shm-lease `dev` `22e3100` finds no such text. Its spec quotes were all verbatim. I replaced the code quote in the record with one I verified.
- Expected: `check.md` applies the word-for-word rule to everything the checker quotes, code included, or the filer is told to re-verify every quote, not only the cited ones.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: add to `check.md` step 1: "Quote code and tests the same way; give the file, the symbol and the commit."

## 2026-11-29 "Describe only the ideal design" against the project's own documentation convention

- Where: task step E; `metacraft-dev-guidelines/policies/documentation-conventions.md` § "Tracking Changes"; the task's pointer to "the repository's `specs/Spec-Writing.md`" and `specs/Milestones-Files.md`.
- What happened: `reprobuild-pm` has no `specs/Spec-Writing.md` or `specs/Milestones-Files.md` (it has `spec/`, and its milestone files are `.milestones.org` under `milestones/`). The convention it does follow says "The main body of each spec document always describes the _currently implemented_ state. Planned changes are kept in separate, clearly marked sections." The task asks for the ideal design only. The two disagree whenever the code lags the fix, which is the case for every finding here. `RunQuota-Shared-Memory-Structures.md` already follows the project's form (a "Structures Not Yet Built" section).
- Expected: the prompt says which convention governs in a repository whose own policy conflicts, or names the repository's real spec-writing guide.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I made no spec edit this batch (each candidate edit needed a design I was not confident in); the proposed amendments are in the report.
