<!-- cspell:disable -->

# Filing report io-b1 (project io-mon, cluster io-mon-and-stackable-hooks)

> Manager-only. It names the private tracker `reprobuild-pm` and its specs. Do not paste it into a public repository.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec changed) · STAGE F DONE

## Where the records went (preflight)

- The documents belong to `io-mon` (public, mainline `dev` `f91b9e0`, agents land on `agents` `65e7d5d`) and `nim-stackable-hooks` (public, `dev` `d715806`). Both manifests say "Governed by reprobuild-pm". The `reprobuild-pm/README.md` deviation register lists `io-mon/issues/` and `nim-stackable-hooks/issues/` as **legacy: "file new issues here, not there"**. So every record went to **`reprobuild-pm/issues/`** (private, `latest`, direct push), in that tracker's own Markdown format and `Provisional-Issue-Lifecycle.md` statuses (`provisional` → `confirmed`, not `open`). The legacy directories and their history were searched too.
- Visibility checked without credentials: io-mon and nim-stackable-hooks answer `ls-remote`; reprobuild-pm asks for a username. Nothing was written to a public repository.
- Clones: `--filter=blob:none` work trees (not shallow), plus full bare clones for the archive search (`git log -G` is impractically slow in a partial clone; see friction).
- Bound: 3 io-mon provisional records already in the tracker, 4 added, so 7 of 10. Nothing waits in `ledger-waiting.json`.

## Numbers

|                                    | Count | Findings                                                                  |
| ---------------------------------- | ----- | ------------------------------------------------------------------------- |
| Checked                            | 10    | F1–F10                                                                    |
| Held                               | 1     | F3                                                                        |
| Held in part                       | 5     | F1, F2, F8, F9, F10                                                       |
| Rejected                           | 4     | F4, F5 (already specified), F6, F7 (do not hold)                          |
| Duplicates (evidence appended)     | 2     | F4 (rejected as new, already tracked), F8 (held in part, already tracked) |
| Filed as provisional               | 4     | F2, F3, F9, F10                                                           |
| Moved to confirmed (by comparison) | 1     | F1 (filed directly as `confirmed`)                                        |
| Specs changed                      | 0     |                                                                           |
| Plans filed                        | 0     |                                                                           |
| Waiting in the ledger              | 0     |                                                                           |

**Precision**: held (fully or in part) over checked = 6/10 = **0.60**. New defects, not already tracked: 5/10 = 0.50. Every finding the checkers kept had its severity lowered from HIGH to Medium.

## Records (reprobuild-pm `latest`, pushed, tip `4d957984`, from `f263a7e8`; fast-forward, no hook, one attempt)

| F   | Status                                      | File under `issues/`                                                                                                                     | Commit     |
| --- | ------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- | ---------- |
| 1   | confirmed (comparison; behaviour test owed) | `2026-11-29-io-mon-says-no-interest-set-can-move-the-grade-while-it-gates-the-process-records-the-grade-is-derived-from.md`              | `b035c736` |
| 2   | provisional                                 | `2026-11-29-io-mon-windows-records-nothing-a-static-imports-dll-initialiser-reads-because-the-entry-park-runs-it-before-injection.md`    | `7d220807` |
| 3   | provisional                                 | `2026-11-29-io-mon-linux-grades-a-killed-process-complete-when-it-loaded-a-library-the-loader-unloaded-before-the-closing-scan.md`       | `7ca779a0` |
| 9   | provisional                                 | `2026-11-29-io-mon-linux-descendant-guard-finishes-on-its-first-empty-sweep-without-accounting-for-processes-that-vanished-during-it.md` | `3dd80fdc` |
| 10  | provisional                                 | `2026-11-29-an-io-mon-reader-older-than-the-scope-stamps-accepts-a-narrowed-capture-as-full-evidence.md`                                 | `fe537f99` |
| 4   | duplicate, dated note appended              | `2026-10-20-io-mon-windows-ipc-connect-does-not-record-alpc.md`                                                                          | `02b6fe52` |
| 8   | duplicate, dated note appended              | `2026-11-12-lf-7-a-torn-insert-is-not-a-loss-holds-only-for-reads-in-a-single-threaded-process.md`                                       | `4d957984` |

The records are Markdown, so `ah lint` (for `.org` records) does not apply. `markdownlint-cli2` is not installed here, so it was not run.

## Verdicts (full detail in `checks.json`)

- **F1 holds in part.** `event-interest-filter.md` §6 says "no interest set can move the grade". But `categoryOf` gates `mrProcessStart/Exec/Spawn` at `emitRecord`, and the root guard, the exec-count check and the IPC check all derive losses from those records. The repo's own test and `tree_ledger.nim` comments say so. Two corrections: the root guard always falsely downgrades (it never bypasses), and the bypass risk sits in the macOS exec-count check. Medium, because only an explicit narrowing without `proc` reaches it. **Step D:** the `git grep` that shows both sides is in the record's Evidence.
- **F2 holds in part.** The Windows half holds: the entry park runs static imports' `DLL_PROCESS_ATTACH` and TLS callbacks before injection, and nothing declares that gap. The Linux half was narrowed. Startup-closure constructors are not guarded. Constructors inside an interposed `dlopen` do bypass the hooks (`CT_CALL_HOOK`), but `spec/io-mon-Linux-Bootstrap-Accounting.md` (Draft, owner-approved staged scope) already covers that case. **The Linux half is held for that design's owner**, not filed.
- **F3 holds.** The case doc says "The one case this design cannot observe, it detects" and also admits a SIGKILL before the shutdown scan is "neither observed nor detected". It calls that the kill-before-flush class, but that class _is_ detected (`read-tail-pending`). The checker read but did not confirm that an exec after an internal load may also go unaccounted. That path is common and would make the finding High.
- **F4 already specified, duplicate.** `usage.md` and `spec/io-mon-Windows-Tree-Lifetime-Guard.md` §4.5 state the ALPC gap on purpose. The open record has a measurement and options; its option 5 is the finding's fix.
- **F5 rejected (already specified).** No document advertises arbitrary-program coverage. The capability is defined as "every read that goes through a CALL", a warning diagnostic ships, and `Edge-Derived-Identities.md` §3.4 item 5 requires a closed environment before publication.
- **F6 rejected (does not hold).** `macos_interpose.nim` `repro_wrap_mmap` does hook out-of-tree non-exec `MAP_PRIVATE` file maps, and `tests/macos/test_io_mon_macos_r5_mmap_fd.nim` covers the inherited-descriptor trigger. Only the contributor text is stale.
- **F7 rejected (does not hold).** The checker said "holds in part", but it could not read nim-shm-gset. I read nim-shm-gset at the pinned `803a4faa`: `insertIntoShard` writes the record in full and then publishes it with one release CAS of the slot to its offset. A slot is never claimed but unpublished, and identity is a fingerprint plus a full comparison. The interleaving cannot occur. Both verdicts are recorded.
- **F8 holds in part, duplicate** of the LF-7 torn-insert record (provisional, High). Two things were new and were appended to that record: io-mon's §2 still states the withdrawn guarantee, and LF-7 does not name the case where the consumer is in another process (a shared buffer).
- **F9 holds in part.** Linux stops at its first empty sweep and has no rule for processes that vanished during it. io-mon's own `macos_tree_guard.nim` describes this Linux escape. Corrections: Linux already checks ledger growth and writes the child's ledger entry from both parent and child, so an escape needs an outside kill in a narrow window. Medium.
- **F10 holds in part.** The scope stamps ride in record-detail tokens with no version bump, and older readers skip unknown tokens (`encode.nim` says so). A pre-DA-1i reader (release `v0.2.0` lacks `cd41099`) sees a narrowed capture as full and `mcComplete`. Correction: the cited examples already use the scope accessors. Medium, because it needs readers of mixed versions.

## Step E: proposed amendment, not made

**F1, `io-mon/docs/contributors/event-interest-filter.md` §1.2, §4, §6 (and `types.nim` `categoryOf`).** Proposed ideal design: the process lifecycle kinds are completeness-bearing in §1.2's own sense. So they would be listed in §1.2 as never gated at the producer, the shim would always emit them, and `ecProcessTree` would narrow only the consumer's projection after `mergeFragments` (§5, the host-side filter). §6's invariance would then hold.

I did not make the edit for three reasons:

- it reverses DA-5's recorded decision that `ecProcessTree` membership stays unchanged (`milestones/Dependency-Attribution.milestones.org`);
- it changes what the shim publishes;
- the alternative fix is to withdraw §6's invariance claim, and choosing between the two is the owner's call.

The gap itself is the F1 record.

## Corrections below the bar (one list per document; none made)

- `io-mon/docs/contributors/shim-build-policy.md` "How mmap obeys the rule": state the real gate. The raw syscall is taken for `fd < 0`, or for a `MAP_PRIVATE` map that is `PROT_EXEC` or of an in-tree fd. Everything else enters the hook, including out-of-tree non-exec private file maps (F6).
- `io-mon/docs/contributors/event-transport-and-loss-freedom.md` §3 Candidate C: the CAS publishes the offset of a fully written arena record (claim and commit are one release CAS), and identity is a fingerprint plus a full comparison (F7). §2 "No shim buffering" also still states the withdrawn LF-7 guarantee; that is noted in the LF-7 record (F8).
- `io-mon/src/io_mon/capabilities.nim` Windows environment diagnostic, and `reprobuild-pm/spec/Monitor-Hook-Shim.md` "Environment Reads", "Not recorded" column: add the direct PEB read (`cmd.exe` `%VAR%` expansion), which the tests README already names (F5).

## What only a live run or an operator decision can settle

- **Live runs** (each record's Confirmation section has the plan):
  - F1: grade under `--interest file-reads` versus full interest, on Linux and macOS;
  - F2: a Windows DLL whose `DllMain` reads a marker file;
  - F3: SIGKILL, and separately exec, after an NSS or gconv internal load, on Linux;
  - F9: a parent killed between fork and its ledger write, with deterministic barriers, on Linux;
  - F10: a narrowed capture decoded by a reader older than DA-1i.
  - Nothing was built or run on this host.
- **Operator decisions:**
  - F1: ungate the lifecycle kinds, or withdraw §6's claim.
  - F2 Linux half: confirm it belongs to the Bootstrap-Accounting design.
  - F7: accept the session's override of the checker's verdict.
  - F1 status: whether a contradiction shown by comparison inside an unrun behaviour finding should be `confirmed` (as filed) or split into two records.

## Process notes

- `candidates.json` had empty `fields` for every finding. Each checker got only its own numbered paragraph from the answer, and no answer text beyond it.
- Ten fresh checker sub-agents were used, one per finding, never more than two at a time, each in its own worktree set under a fresh `mktemp -d`. Each took 8–24 tool calls, 42k–76k tokens and 1–2.2 minutes. The worktrees are removed.
- No online reviews, no `--no-verify`, no attribution trailers. The commits carry the clone's configured identity.
- Friction: `friction-notes-io-b1.md` (8 entries).
