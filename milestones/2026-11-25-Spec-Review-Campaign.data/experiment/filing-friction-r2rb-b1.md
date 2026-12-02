<!-- cspell:disable -->

# Friction notes: batch r2rb-b1

## 2026-11-29 The provisional bound has no counting rule, and the tracker is far over it

- Where: task prompt stage C ("no more than 10 unconfirmed issues for this project in total"); guides/Provisional-Issues.md § "Keep filing behind confirmation".
- What happened: reprobuild-pm `issues/` holds about 215 records whose Status starts `provisional`. Counted literally, nothing can be filed. The sibling batch rbx-b5 met the same question.
- Expected: the bound names what it counts (records of this campaign, of this batch, or of the tracker).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: counted only the records this batch files (at most 10 by construction), as rbx-b5 did.

## 2026-11-29 The project name "reprobuild-specs" is the old name of the tracker

- Where: task prompt ("project `reprobuild-specs`"); bundle provenance header (`m_dev_reprobuild-specs_origin.git`).
- What happened: the repository was renamed `reprobuild-pm`; every cited document is there. precedent/filing-report-reprobuild.md settles it, but a fresh session has to find that.
- Expected: the batch prompt names the current repository and its URL.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: none needed beyond the prompt generator using the current name.

## 2026-11-29 Three file_first findings arrive with empty fields

- Where: candidates.json, file_first entries 2, 8 and 9 (`fields: {}`).
- What happened: the checker must be given the finding's problem, trigger and fix, but the candidate carries only a title. The text had to be copied from answers/<cluster>.md, which the checker may not see; I copied only the finding's own paragraphs.
- Expected: the candidate extractor fills `fields` for every finding (the answers use `**Problem.**`, `**Trigger.**`/`**Scenario.**`, `**Fix.**` as bold run-in paragraphs, which the extractor misses in some clusters).
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: fix the extractor's paragraph parser.

## 2026-11-29 The spec-writing guide the prompt names does not exist in this repository

- Where: task prompt stage E ("the repository's `specs/Spec-Writing.md`").
- What happened: reprobuild-pm has neither `specs/` nor `spec/Spec-Writing.md`. The nearest equivalent is `metacraft-dev-guidelines/policies/documentation-conventions.md`, together with `guides/Spec-Driven-Development.md`.
- Expected: the prompt names the file per project, or says what to read where there is none.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: used Spec-Driven-Development.md and the policy above.

## 2026-11-29 Most of the batch re-found records other batches extended earlier the same day

- Where: candidates.json file_first versus reprobuild-pm `issues/` (2026-11-28 and 2026-11-29 addenda by batches rb-b4, rb-b5, rb-b6, rb-b7).
- What happened: 6 of the 10 findings (F2, F3, F5, F7, F8, F10) duplicate open records. Four of those records already carried an addendum from another batch of this campaign, dated today or yesterday, for the same finding from the same cluster. Checking them cost two checker runs and produced nothing new for F2, F7, F8 and F10. Separately, F4 and F6 are one finding from two clusters.
- Expected: the batch builder drops, before the check, candidates whose cited documents already link an open record for the same claim (F3, F7 and F8 cite that record in the very section they quote), and merges same-claim candidates across clusters.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: a pre-check that greps the cited section for `issues/` links, and title or similarity dedup across clusters.

## 2026-11-29 The archive search is slow in a blob:none clone

- Where: guides/Provisional-Issues.md § "Before a review starts" (full-history clone); my `git log --diff-filter=D --name-only -- issues/` in a fresh `--filter=blob:none` clone.
- What happened: the command took more than 120 s (it was moved to the background) on 11,056 commits. Listing names alone needs no blobs, but `-S`/`-G` content searches would fetch blobs one at a time. rbx-b5 reported the same.
- Expected: the guide says which archive searches are practical in a partial clone, or recommends a full clone of a tracker repository (small blobs).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: clone tracker repositories in full; use blob:none only for code repositories.

## 2026-11-29 A spec fix whose trade-off was an owner decision before

- Where: task prompt stage E ("only if you are confident").
- What happened: the confirmed F4/F6 gap has an obvious rule (the Nim provider's), but applied to every action it has a cold-build and CI cost. The owner previously chose performance over soundness for the default policy (Caching-Architecture "Known Limit", owner decision 2026-09-04). I drafted the edit, then reverted it before committing, and put the proposed wording in the record.
- Expected: the prompt could say that a fix trading performance against a correctness guarantee the owner has ruled on before is an owner decision, not an agent's edit.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.
