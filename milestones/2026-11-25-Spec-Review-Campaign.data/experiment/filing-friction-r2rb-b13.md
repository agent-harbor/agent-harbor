<!-- cspell:disable -->

# Friction notes, batch r2rb-b13

## 2026-11-29 The batch re-reviews a cluster another batch filed from the same morning

- Where: campaign manager's batch selection; `candidates.json` cluster `runquota-shared-memory-transport`.
- What happened: batch rb-b8 reviewed the same cluster at reprobuild-pm `c40c09c3` and filed five records on 2026-11-29 between 04:14 and 04:27. This batch's bundle was cut at `f263a7e8` (06:35 the same day), and 7 of its 10 `file_first` findings are re-finds of those records or of older ones (2026-11-12 restart record, 2026-11-16 shm-queue ring record). Two checkers were spent re-checking known defects.
- Expected: the manager either skips a cluster whose previous review was filed less than N days ago, or hands the batch the list of records the previous review of the cluster produced, so that the checker budget goes to the findings that are new.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager: record per cluster the date and records of its last filing; exclude or pre-mark re-finds before a batch is dispatched.

## 2026-11-29 The bound on unconfirmed issues has no counting rule

- Where: task prompt Stage C ("no more than 10 unconfirmed issues for this project in total"); `guides/Provisional-Issues.md` § "Keep filing behind confirmation".
- What happened: `reprobuild-pm/issues/` already holds 215 records whose status starts `provisional` (55 of them from spec-review campaigns). Read literally, the bound forbids filing anything. Batch r2rb-b1 raised the same point.
- Expected: the bound says what it counts: this batch's new records, the campaign's, or the tracker's.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I counted only this batch's new provisional records against the bound of 10, as r2rb-b1 did.

## 2026-11-29 The repository has no `specs/Spec-Writing.md`

- Where: task prompt Stage E ("read `ah-lib/guides/Spec-Driven-Development.md` and the repository's `specs/Spec-Writing.md` first").
- What happened: `reprobuild-pm` keeps its specifications in `spec/` and has no `Spec-Writing.md` anywhere in the tree. I followed the guide copy in `guides/Spec-Driven-Development.md` and the repository's `AGENTS.md`.
- Expected: the prompt names the spec-writing guide per project, or says what to use when a repository has none.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager: either add a pointer per project or drop the reference for repositories without one.

## 2026-11-29 A finding that a pending decision's option already resolves: new record or addendum?

- Where: `guides/Provisional-Issues.md` § "Findings with no behaviour behind them" ("File one issue per decision, not one per sentence") versus § "Check it before you file it" (duplicates).
- What happened: F8 (a dead role holder is never recovered when every engine parks without a deadline) is a different failure from the open lost-wake record, but the remedy in that record's option 1 (a mandatory bounded park) resolves it as well. I added it to that record as evidence rather than file a new issue.
- Expected: the guide says whether a distinct failure with the same fix decision is a new record or an addendum.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none from this session.
