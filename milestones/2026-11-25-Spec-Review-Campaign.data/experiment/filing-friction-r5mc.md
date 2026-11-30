<!-- cspell:disable -->

# Friction notes r5mc

## 2026-11-29 The project was already over the unconfirmed bound, and the batch was a second pass of a cluster already filed

- Where: brief Stage C bound; guides/Provisional-Issues.md § Keep filing behind confirmation.
- What happened: metacraft-pm at `ce5eb2d` holds 25 records whose status is `provisional` or `provisional (awaiting decision)` (15 + 10, by grep of the Status row). That is over 10 under any reading, as r4mc already reported at 11. Earlier the same day, the cluster bod-core-design had been reviewed and filed: the supplier-retention finding (F5) and the objective-count finding (F8) are rediscoveries of records that already exist. 6 of the 10 findings restate what the spec already says.
- Expected: the manager to skip, or flag, a batch whose project is at the bound, and to tell the session which clusters were already filed in an earlier round, so the checkers' budget goes to findings that can still be filed.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: let the campaign dispatcher pass the bound count and the earlier round's record list in the brief.

## 2026-11-29 The brief's "each checker given only the finding's text" conflicts with two checkers for ten findings

- Where: brief Stage B; guides/workflows/issue-hunting/check.md (one claim per check).
- What happened: with at most two sub-agents, each checker received five findings (c1: F1, F2, F3, F7, F9; c2: F4, F5, F6, F8, F10). So each checker saw the other findings in its share, although the brief says "never ... other findings". The shares were grouped by document (D24 and the temporal model; backups and the objectives).
- Expected: the brief to say whether a checker may take several findings when the fork cap is lower than the finding count, or to allow sequential re-use of a fresh checker per finding.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: reword Stage B ("at most two concurrent checkers; a checker may take several findings, grouped by document").

## 2026-11-29 The finder's line numbers and one citation did not match the bundle's commit

- Where: candidates.json `Location` fields.
- What happened: the bundle is at `133e817`, one commit before the head `ce5eb2d`, and back-office is unchanged between them (`git diff --stat 133e817f1c latest -- infrastructure/back-office` is empty). F1's "lines 4619–4688" and F8's "lines 3426–3451" are line numbers of the packed bundle file, where the provenance header and the documents packed before this one shift every line: "reads the later command's entry" is line 4640 of the bundle and line 4159 of the document, and "All eleven ship" is 3434 and 2953. The candidates name the document, not the bundle, so the numbers mislead a checker who reads the repository. Separately, F4 cites `db/README.md` § Temporary storage, which is about the harness's TMPDIR, not clones. I told the checkers to find the text by section.
- Expected: the finder's line numbers to refer to the document, or the candidates to say that they are the bundle's lines.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: have gen_bundles.py strip or translate line numbers, or have hunt.md ask for section names only.

## 2026-11-29 `git log -S` in a blobless clone took four minutes for the first term again

- Where: Stage A, the search of resolved issues.
- What happened: as r4mc noted, the first `git log -S` over `issues/` fetched blobs lazily (3 min 50 s). `git backfill --sparse` failed ("this worktree is not sparse"). Plain `git backfill` was not tried; later terms ran quickly once the blobs were local.
- Expected: Recording-Issues.md § Searching the archive to recommend `git backfill` (without `--sparse` in a non-sparse clone) right after the clone.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: same as r4mc's note; still open.
