<!-- cspell:disable -->

# Friction notes, x3mc (metacraft-specs)

## 2026-11-29 The bound of ten has no counting rule, and the tracker is already past it

- Where: brief Stage C ("no more than 10 unconfirmed issues for this project in total"); `guides/Provisional-Issues.md` § "Keep filing behind confirmation".
- What happened: metacraft-pm `issues/` already held 21 records with `Status | provisional` or `provisional (awaiting decision)` before this batch. Read literally, "in total" means nothing may be filed and every passing finding goes to `ledger-waiting.json`. Sibling batches (rbx-b5, nmx-b1) counted only their own filings. I followed them and filed 3, leaving the ledger empty.
- Expected: the brief says whether the bound counts the tracker's existing provisional records or this batch's filings, and what to do when the tracker is already over it.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: the manager decides. If the bound counts the tracker, the two provisional records `7dd1f3c` and `2c581b7` should move to the ledger.

## 2026-11-29 `git log -S` in a blob-less clone fetches blobs one at a time

- Where: brief Stage A ("Clone with FULL history, for example `git clone --filter=blob:none`"), together with the resolved-issue search of `Recording-Issues.md`.
- What happened: a loop of `git log -S<term> -- issues/` over 1981 commits in a `--filter=blob:none` clone fetched blobs lazily and had not finished one term after 120 s. I stopped it. Instead I listed the 108 deleted `issues/` records (`git log --diff-filter=D --name-only`), wrote them out once with `git show <commit>^:<path>`, and grepped them with the open records. That covers resolved records. It does not cover text that was edited out of a record that is still open.
- Expected: the guide names the fast way to search the archive in a partial clone, or recommends a full clone for the tracker.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the deleted-records recipe to Recording-Issues.md § "Searching the archive".

## 2026-11-29 A checker prompt went out without its instructions

- Where: my first checker prompt (checker A).
- What happened: I wrote a shell substitution (`$(cat below)`) into an Agent prompt, which is not expanded, so the check instructions were missing. I sent them by message, and the checker answered in the required shape. Both checkers got the same instruction text in the end, but checker A got it as a follow-up.
- Expected: `check.md` is a template with `{{CLAIM}}` placeholders. A filled-in example, or a helper that fills them, would prevent this.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: none needed for this batch. A helper that fills the template would remove the failure mode.

## 2026-11-29 Two findings are about audit reports, which are observations, not specifications

- Where: `candidates.json` F7 (`audit-1-report.md`) and F8 (`cic-1a-finding-map.md`).
- What happened: the reviewer read CI audit reports as if they were specifications. These reports record observed defects and route each one to an issue record that owns it. Both findings were restatements of open codetracer-pm records.
- Expected: the bundle generator leaves out audit and finding-map documents from spec-review clusters, or marks them as observation records whose findings are already routed.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: the manager adjusts the cluster scope of `cov-metacraft-specs-misc`.

## 2026-11-29 A rebase changes the hash that a record's confirmation names

- Where: Stage D, `Provisional-Issues.md` step 8 ("the commit it ran at").
- What happened: the F4 comparison ran at a local commit. `latest` then moved, so I rebased, and the hash recorded in the file was no longer on `latest`. I fixed it in a follow-up commit (`2abc2d5`).
- Expected: the guide says to name the commit of the evidence that was read, here the plan's commit `016d0ef`/`a7b092e`, and not the tracker commit that records it, or to fetch and rebase before writing the hash.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.
