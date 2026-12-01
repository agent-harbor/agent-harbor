<!-- cspell:disable -->

# Friction notes, batch r3ap-b23

## 2026-11-29 Three file_first entries carry no fields, and four titles are truncated

- Where: `candidates.json`, `file_first` entries 1, 5, 9 (`fields` empty) and 2, 3, 6, 7 (the whole problem, trigger and fix packed into `title` and `heading`, cut at `**`); entry 5's title starts "ah` is ...".
- What happened: the checker brief must hold the finding's problem, trigger and fix. For 1, 5, 9 I took them from `answers/cov-agent-harbor-tests-native-linux-package-upgrade.md` §§ 1–3 (the finding's own text, nothing else of the answer), and for 2, 3, 6, 7 I split them out of `heading`.
- Expected: every `file_first` entry carries `fields` with Problem, Trigger and Fix, and a whole title.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: fix the candidate extractor for answers written as `**Problem.**` paragraphs and for findings whose bold title runs into the body.

## 2026-11-29 The unconfirmed bound was already exceeded before the batch

- Where: task Stage C bound ("no more than 10 unconfirmed issues for this project in total").
- What happened: agent-harbor `issues/` held 11 `provisional` records at `1281895a2f`, before this batch filed anything. F8 (holds in part, needs a kernel passthrough run) went to `ledger-waiting.json`. Only findings that a comparison or a cheap run settled could be filed (F1, F3, as `open`).
- Expected: the prompt states the tracker's count when the batch starts, or the manager does not dispatch filing batches to a full tracker.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: put the current provisional count in the batch prompt.

## 2026-11-29 `repro check --mode pre-push` fails in a standalone clone

- Where: task Stage C ("product repositories: the `agents` branch, `repro check` as the pre-push gate").
- What happened: in the plain clone `work/ah`, `repro check --mode pre-push` exited 2: the interface extraction of `repro.nim` needs the sibling checkout `reprobuild-llm-agent-packages` ("the sibling checkout ... is missing (expected at .../work/reprobuild-llm-agent-packages)"), and `../reprobuild-packages` has no checkout. No hook is installed in the clone, so nothing ran at push. The four commits are docs-only (`issues/*.org`, one `specs/*.md` hunk); `--no-verify` was not needed and not used.
- Expected: filing sessions clone inside a workspace where the gate can run, or the prompt says that a docs-only push from a plain clone skips it.
- Category: environment
- Project-agnostic? no
- Follow-up: say in the campaign prompt where product repositories are cloned so the gate is real.

## 2026-11-29 Most findings were about working notes and test designs, not specifications

- Where: clusters `cov-agent-harbor-notes` and `cov-agent-harbor-tests-native-linux-package-upgrade`; `hunt.md`.
- What happened: F0, F4 and F8 cite `notes/` handoff files dated Nov 2025, and F1, F5 and F9 cite test-design notes. In every case the normative text was elsewhere (`specs/AgentHarborFS/AgentHarborFS-Persistence.md`, `specs/Packaging.md`), and that text, or the current code, defeated or narrowed the finding. Four of the six were rejected; the two that held were restated against the specification.
- Expected: bundles of non-normative documents name the normative specification each depends on, or the reviewer is told that a note is history and only a specification states the design.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: in the bundle generator, add the owning specification beside each note or test-design file, or leave `notes/` out of spec-review clusters.

## 2026-11-29 No rule for where a finding goes that sharpens a recorded pending decision

- Where: Provisional-Issues.md § "Check it before you file it" step 3 ("A finding that a plan lists as work still to do is not an issue ... its evidence goes to the plan").
- What happened: F7 holds, but the carve-out it attacks is a recorded pending operator decision (Voice-Apps D4, question 3), tracked in `milestones/2026-11-27-Voice-Apps.milestones.org`, which another session (voice-mgr) owns. The new point (read-back with `auto_submit` or the default-on immediate phrases is no barrier) belongs in the question to the operator, not in the plan's deliverables. I did not edit another session's milestone file; the point is in the report.
- Expected: a rule for evidence that bears on a pending decision: append to the decision's question, message its owner, or put it in the report.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the case to Provisional-Issues.md step 3.
