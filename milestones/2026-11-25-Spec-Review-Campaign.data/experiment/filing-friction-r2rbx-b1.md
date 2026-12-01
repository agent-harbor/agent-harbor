<!-- cspell:disable -->

# Friction notes, batch r2rbx-b1

## 2026-11-29 Second-round batch re-files the first round's findings

- Where: candidates.json `file_first`; campaign stage A/B
- What happened: 9 of the 10 `file_first` findings are already records in reprobuild-pm `issues/`, five of them filed or extended today by batches rbx-b1/rbx-b2 from the same three clusters (bundles at the same commits for reprobuild, and the same cited text in reprobuild-pm). The reviewer was given the material again without the records that already answer it, so it found the same things again. Each still costs an independent check.
- Expected: either the bundle for a re-review carries (or the manager filters against) the tracker's records on those documents, or `file_first` is de-duplicated against the tracker before a batch is dispatched.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager to de-duplicate candidates against the tracker (title/grep over `issues/`) before dispatch.

## 2026-11-29 The unconfirmed bound is ambiguous against a tracker with ~215 provisional records

- Where: campaign prompt stage C ("no more than 10 unconfirmed issues for this project in total")
- What happened: reprobuild-pm holds 48 records whose Status starts `provisional — needs an adversarial confirmation test` plus other provisional spellings (215 files match `provisional` in the Status row). Read literally the bound was exceeded before the batch began. As ros-b1 did, I read it as this batch's filings.
- Expected: the prompt says whether pre-existing records count.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none for this batch (it filed no new provisional record, see report).

## 2026-11-29 `echo =====` in zsh is an equals expansion

- Where: Bash tool (zsh) while printing separators
- What happened: `echo =========` failed with "======== not found" and the compound command exited 1 after the output it had printed.
- Expected: nothing; quote separators.
- Category: environment
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 Checker task files placed by parity went to the wrong working copy

- Where: my dispatch of `check.md` (two working copies, c1/c2, one task file each)
- What happened: I generated each checker prompt with its working copy chosen by finding number (odd c1, even c2), then dispatched by whichever copy was free. F08's prompt named c2 but ran in c1, and F09's named c1 but ran in c2. Both copies were at identical commits and each answer file was moved out before the next checker started, so no checker saw another's answer. But the "own working copy" rule held by luck, not by construction.
- Expected: the campaign names one copy per concurrent slot and fills `{{REPOSITORIES}}` at dispatch time, not at generation time.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: `ah fleet hunt` should fill the placeholder when it assigns the slot.

## 2026-11-29 Checkers find the tracker's duplicate anyway

- Where: guides/check.md "Do not look for a duplicate ... Do read the issue records its citations name"
- What happened: F01, F04 and F09's checkers read the existing records because the cited specs link to them (LF-7 links its issue; the spec amendment commit names its record). That is allowed by the template and it helped. But the verdict then partly reflects the record, not only the sources.
- Expected: say whether a record a spec links counts as a citation, or ask the checker to report separately what the sources alone support.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 `git grep` over a branch of a blob:none clone stalls

- Where: checkers and my own checks, reprobuild partial clone
- What happened: `git grep <pattern> origin/agents -- .` fetched blobs one by one and passed the 120 s tool timeout (I stopped one run with TaskStop; a checker reported the same). `git show <ref>:<path> | grep` on named paths was instant.
- Expected: the campaign prompt (stage A) asks for a blob:none clone and could add "grep named paths, or check the branch out" for wide searches.
- Category: environment
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 markdownlint-cli2 lints the whole repository whatever paths are given

- Where: reprobuild-pm `.markdownlint-cli2` config (globs `**/*.md`); Justfile `lint-md`
- What happened: `nix shell nixpkgs#markdownlint-cli2 --command markdownlint-cli2 <three records>` linted 1754 files and exited 1 with 57 errors, none in the three records (checked by filtering the output on their names). `typos` on the three records exited 0. markdownlint, typos and lychee are not on PATH here, so I reached them through `nix shell nixpkgs#...`, not the repository's dev shell. lychee was not run.
- Expected: a per-file lint entry point (`just lint-md-files <paths>`), or a note in the filing guide that the exit code reflects the repo.
- Category: tool-defect
- Project-agnostic? no
- Follow-up: the 57 pre-existing errors belong to other records and specs; not touched.

## 2026-11-29 The prompt's `specs/Spec-Writing.md` does not exist in reprobuild-pm

- Where: campaign prompt stage E
- What happened: reprobuild-pm keeps specs under `spec/` and has no Spec-Writing.md. No spec was edited this batch, so it did not block anything.
- Expected: "the repository's spec-writing guide, if any".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none (ros-b1 reported the same).
