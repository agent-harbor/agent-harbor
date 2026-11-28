<!-- cspell:disable -->

# Friction notes — mdg-b1

## 2026-11-28 The checker cap and checker independence pull against each other

- Where: task brief Stage B ("at most two sub-agents as independent checkers ... each given only the finding's text ... never ... other findings"); guides/check.md (one claim per check).
- What happened: ten findings, two checkers allowed, and a checker may not see other findings. Giving each checker five findings would show it the other four.
- Expected: the brief to say whether "two" caps concurrency or the total.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: read "two" as a concurrency cap: one fresh sub-agent per finding, at most two running, each slot with its own working copy.

## 2026-11-28 The repository sidecar names no governing pm repository for metacraft-dev-guidelines

- Where: metacraft-dev-guidelines `policies/recording-issues.md` §"Finding the governing pm repository"; workspace `repos/metacraft-dev-guidelines.md`.
- What happened: the sidecar holds one line of description and names no governor; metacraft-pm's README and AGENTS.md do not say they govern it either. Step 3 of the lookup ("no pm repository can be named") sends the issue to metacraft-pm, which is where earlier dev-guidelines records already are, but the same step also asks for a manifest-defect record.
- Expected: the sidecar names `metacraft-pm`.
- Category: spec-gap
- Project-agnostic? no
- Follow-up: filed in metacraft-pm by precedent; reported to the manager rather than filing a manifest record outside this batch's scope.

## 2026-11-28 Candidates carry no quotes, so the checker's citations name only document and section

- Where: guides/check.md `{{CITATIONS}}` ("each with ... the quoted text"); candidates.json `fields`.
- What happened: the findings have Problem/Scenario/Fix and a section heading but no quoted text; the citations handed to checkers say "No quote was supplied: find the text".
- Expected: candidates to carry the quotes the finder relied on, or the template to say how to cite a finding without them.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: checkers locate and quote the text themselves.

## 2026-11-28 The archive pickaxe is unusably slow in the blobless clone the brief asks for

- Where: Recording-Issues.md § Searching the archive (`git log -i -S/-G ... -- issues/`); task brief Stage A (`git clone --filter=blob:none`).
- What happened: fourteen `git log -G` searches over metacraft-pm's `issues/` history did not finish in 120 s: each commit's blobs are fetched lazily, one round trip at a time. I stopped it and instead listed the 98 deleted records (`git log --diff-filter=D --name-only`), read each back with `git show <c>^:<path>` into scratch, and grepped those with the live files.
- Expected: the guide to name a search that works in a partial clone, or the brief to say a blobless clone needs `git fetch --refetch`/a full clone for the pickaxe.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the deleted-file read-back recipe to Recording-Issues.md as the partial-clone form.

## 2026-11-28 metacraft-dev-guidelines' markdown gate cannot be reproduced with the linter nixpkgs provides

- Where: metacraft-dev-guidelines `Justfile` `check-markdown` / `tools/check-markdown.sh` (counts taken with markdownlint-cli2 v0.18.1); the repository has no dev shell that pins it.
- What happened: `nix shell nixpkgs#markdownlint-cli2 -c just check` runs v0.21.x, whose MD060 rule adds 227 findings repo-wide, so the budget of 0 fails regardless of the change. I compared the edited file against an unmodified clone instead (0 findings in both).
- Expected: the repository pins its linter version (flake or devshell), as its own policies require of other repositories.
- Category: environment
- Project-agnostic? no
- Follow-up: report to the manager; not filed (outside this batch).

## 2026-11-28 Stage E's "file the gap" meets the guide's "close it in the commit that makes the edit"

- Where: task brief Stage E; Provisional-Issues.md § Findings with no behaviour behind them ("Close it with the decision ... the issue is closed in the commit that makes it").
- What happened: after the F2 policy edit the contradiction was gone, and the only remaining gap between today and the described design (package-distribution §12 fast-forwarding `stable`) was already the subject of an open record. Filing a new gap issue would have duplicated it.
- Expected: the brief to say that when the gap is already recorded, the gap filing is an appended entry on that record.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: closed the F2 record as fixed and appended a dated entry to the existing record.

## 2026-11-28 metacraft-pm's committed hooks are not installed in a fresh clone

- Where: metacraft-pm `.pre-commit-config.yaml` (install with `prek install`); task brief Stage C ("land through the repository's own rules").
- What happened: a fresh clone runs no hook on commit, so nothing gated the pushes except the checks I ran by hand (markdownlint, typos, check-links).
- Expected: either a documented pre-push check for record-only commits or an install step in the clone instructions.
- Category: environment
- Project-agnostic? no
- Follow-up: none; stated in the report.
