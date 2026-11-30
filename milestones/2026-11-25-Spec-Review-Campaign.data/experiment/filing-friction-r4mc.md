<!-- cspell:disable -->

# Friction notes r4mc

## 2026-11-29 The bound of 10 unconfirmed issues was already exceeded before the batch began

- Where: brief, Stage C bound; guides/Provisional-Issues.md § Keep filing behind confirmation.
- What happened: metacraft-pm held 11 provisional records about its own documents at 33c4301 (8 waiting for a test, 3 `provisional (awaiting decision)`), plus more for other repositories (dev-guidelines, devops-modules, io-mon). The brief says "unconfirmed issues for this project in total"; the guide bounds "waiting for a test" and bounds questions separately, more tightly. Under either reading no new provisional record could be filed, so four findings that held (F5, F8, F9, F10) went to ledger-waiting.json. r2mc-b1 had the same ambiguity and counted only "waiting for a test" (5 then).
- Expected: one counting rule (which statuses, which repositories' documents) stated in the brief or the guide, and a note in the brief when the bound is already reached, so a batch is not spent checking findings that cannot be filed.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: define the count in Provisional-Issues.md (status set and "project" = the documents' repository); let the manager skip or shrink a batch whose project is at the bound.

## 2026-11-29 Stage C says "file as provisional" while Stage D and the guide file a comparison-settled finding open

- Where: brief Stages C/D; guides/Provisional-Issues.md § Check it before you file it, step 1.
- What happened: F1 and F4 were settled by a grep over the documents before filing. The guide says such a finding is filed `open` directly; the brief describes a provisional commit followed by a move to open (r2mc-b1 did two commits). I filed each in one commit as `open` and say so here.
- Expected: the brief to accept "filed open after a comparison" as equivalent to provisional-then-open.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: reword Stage C/D.

## 2026-11-29 Closing a record in the spec commit: `git commit --only` keeps a file that was only removed from the index

- Where: Stage E, closing the F1 record in the commit that fixes the spec (Provisional-Issues.md "closed in the commit that makes it").
- What happened: `git rm --cached <record>` then `git commit --only -- <spec> <record>` committed only the spec; `--only` takes the working-tree state, where the file still existed. Amended the unpushed commit after `git rm <record>`.
- Expected: the guide's path-limited-commit rule to mention that a deletion must be `git rm` (working tree too) before `--only`.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: one sentence in Recording-Issues.md § closure.

## 2026-11-29 Duplicate search by `git log -S` is very slow in a blobless clone

- Where: Stage A, "search open and resolved issues", with the required `--filter=blob:none` clone.
- What happened: `git log -S<term> -- issues/` fetched each missing blob lazily, one round trip at a time; eleven terms took several minutes. `git backfill` (git 2.49+) fetched the remaining blobs for issues/ in one batch, after which the search is instant.
- Expected: the guide to recommend `git backfill` (or `--filter=blob:none` plus a sparse backfill of `issues/`) before the archive search.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add to Recording-Issues.md § Searching the archive.

## 2026-11-29 Spec-lag findings whose fix touches a parameter-ratification process are not safely editable by an agent

- Where: Stage E, case "spec behind the code", F7.
- What happened: schema.md records owner decisions of 2026-09-28 (last-touch tiebreak, 12-month window, existing customers not eligible), while schema.md's own tiebreak paragraph and conflict table, partner-finance.md § Parameters Pending External Input, and partner-program-mechanics.md Open Questions still call them undecided or keep `provisional` values. partner-finance.md keeps the provisional value beside the owner decision on purpose ("`manual_approval_required` (the provisional value) or `not_eligible` (the owner's 2026-09-28 decision)"), which suggests a ratification step I could not identify. I made no edit and proposed one.
- Expected: the brief or Spec-Driven-Development.md to say whether a dated owner decision recorded in one spec is authority enough for an agent to update the provisional parameter tables elsewhere.
- Category: spec-gap
- Project-agnostic? no
- Follow-up: owner to state the parameter ratification rule in metacraft-back-office-database.md § The parameters.

## 2026-11-29 The repository has no specs/Spec-Writing.md and no Milestones-Files.md, and the Markdown linters are not installed

- Where: Stage E reading list; metacraft-pm `just check`.
- What happened: as in r2mc-b1, metacraft-pm has neither `specs/Spec-Writing.md` nor `specs/Milestones-Files.md`; I followed guides/Spec-Driven-Development.md and AGENTS.md. `markdownlint-cli2`, `cspell` and `lychee` are not on PATH, so `just check` could not run; `ah lint` does not apply to these Markdown records.
- Expected: the brief to name the substitute guide and the check that does run for this repository.
- Category: environment
- Project-agnostic? no
- Follow-up: none from this batch.
