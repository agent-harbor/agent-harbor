<!-- cspell:disable -->

## 2026-11-29 The unconfirmed-issue bound cannot be read as a tracker-wide total

- Where: task brief Stage C ("no more than 10 unconfirmed issues for this project in total"); guides/Provisional-Issues.md § "Keep filing behind confirmation" ("Bound the backlog").
- What happened: `reprobuild-pm/issues/` already holds 213 records whose Status starts with `provisional` (count by `grep -hE '^\| *Status' issues/*.md`), over 40 of them from earlier batches of this same campaign. Read literally, the bound is exceeded before the batch starts and nothing may be filed.
- Expected: the bound names its scope (this batch, this campaign, or the tracker) and what to do when the tracker is already over it.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: I applied the bound to this batch's filings (`cap: 10` in `candidates.json`) and say so in the report.

## 2026-11-29 The brief's `open` is the tracker's `confirmed`

- Where: task brief Stage D ("move the record to `open`"); reprobuild-pm `Provisional-Issue-Lifecycle.md` §2 (statuses `provisional` → `confirmed` → `in-progress`).
- What happened: the tracker's own lifecycle has no `open` step after `provisional`; its demonstrated state is `confirmed`. Provisional-Issues.md § "Trackers and filing guides with their own shape" says the project's guide wins.
- Expected: the brief uses the lifecycle-neutral word ("demonstrated") or names the tracker's spelling.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: demonstrated records are written `confirmed`, as earlier batches in this tracker did.

## 2026-11-29 "At most two sub-agents" against "each given only the finding's text, never other findings"

- Where: task brief Stage B; guides/check.md.
- What happened: ten findings and two checkers cannot both hold if a checker must see only its own finding; a checker that checks five findings sees four other findings.
- Expected: the brief says "at most two at a time".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: one fresh checker per finding, never more than two running at once, alternating between two working copies.

## 2026-11-29 `git log --diff-filter=D` hangs in a blob:none clone

- Where: Recording-Issues.md § "Searching the archive" (search of deleted records); the brief's advice to clone with `--filter=blob:none`.
- What happened: `git log --diff-filter=D --name-only -- issues` in a fresh blob:none clone of reprobuild-pm ran past 120 s, because rename detection lazily fetches the blobs of every deleted file. With `--no-renames` it finished quickly (5124 lines).
- Expected: the guide's archive-search command includes `--no-renames` (or says why a blob:none clone needs it).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none beyond the guide text.

## 2026-11-29 `specs/Spec-Writing.md` does not exist in this repository

- Where: task brief Stage E ("read ... the repository's `specs/Spec-Writing.md` first").
- What happened: reprobuild-pm has `spec/`, not `specs/`, and no Spec-Writing guide. Its AGENTS.md points to the shared documentation conventions (`metacraft-dev-guidelines/policies/documentation-conventions.md`) and to `spec/Status-Taxonomy-And-Roadmap.md`.
- Expected: the brief names the per-repository guide, or says to fall back to the repository's AGENTS.md.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: I used Spec-Driven-Development.md, the documentation conventions and the tracker's lifecycle.

## 2026-11-29 `just lint-plan` is red on `latest` before any change

- Where: reprobuild-pm Justfile `lint-plan` → `spec_status_lines_use_taxonomy`.
- What happened: at `59e21194` it fails on four specs this batch did not touch (Codetracer-Nix-Package-And-AppImage-From-The-Repro-Graph, Package-Signals-And-Gates, RunQuota-Memory-Caps, Xcode-Foreign-Execution-Profile: Status line not starting with a taxonomy label), and stops there, so the later plan checks never run. `markdownlint-cli2`, `typos` and `lychee` are not installed on this host.
- Expected: a green gate to check spec edits against, or a way to run the remaining recipes when one fails.
- Category: environment
- Project-agnostic? no
- Follow-up: my three spec edits were checked by the two comparison scripts and by reading. No lint covers them.

## 2026-11-29 The checker template says the duplicate search "has been done"

- Where: guides/check.md § "What to do" ("Do not look for a duplicate of this claim in the issue tracker: that has been done").
- What happened: the brief runs the checks and the duplicate search in Stages A and B side by side, so a checker could start before the search for its finding was complete. Two checkers came across the existing duplicate records in grep output, and one said it did not open the record for that reason.
- Expected: the template says either that the search may still be running, or that a record found by accident may be read.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.
