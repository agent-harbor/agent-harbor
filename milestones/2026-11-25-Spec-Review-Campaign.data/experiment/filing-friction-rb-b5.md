<!-- cspell:disable -->

# Friction notes, batch rb-b5

## 2026-11-28 Locking-cluster candidates carry no finding text

- Where: `candidates.json`, `file_first`, the five `rb-locking-and-lock-files` entries.
- What happened: their `fields` object is empty; only the heading is present. The provider cluster's entries carry Problem/Scenario/Fix. To give checkers "only the finding's text" I extracted the finding's own section (Problem, Trigger, Fix) from `answers/rb-locking-and-lock-files.md` by its number, and passed nothing else from the answers.
- Expected: the candidate generator fills `fields` for every finding, whatever the labels the answer uses (`**Problem.**` with a period versus `**Problem:**` with a colon is the likely cause).
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: fix the field parser of the candidate generator for the `**Label.**` form.

## 2026-11-28 "No more than 10 unconfirmed issues for this project in total" cannot be met literally

- Where: task brief, stage C bound; `guides/Provisional-Issues.md`.
- What happened: `reprobuild-pm/issues/` already holds 181 records whose Status starts with `provisional` (count at `c55ad6d1`), several of them filed today by sibling batches. Read literally, the bound forbids any filing.
- Expected: the bound says whether it counts this batch's filings, this campaign's filings for the project, or every provisional record in the tracker.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I applied it per batch (at most 10 provisional records filed by rb-b5 and left unconfirmed).

## 2026-11-28 Status name after confirmation: `open` (brief) versus `confirmed` (tracker lifecycle)

- Where: task brief stage D ("move the record to `open`"); `reprobuild-pm/Provisional-Issue-Lifecycle.md` §2 (provisional -> confirmed by an adversarial test; editorial findings are confirmed by re-reading at head).
- What happened: the tracker's lifecycle has no `provisional -> open` transition; precedent (`filing-report-reprobuild.md`) and today's record `2026-11-28-a-certifying-repro-test-...` use `open` for findings demonstrated by a comparison of documents.
- Expected: one name for "demonstrated by comparing documents, behaviour not yet demonstrated".
- Category: guide-gap
- Project-agnostic? no
- Follow-up: followed precedent and the brief: `open`, with the comparison in Evidence.

## 2026-11-29 "Status says Proposed" conflicts with the tracker's status taxonomy

- Where: task brief stage E ("if the text carries a status, it says `Proposed`"); `reprobuild-pm/spec/Status-Taxonomy-And-Roadmap.md` §"Status Taxonomy" (a Status line's first words must be an implementation label; approval follows it), enforced by `tools/check_spec_status_lines_use_taxonomy.py`.
- What happened: four specs at `c55ad6d1` whose Status line begins with "Proposed" or "Approved" already fail that check. I wrote the label first and "that rule is Proposed … not yet approved" after it, which passes.
- Expected: the brief says "Proposed after the taxonomy label" for repositories with a status taxonomy.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: none needed for this batch; the four pre-existing violations are not mine and were not touched.

## 2026-11-29 `specs/Spec-Writing.md` does not exist in reprobuild-pm

- Where: task brief stage E ("read … the repository's `specs/Spec-Writing.md` first").
- What happened: reprobuild-pm has `spec/`, not `specs/`, and no Spec-Writing document; the nearest are `spec/Status-Taxonomy-And-Roadmap.md` and `Design-Review-Guide.md`. I used those and `guides/Spec-Driven-Development.md`.
- Expected: the brief names the per-repository writing guide, or says what to use when there is none.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 `git grep` in a `--filter=blob:none` clone fetches blobs one by one and stalls

- Where: stage B/D code checks against reprobuild `agents` (8490 paths).
- What happened: a path-limited `git grep` in the blobless clone ran past 300 s and was stopped (as was one checker's). `git ls-tree` is instant. I ran the grep on the existing full checkout `~/m/reprobuild` at its `origin/agents` (`30f88b48a2`, a few hours behind `54f59608f`) and say so in the records.
- Expected: the brief's clone advice (blob:none, never depth) notes that content search needs a full clone, or a `git sparse-checkout` of the searched directory.
- Category: environment
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 `ah lint` is not applicable to this tracker

- Where: task brief stage C ("run `ah lint` on `.org` records"); `guides/Issue-Files.md` (the `.org` shape).
- What happened: reprobuild-pm records are Markdown with a header table (precedent `filing-report-reprobuild.md`); no `.org` record was written, so `ah lint` was not run.
- Expected: as briefed; noted for completeness.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: none.
