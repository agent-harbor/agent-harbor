<!-- cspell:disable -->

# Friction notes y4rb9

## 2026-11-29 The unconfirmed-issue bound does not say what it counts

- Where: task prompt, Stage C ("no more than 10 unconfirmed issues for this project in total"); guides/Provisional-Issues.md "Bound the backlog"; campaign.md §1 step 7 ("They count against your bounds").
- What happened: reprobuild-pm already holds 221 records whose Status starts `provisional`. Read literally, the bound is exceeded before this batch starts and nothing could be filed.
- Expected: the bound to say whether it counts the tracker's whole backlog or this batch's new filings.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: interpreted as "at most 10 new unconfirmed records from this batch"; the file_first list is 10, so the reading is only binding if every finding were new.

## 2026-11-29 Two checkers for ten findings, each given only its finding

- Where: task prompt, Stage B ("at most two sub-agents ... each given only the finding's text") and guides/check.md ("Check of one claim").
- What happened: with two sub-agents and ten findings, each checker must take several findings in sequence; it then remembers the earlier ones, which is not "only the finding's text".
- Expected: either one fresh checker per finding (two at a time), or an explicit allowance for sequential claims in one checker.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: two checkers, one finding per message, told to judge each on its own sources.

## 2026-11-29 reprobuild-pm has no specs/Spec-Writing.md and no specs/Milestones-Files.md

- Where: task prompt, Stage E ("read ... the repository's `specs/Spec-Writing.md`", "`specs/Milestones-Files.md`").
- What happened: `git ls-files | grep -i spec-writing` and `Milestones-Files` in reprobuild-pm `latest` 11a22a48 print nothing; the repository's directory is `spec/`, not `specs/`.
- Expected: a path that exists in each project, or a statement of which project's guide applies when the repository has none.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: used guides/Spec-Driven-Development.md only.

## 2026-11-29 The cluster had already been reviewed and filed twice today

- Where: task prompt, Stage A/B; candidates.json for cluster runquota-shared-memory-transport.
- What happened: reprobuild-pm already held records filed 2026-11-29 by batches rb-b8, r2rb-b13 and nsg-b1 for the same cluster. Four of the ten findings were duplicates of those records and four more were things the specs already state; only two were new. Checking all ten cost two checker sessions about 0.83M sub-agent tokens (sum of the ten reported usages).
- Expected: the manager to drop, before dispatch, findings whose title or location matches a record filed from the same cluster (a grep of `issues/` for the cluster name in `Source` would have flagged 1, 2, 9).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: proposed for campaign.md §3 step 2.1: run the tracker search before dispatching the check, and send a clear duplicate to the existing record's owner without a full check.

## 2026-11-29 reprobuild-pm's lifecycle names the demonstrated state `confirmed`, the task and the ah-lib guide say `open`

- Where: reprobuild-pm Provisional-Issue-Lifecycle.md §2.1 ("Then set `Status` to `confirmed`"); task prompt Stage D ("move the record to `open`"); guides/Provisional-Issues.md.
- What happened: the tracker's own records use both (`confirmed — in part`, `open (awaiting decision)`).
- Expected: one spelling.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: used `open (awaiting decision)`, as the tracker's newest records of the same cluster do.
