<!-- cspell:disable -->

# Friction notes, batch r2rbq-b1

## 2026-11-29 Half of file_first has empty `fields`

- Where: `candidates.json`, the five `runquota-protocol-and-admission` entries of `file_first`.
- What happened: `fields` is `{}` for all five; only `title` and `heading` were filled. The Problem/Trigger/Fix text exists only in `answers/runquota-protocol-and-admission.md`, which the brief says not to hand to checkers.
- Expected: the extractor fills `fields` for every finding, so the checker's text comes from `candidates.json` alone.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: I extracted the finding's own `### n.` section (Problem, Trigger, Fix, nothing else) from the answer and gave the checker only that. The extractor's heading regex probably misses the `**Problem.**` paragraph style this answer uses.

## 2026-11-29 A round-2 batch re-finds round-1 records that are still provisional

- Where: brief, Stage A/C ("a duplicate gets evidence added to the existing record"); `Provisional-Issues.md` § "Check it before you file it" step 3.
- What happened: 8 of the 10 `file_first` findings are re-statements of records filed hours earlier by round 1 (batch rbq-b1, 04:11-04:18 the same day) or of 2026-11-12 records, none confirmed or fixed yet. The round-2 review read `f263a7e8`, after those records were filed, so it re-reviewed unfixed text, not "improved" text.
- Expected: the campaign either withholds clusters whose round-1 records are still provisional, or the candidates carry the round-1 record each finding maps to, so the batch spends its checks on new findings.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I still checked each one (the precision count needs it) and added a dated "re-found" entry to each existing record's Evidence instead of a new record.

## 2026-11-29 The backlog bound was exceeded before the batch began

- Where: brief, Stage C ("no more than 10 unconfirmed issues for this project in total"); `Provisional-Issues.md` § "Keep filing behind confirmation".
- What happened: `reprobuild-pm/issues/` already holds 26 provisional records whose Area or Observed-in names RunQuota. Any new finding that holds therefore goes to `ledger-waiting.json`; nothing new can be filed.
- Expected: the manager checks the bound before assigning a batch, or the brief says whether the bound counts the project's whole tracker or this campaign's filings.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: counted with `grep -l '^| *Status *| *provisional'` then Area/Observed-in naming runquota; new holding findings to the ledger.

## 2026-11-29 The tracker says `confirmed`, the brief says `open`

- Where: brief Stage D ("move the record to `open`"); `reprobuild-pm/Provisional-Issue-Lifecycle.md` §2 (`provisional` -> `confirmed` -> `in-progress`).
- What happened: the tracker's own vocabulary has no `open` for a demonstrated finding.
- Expected: the brief defers to the tracker's own spelling, as `Provisional-Issues.md` § "Trackers and filing guides with their own shape" already does.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: used the tracker's spelling.

## 2026-11-29 "At most two sub-agents" and "never other findings" pull in different directions

- Where: brief Stage B and Rules ("Cap sub-agent forks at two").
- What happened: two checkers for ten findings means each sees five findings, which the same sentence forbids; a fresh checker per finding means ten sub-agents.
- Expected: say "at most two at a time".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: one fresh checker per finding, at most two running at once, each pair in its own working copy (chk1, chk2).

## 2026-11-29 A local clone of a blob:none clone fails

- Where: Stage B, making the checkers' working copies.
- What happened: `git clone <local partial clone>` of runquota failed with "protocol error: bad pack header"/"possible repository corruption on the remote side" when it fetched the other branches; the reprobuild-pm one happened to work.
- Expected: the guide's advice for "own working copy" names a method that works with partial clones (a fresh `--filter=blob:none` clone from the remote, or `git worktree add`).
- Category: environment
- Project-agnostic? yes
- Follow-up: re-pointed `origin` at GitHub and fetched `dev`/`agents` with `--filter=blob:none`.

## 2026-11-29 The tracker's Markdown gate needs tools the plain clone does not have

- Where: Stage C, `reprobuild-pm` `just lint-md` / `just lint-spelling` (`markdownlint-cli2`, `typos`, taken from the dev shell by `tools/run_with_dev_shell_tools.sh`).
- What happened: neither tool is on PATH outside the dev shell, and `just lint-md` lints the whole repository (57 existing errors in other files), so it cannot tell a new record's errors from old ones.
- Expected: the filing guide names a per-file check for a new record.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: ran `nix shell nixpkgs#typos nixpkgs#markdownlint-cli2` on the nine touched files only: 0 errors, typos exit 0. Not the dev shell's pinned versions.
