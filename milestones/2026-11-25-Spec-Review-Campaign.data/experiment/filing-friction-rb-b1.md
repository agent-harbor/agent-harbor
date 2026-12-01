<!-- cspell:disable -->

# Friction notes, batch rb-b1 (reprobuild-specs)

## 2026-11-28 The unconfirmed-issue bound does not say what it counts

- Where: task brief step C ("no more than 10 unconfirmed issues for this project in total"); guides/campaign.md §1 item 7 ("They count against your bounds"); guides/Provisional-Issues.md "Bound the backlog".
- What happened: `reprobuild-pm/issues/` at `e9c4cac6` already holds 173 records whose Status row begins `provisional` (by `grep -E '^\| *Status *\| *provisional'`). Read literally, campaign.md §1.7 makes the bound already exceeded, so this batch could file nothing provisional at all, which contradicts the batch design (`candidates.json` `cap: 10` equals the size of `file_first`).
- Expected: the bound states whether it counts the tracker's pre-existing provisional records or only records this campaign filed.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: I counted only records filed by this campaign for this project (none before this batch). Manager to confirm.

## 2026-11-28 The project's lifecycle spells the confirmed state `confirmed`, not `open`

- Where: task brief step D ("move the record to `open`"); guides/Provisional-Issues.md "Trackers and filing guides with their own shape".
- What happened: `reprobuild-pm/Provisional-Issue-Lifecycle.md` §2 uses `provisional` -> `confirmed` -> `in-progress`, Markdown records with a header table, not the `.org` shape. The guide says the project's own guide wins.
- Expected: the brief would name the project's spelling, or say "the project's demonstrated state".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: used the project's spelling (`confirmed`) and its Markdown shape; `ah lint` does not apply to `.md` records.

## 2026-11-28 "Each checker given only the finding's text" vs "at most two sub-agents"

- Where: task brief step B.
- What happened: ten findings, at most two checkers, and each checker must see only its own finding. Two long-lived checkers would each see five findings.
- Expected: say whether "two" bounds concurrency or the total.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: ran one fresh sub-agent per finding, never more than two at a time, each in one of two fixed working copies (c1, c2), given one finding.

## 2026-11-28 The spec-writing and milestones guides named by the brief do not exist in this repository

- Where: task brief step E ("the repository's `specs/Spec-Writing.md`", "`specs/Milestones-Files.md`").
- What happened: `reprobuild-pm` keeps specifications under `spec/` and has no `Spec-Writing.md` or `Milestones-Files.md` anywhere (`find . -iname '*spec-writing*' -o -iname 'Milestones-Files*'` prints nothing at `e9c4cac6`). Its conventions live in `metacraft-dev-guidelines/policies/` and `spec/Status-Taxonomy-And-Roadmap.md`.
- Expected: the brief names files that exist per project, or says "if present".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: used guides/Spec-Driven-Development.md, the repository's AGENTS.md and Status-Taxonomy-And-Roadmap.md.

## 2026-11-28 The archive pickaxe hangs in a `--filter=blob:none` clone

- Where: guides/Recording-Issues.md §"Searching the archive"; task brief step A (suggests `git clone --filter=blob:none`).
- What happened: `git log -i -S'<term>' -- issues/` in a blob-less clone of reprobuild-pm (1876 deleted issue files) fetches every historical blob one at a time; one term had not finished after 5 minutes and I killed it. The deleted-file ledger (`git log --diff-filter=D --name-only -- issues/`) needs only trees and finished; I searched its file names and read the hits with `git show <sha>^:<path>`.
- Expected: the guide says that the pickaxe in a partial clone needs the blobs first (for example `git backfill`, or a full clone of the tracker only), or offers the file-name ledger as the fast first pass.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: full-text search of deleted records was not done; file-name search only (stated in report).

## 2026-11-28 A checker scoped to the cited documents can miss an owner decision recorded elsewhere

- Where: guides/check.md step 2; Provisional-Issues.md "Check it before you file it" step 4.
- What happened: the checker for finding 0 upheld it in part (design, medium). At my re-read I found spec/Edge-Derived-Identities.md §3.3a "What no policy guarantees", where the owner accepts the very after-the-run window. Only a wider search turned it up.
- Expected: check.md asks the checker to search the whole corpus for recorded owner decisions on the behaviour ("owner accepts", "Owner decision"), not only around the citation; or the filer's re-read is named as the place that catches it.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: not filed; reported as an operator decision.

## 2026-11-28 Comparison documents draw findings that their normative specs already settle

- Where: candidates for Concept-Comparisons/ and Tool-Comparisons/ (findings 1, 3, 5, 7, 9).
- What happened: all five prior-art findings read a one-row, non-normative mapping as if it were a contract; all five were already specified in spec/. The one real defect (tool-direnv-vs-reprobuild.md is stale) is below the bar.
- Expected: hunt.md, or the cluster primer, tells the finder that comparison documents are not normative and that a claim about one must name the normative spec it is compared against.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: precision for the rb-prior-art-comparisons cluster was 0 of 5.
