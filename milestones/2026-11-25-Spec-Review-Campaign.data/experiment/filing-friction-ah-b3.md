<!-- cspell:disable -->

## 2026-11-29 The bound was already reached before the batch began

- Where: operator task, step C bound ("no more than 10 unconfirmed issues for this project in total"); guides/Provisional-Issues.md § "Keep filing behind confirmation".
- What happened: agent-harbor `issues/` at `79a928ab0` already holds 10 `provisional` records (9 waiting for a test, 1 `provisional (awaiting decision)`) and 14 `filed`. All four findings that cleared the bar need running software to confirm, so none could be filed. The guide counts awaiting-decision records under the questions bound, not the test backlog. Read that way there were 9 records and one free place. The task's "unconfirmed ... in total" counts 10 or more. I followed the task wording and filed nothing.
- Expected: the manager states before dispatch whether the bound is reached, and whether `filed` and awaiting-decision records count. A batch dispatched into a full backlog can only check and hold.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: say in the batch prompt how many places are free, or confirm or close existing provisional records first.

## 2026-11-29 `ah lint` 0.6.17-dev rejects `:status: provisional`

- Where: `ah lint issues/<file>.org`, guides/Issue-Files.md § "The `:status:` vocabulary".
- What happened: `[ERROR] Line:5: Invalid :status: 'provisional'; the closed vocabulary is filed, open, in_progress`. The existing ah-b1 campaign record `2026-11-28-a-database-restore-...org` fails the same way. Issue-Files.md lists `provisional` among the four values, and its Planned Changes still show "☐ The `provisional` state". My drafts have no other lint error.
- Expected: the installed linter accepts the vocabulary the guides require. Until it does, every provisional record fails the pre-commit lint.
- Category: tool-defect
- Project-agnostic? no
- Follow-up: implement the `provisional` value in the issue linter, or tell batches which `ah` version has it.

## 2026-11-29 Which branch is "the head of its mainline" for agent-harbor

- Where: operator task (quotes checked "at the head of its mainline"), bundle provenance (`ref: origin/dev`, `d99fdcbdc6`).
- What happened: `origin/dev` is still `d99fdcbdc6` (2026-10-27), and `origin/agents` is 8315 commits ahead. The three specs changed by about 2000 lines between the two. One finding (USA-3) is fixed only on `agents`, and others were narrowed there. I judged everything at `origin/agents` (`79a928ab0`), where work lands.
- Expected: the guide names the branch to judge against when the default branch (`stable`), the promotion target (`dev`) and the landing branch (`agents`) differ.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: in check.md and campaign.md, say to use the landing branch.

## 2026-11-29 History search in a `--filter=blob:none` clone fetches one blob at a time

- Where: guides/Recording-Issues.md § "Searching the archive", operator task (clone with `--filter=blob:none`).
- What happened: `git log -i -S<term> -- issues/` and `git grep <pat> origin/agents -- crates/` in the fresh partial clone fetched missing blobs one at a time. They ran for more than 9 minutes and were killed. `git rev-parse --is-shallow-repository` says `false`, so the guide's check passes, but the search is not usable. I ran the pickaxe read-only in the operator's full checkout `~/ah/agent-harbor` instead (`origin/agents` at `061ffb0a03`, one day behind).
- Expected: the guide says that a partial clone has the history but not the blobs, and gives a backfill step (`git backfill`, or a `git fetch` without the filter for `issues/`) before the pickaxe.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add that step to "Searching the archive".

## 2026-11-29 Two verdict vocabularies

- Where: operator task (holds / holds in part / does not hold / already fixed) and guides/check.md (UPHELD / CORRECTED / NOT_UPHELD, plus `clears_bar`).
- What happened: 9 of 10 findings came back "holds in part". Only `clears_bar` separated the four worth filing from the five document corrections, so precision computed as "held / checked" says little.
- Expected: one vocabulary, with the bar as a separate field that the precision measure uses.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: define precision over `clears_bar`.
