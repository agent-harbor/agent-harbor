<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: nsg-b1 (nim-shm-gset + nim-shm-lease)

> **Manager-only document. It names private paths in `reprobuild-pm`. Do not paste it into a public tracker, commit message or document.**

Date: 2026-11-29. Cluster `nim-shm-shared-memory-libraries`, the 10 `file_first` findings. All records are in `metacraft-labs/reprobuild-pm` (private), `issues/`, branch `latest`, pushed by fast-forward. Nothing was pushed to the two public product repositories.

## Where the records belong (evidence)

- `repos/nim-shm-gset.md` and `repos/nim-shm-lease.md` both end with "Governed by reprobuild-pm." `reprobuild-pm/AGENTS.md` lists "`nim-shm-queue`, `nim-shm-lease`, `nim-shm-gset`" in its table and says "Our own software, including every repository in the table above, goes in `issues/` here". Neither product repository has an `issues/` folder. This is the same placement the reprobuild precedent used.
- Visibility, checked with `gh repo view`: nim-shm-gset PUBLIC (mainline `dev`), nim-shm-lease PUBLIC (`dev`), reprobuild-pm PRIVATE (`latest`), with admin access to all three. The records quote the public READMEs and the private RunQuota specs, which is allowed in a private tracker.
- Format: the tracker's own Markdown shape (header table with Status, Kind, Source, Recorded, Observed in, Area), copied from the rb-b8 records filed earlier today. The lifecycle is reprobuild-pm's `Provisional-Issue-Lifecycle.md`.
- Read at: nim-shm-gset `dev` `0b2896a` (identical to the bundle; `agents` `803a4fa` checked for unlanded fixes, and the cited functions are unchanged there); nim-shm-lease `dev` `22e3100` (identical to the bundle; `agents` `c0ba8f7`); reprobuild-pm `latest` `f263a7e8` → `4d957984` → `b0458ed0`.
- Clones: full-history `--filter=blob:none` clones under the session scratchpad. Each checker had its own fresh clones of the two product repositories, plus a sparse worktree of reprobuild-pm without `issues/`.

## Counts

|                                   | n   | which                                                                                                                                                           |
| --------------------------------- | --- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Checked                           | 10  | F1–F10                                                                                                                                                          |
| Held                              | 5   | F1, F4, F5, F9, F10                                                                                                                                             |
| Held in part                      | 4   | F2 (re-anchored on the transport path), F3 (the README specifies reuse wrongly; only the attacher-side scan is harmful), F6 (below the bar), F7 (below the bar) |
| Rejected                          | 1   | F8                                                                                                                                                              |
| Duplicates                        | 2   | F4, F5 (evidence added to the existing records)                                                                                                                 |
| Held but below the bar, not filed | 3   | F6, F7, F10 (proposed corrections below)                                                                                                                        |
| Filed as provisional              | 4   | F1, F2, F3, F9                                                                                                                                                  |
| Moved to open                     | 1   | F9 (demonstrated by comparison; now `open (awaiting decision)`)                                                                                                 |
| Specs changed                     | 1   | `spec/RunQuota-Shared-Memory-Structures.md`                                                                                                                     |
| Plans filed                       | 0   | the gap from the spec change is recorded in the F9 record itself (options and costs under "Decision needed")                                                    |
| Waiting in the ledger             | 0   | `ledger-waiting.json` is `[]`                                                                                                                                   |

Precision: 5 of 10 held as written (0.5); 9 of 10 held at least in part (0.9); 6 of 10 cleared the bar and are recorded in the tracker, as 4 new records and 2 duplicates (0.6).

Bound: provisional records naming these libraries were 5 before this batch and are 8 after it (the limit is 10).

Severity: every checker who changed a severity lowered it. All 10 findings arrived as HIGH. After the check, F2 is Medium and every other finding is Low. The main reason is that gset `reset`/`SetPool` "have **no consumer**" (`spec/In-Process-Monitor-Hosting.md` CORRECTION 2), and the shm admission transport is "provisionally rejected" (`spec/RunQuota-Shared-Memory-Decision.md`).

## Verdicts (full text in `checks.json`)

- **F1, holds (Low):** a gset producer that attaches after a reset is bound to whichever action the chain now serves. `attachSetT` checks only the seal and the boot, and never an expected action identity.
- **F2, holds in part (Medium):** nothing closes admission and drains in-flight inserts before the final union, so an `emInserted` element can be missing with no loss marker (LF-1). The pool scenario was moved to the path in use, `items` then `finish`. Not examined: io-mon's `finishMonitor`, which might wait on producers.
- **F3, holds in part (Low):** a CAS on the bare pid lets a paused attacher-side `reclaimDeadProducers` clear a live producer that reused the pid. The README states the opposite ("pid REUSE can only … cause a spurious refusal"). Reset's own scan runs under the seal and is harmless.
- **F4, holds, duplicate** of `2026-11-29-a-registrar-suspended-between-its-slot-claim-and-its-anchor-store-loses-its-slot-to-the-reaper.md` (rb-b8).
- **F5, holds, duplicate** of `2026-11-29-the-shared-memory-reaper-frees-a-grant-when-its-requester-dies-while-the-child-it-launched-still-runs.md` (rb-b8).
- **F6, holds in part, below the bar:** neither library states a same-PID-namespace precondition, but no specified deployment shares these segments across namespaces. Containers reach the daemon by socket, and the socket protocol already has a namespace contract (`RunQuota-Protocol-And-Client-Libraries.md`: "a client in another **pid** namespace has the child it reports watched through the connection's peer process").
- **F7, holds in part, below the bar:** the verification README's "Either is fine" sentence is wrong, but the governing spec already requires both measures: "**The key MUST live inside the seqlocked region and the reader MUST re-check it.**" and "**Eviction MUST be a round**" (`RunQuota-Shared-Memory-Structures.md`).
- **F8, rejected:** `RunQuota-Shared-Memory-Structures.md` already requires "**Readers tolerate everything.** Absent key, stale entry, or a retry budget exhausted under a torn read all mean the same thing: fall back to the socket or to the caller's default. No reader may block, and no reader may fail." An implementer following it cannot build a reader that spins forever.
- **F9, holds (Low):** SM-4 is unconditional. Structures bounds the wait only by the release of outstanding grants, and the library measured a deadlock without bounded overlap. No text made the release discipline a client obligation.
- **F10, holds, below the bar (Low):** the README requires that "the model-checked core must be the shipped compilation unit", but `shm_gset_reset_core.c` is a transcription, and no test or schedule point reaches the seal re-read in `attachSetT`. The checker ruled it below the bar because reset has no production caller. Per the guide, it was not filed.

## Commits (reprobuild-pm `latest`, all verified as ancestors of `origin/latest` = `b0458ed0`)

| Commit     | What                                                                                                                                                      |
| ---------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `1f79195c` | F1 record `issues/2026-11-29-a-gset-producer-that-attaches-after-a-reset-is-bound-to-whichever-action-the-chain-now-serves.md` (provisional)              |
| `29206ed9` | F2 record `issues/2026-11-29-a-gset-insert-that-succeeds-while-the-final-union-is-read-can-be-missing-from-it-with-no-loss-marker.md` (provisional)       |
| `0edb1cf0` | F3 record `issues/2026-11-29-a-gset-registry-scanner-that-pauses-can-clear-a-live-producer-whose-pid-reused-a-dead-one.md` (provisional)                  |
| `8df1492c` | F9 record `issues/2026-11-29-sm-4-promises-a-bounded-wait-that-holds-only-if-every-grant-is-released-and-nothing-states-that-obligation.md` (provisional) |
| `61583571` | F4 evidence added to the stalled-registrar record                                                                                                         |
| `16b31163` | F5 evidence added to the reaper-child record                                                                                                              |
| `403dc918` | F9 → open: the comparison commands and their output under "Confirmation"                                                                                  |
| `b30b9d81` | Spec: `spec/RunQuota-Shared-Memory-Structures.md` §"The admission policy", new paragraph "What the bound assumes"                                         |
| `b0458ed0` | F9 record → `open (awaiting decision)`, with a "Decision needed" section (three options and what each changes)                                            |

There was no managed hook in the clone and nothing was bypassed. Each push was a fast-forward after a rebase over newer upstream commits. No commit has a trailer. Lint: `markdownlint-cli2` and `typos` (through `nix shell`) report nothing in the changed files; lychee was not run, and the relative links were checked by a shell loop.

## The spec change, and what I did not change

- Made: a paragraph beside the proof in Structures. It states that the bound needs every outstanding grant released within a bounded time, and no release that waits on admission. It is true whichever way the owner decides, and it carries no history and no reference to the review.
- **Not made, proposed amendment (owner decision):** qualify SM-4 in `spec/RunQuota-Shared-Memory-Transport.md`, and add a client obligation ("a client MUST NOT make the release of a grant it holds wait on the admission of another of its requests") to Structures and to the public nim-shm-lease README. Alternatively, keep SM-4 unconditional and enforce the rule in `arbiter.nim`. SM-4 is labelled a "normative requirement", so I did not narrow it (see the friction note).

## Proposed corrections, below the bar (one list per document; not filed)

- **nim-shm-lease `verification/README.md`** §"Finding 8" and the matching §"Coverage boundaries" MV3 bullet: replace "Either is fine" with the governing rule. The key is re-checked inside the accepted version, and eviction is a round. Eviction-as-a-round alone does not stop a reader that lands on the slot before its first sequence load (F7).
- **nim-shm-lease `README.md`** §"Capability record", and **nim-shm-gset `README.md`** §"The quiescence precondition is the crux": state that every process attaching to a segment shares the creator's PID namespace and `/proc` view, and that an identity that cannot be read is treated as live (F6).
- **nim-shm-gset `README.md`** §"Verification obligations": the sentence "the model-checked core must be the shipped compilation unit" is false for `verification/core/shm_gset_reset_core.c`. Either the sentence is narrowed to say the core is a transcription, or the core includes the shipped code. Also, no `SchedulePoint` exists inside `attachSetT`, so the seal re-read has no deterministic test (F10).

## What only a live run or an operator decision can settle

- F1, F2, F3 stay `provisional`. Each record carries a concrete test plan (multi-process or schedule-hook tests in nim-shm-gset, with controls). F2's severity also depends on whether io-mon's `finishMonitor` waits on the monitored tree before it reads. io-mon was not among the repositories read.
- F9: the choice among the three options in the record's "Decision needed" section. The deadlock is the library's own measurement and was not re-run here.
- Whether F10 deserves a record despite the checker's below-the-bar call. It is a divergence between a stated verification obligation and the artifact, on an unused API.

## Deviations and disclosures

- Each checker got five claims in one prompt, because of the two-checker cap. A JSON array came back, and the 30-tool-call bound applied per claim.
- The archive search covered the names of deleted records (1,894 deletions) and the content of open records. The content of deleted records was not searched, because `git log -S` over a blobless clone stalled. I killed that `git log` and its shell, after checking that both PIDs were mine.
- I ran `nix shell nixpkgs#markdownlint-cli2 nixpkgs#typos`, a cache fetch, for the lint. Nothing heavy was built.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE
