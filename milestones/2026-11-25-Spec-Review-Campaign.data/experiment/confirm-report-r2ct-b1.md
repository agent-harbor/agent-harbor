<!-- cspell:disable -->

# Report — r2ct-b1 (codetracer-specs = codetracer-pm), cluster `ctfs-seek-reader-and-format-evolution`

> Manager-only. Names private paths of `codetracer-pm`.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Placement (stage A)

- `codetracer-specs` was renamed `codetracer-pm` on 2026-10-02 (`repos/codetracer-pm.toml`, `previously`). All three cited documents (`spec/Trace-Files/Seek-Based-CTFS-Reader.md`, `spec/Trace-Files/CTFS-Binary-Format.md`, `spec/Planned-Features/Trace-Spans.md`) live there, and its `AGENTS.md` puts "an open defect in our own software" in `issues/`. **PRIVATE** repository, I have ADMIN; mainline `latest`, direct fast-forward push; no managed hook in the clone (nothing bypassed).
- `codetracer-trace-format-spec` (PUBLIC, `latest` fc7fc3ab) is the normative owner of the container and stream records (`spec/Trace-Files/README.md`, owner decision 2026-10-07). It was read, not written: nothing in this batch was filed or edited in a public repository, and no public record cites a private spec.
- Record format: the tracker's own Markdown with a header table (1358 `.md` records); the 2026-11-28 campaign records already used `Kind`/`Severity`/`Source` rows and `## Confirmation`. `ah lint` does not apply to `.md`; not run. markdownlint-cli2 (repo config) and typos were run on the edited spec through `nix shell`: 0 findings for the file.
- Clones: `--filter=blob:none`, full history, under `work/`. The cited files are byte-identical between the bundle commit f42beaff and the tip (`git diff --quiet`, exit 0).
- Duplicate search: open records by grep; deleted records by `git log --diff-filter=D --name-only` over `issues/` (1442 names) and `--grep` over commit subjects. A pickaxe `-S` search was stopped because the blob-less clone fetched blobs one at a time (friction note).

## Counts

|                   | n   | findings                                                                                                                                               |
| ----------------- | --- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| checked           | 10  | 9 by independent checkers (one fresh sub-agent per finding, two at a time, each in its own worktree); n=4 by me after preflight found it already filed |
| held              | 3   | 7, 9, 10                                                                                                                                               |
| held in part      | 2   | 3 (stale copy, not two live definitions), 8 (wrong results, not disclosure)                                                                            |
| rejected          | 4   | 1, 2, 5: `already specified: spec lags code`; 6: `already specified: reviewer miss`                                                                    |
| duplicates        | 1   | 4, merged into `issues/2026-11-28-the-seek-based-reader-finds-a-steps-call-by-range-containment-...md`                                                 |
| filed provisional | 5   | 3, 7, 8, 9, 10                                                                                                                                         |
| moved to open     | 5   | 3, 8, 9, the merged n=4 record (`open`); 7 (`open (awaiting decision)`)                                                                                |
| left provisional  | 1   | 10 (`provisional (awaiting decision)`)                                                                                                                 |
| spec commits      | 2   | 275ca63d (n=3, partial), 1c9f3fad (n=9)                                                                                                                |
| plans filed       | 0   | the n=3 record is the gap record for the remaining rewrite                                                                                             |
| waiting in ledger | 0   | bound not reached; the project now has 2 provisional records                                                                                           |

**Precision**: 3 held / 10 checked = **0.30**; with the two partial holds 5/10 = **0.50**; counting the duplicate (it held) 6/10 = 0.60. All four rejections were the same pattern: the reviewer read the non-normative design document's restated layout/pseudocode and missed the normative text in `codetracer-trace-format-spec` (three cases) or `ctfs-container.md` §5/§6 (one).

### Rejections, with the contradicting text

- **n=1** (call records need future information): `trace-events.md` §"Call Stream (`calls.dat`)": "Each call record's _contents_ are finalized when the function returns (not at call entry) ... records are stored in `call_key` order — i.e. **call-entry order**"; `internal-files.md` Member Catalogue: "`calls.dat` in call-key order, so in practice at close". The design doc's §6.3 lagged; fixed by 275ca63d.
- **n=2** (writer publishes before metadata): `ctfs-container.md` §6 "Durability" rule 1 ("At open ... `meta.dat`, complete") and rule 2 (interning records "and then the root entries ... data before the entry that publishes it"). Design doc §6.2–6.3 lagged; fixed by 275ca63d.
- **n=5** (chunk arithmetic): `trace-events.md`: "A writer MUST advance that index for every record it writes to steps.dat, including the records that carry no position"; chunks hold exactly `chunk_size` records. Only the §6.3 pseudocode slip remained; removed by 275ca63d.
- **n=6** (32-byte failure atomicity): `ctfs-container.md` §5 "Batching": "Within one process that write either happens or does not"; §6 rule 5: written "survives the death of the process, not the loss of power"; `CTFS-Binary-Format.md` §2.15.3: "A power-loss test is out of scope." Reviewer miss; no edit.

## Records and commits (all `metacraft-labs/codetracer-pm`, `latest`, pushed; tip `cfc593a3`)

| n       | record (`issues/`)                                                                                              | filed                   | confirmed                                                                                  | now                                                         |
| ------- | --------------------------------------------------------------------------------------------------------------- | ----------------------- | ------------------------------------------------------------------------------------------ | ----------------------------------------------------------- |
| 3       | `2026-11-29-the-seek-based-reader-design-restates-the-record-layouts-and-its-copy-has-drifted.md`               | 65b9befe                | 14ad77cd (grep comparison of both specs)                                                   | open; partly fixed by 275ca63d                              |
| 7       | `2026-11-29-the-kill-tests-require-a-replay-to-reach-the-durable-point-while-the-replay-may-stop-before-it.md`  | 3755c324                | f74c160b (both passages grepped at tip)                                                    | open (awaiting decision)                                    |
| 8       | `2026-11-29-span-scoped-queries-filter-by-step-range-which-a-non-contiguous-span-shares-with-its-neighbours.md` | 09318b22                | 89cc40d0 (both passages grepped)                                                           | open                                                        |
| 9       | `2026-11-29-the-seek-based-readers-cell-lookup-steps-back-one-change-too-far.md`                                | a425b1b0                | 7b6fe156 (ran a transcription of the pseudocode: steps 15/25 give UNKNOWN/A, expected A/B) | closed: deleted in 1c9f3fad                                 |
| 10      | `2026-11-29-memwrites-exact-address-lookups-miss-a-write-that-starts-below-the-queried-address.md`              | 27d91d81                | —                                                                                          | provisional (awaiting decision)                             |
| 4 (dup) | `2026-11-28-the-seek-based-reader-finds-a-steps-call-by-range-containment-which-nested-calls-make-ambiguous.md` | evidence added 6846c511 | 85aedffc (search: 0 matches for innermost/deepest; §9 reads `step.call_key`)               | open (text part; the db-backend fixture test is still owed) |
| —       | link cleanup in the n=3 record                                                                                  | cfc593a3                |                                                                                            |                                                             |

## Spec commits and their gap records (stage E)

- **275ca63d** `spec(trace-files): take the seek-based reader's writer and span stream from their owners` — DRY fix: §6.2, §6.3, §7.1 and §11 Phase 3 now point to `internal-files.md`, `trace-events.md` and `ctfs-container.md` §6 instead of restating them. **Gap record**: no implementation gap, since the code already matches the new text (db-backend `ctfs_trace_reader/step_value_stream_source.rs`, `span_stream.rs`, `meta_dat.rs` read `values.dat` and the v2 `spans.idx`). The **remaining spec work** (§2.1's combined record and the §3/§9/§10/§12 algorithms built on it) is recorded in the n=3 record, § Evidence "What remains".
- **1c9f3fad** `spec(trace-files): load the last cell change at or before the step` — §9.2 fix; closes the n=9 record. **Gap record**: none needed, since the code already matches (`src/db-backend/src/trace_reader.rs` and `src/db.rs` `load_value_for_place` at codetracer `agents` a613db098).
- The document's status line ("Design — No implementation yet") was not touched; nothing says Approved.

## Proposed amendments (not made: not confident, or not mine to decide)

1. **n=3 remainder**: rewrite `Seek-Based-CTFS-Reader.md` §2.1 and the algorithms of §3, §9, §10, §12 over split `steps.dat`/`values.dat`, with record fields by reference. This rewrites the document's core and its cost estimates, so it was not done here.
2. **n=4 (merged record)**: define a step's enclosing call as the containing call of greatest depth in `trace-events.md` (public, needs the owner's review per README rule 1), cite it from §2.2, bound the worst case, and rewrite §9's `step.call_key` reads over the lookup; also align §1.3's "O(log C) binary search" with §2.2.
3. **n=8**: §7.2 scopes span queries by membership (`thread_id` plus the recorded thread switches; continuation segments for async spans), not by bounding range; §7.3's "no special format support is needed" goes. This is a design choice, so I did not write it.
4. **n=9 follow-on**: `load_cell_value(change)` resolves via `(change.step_id, change.type_id)` and drops the place (the code uses `cells_at(step)[place]`). The checker did not examine this, so I left it.
5. `CTFS-Binary-Format.md` §4.7 says `memwrites.tc` exists for materialized traces keyed by place; `internal-files.md` says "A runtime trace has no `memwrites.tc`". Noted in the n=10 record and not filed.

## Only an operator or a live run can settle

- **n=7**: which replay semantics governs an early stop at a cross-thread dependency at or above `P` (dependency closure vs explicit partial result), and how the kill tests count it. The record gives the options under `## Decision needed`.
- **n=10**: whether `memwrites.tc` keeps exact lookups with canonical ≤8-byte fragmentation, or moves to an overlap index. Either way the owner's 2026-10-08 decision changes. A live run on the Nim producer (`memwrites_builder.nim`) would show whether writes are already split.
- **n=4 / n=8 behavioural tests**: the db-backend enclosing-call fixture and a BEAM shared-stream span query. No test was built on this host.

## Deviations and housekeeping

- n=4 had no independent checker. It was a duplicate, and its record already carried a 2026-11-28 independent check; I re-read the quotes and ran the searches myself.
- I amended one local, unpushed commit (1c9f3fad) to include the record deletion that `git commit --only` had left out. Published history was not rewritten.
- The checker worktrees `work/checker{1,2}/` and the clones under `work/` are left in place (2.1 GB in all; safe to delete once the manager has read this). No background processes remain.
- No `ah ask`, no online review, no attribution trailers.
