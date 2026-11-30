<!-- cspell:disable -->

# Friction notes, batch x3rb (reprobuild-specs)

## 2026-11-29 The tracker spells the demonstrated state `confirmed`, the brief and the guides say `open`

- Where: brief Stage D ("move the record to `open`"); guides/Provisional-Issues.md lifecycle table; reprobuild-pm `Provisional-Issue-Lifecycle.md` §2.
- What happened: reprobuild-pm's own lifecycle has `provisional -> confirmed -> in-progress`; the guide's has `provisional -> open -> in_progress`. Earlier batches in the same tracker used both (`confirmed — by a comparison over the documents`, `open — demonstrated by ...`).
- Expected: one spelling per tracker. The guide says the project's own filing guide wins (§"Trackers and filing guides with their own shape"), so I used `confirmed`.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: the campaign brief should say "move to the tracker's demonstrated state (`open`, or `confirmed` where the tracker spells it so)".

## 2026-11-29 "No more than 10 unconfirmed issues for this project in total" cannot be read against a shared tracker

- Where: brief Stage C; guides/Provisional-Issues.md §"Keep filing behind confirmation".
- What happened: reprobuild-pm/issues/ is shared by several campaign projects (batches rb-_, rbx-_, rbq-_, nsg-_, ros-\*) and already holds over 200 `provisional` records. Read literally, the bound is reached before this batch starts and nothing could be filed.
- Expected: the bound named per campaign project and counted by its `Source` row.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: I counted only records whose Source names this batch (x3rb). State the counting rule in the brief.

## 2026-11-29 Pickaxe archive search is very slow in a `--filter=blob:none` clone

- Where: Recording-Issues.md §"Searching the archive"; brief Stage A ("clone with --filter=blob:none").
- What happened: `git log -S` over `issues/` lazily fetches every historical blob of the 1131-record tracker; twenty terms did not finish in 2 minutes.
- Expected: the guide to say a pickaxe in a partial clone fetches blobs on demand (fetch them once, e.g. `git rev-list --objects --all -- issues/ | git cat-file --batch-check` or a full clone of the tracker), or to prefer the full clone for the tracker repository.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none needed for this batch; the search completed in the background.

## 2026-11-29 Two batches of the same project check the same findings at the same time

- Where: campaign manager's batch split; `~/spec-review-filing/r3rb` (started 15:30) and this batch x3rb (started 15:37).
- What happened: r3rb's `file_first` was empty, so it chose 10 findings by severity from the same 14 `cov-reprobuild-specs-*` answers. Eight of them are in x3rb's `file_first` (x3rb f3=F01, f5=F02, f8=F03, f9=F04, f6=F06, f10=F05, f7=F08, f4=F07). r3rb filed x3rb f9 as reprobuild-pm `3f90a602` before x3rb's duplicate search, and the tracker search found it. Only x3rb f1 (Nimble audit) and f2 (`cas gc`) are not in r3rb's set.
- Expected: the two sets are disjoint, or one batch is told the other exists.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: x3rb ran its own checkers on f1-f5 before it noticed the overlap, which gives the campaign a second, independent verdict on f3, f4 and f5. For f6, f7 and f9, which are now duplicates of tracker records, x3rb compared each finding with the existing record itself and spent no checker. It still checked f8 and f10 independently. The manager should not count these eight findings twice in precision.

## 2026-11-29 The checker's verdicts and the brief's verdicts are two vocabularies

- Where: guides/check.md "Required output" (`UPHELD`/`CORRECTED`/`NOT_UPHELD` + `clears_bar`); brief Stage B (`holds`, `holds in part`, `does not hold`, `already fixed or specified`, plus `already specified: reviewer miss|spec lags code`).
- What happened: `CORRECTED` with `clears_bar: false` happened four times. In every case the claim's facts were right, but the documents already state the limit and plan or gate the fix. That is the brief's `already specified: reviewer miss`, not `holds in part`. I mapped each case by hand. check.md has no field that separates "already specified" from "wrong".
- Expected: check.md asks for `already_specified` (with the quote), so the mapping is mechanical.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I added a `spec_lags_code` field to each checker prompt. A campaign version of check.md could carry both fields.

## 2026-11-29 The brief cites `specs/Spec-Writing.md`, which reprobuild-pm does not have

- Where: brief Stage E ("the repository's `specs/Spec-Writing.md`").
- What happened: reprobuild-pm has no `spec/Spec-Writing.md` (nor `specs/`). Its writing rules are in AGENTS.md and `spec/Status-Taxonomy-And-Roadmap.md`. No Stage E edit was needed in this batch, so nothing was blocked.
- Expected: the brief names the file per repository, or says "if present".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.
