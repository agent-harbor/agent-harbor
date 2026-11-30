<!-- cspell:disable -->

## 2026-11-29 Three of the ten file_first findings were round-1 records already in the tracker

- Where: candidates.json `file_first` (#1, #2, #8) against platform `issues/` records dated 2026-11-28 (batch ahp-b2).
- What happened: the partner subscription-ownership gap, the partner attribution gap and the Pager B TEE contradiction were each filed (and checked) the day before. A grep of the live `issues/` directory found all three in a minute; the candidate generator did not filter on it, so three of the ten `file_first` places went to findings that could only add evidence.
- Expected: the batch generator drops (or marks as "recurrence") candidates whose title or area matches a live record in the owning tracker, so `file_first` holds ten new findings.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: add a tracker pre-filter to the candidate ranking in campaign.md, or have the manager pass the tracker's record titles to the ranking step.

## 2026-11-29 The plan search of Stage A does not reach plans kept in a sibling repository

- Where: task Stage A / Recording-Issues.md "Before filing", step 3 ("Check it is not already planned").
- What happened: finding #3 (support runbook §C2, blocked deletions) is already planned as agent-harbor `milestones/Hosted-Tenant-Isolation.milestones.org` M10 (status blocked, owner decision). My search covered platform `issues/` and `specs/*.milestones.org` and the agent-harbor-pm tracker, and missed it; checker A found it through the runbook's own link. The platform runbook's owner spec lives in the parent repository.
- Expected: the guide says to follow the cited document's links to its owner spec and that spec's milestones, including in another repository, before deciding that a finding has no home.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add "follow the owner spec's links across repositories" to step 3 of "Before filing".

## 2026-11-29 Stale marketing text settled by a dated decision: "correct directly" versus "do not edit when unsure"

- Where: Provisional-Issues.md § "Findings with no behaviour behind them" ("Stale text that needs no decision, because the code or a dated decision already settles it, is corrected directly ... It needs no issue"), against task Stage E ("If you are unsure that a change is right, do not make it").
- What happened: finding #4 is stale pager copy (Pagers B and C omit inference sold by Agent Harbor, decided 2026-11-27). The decision settles the direction but not the copy, and the pagers are blind-test artifacts. I filed it `open` with a proposed amendment instead of editing, which the guide's sentence says it does not need.
- Expected: the guide says what to do when a decision settles the direction but writing the correction (marketing copy, prices) needs an author the agent is not.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: in Provisional-Issues.md, limit "corrected directly" to text whose corrected wording the decision fixes, and route the rest to an issue.

## 2026-11-29 Platform Markdown has no formatter or spell check in a standalone clone

- Where: platform `.pre-commit-config.yaml` (prettier, cspell and markdown hooks call `../scripts/hooks/...` in the parent checkout); task Stage C.
- What happened: in a standalone clone every Markdown hook "degrades to a visible skip", and no hook was installed. I ran prettier 3.6.2 (the parent's pinned version, from the Nix store) with the parent's `.prettierrc.json`, extracted from the agent-harbor clone; cspell did not run. `repro check --mode pre-push` printed "not a workspace; nothing to enforce ... pre-push gate is a no-op" (exit 0), so no gate ran on either push. All commits were docs-only; `--no-verify` was not used.
- Expected: the filing prompt names a workspace checkout to file from, or says which checks a docs-only push from a plain clone must run by hand.
- Category: environment
- Project-agnostic? no
- Follow-up: same as the ahp-b4 note on `repro check`; add cspell to the by-hand list.

## 2026-11-29 A finding demonstrated by comparison before filing is filed open, so Stage C and D collapse

- Where: task Stages C ("File what holds as provisional") and D ("move the record to open"), with the platform bound already at 10 provisional records.
- What happened: as in batch ahp-b4, every filed finding was a contradiction or stale text that a comparison over the documents settles, so each was filed `open` with its command and output, never `provisional`. The only finding needing a provisional record (#5) went to ledger-waiting.json because the bound was full.
- Expected: campaign.md says a finding demonstrated before filing does not count against MAX_UNCONFIRMED and goes straight to `open`.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: already proposed by ahp-b4; this batch is a second instance.
