<!-- cspell:disable -->

# Friction notes, batch y4ap9 (agent-harbor/platform)

## 2026-11-29 candidates.json gives every finding empty `docs` and one merged `Location` field

- Where: `candidates.json`, all ten `file_first` entries.
- What happened: `docs` is `[]` for every finding, and `fields` has a single key `Location` that holds the location, the problem, the scenario and the fix in one string. Documents had to be read out of the prose; the checkers necessarily saw the fix text.
- Expected: `docs` lists the cited documents; `fields` separates Problem, Trigger and Fix so the fix can be withheld from checkers (`check.md`: "Do not design the fix").
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: the extractor should split on the `**Precise problem**` / `**Concrete scenario**` / `**Specific fix**` markers this reviewer uses, and fill `docs` from the Location line.

## 2026-11-29 The platform bound on unconfirmed issues was already full at dispatch (second batch in a row)

- Where: brief Stage C; `guides/Provisional-Issues.md` § "Keep filing behind confirmation".
- What happened: platform `issues/` at `48c7ebd` holds 7 `provisional` and 3 `provisional (awaiting decision)` records (10). Batch x2bap7 reported the same state this morning. Every finding of this batch that can only be filed `provisional` went to `ledger-waiting.json`; only comparison-demonstrated findings were filed (`open`).
- Expected: the manager does not dispatch a filing batch to a project whose bound is full without saying so, or the brief says that such a batch files `open` records and ledger entries only.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: the manager checks the bound before dispatch.

## 2026-11-29 A finding duplicates another batch's ledger entry, and no guide says how to dedupe against ledgers

- Where: `guides/Recording-Issues.md` § "Before filing" step 2 (searches `issues/`, plans and history); brief Stage A.
- What happened: F5 (BYOS payer ambiguous for a user in several organizations) is the same defect as entry F10 of `~/spec-review-filing/x2bap7/ledger-waiting.json`, checked and upheld there today. It is in no tracker, so the guide's search does not find it. I found it only because I read the sibling batch's report for precedent.
- Expected: the campaign keeps one project-wide ledger (or the brief names the sibling ledgers to search), so a waiting finding is not checked twice and is not filed twice when a place frees.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: merge per-batch `ledger-waiting.json` files into one per project.

## 2026-11-29 The HOLD on pushing to `agents` conflicts with "Push immediately"

- Where: brief Stage C HOLD; `guides/Recording-Issues.md` § "Before filing" step 5 ("An issue is recorded when it is on the mainline branch ... Do not batch them to push at the end of a session").
- What happened: platform's tracker is `issues/` on `agents`, and the HOLD forbids any push there. Records and spec commits are local only (listed under "pending push to agents" in `report.md`). Until they land, by the guide's definition nothing is recorded, and a parallel batch searching the tracker cannot see them.
- Expected: a temporary landing branch (e.g. `campaign/y4ap9`) that other sessions can search, or the guide acknowledging a held landing.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: name a branch for held records.

## 2026-11-29 Two checkers for ten findings means four claims per checker, but `check.md` is written for one

- Where: brief Stage B ("at most two sub-agents"); `guides/check.md` ("A check that has made more than about thirty tool calls has become a review").
- What happened: I put four claims in each checker prompt and replaced the thirty-call bound with about twelve per claim. The template's single `{{CLAIM}}` slot and single-object output had to be adapted to an array.
- Expected: `check.md` has a multi-claim form, or the brief allows a checker per claim.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: add a batched variant of `check.md`.

## 2026-11-29 platform has no specs/Spec-Writing.md (also reported by x2bap7)

- Where: brief Stage E.
- What happened: no `specs/Spec-Writing.md` in platform at `48c7ebd`; I followed `guides/Spec-Driven-Development.md`.
- Expected: the brief names the governing spec-writing guide for platform.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: as x2bap7.
