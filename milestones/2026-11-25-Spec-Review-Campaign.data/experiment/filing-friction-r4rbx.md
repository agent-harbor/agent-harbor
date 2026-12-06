<!-- cspell:disable -->

# Friction notes, batch r4rbx (reprobuild + reprobuild-specs), 2026-11-29

## 2026-11-29 Half of file_first was already in the tracker before any check

- Where: candidates.json `file_first` versus reprobuild-pm `issues/`; task stage B ("Check each file_first finding").
- What happened: a title/term grep over open records and the names of 1880 deleted records matched 5 of the 10 findings (F1, F2, F4, F7, F10) to open records, and F8 to a record resolved by a spec rewrite (7edc6fdc). Same cluster as r2rbx-b1, whose note made the same point.
- Expected: candidates de-duplicated against the tracker (open and deleted records) before a batch is cut, so the checker budget goes to new findings.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager: run a dedup pass in the bundle/candidate generator; I verified duplicates myself and sent only the rest to independent checkers.

## 2026-11-29 "At most two sub-agents" is ambiguous between two at a time and two in total

- Where: task stage B; Rules "Cap sub-agent forks at two".
- What happened: with one finding per checker (required for independence), "two in total" would allow checking only two findings. I read it as two at a time, each in its own clone.
- Expected: say "two concurrently" or "two in total".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 The tracker's records use a Markdown header table, not the Issue-Files .org shape

- Where: task stage C ("run `ah lint` on `.org` records"); guides/Issue-Files.md; precedent/filing-report-reprobuild.md.
- What happened: reprobuild-pm keeps Markdown records with a `| Status | ... |` table and its own Provisional-Issue-Lifecycle.md, so `ah lint` does not apply. Followed the tracker's shape, as the precedent and Provisional-Issues.md "Trackers and filing guides with their own shape" say.
- Expected: the task text names the tracker format per project.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: none.
