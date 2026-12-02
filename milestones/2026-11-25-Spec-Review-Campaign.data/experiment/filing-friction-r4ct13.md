<!-- cspell:disable -->

## 2026-11-29 The unconfirmed-issue bound does not say whether comparison-confirmed findings count

- Where: session prompt, Stage C ("no more than 10 unconfirmed issues") and Stage D; guides/Provisional-Issues.md "Bound the backlog".
- What happened: codetracer-pm already held exactly 10 `provisional` spec-review records when this batch started. Stage C says to file what holds as provisional and Stage D says to move it to open, so a literal reading puts every finding in the ledger. Provisional-Issues.md §"Check it before you file it" step 1 says a measured finding is filed `open` directly. I filed the two findings that a comparison over the documents settles (F6, F7) `open`, and put the two that need a live run (F1, F5) in `ledger-waiting.json`.
- Expected: the prompt says that a finding demonstrated by a comparison before filing is filed `open` and does not count against the provisional bound.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: reword Stage C/D of the campaign prompt.

## 2026-11-29 candidates.json titles are fragments and `docs` names stream members

- Where: candidates.json, file_first entries 3, 7, 8, 9.
- What happened: `title` is the tail of the finding after a split on "/" or "–" (for example "Nim encode–decode vectors, including a nonempty value and a chunk boundary."), and `docs` lists `steps.dat` / `values.dat`, which are trace members, not documents. `fields` is empty for every entry. The full finding exists only in `heading`.
- Expected: the title is the finding's claim, `docs` lists only specification paths, and Problem/Trigger/Fix are split into `fields`.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: fix the splitter in the candidate extractor.

## 2026-11-29 Half of the batch re-raised findings that earlier rounds had already filed

- Where: the ctfs-seek-reader-and-format-evolution bundle and review.
- What happened: F2, F3, F4 and F8 duplicate records filed from the same cluster on 2026-11-28 and 2026-11-29, and F0 and F9 describe states the code had already left. The bundle contains the specs, not the open records about them, so the reviewer could not know.
- Expected: the bundle of a cluster that was already filed lists the open records about its documents (titles and paths), so the reviewer is asked for new findings.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: add the open-records list to the bundle generator.

## 2026-11-29 The repository's convention closes a record in the spec commit, so a confirmed record lives one commit

- Where: Stage E ("every spec commit must name its gap record"); codetracer-pm convention (for example f943fed8, "Closes issues/...", the record deleted).
- What happened: for F6 I filed the record `open` (945d0a04) and then closed it in the spec commit (1bf6d956), moving the implementation obligation to a CKF-5 milestone line. The record survives only in history. This follows the repository, but a later "review the improved spec from a clean state" pass will not see it among open records.
- Expected: the prompt says whether a record whose spec part is fixed is closed (and its remaining work moved to a milestone) or kept open until the code matches.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: manager decision.

## 2026-11-29 The repository's Spec-Writing.md that Stage E names does not exist here

- Where: Stage E, "the repository's `specs/Spec-Writing.md`".
- What happened: codetracer-pm has `spec/`, not `specs/`, and no Spec-Writing.md. I used guides/Spec-Driven-Development.md and `spec/Documentation-Conventions.md` is the nearest local guide.
- Expected: the prompt names the file per repository, or says to fall back to ah-lib's guide.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none needed beyond the prompt wording.
