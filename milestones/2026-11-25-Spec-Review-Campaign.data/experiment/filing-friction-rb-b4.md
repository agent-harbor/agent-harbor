<!-- cspell:disable -->

# Friction notes, batch rb-b4

## 2026-11-28 The bound "10 unconfirmed issues for this project in total" has no counting rule

- Where: campaign brief, job C ("no more than 10 unconfirmed issues for this project in total"); guides/campaign.md §1 step 7 ("Count the tracker's provisional issues that wait for a test ... They count against your bounds").
- What happened: `reprobuild-pm/issues/` already holds ~176 records whose Status starts with `provisional`, nearly all from the 2026-11-12 review. Read literally, the bound is exceeded before this batch starts and nothing could be filed. Earlier batches of the same campaign (rb-b3, rb-cli-surface, rbx-b1) filed provisional records on 2026-11-28, so they evidently counted only this campaign's records.
- Expected: the brief or campaign.md says whose provisional records count (the whole tracker, this campaign, or this batch), and whether `awaiting decision` records count against the test bound or only the decision bound.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I counted the campaign's own unconfirmed records for reprobuild-specs filed 2026-11-28 (Source names the spec-review / deep-think campaign, Status `provisional`): 6 (rb-b3: 4, rb-cli-surface: 1, rbx-b1 peer cache: 1). That leaves 4 provisional places for this batch. Records confirmed by a comparison over the documents (`confirmed`) do not count.

## 2026-11-28 The tracker spells the demonstrated state `confirmed`, the brief says `open`

- Where: brief job D ("move the record to `open`"); reprobuild-pm `Provisional-Issue-Lifecycle.md` §2 (`provisional` -> `confirmed` -> `in-progress`).
- What happened: the project's own lifecycle has no `open` step after `provisional`; its demonstrated state is `confirmed`. Provisional-Issues.md §"Trackers and filing guides with their own shape" says the project's guide wins on spelling.
- Expected: the brief uses the tracker's word or says "open, or the tracker's name for it".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: records demonstrated by a comparison are written `confirmed`, as rb-b3 did.

## 2026-11-28 "At most two checkers" and "never other findings" together mean ten fresh agents

- Where: brief job B; rules ("Cap sub-agent forks at two").
- What happened: ten findings, each checker to see only its own finding, at most two sub-agents. Reusing one agent for several findings would show it the others. I ran fresh agents one finding each, never more than two at a time.
- Expected: the brief says whether "two" bounds concurrency or the total.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-28 No `specs/Spec-Writing.md` in the specifications repository

- Where: brief job E ("read `ah-lib/guides/Spec-Driven-Development.md` and the repository's `specs/Spec-Writing.md` first").
- What happened: reprobuild-pm has `spec/` (singular) and no Spec-Writing document under any name (`git ls-files | grep -i writing` finds none). The nearest rules are `metacraft-dev-guidelines/policies/documentation-conventions.md` and the copy of Spec-Driven-Development.md in `guides/`.
- Expected: the brief names the file only for repositories that have one, or says what to read where it is missing.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: followed Spec-Driven-Development.md ("Specs describe target reality, not history").

## 2026-11-28 A below-the-bar finding that holds has no place in jobs C to E

- Where: brief job E ("only for findings that are `open` after D"); Provisional-Issues.md §"Check it before you file it" ("A finding below the bar is fixed directly when you are certain and the document is yours to change").
- What happened: finding 4 (the home lifecycle decision table never compares desired state for a recorded binding) held word for word but the checker put it below the bar, because surrounding text and the code make the intended update clear. The brief would leave it unfiled and unfixed; the guide says fix it directly. I read the code (it implements the three-way decision) and made the correction as one spec commit, with no issue.
- Expected: the brief says what happens to a finding that holds below the bar.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager to confirm the direct correction was wanted.

## 2026-11-28 Four of ten findings, and half of a fifth, were already on file

- Where: candidates.json `file_first`; brief job B (check each finding; the duplicate search comes before filing, after the check).
- What happened: findings 1, 2, 3, 8 and the reclamation half of 9 were already recorded (four as provisional records awaiting an owner decision since 2026-11-12, one open since 2026-10-04), and the cited spec passages for 2 and 8 link those records themselves. Checking them cost five checker runs that a grep of `issues/` would have saved.
- Expected: the batch generator, or campaign.md §3 step 2.1, searches the tracker before a candidate goes to a checker, and the bundle shows the reviewer which findings are already on file.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: run the duplicate search before dispatching checkers in later batches.

## 2026-11-28 `ah lint` does not apply to this tracker

- Where: brief job C ("run `ah lint` on `.org` records").
- What happened: reprobuild-pm records are Markdown with a header table (Provisional-Issue-Lifecycle.md §3), not `.org`, so `ah lint` was not run. `markdownlint-cli2` and `lychee` (the repository's `just lint-md` / `just lint-links`) are not installed on this host and the clone has no managed hooks; I checked every relative link in the new and changed records by hand (all resolve).
- Expected: the brief names the tracker's own lint for Markdown trackers.
- Category: environment
- Project-agnostic? no
- Follow-up: someone with the dev shell runs `just lint-md lint-links` over the 9 records.
