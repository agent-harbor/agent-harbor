<!-- cspell:disable -->

## 2026-11-28 The archive pickaxe is unusable in a blob:none clone of a large tracker

- Where: guides/Recording-Issues.md § "Searching the archive"; task step A ("clone with FULL history, for example `git clone --filter=blob:none`").
- What happened: `git log -i -S'<term>' -- issues/` in a blob:none clone of codetracer-pm (12,760 commits, 3,983 deleted issue paths) fetched blobs one by one. One term ran for more than 5 minutes and ended with exit code 119. `git backfill -- issues/` (git 2.54) returned in under a second and did not speed it up. I fell back to the ledger of deleted names (`git log --diff-filter=D --name-only -- issues/`, which needs only trees) plus a content grep of the live `issues/` and `milestones/` folders, and I read the related records.
- Expected: the guide names a search that works in the clone the task prescribes, or tells you to make a full blob clone of the tracker.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: say in Recording-Issues.md that `-S` needs blobs. In a partial clone, prefer the deleted-name ledger plus `git grep` over `git rev-list` restricted to issues/ after one batched blob fetch, or clone the tracker without a filter.

## 2026-11-28 The org filing policy has no provisional state

- Where: metacraft-dev-guidelines/policies/recording-issues.md "One file per issue" (Status `open / in-progress`); guides/Provisional-Issues.md "Trackers and filing guides with their own shape".
- What happened: both trackers (codetracer-pm and codetracer-trace-format-spec) use the org's Markdown header-table shape. Its Status row lists only open / in-progress, and the policy does not declare that vocabulary closed. I wrote `Status | provisional`, added Kind, Severity and Source rows, and put `## Confirmation` last, as the mapping table suggests. The guide says a closed vocabulary cannot hold a provisional issue. Whether this one is closed is not stated anywhere.
- Expected: the org policy states the provisional state, or says that its status list is open.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: add `provisional` (and `open (awaiting decision)`) to recording-issues.md.

## 2026-11-28 specs/Spec-Writing.md does not exist in these repositories

- Where: task step E ("read ... the repository's `specs/Spec-Writing.md` first").
- What happened: neither codetracer-pm nor codetracer-trace-format-spec has a Spec-Writing.md. The nearest is codetracer-pm `spec/Documentation-Conventions.md`, which covers status markers. I followed guides/Spec-Driven-Development.md.
- Expected: the prompt names the file a repository actually has, or says what to do when none exists.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: make the step read "the repository's spec-writing guide, if any (for example specs/Spec-Writing.md)".

## 2026-11-28 What happens to an open spec-text issue once the spec edit lands is not stated

- Where: task step E; guides/Provisional-Issues.md "Findings with no behaviour behind them" ("Close it with the decision").
- What happened: S1 and S2 were defects in the text, demonstrated by comparison. The spec edit removes the defect, but an agent's edit is only proposed until the owner reviews it, and the implementation still diverges. I deleted each record in its spec commit, naming it there. The S2 implementation work was already planned (CTFS-Keyed-Families CKF-6a), and I added the S1 implementation work to CKF-6a as a new deliverable instead of opening a second issue.
- Expected: the guide says whether an agent's spec edit closes the record, or whether the record stays open until the owner accepts the edit, and whether the gap goes in a new record or is a rewrite of the old one.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: state one rule, for example "close in the spec commit; the gap goes to a plan or a new issue; the owner's revert reopens it".

## 2026-11-28 "Demonstrated by a comparison" is ambiguous for a contradiction that needs reasoning

- Where: task step D; guides/Provisional-Issues.md adversarial-test table ("Two documents disagree and nothing implements either yet").
- What happened: for S1 and S2 the comparison settles the claim directly. A constant written in two places, or a cited section that does not exist, is shown by `grep`. For E4 the grep shows that both rules exist, but the conflict between them follows only from reasoning about a full chunk. I moved E4 to `open (awaiting decision)` and kept the reasoning in the record. A stricter reading would leave it provisional.
- Expected: the guide says whether a comparison has to show the disagreement itself or only the presence of both texts.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add one example of each kind to the table.

## 2026-11-28 check.md is a one-claim template, but the cap of two checkers forces five claims per checker

- Where: guides/check.md ("A check is of one claim"; about 30 tool calls); task rule "Cap sub-agent forks at two".
- What happened: each checker received five claims from one cluster and answered a JSON array. Their claims were independent of each other, but they were not independent of each other's reading: a checker read the same documents for all five.
- Expected: either one checker per claim, or a multi-claim variant of the template that says how to keep the claims apart.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: add a multi-claim output contract to check.md.

## 2026-11-28 The bundle provenance names paths that do not exist on this host

- Where: bundles/_/packed/_.md provenance ("repository: ~/m/dev/codetracer-specs").
- What happened: this host has no ~/m/dev. The workspace is ~/m, codetracer-specs was renamed codetracer-pm on 2026-10-02 (repos/codetracer-pm.toml `previously`), and the local ~/m/codetracer-pm checkout was older than the bundle commit. I cloned fresh, and confirmed that the snapshot commit 3b5b66a670d9 is in the history and that spec/Trace-Files/ is unchanged from it to the head.
- Expected: the provenance gives the remote URL, or the current repository name.
- Category: environment
- Project-agnostic? yes
- Follow-up: have gen_bundles.py record the remote URL as well as the local path.
