<!-- cspell:disable -->

# Filing report: batch rb-b6 (reprobuild-specs: rb-store-and-local-caching, rb-test-and-benchmark-designs)

> **Manager-only document. It names private paths. Do not paste it into a public tracker.**

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where things went

- Owner of every cited document: `reprobuild-pm` (renamed from `reprobuild-specs`, `repos/reprobuild-pm.toml` `previously`). It is **private** (`gh repo view`: PRIVATE, ADMIN) and keeps issues in its own `issues/`. Mainline `latest`, direct push, no managed hooks in a fresh clone. Nothing was written to any public repository; reprobuild was only read (agents `54f59608fb`, dev `fc789981f2`).
- Fresh clone with full history (`--filter=blob:none`), read at `6e281a9d`. Tip after this batch: **`3244c87a`** (`git ls-remote` equals local HEAD).
- Record format: the tracker's own (Markdown, header table), statuses from its `Provisional-Issue-Lifecycle.md` (`provisional` / `confirmed`), plus `open` for measured work, as 179 records already use it. No `.org` records, so `ah lint` did not apply; `markdownlint-cli2` and `typos` passed on every file I touched.

## Counts

|                                  |                                                                                             |
| -------------------------------- | ------------------------------------------------------------------------------------------- |
| Findings in `file_first`         | 10                                                                                          |
| Checked by an independent reader | 9 (one fresh checker per finding, at most two at a time; #9 not sent, an exact duplicate)   |
| Held                             | 2 (#2, #5)                                                                                  |
| Held in part                     | 4 (#1, #3, #7, #8)                                                                          |
| Rejected                         | 3 (#4, #6, #10)                                                                             |
| Duplicates of existing records   | 3 (#1, #5, #9); evidence added to two of them                                               |
| New records filed                | 3: #2 (provisional, then open), #3 (confirmed), #8's gap (open)                             |
| Filed as provisional             | 1 (#2)                                                                                      |
| Moved to open/confirmed          | #2 → open after a comparison over the gate's source; #3 filed confirmed on a compiler probe |
| Specs changed                    | 3                                                                                           |
| Plans filed                      | 0 (the two gaps are issues: each is one test, not a programme)                              |
| Waiting in the ledger            | 0 (`ledger-waiting.json` is empty; 3 new records, cap 10)                                   |
| Precision                        | held / checked = 2/9 = 0.22; held + held in part / checked = 6/9 = 0.67                     |

## Per finding (verdicts in `checks.json`)

1. **CRITICAL: shared writable memoization, cross-tenant poisoning.** Holds in part; duplicate of `2026-11-12-the-action-cache-root-is-shared-by-several-users-with-no-trust-model.md`. The reader corrected it: the spec has no "tenant", the per-edge store concedes the exposure (§5.1 "can already plant records"; §5.2 last rename wins "whatever output digests either record states"), recorded plans treat co-writers as trusted, and the default root is per-user, so it rated it Medium. New point added to the record: a payload that verifies against its digest does not authenticate its writer, which bears on the owner's option (c). Commit `ad83477d`.
2. **Dotfiles-replacement rollback check.** Holds (gap, medium). Filed provisional `95bef998`. The defect is in the test design's text, so reading settles it: design corrected `af7e8b63` (a before-image of every written object; Step 7 asserts each; forced rollback saves contents first). The implemented gate (`tests/e2e/dotfiles-replacement/t_e2e_dotfiles_replacement_on_real_host.nim`, agents) has the same gap: Step 7 checks only exit code, generation id and Scoop apps; 0 registry reads; 0 `--accept-overwrite`. The record is now the open gap with that comparison, `3244c87a`.
3. **D4: an output with no embedded path is not proof of path independence.** Holds in part (mistake, medium; citation and wording corrected). **Measured:** GCC 15.3.0, `sizeof(__FILE__)` compiled at two roots one character apart gives two objects with no path that differ (0x85 vs 0x86). Filed `confirmed` `e59ad349`, with the end-to-end wrong portable hit as a test plan. Spec **not** changed: the fix (canonical paths/prefix map, root in the key, or accepting the limit) is the owner's. Proposed amendment: option 1 for the C profile, keep the scan as a rejection check, replace the "only way … never a wrong hit" sentence.
4. **Monitored-cache fixture reads only declared inputs.** Rejected. The M17 gate `integration_scheduler_dependency_gathering_policies` (design_doc = this design) already reads an undeclared `hidden.txt`, needs it in the evidence, needs a hit on an unchanged rerun, and invalidates when only that file changes. Proposed correction: state that requirement in the design and add the child-process and changed-library cases.
5. **Tool changes escape non-monitored keys.** Holds; duplicate of the second residual in `2026-11-16-action-default-weak-fingerprint-is-the-id-alone.md`, already conceded in the Caching-Architecture rider of 2026-11-17. Evidence added: D8 narrows the reach, and default `timestamp` depfile edges stay exposed. `028f2e7a`.
6. **Fs-Snoop: a descendant that outlives the root.** Rejected. The tree-lifetime guard is specified (Failure-Semantics §"Monitoring Failures"; io-mon-Windows-Tree-Lifetime-Guard §1 and §6 test 2; MacOS-Monitoring §"Detached-Descendant Tree-Lifetime Guard"), and Fs-Snoop "is not a cache correctness test". Proposed correction: a cross-reference.
7. **The rename loser indexes an unfinished winner.** Holds in part: the spec text is stale. `publishStagedPrefix` (store.nim, **agents only**, not yet on dev) already does the rename, seal, flushes and insert in one `BEGIN IMMEDIATE` and returns the existing row to a loser. I read the code myself. Spec corrected directly (Write Protocol steps 5–6, §Concurrency), no issue filed, as both guides say for stale text. `67dfea61`.
8. **Workspace-lock gate consumes only the opt-in record store.** Holds in part: the test design is stale behind the owner-decided Unified-Locking §14.1/§14.5, and no gate exists yet. Design corrected `1960e70a` (a committed-lock case and a record-store case, locks fixed before the run, revisions compared with the expectations). Gap filed open `d151e664`: no `workspace-lock-dependencies` path on agents or dev, and no plan for it.
9. **Eager GC removes an active build's dependencies.** Duplicate of `2026-11-12-nothing-roots-the-prefixes-…`, whose proposal is a lease taken before pre-flight returns a path. Nothing to add, not sent to a checker.
10. **Multi-project composition has no invocation-isolation control.** Rejected. Project-Provider-Graph-Protocol §"Graph Fragment" already keys by `GraphInvocationKey` (argumentDigest, lockSliceId) and "never _which build of the provider_". Proposed correction: add a case where the same provider is invoked under different arguments.

## Commits (reprobuild-pm `latest`, all pushed)

`ad83477d` (#1 evidence) · `95bef998` (#2 record) · `028f2e7a` (#5 evidence) · `67dfea61` (#7 spec) · `e59ad349` (#3 record) · `1960e70a` (#8 spec) · `d151e664` (#8 gap) · `af7e8b63` (#2 spec) · `3244c87a` (#2 record → open)

Spec edits describe the design only: no history, no mention of the review. Statuses were left as they stood: "Implemented…", "Draft design", "v1 test design for M70". None says Approved. While editing #7 I also reworded one history sentence nearby ("as the install-mirror publisher once did"), because its step number would otherwise have been wrong.

## What only a live run or an operator decision can settle

- **#3:** the end-to-end wrong portable hit (reprobuild integration test on Linux x86_64, store-root toolchain), and the owner's choice of fix.
- **#2:** whether the corrected gate catches a broken registry rollback. That needs a Windows run with a fault-injected `repro` as the negative control, in a disposable profile.
- **#1, #5, #9:** each existing record waits on an owner decision (who may write a root; how a tool outside a store is keyed; the GC lease design).
- **#7:** the code the corrected spec describes is on `agents` only. Promotion to `dev` is routine, so no issue was filed.
- **Operator:** how the "10 unconfirmed" bound is read, since the tracker already holds 189 provisional records (friction note).
- Proposed document corrections, below the bar and not applied: #4 Monitored-Cache, #6 Fs-Snoop, #10 Multi-Project-Composition (text above).

## Friction

Eight entries in `friction-notes-rb-b6.md`. The main ones: the backlog bound; `confirmed` versus `open`; the two-agent cap; `--no-renames` for archive search in a partial clone; stale text versus "file what holds"; files the brief names that are missing.

## Cleanup

Every scratch clone, the probe directory and the checker task files were removed after the push was verified. In this directory I wrote `checks.json`, `ledger-waiting.json`, `friction-notes-rb-b6.md`, `report.md` and `prompts/` (the checker prompts and their generator).
