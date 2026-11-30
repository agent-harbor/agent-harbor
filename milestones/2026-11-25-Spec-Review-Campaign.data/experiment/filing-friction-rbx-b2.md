<!-- cspell:disable -->

# Friction notes, batch rbx-b2

## 2026-11-29 Five sandbox-cluster candidates carry no finding text

- Where: `candidates.json`, `file_first`, all five `rb-sandbox-and-io-monitor` entries; their `title` is also a truncated fragment of the heading (for example "Windows-System-Resources.md`— §2.1,`requiresElevation`").
- What happened: `fields` is empty; the answer uses `**Problem.**` / `**Scenario.**` / `**Fix.**` (label followed by a period). I extracted the Problem, Scenario and Fix paragraphs of each finding from `answers/rb-sandbox-and-io-monitor.md` by its number and gave checkers only those.
- Expected: the candidate generator parses the `**Label.**` form, and derives the title from the heading's last segment rather than splitting on the backtick-em-dash.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: same defect as rb-b5's note; fix the generator's field and title parser.

## 2026-11-29 "Each checker given only the finding's text, never other findings" versus "at most two sub-agents"

- Where: task brief stage B; `guides/check.md` (one claim per dispatch).
- What happened: ten findings, at most two checker sub-agents. One claim per fresh checker means ten agents; two agents means five claims each. I followed the rb-b5 precedent: one checker per cluster, five claims each, told to check each claim on its own. Overlapping findings across clusters (sandbox #4 / platform #1 on execution order; sandbox #5 / platform #4 on cacheable registration; sandbox #1 / platform #3 on elevated exec) were deliberately split between the two checkers so each overlapping pair got two independent readings.
- Expected: the brief says whether "two" is a concurrency cap or a total, and whether a checker may hold several claims of one cluster.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: state "at most two at a time" or "one checker per cluster" explicitly.

## 2026-11-29 The bound of 10 unconfirmed issues "for this project in total"

- Where: task brief stage C.
- What happened: `reprobuild-pm/issues/` holds about 181 records whose Status starts `provisional` at `c55ad6d1`. Read literally nothing could be filed.
- Expected: the bound names what it counts.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: applied per batch, as rb-b5 did.

## 2026-11-29 The brief names `specs/Spec-Writing.md` and `specs/Milestones-Files.md`; reprobuild-pm has neither

- Where: task brief stage E; reprobuild-pm (directory `spec/`, no `Spec-Writing.md`, no `Milestones-Files.md`).
- What happened: both guides exist only in agent-harbor `specs/`. I followed `guides/Spec-Driven-Development.md`, the repository's `Status-Taxonomy-And-Roadmap.md` (whose vocabulary has no "Proposed"; I wrote "Draft design, Proposed"), and its `Provisional-Issue-Lifecycle.md`.
- Expected: the brief names the guide that each project actually has, or says that the agent-harbor one applies everywhere.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: list per project which spec-writing guide governs.

## 2026-11-29 Neither markdownlint nor typos is on PATH, so a record can be pushed with lint errors

- Where: reprobuild-pm `Justfile` `lint-md` / `lint-spelling`; no pre-push hook in a fresh clone.
- What happened: I ran both through `nix shell nixpkgs#…` only after the first push. That run found MD012 (a doubled blank line) in the three records I had added evidence to, so a follow-up commit (`87e3fd4d`) was needed.
- Expected: the filing guide names the lint to run before pushing a record, and how to get it (the repository's dev shell).
- Category: guide-gap
- Project-agnostic? no
- Follow-up: add "run `just lint-md` on the changed records before pushing" to the filing step.

## 2026-11-29 Sub-agent completion notices say "waiting on its own background work"

- Where: Agent tool notifications for both checkers.
- What happened: each checker returned its full JSON while one of its own `git grep`s was still running. A second notice arrived later, saying that grep did not change the answer.
- Expected: a checker has no background work outstanding when it gives its answer.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: tell checkers in the check template to run every search in the foreground.

## 2026-11-29 Overlapping findings from two clusters map onto one record

- Where: `guides/campaign.md` §3.2; task brief stage C ("one record per finding" is implied).
- What happened: sandbox #4 and platform #1 (execution order), and sandbox #5 and platform #4 (cacheable registration), describe one defect each. I filed one record per defect, said so in each record's Source row, and counted two filings, not four.
- Expected: the campaign says how to count and file two findings that describe one defect.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: say "one record per defect; list every finding it absorbs".
