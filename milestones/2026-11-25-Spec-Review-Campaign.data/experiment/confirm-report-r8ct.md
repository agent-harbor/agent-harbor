<!-- cspell:disable -->

# Batch r8ct report: codetracer-specs (now codetracer-pm), cluster `cov-codetracer-specs-spec-recording-backends-s2`

> Manager-only. It names private paths. codetracer-pm is PRIVATE (checked with `gh repo view`: `visibility PRIVATE`, `viewerPermission ADMIN`).

STAGE A DONE · STAGE B DONE · STAGE C DONE (nothing to file) · STAGE D DONE (nothing to confirm) · STAGE E DONE · STAGE F DONE

## Preflight

- Document: all 10 `file_first` findings cite one document, `spec/Recording-Backends/Multi-Core-Recorder/MCR-Linux-Instruction0.md`. `docs` was empty in candidates.json, so I took the path from the bundle header (friction note).
- Owner and tracker: `codetracer-specs` was renamed `codetracer-pm` on 2026-10-02 (`~/m/repos/codetracer-pm.toml`, `previously`). Both URLs resolve to the same `latest`. The repository is its own tracker: `issues/`, Markdown records with a header table, following the reprobuild and metacraft precedent. Mainline is `latest`, landed by direct fast-forward push.
- Clone: `git clone --filter=blob:none -b latest`, not shallow (`is-shallow-repository` false). The bundle was read at `f42beaff`; the head was `21319116` at the check and `f0bda990` at the edit. Three commits touched the document in between; none touches the cited passages.
- Bound: the tracker already held **10 `provisional` records** (all filed 2026-11-29), so the bound was reached before this batch began (friction note). In the end nothing passed its check, so the bound did not matter.
- Duplicate search: live `issues/` grep over 19 terms, and the resolved-record filename ledger (1,448 deleted files). I stopped the full pickaxe after more than 10 minutes in the blobless clone (friction note). One duplicate found (finding 2, below).

## Checks (two independent sub-agents, each in its own working copy, each given only the finding text and the repositories)

| n   | Severity | Finding                                           | Verdict                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| --- | -------- | ------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | HIGH     | No adversarial isolation boundary                 | already specified: reviewer miss. `Observability-Platform/Threat-Model.md` §3.1 (line 139) puts the recorded service and its `ct-mcr` recorder in one Edge zone and treats the recording as "attacker-authored bytes"; attacker A1 "Holds code execution in the service process and its recorder". Residual (e) is about _another_ process's `process_vm_writev`. What remains is a missing cross-reference, below the bar.              |
| 2   | HIGH     | Code written through an alias runs uninstrumented | already specified: reviewer miss, **duplicate**. §3.4 residual (0) states it verbatim, with "nothing checks that it does". Tracked by `issues/2026-11-20-code-written-through-an-alias-into-a-covered-executable-page-and-never-reported-runs-uninstrumented.md` (in-progress; owner decided 2026-11-25 "intercept them"; RW-1..RW-8), which already has the negative fixture. No new evidence to add, so the record was left unchanged. |
| 3   | HIGH     | Following a child does not imply it replays       | does not hold. Copy-fork children replay since LI0-8d d2 and an exec'd last image since d3 (§3.13 Implementation status; the "LI0-8d in detail" status). Remaining cases stop by name, with `processNotice`. One P9 sentence was stale, **spec lags code**, fixed (`e4e24fe1`).                                                                                                                                                          |
| 4   | HIGH     | Cross-process synchronization                     | already specified: reviewer miss. `MCR-Joint-Replay.md` (linked from P7) specifies object identity, keys, the joint futex serializer, cross-process turns, B2 capture and refusal by name until it lands (§11).                                                                                                                                                                                                                          |
| 5   | HIGH     | ELF instruction-boundary inference                | already specified: reviewer miss. E4 rule 5 "Where it fails", E4a rules 3 and 4, and the declared-data guard's "Not covered" line state every case. E4: "An unproven site in a file-backed image is a refusal by name — never a patch, never a skip."                                                                                                                                                                                    |
| 6   | HIGH     | Two descriptor-isolation bypasses                 | already specified, **spec lags code** for the io_uring half. Recorder `9cff14e49` answers every `io_uring_setup` with `-ENOSYS` (on `agents`, not yet on `dev`), and §3.8 already relies on that. The `CLONE_VM` without `CLONE_FILES` residual is disclosed and unusual. Fixed (`5f8ea00a`).                                                                                                                                            |
| 7   | MEDIUM   | Hook-stack table exhaustion                       | already specified: reviewer miss. T6 is a requirement; LI0-3 (not started) plans reclamation and a fail-first test with 1100 sequential threads.                                                                                                                                                                                                                                                                                         |
| 8   | MEDIUM   | CoreCLR stubs not covered                         | already specified: reviewer miss. The "established by reading" paragraph is marked WRONG in place and superseded by "Decided 2026-09-30": template-copy trap, refusal of an unknown template by name (exit 95), the `dea76531d` refusals.                                                                                                                                                                                                |
| 9   | MEDIUM   | Signal deferral against GC suspension             | already specified: reviewer miss. §5.3 names the risk for CS-8. `MCR-Async-Signal-Delivery.md` §3A.7.1 bounds every deferral (an event count and a wall-clock deadline), which rules out the deadlock; tests G1–G4 run GC under recording.                                                                                                                                                                                               |
| 10  | MEDIUM   | Tick semantics of exec'd children                 | already specified: reviewer miss. §3.16 "Each image states its own source", "Readers ask per image … never from the root's metadata", and an error for a missing member; Arm C crosses `execve`. The design is not yet in the recorder (checker's `git grep` found nothing), but the section's status says "building".                                                                                                                   |

Full answers with word-for-word quotes and line numbers are in `checks.json`.

## Counts

- Checked: 10. Held: 0. Held in part: 0. Rejected: 10, made up of 1 "does not hold" (n3) and 9 "already specified" (7 reviewer miss, 2 spec lags code: n6, plus the stale sentence n3 exposed).
- Duplicates: 1 (n2).
- Filed as provisional: 0. Moved to open: 0. Waiting in the ledger: 0 (`ledger-waiting.json`). The 5 `deferred` findings were not checked.
- **Precision: 0/10 = 0.**
- Specs changed: 2 commits. Plans filed: 0. Tests added: none (`no test`: both fixes are document edits).

## Spec commits (codetracer-pm `latest`, pushed by fast-forward `f0bda990..e4e24fe1`; `git ls-remote` confirms `e4e24fe1`)

| Commit     | Finding | Change                                                                                                                                                                                                                                                  | Gap record                                                                                                                                                                                                                                                         |
| ---------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `5f8ea00a` | n6      | §3.4 "Recorder descriptors": states that the recorder answers every guest `io_uring_setup` with `-ENOSYS` and records it, so no descriptor is closed by `IORING_OP_CLOSE`; drops `io_uring`'s `IORING_OP_MADVISE` from residual (e).                    | None needed: the code matches. codetracer-native-recorder `9cff14e49` ("answer io_uring_setup with ENOSYS, as rr does") is on `agents` (`5dd000ebfd5a`). It is not yet an ancestor of `dev` (`beb55a53cf8e`), so it waits on ordinary promotion.                   |
| `e4e24fe1` | n3      | §3.13 P9: replaces "Until LI0-8d lands, the emulator's existing named stop … stays in place" with the rule: a process the replay does not replay is named in `processNotice`, and a child it cannot reach stops by name, saying it is in the recording. | Existing plan: `milestones/MCR-Linux-Instruction0.milestones.org`, LI0-8d item (line 709, `[ ] LI0-8d: a posix_spawn / fork + execve fixture records both …`) and LI0-8c (line 707). The shipped part (d2 `4fcd52da7`, d3) is cited in the spec's status sections. |

`just check-crosslinks` passed after the edits. No hooks exist in the clone; nothing was bypassed. There are no trailers.

## Proposed amendment (not made)

- n1: MCR-Linux-Instruction0.md could name, in one sentence in §3.4, that same-process recording is not a security boundary, citing `Observability-Platform/Threat-Model.md` §3.1. I did not make it: the threat model is already the one owning place, and the brief says not to add pointers for a reviewer miss. Your call.
- §3.4's list of thread exclusions still lists "io_uring workers (PF_IO_WORKER)". With `io_uring_setup` refused, none should exist. I left it, because I am not sure nothing creates one before the recorder runs.

## What only a live run or an operator decision can settle

- n6 / `5f8ea00a`: the spec now matches `agents`. Until `9cff14e49` reaches `dev`, `dev` builds still map rings.
- n10: §3.16 is specified and not implemented; that is planned work, not a defect.
- n7: LI0-3 reclamation, planned and not started.

## Housekeeping

Checker working copies under `work/checker1`, `work/checker2` and my clone `work/codetracer-pm` are left in place; delete them when the manager is done. The sub-agents wrote only their `answer.json`.
