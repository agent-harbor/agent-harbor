<!-- cspell:disable -->

# Friction notes, batch r4ap1 (agent-harbor/platform)

## 2026-11-29 The bound of ten unconfirmed issues is ambiguous when the trackers already hold more

- Where: batch task, Stage C ("no more than 10 unconfirmed issues for this project in total"); `guides/Provisional-Issues.md` § "Keep filing behind confirmation" ("Hold a limit on the provisional issues a project has waiting for a test").
- What happened: at the start of the batch `agent-harbor/issues/` already held 11 `provisional` records and `platform/issues/` 10, all from earlier campaign batches. Read literally ("in total", "a project has waiting"), the bound was already exceeded and nothing could be filed. `candidates.json` carries `cap: 10` with exactly ten `file_first` findings, which reads as a per-batch bound.
- Expected: the bound says whether it counts the tracker's whole provisional backlog or only this batch's filings, and what a batch does when earlier batches have already filled it.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I applied it per batch (at most ten provisional records filed by r4ap1) and report the tracker totals so the manager can rule.

## 2026-11-29 agent-harbor has two issue trackers and the placement is an open owner decision

- Where: Stage A placement; `guides/Recording-Issues.md` § "Where the file goes"; `agent-harbor-pm/README.md` § "Deviation register".
- What happened: `agent-harbor-pm` (private, `latest`) is the project's `-pm` repository and its register says agent-harbor's in-repo `issues/` is "Not a settled deviation — needs the owner's decision ... Until then, search both places." The precedent (`filing-report-ah-platform.md`) and every 2026-11-29 campaign record file into `agent-harbor/issues/` on `agents`.
- Expected: the batch task or the precedent names one tracker for agent-harbor specifications.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: followed the precedent (agent-harbor `issues/`); searched both trackers for duplicates.

## 2026-11-29 An operator hold on pushes to `agents` meets "Push immediately"

- Where: `guides/Recording-Issues.md` § "Before filing", step 5 ("An issue is recorded when it is on the mainline branch"); operator decision relayed mid-batch (no pushes to `agents` until a consolidated landing).
- What happened: both owning repositories land on `agents`, so every record and spec commit of this batch stays local. By the guide's definition none of them is recorded, and the duplicate search of the next batch will not see them.
- Expected: the guide names what a record is while a landing branch is frozen (for example: committed locally, SHA listed in the batch report, and the manager's later push is what records it).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: committed locally, listed under "unpushed: agents branch" in `report.md`.

## 2026-11-29 One candidate has an empty `docs` list

- Where: `candidates.json`, `file_first` entry 10 (cluster `cov-agent-harbor-specs-s2`, "Authorization revocation does not invalidate retained session data").
- What happened: `docs` is `[]`; the documents are only inside the `Location` field's prose, together with the Problem text, because the answer's Markdown was not split into fields.
- Expected: the extractor fills `docs` and splits Problem / Scenario / Fix for every answer format.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: the checker was given the field as is.

## 2026-11-29 `ah lint` rejects `:status: provisional`, which the guides require

- Where: batch task Stage C ("run `ah lint` on `.org` records"); `guides/Provisional-Issues.md` § "Writing a provisional issue"; `crates/ah-cli/src/lint/rules.rs` `ISSUE_STATUS_VALUES` at agent-harbor `8b3c12e154`.
- What happened: `ah lint` (0.6.17-dev, and the source on `agents`) admits only `filed`, `open`, `in_progress`, so every provisional record fails with one error, including the 11 already in the tracker. Known defect: `agent-harbor/issues/2026-11-18-ah-lint-rejects-the-provisional-issue-status-that-issue-files-admits.org`, open since 2026-11-18.
- Expected: the lint the task names as the gate passes a conformant provisional record.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: filed F01 as `provisional` with that one known error; the open records (F03, the F10 addendum) lint clean.

## 2026-11-29 "Spec repositories land on `latest`" does not fit agent-harbor and platform

- Where: batch task Stage C ("spec repositories `latest`: direct fast-forward push; product repositories: the `agents` branch, `repro check` as the pre-push gate").
- What happened: both owning repositories keep their specifications and issues inside the product repository, so every record and spec edit of this batch goes to `agents`, and the `repro check` gate (a full build) would run for docs-only commits. The operator's hold made it moot this time.
- Expected: the task names which rule applies to specifications kept in a product repository.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: none needed now; the manager pushes after the consolidated landing.

## 2026-11-29 Lazy blob fetching makes the archive search unusable in a `--filter=blob:none` clone

- Where: batch task Stage A (clone with `--filter=blob:none`); `guides/Recording-Issues.md` § "Searching the archive" (`git log -i -S`).
- What happened: in the blob-less clone each `git log -S` over `issues/` fetched the history's blobs one at a time; one loop of eleven terms ran for many minutes and was stopped. Fetching the missing blobs of `issues/` in one request (`git rev-list --objects --missing=print origin/agents -- issues/ | awk '/^\?/{print substr($1,2)}' | git fetch --filter=blob:none --stdin origin`) then made the full-history search instant.
- Expected: the guide names the bulk prefetch, or recommends `git log -S` only in a clone with blobs.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 No home for the implementation gap of a spec that nothing plans

- Where: batch task Stage E ("Every spec commit must therefore name its gap record").
- What happened: the Tenant-Data-Moves amendment changes a design that is entirely unbuilt, and no milestone plans its implementation (FSA12 delivered only the spec). The only gap record available is the issue itself, kept `open` until the owner reviews, which then has nothing left to say once the owner accepts.
- Expected: the task says whether a spec with no implementation plan needs a milestones file to be created, or whether "nothing implemented, nothing planned" is an acceptable gap record.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: named in the report as an operator question.
