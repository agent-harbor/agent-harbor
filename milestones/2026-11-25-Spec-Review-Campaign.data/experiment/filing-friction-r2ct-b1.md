<!-- cspell:disable -->

# Friction notes — r2ct-b1 (codetracer-specs / codetracer-pm)

## 2026-11-29 The batch names the project by its pre-rename repository name

- Where: task brief ("project `codetracer-specs`"), candidates.json, bundle provenance (`m_dev_codetracer-specs_origin.git`).
- What happened: `codetracer-specs` was renamed `codetracer-pm` on 2026-10-02 (`repos/codetracer-pm.toml`, `[extensions] previously`). The specs and the tracker are the same private repository; `codetracer-specs` has no fragment of its own.
- Expected: the batch to name the current repository, or the guide to say "resolve renames via the manifest's `previously` key".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: the bundle generator could print the canonical name next to the mirror path.

## 2026-11-29 Record format: the guides say Issue-Files `.org`, the tracker is Markdown with a header table

- Where: guides/Provisional-Issues.md § "Writing a provisional issue" (`:status:`, `:kind:` properties), task brief stage C ("run `ah lint` on `.org` records").
- What happened: `codetracer-pm/issues/` holds 1358 `.md` records, header table `| Status | ... |`, and the 2026-11-28 campaign records already spell `Kind`, `Severity`, `Source` as table rows and `## Confirmation` as a section. Followed the tracker's shape (Provisional-Issues.md § "Trackers and filing guides with their own shape" allows it). `ah lint` does not apply to `.md` records, so it was not run.
- Expected: nothing to change in the guide; the brief's `ah lint` step is conditional and could say so.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 "Read the repository's specs/Spec-Writing.md" — no such file here

- Where: task brief stage E.
- What happened: codetracer-pm has `spec/` (singular) and no Spec-Writing.md; its AGENTS.md points at `metacraft-dev-guidelines/policies/documentation-conventions.md` instead. Used that plus Spec-Driven-Development.md.
- Expected: the brief to say "the repository's own spec-writing guide (Spec-Writing.md, or the policy its AGENTS.md names)".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 One checker per finding, two at a time, makes the check stage serial and costly

- Where: task brief stage B ("at most two sub-agents ... each given only the finding's text ... never ... other findings").
- What happened: giving one checker several findings would show it other findings, so every finding got its own fresh checker, two concurrently. Nine checks ran as five rounds.
- Expected: the brief to say explicitly whether "two sub-agents" means two at a time or two in total.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 A stale-text finding: the guide says "no issue", the brief says "file, confirm, then edit"

- Where: guides/Provisional-Issues.md § "Findings with no behaviour behind them", last paragraph ("Stale text that needs no decision, because the code or a dated decision already settles it, is corrected directly ... It needs no issue."), against the task brief stages C–E ("File what holds ... Improve the spec (only for findings that are `open` after D)").
- What happened: findings 3 and 9 were stale or mistaken spec text that the code and the owning spec already settle. Followed the brief (filed, confirmed by comparison, then edited) so that every spec commit has a record and evidence behind it; the record of finding 9 was deleted in the fixing commit, as a closure. For findings 1, 2 and 5 (rejected as issues, same stale copy) no record was filed; their staleness went into finding 3's record and spec commit.
- Expected: one rule. Either the brief adopts the guide's "correct directly" for stale text, or the guide says a campaign files it first for the count.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: decide in campaign.md.

## 2026-11-29 The batch re-raised a finding the previous round had already filed

- Where: candidates.json `file_first` n=4; codetracer-pm `issues/2026-11-28-the-seek-based-reader-finds-a-steps-call-by-range-containment-...md` (campaign 2026-11-28, same cluster, its finding 5).
- What happened: the cluster was reviewed again from a clean state and the reviewer found the same defect; the candidate list was not deduplicated against the tracker. Merged its new evidence into the existing record.
- Expected: the manager's candidate list to mark findings that match records filed for the same cluster in a previous round, or the brief to say this is expected on re-review.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: optional dedup pass in the bundle/candidate generator.

## 2026-11-29 `git log -S` over a blob-less clone fetches every blob one by one

- Where: task brief stage A ("Clone with FULL history, for example `git clone --filter=blob:none`") together with Recording-Issues.md § "Searching the archive" (pickaxe search over history).
- What happened: `git log --all -S... -- issues` in the `--filter=blob:none` clone of codetracer-pm (12,882 commits) ran over two minutes fetching blobs lazily and was stopped. Searched deleted record file names (`git log --diff-filter=D --name-only`) and commit subjects (`--grep`) instead, which need no blobs.
- Expected: the guide to name the cheap searches for a blob-less clone, or to recommend a full clone for the tracker repository only.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.
