<!-- cspell:disable -->

# Report: r2io-b1 (io-mon, cluster io-mon-and-stackable-hooks)

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Placement (Stage A)

- io-mon and nim-stackable-hooks are public (unauthenticated `https://github.com/metacraft-labs/<repo>` returns 200). Both are "Governed by reprobuild-pm" (`~/m/repos/*.md`). In `reprobuild-pm/README.md`, the deviation register marks `io-mon/issues/` and `nim-stackable-hooks/issues/` as **legacy, "file new issues here"**. The tracker is therefore private `reprobuild-pm/issues/` on `latest`, pushed directly. This matches the reprobuild precedent.
- Clones are full history (`--filter=blob:none`, `is-shallow-repository` = false). Duplicates were searched in `reprobuild-pm/issues/`, `io-mon/issues/` and git history.
- Bound: 11 provisional io-mon or set-transport records already existed before this batch, so the bound of 10 was already reached (friction note). No new provisional record was needed.

## Verdicts (Stage B; full text in `checks.json`)

Two sub-agent checkers worked in their own copies at io-mon `dev` `f91b9e0` and nim-stackable-hooks `dev` `d715806`, and were given only each finding's text. Their file lists show they read nothing outside their copies.

| #   | Finding                                                 | Checker            | Verdict                                                                                                                                                                             | Disposition                                                                                                                        |
| --- | ------------------------------------------------------- | ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| 1   | Publishing before hook return ≠ before use (sendfile)   | UPHELD             | holds                                                                                                                                                                               | Duplicate of `2026-11-12-lf-7-a-torn-insert-…`. Evidence added. io-mon doc corrected                                               |
| 2   | Initialisation before the coverage boundary             | CORRECTED          | holds in part: Windows DllMain only. Linux constructor reads are caught because the hooks initialise the shim lazily                                                                | Duplicate of `2026-11-29-io-mon-windows-records-nothing-a-static-imports-dll-initialiser-…`, which was already narrowed to Windows |
| 3   | No fail-incomplete for a missing closing loader scan    | UPHELD             | holds                                                                                                                                                                               | Duplicate of `2026-11-29-io-mon-linux-grades-a-killed-process-complete-…`. Evidence added                                          |
| 4   | Process records suppressible yet required for the grade | UPHELD             | holds                                                                                                                                                                               | Duplicate of `2026-11-29-io-mon-says-no-interest-set-can-move-the-grade-…`, already `confirmed` by comparison                      |
| 5   | Linux first empty scan is not a quiescence proof        | NOT_UPHELD         | does not hold: dev re-reads the tree ledger each round, and shim forks write ledger entries before returning                                                                        | Rejected. The narrow raw-fork residual is already the provisional record `2026-11-29-io-mon-linux-descendant-guard-…`              |
| 6   | Duplicate detection lacks a commit precondition         | UPHELD (text only) | already specified: spec lags code. nim-shm-gset writes the record, then publishes it with one CAS, and matches duplicates byte for byte                                             | Not filed. Text corrected in io-mon and reprobuild-pm                                                                              |
| 7   | Exhaustion exhausts the loss-reporting path             | NOT_UPHELD         | does not hold: a shard0 growth-failure counter is read apart from the snapshot and pinned by a test. The budget half duplicates `2026-11-12-the-evidence-set-grows-without-bound-…` | Rejected. io-mon doc now states the counter (spec lags code)                                                                       |
| 8   | io_uring has no coverage or downgrade contract          | UPHELD             | holds                                                                                                                                                                               | Duplicate of `2026-11-12-io-uring-is-classified-supported-…` (confirmed, owner decision pending). Evidence added                   |
| 9   | Env-call coverage advertised as env-input coverage      | CORRECTED          | already specified: reviewer miss. Accepted residual in `Monitor-Hook-Shim.md` §"Environment Reads" and `Edge-Derived-Identities.md` §2.1                                            | Not filed                                                                                                                          |
| 10  | ALPC work gives a false complete capture                | UPHELD             | holds                                                                                                                                                                               | Duplicate of `2026-10-20-io-mon-windows-ipc-connect-does-not-record-alpc.md` (open, owner decision). Note added                    |

## Counts

- Checked: 10.
- Holds: 5 (1, 3, 4, 8, 10). Holds in part: 1 (2).
- Already specified: 2 (6: spec lags code; 9: reviewer miss).
- Rejected: 2 (5: the ledger double read defeats it; 7: the shard0 counter defeats it).
- Duplicates: 6 (all of 1, 2, 3, 4, 8, 10). Filed as provisional: 0. Moved to open/confirmed: 0. Waiting in the ledger: 0.
- Precision (holds ÷ checked): 5/10 = 0.50, or 0.60 counting "holds in part". New, non-duplicate defects: 0.
- Specs changed: 4 commits (3 io-mon, 1 reprobuild-pm). Plans filed: 0.

## Commits

io-mon `agents` (pushed `3b3ed61..643bc85` from a worktree of the declared checkout `~/m/io-mon`; the managed pre-push hook ran `repro check: OK`; no `--no-verify`):

| Commit                                                                            | Finding | Change                                                                                                                                               | Gap record                                                                                                                                                                                                                                                                                 |
| --------------------------------------------------------------------------------- | ------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `4330441` docs(transport): a kill after the call and before publication is a loss | 1       | §2 no longer calls the post-call, pre-publication kill "not a loss". It is a loss the route must detect (LF-1), as reprobuild-pm's LF-7 already says | `reprobuild-pm/issues/2026-11-12-lf-7-a-torn-insert-…` (detection mechanism and test still open)                                                                                                                                                                                           |
| `ac6c565` docs(transport): a set slot is claimed only by a fully written record   | 6       | Candidate C now describes write-record-then-CAS and the byte-for-byte duplicate match                                                                | None needed: the code already matches (nim-shm-gset `insertIntoShard` at the io-mon pin `803a4faa`: "write the record fully, THEN publish via a single release CAS"; `entryMatches … return siExists`)                                                                                     |
| `643bc85` docs(transport): state where a saturated set records its loss           | 7       | Adds the shard0 growth-failure counter rule                                                                                                          | None needed: the code already matches (every saturation path bumps `s.shards[0].base` `ShOffGrowthFailed`; `fs_snoop.nim` reads `growthFailures()`; `tests/linux/test_io_mon_dep_set_growth_failure.nim`). The per-run budget stays in `2026-11-12-the-evidence-set-grows-without-bound-…` |

reprobuild-pm `latest` (direct fast-forward, tip `91d73177`):

| Commit                                                                                 | What                                                                                                                                  |
| -------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| `c66d7692` spec(io-mon-lossless): a set slot is claimed only by a fully written record | The same F6 correction in the governing spec (the wording was duplicated there). Gap record: none needed, same code evidence as above |
| `5c2cc71a`                                                                             | F1 evidence → LF-7 record                                                                                                             |
| `c1e8059b`                                                                             | F3 evidence → library-load record                                                                                                     |
| `684f15c0`                                                                             | F8 evidence → io_uring record                                                                                                         |
| `91d73177`                                                                             | F10 note → ALPC record                                                                                                                |

The records are Markdown in the tracker's own format, not `.org`, so `ah lint` does not apply. No attribution trailers were added.

## Proposed amendments (not made)

- **F4, `event-interest-filter.md`.** §1 lists `ecProcessTree` (`mrProcessStart/Exec/Spawn`) as a gateable category and §4 gates at `emitRecord`, while §6 says "no interest set can move the grade". The confirmed record's Expected prefers moving the process lifecycle kinds into §1.2's never-gated class, with `proc` filtering only the consumer's projection (§5). That fits the document's own principle. It reshapes §1, §4 and the vocabulary tables, though, and the record leaves "or §6 stops claiming invariance" open, so I left it for the owner or the fixing session.
- **F8, `architecture.md` §3 Linux.** It should state the io_uring contract once the record's owner decision is made: setup refused under monitoring, or a successful setup graded as a loss.
- **F10, io-mon `usage.md`.** "see the spec's §4.5" points into a private repository. The public text should drop or replace that reference.

## What only a live run or an operator decision can settle

- Every duplicate record is still open on the existing record's plan. Owner decisions are needed for io_uring (F8), ALPC (F10) and LF-7's detection mechanism (F1). Kill-injection tests on Linux are needed for F1 and F3, and a Windows DllMain fixture for F2.
- F5's remaining raw-fork residual depends on whether the Linux shim traps raw `fork`/`clone3`, which the checker did not examine.
- Whether to stop re-reviewing a cluster whose previous round filed records the same morning on unchanged documents (friction note).

Friction notes: `friction-notes-r2io-b1.md` (7 entries).
