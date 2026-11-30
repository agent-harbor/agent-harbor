<!-- cspell:disable -->

# Friction notes, batch r5rbq

## 2026-11-29 Most of the top ten were already on file, again

- Where: candidates.json `file_first`.
- What happened: 7 of 10 findings (C1, O2, O3, O5, P3, P4 and the crash half of O1) are re-finds of records that earlier batches today (rbq-b1, r2rbq-b1, x3rbq, r4rbq) filed or annotated; the daemon-restart and cross-user records now hold five or more re-finds each. The review bundle was read at reprobuild-pm `b5de3204`, the tip r4rbq left, so the reviewer saw the same text r4rbq's reviewer saw.
- Expected: the extractor (or the manager) matches each finding against open records by cited section before a batch is assigned, and does not re-review a cluster whose cited sections did not change since the last batch.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: each checked anyway for the precision count; one dated evidence line each.

## 2026-11-29 `git log --diff-filter=D` stalls in the blob:none clone unless rename detection is off

- Where: brief Stage A (full-history `--filter=blob:none` clone); searching resolved issues by deleted file name.
- What happened: `git log --oneline --diff-filter=D --name-only latest -- issues/` ran past 120 s and was moved to the background: rename detection fetches blobs on demand. With `--no-renames` the same search finished in seconds. (r4rbq's note was about `-S`; this is the plainer search the guides suggest instead.)
- Expected: `Recording-Issues.md` § searching the archive spells the command with `--no-renames` for partial clones.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: used `--no-renames`.

## 2026-11-29 "Move the record to `open`" against a tracker whose demonstrated status is `confirmed`

- Where: brief Stage D; reprobuild-pm `Provisional-Issue-Lifecycle.md` (provisional -> confirmed -> in-progress).
- What happened: the tracker's lifecycle reserves `confirmed` for a failing adversarial test. A finding measured by a comparison over text and code was never provisional and is `open` in the tracker's older vocabulary, as the reprobuild precedent did. I filed the two comparison-measured records as `open` directly.
- Expected: the brief names the tracker's term, or the guide maps "demonstrated by comparison" to a status per tracker.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 A spec section was the only record of an implementation gap

- Where: Stage E planning rule ("the spec never records what is missing today").
- What happened: `RunQuota-Observation-Store.md` § Capture completeness carried a milestone-history paragraph ("With a daemon, this half is not recorded as built ...") that was the only place the daemon-side completeness gap was tracked; the end-of-run seal record explicitly excluded it and no milestone item owned it. The same spec keeps other gaps in its Implementation Status table, which Spec-Driven-Development.md sanctions (⚠ markers). I moved the gap to the table with a link to a new record, rather than deleting the status entirely.
- Expected: the brief or guide says whether an Implementation Status table (with gap notes and commit hashes) counts as "recording what is missing today". The operator's rule and the SDD guide's status markers pull in different directions.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: proposed as a question in the report.

## 2026-11-29 zsh in the harness: `$r:t...` and unsplit `$F`

- Where: Bash tool (login shell is zsh).
- What happened: `git cat-file -e $r:tests/...` was read as a zsh `:t` modifier, and `git commit --only -- $F` passed a newline-joined list as one pathspec. Both failed loudly; nothing was committed wrongly.
- Expected: nothing in the guides; noted for prompt authors who write sh-style snippets.
- Category: environment
- Project-agnostic? yes
- Follow-up: used `${r}` and `xargs -0`.
