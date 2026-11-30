<!-- cspell:disable -->

## 2026-11-28 The tracker spells the demonstrated state `confirmed`, the campaign prompt says `open`

- Where: task stage D ("move the record to `open`"); guides/Provisional-Issues.md § "The lifecycle"; reprobuild-pm/Provisional-Issue-Lifecycle.md §2.
- What happened: reprobuild-pm's own lifecycle (in effect from 2026-11-12) uses `provisional` → `confirmed` → `in-progress`; it has no `open` step for a demonstrated provisional finding. The generic guide says the project's own guide wins.
- Expected: the prompt to say "move it to the tracker's demonstrated state (`open` in Issue-Files, `confirmed` in reprobuild-pm)".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: used `confirmed` in reprobuild-pm records and reported them as "moved to open".

## 2026-11-28 "No more than 10 unconfirmed issues for this project in total" cannot hold in reprobuild-pm

- Where: task stage C bound; guides/Provisional-Issues.md § "Keep filing behind confirmation".
- What happened: reprobuild-pm/issues/ already holds well over 100 records whose Status starts `provisional` (first-row count at 826d4ca2: 63 "provisional — needs an owner…", 54 "provisional — needs an advers…", 22 "provisional — blocked on…"). Read literally, the bound is already exceeded and nothing could be filed.
- Expected: the bound stated per campaign/batch (it is `cap: 10` in candidates.json), or the project's existing backlog acknowledged.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: applied the bound to records filed by this batch (at most 10 new provisional).

## 2026-11-28 Check prompt has no slot for "the cited document describes a superseded design"

- Where: guides/check.md verdicts; guides/Provisional-Issues.md step 3 ("A finding that a plan lists as work still to do is not an issue").
- What happened: the from-source cluster's documents (recipes/bootstrap/\*/AUDIT.md) are M8-sim build contracts for a dinit+syslinux+musl image; ReproOS-MVP.milestones.org R6/R9/R10 replaced that path with glibc+systemd+initramfs ISO and marked the goal met, while R6 keeps the musl/dinit path "alternate". The AUDIT files carry no notice of this. The verdict scale (holds / holds in part / does not hold / already fixed) has no value for "true of a document the project moved past".
- Expected: a verdict or kind (`stale`) route that says what happens to findings against superseded text: fix the text, not file a defect.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: see report.

## 2026-11-28 Stage E names files the owning repository does not have

- Where: task stage E ("the repository's `specs/Spec-Writing.md`", "`specs/Milestones-Files.md`").
- What happened: reprobuild-pm has `spec/` (singular) and neither `Spec-Writing.md` nor `Milestones-Files.md` anywhere in the tree (searched with `find -iname`). Its plans are `milestones/*.milestones.org` in its own long-standing shape.
- Expected: the prompt to say "the repository's own spec-writing and plan conventions, if any", or the guide to name a fallback (ah-lib's Spec-Driven-Development.md).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: no spec was edited this batch (see report), so nothing depended on it.

## 2026-11-28 "Demonstrated by a search" fits a GAP awkwardly in a tracker whose `confirmed` means "an adversarial test fails"

- Where: task stage D; reprobuild-pm/Provisional-Issue-Lifecycle.md §2 (`confirmed` = "An adversarial test fails on the current code for the stated reason"), §2.1 table row "Two specs disagree and nothing is implemented yet → a repository gate in tools/".
- What happened: the ReachGoal finding is an absence ("nothing specifies requestId semantics"), settled by grep; the dinit finding is five text defects settled by grep and upstream source. Neither has an adversarial test. Marked `confirmed` with the search as the demonstration and the behaviour test stated as still owed, which stretches the local definition.
- Expected: the local lifecycle to name a search/lint as the confirmation for a spec-only GAP or MISTAKE, as the generic guide's "Findings with no behaviour behind them" does.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: operator may want the local lifecycle amended.

## 2026-11-28 `ah lint` step is moot for this tracker

- Where: task stage C ("run `ah lint` on `.org` records").
- What happened: reprobuild-pm records are Markdown (`issues/*.md`), no `.org` record was written; the repository has no hooks in a fresh clone and `markdownlint-cli2`/`typos` are not installed on this host, so no lint ran on the records.
- Expected: the prompt to name the tracker's own lint, or say none exists.
- Category: environment
- Project-agnostic? no
- Follow-up: none.

## 2026-11-28 A checker returned malformed JSON before correcting itself

- Where: guides/check.md "Required output".
- What happened: checker A's first array contained a bare string element and omitted `quotes_text`; it then printed a corrected array in the same answer. A machine reader taking the first block would have failed.
- Expected: the prompt could say "print exactly one JSON value; if you need to correct it, print only the corrected one".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: used the corrected array.
