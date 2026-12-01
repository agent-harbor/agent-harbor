<!-- cspell:disable -->

# Friction notes, batch rb-b2 (reprobuild-specs)

## 2026-11-28 The 10-issue bound is already exceeded by the project's pre-campaign provisional records

- Where: task brief, stage C ("no more than 10 unconfirmed issues for this project in total"); guides/Provisional-Issues.md "Keep filing behind confirmation" ("Bound the backlog").
- What happened: `reprobuild-pm/issues/` at `d0196415` already holds well over 100 records whose Status begins `provisional` (most from the 2026-11-12 specification review). Read literally, the bound is reached before this batch starts and nothing could be filed provisional; every passing finding would go to `ledger-waiting.json`.
- Expected: the brief or the guide to say whether the bound counts all provisional records of the project, or only those this campaign filed. The `cap: 10` in `candidates.json` and `file_first` of exactly 10 suggest the latter.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: I counted only this campaign's unconfirmed records against the bound (so the bound cannot be exceeded by this batch). The operator should confirm the reading; if the literal one was meant, the records left `provisional` by this batch should move to the ledger.

## 2026-11-28 The tracker's own lifecycle spells the demonstrated state `confirmed`, the brief and the guide spell it `open`

- Where: brief stage D ("move the record to `open`"); guides/Provisional-Issues.md lifecycle table; reprobuild-pm `Provisional-Issue-Lifecycle.md` §2 (`provisional` -> `confirmed` -> `in-progress`).
- What happened: the project's lifecycle (which, per the guide, wins) has no `open` step between provisional and in-progress for read-findings; precedent filing-report-reprobuild.md used `open` for measured findings.
- Expected: one spelling, or an explicit mapping.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: records demonstrated by a document comparison are filed with Status `open` (as precedent and the tracker's `recording-issues.md` do for measured defects) and carry the comparison under Evidence.

## 2026-11-28 The repository has no `specs/Spec-Writing.md`

- Where: brief stage E ("read ... the repository's `specs/Spec-Writing.md` first").
- What happened: `reprobuild-pm` has no `specs/` directory and no `Spec-Writing.md`; its conventions are in `AGENTS.md` and the metacraft-dev-guidelines policies. `ah-lib/guides/Spec-Driven-Development.md` was read from `guides/`.
- Expected: the brief to name the file per repository, or say "if present".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-28 The cited "documents" of two clusters are business research, not product specifications

- Where: brief stage E ("Edit the owning specification so that it describes the ideal design only").
- What happened: findings from `rb-commercialization-strategy` and `rb-cra-marketing-legal` cite pricing analyses, a scrutiny report and a service/SLA design under `Research/`. Correcting them means choosing prices, SLA commitments or who submits regulatory reports: commercial decisions, not spec edits an agent can be confident in.
- Expected: guidance on whether stage E applies to research/commercial documents, and who decides.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: such corrections are reported as proposed amendments, not made.

## 2026-11-28 The search of resolved issues is very slow in a `--filter=blob:none` clone

- Where: brief stage A ("Clone with FULL history, for example `git clone --filter=blob:none`"); guides/Recording-Issues.md "Searching the archive".
- What happened: `git log -S<text> -- issues/` in the blob-less clone fetched every historical blob one at a time and had printed one result line after several minutes; it was killed. Searching the last content of the 1,726 deleted issue files with `git cat-file --batch` took over 10 minutes for the same reason. A name-only search of deleted files (`git log --diff-filter=D --name-only`) is instant.
- Expected: the guide to say that a content search of history in a partial clone needs the blobs first (`git fetch --refetch`, or a full clone), or to recommend a full clone for the tracker repository, which is small enough.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: for this batch, name-only search of deleted issue files plus a content grep of their last versions.

## 2026-11-28 A demonstrated record whose fix is the spec edit itself turns back into a provisional code record

- Where: brief stages D-E; guides/Provisional-Issues.md "Confirming", step 4 ("If the text was corrected and the behaviour it described is unchanged ... rewrite the record against the new text").
- What happened: the watch/--measure finding was a demonstrated spec contradiction (`open`). Fixing the spec (stage E) resolved the contradiction; what remained was the code, which is inferred and not run, so the rewritten record is `provisional`. The status thus went open -> provisional, which the lifecycle table has no arrow for.
- Expected: the guide to name this case (close the spec record and open a code record, or rewrite in place with the status going back to provisional).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: rewritten in place, in the same commit as the spec edit, with the history in the record's Evidence.

## 2026-11-28 Records demonstrated before filing were filed `open` in one commit, not filed `provisional` and then moved

- Where: brief stages C and D.
- What happened: every finding that held was settled by a calculation or a comparison over the documents before filing, so the record was written `open` with its evidence, as guides/Provisional-Issues.md "Check it before you file it" steps 1 and 5 say for a measured finding. The brief's order (file provisional, then move to open) would have produced two commits per record with no information in the first.
- Expected: the brief to allow filing directly as `open` when the demonstration is done first.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.
