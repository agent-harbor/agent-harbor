<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch r5rb (project reprobuild-specs)

> **Manager-only document. It names private paths. Do not paste it into a public tracker.**

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where the records go

- Every document in `file_first` is in `reprobuild-specs`, which has been renamed `reprobuild-pm` (as in `precedent/filing-report-reprobuild.md`). The bundle commit `b5de3204` is an ancestor of `reprobuild-pm` `latest`. The tracker is `reprobuild-pm/issues/` (AGENTS.md: "Our own software, including every repository in the table above, goes in `issues/` here"). Mainline `latest`, direct fast-forward push. The repository is private, so nothing went to a public repository.
- Record format: the tracker's own (Markdown, header table) and its lifecycle (`Provisional-Issue-Lifecycle.md`: `provisional` → `confirmed`). The brief's "open" is written `confirmed` here (friction note).
- Clones: `work/pm` (filing), `work/chkA` and `work/chkB` (one per checker). Each holds reprobuild-pm, reprobuild and runquota, all `--filter=blob:none` with full history. Read at reprobuild-pm `latest` `59e21194`, reprobuild `agents` `89a3b0f57` and runquota `agents` `de99e3b`. The clones are left under `work/` for the re-review. They are not shared with any other session.
- Duplicate search: `git grep` over open `issues/` and `milestones/`, plus the names of every deleted record (`git log --no-renames --diff-filter=D --name-only -- issues`, 5124 lines). For findings 3 and 9, the closing commits of the resolved records were read as well.

## Counts

|                                                                        | n                                                                                                 |
| ---------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------- |
| Checked (one fresh checker each, never more than two at once)          | 10                                                                                                |
| Holds                                                                  | 2 (f1, f5; both duplicates)                                                                       |
| Holds in part                                                          | 3 (f3, f6, f8)                                                                                    |
| Does not hold                                                          | 1 (f0)                                                                                            |
| Already specified: reviewer miss                                       | 3 (f2, f7, f9)                                                                                    |
| Already specified: spec lags code                                      | 1 (f4)                                                                                            |
| Duplicates (evidence added to the existing record)                     | 2 (f1, f5)                                                                                        |
| New records filed `provisional`                                        | 2 (f3, f8)                                                                                        |
| Moved to `confirmed` (demonstrated by a comparison over the documents) | 3 (f1's existing record, f3, f8)                                                                  |
| Specs changed                                                          | 3 commits                                                                                         |
| Plans filed                                                            | 0 (each gap is already planned or already implemented; see the gap records below)                 |
| Waiting in the ledger                                                  | 0 (`ledger-waiting.json`). The bound was not reached. The 59 `deferred` findings were not checked |

**Precision:** 2/10 = 0.20 held as written; 5/10 = 0.50 counting held in part. f6 held only in part and fell below the bar, so 4/10 led to a record or an addition to one.

### Verdicts, with reasons (details and quotes in `checks.json`)

- **f0 (CRITICAL, Memory-Caps zero cap): does not hold.** A zero memory charge counts as having no memory dimension (runquota `runquota_daemon.nim:4172`, `lease.resources.memory.value == 0'u64` → no cap). `fitsNow` makes B−H ≥ m > 0, so a cap of 0 is never granted. I verified the line and the spec quotes myself.
- **f1 (CRITICAL, gateway basename): holds; duplicate** of `2026-11-29-two-workspace-roots-with-the-same-basename-…` (batch r4rb1). The check added §2.1's "Two workspaces sharing one bare can trust different signers". The record moved to `confirmed` with the grep comparison. The code test in the record is still owed.
- **f2 (CRITICAL, ratchet anchor): already specified, reviewer miss.** CLI/gateway.md says "Known gap, shipped (PG-7 owns closing it)". §4.2 is owner-DECIDED, "STATED, not hidden". PG-7 plans the tests, and DEFER-PG-DELETE-RECREATE covers delete-then-recreate. The same gap was filed and closed before (`13451648`, with a document gate).
- **f3 (CRITICAL, Remix install lock): holds in part** (Medium). The `dependencies` row is "derived … at the built state", but the lock is written at the gated state and never changes. The review's dilemma does not hold, because the row already refuses an undeclared package.
- **f4 (CRITICAL, lock not authoritative): already specified, spec lags code.** NLF-M3 landed (PR #85, `ae71338f9`). The CLI forwards versions and variants as hard pins (`renderLockPins(graph.solution.packages, graph.solution.variants)`, which I verified at reprobuild `6944f8080`), and the three NLF-M3 tests exist. Named-Lock-Files §1.2 still described the old code.
- **f5 (HIGH, named locks outside the gates): holds; duplicate** of `2026-11-12-workspace-lock-names-…` (awaiting an owner decision; this is the third time it has been raised). Corrections added: the integrity recompute belongs to pre-receive, a `--lock` rebinding commits nothing, and nothing in use declares a committed named lock (Medium).
- **f6 (HIGH, release outside the epoch fence): holds in part, below the bar, not filed.** The trigger is the stale-`want` defect that is already fixed (nim-shm-lease `heldVec`: `if ledgerAt(v, i) != e: continue`). The spec already lists the missing model check as open (§"Structures Not Yet Built"). The segment is a macOS prototype, and shared-memory admission is rejected for v1.
- **f7 (HIGH, macOS fork escape): already specified, reviewer miss.** §macOS says "**What the kill cannot reach** is a process that left the group and the ancestry before the tracker found it". The comparison table says confinement on macOS is "no public mechanism".
- **f8 (HIGH, clean deletes user files): holds in part** (Medium). clean.md contradicted itself about user files inside an opaque output. Removing the whole tree is the recorded design (Incremental-Invalidation §"Non-regular outputs"), so the quarantine fix was rejected.
- **f9 (HIGH, solver cache not implementable): already specified, reviewer miss.** §5.6 specifies the two-wave protocol, and the NLF-M5 amendments to Configurable-System and Locking-And-Solver have landed. `repro_lock_gen` implements it (PR #88).

## Commits (reprobuild-pm `latest`, pushed; tip `461ac781`, `git fetch` shows the remote equal to the local HEAD)

| Commit     | What                                                                                                                                                  | Finding |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- | ------- |
| `52cd78c3` | issues: evidence added, same-basename gateway record → `confirmed`                                                                                    | f1      |
| `dc6b24ed` | issues: new provisional record, install-lock timing                                                                                                   | f3      |
| `c40e3445` | issues: the same record → `confirmed` by comparison (`lockcmp.sh`, exit 1)                                                                            | f3      |
| `2cdccf65` | **spec(remix)**: lock `dependencies` derived when the lock is written; the built state re-derives the set and refuses a difference; closes the record | f3      |
| `90d166ea` | issues: evidence added to the named-lock coverage record                                                                                              | f5      |
| `217e1487` | issues: new provisional record, clean.md user-file promise                                                                                            | f8      |
| `cd052b5c` | issues: the same record → `confirmed` by comparison (`cleancmp.sh`, exit 1)                                                                           | f8      |
| `d134d800` | **spec(clean)**: the promise is scoped to files outside an opaque output; closes the record                                                           | f8      |
| `461ac781` | **spec(named-locks)**: §1.2 states that the committed lock pins the solve                                                                             | f4      |

After each spec edit, its comparison passes (exit 0). No trailers. No hooks ran: the clone had none. The pushes used no `--no-verify`.

### Gap record for each spec commit (Stage E)

- `2cdccf65` (Remix-Protocol): already planned. `milestones/ReproOS-Remix-Protocol-And-Registry.milestones.org` M6, deliverables "Resolve exact Remix release … into a committed install lock" and "Build and test in isolation before presenting…". The landed `InstallLockW` has no dependencies field (reprobuild agents `89a3b0f57` `install.nim`), so no code follows the old reading.
- `d134d800` (CLI/clean.md): no gap. The code already matches: reprobuild agents `89a3b0f57` `output_cleanup.nim` removes an opaque output with `removeDir`.
- `461ac781` (Named-Lock-Files §1.2): no gap. NLF-M3 is done, and the code and tests are listed above.

## pending push to agents

None. Nothing was committed to agent-harbor, platform or any product repository.

## Proposed amendments (not made: I am not sure they are right)

1. **f1, Push-Gateway-Wiring §2/§5.1:** key the gateway by a workspace identity that is unique per root. The cache-ref namespace (`discoverLiveWorkspaceNames`) uses the same basename, so the choice of identity spans Workspace-Alignment too. That is a design decision, not a wording fix.
2. **f9, Named-Lock-Files §5.6 and §1.1:** "the current arrangement — where the solve runs at module-init … — is the deviation" and §1.1's measured N-solves-at-init may also lag the code since NLF-M5. Nobody traced whether any `repro build` path still solves at module init. The paragraph after §1.2's edit ("This is a `MUST` … and the implementation does not meet it") depends on the same answer.
3. **Named-Lock-Files as a whole:** it carries much dated `[MEASURED]` history, which Spec-Driven-Development.md keeps out of specs. A restructuring is the owner's call.
4. `issues/2026-11-12-the-incremental-re-solve-bound-ignores-…` (option 4) still says the CLI's lock handling "has this shape by accident" and cites the old §1.2. The record's owner should update it.
5. **f2:** CLI/gateway.md and Push-Gateway-Wiring keep "Known gap, shipped" and "not yet" status text inside the spec. Under the S12 rule that text belongs in PG-7. Moving it would also need its document gate (`tools/check_ratchet_new_branch_anchor_agrees.py`) changed, which is the owner's call.

## What only a live run or an operator can settle

- f1: the code test in the record (two same-basename workspaces, `repro gateway migrate` twice, a push judged with the wrong keys). It needs a reprobuild build. It was not run here.
- f5: the owner decision recorded in the existing record (which lock files the hooks, gates and CI cover).
- f6, f7: whether the owner wants deterministic tests of the documented limits (the release race, the macOS fork escape). No record was filed.

## Notes

- `just lint-plan` is already red on `latest` (four unrelated Status lines). `markdownlint-cli2`, `typos` and `lychee` are not installed. The spec edits were checked by the comparisons and by reading (friction note).
- The bound was applied per batch, because the tracker already holds 213 `provisional` records (friction note).
- Friction notes: `friction-notes-r5rb.md` (7 entries).
