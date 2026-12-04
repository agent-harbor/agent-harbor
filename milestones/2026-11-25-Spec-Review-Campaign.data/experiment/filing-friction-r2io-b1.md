<!-- cspell:disable -->

# Friction notes: r2io-b1 (io-mon)

## 2026-11-29 candidates.json truncates a title at the slash of "I/O"

- Where: `candidates.json`, `file_first` n=8, field `title` ("O has no coverage or downgrade contract").
- What happened: the title was cut at the "/" of "I/O", because the generator splits the heading `SEVERITY / docs / title` on " / " or "/". The same split would also cut a section name that contains " / " (n=3, "Residual risks / known gaps"), which I had to repair by hand before writing the checker's brief.
- Expected: the title and the section are parsed from the heading by its first and last separator only, or carried as separate fields.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: fix the heading parser in the candidate generator.

## 2026-11-29 The batch re-reviews a cluster whose findings were filed the same morning

- Where: campaign scheduling; `reprobuild-pm/issues/` commits `b035c736`, `7ca779a0`, `7d220807`, `3dd80fdc`, `4d957984`, `02b6fe52` (2026-11-29 06:59, "the 2026-11-15 io-mon docs review").
- What happened: at least five of the ten `file_first` findings had been checked and filed (or added as evidence) about six hours before this batch started, from an earlier review of the same cluster, and the cited io-mon docs had not changed since. Most of this batch's cost went into re-checking known records.
- Expected: the manager either skips a cluster whose previous round's records are still unresolved and whose documents are unchanged, or hands the batch the list of records the previous round produced, so the duplicate search starts from them.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: record in the campaign ledger, per cluster, the commit of the documents at the last filing round, and skip a re-review when it is unchanged.

## 2026-11-29 The bound on unconfirmed issues is already exceeded before the batch starts

- Where: task prompt, Stage C ("no more than 10 unconfirmed issues for this project in total").
- What happened: `reprobuild-pm/issues/` already holds 11 `provisional` records about io-mon or its set transport (count by `grep -lE '^\| Status \| provisional'` plus an io-mon/stackable Area or Observed-in row). The prompt does not say whether pre-existing records count, nor what counts as "this project" when the tracker is a pm repository that governs several products.
- Expected: the bound is stated as "records with status provisional in tracker T whose Area names repository R", counted at the start, and the prompt says what to do when it is already exceeded.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I counted pre-existing records; any new provisional finding goes to `ledger-waiting.json`.

## 2026-11-29 "Move the record to open" vs the tracker's `confirmed` status

- Where: task prompt, Stage D; `reprobuild-pm/Provisional-Issue-Lifecycle.md` §2.
- What happened: the prompt says a finding settled by a comparison moves to `open`. The tracker's own lifecycle has no `open` step after `provisional`: it is `provisional` -> `confirmed` -> `in-progress`. The earlier round used `confirmed — the contradiction is demonstrated by the comparison under Evidence`.
- Expected: the prompt defers to the tracker's vocabulary (Provisional-Issues.md, "Trackers and filing guides with their own shape").
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I follow the tracker (`confirmed`).

## 2026-11-29 `repro check` refuses a push from the fresh clone the prompt asks for

- Where: task prompt, Stage A ("Clone with FULL history") and Stage C ("the `agents` branch, `repro check` as the pre-push gate").
- What happened: `repro check --mode pre-push --workspace-root ~/m --current-repo <fresh clone>` failed with `current-repo-identity — push from the declared checkout of 'io-mon' at /home/zahary/m/io-mon … this checkout is not one the workspace gates or locks`. Fetching from the blobless clone into the declared checkout then failed too (`could not fetch … from promisor remote`). I carried the three commits as `git format-patch` patches into a `git worktree add` of `~/m/io-mon` (same Git common directory), pushed from there, and the managed hook ran `repro check: OK`. The worktree and its branch were then removed.
- Expected: the prompt says that product pushes go through a worktree of the declared workspace checkout, or the gate accepts a clone whose remote names the declared repository.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: state the worktree route in the prompt template.

## 2026-11-29 No `specs/Spec-Writing.md` in the owning repositories

- Where: task prompt, Stage E ("read … the repository's `specs/Spec-Writing.md` first").
- What happened: neither io-mon nor reprobuild-pm has a `specs/Spec-Writing.md` (io-mon has no `specs/` directory; its design docs live in `docs/`). I followed `guides/Spec-Driven-Development.md` alone.
- Expected: the prompt names the file only where it exists, or names the fallback.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none needed for this batch.

## 2026-11-29 Checkers cannot see the governing private specs, so their verdicts on "already specified" are incomplete

- Where: Stage B (checker given "the repositories" the documents live in).
- What happened: the io-mon docs are governed by private specs in reprobuild-pm (for example `Monitor-Hook-Shim.md` §"Environment Reads" and `Edge-Derived-Identities.md` §2.1 for F9, and `io-mon-Lossless-Event-Capture.md` §4.4 for F7), and by the nim-shm-gset implementation (F6). The checkers had only io-mon and nim-stackable-hooks. One upheld F6 and corrected F9, and I overturned both with sources the checker did not have. Those are recorded as my adjudication in `checks.json`, beside the checker's verdict.
- Expected: the checker's working copy includes the governing spec repository and the libraries the cited design names.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: add "the repository that governs it and the libraries it names" to the checker's set.
