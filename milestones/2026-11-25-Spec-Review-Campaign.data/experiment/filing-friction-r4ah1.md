<!-- cspell:disable -->

# Friction notes, batch r4ah1 (agent-harbor)

## 2026-11-29 The bound on unconfirmed issues has no counting rule, and the tracker is already above it

- Where: task prompt Stage C ("no more than 10 unconfirmed issues for this project in total").
- What happened: agent-harbor `issues/` at `8b3c12e15` already holds 11 records with `:status: provisional` (7 from this campaign's earlier batches). Read literally ("for this project in total"), nothing new may be filed provisional. Earlier batches (r4rb1, r2rb-b1) counted only their own new records; I did the same.
- Expected: the bound says whether it counts this batch, the campaign, or the tracker.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager.

## 2026-11-29 `specs/Spec-Writing.md` is the `ah spec` command spec, not a spec-writing style guide

- Where: task prompt Stage E ("read ... the repository's `specs/Spec-Writing.md` first").
- What happened: agent-harbor's `specs/Spec-Writing.md` (2,874 lines) specifies `ah spec new/refine`; its only style rule is "design-as-planned voice (no changelog / history markers)". The writing rules are in `ah-lib/guides/Spec-Driven-Development.md` (DRY, no history, status markers).
- Expected: the prompt names the document that holds the style rules, or says that Spec-Driven-Development.md is enough.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: manager.

## 2026-11-29 Two of the ten file_first findings were already filed by earlier rounds of the same campaign

- Where: candidates.json `file_first` (F1 webhook secret, F2 CAS epoch).
- What happened: F1 is the 2026-11-28 provisional record (which already notes that round 2 found it again); F2 is the 2026-11-29 `open (awaiting decision)` record. The candidate generator does not dedupe against records the campaign itself filed, so a fresh deep-think round re-finds the same defects and spends a check on each.
- Expected: candidates already recorded by the campaign are marked as such (or dropped) before a batch is cut.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: manager (campaign candidate generator).

## 2026-11-29 `ah lint` rejects the `provisional` status that the guides require

- Where: task prompt Stage C ("run `ah lint` on `.org` records"); `Provisional-Issues.md` § "Writing a provisional issue".
- What happened: `ah lint` 0.6.17-dev, and the source at `8b3c12e15` (`crates/ah-cli/src/lint/rules.rs`, `ISSUE_STATUS_VALUES = ["filed", "open", "in_progress"]`), fail every `:status: provisional` record, while `ah-lib/specs/Issue-Files.md` lists `provisional`. The three provisional records of this batch fail lint for that reason alone; the two `open` records and the edited milestone file pass. The defect is already recorded (`issues/2026-11-18-ah-lint-rejects-the-provisional-issue-status-that-issue-files-admits.org`).
- Expected: the lint step in the prompt says that this one error is expected until that record is fixed, or the lint is fixed first.
- Category: tool-defect
- Project-agnostic? no
- Follow-up: the existing 2026-11-18 record.

## 2026-11-29 The guides do not say what happens to an `open` record once Stage E fixes the text and a milestone plans the code

- Where: task prompt Stage E; `Recording-Issues.md` § "Rules" (closing as fixed); "Issues are for what has no home yet".
- What happened: F5 was a contradiction inside one spec. Stage E fixed the text and added the deliverable and its test to the existing milestone M16. The record then described a contradiction that no longer exists, and the remaining work had a home. I deleted the record in the fixing commit and named it there, as "closing as fixed" says. The prompt's counts ("moved to open", "specs changed") do not say whether such a record should instead stay open until the code lands.
- Expected: Stage E says whether the fixing commit closes the record when a milestone takes over the gap.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager.

## 2026-11-29 A pickaxe over a blobless clone fetches every blob and stalls

- Where: `Recording-Issues.md` § "Searching the archive" (`git log -i -S`).
- What happened: in the `--filter=blob:none` clone, `git log -S` over `crates/` ran past two minutes and was stopped. The deletion ledger (`--diff-filter=D --name-only -- issues/`) took about 67 s. I searched deleted record names and live records with grep, and did not run a pickaxe.
- Expected: the guide names the blobless-clone cost and gives the name-only ledger as the default search.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: manager.
