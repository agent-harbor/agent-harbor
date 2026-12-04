<!-- cspell:disable -->

# Batch r9ct report: codetracer-specs (now codetracer-pm), clusters `ctfs-seek-reader-and-format-evolution`, `cov-…-recording-backends-s2`, `cov-…-recording-backends-s3`

> Manager-only. It names private paths. codetracer-pm is PRIVATE (`gh repo view`: PRIVATE, ADMIN); codetracer-native-recorder is PRIVATE; codetracer and codetracer-trace-format-spec are PUBLIC. Nothing was written to a public repository.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Preflight

- Owner and tracker of every cited document: `codetracer-pm` (renamed from `codetracer-specs` 2026-10-02, `~/m/repos/codetracer-pm.toml` `previously`). It is its own tracker: `issues/`, Markdown records with a header table (r8ct, reprobuild and metacraft precedent). Mainline `latest`, direct fast-forward push. No hooks in the clone. Nothing bypassed.
- Clone `work/codetracer-pm`, `--filter=blob:none`, not shallow. The bundles were read at `ec393644`; the checks ran at `b31d3901`/`edb8b865`.
- Bound: the tracker already held **11 unconfirmed records** (10 `provisional`, 1 `provisional (awaiting decision)`) before this batch, so the bound of 10 was already exceeded. Only findings demonstrated by a comparison were filed, as `open`. The rest went to `ledger-waiting.json`.
- Duplicate search: a live `issues/` grep over about 40 terms, plus the resolved-record filename ledger (`work/deleted-issues.txt`, 4,022 lines from `git log --diff-filter=D`). I did not run a pickaxe; r8ct found it does not finish in a blobless clone. I also read r8ct's verdicts on the same s2 document.

## Checks

Two independent sub-agents checked the findings. Each had its own clones of codetracer-pm and codetracer-trace-format-spec and read-only `git show` access to codetracer and codetracer-native-recorder. Each got only the finding texts. Checker 1 took F1, F4, F7, F10 and F2; checker 2 took F3, F6, F9, F5 and F8. Every quote, defeater and measurement is in `checks.json`.

| F   | Finding                                                                       | Verdict                               | Outcome                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| --- | ----------------------------------------------------------------------------- | ------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| F1  | Enclosing-call lookup for nested calls (ctfs)                                 | holds                                 | **Duplicate** of open `2026-11-28-the-seek-based-reader-finds-a-steps-call-by-range-containment-…md` (it already merges 4 earlier batches). Evidence added: boundary cases, and a step inside a call that has not returned (`efaadf11`).                                                                                                                                                                                                                              |
| F2  | Boundary-C walkers exclude by memory shape (MW88d/e/m)                        | holds in part                         | MW88d/e/m exclude by shape, and MW88e §7.1 concedes "it could exclude legitimate program state". But msvcrt-heap, tppworker-stack and loader-bookkeeping are already tracked paper-over debt (MW88r-C-3 §2.3, MW91-A/E/F). What is missing: owner-published extents, negative controls, and an ownership proof for the MW88l reservation. The MW88m trigger is weakened by the record/replay page-count check. Needs a Windows run, so it went to **ledger-waiting**. |
| F3  | `preadv`/`preadv2` and the `select` family's write-back replay unrefused (s2) | holds                                 | **Filed open**, `0bd2a0be`.                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| F4  | Two layouts for step values (ctfs)                                            | holds in part                         | **Duplicate** of open `2026-11-29-the-seek-based-reader-design-restates-the-record-layouts-…md` (its "remaining item 1"). The normative spec chooses `values.dat`. Spec fixed `80bc6de4`, addendum `93ab2577`.                                                                                                                                                                                                                                                        |
| F5  | A failed v2 recreation event is not atomic (s3)                               | holds in part (low)                   | Only cursor atomicity is specified, and the driver writes the result registers before the OUT buffers. A failure is a terminal `rsrSyscallError` stop, so this is low severity. Needs fault injection, so it went to **ledger-waiting**.                                                                                                                                                                                                                              |
| F6  | E4/E4a decoder not implemented to its safety level (s2)                       | **already specified: spec lags code** | E4 and E4a rule 4 landed on recorder `agents` (`66eb59c8a`, `5b06d52a5`, `67ca248be`, with gates). The status rows, header, §3.4 note and R6 were stale. The OpenSSL 3.3.3 trigger **does not hold**: every program that loads it is refused (exit 78). Data under an untyped label is a named residual (§3.4 rule 5). Spec fixed `16fd3466`.                                                                                                                         |
| F7  | TraceReader borrows vs an evicting LRU (ctfs)                                 | holds                                 | **Filed open (awaiting decision)**, `45637204`. The shipped reader added owned twins and never-evicting `OnceCell` slots.                                                                                                                                                                                                                                                                                                                                             |
| F8  | No dependable replay-mode admission (s3)                                      | holds in part                         | The Feeding note contradicts Regimes §5.3 (spec fixed `2c00ccf8`). The default-mode mismatch and the Linux native path ignoring `--os-simulation` are the open owner decision `spec/Planned-Work/native-recorder-open-decisions-2026-10.md` §10 and are recorded as "Open" in `spec/CLI/ct-mcr/replay-worker.md`. "Silently dropped `strong-kernel`" is stale under `--emulator`, which now refuses it (XMR-CM1).                                                     |
| F9  | Recorder and recorded program share a security domain (s2)                    | holds in part                         | No spec states recording integrity against a hostile recorded program, but it is **planned**: `milestones/Continuous-Server-Recording.milestones.org` M5a ("the recorded process to the recorder"). The isolation half does not hold: the recorder has the target's own credentials, and host/tenant isolation belongs to `Threat-Model.md`. Not filed. r8ct judged the equivalent a reviewer miss.                                                                   |
| F10 | Auxiliary indexes vs streaming and bounded memory (ctfs)                      | holds in part (low, below the bar)    | The bounded-memory requirement (§1.3 item 7) is a reader requirement. A missing `step-map.ns` falls back to a scan (`internal-files.md`). What remains goes on the corrections list.                                                                                                                                                                                                                                                                                  |

## Counts

- **Checked: 10.**
  - Held: 3 (F1, F3, F7).
  - Held in part: 6 (F2, F4, F5, F8, F9, F10).
  - Already specified: 1 (F6, _spec lags code_; 0 reviewer misses).
  - Does not hold: 0 whole findings. Parts rejected: F6's OpenSSL trigger (the image is refused, exit 78), F9's tenant-isolation half (same credentials; isolation is the deployment's job), F10's claim that a killed recording loses navigation (the scan fallback keeps it), and F8's "silently dropped" claim under `--emulator`.
- Duplicates: 2 (F1, F4), each with evidence added.
- Filed as provisional: 0, because the bound was already full.
- Filed open by comparison: 2 (F3, F7). Moved from provisional to open: 0.
- Not filed because planned or decided: F8's remainder (decision §10) and F9 (milestone M5a).
- Waiting in the ledger: 2 (F2, F5), in `ledger-waiting.json`. The 29 `deferred` findings were not checked.
- **Precision (held ÷ checked): 3/10 = 0.30.** Counting held in part as held: 9/10.
- Specs changed: 3 commits. Plans filed: 0. Failing tests added: 0 (reasons below).

## Commits (codetracer-pm `latest`, one fast-forward push `f1c9e2d0..93ab2577`; `git ls-remote` = `93ab2577`)

| Commit                       | What                                                                                                                                                                                                                                                                                                             | Gap record                                                                                                                                                                                                                                                                                                              |
| ---------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `80bc6de4` spec(trace-files) | F4. `Seek-Based-CTFS-Reader.md` §2.1 lists the four runtime members and takes their layouts and chunk sizes from `trace-events.md` / `internal-files.md`. §2.3, §3.2, §5.1, §5.2, §5.4, §9.2, §9.13 and §12 read values from `values.dat`. §5.1's duplicated `step_chunk_offsets`/`step_cache` fields are fixed. | The code already matches: the codetracer db-backend reads `values.dat` (`trace_reader.rs` `seekable_variables_at`, `ctfs_trace_reader/step_value_stream_source.rs`). Remaining doc work is recorded in the existing issue (addendum `93ab2577`): calls and events chunk size, still 1024 in §2.4, §3.4, §9.8 and §9.10. |
| `16fd3466` spec(mcr)         | F6. `MCR-Linux-Instruction0.md`: E4 and E4a rule 4 rows ✓ with recorder commits and gates (the design status stays "Proposed"). The header's "except E4 … wait on" is removed, as is §3.4's "Today the unproven residual is patched". R6 states the refusals of the decided rule.                                | None needed: the code matches on codetracer-native-recorder `agents` (`66eb59c8a`, `5b06d52a5`, `67ca248be`; gates `test_scan_unproven_syscalls_decided_linux`, `test_li0_5_declared_data_in_gaps_linux`). These are not yet ancestors of `dev` (`beb55a53c`) and wait on ordinary promotion.                           |
| `2c00ccf8` spec(mcr)         | F8 (duplication). `MCR-Replay-Result-Feeding.md`: Configuration A is native replay and `strong-userspace`; B is `strong-kernel`. "Why B is deferred" becomes "How B coexists with A" and points to Regimes §5.3 as the rule's one owner.                                                                         | Existing plan: `milestones/MCR-Cross-Mode-Replay.milestones.org` XMR-CM2 (Linux kernel-role `strong-kernel`, `:status: planned`) and XMR-CM4 (Windows mode arms, planned).                                                                                                                                              |
| `0bd2a0be` issues            | F3, new record, `open`. The Status line says the `select` half was measured as recorded in the spec, the `preadv` half is shown by a capture-table grep, and the failing test is owed.                                                                                                                           | —                                                                                                                                                                                                                                                                                                                       |
| `45637204` issues            | F7, new record, `open (awaiting decision)`: owned records, pinned handles, or keep never-evict and amend §1.3 item 7.                                                                                                                                                                                            | —                                                                                                                                                                                                                                                                                                                       |
| `efaadf11` issues            | F1 addendum to the existing record.                                                                                                                                                                                                                                                                              | —                                                                                                                                                                                                                                                                                                                       |
| `93ab2577` issues            | F4 addendum to the existing record: what `80bc6de4` resolved and what remains.                                                                                                                                                                                                                                   | —                                                                                                                                                                                                                                                                                                                       |

`just check-crosslinks` passed after the spec edits. Every commit is path-limited and Conventional with a body, with no trailers. I rebased once over `f1c9e2d0`, an unrelated GUI spec commit, before the push.

## Tests

- F4, F6, F8: no test, because each fix is a document edit (stale text or a contradiction between specs).
- F3: no test. It needs a codetracer-native-recorder build and a `cpuid_fault` host (or the recorder's debug opt-out), and I did not check this host for `cpuid_fault`. The record carries the fixture plan and a control.
- F7: no test. It needs a recording of at least a million steps and a resident-memory assertion, and the ownership model is undecided. The record carries the plan and a control.

## Proposed amendments (not made)

- **F3:** `MCR-Linux-Instruction0.md` §3.9 rows for `select`/`pselect6`/`ppoll` and `preadv`/`preadv2` carry "**open**" and measurement history. Proposal: state the design (multi-region OUT rows, and refusal by `rsrMissingReplayInput` without them), and leave the gap to `0bd2a0be`'s record. I left it because the whole table uses a status column, and changing two rows alone would break its convention.
- **F1:** define the enclosing call in `codetracer-trace-format-spec` `trace-events.md` (public) as the innermost containing call, then point §2.2 at it. Not made because the thread-interleaving case (in the record since `r6ct`) and the open-call case make it an owner decision, not a wording fix.
- **F7:** rewrite File-Backed-Replaying §4.1/§4.6 and Seek §5.1–§5.5 once the decision is taken.
- **F10 corrections (below the bar):**
  - Seek §1.4 sizes `step-map.ns` at "O(unique source lines)", while §9.12 says the builder holds O(steps).
  - No writer-memory bound or publication cadence is stated for the close-time indexes.
  - `cell-changes.ns` and `origins.idx` have no absent-index rule, and exist in neither the normative spec nor the code.
  - Seek's own header "Status: Design — No implementation yet" is stale.
- **F8:** Regimes §1.1 says Strong "works for any recording" and is the default; that, and the stale "silently dropped" correction, wait on decision §10.
- **F9:** as r8ct proposed, at most one cross-reference to M5a / `Threat-Model.md`. Not made, because it is planned.

## What only a live run or an operator decision can settle

- F2: Windows stage-0 negative controls (`ledger-waiting.json`).
- F5: fault injection in the v2 recreation API (`ledger-waiting.json`).
- F3: the failing replay test on a `cpuid_fault` host.
- F7: the owner's choice of ownership model.
- F8: native-recorder-open-decisions §10 (default replay modes; Linux and macOS native replay reading `--os-simulation`).
- F6: promotion of the E4/E4a commits from `agents` to `dev`.
- Operator: whether a measurement recorded inside the owning spec (F3) is enough to file `open` (friction note).
- Operator: a confirmation pass over codetracer-pm's 11 unconfirmed records before the next codetracer batch.

## Housekeeping

These are left in place for the manager to delete:

- the checker clones `work/checker1`, `work/checker2`;
- my clone `work/codetracer-pm`;
- the finding texts in `work-findings/`.

The checkers wrote only their `answer.json`. No background processes remain; the one detached wait loop was killed by its ID.
