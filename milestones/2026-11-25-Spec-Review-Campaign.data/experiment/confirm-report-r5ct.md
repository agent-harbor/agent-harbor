<!-- cspell:disable -->

# Batch r5ct report: codetracer-specs (now `codetracer-pm`)

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Preflight (A)

- All the documents named in `file_first` are in `metacraft-labs/codetracer-pm`, which is `codetracer-specs` renamed. That repository is private, its mainline is `latest`, and I have admin access. Records go in its own `issues/` folder in its Markdown header-table format, as batch r4ct1 did, so `ah lint` does not apply. One rule is also owned by the public `codetracer-trace-format-spec` (`ctfs-container.md` §6). That repository has an `issues/` folder, but nothing was filed there.
- I cloned `codetracer-pm` with full history (`--filter=blob:none`, 12,979 commits). There are no hooks. Every push was a plain fast-forward to `latest`.
- The cited documents are unchanged between the bundle commit `c6a1135e` and the head `2573dc0d`: `git diff --stat` over `spec/BlockTracer` and `spec/Trace-Files` printed nothing and exited 0.
- **Bounds when the batch started:** 10 `provisional` records, so the bound was full, and 10 records `awaiting decision`. No provisional record was filed.
- To find duplicates I searched the live `issues/` folder by keyword, the names of the 1,447 deleted records, and the subjects of the commits that touched `issues/`. A pickaxe search (`git log -S`) on the blobless clone did not finish and I stopped it (friction note).

## Verdicts (B)

Two independent checkers worked in their own clones (`work/checker1`, `work/checker2`). Each got only the claim and the repositories. I re-read the three duplicates myself at the head.

| #      | Finding                                                                                                           | Verdict                       | Outcome                                                                                                                                                                                                                            |
| ------ | ----------------------------------------------------------------------------------------------------------------- | ----------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| bt-1   | Re-inclusion aliases two executions to one immutable facts object                                                 | holds (**duplicate**)         | Evidence added to the existing provisional record                                                                                                                                                                                  |
| bt-2   | Source verification accepts unrelated source and debug information                                                | holds (gap, medium)           | **Filed `open`** after a comparison over the documents                                                                                                                                                                             |
| ctfs-1 | Incompatible step/value storage layouts                                                                           | holds (**duplicate**)         | Evidence added to the existing open record. The §11 Phase 3 part is already fixed                                                                                                                                                  |
| ctfs-2 | Call-context lookup ordering                                                                                      | holds (**duplicate**)         | Evidence added to the existing open record                                                                                                                                                                                         |
| bt-3   | On-demand generation has a circular prerequisite (`executionInputId` against prestate fetched at generation time) | holds (contradiction, medium) | **Ledger**: needs an owner decision, and the decision queue is full                                                                                                                                                                |
| ctfs-3 | Index construction is not bounded-memory                                                                          | holds in part                 | The reader promises are not broken, and close-time `step-map.ns` is deliberate. What holds: writer memory is unbounded, and §6.2 misstated the step-map memory. Arithmetic corrected in the spec; the design part is in the ledger |
| bt-4   | A recorder vouches for its own output                                                                             | holds (contradiction, medium) | **Ledger**: `Threat-Model.md` says that "the decision wins" over its recommendations, so the owner decides which text governs                                                                                                      |
| ctfs-4 | Live-follow cache invalidation                                                                                    | **does not hold**             | `ctfs-container.md` §6: only sealed chunks named by an index entry are decoded. "A refresh SHOULD NOT decode again a chunk it has already decoded", and a changed index entry MUST be refused                                      |
| bt-5   | Address segments have no fork identity before finality                                                            | holds (contradiction, medium) | **Filed `open`** after a comparison over the documents                                                                                                                                                                             |
| ctfs-5 | Finalization through quiescence is unsafe                                                                         | holds in part                 | The container spec owns the rule, and DR-12 narrows the reach to progress views. **Ledger**: needs an owner decision                                                                                                               |

**Counts:**

- Checked: 10.
- Held: 7. Held in part: 2. Rejected: 1 (ctfs-4, for the reason in the table).
- Duplicates: 3.
- Filed as provisional: 0, because the bound was full.
- Filed `open` after a comparison: 2.
- Specs changed: 1. Plans filed: 0.
- Waiting in the ledger: 4 (bt-3, bt-4, ctfs-5, and the design part of ctfs-3).
- **Precision:** counting held only, 7/10 = 0.70. Counting held plus held in part, 9/10 = 0.90.
- Every check corrected severity downward: the CRITICAL and HIGH findings all came back medium.

## Commits on `codetracer-pm` `latest` (all pushed)

| Commit     | What                                                                                                                                                                                                                                                              |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `cdd9c89e` | Evidence note on `issues/2026-11-29-blocktracer-keeps-a-transactions-inclusion-…-re-inclusion-has-nowhere-to-go.md` (bt-1)                                                                                                                                        |
| `32bf5958` | Evidence note on `issues/2026-11-29-the-seek-based-reader-design-restates-the-record-layouts-and-its-copy-has-drifted.md` (ctfs-1)                                                                                                                                |
| `e4906fa6` | Evidence note on `issues/2026-11-28-the-seek-based-reader-finds-a-steps-call-by-range-containment-…md` (ctfs-2)                                                                                                                                                   |
| `7beaecbd` | New, `open`: `issues/2026-11-29-blocktracer-source-validation-checks-bytecode-and-hashes-and-nothing-binds-a-bundles-source-map-abi-or-storage-layout-to-the-deployed-code.md` (bt-2). The comparison command and its output are in the record's Evidence section |
| `451001e7` | New, `open`: `issues/2026-11-29-blocktracer-caches-an-address-segment-as-immutable-at-a-range-url-before-the-range-is-final-so-two-forks-share-one-url.md` (bt-5). The comparison and its output are in Evidence                                                  |
| `072fc210` | `spec(trace-files)`: `Seek-Based-CTFS-Reader.md` §9.12 gives the step map's build memory as O(steps), and §6.2 points to it (ctfs-3, arithmetic part)                                                                                                             |

**Gap record for `072fc210`:** none is needed. The commit corrects a complexity figure in a design whose status is "Design — No implementation yet". It creates no obligation for the implementation. The bound on writer memory that remains is a separate design question, entry 4 of `ledger-waiting.json`.

**Checks run:**

- `just check-crosslinks` passes.
- `typos` (via `nix shell nixpkgs#typos`) exits 0 on the edited spec and on both new records.

**Pending push to agents:** none. Nothing was committed to agent-harbor or platform.

## Proposed amendments (not made: I am not confident of the right design)

- **bt-2, `Source-Resolution.md` §4.** Show a source map, ABI or storage layout only when it is the output of a sandboxed build of the bundle's sources, and that build's runtime code matches the deployed code. Accept a source file only when its bytes match the digest the matched metadata commits to. The EVM implementation already recompiles (`tools/chain/eth-source-recompile.mjs`). The non-EVM rows, which compare against a hash the bundle claims, need a per-family answer, so I left the text alone.
- **bt-5, `Static-Site-Architecture.md` §2.2, §2.9, §3.4 and the cache table in `Publishing-And-Caching.md`.** Either keep provisional address deltas inside the generation until the range is final, or address segment bodies by content digest. Which one is a design choice, and it changes the publisher.

## Settled only by a live run or an operator decision

- bt-2 and bt-5 are `open` on the document comparison. Their attack and reorg tests against blocktracer ingest and publish are described in each record and have not been run.
- Owner decisions, which wait in the ledger until the decision queue has room:
  - bt-3: is `executionInputId` computed at ingestion, or is the pre-generation key the inclusion?
  - bt-4: does `Trace-Processing.md` §5 (pass-through) or `Threat-Model.md` BT-10 (the signer verifies evidence) govern?
  - ctfs-5: does quiescence stay a close signal in `ctfs-container.md` §6?
- The manager should set `MAX_AWAITING_DECISION`. codetracer-pm already holds 10 records awaiting a decision.

Files in this directory: `checks.json`, `ledger-waiting.json`, `friction-notes-r5ct.md` (5 entries). The working clones are still under `work/` (codetracer-pm, codetracer-trace-format-spec, blocktracer, checker1/, checker2/) and can be deleted.
