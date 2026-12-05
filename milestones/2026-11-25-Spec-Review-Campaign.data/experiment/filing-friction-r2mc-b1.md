<!-- cspell:disable -->

# Friction notes r2mc-b1

## 2026-11-29 The bound "10 unconfirmed issues for this project" does not say how to count in a shared tracker

- Where: task brief, Stage C bound; guides/Provisional-Issues.md "Keep filing behind confirmation"; guides/campaign.md §1 step 7.
- What happened: metacraft-pm/issues holds records for several projects (metacraft-specs clusters, metacraft-dev-guidelines `policies-*` clusters, vm-harness). At start it had 11 `provisional` and 8 `provisional (awaiting decision)`. Counting the whole tracker, the bound is already exceeded and nothing could be filed; counting records whose Source cluster is a metacraft-specs cluster and which wait for a test, there are 5.
- Expected: the bound states its unit (tracker, project, campaign round) and whether `awaiting decision` records count (the guide says they do not count against the test bound, but have their own unstated bound).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: I counted per project by Source cluster, excluding awaiting-decision records (5 at start). The manager should confirm.

## 2026-11-29 "At most two sub-agents" against one checker per finding with no other findings in view

- Where: task brief Stage B; guides/campaign.md §3 step 2.3.
- What happened: ten findings need ten independent checks, and a checker must see only its own finding. Two sub-agents in total would each have to see five findings.
- Expected: the brief to say "two at a time".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I ran fresh checkers two at a time, each in its own clone.

## 2026-11-29 Four file_first candidates carry empty `fields`

- Where: candidates.json, file_first entries 4, 5, 6, 9 (and 8 has no Problem).
- What happened: the problem/trigger/fix text was only in answers/<cluster>.md; I copied it from there into the checker's claim (the finding's own text, not the finder's other output).
- Expected: the candidate extractor fills `fields` for findings whose answer uses bold run-in labels (`**Problem.**`, `**Scenario.**`).
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: fix the extractor's label parser.

## 2026-11-29 Round-2 candidates were not deduplicated against round-1 records

- Where: candidates.json file_first; metacraft-pm/issues records of 2026-11-28.
- What happened: 6 of the 10 file_first findings (F0, F1, F2, F3, F5, F9) are rediscoveries of records the 2026-11-28 round filed (two of them already `open`), and F7 overlaps a third. Each still costs a full independent check.
- Expected: the manager's selection of file_first to drop or mark findings whose documents and claim match an existing record, so the filing budget goes to new findings.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: a cheap title/area match against issues/ before ranking.

## 2026-11-29 SSH to github.com fails on this host

- Where: `git clone git@github.com:metacraft-labs/metacraft-pm.git`.
- What happened: "Host key verification failed." HTTPS with gh credentials works.
- Expected: either a known_hosts entry or the brief naming HTTPS.
- Category: environment
- Project-agnostic? yes
- Follow-up: none needed; used HTTPS.

## 2026-11-29 Stage E: "only for findings that are open after D" conflicts with the "spec lags code" case

- Where: task brief Stage E.
- What happened: F8 did not clear the bar (stale runbook, below the bar, never filed), so it is not `open` after D, yet the brief's case (2) says a verdict of `already specified` whose text a newer plan has replaced is worth a spec edit. I applied case (2) and marked the launch runbook deprecated (afdb75a), with the existing milestone BOA-M18 as its gap record.
- Expected: the brief says case (2) applies whatever the record status, or that it needs a record.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager to confirm; revert afdb75a if case (2) needs an open record.

## 2026-11-29 The repository has no specs/Spec-Writing.md, and `ah lint` does not apply

- Where: task brief Stage C ("run `ah lint` on `.org` records") and Stage E ("the repository's `specs/Spec-Writing.md`").
- What happened: metacraft-pm keeps Markdown records (header table) and has no `specs/` directory; its AGENTS.md names `policies/documentation-conventions.md` (in metacraft-dev-guidelines) and the status markers implemented/planned/in-progress/partial/deprecated. I read agent-harbor's `specs/Spec-Writing.md` (status lifecycle) instead, and linted the records with `markdownlint-cli2` and `typos` from nixpkgs (the repo's own `just lint-markdown` tools; not installed on the host).
- Expected: the brief names each repository's own writing guide and record linter.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: none.

## 2026-11-29 A finding's defeater lived in a repository the brief did not name

- Where: F8, Stage B/E.
- What happened: the replacement launch gate is in `metacraft-web/specs/Public/BackOffice-Production.milestones.org`, outside metacraft-pm. I read it read-only with `gh api` (branches dev and agents) to name the gap record; checkers could not read it.
- Expected: the brief lists the sibling repositories a cluster's documents point to.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: include cross-repo plan targets in the bundle's provenance.

## 2026-11-29 zsh expands `=====` in echo separators

- Where: Bash tool on this host (zsh).
- What happened: `echo =====` failed with "===== not found" (zsh equals expansion) and cut a compound command short.
- Expected: n/a; quote separators.
- Category: environment
- Project-agnostic? yes
- Follow-up: none.
