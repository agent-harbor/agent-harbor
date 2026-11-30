<!-- cspell:disable -->

## 2026-11-29 The owning tracker's lifecycle says `confirmed`, the campaign prompt says `open`

- Where: campaign prompt step D ("move the record to `open`"); `guides/Provisional-Issues.md` § "The lifecycle"; `reprobuild-pm/Provisional-Issue-Lifecycle.md` §2 and §2.1 step 6.
- What happened: reprobuild-pm's own lifecycle has `provisional` → `confirmed` → `in-progress`, with no `open` for a demonstrated defect. The agent-harbor guide and the prompt use `open`. Precedent (`filing-report-reprobuild.md`) filed measured findings as `open`.
- Expected: the prompt or guide says that the owning tracker's spelling wins (guide § "Trackers and filing guides with their own shape" implies it, the prompt does not).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: I used the tracker's spelling (`confirmed`) for a demonstrated record and say so in the report.

## 2026-11-29 A local clone of a blob:none clone fails

- Where: prompt step B ("each checker in its OWN working copy"), preflight.
- What happened: `git clone --no-local <partial clone>` and `git clone <partial clone>` both die with "lazy fetching disabled ... could not fetch ... from promisor remote". Checker copies had to be fresh network clones (several minutes for reprobuild).
- Expected: the prompt suggests `git worktree add` or a fresh `--filter=blob:none` clone from the remote for checker copies.
- Category: environment
- Project-agnostic? yes
- Follow-up: none needed beyond the hint.

## 2026-11-29 "No more than 10 unconfirmed issues for this project in total" has no counting rule

- Where: campaign prompt step C.
- What happened: reprobuild-pm already holds about 204 records whose Status starts `provisional`, from earlier reviews. Counted literally the bound is already exceeded tenfold and nothing could be filed.
- Expected: the bound says what it counts (this campaign's records, or records of this batch).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I counted only records this campaign files for reprobuild (this batch), which is at most 10 by construction.

## 2026-11-29 Two batches filed the same finding in the same hour

- Where: prompt step A ("Search open and resolved issues for each finding before you file it"); `guides/Provisional-Issues.md` § "Check it before you file it", step 3.
- What happened: batch ros-b1 (cluster `reproos-product-docs`) filed the installer disk-binding finding at 07:12 and amended the PRD at 07:14. My search ran at about 07:00, and I pushed my record of the same defect at about 07:40. I saw theirs only in the rebase, so I merged my evidence into their record and deleted mine (`9c389b9c`). The PRD text I had quoted for finding 1 had also changed underneath me.
- Expected: the campaign repeats the duplicate search just before the push (after `git fetch`), or tells sibling batches when their clusters share documents (both bundles held `spec/ReproOS-Installer-PRD.md`).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add "re-search after fetch, immediately before push" to the filing step.

## 2026-11-29 `git log -G` over `issues/` in a blob:none clone takes many minutes

- Where: prompt step A ("never `--depth`: the search of resolved issues reads history").
- What happened: a pickaxe over `issues/` history in the fresh `--filter=blob:none` clone of reprobuild-pm fetched blobs one at a time. After about 15 minutes it had covered two days of history and was detached by the anti-halt wrapper. The same search in the existing full local checkout `~/m/reprobuild-pm` took seconds.
- Expected: the prompt says that a resolved-issue content search needs blobs. It suggests `git fetch --refetch` without a filter for the tracker (it is small), or an existing full checkout read-only.
- Category: environment
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 `ah lint` applies only to `.org` records; this tracker is Markdown

- Where: prompt step C ("run `ah lint` on `.org` records").
- What happened: reprobuild-pm records are Markdown with a header table, so `ah lint` does not apply. I ran the tracker's own `just lint` pieces instead: markdownlint-cli2, typos and lychee, from `nix shell nixpkgs#…`. The dev shell would have built far more. `lint-plan` and `check-nim-snippets` were not run.
- Expected: the prompt names the per-tracker lint for Markdown trackers.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.
