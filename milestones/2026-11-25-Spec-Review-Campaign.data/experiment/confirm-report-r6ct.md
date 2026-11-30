<!-- cspell:disable -->

<!-- cspell:disable -->

# Batch r6ct report: codetracer-specs (now `codetracer-pm`), cluster `ctfs-seek-reader-and-format-evolution`

> Manager-only: it names a private repository and private specifications.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Preflight (A)

- Every cited document is in `metacraft-labs/codetracer-pm`. That repository was renamed from `codetracer-specs` on 2026-10-02 (`~/m/repos/codetracer-pm.toml`, `previously`). It is **private** (`gh repo view`: `PRIVATE`, `ADMIN`) and its mainline is `latest`, pushed to directly. Records go in its own `issues/` folder as `.md` header-table records, as batches r4ct1, r5ct and r5ct3 did, so `ah lint` does not apply.
- Fresh clone with full history (`--filter=blob:none`, not shallow) at `work/main`. No hooks were installed. Every push was a plain fast-forward to `latest`.
- The cited files are unchanged between the bundle commit `265e35ae` and the head `25e3a48c`: `git diff --stat` over `spec/Trace-Files`, `Trace-Spans.md` and `Legacy-CTFS-Format-Cleanup.md` printed nothing.
- **Bounds were already full when the batch started:** 10 `provisional` records and 10 awaiting a decision. Both counts are the same at the end.
- **Duplicate search:**
  - Live `issues/`: grep of about 20 terms.
  - Deleted records: `git log -G… --diff-filter=D -- issues/` and the names of deleted files, run read-only in the operator's full checkout `~/m/codetracer-specs` (`origin/latest` `03d6baef7e`), because the pickaxe search does not finish in a blobless clone (friction note).
  - Plans: `milestones/` grep.
- Checkers: two sub-agents, each in its own clone (`work/checker1`, `work/checker2`). Each brief carried only the finding text, the repositories and `check.md`.

## Verdicts (B)

| #   | Finding (reviewer severity)                                        | Verdict                               | Outcome                                                                                                                                                                                                                                     |
| --- | ------------------------------------------------------------------ | ------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | Published checkpoint unrecoverable after recorder death (CRITICAL) | **already specified: reviewer miss**  | §2.6, §2.13 finding 1, §2.13a and §2.14 already state the defect, the seal order and the normative kill tests. `MCR-Memory-Page-CAS.milestones.org` CAS-S1 (in progress, "Linux and macOS outstanding") plans the work. Not filed           |
| 2   | Thread-record 32-byte write breaks the crash order (HIGH)          | **does not hold**                     | `ctfs-container.md` §5 "Batching": "Within one process that write either happens or does not, so a crash never leaves part of the set attached." The torn state it names (Size>0, MapBlock 0) is a null pointer that "MUST be refused" (§2) |
| 3   | Durable frontier vs reachable replay frontier (HIGH)               | holds (**duplicate**)                 | `2026-11-29-the-kill-tests-require-a-replay-to-reach-the-durable-point…` is open (awaiting decision). Nothing new                                                                                                                           |
| 4   | Multi-writer kill-test oracle is single-writer (HIGH)              | **holds in part** (gap, medium)       | Holds: under W2 each writer slot keeps its own log, and §2.15.5 judges one. Not upheld: high severity, because W2 is not landed on any arm. **Filed `open`** after a comparison; spec wording fixed                                         |
| 5   | No single step/value layout (HIGH)                                 | holds (**duplicate**)                 | `2026-11-29-the-seek-based-reader-design-restates-the-record-layouts…` (open). Nothing new                                                                                                                                                  |
| 6   | Exec ordinal is not a navigable source step (HIGH)                 | holds (**duplicate**)                 | `2026-11-29-the-seek-based-reader-defines-a-step-id…` (open). Evidence added: the §9.5 clamp has no valid range when `step_count` is 0                                                                                                      |
| 7   | Call-entry order blocks publication of the live call tree (HIGH)   | **holds in part** (design, medium)    | Holds: no call records until the root returns, against the reader's live-tail and all-features requirements. Not upheld: the "wait, reorder or mutate" ambiguity, because `ctfs-container.md` §6 picks "wait". **Ledger**                   |
| 8   | Containment search does not find the active frame (HIGH)           | holds (**duplicate**)                 | `2026-11-28-the-seek-based-reader-finds-a-steps-call-by-range-containment…` (open). Evidence added: one `steps.dat` stream for all threads, and the search ignores the thread                                                               |
| 9   | Span range used as proof of membership (HIGH)                      | holds (**duplicate**)                 | `2026-11-29-span-scoped-queries-filter-by-step-range…` (open; already notes `end_step = 0`). Nothing new                                                                                                                                    |
| 10  | Removing JSON metadata hides processes (HIGH)                      | **already specified: spec lags code** | RS-M1b is complete (2026-07-29). The recorder reads `meta.dat` and `span_type: "process"` records on `dev` and `agents`, and a real-producer test exists. The doc still listed them as remaining. **Spec updated**                          |

## Counts

- Checked: 10 (5 by the independent checkers; 5 settled as duplicates by comparing them with the existing records).
- Held: 5 (all duplicates: 3, 5, 6, 8, 9). Held in part: 2 (4, 7).
- Rejected: 3:
  - 2, does not hold;
  - 1, already specified: reviewer miss;
  - 10, already specified: spec lags code.
- Duplicates: 5. Evidence was added to 2 of them.
- Filed as provisional: 0 (bound full). Filed and moved to `open`: 1 (finding 4, filed `open` directly on its comparison).
- Specs changed: 2 commits (findings 4 and 10). Plans filed: 0. Waiting in the ledger: 1 (finding 7).
- **Precision:** held in full or in part / checked = 7/10 = 0.70. Held in full = 5/10, and all five are duplicates. New, above the bar and not yet recorded or planned: 2/10 (4 and 7).
- Severity: of the nine CRITICAL or HIGH findings checked, none came back high in its corrected form; the two that held in part are medium.

## Commits (all on `codetracer-pm` `latest`, pushed)

| Commit     | What                                                                                                                                                                                                  |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `9297ef34` | Finding 6: evidence (empty-trace clamp) added to the StepId record                                                                                                                                    |
| `2fa505bf` | Finding 8: evidence (interleaved threads) added to the call-containment record                                                                                                                        |
| `2bbc6c00` | Finding 4: new record `issues/2026-11-29-the-per-seal-log-comparison-reads-one-log-while-the-w2-arms-keep-one-log-per-writer.md`, status `open`                                                       |
| `5c35d735` | Spec, finding 4: `CTFS-Binary-Format.md` §2.15.1, "if `CKF-3` admits one" → "On the W2 arms (§2.1)"                                                                                                   |
| `c9711458` | Finding 4's record notes the wording fix                                                                                                                                                              |
| `a1159adf` | Spec, finding 10: `Legacy-CTFS-Format-Cleanup.md` drops the retired `trace_detection.nim`, `readProcessTable` and `metadata.nim` entries, the closed regression note and the RS-M1b sequencing remark |

### Gap record for each spec commit (Stage E)

- `5c35d735`: the wording now matches the 2026-10-26 CKF-3 decision recorded in §2.1. The open gap is the missing multi-log comparison, recorded in the new issue `2bbc6c00` above. Implementing W2 on the arms is already planned in `milestones/CTFS-Keyed-Families.milestones.org` CKF-5.
- `a1159adf`: no new gap; the code already matches the new text.
  - On codetracer-native-recorder `origin/dev` `beb55a53c` and `origin/agents` `5dd000ebf`, `trace_detection.nim` says "deliberately NO meta.json" fallback, and `trace_loader.nim` `readProcessTable` reads `span_type: "process"` records.
  - `ct_recorder/src/ct_recorder/metadata.nim` is absent on both branches.
  - `ct_cli/tests/multiprocess_recording_carries_process_spans.nim` exists on both.
  - Plan: `Request-Panel-Live-Sessions.milestones.org` RS-M1b, `:status: complete`.
  - The entries that remain (the `readMetadata` fallback, still present with its `TODO(meta-json-retirement)`, `paths.json`, the cooperative sink, the test traces) are planned by RS-M0.

## Proposed amendments (not made: not certain, or outside this batch)

1. **`milestones/Request-Panel-Live-Sessions.milestones.org` has duplicated milestone headings.** `** RS-M1b` appears twice (line 364 `complete`, line 444 `planned`), and so does `** RS-M3` (544 `complete`, 609 `planned`). The `complete` copy of RS-M1b carries its Evidence, followed by the body of RS-M1 (the span-stream container work). It looks like a bad merge (both copies are present since `1735345d`). A reader who follows "tracked as RS-M1b" lands on a `planned` copy, which is probably why finding 10 was raised. The fix is to merge each pair into one heading and move RS-M1's body back under RS-M1. I did not make it, because placing the bodies needs the plan owner's reading.
2. **`CTFS-Binary-Format.md` §2.13 and §2.13a are current-state and history sections inside a spec.** "What each member's writer does today" and "option A BUILT, 2026-11-07", with measurements, are what made finding 1 look new. They belong in `MCR-Memory-Page-CAS.milestones.org` CAS-S1, leaving §2.6/§2.14's normative order and tests in the spec. That is a large move, so it is left to the owner.
3. **`CTFS-Binary-Format.md` §2.1 line ~302** still reads "W2 is not adopted for MCR (§2.1, …); if it is, …", against §2.1's own 2026-10-26 decision table. This is the same staleness as `5c35d735`. I left it out because the paragraph's conclusion (a family partition by process needs another key) needs the GEID unit's check.
4. Finding 2's residue, below the bar: §2.3 could cite `ctfs-container.md` §5 "Batching" for the one-write-call guarantee on which its 32-byte write relies.

## What only a live run or an operator decision can settle

- **Finding 7** (ledger): what a follow-mode `SeekingCTFSTraceReader` serves for callstack/calltrace on a recording whose root has not returned, and after a kill. It needs that run, or an owner choice: accept and specify a degraded live call view, or publish call-entry records at entry with keyed exit records. The confirmation plan is in `ledger-waiting.json`.
- **Finding 4**: the design of the multi-writer comparison is for the page-CAS / CTFS-Keyed-Families session (§2.16 M-1 says such amendments go to them). The record proposes one.
- **Bounds:** both are full. The operator should run a confirmation pass over the 10 provisional records, and decide the 10 awaiting a decision, before another codetracer batch can file anything provisional.
- **Re-review:** this cluster has now been reviewed in at least r2ct-b1, r4ct13, r5ct and r6ct, and half of this batch re-found open records. Re-reviewing it is worth it only after those records are resolved and the spec is edited (friction note).

## Files

`checks.json` (all 10 verdicts), `ledger-waiting.json` (finding 7), `friction-notes-r6ct.md` (5 entries), `work/` (the clones; `work/briefs/` holds the checker briefs).
