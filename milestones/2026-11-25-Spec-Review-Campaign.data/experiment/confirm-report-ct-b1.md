<!-- cspell:disable -->

# Filing report: ct-b1 (codetracer-specs, clusters `ctfs-container-and-event-model`, `ctfs-seek-reader-and-format-evolution`)

> Manager-only. It names private paths (codetracer-pm). Do not paste it into a public tracker.

Date 2026-11-28. Progress: STAGE A DONE, STAGE B DONE, STAGE C DONE, STAGE D DONE, STAGE E DONE, STAGE F DONE.

## Placement (preflight)

| Documents                                                   | Owning repository                                                                                   | Visibility              | Tracker                                                                                                | Landing                       |
| ----------------------------------------------------------- | --------------------------------------------------------------------------------------------------- | ----------------------- | ------------------------------------------------------------------------------------------------------ | ----------------------------- |
| `ctfs-container.md`, `trace-events.md`, `internal-files.md` | `codetracer-trace-format-spec`                                                                      | PUBLIC (`gh repo view`) | its own `issues/` (codetracer-pm README deviation register: "in-repo and public"; "Not governed here") | `latest`, direct fast-forward |
| `spec/Trace-Files/Seek-Based-CTFS-Reader.md`                | `codetracer-pm` (renamed from codetracer-specs 2026-10-02, `repos/codetracer-pm.toml` `previously`) | PRIVATE                 | `codetracer-pm/issues/`                                                                                | `latest`, direct fast-forward |

- Fresh blob:none clones with full history (`is-shallow-repository` false), in `work/`. Push access: admin on both, and the dry-run succeeded. No managed hooks are installed in the clones, so `--no-verify` was never used.
- Snapshot versus head: trace-format-spec head was `eac36f1`, the bundle commit. In codetracer-pm the bundle commit is `3b5b66a670d9` and the head was `6d9a935c`. `git diff --stat 3b5b66a 6d9a935c -- spec/Trace-Files/` is empty.
- Record format: the org's Markdown header table (`metacraft-dev-guidelines/policies/recording-issues.md`), with `Status | provisional`, Kind, Severity and Source rows, and `## Confirmation` last. All records are `.md`, so `ah lint` does not apply to them. It was run on the one `.org` file I changed (see Plans).
- Public/private separation: the four public records quote and cite only public trace-format-spec text and campaign metadata. Codetracer-pm documents and issues appear only in the codetracer-pm records.
- Bound: no provisional records were waiting before this batch (grep of the Status rows in both trackers). This batch adds four, for a project total of 4 out of 10.

## Duplicate search

None found. Searched: the deleted-issue ledger of both trackers (`git log --diff-filter=D --name-only -- issues/`: 6 entries in trace-format-spec, 3,983 lines in codetracer-pm) for the terms finaliz, follow, meta-dat, atomic, batch, torn, terminus, amend, staged, enclosing, proportional, interpol, seal, publish, thread-switch, seek, call-record and append; a content grep of the live `issues/` and `milestones/` folders for is_finalized, FollowFileSource, Seek-Based-CTFS-Reader, atomic, toplevel, terminus, AbsoluteStep and interning. The pickaxe (`git log -S`) could not run in the blob:none clone (more than 5 minutes per term, then exit 119; friction note). Related but not duplicate:

- codetracer-pm `issues/2026-10-08-ctfs-closed-container-append-has-no-durability-barrier-on-windows-and-a-torn-root-is-observable.md` is related to E1 (power loss and a concurrent reader, not a process kill inside the entry write). It is not cited from the public record, because it is private.
- Deleted `2026-10-02-mcr-trace-writer-rewrites-meta-dat-at-close.md` is background for S1.
- CTFS-Keyed-Families CKF-6a already plans the S2 implementation (FollowFileSource rescan and attach).

## Checks (two independent sub-agents, each in its own worktree, given only the finding text)

| Id  | Finding                                         | Verdict                                                                                                                                                       | Kind / severity after check         | Outcome                       |
| --- | ----------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------- | ----------------------------- |
| S1  | Metadata presence signals finalization          | holds                                                                                                                                                         | stale→filed as contradiction / high | open; spec fixed; gap in plan |
| E1  | Crash-atomic batch publication                  | holds in part (needs a multi-page entry write and a process kill; the invariant is the §7 data/.idx pairing)                                                  | mistake / medium                    | provisional                   |
| S2  | Follow mode lacks live-state protocol           | holds in part (the protocol exists in ctfs-container.md §6; the design text is stale and cites moved sections; the threads.rec scenario does not apply)       | stale / medium                      | open; spec fixed              |
| E2  | Call format cannot give a live call tree        | holds in part, below bar (the spec promises no live call tree: "A crashed container therefore usually carries no call records")                               | design / low                        | not filed; correction         |
| E3  | Exec records visible before value records       | holds                                                                                                                                                         | gap / medium                        | provisional                   |
| S3  | Streams depend on finalize-only data            | already specified (ctfs-container.md §6 "Durability" rule 2: "every interning record registered so far ... so that whatever the chunk refers to is readable") | stale / low                         | not filed; correction         |
| E4  | Terminus amendment and immutable chunks         | holds in part (an amendable tail IS specified; it contradicts seal-at-256 and publish-before-return)                                                          | contradiction / medium              | open (awaiting decision)      |
| S4  | Complete call records at entry                  | holds in part, below bar (trace-events.md finalizes at return and specifies open frames at the end; only the Seek-Based §6.3 pseudocode is wrong)             | contradiction / low                 | not filed; correction         |
| E5  | Restart points do not restore decoder state     | holds in part (thread identity at chunk start only; the place/binding half is not upheld, since StepValues is self-contained)                                 | gap / medium                        | provisional                   |
| S5  | Range containment does not pick the active call | holds                                                                                                                                                         | gap / medium                        | provisional                   |

Every verdict is in `checks.json`, with its reason and outcome.

## Counts

- Checked: 10. Holds: 3 (E3, S1, S5). Holds in part: 6 (E1, E2, E4, E5, S2, S4). Already specified: 1 (S3). Rejected as does not hold: 0. Duplicates: 0.
- Not filed: 3 (E2 and S4 below the bar; S3 already specified). Each is listed under Proposed corrections.
- Filed: 7. Provisional: 4 (E1, E3, E5, S5). Moved to open by a document comparison: 3 (E4, S1, S2).
- Specs changed: 2 commits (S1, S2). Plans filed: 1 deliverable added to CTFS-Keyed-Families CKF-6a. Waiting in ledger: 0 (`ledger-waiting.json` is `[]`).
- Precision: strictly held over checked is 3/10 = 0.30. Held or held in part, over checked, is 9/10 = 0.90. Filed (cleared the bar) over checked is 7/10 = 0.70. Every check corrected the finder's severity downwards, except S1, which stayed high.

## Commits

codetracer-trace-format-spec (`latest`, pushed, tip `fb8285b`):

| Commit    | Record (issues/)                                                                                                    | Status                   |
| --------- | ------------------------------------------------------------------------------------------------------------------- | ------------------------ |
| `b928c55` | `2026-11-28-a-batched-closed-container-append-is-called-crash-atomic-but-one-multi-page-write-can-stop-part-way.md` | provisional              |
| `244ef91` | `2026-11-28-a-step-that-seals-both-streams-publishes-its-exec-record-before-its-value-record.md`                    | provisional              |
| `04f065a` | `2026-11-28-the-terminus-amendment-of-the-last-steps-value-record-contradicts-sealing-a-full-values-chunk.md`       | open (awaiting decision) |
| `fb8285b` | `2026-11-28-a-steps-chunk-does-not-say-which-thread-its-first-step-runs-on.md`                                      | provisional              |

codetracer-pm (`latest`, pushed, tip `d99a52f1`):

| Commit     | What                                                                                                                                                                                                                                                     |
| ---------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `4c89005b` | S1 record filed open (`issues/2026-11-28-the-seek-based-reader-takes-meta-dat-presence-as-finalization-but-every-writer-writes-meta-dat-at-open.md`)                                                                                                     |
| `99721464` | S2 record filed open (`issues/2026-11-28-the-seek-based-reader-design-follows-a-container-by-root-sizes-alone-and-cites-a-reader-protocol-section-that-moved.md`)                                                                                        |
| `1ba61fc3` | S5 record, provisional (`issues/2026-11-28-the-seek-based-reader-finds-a-steps-call-by-range-containment-which-nested-calls-make-ambiguous.md`)                                                                                                          |
| `f943fed8` | Spec: Seek-Based §5.6.2–5.6.3, finalization is the container's close (page `state`, attaching server or recording tool, quiescence), never `meta.dat`. Closes the S1 record                                                                              |
| `09befce6` | Spec: Seek-Based §5.6.2, §5.6.3, §5.6.6 now defer to ctfs-container.md §6 Reader Protocol, state the attach / provisional rule (DR-12), and fix the citations of the moved CTFS-Binary-Format.md §6, §7 and "Chunk-Level Fetching". Closes the S2 record |
| `d99a52f1` | Plan: CKF-6a gains the `FollowFileSource::is_finalized` deliverable and its test, the implementation gap of S1. `ah lint` gives 15 errors before and after the change, all pre-existing                                                                  |

The Status line of Seek-Based-CTFS-Reader.md ("Design — No implementation yet") was not touched. No status was set to Approved.

## Demonstrations (stage D)

- S1: grep of Seek-Based §5.6 (meta presence = finalized) against ctfs-container.md:1622 (`meta.dat` written at open) and CTFS-Binary-Format.md:1693 (seal 1 publishes `meta.dat`). The code agrees with the design text: `codetracer` `origin/agents` `fe8175a5fa` has `FINALIZATION_META_FILES = ["meta.dat"]`. The code was read, not run.
- S2: `grep -n '^## 6\|^### 6\|^## 7\|^### 7' CTFS-Binary-Format.md` prints nothing, while Seek-Based cites §6 and §7 three times; Seek-Based has no attach or provisional text. After `09befce6`, no citation of §6 or §7 remains.
- E4: grep of trace-events.md:1459/1472 ("amendable") against ctfs-container.md:1626–1627 (seal at `chunk_size`, publish before the append returns) and :1684. No amendment or withholding rule exists in either container document. The commands and their output are in each record.

## Proposed amendments and corrections (not applied)

- **E4, decision for the owner:** either sealing waits for the chunk holding the last step's value record (ctfs-container.md §6 "Durability" rule 2 and "Block placement" rule 5 gain an exception), or the value stream gains an amendment record. The record states both. I did not pick one.
- `internal-files.md`: `calls.dat` row "Live readers: yes" disagrees with ctfs-container.md §6 "Durability" rule 4 ("in practice, at close") (E2).
- `Seek-Based-CTFS-Reader.md` §6.2–§6.3: interning tables and `meta.dat` are written "on recording end", contradicting ctfs-container.md §6 "Durability" rules 1–2 (S3).
- `Seek-Based-CTFS-Reader.md` §2.1 and §6.3: the pseudocode appends complete call records ("with embedded args, return value, raised exception") at a Call event. trace-events.md finalizes them at return (S4).
- `Seek-Based-CTFS-Reader.md` §9.1: the pseudocode reads `step.call_key`, which step records do not carry (found by checker B).
- `Seek-Based-CTFS-Reader.md` Status line "Design — No implementation yet" is stale: CTFS-Lazy-Seekable-Coverage M0, M1 and M8 have landed parts of §5.6.

## What only a live run or an operator decision can settle

- E1: whether a `SIGKILL` can stop a multi-page `pwrite` part way on ext4, btrfs and APFS (the OS probe in the record). If it never tears, close the record as invalid and clarify the sentence.
- E3: the paused-writer and kill tests at step 4095 against the reference writers and readers.
- E5: a seek into a chunk that has no `ThreadSwitch`, on the Rust, db-backend and Nim step readers.
- S5: the db-backend's enclosing-call lookup with nested calls and a skewed distribution. Its code was not read.
- E4: the owner's choice between withholding the tail and an amendment record.
- S1 and S2 spec edits: the owner reviews `f943fed8` and `09befce6`. A revert reopens the two records from history.
- Operator choice: whether to accept my reading of the org policy, under which `provisional` may be written in a Markdown Status row (friction note).

## Cleanup

The checker worktrees were removed with `git worktree remove`. The clones in `work/` are kept, clean at the pushed tips. No background processes remain.
