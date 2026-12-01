<!-- cspell:disable -->

# Friction notes, batch r4rb5

## 2026-11-29 The task names `specs/Spec-Writing.md` and `specs/Milestones-Files.md`; reprobuild-pm has neither

- Where: task prompt, Stage E ("the repository's `specs/Spec-Writing.md`", "`specs/Milestones-Files.md`").
- What happened: reprobuild-pm keeps its specs in `spec/` and has no `Spec-Writing.md` or `Milestones-Files.md`; its conventions are in `README.md`, `AGENTS.md` and `spec/Status-Taxonomy-And-Roadmap.md`, and its plans are `milestones/*.milestones.org`.
- Expected: the prompt names the files per project, or says "the repository's spec-writing conventions, wherever they live".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: parametrise the Stage E file names in the campaign prompt.

## 2026-11-29 `ah lint` on `.org` records does not apply: the tracker is Markdown

- Where: task prompt Stage C, `guides/Recording-Issues.md` §"One file per issue".
- What happened: reprobuild-pm `issues/` holds Markdown records with a header table (`| Status | provisional — ... |`) and uses the statuses of its own `Provisional-Issue-Lifecycle.md` (`provisional`, `confirmed`, `in-progress`); there is no `.org` record and the guide's `open` status is not in that lifecycle. I followed the tracker (precedent `filing-report-reprobuild.md`), and used `open` for records demonstrated by a comparison, as the precedent and the task do.
- Expected: the guide says that a project's own record format and lifecycle win (Recording-Issues says "Where a project has its own policy, that policy wins" only at the very end).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: state the precedence near the format section.

## 2026-11-29 Specs carry "known gap" riders that gates require, against the ideal-design rule

- Where: Stage E of the task ("the spec describes only the ideal design; it never records what is missing today"), and reprobuild-pm `spec/Build-Engine-And-Scheduler.md` §"Universal Edge-Based Execution and Invalidation" (rider "Known gap: graph production is not yet an edge (campaign M18)"), `spec/Edge-Determinism-And-Soft-Rebuild.md` §3.2 ("Known gap(s), tracked under Warm-Runners WR8-D3"), `spec/CLI/test.md`, `bench.md`, `lint.md` ("What the code does" riders), `spec/Unified-Locking-And-Hooks.md` (banner "Q-E, Q-F and the pre-push gate item ... remain OPEN").
- What happened: four of ten findings (F02, F03, F07, F08) restate a rider the spec itself carries. The reviewer read the rider as the defect. Earlier closings of issues added these riders on purpose, and two are enforced by gates (`tools/check_graph_production_known_gap.py`, `tools/check_verb_alias_enrolment_gap.py`, in `just lint-plan`), so removing the text turns a gate red.
- Expected: one rule. Either riders are allowed (and reviewers are told to skip them), or the gap lives only in the milestone and the gates are retired with the riders.
- Category: spec-gap
- Project-agnostic? yes
- Follow-up: operator decision; I edited none of these specs (proposed amendment in report.md).

## 2026-11-29 "campaign M18" does not name one milestone

- Where: `spec/Build-Engine-And-Scheduler.md` rider "(campaign M18)".
- What happened: nine milestone files have a heading with `M18`. The one that is meant (`ReproOS-Campaign-Completion.milestones.org` "M18: Graph production as a monitored edge") was found only by its title. The Spec-Driven-Development guide requires namespaced IDs.
- Expected: a namespaced ID or a link to the file and heading.
- Category: spec-gap
- Project-agnostic? no
- Follow-up: fold into the rider decision above.

## 2026-11-29 check.md tells the checker not to look for duplicates, so a checker cannot say "already planned"

- Where: `guides/check.md` "Do not look for a duplicate of this claim in the issue tracker".
- What happened: the checkers still found the existing records and milestones through the specs' own links (F01, F05, F02, F03, F07, F08), which was the decisive fact for six findings. A checker that obeyed more strictly would have rated them UPHELD.
- Expected: check.md asks the checker to report records and plans that the cited text links to, as it partly does ("Do read the issue records its citations name"); the verdict table could offer "already planned".
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add an `already planned` outcome to the checker's verdicts.

## 2026-11-29 Markdown linters of reprobuild-pm not available on this host

- Where: reprobuild-pm `just lint-md`, `lint-links`, `lint-spelling`.
- What happened: `markdownlint-cli2`, `lychee` and `typos` are not on PATH here, and the repository has no hooks, so the pushed records and the spec edit were not linted. The new list lines copy the shape of the existing ones.
- Expected: the campaign host can run the tracker's lints, or the prompt says how (e.g. `nix develop`).
- Category: environment
- Project-agnostic? no
- Follow-up: run `just lint-md` on the next host that has the dev shell.
