<!-- cspell:disable -->

# Friction notes, batch ros-b1

## 2026-11-29 candidates.json carries no finding text

- Where: candidates.json `file_first[].fields`
- What happened: every `fields` object was `{}`. The Problem/Trigger/Fix text exists only in `answers/<cluster>.md`, which must not go to checkers. I split the answers file by `### N.` headings myself and gave each checker only its own section.
- Expected: `fields` populated with the finding's Problem, Trigger and Fix, so the session never needs to open the answers to brief a checker.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: fix the candidates extractor (gen step after `--deep-think`).

## 2026-11-29 The task says "move the record to open"; the tracker's vocabulary says `confirmed`

- Where: campaign prompt stage D; reprobuild-pm `Provisional-Issue-Lifecycle.md` §2; guides/Provisional-Issues.md "The lifecycle"
- What happened: ah-lib's guide uses `provisional -> open`; reprobuild-pm's own lifecycle uses `provisional -> confirmed -> in-progress`. Sibling batches in the same tracker today wrote both `open` and `confirmed`. I followed the tracker's guide (it wins per Provisional-Issues.md "Trackers and filing guides with their own shape") and wrote `confirmed`.
- Expected: the prompt names the tracker's spelling, or says "the tracker's demonstrated state".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: the manager may want one spelling in reprobuild-pm; today it holds a mix.

## 2026-11-29 The unconfirmed-issue bound is ambiguous against a tracker that already holds 204 provisional records

- Where: campaign prompt stage C ("no more than 10 unconfirmed issues for this project in total")
- What happened: reprobuild-pm already holds 204 `provisional` records, about 28 of them about reproos. Read literally the bound was exceeded before I started. I read it as this batch's filings (candidates.json `cap: 10`). All five filed records are `confirmed`, not `provisional`, so they do not count against it under either reading.
- Expected: say whether pre-existing provisional records count, and whether demonstrated-by-search records count.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none for this batch.

## 2026-11-29 Confirming a GAP by a search contradicts the guide's "findings with no behaviour behind them"

- Where: campaign prompt stage D; guides/Provisional-Issues.md "Findings with no behaviour behind them"
- What happened: the prompt says a claim that a search over the documents settles is demonstrated by running it, and the record moves on. The guide says a text-only finding that no program can detect stays `provisional (awaiting decision)`, confirmed by the independent reader. For a GAP ("nothing specifies X"), a grep that comes back empty shows the absence, but not the behavioural consequence. I filed four GAP/DESIGN records as `confirmed` for the spec gap, and each Status says that the behaviour has no test yet. This follows the prompt and the sibling records in the tracker.
- Expected: one rule for "absence demonstrated, behaviour not". For example a qualifier `confirmed (text)` versus `confirmed (behaviour)`, so a later pass can find the ones that still owe a test.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: the operator to choose; the five records are easy to re-status by one grep of their Status rows.

## 2026-11-29 `specs/Spec-Writing.md` does not exist in the owning repository

- Where: campaign prompt stage E ("read ... the repository's specs/Spec-Writing.md")
- What happened: reprobuild-pm keeps specs under `spec/` and has no Spec-Writing.md. Its AGENTS.md points to `spec/Status-Taxonomy-And-Roadmap.md` for status lines and to metacraft-dev-guidelines for conventions. I read ah-lib's Spec-Driven-Development.md (the guides/ copy) and the PRD's own style.
- Expected: the prompt says "the repository's spec-writing guide, if any".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 `git log -S` over issues/ in a blob:none clone stalls

- Where: Recording-Issues.md "Searching the archive"; campaign prompt stage A (clone with `--filter=blob:none`)
- What happened: `git log --diff-filter=D -S<term> -- issues/` in the partial clone started fetching every historical blob one by one, and it ran past the tool timeout without output. A plain `--diff-filter=D --name-only` also needs blobs for rename detection. `git log --no-renames --diff-filter=D --name-only --format= -- issues/` finished in seconds (1871 deleted record names). I searched those names by keyword, plus the open records by content. The contents of deleted records were not pickaxe-searched.
- Expected: the guide names the cheap form for partial clones, or the prompt asks for a full (non-partial) clone of the tracker. A tracker of about 1 GB would make the pickaxe practical.
- Category: environment
- Project-agnostic? yes
- Follow-up: add the `--no-renames` name search to Recording-Issues.md as the first pass.

## 2026-11-29 Markdown lint for tracker records cannot run here

- Where: campaign prompt stage C ("run `ah lint` on `.org` records"); reprobuild-pm `just lint-md` / `lint-links`
- What happened: the records are Markdown, so `ah lint` does not apply. `markdownlint-cli2` and `lychee` are not installed on this host, so neither the records nor the PRD edit were linted. I checked the relative links by hand (each target exists).
- Expected: the prompt names the lint for Markdown trackers and how to reach it (for example `nix develop` in the pm repo).
- Category: environment
- Project-agnostic? no
- Follow-up: run `just lint-md lint-links` in reprobuild-pm on the next host that has them.
