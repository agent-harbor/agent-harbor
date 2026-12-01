<!-- cspell:disable -->

## 2026-11-29 The unconfirmed-issue bound cannot hold for a tracker that already has 190 provisional records

- Where: session brief, Job C ("no more than 10 unconfirmed issues for this project in total"); guides/campaign.md §1 item 7 ("They count against your bounds"); guides/Provisional-Issues.md §"Keep filing behind confirmation".
- What happened: `reprobuild-pm/issues/` already holds 189 records with `Status | provisional`. Read literally, the bound was exceeded before the batch began and nothing could be filed. Earlier batches (rb-b3, rb-b4, rb-b5, rbx-b2) filed anyway. I read the bound as the per-batch `cap: 10` in candidates.json; this batch filed 2 new records.
- Expected: the brief and campaign.md say whether the bound counts the tracker's whole backlog or only the campaign's own records, and what to do when the backlog predates the campaign.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: the manager settles the reading; campaign.md §1 item 7 names the scope of the count.

## 2026-11-29 The project's lifecycle spells "demonstrated" as `confirmed`, not `open`

- Where: brief Job D ("move the record to `open`"); reprobuild-pm `Provisional-Issue-Lifecycle.md` §2 (statuses `provisional`, `confirmed`, `in-progress`).
- What happened: the tracker's own guide wins (Provisional-Issues.md §"Trackers and filing guides with their own shape"). The probe-demonstrated record was filed `confirmed`. The two gap records with a measured comparison were filed `open`, the tracker's ordinary status for a measured defect (179 records use it).
- Expected: the brief uses the tracker's spelling, or says "the tracker's demonstrated status".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none needed if the brief is generated per project.

## 2026-11-29 "At most two sub-agents" read as two at a time, one fresh checker per finding

- Where: brief Job B and Rules ("Cap sub-agent forks at two"); guides/check.md (one claim per check; a checker that sees another finding is not independent).
- What happened: two checkers in total could not each check five findings and stay independent (each would see the others). I ran one fresh checker per finding, at most two at a time, nine in all (the clear duplicate #9 was not sent).
- Expected: the brief says whether the cap is on concurrency or on the total.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: state "at most two concurrently".

## 2026-11-29 Archive search in a blob-less clone stalls unless rename detection is off

- Where: guides/Recording-Issues.md §"Searching the archive"; brief Job A ("Clone with FULL history, for example `git clone --filter=blob:none`").
- What happened: `git log --diff-filter=D --name-only -- issues/` in a `--filter=blob:none` clone ran past 120 s and had to be stopped: rename detection fetches the deleted blobs one by one. `--no-renames` gave the same listing (1857 deleted paths) in seconds. Likewise `git grep <ref>` over a partial clone fetches every blob and stalled.
- Expected: the guide's archive-search commands pass `--no-renames` and warn that `git grep`/`git log -S` in a partial clone fetch blobs.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add `--no-renames` to the documented command.

## 2026-11-29 Stale text that the code already settles: file an issue or fix directly?

- Where: brief Job C ("File what holds") and Job E (spec edits only for findings `open` after D); guides/Provisional-Issues.md ("Stale text that needs no decision, because the code or a dated decision already settles it, is corrected directly ... It needs no issue"); reprobuild-pm Provisional-Issue-Lifecycle.md §2.1 table ("fix the text directly; the issue closes in the fixing commit").
- What happened: findings #7 (store write protocol, settled by `publishStagedPrefix` on reprobuild `agents`) and #8 (workspace-lock gate, settled by the owner-decided Unified-Locking §14.1) were stale text. I followed the guides: corrected the specs directly, filed no issue for #7, and filed only the remaining implementation gap for #8.
- Expected: the brief's C/E order makes an exception for stale text, as both guides do.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: the brief names the stale-text path.

## 2026-11-29 Spec-Writing.md and Milestones-Files.md named by the brief do not exist in reprobuild-pm

- Where: brief Job E ("the repository's `specs/Spec-Writing.md`", "`specs/Milestones-Files.md`").
- What happened: reprobuild-pm has `spec/`, not `specs/`, and neither file exists there; its milestone plans are `milestones/*.milestones.org`. I used `guides/Spec-Driven-Development.md` and the repository's own conventions. No plan was needed (gaps were filed as issues).
- Expected: the brief names files that exist in the target repository, or says to use them only where present.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: none.

## 2026-11-29 candidates.json titles of the test-design cluster are section headings

- Where: candidates.json `file_first` entries of `rb-test-and-benchmark-designs` (`title` field).
- What happened: the `title` is the heading's tail, e.g. "Reprobuild-Dotfiles-Replacement.md` — “Pre-Flight”, …", not the finding's title; the reviewer's answers had no title line for that cluster. I left the title out of those checkers' prompts.
- Expected: the extractor gives each finding a one-line title, or leaves it empty.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: fix the candidate extractor.

## 2026-11-29 markdownlint-cli2 on one file still lints the whole repository

- Where: reprobuild-pm `.markdownlint-cli2.yaml` (has `globs`); checking a single record.
- What happened: `markdownlint-cli2 <file>` added the config's `**/*.md` globs and reported pre-existing errors in unrelated files (exit 1). I filtered its output to the records' own paths; none had a finding. `typos` passed on every file.
- Expected: a documented way to lint one record (`--no-globs`, or a `just lint-md-file`).
- Category: environment
- Project-agnostic? no
- Follow-up: none.
