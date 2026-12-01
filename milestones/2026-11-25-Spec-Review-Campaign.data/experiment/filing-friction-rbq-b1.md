<!-- cspell:disable -->

# Friction notes — rbq-b1 (reprobuild-specs+runquota)

## 2026-11-29 The tracker's lifecycle says `confirmed` where the task says `open`

- Where: task stage D ("move the record to `open`"); guides/Provisional-Issues.md lifecycle table; reprobuild-pm/Provisional-Issue-Lifecycle.md §2.
- What happened: reprobuild-pm's own lifecycle names the demonstrated state `confirmed` (provisional → confirmed → in-progress). The ah-lib guide and the task say `open`.
- Expected: one vocabulary, or the guide saying explicitly that the tracker's own spelling wins for the status value.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: used the tracker's spelling (`confirmed`), as precedent ("Format: the tracker's own") and campaign.md §1.4 suggest.

## 2026-11-29 "At most two sub-agents" against "each checker sees only one finding"

- Where: task stage B; guides/check.md (one {{CLAIM}} per check); Provisional-Issues.md "Check it before you file it" step 4.
- What happened: ten findings, at most two sub-agents, and each checker must see only its finding's text, never other findings. Two long-lived checkers would each see five findings.
- Expected: the task to say whether "two" is a concurrency cap or a total.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: read it as a concurrency cap: one fresh checker per finding, never more than two at a time, alternating between two working copies (checkA, checkB).

## 2026-11-29 Half of `file_first` has empty `fields`

- Where: candidates.json, the five `runquota-protocol-and-admission` entries.
- What happened: `fields` is `{}` for every finding of that cluster; Problem/Scenario/Fix exist only in answers/runquota-protocol-and-admission.md.
- Expected: candidates.json to carry the finding text for every cluster (the parser seems to miss bold-run-in `**Problem.**` paragraphs).
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: extracted Problem and Scenario from the answer by heading number, and gave the checker only those (no Fix, no other finding).

## 2026-11-29 The bound on unconfirmed issues has no stated scope

- Where: task stage C ("no more than 10 unconfirmed issues for this project in total"); campaign.md §1.7.
- What happened: reprobuild-pm already holds about 190 provisional records (about 20 on RunQuota). Counted literally, the bound is reached before the first filing.
- Expected: the bound to say whether earlier campaigns' records count.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: counted only this batch's records against the bound, as the manager presumably intends (the batch has exactly 10 file_first findings).

## 2026-11-29 Provenance paths do not exist on this host

- Where: bundles/_/packed/_ provenance header (`repository: ~/m/dev/reprobuild-specs`, `~/m/dev/runquota`); precedent reports (`~/m/dev/repos/...`).
- What happened: this host has `~/m/reprobuild-pm`, `~/m/runquota`, `~/m/repos/*.toml`; no `~/m/dev`. The bundle names the pre-rename repository `reprobuild-specs`.
- Expected: provenance to name the remote URL as well as the local path.
- Category: environment
- Project-agnostic? yes
- Follow-up: resolved via `~/m/repos/reprobuild-pm.toml` (`previously = reprobuild-specs`) and fresh full-history clones of the GitHub remotes.

## 2026-11-29 The checker's working copy lacked the repository that implements the cited extension

- Where: task stage B ("each in its OWN working copy ... and the repositories"); check.md "Where to read".
- What happened: O5 cites the observation store's `ext_repro_action`, which reprobuild implements. The checker had reprobuild-pm and runquota only, and concluded from the plan that M17 was "next, not implemented". It is implemented on reprobuild `agents` (`tests/integration/t_ext_repro_action_rows.nim`), and its code and `docs/stats.md` settle the finding.
- Expected: the repositories for a check to be every repository that implements a cited spec section, not only the ones named in the bundle's provenance.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I read reprobuild myself after the check, corrected the record (it says the checker's belief was wrong), and confirmed the finding by comparison.

## 2026-11-29 No lifecycle row for "spec and implementation disagree, confirmed by comparison"

- Where: task stage D; reprobuild-pm Provisional-Issue-Lifecycle.md §2.1 (the "what counts as an adversarial test" table); guides/confirm.md.
- What happened: O5 turned out to be the spec promising a `hit` row while reprobuild's documented contract says there is none. The task says a comparison over documents demonstrates such a finding; the tracker's lifecycle says "the spec and the code disagree" needs "a test that holds the code to whichever statement governs", which cannot be written before the owner chooses.
- Expected: one rule. Either a comparison confirms a spec/implementation disagreement (and the regression test waits on the decision), or it does not.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: followed the task: `confirmed` with the comparison command and output under "Confirmation", plus a "Needs owner decision" section; the regression test is described for after the decision.

## 2026-11-29 markdownlint in reprobuild-pm cannot be run on single files

- Where: reprobuild-pm `just lint-md` (`markdownlint-cli2 "**/*.md" "!repomix/**"`), and its config's own globs.
- What happened: passing a file list still lints the whole repository (59 existing errors in other files), so a per-record check has to filter the output.
- Expected: a way to lint only the changed records, or a clean baseline.
- Category: tool-defect
- Project-agnostic? no
- Follow-up: filtered the whole-repo output for the nine files I touched: no errors. `typos` on the nine files: exit 0.

## 2026-11-29 `ah lint` does not apply here

- Where: task stage C ("run `ah lint` on `.org` records").
- What happened: reprobuild-pm records are Markdown (`issues/*.md`, header table), so there was no `.org` record to lint.
- Expected: the task to name the tracker's own checks for Markdown trackers.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: ran the tracker's own `markdownlint-cli2` and `typos` in its dev shell, and a relative-link check.
