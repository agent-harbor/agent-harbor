<!-- cspell:disable -->

## 2026-11-28 A blob:none clone makes the archive pickaxe hang

- Where: session prompt §A ("Clone with FULL history, for example `git clone --filter=blob:none`"); guides/Recording-Issues.md §"Searching the archive".
- What happened: `git log -i -S'<term>' -- issues/` in a `--filter=blob:none` clone of metacraft-pm (1926 commits) fetched blobs lazily, one per commit, and 27 search terms had not finished after more than two minutes. A plain full clone took 5 s, and the same loop then finished in seconds.
- Expected: the guide's history check (`git rev-parse --is-shallow-repository`) passes for a blob-filtered clone, but the pickaxe needs blobs. The guide or the prompt should say "a full clone (no filter) for the tracker repository; blob:none is fine only for repositories you only read at a tip".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: amend the campaign prompt's example and Recording-Issues.md's "Searching the archive".

## 2026-11-28 The tracker's own policy has no provisional status, but the tracker uses one

- Where: metacraft-dev-guidelines `policies/recording-issues.md` (record shape: `Status | open / in-progress`); guides/Provisional-Issues.md §"Trackers and filing guides with their own shape".
- What happened: the guide says a filing guide with a closed vocabulary and no provisional state cannot hold a provisional issue. metacraft's policy lists only open / in-progress, yet metacraft-pm already holds 13 `provisional` and `provisional (awaiting decision)` records from earlier campaign batches. I followed the tracker's practice.
- Expected: metacraft's `recording-issues.md` adopts `provisional`, `provisional (awaiting decision)` and `open (awaiting decision)` with the Kind/Severity/Source rows and a `## Confirmation` section, so the practice has a written rule.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: proposal to whoever owns metacraft-dev-guidelines `policies/recording-issues.md`.

## 2026-11-28 The unconfirmed-issue bound is shared across batches and the question bound has no number

- Where: session prompt §C ("no more than 10 unconfirmed issues for this project in total"); guides/Provisional-Issues.md §"Keep filing behind confirmation" ("Bound the questions more tightly").
- What happened: another batch had filed 5 provisional dev-guidelines records earlier the same day, so only 5 places were left; a concurrent batch could take the same places between my count and my push (I recounted just before pushing). This batch adds 3 records awaiting decision (2 provisional, 1 open). The guide asks for a smaller limit on questions but names none.
- Expected: the prompt says the bound is per project across batches and how to count it (which status values, the `Observed in` repository); the guide or the campaign spec gives the question limit.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: state the counting rule in campaign.md; set a default question limit.

## 2026-11-28 The prompt names a `specs/Spec-Writing.md` that this repository does not have

- Where: session prompt §E ("read ... the repository's `specs/Spec-Writing.md` first").
- What happened: metacraft-dev-guidelines has no `specs/` directory. I used `policies/documentation-conventions.md` (which AGENTS.md imports) and the Spec-Driven-Development guide copy.
- Expected: "the repository's spec-writing rules (for example `specs/Spec-Writing.md`, or the documentation conventions its AGENTS.md names)".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: reword the prompt.

## 2026-11-28 metacraft-dev-guidelines' own gate fails at a clean head with the linter its Justfile suggests

- Where: metacraft-dev-guidelines `Justfile` (`nix shell nixpkgs#markdownlint-cli2 nixpkgs#lychee nixpkgs#jq -c just check`), recipe `check-markdown` (budget 0).
- What happened: with nixpkgs' markdownlint-cli2 v0.21.0 (markdownlint v0.40.0), `just check-markdown` reports 227 findings at an untouched `cff5b37` (mostly MD060 table-column-style, a rule newer than the budget). I judged my edits by diffing the findings against that baseline: they add none and remove 2. `check-links` passes at budget in both trees.
- Expected: the Justfile pins the linter version the budget was measured with, or the config disables rules newer than it.
- Category: tool-defect
- Project-agnostic? no
- Follow-up: record in metacraft-pm issues if nobody has. I did not file it, because the bound applies to this project and it is not a finding of this batch.

## 2026-11-28 check.md is written for one claim; two checkers for ten claims means batches

- Where: guides/check.md; session prompt §B (at most two sub-agents).
- What happened: with a cap of two checkers, each one got five claims of one cluster. I added a sentence telling each checker to treat every claim independently and asked for a JSON array. Both checkers stayed within budget (22 and 27 tool calls for five claims each).
- Expected: check.md has a batch variant or says how to batch.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: add a "several claims" section to check.md.

## 2026-11-28 Stages C and D overlap for findings a comparison settles; stage E is silent when no gap remains

- Where: session prompt §C/§D/§E; guides/Provisional-Issues.md §"Check it before you file it" step 1/5.
- What happened: for findings settled by a grep or a shell probe, the guide says to file them `open` with the output, so they were never `provisional` in the tracker. I count them as "moved to open". For F07 and F09 the implementation already matched the corrected text, and for F01 the remaining work is in an existing plan. The prompt says "then file the gap", but there was none to file, so I closed those records by deleting them, as the tracker's policy says, with each closing commit naming its spec commit.
- Expected: the prompt says that a finding a comparison settles is filed `open` directly, and that a record whose spec fix leaves no gap is closed.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: amend campaign.md.
