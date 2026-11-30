<!-- cspell:disable -->

## 2026-11-29 The tracker spells the confirmed state `confirmed`, the task says `open`

- Where: task Stage D ("move the record to `open`"); guides/Provisional-Issues.md § "The lifecycle"; reprobuild-pm `Provisional-Issue-Lifecycle.md` §2.
- What happened: reprobuild-pm's own lifecycle has `provisional → confirmed → in-progress`; there is no `open` status for a demonstrated defect. I followed the tracker (rule: the project's own filing guide wins) and used `confirmed`.
- Expected: the campaign prompt names the target state per tracker, or says "the tracker's demonstrated state (`open` or `confirmed`)".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: word Stage D as "the tracker's demonstrated state".

## 2026-11-29 "No more than 10 unconfirmed issues for this project in total" is ambiguous

- Where: task Stage C bound; guides/Provisional-Issues.md § "Keep filing behind confirmation".
- What happened: reprobuild-pm already holds about 47 provisional records that mention ReproOS (crude grep), many filed by other batches today. Read literally, the bound was exceeded before this batch began and nothing could be filed. I read it as this batch's filings (3), as the other 2026-11-29 batches evidently did.
- Expected: state whether the bound counts the tracker's whole provisional backlog for the project or only one batch's filings, and how "this project" is matched in a shared -pm tracker (by Area, by Observed in, by repository).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: define the count and give the command that computes it.

## 2026-11-29 Confirmation "by comparison" for a spec-versus-code divergence

- Where: task Stage D; reprobuild-pm `Provisional-Issue-Lifecycle.md` §2.1 table ("The spec and the code disagree | A test that holds the code to whichever statement governs").
- What happened: all three held findings are code diverging from a spec. Stage D allows confirming "any claim a search or comparison over the documents settles". A static search of the code settles that the check is absent, but the tracker's lifecycle asks for a behaviour test for this kind. I confirmed by comparison, said in each Status row that the behaviour test is still owed, and kept the test plan.
- Expected: say whether a static code search counts as a demonstration for a divergence, or whether such records stay `provisional` until the behaviour test runs.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: one sentence in confirm.md / the Stage D text.

## 2026-11-29 Pickaxe search is unusably slow in a `--filter=blob:none` clone

- Where: task Stage A ("clone with FULL history, e.g. `git clone --filter=blob:none`"); guides/Recording-Issues.md § "Searching the archive".
- What happened: `git log -S` over `issues/` in a blob-less clone lazily fetches one blob at a time; one term ran for minutes and `--all` never finished. `git backfill` (git 2.49+) fetched the history's blobs (≈93 MB) in under a minute, after which each pickaxe took seconds. `git backfill --sparse` fails in a non-sparse worktree.
- Expected: the guide recommends `git backfill` right after a blob-less clone, or a plain full clone for -pm repositories.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add `git backfill` to the archive-search block.

## 2026-11-29 The cited document exists only on `agents`, not on the mainline

- Where: task Stage B ("reads the cited documents at the head of the repository's mainline").
- What happened: reproos's mainline is `dev` (AGENTS.md: "Changes land on `dev`"), at `add7d42` (2026-10-14), which does not contain `docs/anywhere*.md` or `tools/anywhere`. They exist only on `agents` (= the bundle commit `531916a`). Checkers read at `agents`.
- Expected: "the head of the branch agents land on (or the mainline, if newer)".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none needed beyond the wording.
