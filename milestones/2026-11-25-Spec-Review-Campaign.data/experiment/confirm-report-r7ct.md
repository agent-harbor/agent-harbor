<!-- cspell:disable -->

# Batch r7ct report: codetracer-specs (now codetracer-pm), clusters recording-backends s3 and s5

> Manager-only. The tracker and every cited document are private (`metacraft-labs/codetracer-pm`, visibility PRIVATE; `codetracer-native-recorder` is PRIVATE as well).

STAGE A DONE, STAGE B DONE, STAGE C DONE, STAGE D DONE, STAGE E DONE, STAGE F DONE.

## Preflight (A)

- **Owner and tracker.** `codetracer-specs` was renamed `codetracer-pm` on 2026-10-02 (`~/m/repos/codetracer-pm.toml`, `previously = codetracer-specs`). All cited documents are under `spec/Recording-Backends/Multi-Core-Recorder/`, and "Windows.md" is `MCR-Emulator-Replay-Contract-Windows.md`. Issues go in `codetracer-pm/issues/` (its `AGENTS.md`: "An open defect in our own software | `issues/`"). Mainline is `latest`, with direct fast-forward push. The record format is the tracker's own Markdown with a `| Status |` table, the same shape as the campaign's other 2026-11-29 provisional records.
- **Access.** A fresh blob-less clone with full history (13,000 commits) pushed fine. There are no hooks in the clone and nothing was bypassed.
- **Bound.** `latest` already held **10 provisional records**, all from other batches of this campaign today. The count was the same, 10, at my last push (`21319116`). The project's unconfirmed bound was therefore full before this batch began. Every held finding that needs a run is in `ledger-waiting.json`, not in the tracker.
- **Duplicate search.** I grepped `issues/` and `milestones/` at head for each finding's key terms (`CreateDisposition`, `RtlDestroyHeap`, `NtQuerySystemInformationEx`, `INFO_LENGTH_MISMATCH`, `Lockstep-Soundness`, `.sdb`, `bootevt`, `RootDirectory`, `CT_SYSCALL_ALARM`, `3-Question`, `SAO5`, alias terms and others). I also listed 1,447 deleted issue names and ran `git log -S` over `issues/` in the operator's full checkout. No duplicates were found. Hits were only related records: the `sysmain.sdb` leak-gate issues, and `2026-11-05-wnf-query-hook-has-no-merkle-return-boundary.md` (MW41 family, a different defect).

## Checks (B): 10 findings, 10 fresh checkers

Each checker was a fresh sub-agent, at most two at a time, in its own clone (chkA/chkB). Each got one finding's text and none of the answers or other findings. Full verdicts and quotes are in `checks.json`.

| #               | Finding                                                                         | Verdict                                                                                                                                                                                                                                                                    | Kind / severity (checker) | Outcome                                         |
| --------------- | ------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------- | ----------------------------------------------- |
| s5-1 (CRITICAL) | Deferred live file objects: destructive open reissued on the replay host        | holds in part: the mechanism holds in spec and code; the cross-tenant framing does not; CRITICAL is overstated                                                                                                                                                             | gap / medium              | ledger (bound full)                             |
| s3-1            | MW88e bootstrap exclusions hide app state                                       | holds in part, **below the bar**: the §4.3 granularity rationale is wrong about Windows; the DllMain/TLS scenario does not hold, because program DLLs initialise after the boundary-C walk (Bootstrap-Determinism §1A.5)                                                   | mistake / low             | not filed; proposed correction below            |
| s3-2            | Full Mode B RtlDestroyHeap invalidates loader allocations                       | **already specified: spec lags code**. Strategy F and `stub.asm` never destroy the heap; `MCR-Bootstrap-Determinism.md` still said they do                                                                                                                                 | stale / low               | spec fixed (`21319116`)                         |
| s5-2            | `hNtQuerySystemInformationEx` reads past the caller's buffer on LENGTH_MISMATCH | holds in part: the section's own "Boundaries" paragraph already names the defect, which nothing tracks; HIGH is overstated                                                                                                                                                 | divergence / medium       | ledger                                          |
| s3-3            | Snapshot-lockstep §3.1: "both arms are the same interpreter"                    | **holds** (contradicts OS-Simulation-Regimes §1A.2)                                                                                                                                                                                                                        | contradiction / medium    | filed, `open` by comparison, spec fixed, closed |
| s5-3            | Size-0 data section bytes come from the replay host                             | holds in part: the spec already marks it "**Open:**", untracked; hostin.bin narrows it; the outcome seen so far is a named stop                                                                                                                                            | gap / medium              | ledger                                          |
| s3-4            | bootevt.bin reservations lack a validation contract                             | **does not hold**: the flags are fixed (MEM_RESERVE/PAGE_NOACCESS, MW88o §4 step 6); both paths were default-off; code retired the per-slot loop ("OS-owned VA pre-reservations retired") and reserves at a fixed high VA; the harm stays inside the attacker's own replay | stale / low               | rejected                                        |
| s5-4            | Deferred relative open resolves a recycled RootDirectory                        | **holds**                                                                                                                                                                                                                                                                  | design / medium           | ledger                                          |
| s3-5            | 3-Question protocol cannot establish Q1/Q2                                      | **already specified: reviewer miss**. Diagnostic-Guide §0.3.1/§0.6 already make Q2 inconclusive when unarmed and forbid Q3 fixes; MW88q later measured Q1 and Q2                                                                                                           | stale / low               | rejected, no edit                               |
| s5-5            | Ordered-atomic keys separate aliased views                                      | holds in part: the VA-only key holds; the "memory contract" is the SEC_RESERVE rule; the outcome is a named stop, not silent; HIGH is not supported                                                                                                                        | gap / medium              | ledger                                          |

## Counts

- **Checked:** 10.
- **Held:** 2 (s3-3, s5-4). **Held in part:** 5 (s5-1, s5-2, s5-3, s5-5 clear the bar; s3-1 does not).
- **Rejected:** 3:
  - s3-4: does not hold (reasons in the table).
  - s3-2: already specified, spec lags code.
  - s3-5: already specified, reviewer miss.
- **Duplicates:** 0.
- **Filed as provisional:** 0. The bound was already at 10.
- **Filed open (demonstrated by comparison):** 1 (s3-3). Moved to open: 1.
- **Specs changed:** 2 commits. **Plans filed:** 0; none was needed (see the gap records below).
- **Waiting in the ledger:** 5 (s5-1, s5-2, s5-3, s5-4, s5-5) in `ledger-waiting.json`. Each entry has its quotes, proposed title, expectation and a concrete confirmation plan, so it can be filed when a place frees.
- **Precision:** held divided by checked is 7/10 = 0.70 when held-in-part counts as held, and 6/10 = 0.60 counting only findings that clear the bar. Severity: the finder's CRITICAL/HIGH became medium in every held finding.

## Commits (all on `codetracer-pm` `latest`, pushed, fast-forward)

| Commit     | What                                                                                                                                                                                                                                                                                                                                              | Gap record                                                                                                                                                                                                                                             |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `f714a2b2` | `issues/2026-11-29-the-snapshot-lockstep-memo-calls-any-tick-strong-record-vs-replay-snapshots-sound-while-the-record-arm-runs-natively.md`, status `open`. Its Evidence holds the grep comparison and its output.                                                                                                                                | n/a (record)                                                                                                                                                                                                                                           |
| `cb35255f` | Spec fix for s3-3: `MCR-Snapshot-Lockstep-Soundness.md` §3.1 and the §3.2 table separate replay-vs-replay (any tick) from record-vs-replay (sync-turn barriers and single-threaded instants, on both arms), and point to OS-Simulation-Regimes §1A.2 instead of restating it.                                                                     | **The code already matches.** The memo says "Nothing here is built yet". The only lockstep comparison in `codetracer-native-recorder` (`ct_cli/src/ct_cli/lockstep_diff_cmd.nim`, M-EMC2) pairs two replay-worker children, so it is replay-vs-replay. |
| `5e6e2ca0` | Deletes the s3-3 record, which `cb35255f` resolves.                                                                                                                                                                                                                                                                                               | n/a                                                                                                                                                                                                                                                    |
| `21319116` | Spec fix for s3-2 (spec lags code): `MCR-Bootstrap-Determinism.md` §1A.8.3, §1A.8.4, the §9 MW88l-full-Mode-B row and the Order line now say full Mode B creates a heap at the recorded VA, swaps `PEB.ProcessHeap` and leaves the initial heap in place. The row points to `MCR-Heap-Strategy-Outcomes.md` Strategy F, which owns the mechanism. | **The code already matches.** `bootstrap_stub_windows/stub.asm` on `origin/agents` (line 1058) and `origin/dev` (line 1012): "is LEFT IN PLACE; ... We do not call RtlDestroyHeap on".                                                                 |

All commit messages are multiline Conventional Commits with no trailers. Neither spec file carries an `Approved` status; both say "Design memo".

## Proposed amendments I did not make

1. **s3-1, below the bar.** In `MCR-Stage0-MW88e-Landing.md` §4.3 (and the matching comment in `library_init_windows.nim`), the sentence "program `VirtualAlloc`s are rounded up to that granularity and therefore exceed the bound" is wrong. Region sizes round to 4 KiB; only the base aligns to 64 KiB. The filter's safety rests only on the "no program code before boundary C" invariant, which §7.1 and the MW88h Limitations already state. Suggested change: replace the rationale with that invariant. This is a dated landing memo, so I left it to the owner.
2. **s3-2, Mode A (owner decision).** The deferred Mode A (`MCR-Bootstrap-Determinism.md` §1A.8.4, the §9 MW88l-Mode-A row, Heap-Strategy-Outcomes Strategy G) still prescribes `RtlDestroyHeap` right after SBI-10 READY. Strategy F's own text says this is unsafe at that point, because "the loader bookkeeping in the kernel heap is still live". Choosing Mode A's heap sequence is a design decision, so I made no change.
3. **s5-2 and s5-3, once filed.** Two sections of the Windows contract record present-day gaps inside the spec: the "Boundaries" paragraph ("Not observed on the Godot recordings; named here as the next instance of this class") and "**Open:** this answer, and the view's bytes, come from the replay host". When these findings leave the ledger, the spec should state the target rule and the gap text should move into the issue. The ledger entries say so.

## What only a live run or an operator decision can settle

- **Live Windows runs.** All five ledger findings need one. Each has its own plan in `ledger-waiting.json`:
  - s5-1: a canary file at a path that is opened with SUPERSEDE or DELETE_ON_CLOSE and then backs a section.
  - s5-2: a guard-page and a canary buffer for `NtQuerySystemInformationEx`.
  - s5-3: a same-name substitute for a mapped data file.
  - s5-4: a recycled RootDirectory value with two `x.dat` files.
  - s5-5: LOCK XADD through two views of one section, with the arrival order forced.
  - Nothing was built or run on this host.
- **Operator decisions:**
  - Whether the bound of 10 unconfirmed issues applies per project or per batch. Applied per project, it is already full, so no finding of this batch could be filed provisional.
  - Whether a document-only `open` record should close in the spec commit, as I did, or wait for the clean re-review.
  - Mode A's heap sequence.
- **Re-review.** The two edited sections should be reviewed again from a clean state.

## Notes

- Friction notes: `friction-notes-r7ct.md` (5 entries).
- Not run: `markdownlint-cli2` and `typos` are not installed here. `ah lint` does not apply to Markdown records.
- Scratch clones are under the session scratchpad. No operator checkout was modified; `~/m/codetracer-specs` and `~/m/codetracer-native-recorder` were only read (log, show, grep).
