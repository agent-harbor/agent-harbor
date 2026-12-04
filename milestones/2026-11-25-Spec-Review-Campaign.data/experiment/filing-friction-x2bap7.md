<!-- cspell:disable -->

# Friction notes, batch x2bap7 (agent-harbor/platform)

## 2026-11-29 candidates.json carries truncated titles and a stray field

- Where: `candidates.json`, `file_first` entries n=1, 2, 3, 9.
- What happened: `title` of n=2, 3 and 9 starts mid-sentence (split at a `/` in the heading, e.g. "Stripe agreement does not prove…", "closing event, grant and session grain…"); n=1 has `fields: {"Text": "### High"}`, the next section header of the answer. The full text is in `heading`, which I used.
- Expected: `title` is the whole first sentence; `fields` holds Problem/Trigger/Fix.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: the extractor should not split titles on `/` and should not take the next header as a field.

## 2026-11-29 The bound on unconfirmed issues was already reached when the batch started

- Where: brief, Stage C ("no more than 10 unconfirmed issues for this project in total"); `guides/Provisional-Issues.md` § "Keep filing behind confirmation".
- What happened: platform `issues/` at `dcc1fbe` holds 7 `provisional` and 3 `provisional (awaiting decision)` records, 10 in all, filed by earlier batches of this campaign. The guide counts the awaiting-decision ones "with the questions and not with the findings that wait for a test"; the brief says "in total". I counted all 10 as unconfirmed (the stricter reading), so nothing could be filed `provisional`; only findings demonstrated by a comparison over the documents were filed (`open`), as batch r2bah-b1 did.
- Expected: the brief names which statuses count, and the manager knows the bound is full before dispatching a batch.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: say whether `provisional (awaiting decision)` counts against the 10.

## 2026-11-29 The platform repository has no specs/Spec-Writing.md

- Where: brief, Stage E ("read … the repository's `specs/Spec-Writing.md` first").
- What happened: `agent-harbor/platform` has no `specs/Spec-Writing.md` (`ls specs` at `dcc1fbe`). I followed `guides/Spec-Driven-Development.md` alone.
- Expected: the brief names the spec-writing guide that governs a repository that has none of its own (perhaps agent-harbor's).
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: name the governing guide for platform specs.

## 2026-11-29 The pre-push gate is a no-op in a standalone platform clone

- Where: brief, Stage C ("product repositories: the `agents` branch, `repro check` as the pre-push gate").
- What happened: after `repro hooks ensure --vcs .`, `repro check --mode=pre-push` printed "not a workspace; nothing to enforce (no resolved manifest checkout at …/work/platform); pre-push gate is a no-op". The push went through the installed hook (no `--no-verify`); nothing ran. The repo's `.pre-commit-config.yaml` (prek) needs the parent agent-harbor checkout and was not run; I ran `nix run nixpkgs#prettier --check` with agent-harbor's `.prettierrc.json` on my records (pass). `specs/Platform-Commercial.md` already fails that check at `dcc1fbe`, before my edits.
- Expected: the brief says what counts as the gate for a submodule repository cloned alone (a parent workspace checkout, or prek from the parent).
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: name the gate for agent-harbor/platform, or provide a workspace checkout.

## 2026-11-29 What to do with the undemonstrated remainder of an open finding when the bound is full

- Where: `guides/Provisional-Issues.md` § "Confirming", step 8 ("split the record: the demonstrated part becomes `open`, and the rest stays provisional in a record of its own"); brief Stage C bound.
- What happened: F3 has a demonstrated contradiction and an undemonstrated gap. The split-off provisional record could not be filed (bound full), so it is in `ledger-waiting.json` (F3b), and the open record says only that the remainder is not part of it.
- Expected: the guide says the split-off half follows the bound like any new finding.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: one sentence in step 8.

## 2026-11-29 `check.md` asks checkers not to design fixes, but the brief gives them the finding's Fix text

- Where: brief Stage B ("given only the finding's text (problem, trigger, fix, documents)"); `guides/check.md` ("Do not design the fix or the test").
- What happened: the `heading` field mixes problem, trigger and fix in one paragraph, so the checker saw the fix. Both checkers judged the claim, not the fix; no harm seen.
- Expected: candidates carry the fields separately so the campaign can leave the fix out.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: extractor fills `fields`.
