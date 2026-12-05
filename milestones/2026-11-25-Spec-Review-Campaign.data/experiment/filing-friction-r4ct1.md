<!-- cspell:disable -->

## 2026-11-29 A file_first entry is an empty section heading

- Where: `candidates.json`, `file_first[5]` (cluster `spec-testing-part-5`, "Critical implementation and acceptance gaps").
- What happened: the entry has `fields: {}` and `docs: []`. In the answer it is the heading `### **1. Critical implementation and acceptance gaps**`, and the findings under it are HIGH/MEDIUM and are already listed separately in `deferred`. It took one of the ten CRITICAL slots and leaves nothing to check.
- Expected: the extractor skips headings with no Problem/Trigger/Fix fields (24 `deferred` entries also have empty fields), and the next real finding moves up into `file_first`.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: filter `fields == {}` in the candidate extractor; recorded in `checks.json` as `not a finding`.

## 2026-11-29 The provisional bound was already reached before this batch started

- Where: task Stage C ("no more than 10 unconfirmed issues for this project in total"); `Provisional-Issues.md` § "Keep filing behind confirmation".
- What happened: `codetracer-pm/issues/` already held 10 records with status `provisional` (9 plain, 1 `provisional (awaiting decision)`), most filed earlier today by an earlier batch of the same campaign. Read literally, no finding of this batch may enter the tracker as provisional. The guides do not say whether a finding that is demonstrated by a document comparison before filing (§ "Check it before you file it", step 1: "Run it instead, where that is cheap ... filed `open`") counts against the bound.
- Expected: the task says what to do when the bound is already full at the start, and whether a finding filed `open` straight away (its comparison run before filing) counts. I treated those findings as measured, so they do not count, and sent the findings that need running software to `ledger-waiting.json`.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: state the rule in `campaign.md`; the manager should count the bound across concurrent batches that share one tracker.

## 2026-11-29 The same clusters were already filed from today, so duplicates are expected

- Where: Stage A duplicate search.
- What happened: an earlier batch today (commits 779c6ae4 and later on `latest`, "spec-review campaign 2026-11-29, cluster `gui`") filed findings from the same clusters at an older snapshot. `file_first[3]` (Rename may overwrite) is already `2026-11-29-the-filesystem-pane-says-rename-never-overwrites-...md`, `open (awaiting decision)`.
- Expected: the manager removes from a batch's candidates any finding already filed from the same cluster, or the batch's instructions name the earlier batch's records.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none needed for this batch; the duplicate was found by search.

## 2026-11-29 The named spec-writing guide does not exist in the owning repository

- Where: task Stage E ("read ... the repository's `specs/Spec-Writing.md` first").
- What happened: `codetracer-pm` has neither `specs/` nor `Spec-Writing.md`. Its conventions are in `spec/Documentation-Conventions.md`, its `AGENTS.md` and `metacraft-dev-guidelines/policies/documentation-conventions.md`. `Spec-Writing.md` is in `agent-harbor/specs/`.
- Expected: the prompt names the spec-writing guide per repository, or says "the repository's own documentation conventions".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: read the codetracer documents instead.

## 2026-11-29 Issue-Files.md prescribes `.org`; the owning tracker uses Markdown tables

- Where: task Stage C ("in its record format (`Issue-Files.md`; run `ah lint` on `.org` records)"); `Provisional-Issues.md` § "Writing a provisional issue" (`:status:`, `:kind:` properties).
- What happened: `codetracer-pm/issues/` is about 1384 `.md` files with a `| | |` header table (Status, Recorded, Observed in, Area, Kind, Severity, Source) under metacraft `policies/recording-issues.md`. Per `Provisional-Issues.md` § "Trackers and filing guides with their own shape" the house shape wins. `ah lint` therefore does not apply.
- Expected: as found. The precedent reports say the same.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 `git commit --only` silently drops a staged deletion of a file still on disk

- Where: the rule "Path-limited commits (`git commit --only -- <paths>`)" applied to closing an issue in the same commit as the spec fix.
- What happened: `git rm --cached <issue>` followed by `git commit --only -- <spec> <issue>` committed only the spec. `--only` takes each path from the working tree, the file was still there, and the deletion vanished without a message. A second commit (`git rm <issue>`, then commit) closed the record: 0ac2ccb2 and then 961c7952 instead of one commit.
- Expected: the rules name the safe form for closing a record: `git rm -- <issue>` (which removes the working file), then `git commit --only -- <spec> <issue>`.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add that sentence to the campaign rules.

## 2026-11-29 Stage E's "spec behind the code" case has no bound for documents that are measurement logs

- Where: task Stage E (2); `spec/BlockTracer/Recording-Readers.md`.
- What happened: finding 2's spec text was superseded by an owner decision and a later engine and corpus re-pin. The document is a dated measurement log, though ("Measured 2026-09-28", "MEASURED, AND THE INFERENCE WAS WRONG"). Bringing it to "ideal design only" means rewriting the whole file, not one passage, and the current pin state in `engine-pin.txt` is itself layered. I left it as a proposed amendment.
- Expected: guidance on whether a measurement record kept under `spec/` should move to `Measurements/` or be rewritten, and who decides.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: operator decision.
