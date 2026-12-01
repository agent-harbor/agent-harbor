<!-- cspell:disable -->

# Report, batch y4ct13 (codetracer-specs, now codetracer-pm)

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Preflight

- `codetracer-specs` was renamed `codetracer-pm` on 2026-10-02 (`~/m/repos/codetracer-pm.toml`, `previously`). All ten findings are about `spec/Planned-Features/` documents there. Its tracker is its own `issues/` (Markdown records with a header table, as the other 2026-11-29 records use). The repository is **private** (`gh repo view`: PRIVATE), so the records can quote the private specs. Push access: yes (admin). Mainline `latest`, plain fast-forward push. The only hook config is `check-added-large-files`, which is not installed in the clone. No hook ran and nothing was bypassed.
- Fresh clone: `work/codetracer-pm`, `--filter=blob:none`, not shallow. The blobs of `issues/` history were prefetched in one batch, because `git log -S` was fetching them one at a time.
- The bundle commit is 9b9829c1. `spec/Planned-Features/` did not change between that commit and the head I read at (0d15a86e).
- Duplicates: none. I grepped live `issues/` and ran `git log -i -G` over the history of `issues/` for Noir-Studio, Verification-Payload, Native-Target-Recognition, current.json, invite token, project action and `components[0]`. The hits were unrelated: constraints pane, Noir export, collaboration rendezvous.
- **The bound was already full.** At 0d15a86e, `codetracer-pm` held 10 records with `Status | provisional`, all from other batches of this campaign. So no provisional record was filed. Every finding that held but needs a decision or a run waits in `ledger-waiting.json`.

## Counts

|                                         |                                                                                                                                              |
| --------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| Checked                                 | 10 (one fresh checker per finding, two at a time, each in its own worktree)                                                                  |
| Held as written                         | 1 (#10)                                                                                                                                      |
| Held in part                            | 9 (#1–#9; every checker corrected its claim)                                                                                                 |
| Rejected                                | 0                                                                                                                                            |
| Below the bar after correction          | 3: #5 (low, one overstated sentence), #6 (already planned in NS8a/NS7a), #8 (low, lead trigger wrong)                                        |
| Already specified                       | 0 outright. Within the in-part verdicts, two halves were **spec lags code/plan** (#4 fencing, #9 byte equality) and none was a reviewer miss |
| Duplicates                              | 0                                                                                                                                            |
| Filed as provisional                    | 0 (bound full)                                                                                                                               |
| Filed open (demonstrated by comparison) | 1 (#10, faa8f026), then closed by its spec fix (c6a1135e)                                                                                    |
| Specs changed                           | 3 commits (#4, #9, #10)                                                                                                                      |
| Plans filed or extended                 | 1 (NTR-3 deliverable, in c6a1135e)                                                                                                           |
| Waiting in the ledger                   | 5 (#1, #2, #3, #7, #9 remainder)                                                                                                             |
| Precision                               | 1/10 held as written; 10/10 held at least in part; 7/10 cleared the bar after correction (#1, #2, #3, #4, #7, #9, #10)                       |

Verdicts, quotes and corrections for each finding are in `checks.json`.

## Commits (codetracer-pm `latest`, all pushed; final tip c6a1135e)

| Commit   | What                                                                                                                                                                                                      | Gap record                                                                                                                                                                                                                                                                                                                                                                                                                  |
| -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| b9d5ca1b | `spec(noir-studio)`: §4.3 states the lock protocol (holder id per page load, generation per acquisition, re-read before every write, refusal and no silent re-acquire, no staleness timeout) — finding #4 | **Code already matches**: codetracer `agents` @ 369cdf1dc1, `src/frontend/viewmodel/platform/project_store.nim` (`ProjectLock.generation`/`ownerId`, `verifyWriter`, `openProject` "deliberately no staleness timeout", `StoreSession.ownerId` "random value per page load"). The liveness half is already planned in `milestones/Noir-Studio.milestones.org` NS2, "Three things the specification does not answer", item 1 |
| 7d2750ca | `spec(noir-studio)`: §8 adds the rule that the wallet signs exactly the bytes shown, and a difference is refused — finding #9                                                                             | **Existing plan item**: `milestones/Noir-Studio.milestones.org` NS9a verification `test_signed_transaction_always_equals_the_displayed_transaction` (plus NS2a's ranked asset). No wallet code exists yet (NS7a)                                                                                                                                                                                                            |
| faa8f026 | `issues`: open record, NTR `primary` defined by position against §5.3 C2/C2a/C3, with the comparison script and its output (exit 1, 3 of 4 cases) — finding #10                                           | —                                                                                                                                                                                                                                                                                                                                                                                                                           |
| c6a1135e | `spec(ntr)`: `primary` is the claim §5.3 selects, not `components[0]` (§5.2, §6.2 table, NTR-0 step). Closes the record                                                                                   | **Plan extended**: `milestones/Native-Target-Recognition.milestones.org` NTR-3, the C2/C2a/C3 deliverable now says `recognize` selects `primary` by rule rather than `components.first()`, and what its verification must include                                                                                                                                                                                           |

Checks before the push: `tools/check-milestone-refs.pl --max-errors 0` passed (exit 0, at budget 0). `typos` passed on the three edited files (exit 0). markdownlint is not installed here and was not run.

## Pending push to agents

None. Nothing touched agent-harbor or platform.

## Proposed amendments (not made: below the bar, or not certain)

- **#5** `Verification-Payload-Contract-v1.md` §4: "A payload claiming the solver vouched for something on a machine where no solver ran is refused" overstates. The decoder can only refuse a payload whose `trust.class` contradicts its own `run.solver.invoked`. Reword it to say that.
- **#8** `Noir-Studio.md` §4.4: add one sentence saying that a multi-path working-tree operation (a directory move or delete) is a sequence of per-file steps, ordered so that an interruption leaves an extra copy, never a missing file. The code's move is copy-then-remove. The owner should confirm this is the intended guarantee.
- **#9 remainder** `Noir-Studio.md` §8: check the wallet's chain against the selected target, re-review after a wallet network or account change, and list the fields the confirmation shows. This is a design addition that needs the owner. It is in the ledger.
- **#4 liveness** `Noir-Studio.md` §4.3: describe a browser liveness signal (`navigator.locks.query` or a `BroadcastChannel` ping), so that reopening your own project after a crash needs no takeover click. NS2 already records the question. The design is undecided, so I left it out.

## Only an operator decision or a live run can settle

- Whether the provisional bound for codetracer-pm should be raised or shared out between batches. Five findings wait in the ledger for a place. Four of them are `awaiting decision` in kind (#1, #3, #7, #9 remainder), and their owner may prefer them as NS2a/NS6/NS8 plan deliverables rather than issues.
- #1: whether project-controlled code gets a separate execution origin. This is an owner design choice. Today's web build runs only registered wasm modules.
- #2: the invite-token expiry, reuse and leakage policy (codetracer-ci defaults to 8 h, reusable). Whether the code or the spec is the intended design is the owner's call.
- #4: whether the check-then-write in `verifyWriter` races a concurrent takeover. Only a test over OPFS or a two-session store would show it. The checker did not examine it.
- #10: the C3 case assumes that a lone `weak` claim is listed in `components[]`. The C2 and C2a cases do not depend on that assumption.

## Notes

- Friction notes: `friction-notes-y4ct13.md` (9 entries).
- The worktrees and the clone are under `work/`. The checker worktrees were removed.
