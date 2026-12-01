<!-- cspell:disable -->

# Friction notes: r2mdg-b1

## 2026-11-29 The unconfirmed-issue bound was already full when the batch started

- Where: task prompt, Stage C ("no more than 10 unconfirmed issues for this project in total"); `campaign.md` bounds.
- What happened: metacraft-pm `issues/` already held exactly 10 `provisional` records whose `Observed in` names metacraft-dev-guidelines (all from round 1, 2026-11-28). Read literally, every new finding had to go to `ledger-waiting.json`. All five findings that held were settled by a comparison over the text or a scratch-repository git run, so I filed them `open` (demonstrated), which does not add to the unconfirmed count.
- Expected: the prompt says whether a finding demonstrated before filing counts against the bound (I read it as not counting), and the manager says the bound is already reached when it hands out a batch.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: state in `campaign.md` that the bound counts `provisional` records only, and have the manager include the current count in the batch prompt.

## 2026-11-29 The repository's documentation convention contradicts "the spec describes the ideal design only"

- Where: metacraft-dev-guidelines `policies/documentation-conventions.md` (no `specs/Spec-Writing.md` exists in this repository) against the task's Stage E and `Spec-Driven-Development.md` rule 2.
- What happened: `documentation-conventions.md` says the main body describes the _current implemented_ state and planned changes go in "Planned Changes" sections. That is why `branching-policy.md` § Landing on PR-Gated Mainlines and the promotion guide's preamble say that required checks are not declared yet (finding policies-git-branching-landing 1). Under the operator's rule those notes belong in a plan; under the repository's rule they belong in the text. I edited nothing for that finding.
- Expected: one rule for policy repositories. If they keep current-state notes, Stage E applies to them only as far as their own convention allows.
- Category: spec-gap
- Project-agnostic? no
- Follow-up: operator decision, then align `documentation-conventions.md` or the campaign prompt.

## 2026-11-29 `just check` in metacraft-dev-guidelines fails at HEAD with today's nixpkgs markdownlint

- Where: metacraft-dev-guidelines `Justfile` `check-markdown`, run as the Justfile header says (`nix shell nixpkgs#markdownlint-cli2 ... -c just check`).
- What happened: markdownlint-cli2 0.21.0 (markdownlint 0.40.0) reports 225 findings, almost all MD060 (table-column-style), against a budget of 0. The same 225 appear on an untouched checkout of `8e268e8`; my two commits add none (the sorted finding lists are identical). `check-links` passed (0 in-repo broken links). I landed the two docs commits with the lint red for reasons that predate them.
- Expected: the tool is pinned, so the gate means the same thing on every machine.
- Category: tool-defect
- Project-agnostic? no
- Follow-up: pin markdownlint in the repository, or disable MD060 in its config.

## 2026-11-29 A finding that the spec edit fixes completely is filed, confirmed and closed in one session

- Where: `Provisional-Issues.md` lifecycle against task Stage E ("every spec commit must name its gap record").
- What happened: for the stabilisation-branch deletion race the fix is in the guide text, and no code implements the steps. Following the stages gave three pm commits (file `open`, then close by deletion) around one spec commit. I did it that way, so the archive keeps the evidence, but neither guide says whether such a finding should be filed at all.
- Expected: the guide says what a finding fixed entirely by its spec edit gets: a record that is filed and closed, or only the spec commit with the evidence in its message.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: one sentence in `Provisional-Issues.md` § Confirming or in `campaign.md`.

## 2026-11-29 SSH to GitHub fails on this host

- Where: preflight clone.
- What happened: `git clone git@github.com:...` failed with "Host key verification failed." HTTPS with the `gh` credential worked, and pushes went over HTTPS.
- Expected: the batch prompt names the transport that works on the host.
- Category: environment
- Project-agnostic? no
- Follow-up: none needed if HTTPS is the norm here.
